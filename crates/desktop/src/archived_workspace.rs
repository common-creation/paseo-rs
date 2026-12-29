//! An archived workspace, opened without unarchiving it (upstream `ArchivedWorkspaceScreen`).

use crate::bridge::{BridgeCommand, ProjectReply, WorkspaceInspection};
use crate::i18n::{tr, trf};
use crate::state::{HistoryEntry, HistoryReply, Page, State, displayed_host};
use crate::theme::{Theme, metrics, type_scale};
use crate::view::{self, session, sidebar};
use crate::{icons, sidebar_actions};
use paseo_protocol::WorkspaceRecoveryState;
use rune::{El, Tx, col, el, icon, row, text};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

/// How long the screen stays for the agent of a workspace that is back (upstream
/// `POST_UNARCHIVE_HANDOFF_TIMEOUT_MS`).
const HANDOFF: Duration = Duration::from_millis(2_500);

pub(crate) struct ArchivedView {
    host: Option<String>,
    workspace_id: String,
    /// Opens once the workspace is back.
    agent: Option<HistoryEntry>,
    archived_at: Option<String>,
    inspection: Inspection,
    /// Why the last restore failed.
    error: Option<String>,
    /// Until when the agent of the workspace, which is back, is awaited.
    handoff: Option<Instant>,
    /// Tab was pressed here, so Enter belongs to what has the focus, if anything has.
    tabbed: bool,
}

enum Inspection {
    /// Asked for once the host is there.
    Waiting,
    Pending(HistoryReply<WorkspaceInspection>),
    Archived {
        name: String,
        branch: Option<String>,
    },
    Unavailable(String),
    Failed(String),
    NeedsHostUpgrade,
}

/// Shows an archived workspace, or goes to it when it is back already.
pub(crate) fn open(
    state: &mut State,
    workspace_id: &str,
    agent: Option<HistoryEntry>,
    archived_at: Option<String>,
) {
    state.open_menu = None;
    state.row_menu = None;
    state.close_remote_agent();
    state.page = Page::ArchivedWorkspace;
    state.history_controls.archived_view = Some(ArchivedView {
        host: displayed_host(state).map(str::to_owned),
        workspace_id: workspace_id.to_owned(),
        agent,
        archived_at,
        inspection: Inspection::Waiting,
        error: None,
        handoff: None,
        tabbed: false,
    });
    state.sync_settings_screen();
    if is_back(state, workspace_id) {
        enter(state);
    } else {
        inspect(state);
    }
}

fn is_back(state: &State, id: &str) -> bool {
    let mut workspaces = state.workspaces.iter();
    workspaces.any(|ws| ws.id == id && ws.archiving_at.is_none())
}

fn unarchiving(state: &State, id: &str) -> bool {
    let restoring = state.history_controls.recovery.restoring.as_ref();
    restoring.is_some_and(|(target, _)| target == id)
}

fn inspect(state: &mut State) {
    if !state.is_connected() || state.server_info.is_none() {
        return;
    }
    let supported = state.host_supports("workspaceRecovery");
    let Some(view) = &mut state.history_controls.archived_view else {
        return;
    };
    if !supported {
        view.inspection = Inspection::NeedsHostUpgrade;
        return;
    }
    let (reply, rx) = ProjectReply::channel();
    let command = BridgeCommand::InspectWorkspaceRecovery {
        workspace_id: view.workspace_id.clone(),
        reply,
    };
    let commands = state.bridge_commands.as_ref();
    if commands.is_some_and(|commands| commands.send(command).is_ok()) {
        view.inspection = Inspection::Pending(rx);
    }
}

/// Goes to the workspace, which is back, and to the agent that was asked for.
fn enter(state: &mut State) {
    let Some(view) = state.history_controls.archived_view.take() else {
        return;
    };
    sidebar_actions::open_workspace(state, &view.workspace_id);
    let Some(agent) = view.agent else {
        return;
    };
    if listed(state, &view.workspace_id, &agent.agent_id) {
        crate::state::select_agent(state, &view.workspace_id, &agent.agent_id);
    } else {
        crate::internal_link::open_archived(state, &agent);
    }
}

