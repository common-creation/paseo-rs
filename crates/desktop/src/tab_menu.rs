//! Tab actions keep identities across reordering and directory updates.
use crate::closed_tabs::ClosedTab;
use crate::explorer::ExplorerTab;
use crate::explorer_tabs::Closes;
use crate::i18n::{Lang, tr, trf};
use crate::shortcuts::{PANE_BINDINGS, PaneAction};
use crate::state::{
    ActiveTab, AgentSession, ComposerDraftKey, EXPLORER_PANE, State, WorkspaceTab,
    WorkspaceTabSlot as Slot, remove_workspace_tab, select_workspace_tab, show_agent,
};
use crate::view::pane_key;
use crate::{bridge::BridgeCommand, sidebar_archive::toast, theme::Theme, view::action_button};
use rune::{Color, El, Key, PointerPress, TextEdit, Tx, row, text};
use rune_kit::{Dialog, Kit, Menu, MenuItem, TextInput, context_menu};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum RenameTarget {
    Agent(String),
    Terminal(String),
}

/// The tabs that close: of the focused pane, or of the Explorer, where its own views can be
/// among them.
enum Closing {
    Pane(Vec<Slot>),
    Explorer(Vec<Slot>, Vec<ExplorerTab>),
}

#[derive(Default)]
pub(crate) struct TabActions {
    menu: Option<(String, Slot, PointerPress)>,
    confirm: Option<(String, Closing, CloseWarning)>,
    rename: Option<(String, RenameTarget)>,
    input: TextEdit,
}

impl TabActions {
    pub(crate) fn asks_to_close(&self) -> bool {
        self.confirm.is_some()
    }

    pub(crate) fn restore_confirmation(&mut self, previous: Self) {
        self.confirm = previous.confirm;
    }
}

/// Upstream `buildProviderCommand`: walks a derived provider's `extends` chain to the first one
/// with a command, setting the environment of each. Without `CLAUDE_CONFIG_DIR`, for example, the
/// CLI reads another directory and cannot find the session. `providers` is the daemon's config.
pub(crate) fn resume_command(
    provider: &str,
    session_id: &str,
    providers: &serde_json::Value,
) -> Option<String> {
    let id = session_id.trim();
    if id.is_empty() {
        return None;
    }
    // Agent views show this name in place of the id.
    let mut current = if provider == "Claude Code" {
        "claude"
    } else {
        provider
    };
    let mut chain = vec![];
    let command = loop {
        if chain.contains(&current) {
            return None;
        }
        chain.push(current);
        match current {
            "claude" => break "claude --resume",
            "codex" => break "codex resume",
            "hermes" => break "hermes --resume",
            "pi" => break "pi --session",
            "omp" => break "omp --session",
            "opencode" => break "opencode --session",
            _ => current = providers[current]["extends"].as_str()?,
        }
    };
    // The derived profile's values win over its base's.
    let mut env = serde_json::Map::new();
    for id in chain.iter().rev() {
        let values = providers[*id]["env"].as_object();
        for (name, value) in values.into_iter().flatten() {
            if env_name(name) && value.is_string() {
                env.insert(name.clone(), value.clone());
            }
        }
    }
    let mut line = String::new();
    for (name, value) in &env {
        line += &format!("{name}={} ", shell_quote(value.as_str()?));
    }
    Some(format!("{line}{command} {id}"))
}

fn env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn shell_quote(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=@%+-".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Copies the command once the host has answered with its provider settings.
fn request_resume_command(s: &mut State, tx: &mut Tx, provider: String, session: Option<String>) {
    let Some(session_id) = session.filter(|id| !id.trim().is_empty()) else {
        return copy_resume_command(s, tx, None);
    };
    let plain = resume_command(&provider, &session_id, &serde_json::Value::Null);
    let sent = s.live_mode
        && crate::state::displayed_host(s)
            .map(str::to_owned)
            .is_some_and(|server_id| {
                crate::state::send_host_command(
                    s,
                    BridgeCommand::ResumeCommand {
                        server_id,
                        provider,
                        session_id,
                    },
                )
            });
    if !sent {
        copy_resume_command(s, tx, plain);
    }
}

pub(crate) fn copy_resume_command(s: &mut State, tx: &mut Tx, command: Option<String>) {
    let lang = s.settings.lang();
    if let Some(command) = command {
        tx.copy(command);
        toast(s, tr(lang, "再開コマンドをコピーしました"));
    } else {
        toast(s, tr(lang, "再開コマンドを取得できません"));
    }
}

fn targets(tabs: &[Slot], anchor: &Slot, scope: Closes) -> Vec<Slot> {
    let Some(index) = tabs.iter().position(|tab| tab == anchor) else {
        return vec![];
    };
    tabs.iter()
        .enumerate()
        .filter(|(i, tab)| {
            !matches!(tab, Slot::PendingAgent(_))
                && match scope {
                    Closes::Left => *i < index,
                    Closes::Right => *i > index,
                    Closes::Others => *i != index,
                    Closes::Itself => *i == index,
                }
        })
        .map(|(_, tab)| tab.clone())
        .collect()
}

fn agent<'a>(s: &'a State, id: &str) -> Option<&'a AgentSession> {
    s.selected_workspace()?.agents.iter().find(|a| a.id == id)
}

fn send(s: &mut State, command: BridgeCommand) -> bool {
    let lang = s.settings.lang();
    if !s.live_mode
        || (s.is_connected()
            && s.bridge_commands
                .as_ref()
                .is_some_and(|tx| tx.send(command).is_ok()))
    {
        return true;
    }
    toast(s, tr(lang, "ホストが接続されていません"));
    false
}

pub(crate) fn close(s: &mut State, tab: Slot) -> bool {
    request_close(
        s,
        targets(s.selected_workspace_tabs(), &tab, Closes::Itself),
    )
}

fn archive_id<'a>(s: &State, tab: &'a Slot) -> Option<&'a str> {
    let id = tab.agent_id()?;
    agent(s, id)
        .is_none_or(|a| a.parent_agent_id.is_none())
        .then_some(id)
}

struct CloseWarning {
    title: String,
    message: String,
    action: &'static str,
}

/// `together` is the question to ask before closing tabs at once.
fn close_warning(s: &State, tabs: &[Slot], together: Option<&'static str>) -> Option<CloseWarning> {
    close_warning_with(s, tabs, &[], together)
}

/// Whether closing a draft's tab loses something.
fn unsaved_draft(s: &State, key: &ComposerDraftKey) -> bool {
    let fork = s.compose.drafts.get(key);
    let fork = fork.and_then(|draft| draft.fork.as_ref());
    !s.compose.creating.contains_key(key)
        && (!s.composer_is_empty(key) || fork.is_some_and(|fork| fork.history.is_some()))
}

