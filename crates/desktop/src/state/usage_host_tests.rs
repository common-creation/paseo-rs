use super::*;
use crate::state::{ServerInfoView, sample_connected_hosts};
use paseo_protocol::HostStatus;
use std::sync::mpsc;

const REMOTE: &str = "c72436db-3060-4b9b-94fe-f8f9c3e33388";

fn connected() -> (State, mpsc::Receiver<BridgeCommand>) {
    let (tx, rx) = mpsc::channel();
    let state = State {
        live_mode: true,
        bridge_commands: Some(tx),
        connection: ConnectionStatus::Connected {
            endpoint: "local".into(),
        },
        server_info: Some(ServerInfoView {
            server_id: "local".into(),
            features: [USAGE_SETTING.to_owned()].into(),
            ..Default::default()
        }),
        connected_hosts: sample_connected_hosts(),
        ..State::default()
    };
    (state, rx)
}

fn follow(host: Option<&str>) -> BridgeCommand {
    BridgeCommand::WatchUsage(UsageWatch::Host(host.map(str::to_owned)))
}

fn found(supported: bool) -> HostUsagePart {
    HostUsagePart::Found {
        supported,
        setting: supported,
    }
}

fn report(id: &str) -> Vec<UsageReportView> {
    vec![UsageReportView {
        id: id.into(),
        ..Default::default()
    }]
}

fn told(id: &str, complete: bool) -> HostUsagePart {
    HostUsagePart::Reports {
        reports: report(id),
        complete,
    }
}

/// Whose usage it is, the ids of its reports and how far it got.
fn shown(usage: ShownUsage<'_>) -> (&str, Vec<&str>, UsageStanding) {
    let ids = usage.reports.iter().map(|report| report.id.as_str());
    (usage.host, ids.collect(), usage.standing)
}

fn sent(rx: &mpsc::Receiver<BridgeCommand>) -> Vec<BridgeCommand> {
    rx.try_iter().collect()
}

#[test]
fn a_picked_host_is_followed_while_it_is_online() {
    use UsageStanding::{Loading, Ready};
    let (mut state, rx) = connected();
    state.usage_reports = report("shown");
    let choices = state.usage_host_choices();
    let ids: Vec<_> = choices.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["local", REMOTE], "an offline host is no choice");
    state.tick_usage_host();
    assert_eq!(sent(&rx), []);
    let local = ("local", vec!["shown"], Ready);
    assert_eq!(shown(state.sidebar_usage()), local);

    state.pick_usage_host(REMOTE);
    assert_eq!(state.settings.usage.server_id.as_deref(), Some(REMOTE));
    assert_eq!(sent(&rx), [follow(Some(REMOTE))]);
    assert_eq!(shown(state.sidebar_usage()), (REMOTE, vec![], Loading));
    state.apply_host_usage(REMOTE, found(true));
    state.apply_host_usage(REMOTE, told("first", false));
    let first = (REMOTE, vec!["first"], Loading);
    assert_eq!(shown(state.popover_usage()), first);
    state.apply_host_usage(REMOTE, told("all", true));
    let all = (REMOTE, vec!["all"], Ready);
    assert_eq!(shown(state.sidebar_usage()), all);
    state.read_usage(true);
    let refresh = BridgeCommand::WatchUsage(UsageWatch::Refresh { force: true });
    assert_eq!(sent(&rx), [refresh]);
    // A failed read keeps what was read before it.
    state.apply_host_usage(REMOTE, HostUsagePart::Failed("busy".into()));
    assert_eq!(state.popover_usage().error, Some("busy"));
    assert_eq!(shown(state.sidebar_usage()), all);

    // The next connection starts without, and shows the last usage until then.
    state.usage_host_disconnected();
    state.tick_usage_host();
    state.tick_usage_host();
    assert_eq!(sent(&rx), [follow(Some(REMOTE))]);
    assert_eq!(shown(state.sidebar_usage()), all);

    state.connected_hosts[0].status = HostStatus::Offline;
    assert_eq!(shown(state.popover_usage()), local);
    state.tick_usage_host();
    assert_eq!(sent(&rx), [follow(None)]);
    state.apply_host_usage(REMOTE, told("late", true));
    state.connected_hosts[0].status = HostStatus::Online;
    state.tick_usage_host();
    assert_eq!(sent(&rx), [follow(Some(REMOTE))]);
    assert_eq!(shown(state.popover_usage()), (REMOTE, vec![], Loading));

    // The window has a connection to the host it shows.
    state.pick_usage_host("local");
    let read = BridgeCommand::RefreshUsage { force: false };
    assert_eq!(sent(&rx), [follow(None), read]);
    assert_eq!(shown(state.sidebar_usage()), local);
}

