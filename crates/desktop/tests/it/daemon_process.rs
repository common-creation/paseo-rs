//! The daemon that the app starts in a process of its own.
use crate::offline_daemon;
use paseo_client::{DaemonClient, new_request_id, read_running_lock};
use paseo_core::pid_lock::PidLockInfo;
use paseo_daemon::DaemonConfig;
use paseo_desktop::bridge::{BridgeCommand, BridgeEvent, BridgeHandle, BridgeOptions, spawn};
use paseo_desktop::daemon_host::request_stop;
use paseo_desktop::state::ConnectionStatus;
use paseo_desktop_app::ProcessDaemonLauncher;
use std::path::Path;
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

/// A daemon home and the user home of its process.
pub(crate) struct Homes {
    paseo: tempfile::TempDir,
    pub(crate) user: tempfile::TempDir,
}

impl Homes {
    pub(crate) fn new() -> Self {
        let homes = Self {
            paseo: tempfile::tempdir().unwrap(),
            user: tempfile::tempdir().unwrap(),
        };
        let config =
            r#"{"daemon":{"listen":"0"},"agents":{"providers":{"claude":{"enabled":false}}}}"#;
        std::fs::write(homes.path().join("config.json"), config).unwrap();
        homes
    }

    pub(crate) fn path(&self) -> &Path {
        self.paseo.path()
    }

    pub(crate) fn options(&self) -> BridgeOptions {
        let user = |name: &str| self.user.path().join(name).to_string_lossy().into_owned();
        let env = [
            ("HOME", user("")),
            ("CLAUDE_CONFIG_DIR", user("claude")),
            ("CODEX_HOME", user("codex")),
            ("OPENCODE_CONFIG_DIR", user("opencode")),
            ("XDG_CONFIG_HOME", user("config")),
        ];
        BridgeOptions {
            daemon_launcher: Arc::new(
                ProcessDaemonLauncher::new(env!("CARGO_BIN_EXE_paseo-desktop").into())
                    .with_env(env.map(|(name, value)| (name.to_owned(), value))),
            ),
            usage_reports: false,
            ..BridgeOptions::for_home(self.path(), true)
        }
    }

    pub(crate) fn lock(&self) -> Option<PidLockInfo> {
        read_running_lock(self.path()).ok()
    }

