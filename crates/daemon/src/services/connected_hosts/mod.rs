mod client;
pub(crate) mod link;
mod route;
mod scout;
mod session;
mod target;
mod virtual_socket;

pub(crate) use client::HostClient;
pub(crate) use session::HostSession;

use crate::router::SessionContext;
use link::LiveLink;
use paseo_protocol::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    sync::{Mutex, broadcast, watch},
    task::JoinHandle,
};
use uuid::Uuid;

type Error = HostErrorInfo;
fn error(code: &str, message: impl Into<String>) -> Error {
    Error {
        code: code.into(),
        message: message.into(),
    }
}
fn unexpected() -> Error {
    error(
        "host_error",
        "Host operation failed. Check the connection and retry.",
    )
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    host: ConnectedHost,
    connection: String,
    /// Other ways to the same daemon, which pairing links added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    others: Vec<String>,
    /// Whether it joins a registration that has the same daemon already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    merge: bool,
}

/// What a saved connection is called. A host has no two with the same name.
fn route_name(connection: &str) -> Option<String> {
    Some(target::parse(connection).ok()?.name())
}

/// Where a saved connection leads. A host has no two to the same place (upstream
/// `HostConnection.id`).
fn route_place(connection: &str) -> Option<String> {
    Some(target::parse(connection).ok()?.place())
}

/// Saves a connection, in place of those to the same place (upstream `upsertHostConnectionById`).
fn upsert(routes: &mut Vec<String>, route: String) {
    let place = route_place(&route);
    let at = routes.iter().position(|saved| route_place(saved) == place);
    routes.retain(|saved| route_place(saved) != place);
    routes.insert(at.unwrap_or(routes.len()), route);
}

fn read_offer(connection: &str) -> Option<(paseo_relay::Offer, Option<String>)> {
    paseo_relay::Offer::parse(connection)?.ok()
}

impl Saved {
    fn routes(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.connection).chain(&self.others)
    }

    /// Adds the way a pairing link leads (upstream `upsertHostConnectionInProfiles`), and `more`
    /// from registrations of the same daemon.
    fn pair(&mut self, offer: &paseo_relay::Offer, link: String, more: Vec<String>, replace: bool) {
        let same_daemon = self
            .host
            .server_id
            .0
            .as_ref()
            .is_none_or(|pinned| *pinned == offer.server_id);
        let place = route_place(&link);
        let keep = |route: String| {
            let route = match read_offer(&route) {
                Some((saved, _)) => (saved.key_hash() == offer.key_hash()
                    && saved.server_id == offer.server_id)
                    .then_some(route),
                // The password was for the daemon with the other key.
                None if replace => Some(target::without_credentials(&route)),
                None => Some(route),
            };
            route.filter(|route| route_place(route) != place)
        };
        // Only the new way takes the place of others. A name is there once, to remove it by.
        let own = self.routes().filter(|_| same_daemon).cloned();
        let mut names = std::collections::HashSet::new();
        let others = own.chain(more).filter_map(keep);
        self.others = others
            .filter(|route| names.insert(route_name(route)))
            .collect();
        self.connection = link;
        self.host.server_id.0 = Some(offer.server_id.clone());
    }

    fn joins(&self, first: &Self) -> bool {
        self.merge && self.host.source.id == first.host.source.id
    }

    /// Takes over the ways of another registration of the same daemon, which were tried (upstream
    /// `upsertHostConnectionInProfiles`).
    fn take(&mut self, other: Self) {
        let offer = other
            .routes()
            .find_map(|route| read_offer(route))
            .map(|(offer, _)| offer);
        let password = other
            .routes()
            .find_map(|route| target::parse(route).ok()?.password);
        let count = self.others.len();
        let mut routes: Vec<_> = self.routes().cloned().collect();
        routes.retain(|route| match (&offer, read_offer(route)) {
            (Some(offer), Some((saved, _))) => saved.key_hash() == offer.key_hash(),
            _ => true,
        });
        let replaced = routes.len() <= count;
        for route in &mut routes {
            if let Some(password) = &password {
                *route = target::with_password(route, password);
            } else if replaced {
                // The password was for the daemon with the other key.
                *route = target::without_credentials(route);
            }
        }
        for route in other.routes() {
            upsert(&mut routes, route.clone());
        }
        self.connection = routes.remove(0);
        self.others = routes;
        if self.host.label.0.is_none() {
            self.host.label = other.host.label;
        }
    }

    fn reset(&mut self) {
        self.host.status = if self.host.enabled {
            HostStatus::Connecting
        } else {
            HostStatus::Disabled
        };
        self.host.next_retry_at.0 = None;
    }
}

