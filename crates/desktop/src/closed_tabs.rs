//! The tabs closed on this device, and opening the last one again (upstream
//! `workspace-tabs/close`).
use crate::bridge::BridgeCommand;
use crate::explorer::ExplorerTab;
use crate::i18n::{tr, trf};
use crate::sidebar_archive::toast;
use crate::state::{
    AgentSession, ArchivedTab, State, WorkspaceTab, WorkspaceTabSlot as Slot, open_workspace_tab,
    select_agent,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How many closed tabs a workspace remembers.
const MAX_CLOSED: usize = 10;
/// How long an agent that does not run waits for its archive when its tab alone closes. Reopening it
/// meanwhile leaves its session alone (upstream `IDLE_ARCHIVE_DISPATCH_DELAY_MS`).
const ARCHIVE_DELAY: Duration = Duration::from_millis(250);
/// How long closing an agent can be undone from its notice.
const UNDO_WINDOW: Duration = Duration::from_secs(6);
/// How long the host may take to list an agent it says it brought back.
const LISTING_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClosedTab {
    Main(Slot),
    Explorer(ExplorerTab),
}

/// What the tab showed that closing it let go of.
#[derive(Clone, Debug)]
enum Kept {
    Nothing,
    /// The lines that a link opened the file at.
    Lines((u64, u64)),
    /// The changes listed the commits.
    Commits,
    /// Closing the tab archived its agent.
    Agent(Box<AgentSession>),
    /// The tab read an agent that was archived before.
    Archived(Box<AgentSession>, Option<String>),
}

#[derive(Clone, Debug)]
struct Entry {
    tab: ClosedTab,
    pane: u64,
    index: usize,
    after: Option<ClosedTab>,
    kept: Kept,
    /// The agents and tabs closed with this one, if their notice offers to undo that.
    batch: Option<u64>,
}

impl Entry {
    fn agent(&self) -> Option<&str> {
        match &self.kept {
            Kept::Agent(agent) => Some(&agent.id),
            _ => None,
        }
    }
}

/// The notice after an agent's tab closed. It keeps every tab closed at once, also those a
/// workspace no longer remembers.
struct Notice {
    workspace: Key,
    batch: u64,
    entries: Vec<Entry>,
    agents: usize,
    expires: Instant,
}

/// An agent that shows as active while its host still brings it back.
struct Revival {
    agent: AgentSession,
    workspace: String,
    phase: Phase,
    /// Whether to open the tab closed before this one if the host no longer has the agent.
    next: bool,
}

enum Phase {
    /// The host still archives the agent.
    Archiving,
    /// The host is asked once it is back and lists its agents, unless this one is among them.
    Offline,
    Requested(String),
    /// The host said that the agent is back, and has until then to list it.
    Listing(Instant),
}

/// A host and one of its workspaces.
type Key = (String, String);

fn key(state: &State) -> Key {
    let host = crate::state::displayed_host_id(state);
    (host, state.selected_workspace.clone())
}

#[derive(Default)]
pub(crate) struct ClosedTabs {
    /// Each workspace's, the last one closed at the end.
    workspaces: BTreeMap<Key, Vec<Entry>>,
    notice: Option<Notice>,
    batches: u64,
    /// The agents that the host is about to archive.
    held: Vec<(String, Instant)>,
    reviving: BTreeMap<String, Revival>,
}

impl ClosedTabs {
    /// The agents that `workspace` lists although its host does not yet.
    pub(crate) fn reviving(&self, workspace: &str) -> impl Iterator<Item = &AgentSession> {
        let now = Instant::now();
        self.reviving
            .values()
            .filter(move |r| {
                r.workspace == workspace && !matches!(r.phase, Phase::Listing(by) if by <= now)
            })
            .map(|r| &r.agent)
    }

    /// Lets go of the agents that the host lists again.
    pub(crate) fn listed(&mut self, connected: bool, listed: impl Fn(&str) -> bool) {
        self.reviving.retain(|id, revival| match revival.phase {
            Phase::Listing(_) => !listed(id),
            Phase::Offline => !connected || !listed(id),
            _ => true,
        });
    }

    pub(crate) fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// Another host is shown. What was closed on this one can be opened again once it is back.
    pub(crate) fn host_left(&mut self) {
        self.held.clear();
        self.reviving.clear();
    }

    /// Archives the agent after a moment, during which opening its tab again keeps it.
    pub(crate) fn hold(&mut self, agent: String) {
        self.held.push((agent, Instant::now() + ARCHIVE_DELAY));
    }

    /// Whether the agent was still waiting for its archive, which then does not happen.
    fn unhold(&mut self, id: &str) -> bool {
        let held = self.held.len();
        self.held.retain(|(agent, _)| agent != id);
        self.held.len() < held
    }

    /// The host's answers no longer come.
    pub(crate) fn disconnected(&mut self) {
        self.held.clear();
        for revival in self.reviving.values_mut() {
            if !matches!(revival.phase, Phase::Listing(_)) {
                revival.phase = Phase::Offline;
            }
        }
    }

    fn forget(&mut self, workspace: &Key, gone: impl Fn(&Entry) -> bool) {
        if let Some(entries) = self.workspaces.get_mut(workspace) {
            entries.retain(|entry| !gone(entry));
        }
        if let Some(notice) = &mut self.notice
            && notice.workspace == *workspace
        {
            notice.entries.retain(|entry| !gone(entry));
            if !notice.entries.iter().any(|entry| entry.agent().is_some()) {
                self.notice = None;
            }
        }
    }
}

/// Whether the tab shows again what it showed. A terminal's process, a draft and a browser's page
/// end with their tab.
fn recoverable(tab: &ClosedTab) -> bool {
    !matches!(
        tab,
        ClosedTab::Main(
            Slot::PendingAgent(_)
                | Slot::Other(
                    WorkspaceTab::Terminal { .. }
                        | WorkspaceTab::NewTab { .. }
                        | WorkspaceTab::NewAgent { .. }
                        | WorkspaceTab::NewWorkspace { .. }
                        | WorkspaceTab::Browser { .. }
                )
        )
    )
}

fn agent<'a>(state: &'a State, workspace: &str, id: &str) -> Option<&'a AgentSession> {
    let workspace = state.workspaces.iter().find(|ws| ws.id == workspace)?;
    workspace.agents.iter().find(|agent| agent.id == id)
}

