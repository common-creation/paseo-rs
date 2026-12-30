//! Composer tracks exercised through Rune and a local bridge channel.

use std::sync::mpsc::{Receiver, channel};

use paseo_protocol::{AgentBackgroundWorkItem, AgentTimelineCursor, ProviderSubagentDescriptor};
use rune::{Env, Runtime};

use crate::bridge::{BridgeCommand, TrackCommand, TrackEvent};
use crate::state::{State, TimelineEntry, TimelineKind, TimelinePosition};

const PARENT: &str = "agent-claude";
const CHILDREN: &str = "composer-subagents-pill";
const WORK: &str = "composer-background-pill";

fn runtime() -> (Runtime<State>, Receiver<BridgeCommand>) {
    let (tx, rx) = channel();
    let mut state = State::default();
    state.live_mode = true;
    state.bridge_commands = Some(tx);
    state.apply_track(TrackEvent::Features {
        detach: true,
        provider: true,
        background: true,
        projected: true,
        nesting: true,
        archive: false,
        stop: true,
    });
    rx.try_iter().for_each(drop);
    let mut rt = Runtime::new(state, crate::view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    (rt, rx)
}

fn receive(rt: &mut Runtime<State>, event: TrackEvent) {
    rt.update(move |state, _| state.apply_track(event));
    rt.frame(1.0 / 60.0);
}

fn assert_label(rt: &Runtime<State>, key: &str, expected: &str) {
    let element = rt
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"));
    assert_eq!(element.label.as_deref(), Some(expected), "{key}");
}

fn provider() -> TrackEvent {
    let descriptor: ProviderSubagentDescriptor = serde_json::from_value(serde_json::json!({
        "id": "research", "parentAgentId": PARENT, "provider": "claude",
        "title": null, "description": null, "status": "running", "toolCallId": null,
        "createdAt": "2026-12-12T12:00:00Z", "updatedAt": "2026-12-12T12:00:00Z"
    }))
    .unwrap();
    TrackEvent::Upsert(descriptor)
}

fn work(ids: &[&str]) -> TrackEvent {
    TrackEvent::Background {
        parent: PARENT.into(),
        items: ids
            .iter()
            .map(|id| AgentBackgroundWorkItem {
                id: (*id).into(),
                kind: "shell".into(),
                description: None,
                command: Some("echo hello".into()),
                started_at: "2026-12-12T12:00:00Z".into(),
                can_stop: Some(true),
                stop_token: Some(format!("token-{id}")),
            })
            .collect(),
    }
}

#[test]
fn tracks_hide_when_empty_and_count_both_kinds_of_children() {
    let (mut rt, _rx) = runtime();
    assert!(rt.find(CHILDREN).is_none());
    assert!(rt.find(WORK).is_none());
    receive(&mut rt, provider());
    receive(&mut rt, work(&["job"]));
    assert_label(&rt, CHILDREN, "1 件実行中");
    assert_label(&rt, WORK, "バックグラウンドタスク1件");
    rt.update(|state, _| {
        state
            .agent_by_id_mut("agent-review")
            .unwrap()
            .parent_agent_id = Some(PARENT.into());
    });
    receive(&mut rt, provider());
    receive(&mut rt, work(&["job", "build"]));
    assert_label(&rt, CHILDREN, "1 件実行中");
    assert_label(&rt, WORK, "バックグラウンドタスク2件");
    receive(
        &mut rt,
        TrackEvent::Remove {
            parent: PARENT.into(),
            child: "research".into(),
        },
    );
    assert_label(&rt, CHILDREN, "サブエージェント 1 件");
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("child-row-agent-review");
    assert_eq!(rt.state.selected_agent, "agent-review");
    rt.frame(1.0 / 60.0);
    assert!(rt.find(WORK).is_none());
}

fn remote_child_state(rt: &mut Runtime<State>) {
    rt.update(|state, _| {
        state.server_info = Some(crate::state::ServerInfoView {
            server_id: "local".into(),
            ..Default::default()
        });
        let parent_workspace = state.selected_workspace.clone();
        let mut child = {
            let workspace = state
                .workspaces
                .iter_mut()
                .find(|workspace| workspace.id == parent_workspace)
                .unwrap();
            let index = workspace
                .agents
                .iter()
                .position(|agent| agent.id == "agent-review")
                .unwrap();
            workspace.agents.remove(index)
        };
        child.parent_agent_id = Some(PARENT.into());
        child.parent_server_id = Some("local".into());
        let mut remote = state
            .workspaces
            .iter()
            .find(|workspace| workspace.id == "ws-awayuki-spec")
            .unwrap()
            .clone();
        remote.id = "ws-remote".into();
        remote.server_id = "remote".into();
        remote.agents = vec![child];
        state.host_directories.insert(
            "remote".into(),
            crate::state::HostWorkspaceDirectory {
                workspaces: vec![remote],
                loaded: true,
                ..Default::default()
            },
        );
    });
}

#[test]
fn another_hosts_child_row_carries_host_project_workspace_pr_checks_and_diff() {
    use crate::sidebar_model::CheckSummary;

    let (mut rt, _rx) = runtime();
    remote_child_state(&mut rt);
    let rows = rt.state.track_rows();
    let row = rows
        .iter()
        .find(|row| row.id == "agent-review")
        .expect("child in the other host's workspace");
    assert_eq!(row.server_id.as_deref(), Some("remote"));
    let meta = row.meta.as_ref().expect("workspace meta");
    assert_eq!(meta.host.as_deref(), Some("remote"));
    assert_eq!(meta.project.as_deref(), Some("awayuki-desktop"));
    assert_eq!(
        meta.workspace.as_deref(),
        Some("awaiting-task-specification")
    );
    let pull_request = meta.pull_request.as_ref().expect("pull request");
    assert_eq!(pull_request.number, Some(366));
    assert_eq!(meta.checks, Some(CheckSummary::Passed));
    assert_eq!(
        meta.diff,
        Some(crate::sidebar_model::DiffStat {
            additions: 11,
            deletions: 1
        })
    );

    rt.frame(1.0 / 60.0);
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    for key in [
        "child-row-remote-agent-review",
        "child-meta-remote-agent-review",
        "child-meta-remote-agent-review-host",
        "child-meta-remote-agent-review-project",
        "child-meta-remote-agent-review-workspace",
        "child-meta-remote-agent-review-pr",
        "child-meta-remote-agent-review-checks",
        "child-meta-remote-agent-review-diff",
    ] {
        assert!(rt.find(key).is_some(), "{key}");
    }
}

#[test]
fn other_workspace_child_keeps_its_workspace_name_without_pr_or_diff() {
    let (mut rt, _rx) = runtime();
    rt.update(|state, _| {
        let parent_workspace = state.selected_workspace.clone();
        let mut child = {
            let workspace = state
                .workspaces
                .iter_mut()
                .find(|workspace| workspace.id == parent_workspace)
                .unwrap();
            let index = workspace
                .agents
                .iter()
                .position(|agent| agent.id == "agent-review")
                .unwrap();
            workspace.agents.remove(index)
        };
        child.parent_agent_id = Some(PARENT.into());
        let mut other = state
            .workspaces
            .iter()
            .find(|workspace| workspace.id == "ws-awayuki-main")
            .unwrap()
            .clone();
        other.id = "ws-other-worktree".into();
        other.name = "other-worktree".into();
        other.pull_request = None;
        other.diff_stat = None;
        other.agents = vec![child];
        state.workspaces.push(other);
    });
    let row = rt
        .state
        .track_rows()
        .into_iter()
        .find(|row| row.id == "agent-review")
        .expect("child in the other workspace");
    let meta = row.meta.as_ref().expect("workspace meta");
    assert_eq!(meta.host, None);
    assert_eq!(meta.project, None);
    assert_eq!(meta.workspace.as_deref(), Some("other-worktree"));
    assert!(meta.pull_request.is_none());
    assert!(meta.diff.is_none());

    rt.frame(1.0 / 60.0);
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("child-meta-agent-review-workspace").is_some());
}