#[derive(Default)]
struct State {
    rows: Vec<Saved>,
    tasks: HashMap<String, JoinHandle<()>>,
    live: HashMap<String, Arc<LiveLink>>,
    /// The names of the connections that hosts are to move to.
    chosen: HashMap<String, String>,
    stopping: bool,
}

impl State {
    fn index(&self, id: &str) -> Result<usize, Error> {
        self.rows
            .iter()
            .position(|r| r.host.registration_id == id)
            .ok_or_else(|| error("host_unknown", "Unknown host registration"))
    }
    fn summary(&self, row: &Saved) -> ConnectedHost {
        let mut host = row.host.clone();
        let mut relays = row.routes().filter_map(|route| relay_identity(route));
        host.relay = relays.next().map(|mut relay| {
            let others: Vec<_> = relays.map(|other| other.connection_hash).collect();
            relay.other_connections = (!others.is_empty()).then_some(others);
            relay
        });
        if row.others.is_empty()
            && let Ok(target) = target::parse(&row.connection)
        {
            host.target_description = target.origin;
        }
        host.routes =
            (!row.others.is_empty()).then(|| row.routes().filter_map(|r| route_name(r)).collect());
        if let Some(link) = self.live.get(&host.registration_id) {
            host.version = link
                .version
                .clone()
                .map_or(OptionalNullable::Null, OptionalNullable::Value);
            host.permissions = link.permissions.clone();
            host.connected_at = host
                .last_online_at
                .0
                .clone()
                .map_or(OptionalNullable::Null, OptionalNullable::Value);
        }
        host
    }
    fn stop(&mut self, id: &str, code: &str) {
        if let Some(link) = self.live.remove(id) {
            link.close(error(code, "Host access was disabled, replaced or removed"));
        }
        if let Some(task) = self.tasks.remove(id) {
            task.abort();
        }
        self.chosen.remove(id);
    }
}

pub(crate) struct ConnectedHostsService {
    identity: HostDirectorySelf,
    route_slots: Arc<tokio::sync::Semaphore>,
    tls_config: Option<Arc<rustls::ClientConfig>>,
    ssh_program: PathBuf,
    liveness: link::LivenessTiming,
    version: Option<String>,
    path: PathBuf,
    load_failed: bool,
    state: Mutex<State>,
    changes: broadcast::Sender<Arc<HostDirectory>>,
    /// Tells the hosts that saved connections changed.
    rerouted: watch::Sender<()>,
}

fn load(path: &Path) -> Result<Vec<Saved>, ()> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(()),
    };
    let mut rows: Vec<Saved> = serde_json::from_slice(&data).map_err(|_| ())?;
    for row in &mut rows {
        row.reset();
        row.host.version = OptionalNullable::Missing;
        row.host.permissions = None;
        row.host.connected_at = OptionalNullable::Missing;
        row.host.relay = None;
        row.host.routes = None;
    }
    Ok(rows)
}

fn relay_identity(connection: &str) -> Option<HostRelayIdentity> {
    let (offer, _) = read_offer(connection)?;
    Some(HostRelayIdentity {
        key_fingerprint: offer.key_fingerprint(),
        key_hash: offer.key_hash(),
        connection_hash: offer.connection_hash(),
        other_connections: None,
        server_id: offer.server_id,
    })
}

/// `next` with what `saved` has to get in, when both lead to a daemon with the same key.
fn with_credentials_of(saved: &str, next: String) -> String {
    let (Some((old, old_password)), Some((mut offer, password))) =
        (read_offer(saved), read_offer(&next))
    else {
        return next;
    };
    if old.server_id != offer.server_id || old.key_hash() != offer.key_hash() {
        return next;
    }
    offer.protected |= old.protected;
    // An invitation is for an account of its own.
    let old_password = old_password.filter(|_| offer.invite.is_none());
    offer.uri(password.or(old_password).as_deref())
}