/// Remembers the tabs that are about to close, among the `order` of their pane. Closing one
/// archives the agents in `archived`, which a notice offers to undo.
pub(crate) fn remember(
    state: &mut State,
    pane: u64,
    order: &[ClosedTab],
    closed: &[ClosedTab],
    archived: &[String],
) {
    for id in archived {
        state.closed_tabs.reviving.remove(id);
    }
    let workspace = key(state);
    let batch = (!archived.is_empty()).then(|| {
        state.closed_tabs.batches += 1;
        state.closed_tabs.batches
    });
    let entries: Vec<_> = order
        .iter()
        .enumerate()
        .filter(|(_, tab)| closed.contains(tab) && recoverable(tab))
        .map(|(index, tab)| {
            let kept = match tab {
                ClosedTab::Main(Slot::Agent(id)) if archived.contains(id) => {
                    agent(state, &workspace.1, id).map(|agent| Kept::Agent(Box::new(agent.clone())))
                }
                ClosedTab::Main(Slot::Other(WorkspaceTab::ArchivedAgent { agent_id })) => {
                    let tabs = &state.history_controls.archived_tabs;
                    tabs.get(agent_id).map(|tab| {
                        Kept::Archived(Box::new(tab.session.clone()), tab.workspace_id.clone())
                    })
                }
                ClosedTab::Explorer(ExplorerTab::Changes) => {
                    state.commits_open().then_some(Kept::Commits)
                }
                ClosedTab::Main(Slot::Other(tab)) => tab
                    .file_id()
                    .and_then(|file| state.file_tab(&file)?.opened_lines)
                    .map(Kept::Lines),
                _ => None,
            };
            Entry {
                tab: tab.clone(),
                pane,
                index,
                after: index.checked_sub(1).map(|before| order[before].clone()),
                kept: kept.unwrap_or(Kept::Nothing),
                batch,
            }
        })
        .collect();
    if entries.is_empty() {
        return;
    }
    let tabs = &mut state.closed_tabs;
    tabs.forget(&workspace, |old| {
        let agent = old.tab.agent();
        let same = |tab: &ClosedTab| *tab == old.tab || agent.is_some() && tab.agent() == agent;
        entries.iter().any(|entry| same(&entry.tab))
    });
    if let Some(batch) = batch {
        tabs.notice = Some(Notice {
            workspace: workspace.clone(),
            batch,
            entries: entries.clone(),
            agents: entries.iter().filter(|e| e.agent().is_some()).count(),
            expires: Instant::now() + UNDO_WINDOW,
        })
        .filter(|notice| notice.agents > 0);
    }
    let remembered = tabs.workspaces.entry(workspace).or_default();
    remembered.extend(entries);
    let excess = remembered.len().saturating_sub(MAX_CLOSED);
    remembered.drain(..excess);
}

pub(crate) fn can_reopen(state: &State) -> bool {
    let closed = state.closed_tabs.workspaces.get(&key(state));
    closed.is_some_and(|entries| !entries.is_empty())
}

/// Opens the tab of the selected workspace that was closed last, and brings back its agent.
pub(crate) fn reopen(state: &mut State) -> bool {
    let workspace = key(state);
    while let Some(entry) = state
        .closed_tabs
        .workspaces
        .get_mut(&workspace)
        .and_then(Vec::pop)
    {
        state
            .closed_tabs
            .notice
            .take_if(|notice| Some(notice.batch) == entry.batch);
        if !stale(state, &workspace.1, &entry) {
            restore(state, &workspace.1, entry, true);
            return true;
        }
    }
    false
}

/// Opens every tab again that closed together with the agents of the notice, in their workspace.
pub(crate) fn undo(state: &mut State) {
    let Some(notice) = state.closed_tabs.notice.take() else {
        return;
    };
    if let Some(entries) = state.closed_tabs.workspaces.get_mut(&notice.workspace) {
        entries.retain(|entry| entry.batch != Some(notice.batch));
    }
    let (_, workspace) = notice.workspace;
    if !state.workspaces.iter().any(|ws| ws.id == workspace) {
        return;
    }
    for entry in notice.entries {
        if !stale(state, &workspace, &entry) {
            restore(state, &workspace, entry, false);
        }
    }
}