#[test]
fn remote_child_must_name_the_parent_host_and_archive_state_is_per_host() {
    let (mut rt, _rx) = runtime();
    remote_child_state(&mut rt);
    rt.update(|state, _| {
        let remote = state.host_directories.get_mut("remote").unwrap();
        remote.workspaces[0].agents[0].parent_server_id = Some("other-host".into());
    });
    assert!(rt.state.track_rows().is_empty());

    // Same agent id on the displayed host and on the remote host: archiving one leaves the other.
    rt.update(|state, _| {
        let remote = state.host_directories.get_mut("remote").unwrap();
        remote.workspaces[0].agents[0].parent_server_id = Some("local".into());
        let parent_workspace = state.selected_workspace.clone();
        let local = state
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == parent_workspace)
            .unwrap();
        local.agents.push(crate::state::AgentSession {
            id: "agent-review".into(),
            title: "Local sibling".into(),
            parent_agent_id: Some(PARENT.into()),
            ..Default::default()
        });
    });
    assert_eq!(
        rt.state
            .track_rows()
            .iter()
            .filter(|row| row.id == "agent-review")
            .count(),
        2
    );
    rt.update(|state, _| state.archive_child_on("agent-review", Some("remote")));
    let rows = rt.state.track_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Local sibling");
    rt.update(|state, _| {
        state.finish_host_child_archive("remote", "agent-review", Some("offline"));
        state.detach_child_on("agent-review", Some("remote"));
    });
    assert!(
        rt.state
            .track_pending_on("agent-review", false, Some("remote"))
    );
    assert!(!rt.state.track_pending_on("agent-review", false, None));
    rt.update(|state, _| {
        state.apply_track(TrackEvent::Finished {
            command: TrackCommand::Detach {
                parent: PARENT.into(),
                child: "agent-review".into(),
                server_id: Some("remote".into()),
            },
            error: None,
        });
    });
    let rows = rt.state.track_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Local sibling");
    // A directory read that started before the detach must not bring the child back.
    rt.update(|state, _| {
        let remote = state.host_directories.get_mut("remote").unwrap();
        let agent = &mut remote.workspaces[0].agents[0];
        agent.parent_agent_id = Some(PARENT.into());
        agent.parent_server_id = Some("local".into());
    });
    let rows = rt.state.track_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Local sibling");
}

#[test]
fn bulk_archive_leaves_another_hosts_children_to_individual_actions() {
    let (mut rt, rx) = runtime();
    remote_child_state(&mut rt);
    rt.update(|state, _| state.archive_finished_children());
    assert!(rx.try_recv().is_err(), "remote bulk archive is not sent");
    assert!(
        rt.state
            .track_rows()
            .iter()
            .any(|row| row.id == "agent-review"),
        "the remote child stays listed for its explicit archive action"
    );
}