fn connection_target(connection: &str) -> Result<target::Target, Error> {
    let target = target::parse(connection)?;
    #[cfg(not(windows))]
    if target.pipe {
        return Err(link::pipe_unsupported());
    }
    Ok(target)
}

impl ConnectedHostsService {
    // DaemonServices is constructed on the startup blocking worker.
    pub(crate) fn new(
        home: &Path,
        info: &ServerInfoStatusPayload,
        tls_config: Option<Arc<rustls::ClientConfig>>,
        ssh_program: PathBuf,
    ) -> Arc<Self> {
        let path = home.join("hosts.json");
        let rows = load(&path);
        if rows.is_err() {
            tracing::warn!("Cannot read saved connected hosts");
        }
        Arc::new(Self {
            identity: HostDirectorySelf {
                server_id: info.server_id.as_str().into(),
                label: info
                    .hostname
                    .clone()
                    .unwrap_or_else(|| info.server_id.as_str().into()),
            },
            route_slots: Arc::new(tokio::sync::Semaphore::new(128)),
            tls_config,
            ssh_program,
            liveness: link::liveness_timing(home),
            version: info.version.clone(),
            path,
            load_failed: rows.is_err(),
            state: Mutex::new(State {
                rows: rows.unwrap_or_default(),
                ..Default::default()
            }),
            changes: broadcast::channel(128).0,
            rerouted: watch::channel(()).0,
        })
    }

    // Wait for startup recovery and the home lock before spawning long-lived links.
    pub(crate) async fn connect_saved(self: &Arc<Self>) {
        let mut state = self.state.lock().await;
        for index in 0..state.rows.len() {
            self.start(&mut state, index);
        }
    }

    pub(crate) async fn shutdown(&self) {
        let mut state = self.state.lock().await;
        state.stopping = true;
        for id in state.tasks.keys().cloned().collect::<Vec<_>>() {
            state.stop(&id, "host_offline");
        }
    }

    fn start(self: &Arc<Self>, state: &mut State, index: usize) {
        let row = &state.rows[index];
        if row.host.enabled {
            let id = row.host.registration_id.clone();
            let task = tokio::spawn(self.clone().run(id.clone()));
            state.tasks.insert(id, task);
        }
    }