/// Whether what the tab showed is open again, or its agent gone or active again.
fn stale(state: &State, workspace: &str, entry: &Entry) -> bool {
    if let Some(id) = entry.agent() {
        return !state.pending_archives.contains_key(id) && agent(state, workspace, id).is_some()
            || crate::internal_link::has_archived_tab(state, id);
    }
    let open = |slot: &Slot| {
        let layout = state.workspace_tabs.get(workspace);
        layout.is_some_and(|layout| {
            let mut slots = layout.panes().flat_map(|(pane, _)| &pane.slots);
            slots.any(|open| match (open.content(), slot.content()) {
                (Some(open), Some(closed)) => open == closed,
                _ => open == slot,
            })
        })
    };
    let explorer = |tab: &ExplorerTab| state.explorer_tabs_of(workspace).contains(tab);
    match &entry.tab {
        // There is one tab of the pull request, wherever it is.
        ClosedTab::Explorer(ExplorerTab::PullRequest) => {
            open(&Slot::Other(WorkspaceTab::PullRequest)) || explorer(&ExplorerTab::PullRequest)
        }
        ClosedTab::Main(slot) | ClosedTab::Explorer(ExplorerTab::Slot(slot))
            if slot.content() == Some(&WorkspaceTab::PullRequest) =>
        {
            open(slot) || explorer(&ExplorerTab::PullRequest)
        }
        ClosedTab::Explorer(ExplorerTab::Slot(slot)) => open(slot),
        ClosedTab::Explorer(tab) => explorer(tab),
        ClosedTab::Main(slot) => {
            // An agent that is active again has no archived tab, and the other way around.
            let gone = match slot {
                Slot::Agent(id) => agent(state, workspace, id).is_none(),
                Slot::Other(WorkspaceTab::ArchivedAgent { agent_id }) => {
                    agent(state, workspace, agent_id).is_some()
                }
                _ => false,
            };
            gone || open(slot)
        }
    }
}

/// Opens the tab again. That of a workspace that is not shown waits there, in front.
fn restore(state: &mut State, workspace: &str, entry: Entry, next: bool) {
    let shown = state.selected_workspace == workspace;
    let slot = match entry.tab {
        ClosedTab::Explorer(tab) => {
            let after = entry.after.and_then(|tab| match tab {
                ClosedTab::Explorer(tab) => Some(tab),
                ClosedTab::Main(_) => None,
            });
            if matches!(entry.kept, Kept::Commits) {
                state.commits_shown.insert(workspace.to_owned());
            }
            state.restore_explorer_tab(tab, after.as_ref(), entry.index);
            return;
        }
        ClosedTab::Main(slot) => slot,
    };
    let mut lines = None;
    match entry.kept {
        Kept::Agent(agent) => revive(state, workspace, *agent, next),
        Kept::Archived(session, workspace_id) => {
            read_archived(state, *session, workspace_id);
        }
        Kept::Lines(opened) => lines = Some(opened),
        Kept::Commits | Kept::Nothing => {}
    }
    if shown {
        state.focus_pane(entry.pane);
    }
    let tabs = &mut state.workspace_tabs;
    let layout = tabs.entry(workspace.to_owned()).or_default();
    if !shown && layout.pane(entry.pane).is_some() {
        layout.focus(entry.pane);
    }
    let original = layout.focused_pane_id == entry.pane;
    let pane = layout.focused_mut();
    let alone = pane.sole_new_tab().is_some();
    let slots = &mut pane.slots;
    if alone {
        pane.replace(0, slot.clone());
    } else if !slots.contains(&slot) {
        let after = slots
            .iter()
            .position(|open| Some(open) == entry.after.as_ref().and_then(ClosedTab::main));
        let index = match after {
            _ if !original => slots.len(),
            Some(after) => after + 1,
            None => entry.index.min(slots.len()),
        };
        slots.insert(index, slot.clone());
    }
    if !shown {
        layout.focused_mut().select(Some(slot.clone()));
        state.mark_layout_dirty();
        if let Slot::Other(tab) = &slot
            && let Some(file) = tab.file_id()
        {
            state.place_file_tab(workspace, &file, lines);
        }
        return;
    }
    match slot {
        Slot::Agent(id) | Slot::PendingAgent(id) => select_agent(state, workspace, &id),
        Slot::Other(tab) if tab.file_id().is_some() => state.open_file_tab_again(tab, lines),
        Slot::Other(tab) => {
            open_workspace_tab(state, tab);
            state.sync_changes();
            state.notify_plugin_workspace();
        }
    }
}

impl ClosedTab {
    /// The agent of the tab, whether it is archived or not.
    fn agent(&self) -> Option<&str> {
        match self {
            Self::Main(
                Slot::Agent(id) | Slot::Other(WorkspaceTab::ArchivedAgent { agent_id: id }),
            ) => Some(id),
            _ => None,
        }
    }

    fn main(&self) -> Option<&Slot> {
        match self {
            Self::Main(slot) => Some(slot),
            Self::Explorer(_) => None,
        }
    }
}