fn listed(state: &State, workspace: &str, agent: &str) -> bool {
    let mut workspaces = state.workspaces.iter();
    workspaces.any(|ws| ws.id == workspace && ws.agents.iter().any(|known| known.id == agent))
}

pub(crate) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    if state.page != Page::ArchivedWorkspace {
        state.history_controls.archived_view = None;
        return false;
    }
    let connected = state.is_connected();
    let host = displayed_host(state).map(str::to_owned);
    let Some(view) = &mut state.history_controls.archived_view else {
        state.page = Page::Workspace;
        return true;
    };
    if view.host.is_some() && host.is_some() && view.host != host {
        close(state);
        return true;
    }
    let id = view.workspace_id.clone();
    if is_back(state, &id) && !unarchiving(state, &id) {
        let view = state.history_controls.archived_view.as_mut().unwrap();
        let agent = view.agent.as_ref().map(|agent| agent.agent_id.clone());
        let now = Instant::now();
        let left = *view.handoff.get_or_insert(now + HANDOFF);
        if agent.is_none_or(|agent| listed(state, &id, &agent)) || left <= now {
            enter(state);
            return true;
        }
        tx.wake_after(left - now);
        return false;
    }
    let view = state.history_controls.archived_view.as_mut().unwrap();
    if !connected {
        let waiting = matches!(view.inspection, Inspection::Waiting);
        view.inspection = Inspection::Waiting;
        return !waiting;
    }
    match &view.inspection {
        Inspection::Waiting => {
            inspect(state);
            let view = state.history_controls.archived_view.as_ref();
            view.is_some_and(|view| !matches!(view.inspection, Inspection::Waiting))
        }
        Inspection::Pending(rx) => {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    let lang = state.settings.lang();
                    Err(tr(lang, "ホストが接続されていません").into())
                }
            };
            view.inspection = match result {
                Ok(WorkspaceInspection {
                    state: found,
                    archived_at,
                }) => {
                    if archived_at.is_some() {
                        view.archived_at = archived_at;
                    }
                    inspected(found, state.settings.lang())
                }
                Err(error) => Inspection::Failed(error),
            };
            true
        }
        _ => false,
    }
}

fn inspected(found: WorkspaceRecoveryState, lang: crate::i18n::Lang) -> Inspection {
    match found {
        WorkspaceRecoveryState::Recoverable {
            workspace_name,
            action,
            branch,
            ..
        } => match action.as_str() {
            "unarchive" | "recreate_directory" => Inspection::Archived {
                name: workspace_name,
                branch: None,
            },
            // The host creates the worktree again, on this branch.
            "restore" => Inspection::Archived {
                name: workspace_name,
                branch: branch.into_option(),
            },
            _ => Inspection::Unavailable(
                tr(
                    lang,
                    "このワークスペースのアーカイブを解除するには Paseo を更新してください",
                )
                .into(),
            ),
        },
        WorkspaceRecoveryState::Unavailable { message, .. } => Inspection::Unavailable(message),
    }
}

fn close(state: &mut State) {
    state.history_controls.archived_view = None;
    state.page = Page::Workspace;
    state.sync_settings_screen();
}

fn unarchive(state: &mut State) {
    let Some(view) = &mut state.history_controls.archived_view else {
        return;
    };
    if !matches!(view.inspection, Inspection::Archived { .. }) {
        return;
    }
    view.error = None;
    let id = view.workspace_id.clone();
    sidebar_actions::recover_workspace(state, &id);
}

/// A restore failed. Whether the screen of the workspace shows why.
pub(crate) fn restore_failed(state: &mut State, id: &str, message: &str) -> bool {
    let shown = state.page == Page::ArchivedWorkspace;
    let view = state.history_controls.archived_view.as_mut();
    let Some(view) = view.filter(|view| shown && view.workspace_id == id) else {
        return false;
    };
    view.error = Some(message.to_owned());
    true
}

