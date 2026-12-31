//! The usage of a connected host that was picked in the settings of the usage popover, while the
//! window shows the manager.

use crate::select_host::{OFFLINE_CONFIG, WAIT, pump_until, shutdown_test_host, test_tokio};
use crate::upstream_manager::{connect_as_the_app, register};
use crate::{interop, offline_daemon};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use paseo_daemon::{
    ClaudeCredentials, ClaudeHttpResponse, ClaudeUsageBackend, DaemonConfig, DaemonHandle,
    DaemonIntegrations,
};
use paseo_desktop::bridge::{self, BridgeCommand, BridgeOptions};
use paseo_desktop::state::State;
use paseo_desktop::test_support as support;
use paseo_desktop::view;
use paseo_desktop_app::InProcessDaemonLauncher;
use paseo_protocol::HostStatus;
use rune::{Env, Runtime};
use serde_json::json;

/// A made-up Claude login that used `percent` of its limit, one more with every read.
struct Login {
    percent: AtomicUsize,
}

impl ClaudeUsageBackend for Login {
    fn read_credentials(&self) -> Option<ClaudeCredentials> {
        Some(ClaudeCredentials {
            access_token: "test-token".into(),
            account_uuid: Some("account".into()),
            organization_uuid: Some("organization".into()),
            route: r#"{"store":"claude","path":"/fake/.credentials.json"}"#.into(),
            ..ClaudeCredentials::default()
        })
    }

    fn fetch(&self, path: &str, _token: &str) -> Result<ClaudeHttpResponse, String> {
        let body = match path {
            "usage" => {
                let percent = self.percent.fetch_add(1, Ordering::SeqCst);
                json!({"five_hour": {"utilization": percent}})
            }
            _ => json!({"account": {"email": "test@example.org"}}),
        };
        Ok(ClaudeHttpResponse {
            status: 200,
            body: body.to_string(),
            retry_after: None,
        })
    }
}

fn integrations(home: &Path, percent: usize) -> DaemonIntegrations {
    std::fs::write(home.join("config.json"), OFFLINE_CONFIG).expect("daemon config");
    DaemonIntegrations {
        claude_usage: Arc::new(Login {
            percent: percent.into(),
        }),
        ..offline_daemon::integrations_for(home)
    }
}

async fn start_peer(home: &Path) -> DaemonHandle {
    let config = DaemonConfig {
        paseo_home: home.to_owned(),
        listen: "0".to_owned(),
    };
    paseo_daemon::start_daemon_with_integrations(config, integrations(home, 34))
        .await
        .expect("peer daemon")
}

struct Window {
    rt: Runtime<State>,
    started: Instant,
    commands: Sender<BridgeCommand>,
    done: Receiver<()>,
}

impl Window {
    /// Opens the usage popover of a window on the daemon of `options`.
    fn open(options: BridgeOptions) -> Self {
        let handle = bridge::spawn(options, Arc::new(|| {})).expect("bridge thread should start");
        let mut state = State::default();
        support::enter_live_mode(&mut state);
        support::attach_bridge(&mut state, handle.commands.clone(), handle.events);
        // The way back from the settings leaves out the first-run setup.
        support::open_settings(&mut state);
        let mut window = Self {
            rt: Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0)),
            started: Instant::now(),
            commands: handle.commands,
            done: handle.done,
        };
        window.rt.frame(0.0);
        window.rt.click("settings-back");
        // Without a workspace, the first directory closes whatever is open.
        window.wait("the workspaces", |rt| support::directory_loaded(&rt.state));
        window.rt.click("sidebar-usage-row");
        window
    }

    fn wait(&mut self, what: &str, ready: impl FnMut(&Runtime<State>) -> bool) {
        pump_until(&mut self.rt, self.started, what, ready);
    }

    /// Shows the only source. It starts hidden, as its provider is off in the test daemons.
    fn choose_source(&mut self) {
        self.wait("the hidden usage", |rt| {
            rt.find("usage-all-hidden").is_some()
        });
        self.rt.click("usage-choose-sources");
        self.rt.click("usage-options-sources");
        let elements = self.rt.elements();
        let mut keys = elements.iter().filter_map(|el| el.key.as_deref());
        let source = keys.find(|key| key.starts_with("usage-source-toggle-"));
        self.rt.click(source.expect("the source"));
        // The menu stays open for the next one. A press outside it closes it.
        assert!(self.rt.find("usage-options-sources").is_some());
        self.rt.click("usage-refresh");
        assert!(self.rt.find("usage-options-sources").is_none());
    }

    /// Waits until the popover and the sidebar show this usage.
    fn wait_for_usage(&mut self, percent: usize) {
        let summary = format!("{percent}%");
        let detail = format!("{summary} 使用済み");
        self.wait(&detail, |rt| shows(rt, &detail) && shows(rt, &summary));
    }

    fn close(self) {
        let shutdown = self.commands.send(BridgeCommand::Shutdown);
        shutdown.expect("shut down the bridge");
        self.done.recv_timeout(WAIT).expect("bridge should stop");
    }
}