#[test]
fn remote_child_opens_on_its_host_and_actions_target_that_host() {
    let (mut rt, rx) = runtime();
    remote_child_state(&mut rt);
    rt.update(|state, _| state.archive_child_on("agent-review", Some("remote")));
    assert!(matches!(
        rx.try_recv(),
        Ok(BridgeCommand::ArchiveHostAgents {
            server_id,
            agent_ids,
        }) if server_id == "remote" && agent_ids == ["agent-review"]
    ));
    rt.update(|state, _| state.finish_host_child_archive("remote", "agent-review", None));
    assert!(rt.state.track_rows().is_empty());

    let (mut rt2, rx2) = runtime();
    remote_child_state(&mut rt2);
    rt2.update(|state, _| state.detach_child_on("agent-review", Some("remote")));
    assert!(matches!(
        rx2.try_recv(),
        Ok(BridgeCommand::DetachHostAgent { server_id, parent, child })
            if server_id == "remote" && parent == PARENT && child == "agent-review"
    ));
    assert!(
        rt2.state
            .track_rows()
            .iter()
            .any(|row| row.id == "agent-review"),
        "detach keeps the row while pending"
    );

    let (mut rt3, _rx3) = runtime();
    remote_child_state(&mut rt3);
    rt3.update(|state, _| {
        state.connected_hosts = vec![
            serde_json::from_value(serde_json::json!({
                "registrationId": "r", "serverId": "remote", "label": "Remote",
                "source": {"id": "test", "key": "test"}, "metadata": {}, "enabled": true,
                "status": "online", "targetDescription": "remote", "lastOnlineAt": null,
                "nextRetryAt": null, "error": null
            }))
            .unwrap(),
        ];
    });
    let row = rt3
        .state
        .track_rows()
        .into_iter()
        .find(|row| row.id == "agent-review")
        .expect("remote child");
    rt3.update(|state, _| state.open_child(&row));
    assert!(
        rt3.state
            .pending_agent_link
            .as_ref()
            .is_some_and(|link| link.server_id == "remote" && link.agent_id == "agent-review")
    );
    assert_eq!(rt3.state.active_host.as_deref(), Some("remote"));
}

#[test]
fn host_flags_gate_track_lists_and_actions_independently() {
    let (mut rt, rx) = runtime();
    receive(&mut rt, provider());
    receive(&mut rt, work(&["job"]));
    receive(
        &mut rt,
        TrackEvent::Features {
            detach: false,
            provider: false,
            background: true,
            projected: true,
            nesting: true,
            archive: false,
            stop: false,
        },
    );
    assert!(rt.find(CHILDREN).is_none());
    rt.click(WORK);
    assert!(rt.find("work-row-job").is_some());
    assert!(rt.find("stop-job").is_none());
    receive(
        &mut rt,
        TrackEvent::Features {
            detach: false,
            provider: true,
            background: false,
            projected: false,
            nesting: true,
            archive: false,
            stop: true,
        },
    );
    assert!(rt.find(WORK).is_none());
    rt.update(|state, _| {
        let child = state.agent_by_id_mut("agent-review").unwrap();
        child.parent_agent_id = Some(PARENT.into());
        child.status = crate::state::AgentStatus::Idle;
        child.turn_open = false;
        child.waiting_on = 1;
    });
    rt.click(CHILDREN);
    assert_eq!(rt.state.track_rows()[1].status, "waiting");
    assert!(rt.find("child-row-agent-review").is_some());
    assert!(rt.find("detach-agent-review").is_none());
    rt.update(|state, _| state.detach_child("agent-review"));
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, BridgeCommand::Track(TrackCommand::Detach { .. })))
    );
    assert_label(&rt, "provider-row-research", "Claude サブエージェント");
    let TrackEvent::Upsert(mut descriptor) = provider() else {
        unreachable!()
    };
    descriptor.title = Some("Explore".into());
    descriptor.description = Some("  ".into());
    receive(&mut rt, TrackEvent::Upsert(descriptor.clone()));
    assert_label(&rt, "provider-row-research", "Explore");
    descriptor.description = Some(" Inspect routing ".into());
    receive(&mut rt, TrackEvent::Upsert(descriptor));
    assert_label(&rt, "provider-row-research", "Inspect routing");
    assert_eq!(
        rt.state.track_rows()[0].subtitle.as_deref(),
        Some("Explore")
    );
    rt.click("provider-row-research");
    assert!(rt.state.child_timeline(PARENT, "research").is_none());
}

#[test]
fn detach_targets_only_a_paseo_child_and_preserves_selection() {
    let (mut rt, rx) = runtime();
    rt.update(|state, _| {
        state
            .agent_by_id_mut("agent-review")
            .unwrap()
            .parent_agent_id = Some(PARENT.into());
    });
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("detach-research").is_none());
    rt.click("detach-agent-review");
    assert_eq!(rt.state.selected_agent, PARENT);
    let command = TrackCommand::Detach {
        parent: PARENT.into(),
        child: "agent-review".into(),
        server_id: None,
    };
    assert!(matches!(rx.try_recv(), Ok(BridgeCommand::Track(sent)) if sent == command));
    receive(
        &mut rt,
        TrackEvent::Finished {
            command,
            error: Some("Detach failed".into()),
        },
    );
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.label.as_deref() == Some("Detach failed"))
    );
    assert_label(&rt, "detach-agent-review", "サブエージェントを切り離す");
}

#[test]
fn scheduled_heartbeats_are_neither_listed_nor_stoppable() {
    let (mut rt, rx) = runtime();
    let TrackEvent::Background { parent, mut items } = work(&["job", "schedule"]) else {
        unreachable!()
    };
    items[1].kind = "heartbeat".into();
    let heartbeat = items[1].clone();
    receive(&mut rt, TrackEvent::Background { parent, items });
    assert_label(&rt, WORK, "バックグラウンドタスク1件");
    rt.click(WORK);
    assert!(rt.find("work-row-job").is_some());
    assert!(rt.find("work-row-schedule").is_none());
    rt.update(move |state, _| state.stop_work(&heartbeat));
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, BridgeCommand::Track(TrackCommand::Stop { .. })))
    );
}