/// Reads the conversation of an archived agent for its tab.
fn read_archived(state: &mut State, mut session: AgentSession, workspace_id: Option<String>) {
    let id = session.id.clone();
    session.timeline.clear();
    let tab = ArchivedTab {
        session,
        workspace_id,
        ..Default::default()
    };
    let tabs = &mut state.history_controls.archived_tabs;
    tabs.insert(id.clone(), tab);
    state.request_archived_timeline(&id, None);
}

/// Shows an archived agent as active at once, and asks the host to bring it back.
fn revive(state: &mut State, workspace: &str, agent: AgentSession, next: bool) {
    let id = agent.id.clone();
    let archiving = state.pending_archives.remove(&id).is_some();
    state.archived_until_removed.remove(&id);
    let held = state.closed_tabs.unhold(&id);
    if let Some(workspace) = state.workspaces.iter_mut().find(|ws| ws.id == workspace)
        && !workspace.agents.iter().any(|known| known.id == id)
    {
        workspace.agents.push(agent.clone());
    }
    if !state.live_mode || held {
        return;
    }
    state.closed_tabs.reviving.insert(
        id.clone(),
        Revival {
            agent,
            workspace: workspace.to_owned(),
            phase: Phase::Archiving,
            next,
        },
    );
    if !archiving {
        request(state, &id);
    }
}

fn request(state: &mut State, id: &str) {
    let request_id = paseo_client::new_request_id();
    let sent = state.is_connected()
        && state.bridge_commands.as_ref().is_some_and(|commands| {
            commands
                .send(BridgeCommand::UnarchiveAgent {
                    request_id: request_id.clone(),
                    agent_id: id.to_owned(),
                })
                .is_ok()
        });
    if let Some(revival) = state.closed_tabs.reviving.get_mut(id) {
        revival.phase = if sent {
            Phase::Requested(request_id)
        } else {
            Phase::Offline
        };
    }
}

/// Asks the host to archive the agents that waited long enough by `now`, or all of them. Returns
/// how long the others still wait.
pub(crate) fn archive_held(state: &mut State, now: Option<Instant>) -> Option<Duration> {
    let due = |by: Instant| now.is_none_or(|now| by <= now);
    let held = std::mem::take(&mut state.closed_tabs.held);
    let (due, held): (Vec<_>, Vec<_>) = held.into_iter().partition(|(_, by)| due(*by));
    let next = held.iter().map(|(_, by)| *by).min();
    state.closed_tabs.held = held;
    for (agent, _) in due {
        if let Some(commands) = &state.bridge_commands {
            let _ = commands.send(BridgeCommand::ArchiveAgents(vec![agent]));
        }
    }
    Some(next? - now?)
}

/// Asks the host, which is back, for the agents that were reopened without it.
pub(crate) fn resume(state: &mut State) {
    if !state.is_connected() {
        return;
    }
    let reviving = state.closed_tabs.reviving.iter();
    let waiting: Vec<_> = reviving
        .filter(|(_, revival)| matches!(revival.phase, Phase::Offline))
        .map(|(id, _)| id.clone())
        .collect();
    for id in waiting {
        request(state, &id);
    }
}

/// The host archived the agent, or could not. An agent whose tab is open again comes back.
pub(crate) fn archive_finished(state: &mut State, id: &str, failed: bool) {
    state.closed_tabs.unhold(id);
    let reviving = state.closed_tabs.reviving.get(id);
    match reviving.map(|revival| matches!(revival.phase, Phase::Archiving)) {
        Some(true) if failed => {
            state.closed_tabs.reviving.remove(id);
        }
        Some(true) => request(state, id),
        Some(false) => {}
        None if failed => {
            let workspaces: Vec<_> = state.closed_tabs.workspaces.keys().cloned().collect();
            for workspace in workspaces {
                let closed = &mut state.closed_tabs;
                closed.forget(&workspace, |entry| entry.agent() == Some(id));
            }
        }
        None => {}
    }
}

fn requested(state: &State, request_id: &str) -> Option<String> {
    let mut reviving = state.closed_tabs.reviving.iter();
    reviving
        .find(|(_, revival)| matches!(&revival.phase, Phase::Requested(id) if id == request_id))
        .map(|(id, _)| id.clone())
}

/// The host brought the agent back. Whether the reply was to a request made here.
pub(crate) fn refreshed(state: &mut State, request_id: &str, diverged: bool) -> bool {
    let Some(id) = requested(state, request_id) else {
        return false;
    };
    if let Some(revival) = state.closed_tabs.reviving.get_mut(&id) {
        revival.phase = Phase::Listing(Instant::now() + LISTING_WINDOW);
    }
    if diverged {
        toast(state, tr(state.settings.lang(), DIVERGED));
    }
    state.reread_timeline(&id);
    true
}

