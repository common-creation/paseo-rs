//! A connected host reached through an upstream manager.
//!
//! An upstream daemon closes the host routes of a session whenever another connection says hello
//! with that session's client id, and the desktop app connects to its manager many times. See
//! docs/development.md for the disposable upstream daemon.

use crate::select_host::{
    OFFLINE_CONFIG, WAIT, create_workspace_at, pump, pump_until, shutdown_test_host, start_host,
    test_tokio,
};
use crate::{interop, offline_daemon};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use paseo_client::DaemonClient;
use paseo_desktop::bridge::{self, BridgeCommand, BridgeOptions};
use paseo_desktop::state::State;
use paseo_desktop::test_support as support;
use paseo_desktop::view;
use paseo_protocol::{HostStatus, HostsAddInput};
use rune::{Env, Runtime};

/// Another connection of the desktop app to its manager.
pub(crate) async fn connect_as_the_app(manager: &str, home: &Path) -> DaemonClient {
    DaemonClient::connect(manager, home, WAIT, &support::desktop_identity())
        .await
        .expect("connect to the manager")
}

/// Connects `address` to the manager. Returns its registration and server id.
pub(crate) async fn register(admin: &mut DaemonClient, address: &str) -> (String, String) {
    let input = HostsAddInput {
        connection: address.to_owned(),
        label: None,
        metadata: None,
        source_key: None,
        merge: None,
    };
    let added = admin.hosts_add(input).await.expect("add the host");
    let registration = added.host.registration_id;
    let online = async {
        loop {
            let hosts = admin.hosts_list(false).await.expect("hosts").directory;
            let host = hosts.hosts.into_iter().find(|host| {
                host.registration_id == registration && host.status == HostStatus::Online
            });
            if let Some(id) = host.and_then(|host| host.server_id.0) {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let id = tokio::time::timeout(WAIT, online)
        .await
        .expect("the host comes online");
    (registration, id)
}

#[test]
fn a_host_route_outlives_other_connections_of_the_app() {
    let Some((home, manager, _)) = interop::upstream() else {
        return;
    };
    let remote_home = tempfile::tempdir().expect("remote home");
    std::fs::write(remote_home.path().join("config.json"), OFFLINE_CONFIG).expect("remote config");
    test_tokio().block_on(async {
        let remote = start_host(remote_home.path()).await;
        let mut admin = connect_as_the_app(&manager, &home).await;
        let (registration, id) = register(&mut admin, &remote.local_addr().to_string()).await;

        let identity = support::desktop_identity();
        let mut routed = DaemonClient::connect_routed(&manager, &home, WAIT, &identity, &id)
            .await
            .expect("route to the host");
        let later = connect_as_the_app(&manager, &home).await;
        let read = routed.get_daemon_config().await;
        assert!(read.is_ok(), "{read:?}");

        drop((routed, later));
        let removed = admin.hosts_remove(&registration).await;
        removed.expect("remove the host");
        shutdown_test_host(remote).await;
    });
}

#[test]
fn a_connected_hosts_workspaces_stay_in_the_sidebar() {
    let Some((home, manager, _)) = interop::upstream() else {
        return;
    };
    let tokio = test_tokio();
    let remote_home = tempfile::tempdir().expect("remote home");
    std::fs::write(remote_home.path().join("config.json"), OFFLINE_CONFIG).expect("remote config");
    let remote = tokio.block_on(start_host(remote_home.path()));
    let remote_address = remote.local_addr().to_string();
    let first = tokio.block_on(create_workspace_at(
        &remote_address,
        remote_home.path(),
        "first",
    ));
    let (mut admin, registration, id) = tokio.block_on(async {
        let mut admin = connect_as_the_app(&manager, &home).await;
        let (registration, id) = register(&mut admin, &remote_address).await;
        (admin, registration, id)
    });

    let handle = bridge::spawn(
        BridgeOptions {
            daemon_launcher: offline_daemon::launcher(),
            // Its usage source would read the user's real Claude login.
            usage_reports: false,
            auto_start_daemon: false,
            ..BridgeOptions::for_home(&home, true)
        },
        Arc::new(|| {}),
    )
    .expect("bridge thread should start");
    let mut state = State::default();
    support::enter_live_mode(&mut state);
    support::attach_bridge(&mut state, handle.commands.clone(), handle.events);
    let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    let started = Instant::now();

    // Rows of a host that is not displayed carry its id.
    let row = format!("workspace-{id}-{first}");
    pump_until(&mut rt, started, "the row of the connected host", |rt| {
        rt.find(&row).is_some()
    });

    rt.update(|state, _| support::select_host(state, &id));
    pump_until(&mut rt, started, "the connected host's directory", |rt| {
        rt.state.is_connected()
            && support::displayed_host_id(&rt.state) == id
            && support::directory_loaded(&rt.state)
    });
    let later = tokio.block_on(connect_as_the_app(&manager, &home));
    let settled = Instant::now() + Duration::from_secs(3);
    while Instant::now() < settled {
        pump(&mut rt, started);
        assert!(rt.state.is_connected(), "{:?}", rt.state.connection);
        assert!(rt.state.workspaces.iter().any(|own| own.id == first));
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = tokio.block_on(create_workspace_at(
        &remote_address,
        remote_home.path(),
        "second",
    ));
    pump_until(&mut rt, started, "a workspace created since", |rt| {
        rt.state.workspaces.iter().any(|own| own.id == second)
    });

    let shutdown = handle.commands.send(BridgeCommand::Shutdown);
    shutdown.expect("shut down the bridge");
    handle.done.recv_timeout(WAIT).expect("bridge should stop");
    tokio.block_on(async {
        later.close().await;
        let removed = admin.hosts_remove(&registration).await;
        removed.expect("remove the host");
        shutdown_test_host(remote).await;
    });
}