#[test]
fn opening_work_refreshes_and_stopping_uses_the_matching_token_once() {
    let (mut rt, rx) = runtime();
    rt.update(|state, _| state.agent_by_id_mut(PARENT).unwrap().background_count = 1);
    rt.frame(1.0 / 60.0);
    assert_label(&rt, WORK, "バックグラウンドタスク1件");
    rt.click(WORK);
    assert!(
        matches!(rx.try_recv(), Ok(BridgeCommand::Track(TrackCommand::Background(parent))) if parent == PARENT)
    );
    receive(&mut rt, work(&["build", "job"]));
    rt.click("stop-job");
    rt.frame(1.0 / 60.0);
    assert_label(&rt, "stop-job", "停止中… echo hello");
    assert_label(&rt, "stop-build", "停止 echo hello");
    let command = TrackCommand::Stop {
        parent: PARENT.into(),
        item: "job".into(),
        token: "token-job".into(),
    };
    assert!(matches!(rx.try_recv(), Ok(BridgeCommand::Track(sent)) if sent == command));
    rt.click("stop-job");
    assert!(rx.try_recv().is_err());
    receive(
        &mut rt,
        TrackEvent::Finished {
            command,
            error: Some("Stop failed".into()),
        },
    );
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.label.as_deref() == Some("Stop failed"))
    );
    assert_label(&rt, "stop-job", "停止 echo hello");
}

fn cursor(seq: u64) -> AgentTimelineCursor {
    AgentTimelineCursor {
        epoch: "epoch".into(),
        seq,
    }
}

fn entry(seq: u64) -> TimelineEntry {
    TimelineEntry {
        id: format!("row-{seq}"),
        body: format!("message {seq}"),
        kind: TimelineKind::User,
        position: Some(Box::new(TimelinePosition {
            epoch: "epoch".into(),
            seq,
            seq_end: seq,
            covers: vec![],
        })),
        ..Default::default()
    }
}

fn page(seq: u64, before: Option<AgentTimelineCursor>) -> TrackEvent {
    TrackEvent::Page {
        parent: PARENT.into(),
        child: "research".into(),
        descriptor: None,
        before,
        epoch: "epoch".into(),
        first: Some(cursor(seq)),
        last: Some(cursor(seq)),
        has_older: seq > 1,
        reset: false,
        entries: vec![entry(seq)],
    }
}

fn live(seq: u64, epoch: &str) -> TrackEvent {
    TrackEvent::Live {
        parent: PARENT.into(),
        child: "research".into(),
        epoch: epoch.into(),
        seq,
        entry: Box::new(entry(seq)),
    }
}

fn assert_fetch(rx: &Receiver<BridgeCommand>, expected: Option<AgentTimelineCursor>) {
    assert!(
        matches!(rx.try_recv(), Ok(BridgeCommand::Track(TrackCommand::Timeline { parent, child, before }))
        if parent == PARENT && child == "research" && before == expected)
    );
}

#[test]
fn running_child_ticks_after_parent_finishes_only_while_visible() {
    let (mut rt, _rx) = runtime();
    rt.update(|state, _| {
        let parent = state.agent_by_id_mut(PARENT).unwrap();
        parent.turn_open = false;
        parent.status = crate::state::AgentStatus::Idle;
    });
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    rt.update(|state, tx| assert!(!crate::live::tick_running_elapsed(state, tx)));
    let mut tail = page(1, None);
    let TrackEvent::Page { entries, .. } = &mut tail else {
        unreachable!()
    };
    entries[0].timestamp = Some("2026-12-12T12:00:00Z".into());
    receive(&mut rt, tail);
    rt.update(|state, tx| {
        state.elapsed_second = 0;
        assert!(crate::live::tick_running_elapsed(state, tx));
        crate::state::close_workspace_tab(
            state,
            &crate::state::WorkspaceTab::ProviderSubagent {
                parent: PARENT.into(),
                id: "research".into(),
            },
        );
        state.elapsed_second = 0;
        assert!(!crate::live::tick_running_elapsed(state, tx));
    });
}

#[test]
fn expanded_unresolved_child_tool_shows_cancellation_without_settling() {
    use crate::timeline::{ToolCallView, ToolKind, ToolStatus};

    let (mut rt, _rx) = runtime();
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    let mut tail = page(1, None);
    let TrackEvent::Page { entries, .. } = &mut tail else {
        unreachable!()
    };
    let row = &mut entries[0];
    row.kind = TimelineKind::Tool;
    row.body = "Tool call running".into();
    row.tool = Some(Box::new(ToolCallView {
        call_id: "call".into(),
        name: "mcp__test__ping".into(),
        display_name: "Ping".into(),
        kind: ToolKind::Unknown,
        status: ToolStatus::Running,
        summary: None,
        detail: None,
        error: None,
        file_path: None,
        unknown: None,
        icon: None,
    }));
    receive(&mut rt, tail);
    rt.click("row-1-toggle");
    let TrackEvent::Upsert(mut child) = provider() else {
        unreachable!()
    };
    child.status = paseo_protocol::ProviderSubagentStatus::Canceled;
    receive(&mut rt, TrackEvent::Upsert(child));
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting
                && e.text.as_deref() == Some("ツールの呼び出しがキャンセルされました"))
    );
    let stored = &rt.state.child_timeline(PARENT, "research").unwrap().entries[0];
    assert_eq!(stored.body, "Tool call running");
    assert_eq!(stored.tool.as_ref().unwrap().status, ToolStatus::Running);
}