/// The host could not bring the agent back. Whether the reply was to a request made here.
pub(crate) fn failed(state: &mut State, request_id: &str, message: &str) -> bool {
    let Some(id) = requested(state, request_id) else {
        return false;
    };
    // The host can publish the agent before it rejects the refresh.
    if message.contains("lacks persistence") {
        return refreshed(state, request_id, false);
    }
    let Some(revival) = state.closed_tabs.reviving.remove(&id) else {
        return false;
    };
    let tab = Slot::Agent(id.clone());
    let shown = state.selected_workspace == revival.workspace;
    let missing = message
        .trim()
        .to_ascii_lowercase()
        .starts_with("agent not found");
    let keep = !missing && !crate::internal_link::has_archived_tab(state, &id);
    if keep {
        // The agent is still archived, and its tab offers to bring it back.
        let active = shown && state.active_slot().as_ref() == Some(&tab);
        let archived = Slot::Other(WorkspaceTab::ArchivedAgent {
            agent_id: id.clone(),
        });
        if let Some(layout) = state.workspace_tabs.get_mut(&revival.workspace) {
            layout.update_panes(|pane| {
                for slot in pane.slots.iter_mut().chain(&mut pane.selected) {
                    if *slot == tab {
                        *slot = archived.clone();
                    }
                }
            });
        }
        read_archived(state, revival.agent, Some(revival.workspace));
        if active {
            state.select_slot(Some(archived));
        }
    }
    if !missing {
        toast(state, message);
    }
    if !keep
        && shown
        && let Some(pane) = state.pane_of(&tab)
    {
        let focused = state.focused_pane_id();
        state.focus_pane(pane);
        crate::tab_menu::finish_close(state, vec![tab], true);
        state.pending_archives.remove(&id);
        if let Some(focused) = focused {
            state.focus_pane(focused);
        }
    }
    for workspace in &mut state.workspaces {
        workspace.agents.retain(|agent| agent.id != id);
    }
    state.reconcile_workspace_tabs();
    if missing && revival.next && shown {
        reopen(state);
    }
    true
}

pub(crate) const DIVERGED: &str = "エージェントを再読み込みしましたが、プロバイダーの履歴がこのチャットと一致しないため同期しませんでした";

/// The message of the notice that offers to undo closing agents, and whether opening the last
/// closed tab does the same.
pub(crate) fn notice(state: &State) -> Option<(String, bool)> {
    let notice = state.closed_tabs.notice.as_ref()?;
    if notice.workspace.0 != crate::state::displayed_host_id(state) {
        return None;
    }
    let lang = state.settings.lang();
    Some(if notice.agents == 1 {
        let message = tr(lang, "エージェントをアーカイブしました");
        (message.to_owned(), true)
    } else {
        let count = notice.agents.to_string();
        let message = trf(lang, "{0}件のエージェントをアーカイブしました", &[&count]);
        (message, false)
    })
}