fn shows(rt: &Runtime<State>, wanted: &str) -> bool {
    let elements = rt.elements();
    elements.iter().any(|el| el.text.as_deref() == Some(wanted))
}

#[test]
fn the_popover_shows_the_usage_of_the_picked_host() {
    let tokio = test_tokio();
    let home = tempfile::tempdir().expect("manager home");
    let peer_home = tempfile::tempdir().expect("peer home");
    let peer = tokio.block_on(start_peer(peer_home.path()));
    let launcher = InProcessDaemonLauncher::new(integrations(home.path(), 12));
    let mut window = Window::open(BridgeOptions {
        daemon_launcher: Arc::new(launcher),
        ..BridgeOptions::for_home(home.path(), true)
    });
    window.choose_source();
    window.wait_for_usage(12);

    let shown = support::displayed_host_id(&window.rt.state);
    let address = peer.local_addr().to_string();
    window
        .rt
        .update(|state, _| support::add_host(state, address, "Peer"));
    let mut peer_id = String::new();
    window.wait("the peer online", |rt| {
        assert_eq!(support::host_error(&rt.state), None);
        let mut hosts = rt.state.connected_hosts.iter();
        let peer = hosts.find(|host| host.status == HostStatus::Online);
        peer_id = peer
            .and_then(|host| host.server_id.0.clone())
            .unwrap_or_default();
        !peer_id.is_empty()
    });
    window.rt.click("usage-options-menu");
    window.rt.click("usage-options-host");
    window.rt.click(&format!("usage-options-host-{peer_id}"));
    window.wait_for_usage(34);
    assert!(shows(&window.rt, "Peer"));
    window.rt.click("usage-refresh");
    window.wait_for_usage(35);
    assert_eq!(support::displayed_host_id(&window.rt.state), shown);

    // Without the peer, the usage of the shown host is back.
    tokio.block_on(shutdown_test_host(peer));
    window.wait_for_usage(12);
    window.close();
}

/// The manager is asked for its usage only once its checks are off, so that it never looks for a
/// login of the user.
#[test]
fn an_upstream_manager_passes_on_the_usage_of_a_host() {
    let Some((home, manager, _)) = interop::upstream() else {
        return;
    };
    let tokio = test_tokio();
    let peer_home = tempfile::tempdir().expect("peer home");
    let (peer, mut admin, registration, peer_id) = tokio.block_on(async {
        let peer = start_peer(peer_home.path()).await;
        let mut admin = connect_as_the_app(&manager, &home).await;
        let (registration, id) = register(&mut admin, &peer.local_addr().to_string()).await;
        (peer, admin, registration, id)
    });
    let options = |usage_reports| BridgeOptions {
        daemon_launcher: offline_daemon::launcher(),
        usage_reports,
        ..BridgeOptions::for_home(&home, false)
    };
    let mut window = Window::open(options(false));
    window.rt.click("usage-options-menu");
    window.wait("the usage checks", |rt| {
        let elements = rt.elements();
        let mut switches = elements.iter().filter(|el| el.focusable);
        switches.any(|el| el.key.as_deref() == Some("usage-check"))
    });
    window.rt.click("usage-check");
    window.wait("no usage checks", |rt| rt.find("usage-turn-on").is_some());
    window.close();
    let config = tokio.block_on(admin.get_daemon_config());
    let config = config.expect("the manager's config");
    assert_eq!(config.extra["usage"]["enabled"], false);

    let mut window = Window::open(options(true));
    window.wait("the manager without usage checks", |rt| {
        rt.find("usage-turn-on").is_some() && rt.find("usage-popover-host").is_some()
    });
    window.rt.click("usage-options-menu");
    window.rt.click("usage-options-host");
    window.rt.click(&format!("usage-options-host-{peer_id}"));
    window.choose_source();
    window.wait_for_usage(34);
    window.rt.click("usage-refresh");
    window.wait_for_usage(35);
    window.close();

    tokio.block_on(async {
        let removed = admin.hosts_remove(&registration).await;
        removed.expect("remove the host");
        shutdown_test_host(peer).await;
    });
}