#[test]
fn initial_child_tail_folds_assistant_chunks() {
    let (mut rt, rx) = runtime();
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    assert_fetch(&rx, None);
    let mut tail = page(1, None);
    let TrackEvent::Page { entries, last, .. } = &mut tail else {
        unreachable!()
    };
    entries.push(entry(2));
    *last = Some(cursor(2));
    for row in entries {
        row.kind = TimelineKind::Assistant;
    }
    receive(&mut rt, tail);
    let rows = &rt.state.child_timeline(PARENT, "research").unwrap().entries;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "message 1message 2");
}

#[test]
fn provider_pane_pages_older_and_resyncs_on_a_gap_or_epoch_change() {
    let (mut rt, rx) = runtime();
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    assert_fetch(&rx, None);
    receive(&mut rt, page(2, None));
    assert!(rt.find("subagent-pane").is_some());
    assert!(rt.find(crate::view::COMPOSER_INPUT_KEY).is_none());
    rt.click("subagent-load-older");
    assert_fetch(&rx, Some(cursor(2)));
    receive(&mut rt, page(1, Some(cursor(2))));
    for seq in [3, 3, 2] {
        receive(&mut rt, live(seq, "epoch"));
    }
    let child = rt.state.child_timeline(PARENT, "research").unwrap();
    assert_eq!(
        child
            .entries
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["row-1", "row-2", "row-3"]
    );
    assert!(rx.try_recv().is_err());
    receive(&mut rt, live(5, "epoch"));
    assert_fetch(&rx, None);
    receive(&mut rt, page(5, None));
    receive(&mut rt, live(1, "restarted"));
    assert_fetch(&rx, None);
    rt.click("subagent-back");
    rt.frame(1.0 / 60.0);
    assert!(rt.find(crate::view::COMPOSER_INPUT_KEY).is_some());
    assert_eq!(rt.state.selected_agent, PARENT);
}

#[test]
fn reconnect_clears_the_child_and_refreshes_only_supported_tracks() {
    use crate::bridge::BridgeEvent;
    use crate::state::ConnectionStatus;

    let (mut rt, rx) = runtime();
    receive(&mut rt, provider());
    receive(&mut rt, work(&["job"]));
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    assert_fetch(&rx, None);
    let (tx, events) = channel();
    tx.send(BridgeEvent::ConnectionChanged(
        ConnectionStatus::Disconnected {
            reason: "offline".into(),
        },
    ))
    .unwrap();
    rt.update(move |state, tx| {
        state.bridge_events = Some(events);
        crate::live::poll(state, 0.0, tx);
    });
    assert!(rt.state.child_timeline(PARENT, "research").is_none());
    assert!(rt.state.track_rows().is_empty());
    assert_eq!(rt.state.work_count(), 0);

    tx.send(BridgeEvent::ConnectionChanged(
        ConnectionStatus::Connected {
            endpoint: "127.0.0.1:0".into(),
        },
    ))
    .unwrap();
    tx.send(BridgeEvent::Track(TrackEvent::Features {
        detach: false,
        provider: true,
        background: false,
        projected: true,
        nesting: true,
        archive: false,
        stop: false,
    }))
    .unwrap();
    rt.update(|state, tx| {
        crate::live::poll(state, 0.0, tx);
    });
    assert!(rt.state.track_rows().is_empty());
    let reads: Vec<_> = rx
        .try_iter()
        .filter_map(|command| match command {
            BridgeCommand::Track(request) => Some(request),
            _ => None,
        })
        .collect();
    // Its tab is still open, so it is read again.
    assert_eq!(
        reads,
        [
            TrackCommand::Timeline {
                parent: PARENT.into(),
                child: "research".into(),
                before: None,
            },
            TrackCommand::List(PARENT.into()),
        ]
    );
}

fn segments(rt: &Runtime<State>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.label.clone())
}

fn child_of_parent(state: &mut State, status: crate::state::AgentStatus) {
    let child = state.agent_by_id_mut("agent-review").unwrap();
    child.parent_agent_id = Some(PARENT.into());
    child.status = status;
    child.turn_open = false;
    child.waiting_on = 0;
}

#[test]
fn the_subagent_pill_marks_every_state_and_archives_the_finished() {
    let (mut rt, rx) = runtime();
    rt.update(|state, _| child_of_parent(state, crate::state::AgentStatus::Error));
    receive(&mut rt, provider());
    assert_label(&rt, CHILDREN, "1 件失敗, 1 件実行中");
    assert!(
        rt.find("composer-subagents-pill-1-running-arc").is_some(),
        "a working child turns the ring"
    );
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("subagents-archive-finished");
    rt.frame(1.0 / 60.0);
    let archived = |rx: &Receiver<BridgeCommand>| {
        rx.try_iter()
            .filter(|cmd| *cmd == BridgeCommand::ArchiveAgents(vec!["agent-review".into()]))
            .count()
    };
    assert_eq!(archived(&rx), 1);
    assert_label(&rt, CHILDREN, "1 件実行中");
    // A failure brings the child back and leaves a retry on the action.
    rt.update(|state, _| state.finish_child_archive("agent-review", Some("offline")));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("child-row-agent-review").is_some());
    assert_eq!(rt.state.archive_finished().unwrap().failed, 1);
    rt.click("subagents-archive-finished");
    assert_eq!(archived(&rx), 1);
    rt.update(|state, _| state.finish_child_archive("agent-review", None));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.archive_finished().is_none());
    assert!(rt.state.agent_by_id_mut("agent-review").is_none());
}