/// Enter unarchives, wherever the focus was left by what opened the screen.
pub(crate) fn key(state: &mut State, event: &rune::KeyEvent, tx: &Tx) -> bool {
    if state.page != Page::ArchivedWorkspace || state.open_menu.is_some() {
        return false;
    }
    let Some(view) = &mut state.history_controls.archived_view else {
        return false;
    };
    if event.key == rune::Key::Tab {
        view.tabbed = true;
    }
    if event.key != rune::Key::Enter
        || event.mods != rune::Mods::default()
        || tx.key_repeat()
        || tx.text_focused()
        || view.tabbed && tx.focused().is_some()
        || !matches!(view.inspection, Inspection::Archived { .. })
    {
        return false;
    }
    unarchive(state);
    true
}

pub(crate) fn pane(state: &State, t: &Theme, chrome: view::Chrome) -> El {
    let sidebar_visible = state.sidebar_visible();
    let mut header = row()
        .w_full()
        .h(metrics::HEADER_HEIGHT)
        .pl(if sidebar_visible {
            12.0
        } else {
            chrome.content_start()
        })
        .pr(chrome.content_end(12.0))
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .window_drag();
    if !sidebar_visible {
        header.push_child(sidebar::sidebar_toggle(state, t));
        header.push_child(sidebar::connection_status(state, t));
    }
    let shown = state.history_controls.archived_view.as_ref();
    col()
        .key("archived-workspace")
        .role("region")
        .label(tr(state.settings.lang(), "アーカイブ済み"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .fill(t.surface0)
        .child(header)
        .children(view::error_banner(state, t))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .px(24.0)
                .children(shown.map(|shown| content(state, shown, t))),
        )
}

fn content(state: &State, view: &ArchivedView, t: &Theme) -> El {
    let lang = state.settings.lang();
    if let crate::state::ConnectionStatus::Disconnected { reason } = &state.connection {
        let host = crate::state::displayed_host_label(state);
        let manage = tr(lang, "ホストを管理");
        // The connection is retried without being asked.
        let manage = view::action_button(
            "workspace-manage-host",
            manage,
            manage,
            true,
            t.surface2,
            t.foreground,
            |state, _| sidebar_actions::manage_hosts(state),
        );
        let title = trf(lang, "{0} はオフラインです", &[&host]);
        return notice(&title, reason, true, vec![manage], t);
    }
    match &view.inspection {
        Inspection::Waiting | Inspection::Pending(_) => {
            let label = if state.is_connected() {
                tr(lang, "ワークスペースを読み込み中")
            } else {
                tr(lang, "接続中")
            };
            session::history_spinner("workspace-loading".into(), label, t)
        }
        Inspection::Archived { name, branch } => archived(state, view, name, branch.as_deref(), t),
        Inspection::NeedsHostUpgrade => notice(
            tr(
                lang,
                "このワークスペースのアーカイブを解除するにはホストを更新してください",
            ),
            &crate::state::displayed_host_label(state),
            false,
            vec![back(lang, t)],
            t,
        ),
        Inspection::Unavailable(message) => notice(
            tr(lang, "ワークスペースを利用できません"),
            message,
            false,
            vec![back(lang, t)],
            t,
        ),
        Inspection::Failed(error) => {
            let retry = tr(lang, "再試行");
            let retry = view::action_button(
                "workspace-recovery-retry",
                retry,
                retry,
                true,
                t.accent,
                t.accent_foreground,
                |state, _| {
                    if let Some(view) = &mut state.history_controls.archived_view {
                        view.inspection = Inspection::Waiting;
                    }
                    inspect(state);
                },
            );
            notice(
                tr(lang, "ワークスペースを確認できませんでした"),
                error,
                true,
                vec![retry, back(lang, t)],
                t,
            )
        }
    }
}

fn back(lang: crate::i18n::Lang, t: &Theme) -> El {
    let label = tr(lang, "戻る");
    view::action_button(
        "workspace-recovery-back",
        label,
        label,
        true,
        t.surface2,
        t.foreground,
        |state, _| close(state),
    )
}

fn line(key: &str, content: &str, font: rune::TextStyle, ink: rune::Color) -> El {
    text(content.to_owned())
        .key(key)
        .font(font)
        .color(ink)
        .align(rune::Align::Center)
        .wrap()
}

fn notice(title: &str, detail: &str, failed: bool, actions: Vec<El>, t: &Theme) -> El {
    let ink = if failed {
        t.destructive
    } else {
        t.foreground_muted
    };
    col()
        .items_center()
        .gap(12.0)
        .max_w(520.0)
        .child(line(
            "workspace-recovery-title",
            title,
            type_scale::base(),
            t.foreground,
        ))
        .child(line(
            "workspace-recovery-detail",
            detail,
            type_scale::base(),
            ink,
        ))
        .child(row().gap(8.0).center().children(actions))
}

fn archived(state: &State, view: &ArchivedView, name: &str, branch: Option<&str>, t: &Theme) -> El {
    let lang = state.settings.lang();
    let now = state
        .history_controls
        .scene_now_ms
        .unwrap_or_else(crate::pull_request::now_millis);
    let at = view.archived_at.as_deref();
    let time = match at.and_then(|at| crate::locale_time::format_time_ago(at, now, lang)) {
        Some(time) => trf(lang, "アーカイブ: {0}", &[&time]),
        None => tr(lang, "アーカイブ済み").to_owned(),
    };
    let mut facts = col()
        .items_center()
        .gap(8.0)
        .max_w(520.0)
        .child(line(
            "workspace-archived-name",
            name,
            type_scale::lg(),
            t.foreground,
        ))
        .child(line(
            "workspace-archived-time",
            &time,
            type_scale::base(),
            t.foreground_muted,
        ));
    if let Some(branch) = branch {
        facts.push_child(
            row()
                .key("workspace-archived-branch")
                .gap(8.0)
                .mt(8.0)
                .child(
                    text(tr(lang, "ブランチ"))
                        .font(type_scale::sm())
                        .color(t.foreground_muted),
                )
                .child(
                    text(branch.to_owned())
                        .font(type_scale::sm())
                        .color(t.foreground)
                        .shrink()
                        .truncate(),
                ),
        );
    }
    if let Some(error) = &view.error {
        facts.push_child(line(
            "workspace-recovery-error",
            error,
            type_scale::base(),
            t.destructive,
        ));
    }
    let running = unarchiving(state, &view.workspace_id) || view.handoff.is_some();
    let label = if running {
        tr(lang, "アーカイブを解除中")
    } else if view.error.is_some() {
        tr(lang, "再試行")
    } else {
        tr(lang, "アーカイブを解除")
    };
    let enabled = !running && state.history_controls.recovery.restoring.is_none();
    let ink = t.accent_foreground;
    let mut button = row()
        .key("workspace-recovery-action")
        .role("button")
        .label(label)
        .disabled(!enabled)
        .focusable(enabled)
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .center()
        .radius(8.0)
        .fill(if enabled {
            t.accent
        } else {
            t.accent.alpha(0.6)
        })
        .child(if running {
            session::history_spinner("workspace-recovery-spinner".into(), label, t)
        } else {
            icon(icons::named("archive-restore"), metrics::ICON_SM).color(ink)
        })
        .child(text(label).font(type_scale::base_medium()).color(ink));
    if enabled {
        button.push_child(text("↵").font(type_scale::sm()).color(ink.alpha(0.7)));
        button = button.on_press(unarchive);
    }
    col()
        .items_center()
        .gap(32.0)
        .child(el().child(icon(&icons::ARCHIVE, 40.0).color(t.foreground_muted)))
        .child(facts)
        .child(button)
}

#[cfg(test)]
pub(crate) fn awaited_agent(state: &State) -> Option<&str> {
    let view = state.history_controls.archived_view.as_ref()?;
    Some(view.agent.as_ref()?.agent_id.as_str())
}

/// Fills the screen for the `archived-workspace` scene.
pub(crate) fn scene(state: &mut State, name: &str, branch: &str, archived_at: &str, now: &str) {
    open(state, "archived", None, Some(archived_at.to_owned()));
    state.history_controls.scene_now_ms = crate::sidebar_model::iso_millis(now);
    if let Some(view) = &mut state.history_controls.archived_view {
        view.inspection = Inspection::Archived {
            name: name.to_owned(),
            branch: Some(branch.to_owned()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ConnectionStatus;
    use std::sync::mpsc::Receiver;

    fn live() -> (State, Receiver<BridgeCommand>) {
        let (commands, received) = std::sync::mpsc::channel();
        let mut state = State::default();
        state.live_mode = true;
        state.directory_loaded = true;
        state.bridge_commands = Some(commands);
        state.connection = ConnectionStatus::Connected {
            endpoint: "test".into(),
        };
        state.server_info = Some(crate::state::ServerInfoView {
            server_id: "host".into(),
            features: ["workspaceRecovery".into(), "workspaceArchiveList".into()].into(),
            ..Default::default()
        });
        (state, received)
    }

    fn agent(id: &str) -> HistoryEntry {
        HistoryEntry {
            agent_id: id.into(),
            title: id.into(),
            workspace_id: Some("gone".into()),
            has_workspace_placement: true,
            archived: true,
            archive: None,
            provider: "Claude Code".into(),
            status_label: String::new(),
            cwd: "/repo".into(),
            updated: "2026-12-01T00:00:00Z".into(),
        }
    }

    fn found(action: &str) -> WorkspaceInspection {
        WorkspaceInspection {
            state: WorkspaceRecoveryState::Recoverable {
                workspace_id: "gone".into(),
                workspace_name: "Bookmarks".into(),
                action: action.into(),
                branch: paseo_protocol::RequiredNullable(Some("fix/bookmarks".into())),
            },
            archived_at: Some("2026-12-01T00:00:00Z".into()),
        }
    }

    fn runtime(state: State) -> rune::Runtime<State> {
        let mut rt = rune::Runtime::new(state, crate::view, (1200., 800.), rune::Env::default());
        rt.on_key = crate::spec().on_key;
        rt.frame(0.);
        rt
    }

    fn step(rt: &mut rune::Runtime<State>) {
        rt.update(|state, tx| {
            poll(state, tx);
        });
        rt.frame(0.1);
    }

    /// Answers the inspection.
    fn answer(
        rt: &mut rune::Runtime<State>,
        received: &Receiver<BridgeCommand>,
        result: Result<WorkspaceInspection, String>,
    ) {
        let reply = received.try_iter().find_map(|command| match command {
            BridgeCommand::InspectWorkspaceRecovery {
                workspace_id,
                reply,
            } if workspace_id == "gone" => Some(reply),
            _ => None,
        });
        reply.expect("inspection").send(result);
        step(rt);
    }

    fn restore(
        rt: &mut rune::Runtime<State>,
        received: &Receiver<BridgeCommand>,
        result: Result<(), String>,
    ) {
        let reply = received.try_iter().find_map(|command| match command {
            BridgeCommand::RecoverWorkspace {
                workspace_id,
                reply,
            } if workspace_id == "gone" => Some(reply),
            _ => None,
        });
        reply.expect("restore").send(result);
        rt.update(|state, tx| {
            sidebar_actions::poll_history(state, tx);
        });
        rt.frame(0.1);
    }

    fn come_back(state: &mut State, agents: &[&str]) {
        let session = |id: &&str| crate::state::AgentSession {
            id: (*id).into(),
            ..Default::default()
        };
        state.workspaces.push(crate::state::Workspace {
            id: "gone".into(),
            agents: agents.iter().map(session).collect(),
            ..Default::default()
        });
    }

    #[test]
    fn enter_unarchives_and_the_agent_opens_once_it_is_back() {
        let (mut state, received) = live();
        crate::internal_link::open_archived(&mut state, &agent("past"));
        let mut rt = runtime(state);
        assert!(rt.find("workspace-loading").is_some());
        answer(&mut rt, &received, Ok(found("restore")));
        for key in [
            "workspace-archived-name",
            "workspace-archived-time",
            "workspace-archived-branch",
        ] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        assert!(received.try_recv().is_err(), "nothing is restored yet");

        rt.key(rune::Key::Enter.into());
        rt.frame(0.1);
        restore(&mut rt, &received, Err("No space left".into()));
        assert!(rt.find("workspace-recovery-error").is_some());
        assert!(rt.state.visible_error.is_none());

        rt.click("workspace-recovery-action");
        rt.frame(0.1);
        assert!(rt.find("workspace-recovery-spinner").is_some());
        assert!(rt.find("workspace-recovery-error").is_none());
        restore(&mut rt, &received, Ok(()));
        rt.update(|state, _| come_back(state, &[]));
        step(&mut rt);
        assert_eq!(
            rt.state.page,
            Page::ArchivedWorkspace,
            "waits for the agent"
        );
        rt.update(|state, _| {
            state.workspaces.retain(|ws| ws.id != "gone");
            come_back(state, &["past"]);
        });
        step(&mut rt);
        assert_eq!(rt.state.page, Page::Workspace);
        assert_eq!(rt.state.selected_workspace, "gone");
        assert_eq!(rt.state.selected_agent, "past");
    }

    #[test]
    fn a_workspace_opens_even_when_none_is_left() {
        let (mut state, received) = live();
        state.workspaces.clear();
        open(&mut state, "gone", None, None);
        let mut rt = runtime(state);
        answer(&mut rt, &received, Ok(found("unarchive")));
        assert!(rt.find("workspace-archived-name").is_some());
        assert!(rt.find("workspace-archived-branch").is_none());
        // Unarchived elsewhere.
        rt.update(|state, _| come_back(state, &[]));
        step(&mut rt);
        assert_eq!(rt.state.page, Page::Workspace);
        assert_eq!(rt.state.selected_workspace, "gone");
    }

    #[test]
    fn what_cannot_be_restored_offers_a_way_back() {
        let (mut state, received) = live();
        open(&mut state, "gone", None, None);
        let mut rt = runtime(state);
        answer(&mut rt, &received, Err("timed out".into()));
        rt.click("workspace-recovery-retry");
        let gone = WorkspaceRecoveryState::Unavailable {
            workspace_id: "gone".into(),
            reason: "missing".into(),
            message: "It was deleted".into(),
        };
        let gone = WorkspaceInspection {
            state: gone,
            archived_at: None,
        };
        answer(&mut rt, &received, Ok(gone));
        assert!(rt.find("workspace-recovery-action").is_none());
        rt.key(rune::Key::Enter.into());
        rt.frame(0.1);
        assert!(received.try_recv().is_err());
        rt.click("workspace-recovery-back");
        assert_eq!(rt.state.page, Page::Workspace);

        // A host that cannot unarchive, and one that is away.
        rt.update(|state, _| {
            state.server_info.as_mut().unwrap().features.clear();
            open(state, "gone", None, None);
        });
        rt.frame(0.1);
        assert!(rt.find("workspace-recovery-back").is_some());
        rt.update(|state, _| {
            state.connection = ConnectionStatus::Disconnected {
                reason: "gone".into(),
            };
        });
        step(&mut rt);
        assert!(rt.find("workspace-manage-host").is_some());
        rt.update(|state, _| {
            state.connection = ConnectionStatus::Connecting {
                endpoint: "test".into(),
            };
        });
        step(&mut rt);
        assert!(rt.find("workspace-loading").is_some());
        rt.update(|state, _| {
            state.connection = ConnectionStatus::Connected {
                endpoint: "test".into(),
            };
            let server = state.server_info.as_mut().unwrap();
            server.features.insert("workspaceRecovery".into());
        });
        step(&mut rt);
        answer(&mut rt, &received, Ok(found("unarchive")));
        assert!(rt.find("workspace-recovery-action").is_some());
    }
}