    fn stop_daemon(&self) {
        let Some(lock) = self.lock() else { return };
        let endpoint = lock.owner_endpoint.or(lock.listen).unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(request_stop(&endpoint, self.path(), false, WAIT))
            .unwrap();
        let end = Instant::now() + WAIT;
        while self.lock().is_some() {
            assert!(Instant::now() < end, "the daemon goes on");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

// No failed test leaves a daemon behind.
impl Drop for Homes {
    fn drop(&mut self) {
        if let Some(lock) = self.lock()
            && lock.pid != u64::from(std::process::id())
        {
            let _ = paseo_core::process::signal_process(lock.pid as u32, true);
        }
    }
}

fn wait_for(bridge: &BridgeHandle, done: impl Fn(&ConnectionStatus) -> bool) {
    let end = Instant::now() + WAIT;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match bridge.events.recv_timeout(left).unwrap() {
            BridgeEvent::ConnectionChanged(status) if done(&status) => return,
            _ => {}
        }
    }
}

pub(crate) fn connect(options: BridgeOptions) -> BridgeHandle {
    let bridge = spawn(options, Arc::new(|| {})).unwrap();
    wait_for(&bridge, |status| {
        matches!(status, ConnectionStatus::Connected { .. })
    });
    bridge
}

#[test]
fn the_daemon_runs_in_a_process_of_its_own_and_stops_with_the_app() {
    let homes = Homes::new();
    let bridge = connect(homes.options());
    let lock = homes.lock().unwrap();
    assert_ne!(lock.pid, u64::from(std::process::id()));
    assert_eq!(lock.desktop_managed, Some(true));
    assert!(bridge.shutdown(WAIT));
    assert!(homes.lock().is_none());
    let log = std::fs::read_to_string(homes.path().join("daemon.log")).unwrap();
    assert!(log.contains("listening on"), "{log}");
    assert!(log.ends_with("daemon stopped\n"), "{log}");
}

/// Finder and the Dock start the app with a `PATH` that has neither Homebrew nor a node manager.
#[cfg(unix)]
#[test]
fn the_daemon_finds_node_and_gh_on_the_path_of_the_login_shell() {
    use paseo_protocol::{
        NonEmptyString, PluginDirectoryInstallRequestPayload, SessionInboundMessage,
        WorkspaceGithubSearchRepositoriesRequestPayload,
    };
    use std::os::unix::fs::PermissionsExt;

    let script = |path: &Path, body: &str| {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    // The environment of the login shell is process-wide.
    if !crate::isolated::in_child(
        "daemon_process::the_daemon_finds_node_and_gh_on_the_path_of_the_login_shell",
        |command, root| {
            let bin = root.join("bin");
            std::fs::create_dir(&bin).unwrap();
            for program in ["node", "gh"] {
                script(&bin.join(program), "touch \"$0.started\"; exit 1");
            }
            let shell = root.join("shell");
            script(
                &shell,
                &format!(
                    "PATH='{}':$PATH; export PATH\nfor last; do :; done\neval \"$last\"",
                    bin.display()
                ),
            );
            command
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("SHELL", shell)
                .env("PASEO_TEST_BIN", bin)
                .env_remove("PASEO_NODE_BIN");
        },
    ) {
        return;
    }

    let bin = std::path::PathBuf::from(std::env::var_os("PASEO_TEST_BIN").unwrap());
    let dump = vec![
        env!("CARGO_BIN_EXE_paseo-desktop").into(),
        "--paseo-print-shell-env".into(),
    ];
    assert!((paseo_desktop_app::shell_env_hooks().load)(dump));

    let homes = Homes::new();
    let config = homes.path().join("config.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    value["pluginsEnabled"] = true.into();
    std::fs::write(&config, value.to_string()).unwrap();
    let plugin = homes.user.path().join("node-plugin");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(
        plugin.join("paseo-plugin.json"),
        r#"{"id":"node-plugin","requirements":{"paseo":">=0.22.0"}}"#,
    )
    .unwrap();
    // An import from node:* routes the plugin to the Node host.
    std::fs::write(
        plugin.join("index.server.ts"),
        "import { existsSync } from \"node:fs\";\nexistsSync(\".\");\nexport default () => {};\n",
    )
    .unwrap();

    let bridge = connect(homes.options());
    let lock = homes.lock().unwrap();
    let endpoint = lock.owner_endpoint.or(lock.listen).unwrap();
    let replies = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let identity = paseo_client::ClientIdentity::new(
            paseo_protocol::ClientType::Browser,
            "daemon-process-test",
            "0",
            "daemon-process-test-client-id",
        );
        let mut client = DaemonClient::connect(&endpoint, homes.path(), WAIT, &identity)
            .await
            .unwrap();
        // The programs fail, so only whether they were started counts.
        let id = new_request_id();
        let install = PluginDirectoryInstallRequestPayload {
            request_id: id.clone(),
            path: NonEmptyString::new(plugin.to_string_lossy().into_owned()).unwrap(),
            id: None,
        };
        let install = SessionInboundMessage::PluginDirectoryInstall(Box::new(install));
        let installed = client.request(install, &id).await;
        let id = new_request_id();
        let search = WorkspaceGithubSearchRepositoriesRequestPayload {
            request_id: id.clone(),
            query: "paseo".into(),
            limit: None,
        };
        let search = SessionInboundMessage::WorkspaceGithubSearchRepositories(Box::new(search));
        let found = client.request(search, &id).await;
        client.close().await;
        format!("{installed:?}\n{found:?}")
    });
    for program in ["node", "gh"] {
        assert!(
            bin.join(format!("{program}.started")).is_file(),
            "{program} was not started\n{replies}"
        );
    }
    assert!(bridge.shutdown(WAIT));
}

#[test]
fn a_kept_daemon_outlives_the_app_and_the_next_one_only_joins_it() {
    let homes = Homes::new();
    let options = homes.options();
    let keep = options.keep_daemon.clone();
    let first = connect(options);
    let lock = homes.lock().unwrap();
    keep.store(true, Ordering::SeqCst);
    assert!(first.shutdown(WAIT));
    assert_eq!(homes.lock().unwrap().pid, lock.pid);

    // Upstream too stops only the daemon that this start of the app launched.
    let second = connect(homes.options());
    assert_eq!(homes.lock().unwrap().pid, lock.pid);
    assert!(second.shutdown(WAIT));
    assert_eq!(homes.lock().unwrap().pid, lock.pid);
    homes.stop_daemon();
}

#[test]
fn a_daemon_of_another_version_is_replaced_when_the_app_had_started_it() {
    let homes = Homes::new();
    let options = homes.options();
    options.keep_daemon.store(true, Ordering::SeqCst);
    assert!(connect(options).shutdown(WAIT));
    let old = homes.lock().unwrap().pid;

    let same = BridgeOptions {
        daemon_version: Some(env!("CARGO_PKG_VERSION").into()),
        ..homes.options()
    };
    assert!(connect(same).shutdown(WAIT));
    assert_eq!(homes.lock().unwrap().pid, old);

    let newer = connect(BridgeOptions {
        daemon_version: Some("999.0.0".into()),
        ..homes.options()
    });
    let new = homes.lock().unwrap().pid;
    assert_ne!(new, old);
    // The replacement belongs to this app.
    assert!(newer.shutdown(WAIT));
    assert!(homes.lock().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_the_user_started_is_left_alone() {
    let homes = Homes::new();
    let daemon = paseo_daemon::start_daemon_with_integrations(
        DaemonConfig {
            paseo_home: homes.path().into(),
            listen: "0".into(),
        },
        offline_daemon::integrations(),
    )
    .await
    .unwrap();
    let options = BridgeOptions {
        daemon_version: Some("999.0.0".into()),
        ..homes.options()
    };
    tokio::task::block_in_place(|| {
        let bridge = connect(options);
        let own = u64::from(std::process::id());
        assert_eq!(homes.lock().unwrap().pid, own);
        assert!(bridge.shutdown(WAIT));
        assert_eq!(homes.lock().unwrap().pid, own);
    });
    daemon.shutdown().await.unwrap();
}

#[test]
fn a_daemon_that_someone_stopped_is_not_started_again() {
    let homes = Homes::new();
    let bridge = connect(homes.options());
    homes.stop_daemon();
    let stopped = |status: &ConnectionStatus| matches!(status, ConnectionStatus::Disconnected { reason } if reason == "デーモンが停止しました");
    wait_for(&bridge, stopped);
    wait_for(&bridge, stopped);
    assert!(homes.lock().is_none());
    assert!(bridge.shutdown(WAIT));
}

#[test]
fn a_daemon_that_cannot_start_says_why() {
    let homes = Homes::new();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listen = taken.local_addr().unwrap().to_string();
    let config = format!(r#"{{"daemon":{{"listen":"{listen}"}}}}"#);
    std::fs::write(homes.path().join("config.json"), config).unwrap();
    let bridge = spawn(homes.options(), Arc::new(|| {})).unwrap();
    wait_for(
        &bridge,
        |status| matches!(status, ConnectionStatus::Disconnected { reason } if reason.contains(&listen)),
    );
    assert!(bridge.shutdown(WAIT));
}

#[test]
fn the_daemon_restarts_in_its_process_and_the_app_finds_it_again() {
    let homes = Homes::new();
    let bridge = spawn(homes.options(), Arc::new(|| {})).unwrap();
    let end = Instant::now() + WAIT;
    let server_id = loop {
        let left = end.saturating_duration_since(Instant::now());
        if let BridgeEvent::ServerInfo(info, _) = bridge.events.recv_timeout(left).unwrap() {
            break info.server_id;
        }
    };
    let connected =
        |status: &ConnectionStatus| matches!(status, ConnectionStatus::Connected { .. });
    wait_for(&bridge, connected);
    let before = homes.lock().unwrap();
    let restart = BridgeCommand::RestartDaemon {
        server_id,
        kill_terminals: false,
    };
    bridge.commands.send(restart).unwrap();
    wait_for(&bridge, connected);
    let after = homes.lock().unwrap();
    assert_eq!((after.pid, &after.listen), (before.pid, &before.listen));
    assert_ne!(after.started_at, before.started_at);
    assert!(bridge.shutdown(WAIT));
    assert!(homes.lock().is_none());
}