/// The same with `views` of the Explorer closing too.
fn close_warning_with(
    s: &State,
    tabs: &[Slot],
    views: &[ExplorerTab],
    together: Option<&'static str>,
) -> Option<CloseWarning> {
    let lang = s.settings.lang();
    let panels = s.modified_explorer_tabs(views);
    let dirty_files: Vec<_> = tabs
        .iter()
        .filter_map(|tab| {
            let Slot::Other(tab) = tab else {
                return None;
            };
            match tab.content() {
                WorkspaceTab::File { path } => {
                    let file = s.file_tab(&tab.file_id()?)?;
                    file.unsaved().then_some(path.as_str())
                }
                tab => Some(s.modified_plugin_panel(tab)?.title.as_str()),
            }
        })
        .chain(panels.map(|panel| panel.title.as_str()))
        .collect();
    let modified = tabs
        .iter()
        .filter(|tab| {
            let Slot::Other(WorkspaceTab::NewAgent { id } | WorkspaceTab::NewWorkspace { id }) =
                tab
            else {
                return false;
            };
            unsaved_draft(s, &ComposerDraftKey::draft_tab(&s.selected_workspace, *id))
        })
        .count();
    let agents = tabs.iter().filter_map(|tab| archive_id(s, tab)).count();
    let terminals = tabs
        .iter()
        .filter(|tab| matches!(tab, Slot::Other(WorkspaceTab::Terminal { .. })))
        .count();
    // Upstream `closeTerminalMessage`.
    let terminal_notice = if terminals > 1 {
        trf(
            lang,
            "{0}件のターミナルで実行中のプロセスはすぐに停止されます。",
            &[&terminals.to_string()],
        )
    } else {
        tr(
            lang,
            "このターミナルで実行中のプロセスはすぐに停止されます。",
        )
        .to_owned()
    };
    if let Some(title) = together {
        let others = tabs.len() + views.len() - agents;
        let mut message = match (agents, others) {
            (0, _) => trf(lang, "{0}件のタブを閉じます。", &[&others.to_string()]),
            (_, 0) => trf(
                lang,
                "{0}件のエージェントをアーカイブします。",
                &[&agents.to_string()],
            ),
            _ => trf(
                lang,
                "{0}件のエージェントをアーカイブし、{1}件のタブを閉じます。",
                &[&agents.to_string(), &others.to_string()],
            ),
        };
        let unsaved = modified + dirty_files.len();
        if unsaved > 0 {
            message.push_str("\n\n");
            message.push_str(&trf(
                lang,
                "{0} 個のタブに未保存の変更があります。閉じると下書きが破棄されます。",
                &[&unsaved.to_string()],
            ));
        }
        if terminals > 0 {
            message.push_str("\n\n");
            message.push_str(&terminal_notice);
        }
        return Some(CloseWarning {
            title: tr(lang, title).to_owned(),
            message,
            action: tr(lang, "閉じる"),
        });
    }
    let running = tabs.iter().any(|tab| {
        archive_id(s, tab)
            .and_then(|id| agent(s, id))
            .is_some_and(AgentSession::turn_running)
    });
    if modified == 0 && !running && dirty_files.is_empty() {
        // Upstream confirms closing a terminal tab: its process is killed.
        return (terminals > 0).then(|| CloseWarning {
            title: if terminals > 1 {
                trf(
                    lang,
                    "{0}件のターミナルを閉じますか？",
                    &[&terminals.to_string()],
                )
            } else {
                tr(lang, "ターミナルを閉じますか？").to_owned()
            },
            message: terminal_notice,
            action: tr(lang, "閉じる"),
        });
    }
    let mut message = String::new();
    let mut append = |part: &str| {
        if lang == Lang::En && !message.is_empty() {
            message.push(' ');
        }
        message.push_str(part);
    };
    if agents > 0 {
        append(&trf(
            lang,
            "{0}件のエージェントをアーカイブします。",
            &[&agents.to_string()],
        ));
        if running {
            append(tr(lang, "実行中のエージェントは停止します。"));
        }
    }
    if modified > 0 {
        if tabs.len() == 1 {
            append(tr(
                lang,
                "このタブには未保存の変更があります。閉じると下書きの本文と添付ファイルが破棄されます。",
            ));
        } else {
            append(&trf(
                lang,
                "{0} 個のタブに未保存の変更があります。閉じると下書きの本文と添付ファイルが破棄されます。",
                &[&modified.to_string()],
            ));
        }
    }
    if let [path] = dirty_files.as_slice() {
        append(&trf(
            lang,
            "「{0}」には未保存の変更があります。閉じると下書きが破棄されます。",
            &[path],
        ));
    } else if !dirty_files.is_empty() {
        append(&trf(
            lang,
            "{0} 件のファイルの未保存の変更が破棄されます（{1}）。",
            &[
                &dirty_files.len().to_string(),
                &dirty_files.join(tr(lang, "、")),
            ],
        ));
    }
    if terminals > 0 {
        append(&terminal_notice);
    }
    Some(CloseWarning {
        title: if running {
            tr(lang, "実行中のエージェントをアーカイブしますか？").to_owned()
        } else {
            tr(lang, "未保存の変更").to_owned()
        },
        message,
        action: if modified > 0 || !dirty_files.is_empty() {
            tr(lang, "保存せずに閉じる")
        } else {
            tr(lang, "アーカイブ")
        },
    })
}

fn request_close(s: &mut State, tabs: Vec<Slot>) -> bool {
    let warning = close_warning(s, &tabs, None);
    request_close_with_warning(s, tabs, warning)
}

pub(crate) fn request_pane_close(s: &mut State) -> bool {
    let tabs = s.selected_workspace_tabs().to_vec();
    let warning = close_warning(s, &tabs, Some("ペインを閉じますか？"));
    request_close_with_warning(s, tabs, warning)
}

fn request_close_with_warning(
    s: &mut State,
    tabs: Vec<Slot>,
    warning: Option<CloseWarning>,
) -> bool {
    if tabs.is_empty() || s.tab_actions.confirm.is_some() {
        return false;
    }
    if let Some(warning) = warning {
        let workspace = s.selected_workspace.clone();
        s.tab_actions.confirm = Some((workspace, Closing::Pane(tabs), warning));
    } else {
        commit_close(s, tabs);
    }
    true
}

/// Closes tabs of the Explorer, among them `slots` of its pane.
pub(crate) fn request_explorer_close(
    s: &mut State,
    slots: Vec<Slot>,
    mut views: Vec<ExplorerTab>,
    together: Option<&'static str>,
) {
    if s.tab_actions.confirm.is_some() {
        return;
    }
    views.retain(|tab| !matches!(tab, ExplorerTab::Slot(_)));
    match close_warning_with(s, &slots, &views, together) {
        Some(warning) => {
            let workspace = s.selected_workspace.clone();
            let closing = Closing::Explorer(slots, views);
            s.tab_actions.confirm = Some((workspace, closing, warning));
        }
        None => commit_explorer_close(s, slots, views),
    }
}

fn commit_explorer_close(s: &mut State, slots: Vec<Slot>, mut views: Vec<ExplorerTab>) {
    views.extend(slots.iter().cloned().map(ExplorerTab::Slot));
    s.close_explorer_tabs_with(&views, |s| {
        let focused = s.focused_pane_id();
        s.remember_workspace_tab();
        s.focus_pane(EXPLORER_PANE);
        commit_close(s, slots);
        if let Some(focused) = focused
            && focused != EXPLORER_PANE
        {
            s.focus_pane(focused);
        }
    });
}

pub(crate) fn archive_agent_tab(s: &mut State, id: &str) -> bool {
    if !send(s, BridgeCommand::ArchiveAgents(vec![id.to_owned()])) {
        return false;
    }
    finish_close(s, vec![Slot::Agent(id.to_owned())], true);
    true
}

fn commit_close(s: &mut State, mut tabs: Vec<Slot>) {
    let current = s.selected_workspace_tabs();
    tabs.retain_mut(|tab| {
        if let Slot::PendingAgent(id) = tab
            && let Some(listed) = current
                .iter()
                .find(|slot| matches!(slot, Slot::Agent(a) if a == id))
        {
            *tab = listed.clone();
            return true;
        }
        current.contains(tab)
    });
    let mut agents: Vec<_> = tabs
        .iter()
        .filter_map(|tab| archive_id(s, tab))
        .map(str::to_owned)
        .collect();
    let running = |id: &String| agent(s, id).is_some_and(|a| a.status.can_interrupt());
    let held = agents.first().filter(|id| {
        // Several tabs that close at once do not wait.
        let waits = tabs.len() == 1 && !running(id);
        waits && s.live_mode && s.is_connected() && s.bridge_commands.is_some()
    });
    let held = held.cloned();
    if !agents.is_empty()
        && held.is_none()
        && !send(s, BridgeCommand::ArchiveAgents(agents.clone()))
    {
        tabs.retain(|tab| archive_id(s, tab).is_none());
        agents.clear();
    }
    remember_closed(s, &tabs, &agents);
    if let Some(agent) = held {
        s.closed_tabs.hold(agent);
    }
    let terminals: Vec<String> = tabs
        .iter()
        .filter_map(|tab| match tab {
            Slot::Other(WorkspaceTab::Terminal { terminal_id }) => Some(terminal_id.clone()),
            _ => None,
        })
        .collect();
    crate::terminal::closed(s, &terminals);
    finish_close(s, tabs, false);
}