#[test]
fn a_host_without_usage_leaves_the_footer_to_the_shown_one() {
    let (mut state, _rx) = connected();
    state.usage_reports = report("shown");
    state.pick_usage_host(REMOTE);
    state.apply_host_usage(REMOTE, found(false));
    let nothing = (REMOTE, vec![], UsageStanding::Unsupported);
    assert_eq!(shown(state.popover_usage()), nothing);
    let local = ("local", vec!["shown"], UsageStanding::Ready);
    assert_eq!(shown(state.sidebar_usage()), local);
}

#[test]
fn the_checks_of_a_host_are_switched_for_every_device() {
    let (mut state, rx) = connected();
    state.pick_usage_host(REMOTE);
    assert!(!state.has_usage_setting(REMOTE));
    state.apply_host_usage(REMOTE, found(true));
    assert!(state.has_usage_setting(REMOTE));
    assert_eq!(state.usage_checks(REMOTE), None);
    state.apply_host_usage(REMOTE, told("old", true));
    state.remember_usage_checks(REMOTE, &json!({"usage": {"enabled": false}}));
    let off = (REMOTE, vec![], UsageStanding::Off);
    assert_eq!(shown(state.sidebar_usage()), off);

    sent(&rx);
    state.set_usage_checks(true);
    state.set_usage_checks(true);
    let patch = BridgeCommand::SetHostDaemonConfig {
        server_id: REMOTE.into(),
        patch: json!({"usage": {"enabled": true}}),
    };
    assert_eq!(sent(&rx), [patch], "one change at a time");
    assert_eq!(state.usage_checks(REMOTE), Some(true));
    assert_eq!(shown(state.sidebar_usage()), off, "the host has the say");
    state.usage_checks_answered("local", None);
    assert_eq!(state.usage_checks(REMOTE), Some(true));
    state.usage_checks_answered(REMOTE, Some(&"read-only".to_owned()));
    assert_eq!(state.usage_checks(REMOTE), Some(false));
    assert_eq!(state.usage_checks_error(REMOTE), Some("read-only"));
    assert_eq!(state.usage_checks_error("local"), None);

    state.set_usage_checks(true);
    assert_eq!(state.usage_checks_error(REMOTE), None);
    sent(&rx);
    // A config that says nothing of usage leaves it on.
    state.remember_usage_checks(REMOTE, &json!({}));
    state.usage_checks_answered(REMOTE, None);
    assert_eq!(shown(state.sidebar_usage()).1, ["old"]);
    let read = BridgeCommand::WatchUsage(UsageWatch::Refresh { force: false });
    assert_eq!(sent(&rx), [read]);
    state.remember_usage_checks(REMOTE, &json!({}));
    assert_eq!(sent(&rx), []);
}

#[test]
fn the_shown_host_is_read_once_its_checks_are_back_on() {
    let (mut state, rx) = connected();
    state.usage_reports.clear();
    state.usage_error = Some("Usage is off on this host.".into());
    state.remember_usage_checks("local", &json!({"usage": {"enabled": false}}));
    assert_eq!(state.popover_usage().standing, UsageStanding::Off);
    assert_eq!(sent(&rx), []);
    state.remember_usage_checks("local", &json!({"usage": {"enabled": true}}));
    assert_eq!(state.popover_usage().standing, UsageStanding::Loading);
    assert_eq!(state.popover_usage().error, None);
    assert_eq!(sent(&rx), [BridgeCommand::RefreshUsage { force: false }]);
}

#[test]
fn the_config_of_a_shown_remote_host_is_asked_for_once() {
    let (mut state, rx) = connected();
    state.manager_server_info = state.server_info.clone();
    state.active_host = Some(REMOTE.into());
    state.server_info.as_mut().unwrap().server_id = REMOTE.into();
    let fetch = || BridgeCommand::FetchRemoteSettings {
        server_id: REMOTE.into(),
    };
    state.tick_usage_host();
    state.tick_usage_host();
    assert_eq!(sent(&rx), [fetch()]);
    state.usage_host_disconnected();
    state.tick_usage_host();
    assert_eq!(sent(&rx), [fetch()]);
    // The managing daemon is followed like any other host that is not shown.
    state.pick_usage_host("local");
    assert_eq!(sent(&rx), [follow(Some("local"))]);
}