#[test]
fn a_finished_provider_child_leaves_the_list_without_a_request() {
    let (mut rt, rx) = runtime();
    let TrackEvent::Upsert(mut row) = provider() else {
        unreachable!()
    };
    row.status = paseo_protocol::ProviderSubagentStatus::Completed;
    receive(&mut rt, TrackEvent::Upsert(row.clone()));
    assert_label(&rt, CHILDREN, "サブエージェント 1 件");
    rt.update(|state, _| state.archive_finished_children());
    rt.frame(1.0 / 60.0);
    assert!(rt.find(CHILDREN).is_none());
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, BridgeCommand::ArchiveAgents(_)))
    );
    receive(&mut rt, TrackEvent::Upsert(row));
    assert!(rt.find(CHILDREN).is_none());
}

fn archiving_runtime() -> (Runtime<State>, Receiver<BridgeCommand>) {
    let (mut rt, rx) = runtime();
    receive(
        &mut rt,
        TrackEvent::Features {
            detach: true,
            provider: true,
            background: true,
            projected: true,
            nesting: true,
            archive: true,
            stop: true,
        },
    );
    rx.try_iter().for_each(drop);
    (rt, rx)
}

fn finished_child(id: &str) -> ProviderSubagentDescriptor {
    let TrackEvent::Upsert(mut row) = provider() else {
        unreachable!()
    };
    row.id = id.into();
    row.status = paseo_protocol::ProviderSubagentStatus::Completed;
    row
}

fn archive_requests(rx: &Receiver<BridgeCommand>) -> Vec<Vec<String>> {
    rx.try_iter()
        .filter_map(|command| match command {
            BridgeCommand::Track(TrackCommand::Archive { parent, children }) => {
                assert_eq!(parent, PARENT);
                Some(children)
            }
            _ => None,
        })
        .collect()
}

fn archived(asked: &[&str], done: &[&str]) -> TrackEvent {
    TrackEvent::Archived {
        parent: PARENT.into(),
        asked: asked.iter().map(|id| (*id).into()).collect(),
        archived: done
            .iter()
            .map(|id| paseo_protocol::ArchivedProviderSubagent {
                subagent_id: (*id).into(),
                archived_at: "2026-12-12T13:00:00Z".into(),
            })
            .collect(),
    }
}

fn listed(rt: &Runtime<State>) -> Vec<String> {
    let rows = rt.state.track_rows().into_iter();
    rows.map(|row| row.id).collect()
}

#[test]
fn a_provider_child_is_archived_by_the_daemon_from_its_row() {
    let (mut rt, rx) = archiving_runtime();
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    // A running child has nothing to archive.
    assert!(rt.find("provider-row-research").is_some());
    assert!(rt.find("archive-research").is_none());
    let row = finished_child("research");
    receive(&mut rt, TrackEvent::Upsert(row.clone()));
    receive(&mut rt, TrackEvent::Upsert(finished_child("other")));
    rt.click("archive-research");
    rt.frame(1.0 / 60.0);
    assert_eq!(archive_requests(&rx), [["research"]]);
    assert_eq!(listed(&rt), ["other"]);

    // A failure brings it back and says why.
    let command = TrackCommand::Archive {
        parent: PARENT.into(),
        children: vec!["research".into()],
    };
    let failed = TrackEvent::Finished {
        command,
        error: Some("offline".into()),
    };
    receive(&mut rt, failed);
    assert_eq!(listed(&rt).len(), 2);
    rt.update(|state, _| {
        let toast = crate::sidebar_archive::take_toast(state);
        assert_eq!(toast.as_deref(), Some("offline"));
    });

    // Once archived, neither a late update nor a list read before it shows the child again.
    rt.update(|state, _| state.archive_provider_child(PARENT, "research"));
    receive(&mut rt, archived(&["research"], &["research"]));
    receive(&mut rt, TrackEvent::Upsert(row.clone()));
    let other = finished_child("other");
    for rows in [vec![row.clone(), other.clone()], vec![other]] {
        let parent = PARENT.into();
        receive(&mut rt, TrackEvent::Providers { parent, rows });
        assert_eq!(listed(&rt), ["other"]);
    }
    // Its tab still names it.
    assert!(rt.state.provider_child(PARENT, "research").is_some());
    // Running again does.
    receive(&mut rt, provider());
    assert_eq!(listed(&rt).len(), 2);
}

#[test]
fn the_bulk_archive_waits_for_provider_children_and_counts_their_failures() {
    let (mut rt, rx) = archiving_runtime();
    rt.update(|state, _| child_of_parent(state, crate::state::AgentStatus::Idle));
    for id in ["a", "b"] {
        receive(&mut rt, TrackEvent::Upsert(finished_child(id)));
    }
    let progress = |rt: &Runtime<State>| {
        let archive = rt.state.archive_finished()?;
        Some((archive.completed(), archive.total, archive.failed))
    };
    rt.update(|state, _| state.archive_finished_children());
    assert_eq!(archive_requests(&rx), [["a", "b"]]);
    assert!(listed(&rt).is_empty());
    assert_eq!(progress(&rt), Some((0, 3, 0)));
    rt.update(|state, _| state.finish_child_archive("agent-review", None));
    assert_eq!(progress(&rt), Some((1, 3, 0)));
    let failed = TrackEvent::Finished {
        command: TrackCommand::Archive {
            parent: PARENT.into(),
            children: vec!["a".into(), "b".into()],
        },
        error: Some("offline".into()),
    };
    receive(&mut rt, failed);
    assert_eq!(progress(&rt), Some((2, 2, 2)));
    assert_eq!(listed(&rt), ["a", "b"]);

    // One that the daemon found running returns without counting as a failure.
    rt.update(|state, _| state.archive_finished_children());
    assert_eq!(archive_requests(&rx), [["a", "b"]]);
    receive(&mut rt, archived(&["a", "b"], &["a"]));
    assert_eq!(progress(&rt), None);
    assert_eq!(listed(&rt), ["b"]);
}