/// Remembers tabs of the focused pane that are about to close, for opening them again.
pub(crate) fn remember_closed(s: &mut State, tabs: &[Slot], archived: &[String]) {
    let pane = s.focused_pane_id().unwrap_or_default();
    let closed = |tabs: &[Slot]| -> Vec<_> { tabs.iter().cloned().map(ClosedTab::Main).collect() };
    let order = closed(s.selected_workspace_tabs());
    crate::closed_tabs::remember(s, pane, &order, &closed(tabs), archived);
}

/// Closes the tabs. An active one gives way to the tab it was opened from, then to the tab on its
/// right, then on its left. A pane that loses its last tab returns to that opener anywhere.
pub(crate) fn finish_close(s: &mut State, tabs: Vec<Slot>, archive_children: bool) {
    let ws = s.selected_workspace.clone();
    let order = s.selected_workspace_tabs().to_vec();
    let active = match &s.active_tab {
        ActiveTab::Other(tab) => Slot::Other(tab.clone()),
        ActiveTab::Agent => s.compose.pending_selection.as_ref().map_or_else(
            || Slot::Agent(s.selected_agent.clone()),
            |(_, id)| Slot::PendingAgent(id.clone()),
        ),
    };
    let survivor = |tab: &&Slot| !tabs.contains(tab) && !matches!(tab, Slot::PendingAgent(_));
    let parent = s
        .tab_parents
        .iter()
        .find(|(workspace, tab, _)| *workspace == ws && *tab == active && tabs.contains(tab))
        .map(|(_, _, parent)| parent.clone());
    s.tab_parents.retain(|(workspace, tab, parent)| {
        *workspace != ws || !(tabs.contains(tab) || tabs.contains(parent))
    });
    let fallback = order
        .iter()
        .position(|slot| slot == &active)
        .filter(|_| tabs.contains(&active))
        .and_then(|i| {
            order
                .iter()
                .filter(|tab| parent.as_ref() == Some(*tab))
                .chain(&order[i + 1..])
                .chain(order[..i].iter().rev())
                .find(survivor)
        });
    for tab in &tabs {
        if let Slot::Other(other) = tab {
            remove_workspace_tab(s, other);
        }
    }
    for (index, slot) in order.iter().enumerate() {
        if let Slot::Agent(id) | Slot::PendingAgent(id) = slot
            && tabs.contains(slot)
        {
            if !archive_children && archive_id(s, slot).is_none() {
                s.closed_child_tabs.insert(id.clone());
                continue;
            }
            let pane_id = s.workspace_tabs[&ws].focused_pane_id;
            s.pending_archives
                .insert(id.clone(), (ws.clone(), pane_id, index));
        }
    }
    if tabs.iter().any(|tab| tab.agent_id().is_some()) {
        s.reconcile_workspace_tabs();
        if !s.live_mode {
            for id in tabs.iter().filter_map(Slot::agent_id) {
                s.finish_tab_archive(id, None);
            }
        }
    }
    let lost_agent = tabs.contains(&Slot::Agent(s.selected_agent.clone()));
    if lost_agent {
        s.selected_agent = s
            .selected_workspace_tabs()
            .iter()
            .find_map(|tab| match tab {
                Slot::Agent(id) => Some(id.clone()),
                _ => None,
            })
            .unwrap_or_default();
    }
    if fallback.is_none()
        && let Some(parent) = parent.filter(|tab| !tabs.contains(tab))
        && let Some(pane) = s.selected_workspace_layout().and_then(|layout| {
            let mut panes = layout.panes();
            panes.find(|(pane, _)| pane.slots.contains(&parent))
        })
    {
        let pane = pane.0.id;
        s.focus_pane(pane);
        s.select_slot(Some(parent));
        return;
    }
    match fallback {
        Some(Slot::Agent(id)) => show_agent(s, &ws, id),
        other => {
            if let Some(Slot::Other(tab)) = other {
                select_workspace_tab(s, tab);
            }
            if lost_agent {
                s.notify_selected_agent();
            }
        }
    }
    s.sync_composer_owner();
}

/// Whether a tab of a workspace that is not shown can close without a question, which would come
/// up over another workspace.
fn closes_unasked(s: &State, workspace: &str, tab: &ExplorerTab) -> bool {
    match tab.slot() {
        Some(Slot::Other(WorkspaceTab::NewAgent { id })) => {
            !unsaved_draft(s, &ComposerDraftKey::draft_tab(workspace, id))
        }
        // Its process would stop.
        Some(Slot::Other(WorkspaceTab::Terminal { .. })) => false,
        Some(Slot::Agent(id) | Slot::PendingAgent(id)) => {
            let mut agents = s.workspaces.iter().flat_map(|ws| &ws.agents);
            !agents.any(|a| a.id == id && a.parent_agent_id.is_none() && a.turn_running())
        }
        Some(Slot::Other(tab)) => !tab.file_id().is_some_and(|file| {
            let file = s.files.get(&(workspace.to_owned(), file));
            file.is_some_and(|file| file.unsaved())
        }),
        None => true,
    }
}

/// Closes a tab of a workspace that is not shown, unless there is something to ask about.
pub(crate) fn close_hidden(s: &mut State, workspace: &str, pane: u64, tab: &ExplorerTab) {
    if !closes_unasked(s, workspace, tab) {
        return;
    }
    if let Some(slot) = tab.slot()
        && let Some(id) = slot.agent_id()
    {
        let mut agents = s.workspaces.iter().flat_map(|ws| &ws.agents);
        if agents.any(|agent| agent.id == id && agent.parent_agent_id.is_some()) {
            s.closed_child_tabs.insert(id.to_owned());
        } else {
            if !send(s, BridgeCommand::ArchiveAgents(vec![id.to_owned()])) {
                return;
            }
            let slots = s.workspace_tabs.get(workspace);
            let slots = slots.and_then(|layout| layout.pane(pane));
            let index = slots.and_then(|pane| pane.slots.iter().position(|open| *open == slot));
            let place = (workspace.to_owned(), pane, index.unwrap_or_default());
            s.pending_archives.insert(id.to_owned(), place);
        }
        s.reconcile_workspace_tabs();
        if !s.live_mode {
            s.finish_tab_archive(id, None);
        }
        return;
    }
    let mut parents = s.tab_parents.iter();
    let parent = parents
        .find(|(ws, child, _)| ws == workspace && ExplorerTab::of(child) == *tab)
        .map(|(_, _, parent)| parent.clone());
    if pane == EXPLORER_PANE {
        let selected = s.explorer_selected(workspace);
        let parent = parent.as_ref().map(ExplorerTab::of);
        let strip = s.explorer_strip_of(workspace);
        let index = strip.tabs.iter().position(|open| open == tab);
        strip.tabs.retain(|open| open != tab);
        strip.history.retain(|shown| shown != tab);
        let parent = parent.filter(|parent| strip.tabs.contains(parent));
        let next = parent.or_else(|| {
            let left = index?.checked_sub(1);
            let near = strip.tabs.get(index?);
            near.or_else(|| strip.tabs.get(left?)).cloned()
        });
        if selected.as_ref() == Some(tab) {
            strip.selected = None;
            match next {
                Some(next) => s.show_in_explorer(workspace, next),
                // Without tabs it has nothing to show.
                None => s.dock_explorer(workspace, false),
            }
        }
    }
    if let Some(slot) = tab.slot()
        && let Some(layout) = s.workspace_tabs.get_mut(workspace)
        && let Some(open) = layout.pane_mut(pane)
        && let Some(index) = open.slots.iter().position(|open| *open == slot)
    {
        let selected = open.selected.as_ref() == Some(&slot);
        open.detach(index);
        if selected && pane != EXPLORER_PANE {
            let left = index.checked_sub(1).and_then(|left| open.slots.get(left));
            let near = open.slots.get(index).or(left);
            let parent = parent.filter(|parent| open.slots.contains(parent));
            open.selected = parent.or_else(|| near.cloned());
        }
        if open.slots.is_empty() && pane != EXPLORER_PANE && layout.remove_pane(pane).is_some() {
            s.forget_pane_toolbar_density(workspace, pane);
        }
        s.tab_parents
            .retain(|(ws, tab, parent)| ws != workspace || !(*tab == slot || *parent == slot));
    }
    match tab.slot() {
        Some(Slot::Other(WorkspaceTab::Browser { browser_id })) => s.remove_browser(&browser_id),
        Some(Slot::Other(WorkspaceTab::ArchivedAgent { agent_id })) => {
            s.history_controls.archived_reads.remove(&agent_id);
            s.history_controls.archived_tabs.remove(&agent_id);
        }
        Some(Slot::Other(WorkspaceTab::NewAgent { id })) => {
            let key = ComposerDraftKey::draft_tab(workspace, id);
            if !s.compose.creating.contains_key(&key) {
                s.compose.forget_draft(&key);
            }
        }
        Some(Slot::Other(tab)) => {
            if let Some(file) = tab.file_id()
                && let Some(file) = s.files.remove(&(workspace.to_owned(), file))
            {
                file.close(s.bridge_commands.as_ref());
            }
        }
        _ => {}
    }
    let location = match pane {
        EXPLORER_PANE => "explorer",
        _ => "workspace",
    };
    s.panel_closed(workspace, tab, location);
    s.mark_layout_dirty();
}