    async fn writable(&self) -> Result<tokio::sync::MutexGuard<'_, State>, Error> {
        if self.load_failed {
            return Err(unexpected());
        }
        let state = self.state.lock().await;
        if state.stopping {
            return Err(error("host_offline", "Daemon is stopping"));
        }
        Ok(state)
    }

    // Serialize disk commits with link acceptance and publish only committed rows.
    async fn commit(&self, state: &mut State, rows: Vec<Saved>) -> Result<(), Error> {
        let path = self.path.clone();
        state.rows = tokio::task::spawn_blocking(move || {
            let data = serde_json::to_vec(&rows).map_err(|_| unexpected())?;
            paseo_core::write_private_file_atomic(&path, data).map_err(|_| unexpected())?;
            Ok::<_, Error>(rows)
        })
        .await
        .map_err(|_| unexpected())??;
        Ok(())
    }

    fn directory(&self, state: &State) -> HostDirectory {
        HostDirectory {
            self_host: self.identity.clone(),
            hosts: state.rows.iter().map(|r| state.summary(r)).collect(),
        }
    }
    fn changed(&self, state: &State) {
        if self.changes.receiver_count() > 0 {
            let _ = self.changes.send(Arc::new(self.directory(state)));
        }
    }

    pub(crate) async fn lookup(&self, id: &str) -> Result<(ConnectedHost, Arc<LiveLink>), Error> {
        let state = self.state.lock().await;
        let row = state
            .rows
            .iter()
            .find(|r| r.host.server_id.0.as_deref() == Some(id))
            .ok_or_else(|| error("host_unknown", format!("Unknown host {id}")))?;
        if !row.host.enabled {
            return Err(error(
                "host_disabled",
                format!("Enable host {id} before using it"),
            ));
        }
        if row.host.status != HostStatus::Online {
            return Err(row
                .host
                .error
                .0
                .clone()
                .unwrap_or_else(|| error("host_offline", format!("Host {id} is offline"))));
        }
        let link = state
            .live
            .get(&row.host.registration_id)
            .ok_or_else(|| error("host_offline", "Host is offline"))?;
        Ok((state.summary(row), link.clone()))
    }

    pub(crate) async fn list(self: &Arc<Self>, ctx: &SessionContext, p: HostsListRequestPayload) {
        if self.load_failed {
            return fail(ctx, p.request_id, "hosts.list.request", unexpected()).await;
        }
        let mut subscription_id = None;
        let mut start_observer = None;
        let mut displaced = Vec::new();
        let state = self.state.lock().await;
        if p.observe == Some(true) {
            let ids = match ctx.begin_subscription(&p.request_id, None) {
                Ok(ids) => ids,
                Err(message) => {
                    drop(state);
                    return fail(
                        ctx,
                        p.request_id,
                        "hosts.list.request",
                        error("invalid_message", message),
                    )
                    .await;
                }
            };
            let mut changes = self.changes.subscribe();
            let mut disconnect = ctx.disconnect_watch();
            let outbound = ctx.subscription_outbound(&ids.id);
            let id = ids.response_id.clone();
            subscription_id = Some(id.clone());
            let service = Arc::downgrade(self);
            // Buffer updates until the initial snapshot is in the session queue.
            let (start, ready) = tokio::sync::oneshot::channel();
            start_observer = Some(start);
            let task = tokio::spawn(async move {
                if ready.await.is_err() {
                    return;
                }
                loop {
                    let next = tokio::select! {
                        _ = disconnect.wait_for(|closed| *closed) => break,
                        next = changes.recv() => next,
                    };
                    let directory = match next {
                        Ok(snapshot) => (*snapshot).clone(),
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let Some(service) = service.upgrade() else {
                                break;
                            };
                            let state = service.state.lock().await;
                            changes = service.changes.subscribe();
                            service.directory(&state)
                        }
                    };
                    if !outbound
                        .send_session(SessionOutboundMessage::HostsChanged {
                            payload: Box::new(HostsChangedPayload {
                                subscription_id: id.clone(),
                                directory,
                            }),
                        })
                        .await
                    {
                        break;
                    }
                }
            });
            displaced = ctx.register_subscription(
                "hosts",
                ids,
                Box::new(move || {
                    Box::pin(async move {
                        task.abort();
                    })
                }),
            );
        }
        let directory = self.directory(&state);
        drop(state);
        for release in displaced {
            release().await;
        }
        let sent = ctx
            .send_session(SessionOutboundMessage::HostsListResponse {
                payload: Box::new(HostsListResponsePayload {
                    request_id: p.request_id,
                    directory,
                    subscription_id,
                }),
            })
            .await;
        if let (true, Some(start)) = (sent, start_observer) {
            let _ = start.send(());
        }
    }

    pub(crate) async fn add(self: &Arc<Self>, ctx: &SessionContext, p: HostsAddRequestPayload) {
        match self.insert(ctx.hosts.source(), p.input).await {
            Ok(host) => {
                ctx.send_session(SessionOutboundMessage::HostsAddResponse {
                    payload: Box::new(HostsAddResponsePayload {
                        request_id: p.request_id,
                        host,
                    }),
                })
                .await;
            }
            Err(e) => fail(ctx, p.request_id, "hosts.add.request", e).await,
        }
    }

    async fn insert(
        self: &Arc<Self>,
        source_id: &str,
        input: HostsAddInput,
    ) -> Result<ConnectedHost, Error> {
        let mut state = self.writable().await?;
        let target = connection_target(&input.connection)?;
        let source = HostSource {
            id: source_id.to_owned(),
            key: input
                .source_key
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
        };
        let metadata = input.metadata.unwrap_or_default();
        if let Some(row) = state.rows.iter().find(|r| r.host.source == source) {
            if row.connection == input.connection
                && row.host.label.0 == input.label
                && row.host.metadata == metadata
            {
                return Ok(state.summary(row));
            }
            return Err(error(
                "source_conflict",
                "This source key already exists. Update its registration explicitly.",
            ));
        }
        let index = state.rows.len();
        if index >= 128 {
            return Err(error(
                "resource_limit",
                "Remove a host before adding another (limit 128)",
            ));
        }
        let host = ConnectedHost {
            registration_id: format!("hst_{}", Uuid::new_v4()),
            source,
            metadata,
            server_id: RequiredNullable(None),
            label: RequiredNullable(input.label),
            enabled: true,
            status: HostStatus::Connecting,
            target_description: target.name(),
            last_online_at: RequiredNullable(None),
            next_retry_at: RequiredNullable(None),
            error: RequiredNullable(None),
            version: OptionalNullable::Missing,
            permissions: None,
            connected_at: OptionalNullable::Missing,
            relay: None,
            routes: None,
        };
        let mut rows = state.rows.clone();
        rows.push(Saved {
            host,
            connection: input.connection,
            others: Vec::new(),
            merge: input.merge == Some(true),
        });
        self.commit(&mut state, rows).await?;
        self.start(&mut state, index);
        self.changed(&state);
        Ok(state.summary(&state.rows[index]))
    }

    /// Has the registration at `first` take over the one at `index`, whose task ends with it.
    async fn join(
        self: &Arc<Self>,
        state: &mut State,
        mut first: usize,
        index: usize,
    ) -> Result<(), Error> {
        let mut rows = state.rows.clone();
        let other = rows.remove(index);
        let gone = other.host.registration_id.clone();
        let mut added = route_name(&other.connection);
        if index < first {
            // The older one answered last. Its place in the list stays, and so does the session.
            let row = rows.remove(first - 1);
            rows.insert(index, row);
            first = index;
            added = None;
        }
        let row = &mut rows[first];
        row.take(other);
        let id = row.host.registration_id.clone();
        // A session that goes on stays until the added connection takes its place.
        let live = state.live.contains_key(&id);
        if !live {
            row.reset();
            row.host.error.0 = None;
        }
        self.commit(state, rows).await?;
        state.tasks.remove(&gone);
        if live {
            state.chosen.extend(added.map(|name| (id, name)));
            self.rerouted.send_replace(());
        } else {
            state.stop(&id, "host_offline");
            self.start(state, first);
        }
        self.changed(state);
        Ok(())
    }

    fn manages(&self, ctx: &SessionContext, row: &Saved) -> bool {
        row.host.source.id == ctx.hosts.source()
            || ctx.has_any_permission(&[DaemonPermission::AccessManage])
    }

    pub(crate) async fn update(
        self: &Arc<Self>,
        ctx: &SessionContext,
        p: HostsUpdateRequestPayload,
    ) {
        match self.patch(ctx, &p.registration_id, p.patch).await {
            Ok(host) => {
                ctx.send_session(SessionOutboundMessage::HostsUpdateResponse {
                    payload: Box::new(HostsUpdateResponsePayload {
                        request_id: p.request_id,
                        host,
                    }),
                })
                .await;
            }
            Err(e) => fail(ctx, p.request_id, "hosts.update.request", e).await,
        }
    }

    async fn patch(
        self: &Arc<Self>,
        ctx: &SessionContext,
        id: &str,
        mut p: HostsUpdatePatch,
    ) -> Result<ConnectedHost, Error> {
        let replace = p.replace_identity == Some(true);
        // All ways to a host share its password, and an invitation makes it obsolete.
        let link = p.connection.as_deref().filter(|_| p.pairing == Some(true));
        let password = match link.and_then(read_offer) {
            Some((_, Some(password))) => Some(Some(password)),
            Some((offer, None)) if offer.invite.is_some() => Some(None),
            _ => None,
        };
        let mut state = self.writable().await?;
        let mut index = state.index(id)?;
        if p.pairing == Some(true)
            && let Some(connection) = &mut p.connection
            && self.manages(ctx, &state.rows[index])
        {
            let before: Vec<_> = state.rows[index].routes().cloned().collect();
            let pinned = state.rows[index].host.server_id.0.clone();
            let pinned = pinned.filter(|_| !replace);
            if !replace {
                for route in &before {
                    *connection = with_credentials_of(route, std::mem::take(connection));
                }
            }
            // It takes a while, and the other hosts go on meanwhile.
            drop(state);
            *connection = self.try_pairing(id, connection, pinned.as_deref()).await?;
            state = self.writable().await?;
            index = state.index(id)?;
            if !state.rows[index].routes().eq(&before) {
                return Err(error(
                    "host_changed",
                    "The host was changed meanwhile. Try again.",
                ));
            }
        }
        // The same daemon may be registered twice, for example directly and over a relay.
        let server = p.connection.as_deref().filter(|_| p.pairing == Some(true));
        let server = server
            .and_then(read_offer)
            .map(|(offer, _)| offer.server_id);
        let source = &state.rows[index].host.source.id;
        let duplicates: Vec<_> = state
            .rows
            .iter()
            .filter(|row| {
                server.is_some()
                    && row.host.server_id.0 == server
                    && row.host.source.id == *source
                    && row.host.registration_id != id
            })
            .cloned()
            .collect();
        let live = state.live.contains_key(id);
        let mut rows = state.rows.clone();
        let row = &mut rows[index];
        let mut restart = p.connection.is_some() || p.enabled.is_some() || replace;
        if (p.connection.is_some() || p.metadata.is_some() || p.remove_route.is_some() || replace)
            && !self.manages(ctx, row)
        {
            return Err(error(
                "permission_denied",
                "Only the source or access manager can replace its connection and metadata",
            ));
        }
        if replace && p.connection.is_none() {
            return Err(error(
                "invalid_connection",
                "Identity replacement requires a replacement connection",
            ));
        }
        if let Some(connection) = p.connection {
            let target = connection_target(&connection)?;
            let used = row.host.target_description.clone();
            let used = |row: &Saved| {
                let mut routes = row.routes();
                routes
                    .find(|route| route_name(route).as_ref() == Some(&used))
                    .cloned()
            };
            let before = used(row);
            row.host.target_description = target.name();
            if let Some(offer) = target.relay.filter(|_| p.pairing == Some(true)) {
                let more = duplicates.iter().flat_map(|row| row.routes().cloned());
                row.pair(&offer, connection, more.collect(), replace);
                for route in &mut row.others {
                    *route = match &password {
                        Some(Some(password)) => target::with_password(route, password),
                        Some(None) => target::without_invite(route),
                        None => continue,
                    };
                }
                if row.host.label.0.is_none() {
                    row.host.label.0 = duplicates.iter().find_map(|row| row.host.label.0.clone());
                }
                // Another way leaves the session alone that goes on over the one in use (upstream
                // `updateHost`).
                let stays = live && !replace && p.enabled != Some(false);
                if stays && before.is_some() && used(row) == before {
                    restart = false;
                    row.host.target_description =
                        before.as_deref().and_then(route_name).unwrap_or_default();
                }
            } else {
                row.connection = connection;
                row.others.clear();
                if replace {
                    row.host.server_id.0 = None;
                }
            }
        }
        if let Some(name) = p.remove_route {
            let mut routes: Vec<_> = row.routes().cloned().collect();
            routes.retain(|route| route_name(route).as_ref() != Some(&name));
            if routes.is_empty() {
                return Err(error(
                    "invalid_connection",
                    "This is the only connection of the host. Remove the host instead.",
                ));
            }
            row.connection = routes.remove(0);
            row.others = routes;
            if row.host.target_description == name {
                row.host.target_description = route_name(&row.connection).unwrap_or_default();
                restart = true;
            }
        }
        if let Some(enabled) = p.enabled {
            row.host.enabled = enabled;
        }
        if let Some(metadata) = p.metadata {
            row.host.metadata = metadata;
        }
        match p.label {
            OptionalNullable::Missing => (),
            OptionalNullable::Null => row.host.label.0 = None,
            OptionalNullable::Value(label) => row.host.label.0 = Some(label),
        }
        if restart {
            row.reset();
            row.host.error.0 = None;
        }
        let enabled = row.host.enabled;
        let merged: Vec<_> = duplicates
            .into_iter()
            .map(|row| row.host.registration_id)
            .collect();
        rows.retain(|row| !merged.contains(&row.host.registration_id));
        self.commit(&mut state, rows).await?;
        for id in &merged {
            state.stop(id, "host_offline");
        }
        index = state.index(id)?;
        if restart {
            state.stop(
                id,
                if enabled {
                    "host_offline"
                } else {
                    "host_disabled"
                },
            );
            self.start(&mut state, index);
        }
        self.rerouted.send_replace(());
        self.changed(&state);
        Ok(state.summary(&state.rows[index]))
    }

    pub(crate) async fn remove(&self, ctx: &SessionContext, p: HostsRemoveRequestPayload) {
        let result=async{
            let mut state=self.writable().await?;
            let index=state.index(&p.registration_id)?;
            if !self.manages(ctx,&state.rows[index]){return Err(error("permission_denied","Only the source or access manager can remove this host. Disable it to stop access."))}
            let mut rows=state.rows.clone();
            rows.remove(index);
            self.commit(&mut state,rows).await?;
            state.stop(&p.registration_id,"host_unknown");
            self.changed(&state);
            Ok(())
        }.await;
        match result {
            Ok(()) => {
                ctx.send_session(SessionOutboundMessage::HostsRemoveResponse {
                    payload: Box::new(HostsRemoveResponsePayload {
                        request_id: p.request_id,
                    }),
                })
                .await;
            }
            Err(e) => fail(ctx, p.request_id, "hosts.remove.request", e).await,
        }
    }
}