#[test]
fn the_page_of_an_archived_child_describes_its_tab() {
    let (mut rt, _rx) = archiving_runtime();
    let mut row = finished_child("research");
    row.title = Some("Dig".into());
    row.archived_at = Some("2026-12-12T13:00:00Z".into());
    let TrackEvent::Page {
        parent,
        child,
        before,
        epoch,
        first,
        last,
        has_older,
        reset,
        entries,
        ..
    } = page(1, None)
    else {
        unreachable!()
    };
    receive(
        &mut rt,
        TrackEvent::Page {
            descriptor: Some(Box::new(row)),
            parent,
            child,
            before,
            epoch,
            first,
            last,
            has_older,
            reset,
            entries,
        },
    );
    let child = rt.state.provider_child(PARENT, "research").unwrap();
    assert_eq!((child.title.as_str(), child.status), ("Dig", "completed"));
    assert!(listed(&rt).is_empty());
}

#[test]
fn background_work_shows_whether_the_agent_works_or_waits() {
    let (mut rt, _rx) = runtime();
    receive(&mut rt, work(&["job"]));
    let mark = |rt: &mut Runtime<State>, turn_open: bool, waiting_on: u64| {
        rt.update(move |state, _| {
            let agent = state.agent_by_id_mut(PARENT).unwrap();
            agent.status = crate::state::AgentStatus::Idle;
            agent.turn_open = turn_open;
            agent.waiting_on = waiting_on;
        });
        rt.frame(1.0 / 60.0);
        (
            rt.find("composer-background-pill-0-mark").is_some(),
            rt.find("composer-background-pill-0-running-arc").is_some(),
        )
    };
    assert_eq!(mark(&mut rt, true, 1), (true, true));
    assert_eq!(mark(&mut rt, false, 1), (true, false));
    assert_eq!(mark(&mut rt, false, 0), (false, false));
}

#[test]
fn a_subagent_leads_back_to_its_parent_and_tasks_count_progress() {
    let (mut rt, _rx) = runtime();
    let parent = "composer-parent-agent-pill";
    assert!(rt.find(parent).is_none());
    rt.update(|state, _| {
        child_of_parent(state, crate::state::AgentStatus::Idle);
        state.open_listed_agent("agent-review");
        let child = state.agent_by_id_mut("agent-review").unwrap();
        child.timeline.push(TimelineEntry {
            id: "tasks".into(),
            kind: TimelineKind::Todo,
            todos: serde_json::from_value(serde_json::json!([
                {"text": "one", "completed": true},
                {"text": "two", "completed": false, "status": "in_progress", "activeForm": "doing two"}
            ]))
            .unwrap(),
            ..Default::default()
        });
    });
    rt.frame(1.0 / 60.0);
    assert_label(&rt, "composer-tasks-pill", "1/2タスク");
    rt.click("composer-tasks-pill");
    rt.frame(1.0 / 60.0);
    assert_label(&rt, "task-row-1", "doing two");
    rt.update(|state, _| state.open_menu = None);
    rt.frame(1.0 / 60.0);
    assert!(segments(&rt, parent).unwrap().ends_with("に戻る"));
    rt.click(parent);
    assert_eq!(rt.state.selected_agent, PARENT);
}

#[test]
fn a_child_opens_beside_its_parent_when_the_user_chose_so() {
    let (mut rt, _rx) = runtime();
    rt.update(|state, _| {
        child_of_parent(state, crate::state::AgentStatus::Error);
        let id = state.selected_workspace.clone();
        let layout = state.workspace_tabs.get_mut(&id).unwrap();
        layout.update_panes(|pane| {
            pane.slots
                .retain(|slot| slot.agent_id() != Some("agent-review"));
        });
        state.settings.open_in_side_pane = [crate::preferences::OpenSource::Subagents].into();
    });
    rt.frame(1.0 / 60.0);
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("child-row-agent-review");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_agent, "agent-review");
    let layout = rt.state.selected_workspace_layout().unwrap();
    let panes: Vec<_> = layout.panes().collect();
    let [(parent, false), (child, true)] = panes[..] else {
        panic!("{panes:?}")
    };
    assert!(parent.slots.iter().any(|s| s.agent_id() == Some(PARENT)));
    assert_eq!(child.slots.len(), 1);
}