/// Closes a pane of a workspace that is not shown with its tabs, or none of them. The question
/// that this comes with otherwise is left out only when no agent is archived.
pub(crate) fn close_hidden_pane(s: &mut State, workspace: &str, pane: u64, tabs: &[ExplorerTab]) {
    let agent = |tab: &ExplorerTab| tab.slot().is_some_and(|slot| slot.agent_id().is_some());
    if tabs
        .iter()
        .all(|tab| !agent(tab) && closes_unasked(s, workspace, tab))
    {
        for tab in tabs {
            close_hidden(s, workspace, pane, tab);
        }
    }
}

/// Starts the agent again, for new skills, MCP servers and logins (upstream `useReloadAgent`).
fn reload_agent(s: &mut State, id: &str) {
    let request_id = paseo_client::new_request_id();
    let command = BridgeCommand::RefreshAgent {
        request_id: request_id.clone(),
        agent_id: id.to_owned(),
    };
    if send(s, command) && s.live_mode {
        s.agent_reloads.insert(request_id, id.to_owned());
    }
}

/// The host answered, telling whether it left a history alone that no longer matches the chat.
/// Whether the reply was to a reload.
pub(crate) fn reloaded(s: &mut State, request_id: &str, result: Result<bool, &str>) -> bool {
    let Some(id) = s.agent_reloads.remove(request_id) else {
        return false;
    };
    let lang = s.settings.lang();
    match result {
        Ok(diverged) => {
            s.reread_timeline(&id);
            let message = if diverged {
                crate::closed_tabs::DIVERGED
            } else {
                "エージェントを再読み込みしました"
            };
            toast(s, tr(lang, message));
        }
        Err("") => toast(s, tr(lang, "エージェントの再読み込みに失敗しました")),
        Err(message) => toast(s, message),
    }
    true
}

pub(crate) fn dismiss(s: &mut State) {
    s.tab_actions.menu = None;
    s.explorer_tab_actions.menu = None;
}

pub(crate) fn open(s: &mut State, slot: Slot, point: PointerPress) {
    s.open_menu = None;
    s.file_panels.open_with = false;
    s.tab_actions.menu = Some((s.selected_workspace.clone(), slot, point));
}

fn save(s: &mut State, tx: &mut Tx) {
    let Some((ws, target)) = s.tab_actions.rename.take() else {
        return;
    };
    tx.blur();
    let name = s.tab_actions.input.text.trim().to_owned();
    if ws != s.selected_workspace || name.is_empty() {
        return;
    }
    match target {
        RenameTarget::Agent(id) => {
            if agent(s, &id).is_none_or(|a| a.title == name) {
                return;
            }
            if s.live_mode {
                send(s, BridgeCommand::RenameAgent { agent_id: id, name });
            } else if let Some(a) = s
                .workspaces
                .iter_mut()
                .find(|w| w.id == ws)
                .and_then(|w| w.agents.iter_mut().find(|a| a.id == id))
            {
                a.title = name;
            }
        }
        RenameTarget::Terminal(id) => {
            crate::terminal::rename(s, &id, name);
        }
    }
}

// Each Rune window owns its buffers. Share only the dirty count
// with project windows, including those opened from another project window.
#[derive(Default)]
pub(crate) struct QuitGuard {
    total: Arc<AtomicUsize>,
    local: usize,
    pub(crate) windows: crate::windows::AppWindows,
    /// The release that the primary window found, for the windows opened later.
    pub(crate) update: Arc<std::sync::Mutex<Option<crate::updates::AvailableUpdate>>>,
    pub(crate) role: crate::live::WindowRole,
}

impl QuitGuard {
    pub(crate) fn project(&self) -> Self {
        Self {
            total: self.total.clone(),
            local: 0,
            windows: self.windows.sibling(),
            update: self.update.clone(),
            role: crate::live::WindowRole::Project,
        }
    }

    fn publish(&mut self, count: usize) {
        if count > self.local {
            self.total.fetch_add(count - self.local, Ordering::Relaxed);
        } else if count < self.local {
            self.total.fetch_sub(self.local - count, Ordering::Relaxed);
        }
        self.local = count;
    }
}

