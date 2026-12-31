//! The usage of a host that was picked in the usage settings but is not the shown one. A client of
//! its own reads it, as often as that of the shown host.
use super::*;
use crate::state::{HostUsagePart, USAGE_SETTING};
use paseo_client::ClientError;

/// How long a host that hung up rests before it is tried again.
const RETRY: Duration = Duration::from_secs(5);

/// Whose usage the window wants besides that of the shown host.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum UsageWatch {
    /// Follows this host from now on, and no other.
    Host(Option<String>),
    /// Reads the followed host again.
    Refresh { force: bool },
}

/// The followed host, if there is one.
#[derive(Default)]
pub(super) struct Watch(Option<(tokio_mpsc::UnboundedSender<bool>, tokio::task::AbortHandle)>);

impl Watch {
    pub(super) fn set(
        &mut self,
        watch: UsageWatch,
        tasks: &mut JoinSet<()>,
        connector: &ComposerConnector,
        events: &Sender<BridgeEvent>,
        waker: &BridgeWaker,
    ) {
        let host = match watch {
            UsageWatch::Host(host) => host,
            UsageWatch::Refresh { force } => {
                if let Some((refresh, _)) = &self.0 {
                    let _ = refresh.send(force);
                }
                return;
            }
        };
        if let Some((_, task)) = self.0.take() {
            task.abort();
        }
        self.0 = host.map(|host| {
            let (refresh, requests) = tokio_mpsc::unbounded_channel();
            let (connector, events) = (connector.clone(), events.clone());
            let waker = waker.clone();
            let task = tasks.spawn(async move {
                let tell = |event| {
                    emit(&events, &waker, event);
                };
                follow(&connector, &host, requests, tell).await;
            });
            (refresh, task)
        });
    }
}

async fn follow(
    connector: &ComposerConnector,
    server_id: &str,
    mut refresh: tokio_mpsc::UnboundedReceiver<bool>,
    tell: impl Fn(BridgeEvent),
) {
    loop {
        match host_live_client(connector, server_id).await {
            Ok(mut client) => {
                // Whatever ended the connection, the next one starts over.
                let _ = read(&mut client, server_id, &connector.lang, &mut refresh, &tell).await;
                client.close().await;
            }
            Err(error) => tell(BridgeEvent::HostUsage {
                server_id: server_id.to_owned(),
                part: HostUsagePart::Failed(error),
            }),
        }
        time::sleep(RETRY).await;
    }
}

/// Reads the usage on time, on request and as the host changes it, until the connection is lost.
async fn read(
    client: &mut DaemonClient,
    server_id: &str,
    lang: &LangHandle,
    refresh: &mut tokio_mpsc::UnboundedReceiver<bool>,
    tell: &impl Fn(BridgeEvent),
) -> Result<(), ClientError> {
    let tell_part = |part| {
        let server_id = server_id.to_owned();
        tell(BridgeEvent::HostUsage { server_id, part });
    };
    let tell_config = |config, read_at| {
        tell(BridgeEvent::ManagerConfigChanged {
            server_id: server_id.to_owned(),
            config,
            read_at,
        });
    };
    let supported = client.supports_usage_reports();
    let setting = setup::supports(client, USAGE_SETTING);
    tell_part(HostUsagePart::Found { supported, setting });
    let pushes = [
        SessionEventSubscription::StatusUsageReportChanged,
        SessionEventSubscription::StatusDaemonConfigChanged,
    ];
    match client.observe_events(&pushes, None).await {
        // A legacy host sends its statuses without being asked.
        Ok(_) | Err(ClientError::Rpc { .. }) => {}
        Err(error) => return Err(error),
    }
    if setting {
        let read_at = Some(Instant::now());
        if let Ok(config) = client.get_daemon_config().await
            && let Ok(config) = serde_json::to_value(config)
        {
            tell_config(config, read_at);
        }
    }
    let mut requests = SidebarRequests::new(lang.clone());
    requests.legacy_usage = !client.supports_usage_sources();
    let mut due = time::Instant::now();
    loop {
        let force = tokio::select! {
            Some(force) = refresh.recv(), if supported => force,
            () = time::sleep_until(due), if supported => false,
            message = client.next_session_message() => {
                if let Ok(SessionOutboundMessage::OtherStatus { payload }) = &message
                    && payload.status == "daemon_config_changed"
                    && let Some(config) = payload.fields.get("config")
                {
                    tell_config(config.clone(), None);
                }
                let events = match message {
                    Ok(message) => requests.observe(&message).map(|observed| observed.events),
                    Err(error) => match sidebar_rejection(lang.get(), &mut requests, error) {
                        Ok(event) => Some(vec![event]),
                        // It answers nothing that was asked here.
                        Err(ClientError::Rpc { .. } | ClientError::InvalidResponse { .. }) => None,
                        Err(error) => return Err(error),
                    },
                };
                for event in events.into_iter().flatten() {
                    tell_part(match event {
                        BridgeEvent::UsageReports { reports, complete } => {
                            HostUsagePart::Reports { reports, complete }
                        }
                        BridgeEvent::UsageFailed { message } => {
                            due = time::Instant::now() + USAGE_RETRY_INTERVAL;
                            HostUsagePart::Failed(message)
                        }
                        _ => continue,
                    });
                }
                continue;
            }
        };
        due = time::Instant::now() + USAGE_POLL_INTERVAL;
        if force || !requests.usage_pending() {
            client.send(requests.usage_request(force)).await?;
        }
    }
}