#[test]
fn a_provider_child_has_a_tab_that_comes_back_after_a_restart() {
    use crate::state::{WorkspaceTab, WorkspaceTabSlot};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-layout.json");
    let connect = |state: &mut State| {
        state.set_layout_store_path(&path);
        state.connect_layout("srv", "local mock endpoint");
        let rows = state.workspaces.clone();
        state.replace_live_workspaces(rows);
    };
    let slot = WorkspaceTabSlot::Other(WorkspaceTab::ProviderSubagent {
        parent: PARENT.into(),
        id: "research".into(),
    });
    let (mut rt, rx) = runtime();
    rt.update(move |state, _| {
        connect(state);
        state.settings.open_in_side_pane = [crate::preferences::OpenSource::Subagents].into();
    });
    receive(&mut rt, provider());
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rx.try_iter().for_each(drop);
    rt.click("provider-row-research");
    let fetched = |command: &BridgeCommand| {
        matches!(command, BridgeCommand::Track(TrackCommand::Timeline { .. }))
    };
    assert_eq!(rx.try_iter().filter(fetched).count(), 1);
    receive(&mut rt, page(1, None));
    // Both show: the parent keeps its composer.
    assert_eq!(
        rt.state
            .selected_workspace_layout()
            .unwrap()
            .panes()
            .map(|(pane, focused)| (pane.slots.contains(&slot), focused))
            .collect::<Vec<_>>(),
        [(false, false), (true, true)]
    );
    assert_eq!(rt.state.visible_children().count(), 1);
    // A child that stops being listed does not look as if it still ran.
    receive(
        &mut rt,
        TrackEvent::Remove {
            parent: PARENT.into(),
            child: "research".into(),
        },
    );
    let child = rt.state.child_timeline(PARENT, "research").unwrap();
    assert_eq!((child.status, child.entries.len()), ("", 1));

    // Nor does the history go with its parent.
    rt.update(|state, _| {
        let mut rows = state.workspaces.clone();
        for workspace in &mut rows {
            workspace.agents.retain(|agent| agent.id != PARENT);
        }
        state.replace_live_workspaces(rows);
    });
    rt.frame(1.0 / 60.0);
    let shown = |key: &str| {
        rt.elements()
            .iter()
            .filter(|el| !el.exiting)
            .filter_map(|el| el.key.as_deref())
            .any(|shown| shown.ends_with(key))
    };
    assert!(shown("timeline-entry-row-1") && !shown("subagent-back"));

    rt.update(|state, _| state.flush_layout());
    let mut state = State::default();
    state.set_layout_store_path(dir.path().join("desktop-layout.json"));
    state.connect_layout("srv", "local mock endpoint");
    let rows = state.workspaces.clone();
    state.replace_live_workspaces(rows);
    let layout = state.selected_workspace_layout().unwrap();
    assert!(layout.panes().last().unwrap().0.slots.contains(&slot));
}

#[test]
fn a_nested_child_is_listed_by_the_subagent_that_started_it() {
    use crate::state::{ActiveTab, WorkspaceTab};
    let (mut rt, _rx) = runtime();
    receive(&mut rt, provider());
    let TrackEvent::Upsert(mut row) = provider() else {
        unreachable!()
    };
    row.id = "digger".into();
    row.parent_subagent_id = Some("research".into());
    row.status = paseo_protocol::ProviderSubagentStatus::Completed;
    receive(&mut rt, TrackEvent::Upsert(row.clone()));
    // The agent lists only what it started itself.
    assert_label(&rt, CHILDREN, "1 件実行中");
    rt.click(CHILDREN);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-research");
    receive(&mut rt, page(1, None));
    let nested = "nested-subagents-pill";
    assert_label(&rt, nested, "サブエージェント 1 件");
    rt.click(nested);
    rt.frame(1.0 / 60.0);
    rt.click("provider-row-digger");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.active_tab,
        ActiveTab::Other(WorkspaceTab::ProviderSubagent {
            parent: PARENT.into(),
            id: "digger".into(),
        })
    );
    assert_eq!(rt.state.nested_rows(PARENT, "digger").count(), 0);

    // A finished one leaves its own list only.
    rt.update(|state, _| state.archive_nested_children(PARENT, "research"));
    assert_eq!(rt.state.nested_rows(PARENT, "research").count(), 0);
    assert_eq!(rt.state.track_rows().len(), 1);

    // It comes back once it runs again.
    row.status = paseo_protocol::ProviderSubagentStatus::Running;
    receive(&mut rt, TrackEvent::Upsert(row));
    assert_eq!(rt.state.nested_rows(PARENT, "research").count(), 1);
}

#[test]
fn a_pane_without_focus_shows_the_pills_of_its_own_agent() {
    use crate::state::PaneDirection::{Left, Right};

    let (mut rt, rx) = runtime();
    rt.update(|state, _| {
        assert!(state.split_pane_with_draft(Right));
        assert!(state.focus_adjacent_pane(Left));
        assert!(state.move_active_tab_to_adjacent_pane(Right));
    });
    assert_eq!(rt.state.selected_agent, PARENT);
    rt.update(|state, _| assert!(state.focus_adjacent_pane(Left)));
    assert_eq!(rt.state.selected_agent, "agent-review");
    rx.try_iter().for_each(drop);
    rt.update(|state, _| state.refresh_tracks());
    let listed: Vec<_> = rx
        .try_iter()
        .filter_map(|command| match command {
            BridgeCommand::Track(TrackCommand::List(parent)) => Some(parent),
            _ => None,
        })
        .collect();
    assert_eq!(listed, [PARENT, "agent-review"]);

    receive(&mut rt, provider());
    receive(&mut rt, work(&["job"]));
    let (own, other) = ("pane-0-", "pane-1-");
    let (children, jobs) = (format!("{other}{CHILDREN}"), format!("{other}{WORK}"));
    assert_label(&rt, &children, "1 件実行中");
    assert_label(&rt, &jobs, "バックグラウンドタスク1件");
    assert!(rt.find(&format!("{own}{CHILDREN}")).is_none());
    assert!(rt.find("work-row-job").is_none());

    // Pressing one gives its pane the focus and opens its panel.
    rt.click(&jobs);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_agent, PARENT);
    assert!(rt.find("work-row-job").is_some());
}