impl Drop for QuitGuard {
    fn drop(&mut self) {
        self.total.fetch_sub(self.local, Ordering::Relaxed);
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum QuitConfirmation {
    App(usize),
    Window(usize),
}

pub(crate) fn request_window_close(s: &mut State) -> rune::QuitResponse {
    let count = s.publish_unsaved();
    request_discard(s, QuitConfirmation::Window(count))
}

impl State {
    /// Counts the files and plugin panels of this window that have unsaved edits.
    pub(crate) fn publish_unsaved(&mut self) -> usize {
        let files = self.files.values().filter(|file| file.unsaved()).count();
        let plugins = self.plugin_runtime_snapshots.iter();
        let panels = plugins.flat_map(|plugin| &plugin.panels);
        let count = files + panels.filter(|panel| panel.modified).count();
        self.quit_guard.publish(count);
        count
    }
}

/// The files and plugin panels with unsaved edits in every window.
pub(crate) fn unsaved_tabs(s: &mut State) -> usize {
    s.publish_unsaved();
    s.quit_guard.total.load(Ordering::Relaxed)
}

pub(crate) fn request_quit(s: &mut State) -> rune::QuitResponse {
    let count = unsaved_tabs(s);
    request_discard(s, QuitConfirmation::App(count))
}

fn request_discard(s: &mut State, request: QuitConfirmation) -> rune::QuitResponse {
    let (QuitConfirmation::App(count) | QuitConfirmation::Window(count)) = request;
    if count == 0 {
        s.quit_confirmation = None;
        return rune::QuitResponse::Quit;
    }
    s.tab_actions.confirm = None;
    s.quit_confirmation = Some(request);
    rune::QuitResponse::Defer
}

fn cancel_confirmation(s: &mut State, quit: bool) {
    if quit {
        s.quit_confirmation = None;
        crate::updates::flow::cancelled(s);
    } else {
        s.tab_actions.confirm = None;
    }
}

fn confirm_quit(s: &mut State, tx: &mut Tx) {
    match s.quit_confirmation.take() {
        Some(QuitConfirmation::App(_)) => {
            // An update restarts the app itself.
            if !crate::updates::flow::confirmed(s, tx) {
                tx.quit();
            }
        }
        Some(QuitConfirmation::Window(_)) => tx.close_window(),
        None => {}
    }
}

pub(crate) fn quit_dialog(s: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    if let Some(QuitConfirmation::App(count) | QuitConfirmation::Window(count)) =
        s.quit_confirmation
    {
        let lang = s.settings.lang();
        let warning = CloseWarning {
            title: tr(lang, "未保存の変更").to_owned(),
            message: trf(
                lang,
                "{0} 個のタブに未保存の変更があります。閉じると下書きが破棄されます。",
                &[&count.to_string()],
            ),
            action: tr(lang, "保存せずに閉じる"),
        };
        confirmation_dialog(&warning, true, lang, t, kit, layer);
    }
}

fn confirmation_dialog(
    warning: &CloseWarning,
    quit: bool,
    lang: Lang,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) {
    Dialog::new(
        if quit { "quit-confirm" } else { "tab-confirm" },
        warning.title.as_str(),
    )
    .open(true)
    .width(480.)
    .fit()
    .child(
        text(warning.message.clone())
            .w_full()
            .wrap()
            .color(t.foreground),
    )
    .footer(
        row()
            .gap(8.)
            .child(action_button(
                "tab-cancel",
                tr(lang, "キャンセル"),
                tr(lang, "キャンセル"),
                true,
                t.surface3,
                t.foreground,
                move |s, _| cancel_confirmation(s, quit),
            ))
            .child(action_button(
                "tab-archive",
                warning.action,
                warning.action,
                true,
                t.destructive,
                Color::WHITE,
                move |s, tx| {
                    if quit {
                        confirm_quit(s, tx);
                    } else if let Some((ws, closing, _)) = s.tab_actions.confirm.take()
                        && ws == s.selected_workspace
                    {
                        match closing {
                            Closing::Pane(tabs) => commit_close(s, tabs),
                            Closing::Explorer(slots, views) => {
                                commit_explorer_close(s, slots, views);
                            }
                        }
                    }
                },
            )),
    )
    .on_close(move |s: &mut State| cancel_confirmation(s, quit))
    .build(kit, layer);
}

pub(crate) fn dialogs(s: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let lang = s.settings.lang();
    crate::file_panels::picker(s, t, kit, layer);
    if let Some((ws, _, warning)) = &s.tab_actions.confirm
        && ws == &s.selected_workspace
    {
        confirmation_dialog(warning, false, lang, t, kit, layer);
    }
    if let Some((ws, target)) = &s.tab_actions.rename
        && ws == &s.selected_workspace
    {
        let dialog_title = match target {
            RenameTarget::Agent(_) => tr(lang, "エージェントの名前を変更"),
            RenameTarget::Terminal(_) => tr(lang, "ターミナルの名前を変更"),
        };
        Dialog::new("tab-rename-dialog", dialog_title)
            .open(true)
            .width(400.)
            .fit()
            .child(
                TextInput::new(&s.tab_actions.input)
                    .autofocus()
                    .label(dialog_title)
                    .on_edit(|s: &mut State| &mut s.tab_actions.input)
                    .on_key(|s: &mut State, e, _| {
                        if e.key == Key::Escape {
                            s.tab_actions.rename = None;
                            true
                        } else {
                            false
                        }
                    })
                    .on_submit(save)
                    .build(kit)
                    .key("tab-name"),
            )
            .footer(action_button(
                "tab-save",
                tr(lang, "名前を変更"),
                tr(lang, "名前を変更"),
                true,
                t.surface_selected,
                t.foreground,
                save,
            ))
            .on_close(|s: &mut State| s.tab_actions.rename = None)
            .build(kit, layer);
    }
}

/// What the menu of a tab offers for what it shows.
pub(crate) fn slot_items(
    s: &State,
    mut menu: Menu,
    ws: &str,
    slot: &Slot,
    menu_key: &dyn Fn(&str) -> String,
    t: &Theme,
) -> Menu {
    let lang = s.settings.lang();
    if let Slot::Agent(id) = slot {
        for (key, label) in [
            ("resume", tr(lang, "再開コマンドをコピー")),
            ("id", tr(lang, "エージェントIDをコピー")),
            ("rename", tr(lang, "名前を変更")),
        ] {
            let id = id.clone();
            let ws = ws.to_owned();
            menu = menu.item(MenuItem::new(label).key(menu_key(key)).on_select_tx(
                move |s: &mut State, tx| {
                    dismiss(s);
                    if ws != s.selected_workspace {
                        return;
                    }
                    let Some(a) = agent(s, &id) else { return };
                    match key {
                        "id" => {
                            tx.copy(id.clone());
                            toast(s, tr(lang, "エージェントIDをコピーしました"));
                        }
                        "resume" => {
                            let provider = a.provider.clone();
                            let session = a.provider_session_id.clone();
                            request_resume_command(s, tx, provider, session);
                        }
                        _ => {
                            let mut input = TextEdit::new(&a.title);
                            input.set_selection(0, a.title.len());
                            s.tab_actions.input = input;
                            s.tab_actions.rename =
                                Some((ws.clone(), RenameTarget::Agent(id.clone())));
                        }
                    }
                },
            ));
        }
        menu = menu.separator();
    } else if let Slot::Other(WorkspaceTab::Terminal { terminal_id }) = slot {
        let terminal_id = terminal_id.clone();
        let ws = ws.to_owned();
        menu = menu
            .item(
                MenuItem::new(tr(lang, "名前を変更"))
                    .key(menu_key("rename"))
                    .on_select(move |s: &mut State| {
                        dismiss(s);
                        if ws != s.selected_workspace {
                            return;
                        }
                        let current = s.terminals.title(&terminal_id).unwrap_or_default();
                        let mut input = TextEdit::new(&current);
                        input.set_selection(0, current.len());
                        s.tab_actions.input = input;
                        s.tab_actions.rename =
                            Some((ws.clone(), RenameTarget::Terminal(terminal_id.clone())));
                    }),
            )
            .separator();
    }
    if let Slot::Other(tab) = slot
        && let Some(file) = tab.file_id()
        && let key = menu_key("open-with")
        && let Some(item) = crate::file_panels::open_with(s, &file, &key, t)
    {
        menu = menu.item(item).separator();
    }
    menu
}

/// Starts the agent of a tab again.
pub(crate) fn reload_item(s: &State, slot: &Slot, key: String) -> Option<MenuItem> {
    let Slot::Agent(id) = slot else {
        return None;
    };
    let id = id.clone();
    Some(
        MenuItem::new(tr(s.settings.lang(), "エージェントを再読み込み"))
            .key(key)
            .icon(&crate::icons::ROTATE_CW)
            .on_select(move |s: &mut State| {
                dismiss(s);
                reload_agent(s, &id);
            }),
    )
}

pub(crate) fn wrap(
    s: &State,
    rail: El,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
    pane: Option<u64>,
    focused: bool,
) -> El {
    let lang = s.settings.lang();
    if focused {
        dialogs(s, t, kit, layer);
    }
    let target = s.tab_actions.menu.as_ref().filter(|(ws, slot, _)| {
        focused && ws == &s.selected_workspace && s.selected_workspace_tabs().contains(slot)
    });
    let mut menu = context_menu(pane_key(pane, "tab-menu"), rail, target.map(|v| v.2))
        .label(tr(lang, "タブアクション"));
    if let Some((ws, slot, _)) = target {
        let menu_key = |name: &str| pane_key(pane, &format!("tab-menu-{name}"));
        menu = slot_items(s, menu, ws, slot, &menu_key, t);
        if let Some(id) = pane
            && s.can_maximize_pane()
        {
            let label = if s.maximized_pane().is_some() {
                "ペインを元に戻す"
            } else {
                "ペインを最大化"
            };
            menu = menu.item(
                MenuItem::new(tr(lang, label))
                    .key(pane_key(pane, "tab-menu-maximize-pane"))
                    .on_select(move |s: &mut State| {
                        s.tab_actions.menu = None;
                        s.toggle_pane_maximized(id);
                    }),
            );
        }
        // Upstream's tab rail splits to an empty pane, leaving the target tab in place.
        for binding in PANE_BINDINGS.iter().filter(|b| match b.action {
            PaneAction::Split(_) => true,
            PaneAction::ClosePane => pane.is_some(),
            _ => false,
        }) {
            menu = menu.item(
                MenuItem::new(tr(lang, binding.label))
                    .key(pane_key(pane, &format!("tab-menu-{}", binding.id)))
                    .on_select(move |s: &mut State| {
                        s.tab_actions.menu = None;
                        binding.action.run(s);
                    }),
            );
        }
        menu = menu.separator();
        for (key, label, scope) in [
            ("left", tr(lang, "左のタブを閉じる"), Closes::Left),
            ("right", tr(lang, "右のタブを閉じる"), Closes::Right),
            ("others", tr(lang, "他のタブを閉じる"), Closes::Others),
            ("close", tr(lang, "閉じる"), Closes::Itself),
        ] {
            if matches!(scope, Closes::Itself) {
                if let Some(item) = reload_item(s, slot, menu_key("reload")) {
                    menu = menu.item(item);
                }
                menu = menu.separator();
            }
            let slot = slot.clone();
            let ws = ws.clone();
            menu = menu.item(
                MenuItem::new(label)
                    .key(pane_key(pane, &format!("tab-menu-{key}")))
                    .disabled(targets(s.selected_workspace_tabs(), &slot, scope).is_empty())
                    .on_select(move |s: &mut State| {
                        s.tab_actions.menu = None;
                        if ws == s.selected_workspace {
                            let tabs = targets(s.selected_workspace_tabs(), &slot, scope);
                            let warning = close_warning(s, &tabs, scope.question());
                            request_close_with_warning(s, tabs, warning);
                        }
                    }),
            );
        }
    }
    menu.on_close(|s: &mut State| s.tab_actions.menu = None)
        .build(kit, layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tabs of the focused pane that close once confirmed.
    fn confirming(s: &mut State) -> (Vec<Slot>, CloseWarning) {
        match s.tab_actions.confirm.take().unwrap() {
            (_, Closing::Pane(tabs), warning) => (tabs, warning),
            _ => panic!("tabs of the Explorer"),
        }
    }

    #[test]
    fn explorer_f12_quit_counts_all_windows_but_project_close_is_local() {
        use crate::state::file_tab::open_dirty_file;
        use rune::QuitResponse::Defer;

        let mut primary = State::default();
        let window = crate::project_window(
            crate::app(crate::spec()),
            primary.quit_guard.project(),
            "proj-awayuki".into(),
            None,
        );
        let mut rt = window
            .app
            .headless_runtime((1280., 800.), rune::Env::default());
        let project = &mut rt.state;
        open_dirty_file(project, "project.txt");
        assert_eq!(request_window_close(&mut primary), rune::QuitResponse::Quit);
        assert_eq!(request_quit(&mut primary), Defer);
        assert_eq!(primary.quit_confirmation, Some(QuitConfirmation::App(1)));
        assert!(project.quit_confirmation.is_none());
        cancel_confirmation(&mut primary, true);
        assert!(project.file_tab("project.txt").unwrap().dirty());

        open_dirty_file(&mut primary, "main.txt");
        assert_eq!(request_quit(&mut primary), Defer);
        assert_eq!(primary.quit_confirmation, Some(QuitConfirmation::App(2)));
        cancel_confirmation(&mut primary, true);
        assert_eq!(request_quit(project), Defer);
        assert_eq!(project.quit_confirmation, Some(QuitConfirmation::App(2)));
        cancel_confirmation(project, true);
        assert_eq!(rt.request_close(), rune::CloseResponse::Defer);
        assert_eq!(
            rt.state.quit_confirmation,
            Some(QuitConfirmation::Window(1))
        );
        rt.click("tab-archive");
        assert!(!rt.quitted());
        assert!(rt.state.quit_confirmation.is_none());
        drop(rt);
        assert_eq!(request_quit(&mut primary), Defer);
        assert_eq!(primary.quit_confirmation, Some(QuitConfirmation::App(1)));
    }

    #[test]
    fn explorer_d1_close_and_quit_hooks_share_the_discard_dialog() {
        let mut rt =
            crate::app(crate::spec()).headless_runtime((1280., 800.), rune::Env::default());
        crate::state::file_tab::open_dirty_file(&mut rt.state, "notes.txt");
        assert_eq!(rt.request_close(), rune::CloseResponse::Defer);
        assert_eq!(
            rt.request_quit(rune::QuitReason::User),
            rune::QuitResponse::Defer
        );
        rt.click("tab-cancel");
        assert!(!rt.quitted());
        assert!(rt.state.quit_confirmation.is_none());
        assert!(rt.state.file_tab("notes.txt").unwrap().dirty());
        assert_eq!(
            rt.request_quit(rune::QuitReason::User),
            rune::QuitResponse::Defer
        );
        rt.click("tab-archive");
        assert!(rt.state.quit_confirmation.is_none());
    }

    #[test]
    fn explorer_d1_confirm_sends_programmatic_quit() {
        // Rune records quitted() only for request_quit. A Tx::quit inside
        // that hook overrides Defer, making the shell request observable.
        let mut rt = crate::app(crate::spec())
            .on_quit_request(|s, tx| {
                confirm_quit(s, tx);
                rune::QuitResponse::Defer
            })
            .headless_runtime((1280., 800.), rune::Env::default());
        rt.state.quit_confirmation = Some(QuitConfirmation::App(1));
        assert_eq!(
            rt.request_quit(rune::QuitReason::User),
            rune::QuitResponse::Quit
        );
        assert!(rt.quitted());
    }

    #[test]
    fn explorer_d1_quit_checks_inactive_workspaces_and_keeps_edits_on_cancel() {
        let mut s = State::default();
        assert!(matches!(request_quit(&mut s), rune::QuitResponse::Quit));
        crate::state::file_tab::open_dirty_file(&mut s, "notes.txt");
        let workspace = std::mem::replace(&mut s.selected_workspace, "other".into());
        for _ in 0..2 {
            assert!(matches!(request_quit(&mut s), rune::QuitResponse::Defer));
            assert_eq!(s.quit_confirmation, Some(QuitConfirmation::App(1)));
        }
        cancel_confirmation(&mut s, true);
        assert!(s.quit_confirmation.is_none());
        assert_eq!(
            s.files[&(workspace, "notes.txt".into())].edit.text,
            "edited"
        );
        assert!(matches!(request_quit(&mut s), rune::QuitResponse::Defer));
        confirm_quit(&mut s, &mut Tx::default());
        assert!(s.quit_confirmation.is_none());
    }

    #[test]
    fn closing_a_tab_returns_to_its_opener_then_the_right_then_the_left() {
        let close = |s: &mut State| assert!(s.close_active_tab());
        let mut s = State::default();
        let (first, second) = ("agent-claude", "agent-review");
        crate::state::open_new_agent_tab(&mut s);
        let draft = s.active_slot().unwrap();
        // Nothing to its right: the left neighbor, although another agent was used last.
        close(&mut s);
        assert_eq!(s.active_slot(), Some(Slot::Agent(second.into())));

        s.open_file_tab("right.txt");
        let right = s.active_slot().unwrap();
        s.select_slot(Some(Slot::Agent(first.into())));
        s.open_file_tab_from_link("linked.txt", None);
        s.rename_file_tabs(&s.selected_workspace.clone(), "linked.txt", "renamed.txt");
        close(&mut s);
        assert_eq!(s.active_slot(), Some(Slot::Agent(first.into())));

        // A tab closed other than from its menu, as an exited terminal is, follows the policy too.
        s.open_file_tab("left.txt");
        s.move_workspace_tab(&s.selected_workspace.clone(), 3, 0);
        let left = WorkspaceTab::File {
            path: "left.txt".into(),
        };
        crate::state::close_workspace_tab(&mut s, &left);
        assert_eq!(s.active_slot(), Some(Slot::Agent(first.into())));
        assert!(s.selected_workspace_tabs().contains(&right));
        assert!(!s.selected_workspace_tabs().contains(&draft));
        assert!(s.tab_parents.is_empty());
    }

    #[test]
    fn closing_a_panes_last_tab_returns_to_its_opener_in_another_pane() {
        use crate::state::PaneDirection;
        let mut s = State::default();
        let opener = Slot::Agent("agent-claude".into());
        s.select_slot(Some(opener.clone()));
        s.open_file_tab_from_link("linked.txt", None);
        assert!(s.split_pane(PaneDirection::Right));
        assert!(s.focus_adjacent_pane(PaneDirection::Left));
        assert!(s.move_active_tab_to_adjacent_pane(PaneDirection::Right));
        assert!(s.focus_adjacent_pane(PaneDirection::Left));
        s.select_slot(Some(Slot::Agent("agent-review".into())));
        assert!(s.focus_adjacent_pane(PaneDirection::Right));
        assert!(s.close_active_tab());
        assert_eq!(s.active_slot(), Some(opener));
    }

    #[test]
    fn bulk_close_confirms_all_dirty_files_before_closing_clean_tabs_or_agents() {
        for scope in [Closes::Others, Closes::Right] {
            let mut s = State::default();
            let anchor = s.selected_workspace_tabs()[0].clone();
            s.open_file_tab("clean.txt");
            crate::state::file_tab::open_dirty_file(&mut s, "one.txt");
            crate::state::file_tab::open_dirty_file(&mut s, "two.txt");
            let original = s.selected_workspace_tabs().to_vec();
            let tabs = targets(&original, &anchor, scope);

            assert!(request_close(&mut s, tabs.clone()));
            let (_, warning) = confirming(&mut s);
            assert_eq!(warning.action, "保存せずに閉じる");
            assert!(warning.message.contains("2 件のファイル"));
            assert!(warning.message.contains("one.txt"));
            assert!(warning.message.contains("two.txt"));
            assert_eq!(s.selected_workspace_tabs(), original);
            assert!(agent(&s, "agent-review").is_some());
            assert!(s.file_tab("clean.txt").is_some());
            assert!(s.file_tab("one.txt").unwrap().dirty());
            assert!(s.file_tab("two.txt").unwrap().dirty());

            assert!(request_close(&mut s, tabs));
            let (confirmed, _) = confirming(&mut s);
            commit_close(&mut s, confirmed);
            assert_eq!(s.selected_workspace_tabs(), &[anchor]);
            assert!(s.files.is_empty());
            assert!(s.file_discard.is_none());
            assert!(agent(&s, "agent-review").is_none());
        }
    }

    #[test]
    fn draft_close_checks_visible_text_and_preserves_in_flight_creation() {
        let mut s = State::default();
        crate::state::open_new_agent_tab(&mut s);
        let key = s.selected_composer_key().unwrap();
        s.set_composer_text(&key, "unsent".into());
        assert!(s.close_active_tab());
        let (tabs, warning) = confirming(&mut s);
        assert_eq!(warning.action, "保存せずに閉じる");
        assert_eq!(s.composer_text(&key), "unsent");
        assert!(s.selected_workspace_tabs().contains(&tabs[0]));
        s.set_composer_text(&key, String::new());
        s.compose.creating.insert(key.clone(), Default::default());
        assert!(s.close_active_tab());
        assert!(s.tab_actions.confirm.is_none());
        assert!(s.compose.creating[&key].tab_closed);
    }

    #[test]
    fn fork_history_alone_warns_unless_creation_is_in_flight() {
        use crate::composer::{Creation, mock_agent_config, open_fork_draft};
        let mut s = State::default();
        let history = serde_json::from_value(serde_json::json!({
            "type": "text", "mimeType": "text/plain", "contextKind": "chat_history",
            "title": "Chat history", "text": "history"
        }))
        .unwrap();
        open_fork_draft(
            &mut s,
            "ws-paseo",
            mock_agent_config("high", false, false),
            history,
            false,
        );
        let key = s.selected_composer_key().unwrap();
        assert!(s.composer_is_empty(&key));
        assert!(s.close_active_tab());
        let (tabs, _) = confirming(&mut s);
        s.compose.creating.insert(
            key,
            Creation {
                prompt: String::new(),
                tab_closed: false,
                attachments: vec![],
            },
        );
        assert!(close_warning(&s, &tabs, None).is_none());
    }

    #[test]
    fn pane_reconciliation_closes_pending_agent_even_after_promotion() {
        for listed in [false, true] {
            let mut s = State::default();
            assert!(s.split_pane_with_draft(crate::state::PaneDirection::Right));
            let key = s.selected_composer_key().unwrap();
            crate::composer::agent_created(&mut s, &key.workspace_id, &key.agent_id, "created");
            assert_eq!(
                s.selected_workspace_tabs(),
                [Slot::PendingAgent("created".into())]
            );
            let (tx, rx) = std::sync::mpsc::channel();
            s.live_mode = true;
            s.bridge_commands = Some(tx);
            assert!(s.close_pane());
            if listed {
                let mut rows = s.workspaces.clone();
                rows[0].agents.push(AgentSession {
                    id: "created".into(),
                    ..Default::default()
                });
                s.replace_live_workspaces(rows);
                assert_eq!(s.selected_workspace_tabs(), [Slot::Agent("created".into())]);
            }
            let (tabs, _) = confirming(&mut s);
            commit_close(&mut s, tabs);
            assert!(!s.can_maximize_pane());
            assert_eq!(archived(&mut s, &rx), [["created"]]);
        }
    }

    /// The agents that were to be archived, once they waited.
    fn archived(s: &mut State, rx: &std::sync::mpsc::Receiver<BridgeCommand>) -> Vec<Vec<String>> {
        crate::closed_tabs::archive_held(s, None);
        let sent = rx.try_iter().filter_map(|command| match command {
            BridgeCommand::ArchiveAgents(ids) => Some(ids),
            _ => None,
        });
        sent.collect()
    }

    #[test]
    fn a_running_agent_is_archived_without_delay() {
        let mut s = State::default();
        let (tx, rx) = std::sync::mpsc::channel();
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        s.workspaces[0].agents[0].status = crate::state::AgentStatus::Streaming;
        commit_close(&mut s, vec![Slot::Agent("agent-claude".into())]);
        let mut sent = rx.try_iter();
        assert!(sent.any(|sent| sent == BridgeCommand::ArchiveAgents(vec!["agent-claude".into()])));
    }

    #[test]
    fn close_pane_archives_only_unparented_agents() {
        use crate::state::PaneDirection::{Left, Right};
        let mut s = State::default();
        s.workspaces[0].agents[1].parent_agent_id = Some("agent-claude".into());
        assert!(s.split_pane_with_draft(Right));
        let remaining = s.selected_workspace_tabs().to_vec();
        assert!(s.focus_adjacent_pane(Left));
        let (tx, rx) = std::sync::mpsc::channel();
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        assert!(s.close_pane());
        let (tabs, warning) = confirming(&mut s);
        assert_eq!(
            warning.message,
            "1件のエージェントをアーカイブし、1件のタブを閉じます。"
        );
        commit_close(&mut s, tabs);
        assert_eq!(archived(&mut s, &rx), [["agent-claude"]]);
        assert!(
            !rx.try_iter()
                .any(|cmd| matches!(cmd, BridgeCommand::ArchiveAgents(_)))
        );
        assert!(!s.pending_archives.contains_key("agent-review"));
        s.reconcile_workspace_tabs();
        assert!(agent(&s, "agent-review").is_some());
        assert_eq!(s.selected_workspace_layout().unwrap().panes().count(), 1);
        assert_eq!(s.selected_workspace_tabs(), remaining);
    }

    #[test]
    fn running_child_tab_closes_without_archive_and_can_reopen() {
        let mut s = State::default();
        let child = &mut s.workspaces[0].agents[1];
        child.parent_agent_id = Some("agent-claude".into());
        child.turn_open = true;
        let tab = Slot::Agent(child.id.clone());
        assert!(close(&mut s, tab.clone()));
        assert!(s.tab_actions.confirm.is_none());
        assert!(!s.selected_workspace_tabs().contains(&tab));
        let ws = s.selected_workspace.clone();
        crate::state::select_agent(&mut s, &ws, "agent-review");
        s.reconcile_workspace_tabs();
        assert!(s.selected_workspace_tabs().contains(&tab));
    }

    #[test]
    fn close_pane_confirms_once_then_discards_draft_and_archives_only_its_agent() {
        use crate::state::PaneDirection::{Left, Right};
        let mut s = State::default();
        assert!(!s.close_pane());
        assert!(s.tab_actions.confirm.is_none());
        assert!(s.split_pane(Right));
        assert!(s.focus_adjacent_pane(Left));
        assert!(s.move_active_tab_to_adjacent_pane(Right));
        crate::state::open_new_agent_tab(&mut s);
        s.selected_composer_mut().replace_text("work");
        let original = s.selected_workspace_tabs().to_vec();
        let (tx, rx) = std::sync::mpsc::channel();
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        assert!(s.close_pane());
        let (_, tabs, warning) = s.tab_actions.confirm.as_ref().unwrap();
        assert!(matches!(tabs, Closing::Pane(tabs) if *tabs == original));
        assert_eq!(warning.title, "ペインを閉じますか？");
        assert_eq!(warning.action, "閉じる");
        assert_eq!(
            warning.message,
            "1件のエージェントをアーカイブし、1件のタブを閉じます。\n\n1 個のタブに未保存の変更があります。閉じると下書きが破棄されます。"
        );
        cancel_confirmation(&mut s, false);
        assert_eq!(s.selected_workspace_tabs(), original);
        assert_eq!(s.composer.text, "work");
        assert!(rx.try_recv().is_err());
        assert!(s.close_pane());
        let (tabs, _) = confirming(&mut s);
        commit_close(&mut s, tabs);
        assert_eq!(archived(&mut s, &rx), [["agent-claude"]]);
        assert_eq!(s.selected_workspace_layout().unwrap().panes().count(), 1);
        assert_eq!(
            s.selected_workspace_tabs(),
            [Slot::Agent("agent-review".into())]
        );
        assert!(s.tab_actions.confirm.is_none());
    }

    #[test]
    fn attachment_only_draft_and_running_agent_share_one_warning() {
        use crate::composer::{AttachmentKind, ComposerAttachment, UploadStatus};
        let mut s = State::default();
        crate::state::open_new_agent_tab(&mut s);
        let key = s.selected_composer_key().unwrap();
        s.compose.attachments.insert(
            key.clone(),
            vec![ComposerAttachment {
                id: 1,
                name: "a.txt".into(),
                size: 1,
                mime_type: "text/plain".into(),
                kind: AttachmentKind::File {
                    path: "a.txt".into(),
                    status: UploadStatus::Uploading(1),
                },
            }],
        );
        assert!(s.close_active_tab());
        assert!(s.tab_actions.confirm.take().is_some());
        crate::state::open_new_agent_tab(&mut s);
        let anchor = s.selected_workspace_tabs().last().unwrap().clone();
        let tabs = targets(s.selected_workspace_tabs(), &anchor, Closes::Left);
        assert!(
            close_warning(&s, &tabs, None)
                .unwrap()
                .message
                .contains("下書き")
        );
        s.workspaces[0].agents[0].turn_open = true;
        assert!(request_close(&mut s, tabs.clone()));
        let (confirmed, warning) = confirming(&mut s);
        assert_eq!(confirmed, tabs);
        assert!(warning.message.contains("停止"));
        assert!(warning.message.contains("1 個のタブ"));
        assert!(s.compose.attachments.contains_key(&key));
        commit_close(&mut s, confirmed);
        assert!(!s.compose.attachments.contains_key(&key));
        assert_eq!(s.selected_workspace_tabs(), &[anchor]);
    }

    #[test]
    fn archive_batch_larger_than_control_capacity_is_one_command() {
        let mut s = State::default();
        let (tx, rx) = std::sync::mpsc::channel();
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        let ids: Vec<_> = (0..40).map(|i| format!("batch-{i}")).collect();
        s.workspaces[0]
            .agents
            .extend(ids.iter().map(|id| AgentSession {
                id: id.clone(),
                ..Default::default()
            }));
        s.reconcile_workspace_tabs();
        let tabs = targets(
            s.selected_workspace_tabs(),
            &Slot::Agent("agent-review".into()),
            Closes::Right,
        );
        assert!(request_close(&mut s, tabs));
        assert_eq!(archived(&mut s, &rx), [ids]);
        assert_eq!(s.pending_archives.len(), 40);
        s.fail_tab_archives("disconnected");
        assert_eq!(s.selected_workspace_tabs().len(), 42);
    }

    #[test]
    fn archive_results_preserve_pending_timeline_and_restore_only_failed_tab() {
        let mut s = State::default();
        let (tx, _rx) = std::sync::mpsc::channel();
        crate::state::open_new_agent_tab(&mut s);
        crate::state::open_new_agent_tab(&mut s);
        s.live_mode = true;
        s.bridge_commands = Some(tx);
        let original = s.selected_workspace_tabs().to_vec();
        let history = agent(&s, "agent-review").unwrap().timeline.clone();
        let mut directory = s.workspaces.clone();
        directory[0].agents[1].timeline.clear();
        commit_close(&mut s, original[..2].to_vec());
        s.finish_tab_archive("agent-claude", None);
        s.replace_live_workspaces(directory.clone());
        assert_eq!(s.selected_workspace_tabs(), &original[2..]);
        assert!(agent(&s, "agent-claude").is_none());
        directory[0].agents.clear();
        s.replace_live_workspaces(directory);
        assert_eq!(s.selected_workspace_tabs(), &original[2..]);
        s.finish_tab_archive("agent-review", Some("rejected".into()));
        assert_eq!(agent(&s, "agent-review").unwrap().timeline, history);
        assert_eq!(
            s.selected_workspace_tabs(),
            &[
                original[2].clone(),
                original[1].clone(),
                original[3].clone()
            ]
        );
        assert!(s.pending_archives.is_empty());
    }

    #[test]
    fn commands() {
        let none = serde_json::Value::Null;
        for (provider, prefix) in [
            ("claude", "claude --resume"),
            ("Claude Code", "claude --resume"),
            ("codex", "codex resume"),
            ("pi", "pi --session"),
            ("omp", "omp --session"),
            ("hermes", "hermes --resume"),
            ("opencode", "opencode --session"),
        ] {
            assert_eq!(
                resume_command(provider, "abc", &none),
                Some(format!("{prefix} abc"))
            );
        }
        assert_eq!(resume_command("unknown", "abc", &none), None);
        assert_eq!(resume_command("codex", " ", &none), None);
    }

    /// Upstream `provider-command-templates.test.ts`.
    #[test]
    fn a_derived_provider_resumes_with_its_base_command_and_environment() {
        let providers = serde_json::json!({
            "claude": {"env": {"BASE": "1", "SHARED": "base"}},
            "work": {"extends": "claude", "env": {
                "CLAUDE_CONFIG_DIR": "/home/me/.claude-work", "SHARED": "it's mine",
                "EMPTY": "", "NOT-A-NAME": "x", "1ST": "x", "NUMBER": 1,
            }},
            "client": {"extends": "work", "env": {"BASE": "$HOME"}},
            "a": {"extends": "b"},
            "b": {"extends": "a"},
            "acp": {"extends": "acp-base"},
        });
        let resume = |provider| resume_command(provider, "abc", &providers);
        assert_eq!(
            resume("claude").unwrap(),
            "BASE=1 SHARED=base claude --resume abc"
        );
        assert_eq!(
            resume("client").unwrap(),
            r"BASE='$HOME' SHARED='it'\''s mine' CLAUDE_CONFIG_DIR=/home/me/.claude-work EMPTY='' claude --resume abc"
        );
        assert_eq!(resume("a"), None);
        assert_eq!(resume("acp"), None);
    }
    #[test]
    fn mixed_targets() {
        let a = Slot::Agent("a".into());
        let b = Slot::Other(crate::state::WorkspaceTab::NewAgent { id: 42 });
        let c = Slot::Agent("c".into());
        let tabs = [a.clone(), b.clone(), c.clone()];
        assert_eq!(targets(&tabs, &b, Closes::Left), std::slice::from_ref(&a));
        assert_eq!(targets(&tabs, &b, Closes::Right), std::slice::from_ref(&c));
        assert_eq!(targets(&tabs, &b, Closes::Others), [a, c]);
        assert!(targets(&tabs[..1], &b, Closes::Others).is_empty());
    }
}