/// Ends the notice once its time is up. Returns how long it still shows otherwise.
pub(crate) fn expire(state: &mut State, now: Instant) -> Option<Duration> {
    let expires = state.closed_tabs.notice.as_ref()?.expires;
    if now < expires {
        return Some(expires - now);
    }
    state.closed_tabs.notice = None;
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ActiveTab, ConnectionStatus, PaneDirection, WorkspaceTab::File};
    use std::sync::mpsc::Receiver;

    const CLAUDE: &str = "agent-claude";
    const REVIEW: &str = "agent-review";

    fn live() -> (State, Receiver<BridgeCommand>) {
        let (commands, received) = std::sync::mpsc::channel();
        let mut state = State::default();
        state.live_mode = true;
        state.connection = ConnectionStatus::Connected {
            endpoint: "test".into(),
        };
        state.bridge_commands = Some(commands);
        (state, received)
    }

    fn close(state: &mut State, slot: &Slot) {
        assert!(state.select_slot(Some(slot.clone())));
        assert!(crate::tab_menu::close(state, slot.clone()));
    }

    fn slot(id: &str) -> Slot {
        Slot::Agent(id.into())
    }

    fn file(path: &str) -> Slot {
        Slot::Other(File { path: path.into() })
    }

    fn agent<'a>(state: &'a State, id: &str) -> Option<&'a AgentSession> {
        super::agent(state, &state.selected_workspace, id)
    }

    fn archived(received: &Receiver<BridgeCommand>) -> bool {
        let mut sent = received.try_iter();
        sent.any(|command| matches!(command, BridgeCommand::ArchiveAgents(_)))
    }

    fn unarchived(received: &Receiver<BridgeCommand>) -> Option<String> {
        received.try_iter().find_map(|command| match command {
            BridgeCommand::UnarchiveAgent { request_id, .. } => Some(request_id),
            _ => None,
        })
    }

    #[test]
    fn tabs_reopen_last_first_where_they_were() {
        let mut state = State::default();
        for path in ["a.rs", "b.rs"] {
            state.open_file_tab(path);
        }
        crate::state::open_new_agent_tab(&mut state);
        let order = state.selected_workspace_tabs().to_vec();
        let draft = order[4].clone();
        assert!(!can_reopen(&state) && !reopen(&mut state));
        close(&mut state, &draft);
        assert!(!can_reopen(&state), "a draft is not kept");
        close(&mut state, &order[2]);
        close(&mut state, &order[1]);
        assert_eq!(
            state.selected_workspace_tabs(),
            [slot(CLAUDE), file("b.rs")]
        );
        assert!(reopen(&mut state));
        assert_eq!(state.selected_agent, REVIEW);
        assert!(reopen(&mut state));
        assert_eq!(state.selected_workspace_tabs(), &order[..4]);
        assert_eq!(state.active_slot(), Some(file("a.rs")));
        assert!(!reopen(&mut state));

        // One that is open again is passed over.
        close(&mut state, &order[3]);
        close(&mut state, &order[2]);
        state.open_file_tab("a.rs");
        assert!(reopen(&mut state));
        assert_eq!(state.active_slot(), Some(file("b.rs")));

        // One of a pane that is gone goes to the focused one.
        assert!(state.split_pane_with_draft(PaneDirection::Right));
        let draft = state.active_slot().unwrap();
        state.open_file_tab("c.rs");
        close(&mut state, &draft);
        close(&mut state, &file("c.rs"));
        assert_eq!(
            state.selected_workspace_layout().unwrap().panes().count(),
            1
        );
        assert!(reopen(&mut state));
        assert_eq!(state.selected_workspace_tabs().last(), Some(&file("c.rs")));
    }

    #[test]
    fn a_workspace_remembers_ten_tabs() {
        let mut state = State::default();
        for i in 0..12 {
            state.open_file_tab(&format!("{i}.rs"));
        }
        for i in 0..12 {
            close(&mut state, &file(&format!("{i}.rs")));
        }
        for i in (2..12).rev() {
            assert!(reopen(&mut state));
            assert_eq!(state.active_slot(), Some(file(&format!("{i}.rs"))));
        }
        assert!(!reopen(&mut state));
    }

    #[test]
    fn an_agent_comes_back_once_its_archive_is_done() {
        let (mut state, received) = live();
        let listed = state.workspaces.clone();
        let without = |id: &str| {
            let mut rows = listed.clone();
            rows[0].agents.retain(|agent| agent.id != id);
            rows
        };
        close(&mut state, &slot(REVIEW));
        archive_held(&mut state, None);
        assert!(notice(&state).unwrap().1);
        assert!(reopen(&mut state));
        assert!(notice(&state).is_none());
        assert_eq!(state.selected_agent, REVIEW);
        assert_eq!(unarchived(&received), None, "it still archives");
        state.replace_live_workspaces(without(REVIEW));
        assert!(agent(&state, REVIEW).is_some());

        state.finish_tab_archive(REVIEW, None);
        let request = unarchived(&received).unwrap();
        state.replace_live_workspaces(without(REVIEW));
        assert_eq!(state.selected_workspace_tabs()[1], slot(REVIEW));
        assert!(refreshed(&mut state, &request, false));
        // The host lists it again, and then decides about it.
        state.replace_live_workspaces(listed.clone());
        state.replace_live_workspaces(without(REVIEW));
        assert!(agent(&state, REVIEW).is_none());
    }

    #[test]
    fn an_agent_reopened_at_once_is_never_archived() {
        let (mut state, received) = live();
        close(&mut state, &slot(REVIEW));
        assert!(archive_held(&mut state, Some(Instant::now())).is_some());
        assert!(reopen(&mut state));
        assert!(archive_held(&mut state, None).is_none());
        assert!(agent(&state, REVIEW).is_some() && state.closed_tabs.reviving.is_empty());
        assert!(!archived(&received));

        assert_eq!(state.selected_agent, REVIEW);
        close(&mut state, &slot(REVIEW));
        let later = Instant::now() + ARCHIVE_DELAY;
        assert!(archive_held(&mut state, Some(later)).is_none());
        assert!(archived(&received));
    }

    #[test]
    fn undo_leaves_another_workspace_on_screen() {
        let (mut state, received) = live();
        let home = state.selected_workspace.clone();
        let order = state.selected_workspace_tabs().to_vec();
        let next = state.workspaces.iter().find(|ws| ws.id != home).unwrap();
        let next = next.id.clone();
        for held in [true, false] {
            crate::state::select_workspace(&mut state, &home);
            close(&mut state, &slot(REVIEW));
            crate::state::select_workspace(&mut state, &next);
            if !held {
                archive_held(&mut state, None);
                state.finish_tab_archive(REVIEW, None);
            }
            let shown = state.active_slot();
            received.try_iter().count();
            undo(&mut state);
            assert_eq!(state.selected_workspace, next);
            assert_eq!(state.active_slot(), shown);
            assert_eq!(unarchived(&received).is_none(), held);
            crate::state::select_workspace(&mut state, &home);
            assert_eq!(state.selected_workspace_tabs(), order);
            assert_eq!(state.selected_agent, REVIEW);
        }
    }

    #[test]
    fn a_host_shown_again_has_its_closed_tabs() {
        let mut state = State::default();
        let (home, workspaces) = (key(&state), state.workspaces.clone());
        state.open_file_tab("a.rs");
        close(&mut state, &file("a.rs"));
        close(&mut state, &slot(REVIEW));
        state.active_host = Some("another-host".into());
        state.closed_tabs.host_left();
        state.replace_live_workspaces(Vec::new());
        assert!(notice(&state).is_none() && !can_reopen(&state));
        state.active_host = None;
        state.replace_live_workspaces(workspaces);
        crate::state::select_workspace(&mut state, &home.1);
        assert_eq!(key(&state), home);
        assert!(notice(&state).is_some() && can_reopen(&state));
    }

    #[test]
    fn a_file_reopens_at_the_line_of_its_link() {
        let mut state = State::default();
        state.open_file_tab_from_link("a.rs", Some((3, 4)));
        close(&mut state, &file("a.rs"));
        assert!(reopen(&mut state));
        assert_eq!(state.shown_file(), Some(("a.rs", Some((3, 4)))));
    }

    #[test]
    fn a_missing_agent_leaves_and_opens_the_tab_before_it() {
        let (mut state, received) = live();
        state.open_file_tab("a.rs");
        close(&mut state, &file("a.rs"));
        for id in [REVIEW, CLAUDE] {
            close(&mut state, &slot(id));
            state.finish_tab_archive(id, None);
        }
        received.try_iter().count();
        assert!(reopen(&mut state));
        let request = unarchived(&received).unwrap();
        assert!(failed(
            &mut state,
            &request,
            "Agent not found: agent-claude"
        ));
        assert!(agent(&state, CLAUDE).is_none());
        assert_eq!(state.selected_agent, REVIEW);
        let request = unarchived(&received).unwrap();
        assert!(failed(&mut state, &request, "No provider"));
        assert_eq!(
            crate::sidebar_archive::take_toast(&mut state).as_deref(),
            Some("No provider")
        );
        // It is still archived, and its tab offers to bring it back.
        let archived = Slot::Other(WorkspaceTab::ArchivedAgent {
            agent_id: REVIEW.into(),
        });
        assert_eq!(
            state.selected_workspace_tabs(),
            std::slice::from_ref(&archived)
        );
        assert_eq!(state.active_slot(), Some(archived));
        assert!(agent(&state, REVIEW).is_none());
        let tabs = &state.history_controls.archived_tabs;
        assert!(!tabs[REVIEW].session.title.is_empty());
        // The tab closed before both is still there to open.
        assert!(reopen(&mut state));
        assert_eq!(state.active_slot(), Some(file("a.rs")));
    }

    #[test]
    fn an_agent_is_remembered_once() {
        let (mut state, _received) = live();
        close(&mut state, &slot(REVIEW));
        state.finish_tab_archive(REVIEW, None);
        let session = AgentSession {
            id: REVIEW.into(),
            ..Default::default()
        };
        read_archived(&mut state, session, None);
        let archived = WorkspaceTab::ArchivedAgent {
            agent_id: REVIEW.into(),
        };
        open_workspace_tab(&mut state, archived.clone());
        close(&mut state, &Slot::Other(archived.clone()));
        assert!(notice(&state).is_none());
        assert!(reopen(&mut state));
        assert_eq!(state.active_slot(), Some(Slot::Other(archived.clone())));
        assert!(!reopen(&mut state));

        // Nor does it open beside its archived tab.
        let (mut state, _received) = live();
        close(&mut state, &slot(REVIEW));
        state.finish_tab_archive(REVIEW, None);
        open_workspace_tab(&mut state, archived);
        assert!(!reopen(&mut state));
        assert!(!state.selected_workspace_tabs().contains(&slot(REVIEW)));
    }

    #[test]
    fn an_agent_closed_again_stays_closed() {
        let (mut state, received) = live();
        for _ in 0..2 {
            close(&mut state, &slot(REVIEW));
            archive_held(&mut state, None);
            assert!(can_reopen(&state));
            if state.closed_tabs.batches == 1 {
                assert!(reopen(&mut state));
            }
        }
        state.finish_tab_archive(REVIEW, None);
        state.finish_tab_archive(REVIEW, None);
        assert_eq!(unarchived(&received), None);
        assert!(agent(&state, REVIEW).is_none());
    }

    #[test]
    fn an_agent_reopened_offline_comes_back_with_its_host() {
        let (mut state, received) = live();
        let listed = state.workspaces.clone();
        let mut without = listed.clone();
        without[0].agents.retain(|agent| agent.id != REVIEW);
        let online = state.connection.clone();
        for active in [false, true] {
            close(&mut state, &slot(REVIEW));
            state.finish_tab_archive(REVIEW, None);
            state.connection = ConnectionStatus::Disconnected {
                reason: "stopped".into(),
            };
            state.fail_tab_archives("stopped");
            assert!(reopen(&mut state));
            assert_eq!(state.selected_agent, REVIEW);
            state.replace_live_workspaces(without.clone());
            assert!(agent(&state, REVIEW).is_some());
            assert_eq!(unarchived(&received), None);
            state.connection = online.clone();
            // The agent can be active again by then.
            state.replace_live_workspaces(if active { &listed } else { &without }.clone());
            let request = unarchived(&received);
            assert_eq!(request.is_none(), active);
            if let Some(request) = request {
                assert!(refreshed(&mut state, &request, false));
                state.replace_live_workspaces(listed.clone());
            }
            assert!(state.closed_tabs.reviving.is_empty());
        }
    }

    #[test]
    fn a_pull_request_open_elsewhere_is_passed_over() {
        let mut state = State::default();
        for ws in &mut state.workspaces {
            ws.pull_request = Some(crate::state::mock_pull_request(12));
        }
        let main = Slot::Other(WorkspaceTab::PullRequest);
        state.open_file_tab("a.rs");
        close(&mut state, &file("a.rs"));
        state.select_explorer_tab(ExplorerTab::PullRequest);
        state.request_explorer_tabs_close(vec![ExplorerTab::PullRequest], None);
        open_workspace_tab(&mut state, WorkspaceTab::PullRequest);
        assert!(reopen(&mut state));
        assert_eq!(state.active_slot(), Some(file("a.rs")));
        close(&mut state, &main);
        state.select_explorer_tab(ExplorerTab::PullRequest);
        assert!(!reopen(&mut state));
        assert!(!state.pull_request_in_main());
    }

    #[test]
    fn an_archive_that_fails_leaves_nothing_to_undo() {
        let (mut state, _received) = live();
        close(&mut state, &slot(REVIEW));
        state.finish_tab_archive(REVIEW, Some("rejected".into()));
        assert!(notice(&state).is_none());
        assert!(!can_reopen(&state));
        assert!(state.selected_workspace_tabs().contains(&slot(REVIEW)));
    }

    #[test]
    fn the_notice_undoes_everything_closed_at_once() {
        use rune::Runtime;
        let mut state = State::default();
        state.open_file_tab("a.rs");
        state.open_file_tab("b.rs");
        let order = state.selected_workspace_tabs().to_vec();
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), rune::Env::default());
        rt.frame(0.);
        let ([x, y, w, h], _) = rt.presented(&order_key(&order[3])).unwrap();
        rt.secondary_down(x + w / 4., y + h / 2.);
        rt.secondary_up(x + w / 4., y + h / 2.);
        rt.frame(0.1);
        rt.click("tab-menu-others");
        rt.frame(1.);
        rt.click("tab-archive");
        rt.frame(1.);
        assert_eq!(rt.state.selected_workspace_tabs(), &order[3..]);
        assert_eq!(
            notice(&rt.state).unwrap(),
            ("2件のエージェントをアーカイブしました".to_owned(), false)
        );
        rt.click("agent-archived-toast-undo");
        assert_eq!(rt.state.selected_workspace_tabs(), order);
        assert!(notice(&rt.state).is_none() && !can_reopen(&rt.state));

        // Its time runs out, but the shortcut still opens the tab.
        rt.update(|state, _| close(state, &slot(REVIEW)));
        let later = Instant::now() + UNDO_WINDOW;
        assert_eq!(expire(&mut rt.state, later), None);
        assert!(notice(&rt.state).is_none());
        assert!(reopen(&mut rt.state));
        assert_eq!(rt.state.selected_agent, REVIEW);
    }

    fn order_key(slot: &Slot) -> String {
        match slot {
            Slot::Other(tab) => tab.key(),
            Slot::Agent(id) | Slot::PendingAgent(id) => format!("tab-{id}"),
        }
    }

    #[test]
    fn a_middle_click_closes_a_tab_and_the_shortcut_opens_it_again() {
        use rune::{Key, KeyEvent, Mods, PointerButton, Runtime};
        let mut state = State::default();
        state.open_file_tab("a.rs");
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), rune::Env::default());
        rt.frame(0.);
        let key = order_key(&file("a.rs"));
        let ([x, y, w, h], _) = rt.presented(&key).unwrap();
        let (x, y) = (x + w / 4., y + h / 2.);
        rt.button_down(x, y, PointerButton::Middle);
        rt.button_up(x, y, PointerButton::Middle);
        rt.frame(1.);
        assert!(rt.find(&key).is_none());
        rt.on_key = crate::spec().on_key;
        rt.key(KeyEvent {
            key: Key::Command('t'),
            mods: Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        });
        rt.frame(0.1);
        assert_eq!(
            rt.state.active_tab,
            ActiveTab::Other(File {
                path: "a.rs".into()
            })
        );
    }

    #[test]
    fn a_reload_says_how_it_went() {
        let (mut state, received) = live();
        let mut rt = {
            state.settings.language = Default::default();
            rune::Runtime::new(state, crate::view, (1200., 800.), rune::Env::default())
        };
        rt.frame(0.);
        let ([x, y, w, h], _) = rt.presented("tab-agent-claude").unwrap();
        let reload = |rt: &mut rune::Runtime<State>| {
            rt.secondary_down(x + w / 4., y + h / 2.);
            rt.secondary_up(x + w / 4., y + h / 2.);
            rt.frame(0.1);
            rt.click("tab-menu-reload");
            rt.frame(0.1);
            let sent = received.try_iter().find_map(|command| match command {
                BridgeCommand::RefreshAgent { request_id, .. } => Some(request_id),
                _ => None,
            });
            sent.unwrap()
        };
        let request = reload(&mut rt);
        assert!(rt.find("agent-reloading").is_some());
        let toast = |rt: &mut rune::Runtime<State>| {
            crate::sidebar_archive::take_toast(&mut rt.state).unwrap()
        };
        assert!(crate::tab_menu::reloaded(
            &mut rt.state,
            &request,
            Ok(false)
        ));
        assert_eq!(toast(&mut rt), "エージェントを再読み込みしました");
        let request = reload(&mut rt);
        assert!(crate::tab_menu::reloaded(&mut rt.state, &request, Ok(true)));
        assert_eq!(toast(&mut rt), DIVERGED);
        let request = reload(&mut rt);
        assert!(crate::tab_menu::reloaded(
            &mut rt.state,
            &request,
            Err("busy")
        ));
        assert_eq!(toast(&mut rt), "busy");
        assert!(rt.state.agent_reloads.is_empty());
    }
}
