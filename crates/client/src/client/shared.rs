//! Multiplexes one daemon connection across several [`DaemonClient`] handles.
//!
//! A shared connection owns a writer task and a reader task. Requests are
//! correlated by `requestId`, so responses go only to the handle that sent the
//! request. A modern daemon tags every event with the subscription it belongs to,
//! so events go only to the handle that subscribed; dropping a handle releases what
//! it subscribed to, as closing a connection of its own would. Untagged events of a
//! legacy daemon and transport control frames are copied to every live handle. The
//! desktop's pooled host connections use this to keep one connection per host while
//! serving concurrent callers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use paseo_protocol::binary_frames::{
    PluginFrame, decode_plugin_frame, decode_terminal_stream_frame, diff_frame_slot,
};
use paseo_protocol::frame_transport::{
    FrameDecoder, FrameEncoder, FrameTransportConfig, LogicalMessage, WireFrame,
};
use paseo_protocol::{
    FileTransferFrame, FileTransferOpcode, ServerInfoStatusPayload, SessionEventSubscription,
    WSInboundMessage, decode_file_transfer_frame, encode_ws_inbound, is_response_message_type,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::transport::{self, RouteReader, RouteWriter};
use super::{
    CLOSE_TIMEOUT, ClientError, DaemonClient, DaemonReader, DaemonWriter, WarningSink,
    events_subscription_request, new_request_id, server_owns_subscriptions,
    subscription_release_request,
};

/// Owns what the connection itself asked for. Handles count from one.
const CONNECTION: u64 = 0;
/// Events kept while the response that names their subscription is still on its way.
const MAX_UNCLAIMED_EVENTS: usize = 256;

/// A daemon connection that can hand out several independent [`DaemonClient`]
/// views over one WebSocket. Cloning shares the same connection.
#[derive(Clone)]
pub struct SharedDaemonConnection {
    inner: Arc<SharedInner>,
}

struct SharedInner {
    writer_tx: mpsc::UnboundedSender<WriteCommand>,
    state: Arc<SharedState>,
    request_timeout: Duration,
    warning_sink: Option<WarningSink>,
}

impl Drop for SharedInner {
    fn drop(&mut self) {
        self.state.close(None);
    }
}

struct SharedState {
    inner: Mutex<StateInner>,
    server_info: Mutex<ServerInfoStatusPayload>,
    stop_tx: watch::Sender<bool>,
}

struct StateInner {
    closed: bool,
    next_id: u64,
    handles: HashMap<u64, mpsc::UnboundedSender<Message>>,
    requests: HashMap<String, u64>,
    /// Whether the daemon names the subscription of every event.
    owned_subscriptions: bool,
    subscriptions: HashMap<String, u64>,
    /// Events of subscriptions no response has named yet, oldest first.
    unclaimed: VecDeque<(String, Message)>,
    /// Handles that asked for the binary frames of terminals and of diffs. Those name a slot
    /// of the session, and each handle knows its own.
    terminals: HashSet<u64>,
    diffs: HashSet<u64>,
    close_frame_reason: Option<&'static str>,
}

impl StateInner {
    fn send_to(&self, handle_id: u64, message: Message) {
        if let Some(sender) = self.handles.get(&handle_id) {
            let _ = sender.send(message);
        }
    }

    fn send_to_all(&self, handles: &HashSet<u64>, message: &Message) {
        for id in handles {
            self.send_to(*id, message.clone());
        }
    }

    fn broadcast(&self, message: Message) {
        for sender in self.handles.values() {
            let _ = sender.send(message.clone());
        }
    }

    /// Gives a subscription to a handle, after the events that came before its name did.
    fn claim(&mut self, subscription_id: String, handle_id: u64) {
        for (id, message) in std::mem::take(&mut self.unclaimed) {
            if id == subscription_id {
                self.send_to(handle_id, message);
            } else {
                self.unclaimed.push_back((id, message));
            }
        }
        self.subscriptions.insert(subscription_id, handle_id);
    }

    fn send_event(&mut self, subscription_id: &str, message: Message) {
        if let Some(owner) = self.subscriptions.get(subscription_id) {
            self.send_to(*owner, message);
        } else if self.owned_subscriptions {
            if self.unclaimed.len() == MAX_UNCLAIMED_EVENTS {
                self.unclaimed.pop_front();
            }
            self.unclaimed
                .push_back((subscription_id.to_owned(), message));
        } else {
            self.broadcast(message);
        }
    }
}

impl SharedState {
    fn new(stop_tx: watch::Sender<bool>, server_info: ServerInfoStatusPayload) -> Self {
        Self {
            inner: Mutex::new(StateInner {
                closed: false,
                next_id: 0,
                handles: HashMap::new(),
                requests: HashMap::new(),
                owned_subscriptions: server_owns_subscriptions(&server_info),
                subscriptions: HashMap::new(),
                unclaimed: VecDeque::new(),
                terminals: HashSet::new(),
                diffs: HashSet::new(),
                close_frame_reason: None,
            }),
            server_info: Mutex::new(server_info),
            stop_tx,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StateInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn server_info(&self) -> std::sync::MutexGuard<'_, ServerInfoStatusPayload> {
        self.server_info
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn handle_count(&self) -> usize {
        self.lock().handles.len()
    }

    fn register_handle(&self, sender: mpsc::UnboundedSender<Message>) -> Option<u64> {
        let mut inner = self.lock();
        if inner.closed {
            return None;
        }
        inner.next_id = inner.next_id.wrapping_add(1);
        let id = inner.next_id;
        inner.handles.insert(id, sender);
        Some(id)
    }

    /// Returns the subscriptions the daemon still serves for the handle.
    fn remove_handle(&self, handle_id: u64) -> Vec<String> {
        let mut inner = self.lock();
        inner.handles.remove(&handle_id);
        inner.requests.retain(|_, owner| *owner != handle_id);
        inner.terminals.remove(&handle_id);
        inner.diffs.remove(&handle_id);
        let subscriptions: Vec<String> = inner
            .subscriptions
            .extract_if(|_, owner| *owner == handle_id)
            .map(|(id, _)| id)
            .collect();
        if inner.owned_subscriptions {
            subscriptions
        } else {
            Vec::new()
        }
    }

    /// Has the handle receive the binary frames its request leads to.
    fn expect_frames(&self, message_type: &str, handle_id: u64) {
        match message_type {
            "subscribe_terminal_request" => self.lock().terminals.insert(handle_id),
            "diff.subscribe.request" => self.lock().diffs.insert(handle_id),
            _ => false,
        };
    }

    fn register_request(&self, request_id: &str, handle_id: u64) -> bool {
        let mut inner = self.lock();
        if inner.closed || !inner.handles.contains_key(&handle_id) {
            return false;
        }
        inner.requests.insert(request_id.to_owned(), handle_id);
        true
    }

    #[cfg(test)]
    fn request_owner(&self, request_id: &str) -> Option<u64> {
        self.lock().requests.get(request_id).copied()
    }

    fn broadcast(&self, message: Message) {
        self.lock().broadcast(message);
    }

    fn close(&self, reason: Option<&'static str>) {
        let changed = {
            let mut inner = self.lock();
            if inner.closed {
                false
            } else {
                inner.closed = true;
                if reason.is_some() {
                    inner.close_frame_reason = reason;
                }
                inner.handles.clear();
                inner.requests.clear();
                inner.subscriptions.clear();
                inner.unclaimed.clear();
                true
            }
        };
        if changed {
            let _ = self.stop_tx.send(true);
        }
    }

    fn take_close_frame_reason(&self) -> Option<&'static str> {
        self.lock().close_frame_reason.take()
    }
}

pub(super) struct SharedHandle {
    inner: Arc<SharedInner>,
    id: Option<u64>,
    closed: bool,
    receiver: Option<mpsc::UnboundedReceiver<Message>>,
}

impl SharedHandle {
    pub(super) fn is_closed(&self) -> bool {
        self.closed || self.inner.state.is_closed()
    }

    pub(super) async fn write_logical(
        &mut self,
        message: LogicalMessage,
    ) -> Result<(), ClientError> {
        let Some(id) = self.id else {
            return Err(ClientError::closed("daemon connection is already closed"));
        };
        if self.closed || self.inner.state.is_closed() {
            return Err(ClientError::closed("daemon connection is already closed"));
        }
        if let Some(request) = outgoing_request(&message) {
            if !self.inner.state.register_request(&request.id, id) {
                return Err(ClientError::closed("daemon connection is already closed"));
            }
            self.inner.state.expect_frames(&request.message_type, id);
        }
        let (reply, reply_rx) = oneshot::channel();
        if self
            .inner
            .writer_tx
            .send(WriteCommand { message, reply })
            .is_err()
        {
            return Err(ClientError::closed("daemon connection is already closed"));
        }
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(ClientError::closed("daemon closed the connection")),
        }
    }

    pub(super) async fn read_logical(&mut self) -> Result<Message, ClientError> {
        if self.closed {
            return Err(ClientError::closed("daemon connection is already closed"));
        }
        let Some(receiver) = self.receiver.as_mut() else {
            return Err(ClientError::closed("daemon connection is already closed"));
        };
        match receiver.recv().await {
            Some(message) => Ok(message),
            None => {
                self.closed = true;
                self.receiver.take();
                Err(ClientError::closed("daemon closed the connection"))
            }
        }
    }

    pub(super) fn disconnect(&mut self) {
        self.close_handle();
    }

    fn close_handle(&mut self) {
        self.closed = true;
        self.receiver.take();
        if let Some(id) = self.id.take() {
            for subscription_id in self.inner.state.remove_handle(id) {
                release(&self.inner.writer_tx, &subscription_id);
            }
        }
    }
}

impl Drop for SharedHandle {
    fn drop(&mut self) {
        self.close_handle();
    }
}

impl DaemonClient {
    /// Turn an open connection into a shared connection served by background tasks.
    pub fn into_shared(mut self) -> Result<SharedDaemonConnection, ClientError> {
        if self.shared.is_some() {
            return Err(ClientError::protocol("daemon connection is already shared"));
        }
        if self.writer.is_none() || self.reader.is_none() {
            return Err(ClientError::closed("daemon connection is already closed"));
        }
        let writer = self.writer.take().expect("checked writer");
        let reader = self.reader.take().expect("checked reader");
        let encoder = std::mem::replace(
            &mut self.encoder,
            FrameEncoder::new(FrameTransportConfig::plain()),
        );
        let decoder = std::mem::replace(
            &mut self.decoder,
            FrameDecoder::new(FrameTransportConfig::plain()),
        );
        let (route_writer, route_reader) = match self.route.take() {
            Some(route) => {
                let (writer, reader) = route.split();
                (Some(writer), Some(reader))
            }
            None => (None, None),
        };
        let server_info = self.server_info.clone();
        let request_timeout = self.request_timeout;
        let drain_on_close = self.drain_on_close;
        let warning_sink = self.warning_sink.clone();
        let (writer_tx, writer_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        let state = Arc::new(SharedState::new(stop_tx, server_info));
        let inner = Arc::new(SharedInner {
            writer_tx: writer_tx.clone(),
            state: state.clone(),
            request_timeout,
            warning_sink,
        });
        tokio::spawn(writer_task(
            writer,
            encoder,
            route_writer,
            writer_rx,
            state.clone(),
            stop_rx.clone(),
        ));
        tokio::spawn(async move {
            let reader =
                reader_task(reader, decoder, route_reader, writer_tx, state, stop_rx).await;
            if drain_on_close {
                transport::wait_for_peer_close(reader).await;
            }
        });
        Ok(SharedDaemonConnection { inner })
    }
}

impl SharedDaemonConnection {
    /// A new independent client view over the shared connection.
    pub fn client(&self) -> DaemonClient {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.inner.state.register_handle(tx);
        DaemonClient {
            encoder: FrameEncoder::new(FrameTransportConfig::plain()),
            decoder: FrameDecoder::new(FrameTransportConfig::plain()),
            warning_sink: self.inner.warning_sink.clone(),
            writer: None,
            reader: None,
            drain_on_close: false,
            plugin_subscriptions: Default::default(),
            plugin_sequence: 0,
            pending_events: Default::default(),
            diff_streams: Default::default(),
            server_info: self.server_info(),
            request_timeout: self.inner.request_timeout,
            unrecognized_frames: 0,
            terminal_frames: None,
            route: None,
            shared: Some(SharedHandle {
                inner: self.inner.clone(),
                id,
                closed: false,
                receiver: Some(rx),
            }),
        }
    }

    /// Whether the reader or writer task saw the connection end.
    pub fn is_closed(&self) -> bool {
        self.inner.state.is_closed()
    }

    /// What the daemon last said about itself. A handle keeps what was known when it was made.
    pub fn server_info(&self) -> ServerInfoStatusPayload {
        self.inner.state.server_info().clone()
    }

    /// Notes a change the daemon does not announce to the session that made it.
    pub fn update_server_info(&self, change: impl FnOnce(&mut ServerInfoStatusPayload)) {
        change(&mut self.inner.state.server_info());
    }

    /// Has a modern daemon announce changes of [`Self::server_info`]. A legacy one does unasked.
    pub fn follow_server_info(&self) {
        let request_id = new_request_id();
        {
            let mut inner = self.inner.state.lock();
            if inner.closed || !inner.owned_subscriptions {
                return;
            }
            inner.requests.insert(request_id.clone(), CONNECTION);
        }
        let events = vec![SessionEventSubscription::StatusServerInfo];
        let request = events_subscription_request(&request_id, events, None);
        send_unanswered(&self.inner.writer_tx, request);
    }

    /// Number of live client views handed out by [`Self::client`].
    pub fn handle_count(&self) -> usize {
        self.inner.state.handle_count()
    }
}

struct WriteCommand {
    message: LogicalMessage,
    reply: oneshot::Sender<Result<(), ClientError>>,
}

/// Queues a request whose outcome nobody waits for.
fn send_unanswered(
    writer: &mpsc::UnboundedSender<WriteCommand>,
    message: paseo_protocol::SessionInboundMessage,
) {
    if let Ok(text) = encode_ws_inbound(&WSInboundMessage::Session { message }) {
        let (reply, _) = oneshot::channel();
        let message = LogicalMessage::Text(text);
        let _ = writer.send(WriteCommand { message, reply });
    }
}

fn release(writer: &mpsc::UnboundedSender<WriteCommand>, subscription_id: &str) {
    let request = subscription_release_request(&new_request_id(), subscription_id);
    send_unanswered(writer, request);
}

enum WriteError {
    Frames(&'static str),
    Send(ClientError),
}

async fn writer_task(
    mut writer: DaemonWriter,
    encoder: FrameEncoder,
    route: Option<RouteWriter>,
    mut commands: mpsc::UnboundedReceiver<WriteCommand>,
    state: Arc<SharedState>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let command = tokio::select! {
            biased;
            _ = stop.changed() => break,
            command = commands.recv() => match command {
                Some(command) => command,
                None => break,
            },
        };
        let result = write_command(&mut writer, &encoder, route.as_ref(), command.message).await;
        match result {
            Ok(()) => {
                let _ = command.reply.send(Ok(()));
            }
            Err(WriteError::Frames(reason)) => {
                state.close(Some(reason));
                let _ = command.reply.send(Err(ClientError::protocol(reason)));
                break;
            }
            Err(WriteError::Send(error)) => {
                state.close(None);
                let _ = command.reply.send(Err(error));
                break;
            }
        }
    }
    let reason = state.take_close_frame_reason();
    let route_id = route.map(RouteWriter::into_id);
    match reason {
        Some(reason) => {
            let close = CloseFrame {
                code: 4003.into(),
                reason: reason.into(),
            };
            let _ = timeout(CLOSE_TIMEOUT, writer.send(Message::Close(Some(close)))).await;
        }
        None => {
            transport::close_with_route_id(writer, route_id).await;
        }
    }
    state.close(None);
}

async fn write_command(
    writer: &mut DaemonWriter,
    encoder: &FrameEncoder,
    route: Option<&RouteWriter>,
    message: LogicalMessage,
) -> Result<(), WriteError> {
    let messages = match route {
        Some(route) => route
            .wrap(message)
            .map_err(|_| WriteError::Frames("Transport send failed"))?,
        None => vec![message],
    };
    for message in messages {
        let frames = encoder
            .encode(message)
            .map_err(|_| WriteError::Frames("Transport send failed"))?;
        for frame in frames {
            let message = match frame {
                WireFrame::Text(text) => Message::text(text),
                WireFrame::Binary(bytes) => Message::binary(bytes),
            };
            writer.send(message).await.map_err(|error| {
                WriteError::Send(ClientError::connect(format!(
                    "failed to send daemon request: {error}"
                )))
            })?;
        }
    }
    Ok(())
}

async fn reader_task(
    mut reader: DaemonReader,
    mut decoder: FrameDecoder,
    mut route: Option<RouteReader>,
    writer: mpsc::UnboundedSender<WriteCommand>,
    state: Arc<SharedState>,
    mut stop: watch::Receiver<bool>,
) -> DaemonReader {
    loop {
        let incoming = tokio::select! {
            biased;
            _ = stop.changed() => break,
            incoming = reader.next() => incoming,
        };
        let Some(incoming) = incoming else {
            state.close(None);
            break;
        };
        let incoming = match incoming {
            Ok(message) => message,
            Err(_) => {
                state.close(None);
                break;
            }
        };
        let wire = match incoming {
            Message::Text(text) => WireFrame::Text(text.to_string()),
            Message::Binary(bytes) => WireFrame::Binary(bytes.to_vec()),
            Message::Close(frame) => {
                state.broadcast(Message::Close(frame));
                state.close(None);
                break;
            }
            control => {
                state.broadcast(control);
                continue;
            }
        };
        let mut decoded = decoder.push(wire);
        if let Some(route) = route.as_mut()
            && let Ok(Some(message)) = decoded
        {
            match route.extract(message) {
                Ok(Some(inner)) => decoded = route.decoder.push(inner),
                Ok(None) => continue,
                Err(error) => {
                    // Every handle reports why the route ended.
                    if let ClientError::Closed { message } = error {
                        state.broadcast(Message::Close(Some(CloseFrame {
                            code: CloseCode::Normal,
                            reason: message.into(),
                        })));
                    }
                    state.close(None);
                    break;
                }
            }
        }
        match decoded {
            Ok(None) => continue,
            Ok(Some(LogicalMessage::Text(text))) => {
                if let Some(subscription_id) = route_text(&state, text) {
                    release(&writer, &subscription_id);
                }
            }
            Ok(Some(LogicalMessage::Binary(bytes))) => route_binary(&state, bytes),
            Err(_) => {
                state.close(Some("Invalid frame transport"));
                break;
            }
        }
    }
    reader
}

/// Hands a message to whom it concerns. Returns a subscription whose handle is already gone,
/// for the caller to release.
fn route_text(state: &SharedState, text: String) -> Option<String> {
    let Some(incoming) = inspect_incoming_text(&text) else {
        state.broadcast(Message::text(text));
        return None;
    };
    if let Some(info) = incoming.server_info {
        let mut current = state.server_info();
        if current.server_id == info.server_id {
            *current = info;
        }
    }
    let message = Message::text(text);
    let mut inner = state.lock();
    let request_id = incoming.request_id.as_deref();
    let requester = request_id.and_then(|id| inner.requests.get(id).copied());
    if incoming.is_response
        && let Some(request_id) = request_id
    {
        inner.requests.remove(request_id);
        let subscription_id = incoming.subscription_id;
        if incoming.is_release {
            if let Some(id) = &subscription_id {
                inner.subscriptions.remove(id);
            }
        } else if let Some(id) = subscription_id {
            match requester {
                Some(owner) => inner.claim(id, owner),
                None => return inner.owned_subscriptions.then_some(id),
            }
        }
        // A response whose request was never tracked here, timed out, or whose
        // handle is gone belongs to nobody; broadcasting it would hand one
        // handle's `rpc_error` or response to unrelated request loops.
        if let Some(owner) = requester {
            inner.send_to(owner, message);
        }
        return None;
    }
    if let Some(id) = incoming.subscription_id {
        // The first `terminals_changed` answers the request that subscribed to it.
        if let (Some(request_id), Some(owner)) = (request_id, requester)
            && !inner.subscriptions.contains_key(&id)
            && !incoming.is_permission_resolution
        {
            inner.requests.remove(request_id);
            inner.claim(id, owner);
            inner.send_to(owner, message);
        } else {
            inner.send_event(&id, message);
        }
        return None;
    }
    if incoming.is_permission_resolution {
        // It is an event that also resolves a request.
        if let Some(request_id) = request_id {
            inner.requests.remove(request_id);
        }
        inner.broadcast(message);
    } else if let Some(owner) = requester {
        inner.send_to(owner, message);
    } else {
        inner.broadcast(message);
    }
    None
}

fn route_binary(state: &SharedState, bytes: Vec<u8>) {
    let mut inner = state.lock();
    if bytes
        .first()
        .is_some_and(|&opcode| FileTransferOpcode::from_byte(opcode).is_some())
        && let Some(frame) = decode_file_transfer_frame(&bytes)
    {
        let request_id = frame.request_id();
        let owner = inner.requests.get(request_id).copied();
        if matches!(frame, FileTransferFrame::End { .. }) {
            inner.requests.remove(request_id);
        }
        if let Some(owner) = owner {
            inner.send_to(owner, Message::binary(bytes));
        }
        return;
    }
    match decode_plugin_frame(&bytes) {
        Ok(PluginFrame::Output { request_id, .. }) => {
            if let Some(owner) = inner.requests.remove(request_id) {
                inner.send_to(owner, Message::binary(bytes));
            }
            return;
        }
        Ok(PluginFrame::Event {
            subscription_id, ..
        }) => {
            let subscription_id = subscription_id.to_owned();
            inner.send_event(&subscription_id, Message::binary(bytes));
            return;
        }
        _ => {}
    }
    if decode_terminal_stream_frame(&bytes).is_some() {
        inner.send_to_all(&inner.terminals, &Message::binary(bytes));
    } else if diff_frame_slot(&bytes).is_some() {
        inner.send_to_all(&inner.diffs, &Message::binary(bytes));
    } else {
        inner.broadcast(Message::binary(bytes));
    }
}

struct OutgoingRequest {
    id: String,
    message_type: String,
}

fn outgoing_request(message: &LogicalMessage) -> Option<OutgoingRequest> {
    let LogicalMessage::Text(text) = message else {
        return None;
    };
    let value = paseo_protocol::json::parse_wire_json(text).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    let message = value.get("message")?;
    let message_type = message.get("type").and_then(Value::as_str)?;
    // `agent_permission_response` ends with `_response`, but it opens a request:
    // the daemon answers it with `rpc_error` on failure and
    // `agent_permission_resolved` on success, both keyed by the permission id.
    if message_type != "agent_permission_response" && is_response_message_type(message_type) {
        return None;
    }
    let request_id = message
        .get("payload")
        .and_then(|payload| payload.get("requestId"))
        .or_else(|| message.get("requestId"))
        .and_then(Value::as_str)?;
    Some(OutgoingRequest {
        id: request_id.to_owned(),
        message_type: message_type.to_owned(),
    })
}

struct IncomingText {
    request_id: Option<String>,
    /// The subscription an event belongs to, or the one a response names.
    subscription_id: Option<String>,
    /// Response-shaped (`*_response` or `rpc_error`); unowned ones are dropped.
    is_response: bool,
    /// Answers `subscription.release.request`.
    is_release: bool,
    is_permission_resolution: bool,
    server_info: Option<ServerInfoStatusPayload>,
}

fn inspect_incoming_text(text: &str) -> Option<IncomingText> {
    let value = paseo_protocol::json::parse_wire_json(text).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("session") {
        return None;
    }
    let message = value.get("message")?;
    let message_type = message.get("type").and_then(Value::as_str)?;
    let payload = message.get("payload");
    let field = |name| payload.and_then(|payload| payload.get(name)?.as_str());
    let request_id = field("requestId").map(str::to_owned);
    // An event without a payload carries it itself (upstream `withSubscriptionId`).
    let subscription_id = field("subscriptionId")
        .or_else(|| message.get("subscriptionId")?.as_str())
        .map(str::to_owned);
    let server_info = payload
        .filter(|_| message_type == "status" && field("status") == Some("server_info"))
        .and_then(|payload| serde_json::from_value(payload.clone()).ok());
    Some(IncomingText {
        is_response: request_id.is_some() && is_response_message_type(message_type),
        request_id,
        subscription_id,
        is_release: message_type == "subscription.release.response",
        is_permission_resolution: message_type == "agent_permission_resolved",
        server_info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use paseo_protocol::{ClientType, SessionInboundMessage, SessionOutboundMessage};
    use std::time::Duration;

    use crate::ClientIdentity;

    static SERVER_INFO_FRAME: &str = r#"{"type":"session","message":{"type":"status","payload":{"status":"server_info","protocolVersion":1,"serverId":"srv_1","hostname":"host","version":"0.20.0"}}}"#;
    const TEST_TIMEOUT: Duration = Duration::from_secs(10);

    fn identity() -> ClientIdentity {
        ClientIdentity::new(ClientType::Cli, "cli", "1.0.0", "cli-client-id")
    }

    fn server_info(owned: bool) -> ServerInfoStatusPayload {
        serde_json::from_value(serde_json::json!({
            "status": "server_info", "serverId": "srv_1", "hostname": "host", "version": "0.20.0",
            "features": { "ownedSubscriptions": owned },
        }))
        .unwrap()
    }

    fn request_id(message: &LogicalMessage) -> Option<String> {
        outgoing_request(message).map(|request| request.id)
    }

    fn ping_request(request_id: &str) -> SessionInboundMessage {
        SessionInboundMessage::Ping {
            request_id: request_id.to_owned(),
            client_sent_at: None,
        }
    }

    fn pong_frame(request_id: &str) -> String {
        serde_json::json!({
            "type": "session",
            "message": {
                "type": "pong",
                "payload": {
                    "requestId": request_id,
                    "serverReceivedAt": 1,
                    "serverSentAt": 2,
                },
            },
        })
        .to_string()
    }

    fn rpc_error_frame(request_id: &str) -> String {
        serde_json::json!({
            "type": "session",
            "message": {
                "type": "rpc_error",
                "payload": {
                    "requestId": request_id,
                    "requestType": "agent_permission_response",
                    "error": "Request failed: Unknown agent",
                },
            },
        })
        .to_string()
    }

    fn activity_log_frame(content: &str) -> String {
        serde_json::json!({
            "type": "session",
            "message": {
                "type": "activity_log",
                "payload": {
                    "id": "log-1",
                    "timestamp": "2026-12-07T10:41:57.123Z",
                    "type": "error",
                    "content": content,
                },
            },
        })
        .to_string()
    }

    fn permission_response(request_id: &str) -> SessionInboundMessage {
        SessionInboundMessage::AgentPermissionResponse {
            agent_id: "agent-1".into(),
            request_id: request_id.to_owned(),
            response: serde_json::from_value(serde_json::json!({ "behavior": "allow" })).unwrap(),
        }
    }

    async fn accept_client(
        listener: &tokio::net::TcpListener,
    ) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
        let (stream, _) = listener.accept().await.expect("accept client");
        let mut socket = tokio_tungstenite::accept_async(stream)
            .await
            .expect("websocket handshake");
        let hello = socket.next().await;
        assert!(matches!(hello, Some(Ok(Message::Text(_)))), "hello frame");
        socket
            .send(Message::text(SERVER_INFO_FRAME))
            .await
            .expect("send server_info");
        socket
    }

    #[tokio::test]
    async fn concurrent_requests_receive_responses_matched_by_request_id() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let mut socket = accept_client(&listener).await;
            let mut ids = Vec::new();
            for _ in 0..2 {
                let Some(Ok(Message::Text(text))) = socket.next().await else {
                    panic!("expected request frame");
                };
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                ids.push(
                    value["message"]["requestId"]
                        .as_str()
                        .expect("request id")
                        .to_owned(),
                );
            }
            for id in ids.iter().rev() {
                socket
                    .send(Message::text(pong_frame(id)))
                    .await
                    .expect("send pong");
            }
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut first = shared.client();
        let mut second = shared.client();
        let (one, two) = tokio::join!(
            first.request(ping_request("req-a"), "req-a"),
            second.request(ping_request("req-b"), "req-b"),
        );
        let SessionOutboundMessage::Pong { payload: one } = one.unwrap() else {
            panic!("expected pong for first request");
        };
        let SessionOutboundMessage::Pong { payload: two } = two.unwrap() else {
            panic!("expected pong for second request");
        };
        assert_eq!(one.request_id, "req-a");
        assert_eq!(two.request_id, "req-b");
        drop(first);
        drop(second);
        drop(shared);
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn unowned_rpc_error_is_not_broadcast_to_other_handles() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let mut socket = accept_client(&listener).await;
            let Some(Ok(Message::Text(_))) = socket.next().await else {
                panic!("expected request frame");
            };
            socket
                .send(Message::text(rpc_error_frame("req-orphan")))
                .await
                .expect("send orphan rpc_error");
            socket
                .send(Message::text(activity_log_frame("after orphan")))
                .await
                .expect("send event");
            socket
                .send(Message::text(pong_frame("req-a")))
                .await
                .expect("send pong");
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut first = shared.client();
        let mut second = shared.client();
        let (response, event) = tokio::join!(
            first.request(ping_request("req-a"), "req-a"),
            second.next_session_message(),
        );
        assert!(
            matches!(response, Ok(SessionOutboundMessage::Pong { .. })),
            "expected pong, got {response:?}"
        );
        assert!(
            matches!(event, Ok(SessionOutboundMessage::ActivityLog { .. })),
            "other handle received the orphan response instead of the event: {event:?}"
        );
        drop(first);
        drop(second);
        drop(shared);
        server.await.expect("fake daemon task");
    }

    #[test]
    fn outgoing_request_id_tracks_agent_permission_response() {
        let permission = LogicalMessage::Text(
            serde_json::json!({
                "type": "session",
                "message": {
                    "type": "agent_permission_response",
                    "agentId": "agent-1",
                    "requestId": "perm-1",
                    "response": { "behavior": "allow" },
                },
            })
            .to_string(),
        );
        assert_eq!(request_id(&permission).as_deref(), Some("perm-1"));
        let response = LogicalMessage::Text(
            serde_json::json!({
                "type": "session",
                "message": {
                    "type": "fetch_agents_response",
                    "payload": { "requestId": "req-1" },
                },
            })
            .to_string(),
        );
        assert_eq!(request_id(&response), None);
    }

    #[test]
    fn agent_permission_resolved_clears_the_tracked_request() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(false));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle_id = state.register_handle(tx).expect("register handle");
        assert!(state.register_request("perm-2", handle_id));
        let frame = serde_json::json!({
            "type": "session",
            "message": {
                "type": "agent_permission_resolved",
                "payload": {
                    "agentId": "agent-1",
                    "requestId": "perm-2",
                    "resolution": { "behavior": "allow" },
                },
            },
        })
        .to_string();
        route_text(&state, frame);
        assert!(matches!(rx.try_recv(), Ok(Message::Text(_))));
        assert_eq!(state.request_owner("perm-2"), None);
    }

    #[test]
    fn agent_permission_resolved_is_broadcast_to_every_handle() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(false));
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let handle_a = state.register_handle(tx_a).expect("register handle A");
        let _handle_b = state.register_handle(tx_b).expect("register handle B");
        assert!(state.register_request("perm-3", handle_a));
        let frame = serde_json::json!({
            "type": "session",
            "message": {
                "type": "agent_permission_resolved",
                "payload": {
                    "agentId": "agent-1",
                    "requestId": "perm-3",
                    "resolution": { "behavior": "allow" },
                },
            },
        })
        .to_string();
        route_text(&state, frame);
        assert!(matches!(rx_a.try_recv(), Ok(Message::Text(_))));
        assert!(matches!(rx_b.try_recv(), Ok(Message::Text(_))));
        assert_eq!(state.request_owner("perm-3"), None);
    }

    fn session_frame(message: Value) -> String {
        serde_json::json!({ "type": "session", "message": message }).to_string()
    }

    fn subscribed_frame(request_id: &str, subscription_id: &str) -> String {
        session_frame(serde_json::json!({
            "type": "session.events.set_subscription.response",
            "payload": { "requestId": request_id, "subscriptionId": subscription_id },
        }))
    }

    fn event_frame(subscription_id: &str, id: &str) -> String {
        session_frame(serde_json::json!({
            "type": "activity_log",
            "payload": { "id": id, "subscriptionId": subscription_id },
        }))
    }

    fn received(rx: &mut mpsc::UnboundedReceiver<Message>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|message| message.into_text().unwrap().to_string())
            .collect()
    }

    #[test]
    fn events_reach_only_the_handle_that_subscribed() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(true));
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let handle_a = state.register_handle(tx_a).expect("register handle A");
        let handle_b = state.register_handle(tx_b).expect("register handle B");
        assert!(state.register_request("req-a", handle_a));
        assert!(state.register_request("req-b", handle_b));
        // An event can overtake the response that names its subscription.
        let frames = [
            event_frame("sub-a", "early"),
            subscribed_frame("req-b", "sub-b"),
            subscribed_frame("req-a", "sub-a"),
            event_frame("sub-b", "b"),
            event_frame("sub-a", "a"),
        ];
        for frame in &frames {
            assert_eq!(route_text(&state, frame.clone()), None);
        }
        let [early, response_b, response_a, b, a] = frames;
        assert_eq!(received(&mut rx_a), [early, response_a, a]);
        assert_eq!(received(&mut rx_b), [response_b, b]);
    }

    #[test]
    fn a_removed_handle_leaves_its_subscriptions_to_release() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(true));
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = state.register_handle(tx).expect("register handle");
        for id in ["req-1", "req-2", "req-3"] {
            assert!(state.register_request(id, handle));
        }
        route_text(&state, subscribed_frame("req-1", "sub-1"));
        route_text(&state, subscribed_frame("req-2", "sub-2"));
        assert!(state.register_request("release-2", handle));
        let released = serde_json::json!({
            "type": "subscription.release.response",
            "payload": { "requestId": "release-2", "subscriptionId": "sub-2" },
        });
        assert_eq!(route_text(&state, session_frame(released)), None);
        assert_eq!(state.remove_handle(handle), ["sub-1"]);
        // The daemon accepted this one after its handle was gone.
        assert_eq!(
            route_text(&state, subscribed_frame("req-3", "sub-3")).as_deref(),
            Some("sub-3")
        );
    }

    #[test]
    fn stream_frames_reach_only_the_handles_that_asked_for_them() {
        use paseo_protocol::binary_frames::{TerminalStreamOpcode, encode_terminal_stream_frame};
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(true));
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let handle_a = state.register_handle(tx_a).expect("register handle A");
        let _handle_b = state.register_handle(tx_b).expect("register handle B");
        state.expect_frames("subscribe_terminal_request", handle_a);
        let frame = encode_terminal_stream_frame(TerminalStreamOpcode::Output, 1, b"$ ");
        route_binary(&state, frame.clone());
        assert_eq!(rx_a.try_recv(), Ok(Message::binary(frame)));
        assert!(rx_b.try_recv().is_err());
    }

    #[test]
    fn an_announced_server_info_replaces_the_one_of_the_handshake() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(true));
        for (server_id, configured) in [("srv_1", true), ("other", false)] {
            let announced = serde_json::json!({
                "type": "status",
                "payload": {
                    "status": "server_info", "serverId": server_id, "hostname": "host",
                    "version": "0.20.0", "passwordConfigured": configured,
                    "subscriptionId": "sub-info",
                },
            });
            route_text(&state, session_frame(announced));
            assert_eq!(state.server_info().password_configured, Some(true));
        }
    }

    #[tokio::test]
    async fn dropping_a_handle_releases_its_subscriptions_and_keeps_the_connection() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("websocket handshake");
            socket.next().await.expect("hello").expect("hello frame");
            let info = session_frame(serde_json::json!({
                "type": "status", "payload": server_info(true),
            }));
            socket.send(Message::text(info)).await.expect("server info");
            let mut requests = Vec::new();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(text.as_str()).unwrap();
                let message = &request["message"];
                let id = message["requestId"].as_str().unwrap();
                let reply = match message["type"].as_str().unwrap() {
                    "session.events.set_subscription.request" => subscribed_frame(id, "sub-1"),
                    "ping" => pong_frame(id),
                    _ => session_frame(serde_json::json!({
                        "type": "subscription.release.response",
                        "payload": { "requestId": id, "subscriptionId": message["subscriptionId"] },
                    })),
                };
                requests.push(message.clone());
                socket.send(Message::text(reply)).await.expect("reply");
            }
            requests
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut watching = shared.client();
        let mut other = shared.client();
        watching
            .observe_events(&[SessionEventSubscription::ActivityLog], None)
            .await
            .expect("subscribe");
        drop(watching);
        other
            .request(ping_request("req-a"), "req-a")
            .await
            .expect("the connection stays open");
        drop(other);
        drop(shared);
        let requests = server.await.expect("fake daemon task");
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert_eq!(requests[1]["type"], "subscription.release.request");
        assert_eq!(requests[1]["subscriptionId"], "sub-1");
    }

    #[test]
    fn empty_request_id_is_tracked_like_any_other() {
        let request = LogicalMessage::Text(
            serde_json::json!({
                "type": "session",
                "message": {
                    "type": "fetch_agents_request",
                    "payload": { "requestId": "" },
                },
            })
            .to_string(),
        );
        assert_eq!(request_id(&request).as_deref(), Some(""));

        let (stop_tx, _stop_rx) = watch::channel(false);
        let state = SharedState::new(stop_tx, server_info(false));
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let handle_a = state.register_handle(tx_a).expect("register handle A");
        let _handle_b = state.register_handle(tx_b).expect("register handle B");
        assert!(state.register_request("", handle_a));
        route_text(&state, pong_frame(""));
        assert!(matches!(rx_a.try_recv(), Ok(Message::Text(_))));
        assert!(rx_b.try_recv().is_err());
    }

    #[tokio::test]
    async fn permission_response_rpc_error_reaches_only_its_owner() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let mut socket = accept_client(&listener).await;
            let Some(Ok(Message::Text(text))) = socket.next().await else {
                panic!("expected permission response frame");
            };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_eq!(
                value["message"]["type"].as_str(),
                Some("agent_permission_response")
            );
            assert_eq!(value["message"]["requestId"].as_str(), Some("perm-1"));
            socket
                .send(Message::text(rpc_error_frame("perm-1")))
                .await
                .expect("send rpc_error");
            socket
                .send(Message::text(activity_log_frame("after permission error")))
                .await
                .expect("send event");
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut first = shared.client();
        let mut second = shared.client();
        let (response, other) = tokio::join!(
            first.request_with_timeout(
                permission_response("perm-1"),
                "perm-1",
                Duration::from_secs(2),
            ),
            second.next_session_message(),
        );
        assert!(
            matches!(
                &response,
                Err(ClientError::Rpc { request_id, .. }) if request_id == "perm-1"
            ),
            "owner should receive its rpc_error, got {response:?}"
        );
        assert!(
            matches!(other, Ok(SessionOutboundMessage::ActivityLog { .. })),
            "other handle received the permission rpc_error instead of the event: {other:?}"
        );
        drop(first);
        drop(second);
        drop(shared);
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn events_without_request_id_are_broadcast_to_every_handle() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let mut socket = accept_client(&listener).await;
            let Some(Ok(Message::Text(_))) = socket.next().await else {
                panic!("expected request frame");
            };
            socket
                .send(Message::text(activity_log_frame("broadcast event")))
                .await
                .expect("send event");
            socket
                .send(Message::text(pong_frame("req-a")))
                .await
                .expect("send pong");
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut first = shared.client();
        let mut second = shared.client();
        let response = first
            .request(ping_request("req-a"), "req-a")
            .await
            .expect("pong");
        assert!(matches!(response, SessionOutboundMessage::Pong { .. }));
        let first_event = tokio::time::timeout(TEST_TIMEOUT, first.next_session_message())
            .await
            .expect("first handle event in time")
            .expect("first handle event");
        let second_event = tokio::time::timeout(TEST_TIMEOUT, second.next_session_message())
            .await
            .expect("second handle event in time")
            .expect("second handle event");
        assert!(matches!(
            first_event,
            SessionOutboundMessage::ActivityLog { .. }
        ));
        assert!(matches!(
            second_event,
            SessionOutboundMessage::ActivityLog { .. }
        ));
        drop(first);
        drop(second);
        drop(shared);
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn shared_connection_detects_idle_disconnect() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let socket = accept_client(&listener).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(socket);
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if shared.is_closed() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("idle disconnect is detected");
        server.await.expect("fake daemon task");
    }

    #[tokio::test]
    async fn shared_connection_rejects_pending_request_on_close() {
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            let mut socket = accept_client(&listener).await;
            let request = socket.next().await;
            assert!(
                matches!(request, Some(Ok(Message::Text(_)))),
                "request frame"
            );
            drop(socket);
        });
        let client = DaemonClient::connect(&listen, home.path(), TEST_TIMEOUT, &identity())
            .await
            .expect("connect");
        let shared = client.into_shared().expect("shared");
        let mut handle = shared.client();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            handle.request(ping_request("req-pending"), "req-pending"),
        )
        .await
        .expect("request finishes after close");
        assert!(
            matches!(result, Err(ClientError::Closed { .. })),
            "expected closed error, got {result:?}"
        );
        server.await.expect("fake daemon task");
    }
}