async fn fail(ctx: &SessionContext, id: String, kind: &str, e: Error) {
    ctx.send_rpc_error(id, Some(kind.into()), e.message, Some(e.code))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(routes: &[&str]) -> Saved {
        serde_json::from_value(serde_json::json!({
            "registrationId": "hst", "source": {"id": "cli", "key": "k"}, "metadata": {},
            "serverId": "srv", "label": null, "enabled": true, "status": "online",
            "targetDescription": "", "lastOnlineAt": null, "nextRetryAt": null, "error": null,
            "connection": routes[0], "others": routes[1..],
        }))
        .unwrap()
    }

    fn relay(key: &str, password: Option<&str>) -> String {
        let uri = format!("relay://relay.example:443/srv?key={key}");
        read_offer(&uri).expect("an address").0.uri(password)
    }

    #[test]
    fn a_host_takes_over_the_ways_of_another_registration() {
        let old = relay("a", Some("old"));
        let mut host = saved(&[&old, "tcp://a:1?password=old"]);
        host.take(saved(&["tcp://b:1"]));
        assert_eq!(host.connection, old);
        assert_eq!(host.others, ["tcp://a:1?password=old", "tcp://b:1"]);
        // One address is saved once, and a new password is good for all.
        host.take(saved(&["tcp://a:1?password=new"]));
        assert_eq!(host.connection, relay("a", Some("new")));
        assert_eq!(
            host.others,
            ["tcp://a:1?password=new", "tcp://b:1?password=new"]
        );
        // Another key is another identity, which the password was not for.
        let next = relay("b", None);
        host.take(saved(&[&next]));
        assert_eq!(host.connection, "tcp://a:1");
        assert_eq!(host.others, ["tcp://b:1", &next]);
        // TLS is a setting of the address, and a user is not.
        host.take(saved(&["tcp://a:1?ssl=true"]));
        assert_eq!(host.connection, "tcp://a:1?ssl=true");
        assert_eq!(host.others.len(), 2);
        host.take(saved(&["ssh://alice@a"]));
        host.take(saved(&["ssh://bob@a"]));
        assert_eq!(host.others[2..], ["ssh://alice@a", "ssh://bob@a"]);
        let names: std::collections::BTreeSet<_> =
            host.routes().map(|route| route_name(route)).collect();
        assert_eq!(names.len(), 5);
        // What was saved twice is saved once when it is added again. Another way leaves it.
        let twice = saved(&["tcp://a:1", "tcp://b:1", "tcp://a:1?ssl=true"]);
        let mut host = twice.clone();
        host.take(saved(&["tcp://a:1?ssl=true"]));
        assert_eq!(host.connection, "tcp://a:1?ssl=true");
        assert_eq!(host.others, ["tcp://b:1"]);
        let mut host = twice;
        let (offer, _) = read_offer(&next).unwrap();
        let more = ["tcp://c:1?ssl=true", "tcp://c:1", "tcp://b:1"];
        host.pair(&offer, next.clone(), more.map(String::from).to_vec(), false);
        assert_eq!(host.connection, next);
        assert_eq!(
            host.others,
            [
                "tcp://a:1",
                "tcp://b:1",
                "tcp://a:1?ssl=true",
                "tcp://c:1?ssl=true",
                "tcp://c:1"
            ]
        );
    }
}
