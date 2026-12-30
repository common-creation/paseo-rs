//! Composer tracks are connection-scoped. Only provider children with a tab own a stream.
use crate::{
    State,
    bridge::{BridgeCommand, TrackCommand, TrackEvent},
    composer::{ControlsView, controls_view_for_agent, controls_view_for_remote, format_tokens},
    i18n::{Lang, tr},
    preferences::OpenSource,
    sidebar_model::{CheckSummary, DiffStat, PullRequestHint, StatusBucket},
    state::{
        AgentSession, AgentStatus, Page, RemoteAgentView, ShellMenu, TimelineEntry, TimelineKind,
        Workspace, WorkspaceTab, WorkspaceTabSlot, open_workspace_tab, select_agent,
    },
    timeline,
};
use paseo_protocol::{
    AgentBackgroundWorkItem, AgentTimelineCursor, ProviderSubagentDescriptor,
    ProviderSubagentStatus,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The model, effort and mode an agent runs with, once it has a model.
fn control_facts(agent: &AgentSession, view: Option<ControlsView>) -> Option<Vec<String>> {
    let config = &agent.config;
    config.runtime_model.as_ref().or(config.model.as_ref())?;
    let view = view?;
    let mut facts = vec![view.model_label.clone()];
    facts.extend(view.thinking_label());
    facts.extend(view.mode_label());
    Some(facts)
}

fn agent_facts_line(agent: &AgentSession, view: Option<ControlsView>) -> Option<String> {
    let mut facts = control_facts(agent, view)?;
    if let Some(usage) = agent.config.usage.filter(|usage| usage.max_tokens > 0) {
        let share = usage.used_tokens as f64 / usage.max_tokens as f64 * 100.0;
        let [used, max] = [usage.used_tokens, usage.max_tokens].map(format_tokens);
        facts.push(format!("{used} / {max} tokens ({:.0}%)", share.min(100.0)));
    }
    Some(facts.join(" · "))
}

#[derive(Default)]
pub(crate) struct Features {
    provider: bool,
    background: bool,
    pub timeline: bool,
    /// Children name the subagent that started them.
    nesting: bool,
    /// The daemon keeps provider children archived.
    archive: bool,
    pub stop: bool,
    pub detach: bool,
}

#[derive(Default)]
struct Parent {
    providers: Vec<ProviderSubagentDescriptor>,
    work: Option<Vec<AgentBackgroundWorkItem>>,
    work_error: Option<String>,
    // A present key with no error means the request is in flight.
    stops: HashMap<String, Option<String>>,
    detaches: HashMap<ChildKey, Option<String>>,
    /// Finished provider children taken off the list of a daemon that cannot archive them.
    dismissed: HashSet<String>,
    /// Provider children being archived, hidden until the daemon answers.
    archiving: HashSet<String>,
    archive: Option<ArchiveFinished>,
}

impl Parent {
    /// A child that runs again comes back to the list it was archived from.
    fn show_running(&mut self, row: &ProviderSubagentDescriptor) {
        if row.archived_at.is_some() {
            self.archiving.remove(&row.id);
        } else if row.status == ProviderSubagentStatus::Running {
            self.archiving.remove(&row.id);
            self.dismissed.remove(&row.id);
        }
    }

    fn put_provider(&mut self, row: ProviderSubagentDescriptor) {
        self.show_running(&row);
        match self.providers.iter_mut().find(|old| old.id == row.id) {
            Some(old) => *old = row,
            None => self.providers.push(row),
        }
    }

    /// Takes the active children of a daemon's list. It leaves out the archived ones, which an
    /// open tab still names.
    fn replace_providers(&mut self, rows: Vec<ProviderSubagentDescriptor>) {
        let listed: HashSet<_> = rows.iter().map(|row| row.id.clone()).collect();
        let old = std::mem::take(&mut self.providers);
        let (known, kept): (Vec<_>, Vec<_>) =
            old.into_iter().partition(|row| listed.contains(&row.id));
        self.providers = kept
            .into_iter()
            .filter(|row| row.archived_at.is_some() || self.archiving.contains(&row.id))
            .collect();
        for mut row in rows {
            // A list read before the archive may arrive after it.
            if let Some(old) = known.iter().find(|old| old.id == row.id)
                && row.status != ProviderSubagentStatus::Running
                && old.updated_at == row.updated_at
            {
                row.archived_at = row.archived_at.or_else(|| old.archived_at.clone());
            }
            self.put_provider(row);
        }
    }

    /// Takes what a history page says of its child (upstream `mergeTimelineDescriptor`).
    fn merge_provider(&mut self, row: ProviderSubagentDescriptor) {
        use ProviderSubagentStatus::Running;
        if let Some(old) = self.providers.iter().find(|old| old.id == row.id) {
            let stale = match row.updated_at.cmp(&old.updated_at) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
                std::cmp::Ordering::Equal => match (&old.archived_at, &row.archived_at) {
                    (None, Some(_)) => old.status == Running,
                    (Some(_), None) => row.status != Running,
                    _ => false,
                },
            };
            if stale {
                return;
            }
        }
        self.put_provider(row);
    }

    /// Shows the children again that the daemon did not archive. `failed` counts them as
    /// failures; otherwise they still run. True if a bulk archive asked for them.
    fn settle_providers(&mut self, asked: &[String], failed: bool) -> bool {
        for id in asked {
            self.archiving.remove(id);
        }
        let Some(archive) = &mut self.archive else {
            return false;
        };
        let before = archive.providers.len();
        archive.providers.retain(|id| !asked.contains(id));
        let settled = before - archive.providers.len();
        if settled == 0 {
            return false;
        }
        archive.failed += if failed { settled } else { 0 };
        self.close_archive();
        true
    }

    /// Ends a bulk archive that has nothing left to wait for, unless it has failures to retry.
    fn close_archive(&mut self) {
        if let Some(archive) = &mut self.archive
            && !archive.running()
        {
            archive.total = archive.failed;
            if archive.failed == 0 {
                self.archive = None;
            }
        }
    }
}

/// Identifies a child by its actual host and id, so same-id children on different hosts and
/// operations that finish after a host switch stay apart.
type ChildKey = (String, String);

fn child_host_key(server_id: Option<&str>, id: &str, displayed_host: &str) -> ChildKey {
    let host = server_id
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .unwrap_or(displayed_host);
    (host.to_owned(), id.to_owned())
}

/// A bulk archive of finished subagents (upstream `ArchiveFinishedStatus`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ArchiveFinished {
    pub total: usize,
    pub failed: usize,
    pending: HashSet<ChildKey>,
    /// The provider children among them.
    providers: HashSet<String>,
}

impl ArchiveFinished {
    pub(crate) fn running(&self) -> bool {
        !self.pending.is_empty() || !self.providers.is_empty()
    }

    pub(crate) fn completed(&self) -> usize {
        self.total - self.pending.len() - self.providers.len()
    }
}

#[derive(Default)]
pub(crate) struct Tracks {
    pub features: Features,
    parents: HashMap<String, Parent>,
    /// The provider children with a tab, by parent and id. One is read once its tab shows.
    children: BTreeMap<(String, String), ChildTimeline>,
    /// Subagents being archived, hidden until the daemon answers.
    archiving: HashSet<ChildKey>,
    /// Children detached or archived successfully, hidden even if a stale directory still
    /// names the parent.
    hidden: HashSet<ChildKey>,
    /// The agent of the pane being drawn, while that is not the selected one.
    drawn: std::cell::RefCell<Option<String>>,
}

impl Tracks {
    /// Drops hidden markers once a directory snapshot no longer lists the agent, so an
    /// unarchived agent can return to the list.
    pub(crate) fn retain_hidden_present(&mut self, host: &str, workspaces: &[Workspace]) {
        let present: HashSet<&str> = workspaces
            .iter()
            .flat_map(|workspace| &workspace.agents)
            .map(|agent| agent.id.as_str())
            .collect();
        self.hidden
            .retain(|(hidden_host, id)| hidden_host != host || present.contains(id.as_str()));
    }
}

/// The workspace facts a child running outside the parent's workspace adds to its row
/// (upstream `selectSubagentMetaItems`). Fixed items rather than the sidebar's display prefs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChildMeta {
    /// The host to name when the child runs on another host.
    pub host: Option<String>,
    /// The project, when the child belongs to another project.
    pub project: Option<String>,
    /// The workspace the child runs in (kept for every workspace other than the parent's).
    pub workspace: Option<String>,
    pub pull_request: Option<PullRequestHint>,
    pub checks: Option<CheckSummary>,
    pub diff: Option<DiffStat>,
}

impl ChildMeta {
    fn is_empty(&self) -> bool {
        self.host.is_none()
            && self.project.is_none()
            && self.workspace.is_none()
            && self.pull_request.is_none()
            && self.checks.is_none()
            && self.diff.is_none()
    }

    /// How many icons the meta line draws before the text, for the panel's width estimate.
    pub(crate) fn icon_count(&self) -> usize {
        usize::from(self.host.is_some())
            + usize::from(self.project.is_some())
            + usize::from(self.workspace.is_some())
            + usize::from(self.pull_request.is_some())
            + usize::from(self.checks.is_some())
            + usize::from(self.diff.is_some())
    }
}

#[derive(Clone)]
pub(crate) struct ChildRow {
    pub id: String,
    /// The agent it belongs to.
    pub parent: String,
    pub title: String,
    pub status: &'static str,
    pub provider: bool,
    pub subtitle: Option<String>,
    /// Where the child runs, when that is not the parent's workspace.
    pub meta: Option<ChildMeta>,
    /// The host the child runs on; empty for the displayed host and provider children.
    pub server_id: Option<String>,
    /// The provider whose icon the row shows.
    pub icon: String,
    /// Upstream `isFinishedSubagent`: nothing of it runs, so it can be archived.
    pub finished: bool,
}

impl ChildRow {
    /// The host the child runs on, when that is not the displayed host.
    pub(crate) fn remote_host<'a>(&'a self, state: &State) -> Option<&'a str> {
        let host = self.server_id.as_deref().filter(|host| !host.is_empty())?;
        (host != crate::state::displayed_host_id(state).as_str()).then_some(host)
    }
}

impl ChildRow {
    /// Upstream `deriveSubagentStatusBucket`: what the child is doing, not whether anyone read it.
    pub(crate) fn bucket(&self) -> StatusBucket {
        match self.status {
            "running" => StatusBucket::Running,
            "waiting" => StatusBucket::Waiting,
            "failed" => StatusBucket::Failed,
            _ => StatusBucket::Done,
        }
    }
}

#[derive(Default)]
pub(crate) struct ChildTimeline {
    pub id: String,
    pub title: String,
    pub status: &'static str,
    pub entries: Vec<TimelineEntry>,
    pub loading: bool,
    pub error: Option<String>,
    pub has_older: bool,
    first: Option<AgentTimelineCursor>,
    epoch: Option<String>,
    last: Option<u64>,
    before: Option<AgentTimelineCursor>,
    // Pushes may arrive before the initial tail response.
    buffered: Vec<(String, u64, TimelineEntry)>,
}

// Keep the raw statuses for progress tracking and child timeline matching.
pub(crate) fn status_label(lang: Lang, status: &'static str) -> &'static str {
    match status {
        "running" => tr(lang, "実行中"),
        "completed" => tr(lang, "完了済み"),
        "failed" => tr(lang, "失敗"),
        "canceled" => tr(lang, "キャンセル済み"),
        "waiting" => tr(lang, "待機"),
        _ => status,
    }
}

fn provider_row(lang: Lang, row: &ProviderSubagentDescriptor) -> ChildRow {
    fn label(value: &Option<String>) -> Option<&str> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("new agent"))
    }

    let description = label(&row.description);
    let title = label(&row.title);
    ChildRow {
        id: row.id.clone(),
        parent: row.parent_agent_id.clone(),
        title: description
            .or(title)
            .unwrap_or_else(|| tr(lang, "Claude サブエージェント"))
            .into(),
        subtitle: label(&row.subtitle)
            .or(description.and(title))
            .map(str::to_owned),
        meta: None,
        server_id: None,
        status: match row.status {
            ProviderSubagentStatus::Running => "running",
            ProviderSubagentStatus::Completed => "completed",
            ProviderSubagentStatus::Failed => "failed",
            ProviderSubagentStatus::Canceled => "canceled",
        },
        provider: true,
        icon: row.provider.clone(),
        finished: row.status != ProviderSubagentStatus::Running,
    }
}

/// The parent and id of a provider child's tab.
fn child_key(slot: &WorkspaceTabSlot) -> Option<(String, String)> {
    match slot.content()? {
        WorkspaceTab::ProviderSubagent { parent, id } => Some((parent.clone(), id.clone())),
        _ => None,
    }
}

impl State {
    pub(crate) fn clear_tracks(&mut self) {
        // A provider child archived from the list stays out of it after a reconnect.
        let parents = std::mem::take(&mut self.tracks.parents)
            .into_iter()
            .filter(|(_, parent)| !parent.dismissed.is_empty())
            .map(|(id, parent)| {
                let kept = Parent {
                    dismissed: parent.dismissed,
                    ..Parent::default()
                };
                (id, kept)
            })
            .collect();
        let hidden = std::mem::take(&mut self.tracks.hidden);
        self.tracks = Tracks {
            parents,
            hidden,
            ..Tracks::default()
        };
        self.reconcile_track_menu();
    }

    pub(crate) fn reconcile_track_menu(&mut self) {
        match self.open_menu {
            Some(ShellMenu::Subagents)
                if self.track_rows().is_empty() && self.archive_finished().is_none() =>
            {
                self.open_menu = None;
            }
            Some(ShellMenu::NestedSubagents(pane))
                if !self.shown_child(pane).is_some_and(|(parent, id)| {
                    self.nested_rows(&parent, &id).next().is_some()
                }) =>
            {
                self.open_menu = None;
            }
            Some(ShellMenu::Tasks) if self.agent_tasks().is_empty() => self.open_menu = None,
            Some(ShellMenu::Heartbeats) if self.agent_heartbeats().is_empty() => {
                self.open_menu = None;
            }
            Some(ShellMenu::BackgroundWork) if self.work_count() == 0 => self.open_menu = None,
            _ => {}
        }
    }

    /// Runs `draw` with the tracks of `agent`, whose pane has no focus.
    pub(crate) fn with_tracks_of<T>(&self, agent: &str, draw: impl FnOnce() -> T) -> T {
        self.tracks.drawn.replace(Some(agent.to_owned()));
        let result = draw();
        self.tracks.drawn.replace(None);
        result
    }

    /// The agent whose tracks are read: the selected one, but for [`Self::with_tracks_of`].
    pub(crate) fn tracked_agent(&self) -> Option<&AgentSession> {
        let drawn = self.tracks.drawn.borrow();
        let Some(id) = &*drawn else {
            return self.selected_agent();
        };
        let mut agents = self.selected_workspace()?.agents.iter();
        agents.find(|agent| agent.id == *id)
    }

    fn send_track(&self, command: TrackCommand) -> bool {
        self.bridge_commands
            .as_ref()
            .is_some_and(|tx| tx.send(BridgeCommand::Track(command)).is_ok())
    }

    pub(crate) fn refresh_tracks(&mut self) {
        self.sync_children();
        if self.tracks.features.provider {
            let selected = self.selected_agent().map(|agent| agent.id.as_str());
            let mut agents: Vec<_> = selected
                .into_iter()
                .chain(self.visible_agent_ids())
                .collect();
            agents.sort_unstable();
            agents.dedup();
            for agent in agents {
                self.send_track(TrackCommand::List(agent.to_owned()));
            }
        }
        self.refresh_work();
    }

    pub(crate) fn refresh_work(&mut self) {
        if self.tracks.features.background
            && let Some(agent) = self.selected_agent()
        {
            let parent = agent.id.clone();
            self.send_track(TrackCommand::Background(parent.clone()));
            self.tracks.parents.entry(parent).or_default().work_error = None;
        }
    }

    pub(crate) fn track_rows(&self) -> Vec<ChildRow> {
        let Some(parent) = self
            .tracked_agent()
            .filter(|_| self.tracks.features.provider)
        else {
            return vec![];
        };
        let providers = self.provider_rows(&parent.id, None);
        let displayed_host = crate::state::displayed_host_id(self);
        let parent_host = self
            .selected_workspace()
            .map(|workspace| {
                crate::sidebar_model::workspace_host(workspace, &displayed_host).to_owned()
            })
            .unwrap_or_else(|| displayed_host.clone());
        let mut workspaces: Vec<(String, &Workspace)> = self
            .visible_workspaces()
            .map(|workspace| {
                (
                    crate::sidebar_model::workspace_host(workspace, &displayed_host).to_owned(),
                    workspace,
                )
            })
            .collect();
        // Subagents on connected hosts are listed from the host directories kept for the sidebar.
        for (server_id, directory) in &self.host_directories {
            if *server_id == displayed_host || !directory.loaded {
                continue;
            }
            for workspace in &directory.workspaces {
                if !self.sidebar_layout.show_background && workspace.background {
                    continue;
                }
                let host = crate::sidebar_model::workspace_host(workspace, server_id);
                workspaces.push((host.to_owned(), workspace));
            }
        }
        let filter_host = displayed_host.clone();
        let map_host = displayed_host.clone();
        let local = workspaces
            .into_iter()
            .flat_map(|(host, workspace)| {
                workspace
                    .agents
                    .iter()
                    .map(move |agent| (host.clone(), workspace, agent))
            })
            .filter(|(_, _, agent)| self.sidebar_layout.show_background || !agent.background)
            .filter(|(host, _, agent)| {
                if agent.parent_agent_id.as_ref() != Some(&parent.id) {
                    return false;
                }
                let child_host = if host.is_empty() {
                    filter_host.as_str()
                } else {
                    host.as_str()
                };
                let parent_server = agent
                    .parent_server_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|server| !server.is_empty())
                    .unwrap_or(child_host);
                parent_server == parent_host
            })
            .filter(|(host, _, agent)| {
                let key = child_host_key(Some(host.as_str()), &agent.id, &filter_host);
                !self.tracks.archiving.contains(&key) && !self.tracks.hidden.contains(&key)
            })
            .map(|(host, workspace, agent)| {
                let remote = !host.is_empty() && host != map_host;
                ChildRow {
                    id: agent.id.clone(),
                    parent: parent.id.clone(),
                    title: agent.title.clone(),
                    provider: false,
                    subtitle: self.child_facts(agent, remote),
                    meta: self.child_meta(workspace, &host),
                    server_id: (!host.is_empty()).then(|| host.clone()),
                    icon: agent.config.provider.clone(),
                    finished: !agent.turn_running()
                        && agent.waiting_on == 0
                        && agent.background_count == 0,
                    status: if agent.status == AgentStatus::Error {
                        "failed"
                    } else if agent.turn_running() {
                        "running"
                    } else if agent.waiting_on > 0 {
                        "waiting"
                    } else {
                        "completed"
                    },
                }
            });
        providers.chain(local).collect()
    }

    /// The provider children that `owner` started, or the agent itself. A daemon that does not
    /// tell them apart lists them all under the agent.
    fn provider_rows(&self, parent: &str, owner: Option<&str>) -> impl Iterator<Item = ChildRow> {
        let nesting = self.tracks.features.nesting;
        self.tracks
            .parents
            .get(parent)
            .into_iter()
            .flat_map(|p| {
                p.providers.iter().filter(|row| {
                    row.archived_at.is_none()
                        && !p.archiving.contains(&row.id)
                        && !p.dismissed.contains(&row.id)
                })
            })
            .filter(move |row| !nesting || row.parent_subagent_id.as_deref() == owner)
            .map(|row| provider_row(self.settings.lang(), row))
    }

    /// The children of a provider subagent (upstream `providerParentSubagentId`).
    pub(crate) fn nested_rows(&self, parent: &str, id: &str) -> impl Iterator<Item = ChildRow> {
        self.provider_rows(parent, Some(id))
            .filter(|_| self.tracks.features.nesting)
    }

    /// Archives provider children, hiding them at once. A daemon that cannot archive them only
    /// has them taken off the list. False if the request could not be sent.
    fn archive_providers(&mut self, parent: &str, children: Vec<String>) -> bool {
        if children.is_empty() {
            return true;
        }
        let archives = self.tracks.features.archive;
        let sent = !archives
            || self.send_track(TrackCommand::Archive {
                parent: parent.to_owned(),
                children: children.clone(),
            });
        let entry = self.tracks.parents.entry(parent.to_owned()).or_default();
        if !archives {
            entry.dismissed.extend(children);
        } else if sent {
            entry.archiving.extend(children);
        }
        sent
    }

    /// Archives one finished provider child.
    pub(crate) fn archive_provider_child(&mut self, parent: &str, id: &str) {
        self.archive_providers(parent, vec![id.to_owned()]);
        self.reconcile_track_menu();
    }

    /// Archives the finished children of a provider subagent.
    pub(crate) fn archive_nested_children(&mut self, parent: &str, id: &str) {
        let finished: Vec<_> = self
            .nested_rows(parent, id)
            .filter(|row| row.finished)
            .map(|row| row.id)
            .collect();
        self.archive_providers(parent, finished);
        self.reconcile_track_menu();
    }

    /// The model, effort and mode a child runs with. Another host's child is read from its own
    /// session, never from a same-id agent on the displayed host.
    fn child_facts(&self, agent: &AgentSession, remote: bool) -> Option<String> {
        let view = if remote {
            Some(crate::composer::controls_view_for_remote_session(
                self, agent,
            ))
        } else {
            controls_view_for_agent(self, &agent.id)
        };
        let facts = control_facts(agent, view)?;
        Some(facts.join(" · "))
    }

    /// What a child row says about the workspace it runs in when that is not its parent's
    /// (upstream `selectSubagentMetaItems` plus the workspace name paseo-rs always showed):
    /// where it lives, then its change request, CI and diff.
    fn child_meta(&self, workspace: &Workspace, row_host: &str) -> Option<ChildMeta> {
        let parent = self.selected_workspace()?;
        let displayed_host = crate::state::displayed_host_id(self);
        let parent_host = crate::sidebar_model::workspace_host(parent, &displayed_host);
        let cross_host = row_host != parent_host;
        if !cross_host && workspace.id == parent.id {
            return None;
        }
        // Two workspaces with no project share nothing, so one is always elsewhere.
        let other_project = cross_host
            || workspace.project_id.is_empty()
            || workspace.project_id != parent.project_id;
        let mut meta = ChildMeta::default();
        if cross_host {
            meta.host = Some(row_host.to_owned());
        }
        if other_project {
            let name = if workspace.project_name.trim().is_empty() {
                &workspace.name
            } else {
                &workspace.project_name
            };
            if !name.trim().is_empty() {
                meta.project = Some(name.clone());
            }
        }
        let workspace_name = workspace.name.trim();
        if !workspace_name.is_empty() && meta.project.as_deref() != Some(workspace_name) {
            meta.workspace = Some(workspace_name.to_owned());
        }
        if let Some(pull_request) = &workspace.pull_request {
            meta.pull_request = Some(pull_request.clone());
            meta.checks = pull_request.checks;
        }
        if let Some(diff) = &workspace.diff_stat {
            meta.diff = Some(*diff);
        }
        (!meta.is_empty()).then_some(meta)
    }

    /// What the composer's controls and context meter would show, as one line, for an agent
    /// shown without its composer (upstream `buildAgentFactsLine`).
    pub(crate) fn agent_facts_line(&self, agent: &AgentSession) -> Option<String> {
        agent_facts_line(agent, controls_view_for_agent(self, &agent.id))
    }

    /// [`Self::agent_facts_line`] of an agent on another host.
    pub(crate) fn remote_facts_line(&self, view: &RemoteAgentView) -> Option<String> {
        let controls = controls_view_for_remote(self, &view.server_id, &view.agent_id);
        agent_facts_line(&view.session, controls)
    }

    /// The parent of the agent, while it is listed.
    pub(crate) fn parent_agent(&self) -> Option<(&Workspace, &AgentSession)> {
        let id = self.tracked_agent()?.parent_agent_id.as_ref()?;
        self.visible_workspaces()
            .flat_map(|w| w.agents.iter().map(move |a| (w, a)))
            .find(|(_, a)| a.id == *id)
    }

    /// The agent's latest task list, also of the open agent of another host.
    pub(crate) fn agent_tasks(&self) -> &[paseo_protocol::TodoItem] {
        let remote = self.remote_agent.as_ref().map(|view| &view.session);
        remote
            .or_else(|| self.tracked_agent())
            .and_then(|agent| {
                agent
                    .timeline
                    .iter()
                    .rev()
                    .find(|row| row.kind == TimelineKind::Todo)
            })
            .map_or(&[], |row| row.todos.as_slice())
    }

    pub(crate) fn archive_finished(&self) -> Option<&ArchiveFinished> {
        self.track_parent()?.archive.as_ref()
    }

    pub(crate) fn archive_child(&mut self, id: &str) {
        self.archive_child_on(id, None);
    }

    pub(crate) fn archive_child_on(&mut self, id: &str, server_id: Option<&str>) {
        let displayed = crate::state::displayed_host_id(self);
        let host = server_id.map(str::to_owned).or_else(|| {
            self.track_rows()
                .into_iter()
                .find(|row| !row.provider && row.id == id)
                .and_then(|row| row.server_id)
        });
        let key = child_host_key(host.as_deref(), id, &displayed);
        if self.tracks.archiving.contains(&key) {
            return;
        }
        let remote = key.0 != displayed;
        let sent = if remote {
            self.bridge_commands.as_ref().is_some_and(|tx| {
                tx.send(BridgeCommand::ArchiveHostAgents {
                    server_id: key.0.clone(),
                    agent_ids: vec![id.into()],
                })
                .is_ok()
            })
        } else {
            self.bridge_commands.as_ref().is_some_and(|tx| {
                tx.send(BridgeCommand::ArchiveAgents(vec![id.into()]))
                    .is_ok()
            })
        };
        if !sent {
            return;
        }
        self.tracks.archiving.insert(key);
        self.reconcile_track_menu();
    }

    /// Archives every finished child on the displayed host: provider rows in one request,
    /// agents one by one. Another host's children are archived individually,
    /// because its cached directory is not live enough to bulk-archive safely.
    pub(crate) fn archive_finished_children(&mut self) {
        if self
            .archive_finished()
            .is_some_and(ArchiveFinished::running)
        {
            return;
        }
        let rows: Vec<_> = self
            .track_rows()
            .into_iter()
            .filter(|row| row.finished && row.remote_host(self).is_none())
            .collect();
        let (provider, local): (Vec<_>, Vec<_>) = rows.into_iter().partition(|row| row.provider);
        let displayed = crate::state::displayed_host_id(self);
        let local_ids: Vec<String> = local.into_iter().map(|row| row.id).collect();
        let total = provider.len() + local_ids.len();
        let sent = local_ids.is_empty()
            || self.bridge_commands.as_ref().is_some_and(|tx| {
                tx.send(BridgeCommand::ArchiveAgents(local_ids.clone()))
                    .is_ok()
            });
        let parent = self.selected_agent.clone();
        let provider: Vec<String> = provider.into_iter().map(|row| row.id).collect();
        let provider_sent = self.archive_providers(&parent, provider.clone());
        let awaited = self.tracks.features.archive && !provider.is_empty();
        let mut failed = if sent { 0 } else { local_ids.len() };
        if !provider_sent {
            failed += provider.len();
        }
        let entry = self.tracks.parents.entry(parent).or_default();
        entry.archive = (awaited || !local_ids.is_empty()).then(|| ArchiveFinished {
            total,
            failed,
            providers: if awaited && provider_sent {
                provider.into_iter().collect()
            } else {
                HashSet::new()
            },
            pending: if sent {
                local_ids
                    .iter()
                    .map(|id| child_host_key(None, id, &displayed))
                    .collect()
            } else {
                HashSet::new()
            },
        });
        if sent {
            self.tracks.archiving.extend(
                local_ids
                    .into_iter()
                    .map(|id| child_host_key(None, &id, &displayed)),
            );
        }
        self.reconcile_track_menu();
    }

    /// The daemon answered one `ArchiveAgents` entry. A failed child returns to the list.
    pub(crate) fn finish_child_archive(&mut self, id: &str, error: Option<&str>) {
        self.finish_child_archive_on(None, id, error);
    }

    /// The daemon of another host answered one archive request.
    pub(crate) fn finish_host_child_archive(
        &mut self,
        server_id: &str,
        id: &str,
        error: Option<&str>,
    ) {
        self.finish_child_archive_on(Some(server_id), id, error);
    }

    fn child_removed_from_cache(&self, server_id: Option<&str>, id: &str, displayed: &str) -> bool {
        match server_id.map(str::trim).filter(|host| !host.is_empty()) {
            Some(host) if host != displayed => {
                self.host_directories.get(host).is_some_and(|directory| {
                    !directory
                        .workspaces
                        .iter()
                        .any(|workspace| workspace.agents.iter().any(|agent| agent.id == id))
                })
            }
            _ => !self
                .workspaces
                .iter()
                .any(|workspace| workspace.agents.iter().any(|agent| agent.id == id)),
        }
    }

    fn child_still_linked(&self, server_id: Option<&str>, id: &str, displayed: &str) -> bool {
        let linked = |workspaces: &[Workspace]| {
            workspaces
                .iter()
                .flat_map(|workspace| &workspace.agents)
                .any(|agent| agent.id == id && agent.parent_agent_id.is_some())
        };
        match server_id.map(str::trim).filter(|host| !host.is_empty()) {
            Some(host) if host != displayed => self
                .host_directories
                .get(host)
                .is_some_and(|directory| linked(&directory.workspaces)),
            _ => linked(&self.workspaces),
        }
    }

    fn finish_child_archive_on(&mut self, server_id: Option<&str>, id: &str, error: Option<&str>) {
        let displayed = crate::state::displayed_host_id(self);
        let key = child_host_key(server_id, id, &displayed);
        if !self.tracks.archiving.remove(&key) {
            return;
        }
        let mut bulk = false;
        for parent in self.tracks.parents.values_mut() {
            let Some(archive) = &mut parent.archive else {
                continue;
            };
            if archive.pending.remove(&key) {
                bulk = true;
                archive.failed += usize::from(error.is_some());
                parent.close_archive();
            }
        }
        match error {
            Some(error) if !bulk => crate::sidebar_archive::toast(self, error),
            Some(_) => {}
            None => {
                let removed = self.child_removed_from_cache(server_id, id, &displayed);
                if !removed {
                    self.tracks.hidden.insert(key.clone());
                }
                if let Some(server_id) = server_id {
                    if server_id.is_empty() || server_id == displayed {
                        for workspace in &mut self.workspaces {
                            workspace.agents.retain(|agent| agent.id != id);
                        }
                    }
                    if let Some(directory) = self.host_directories.get_mut(server_id) {
                        for workspace in &mut directory.workspaces {
                            workspace.agents.retain(|agent| agent.id != id);
                        }
                    }
                } else {
                    for workspace in &mut self.workspaces {
                        workspace.agents.retain(|agent| agent.id != id);
                    }
                }
                if self.live_mode
                    && !removed
                    && server_id
                        .is_none_or(|server_id| server_id.is_empty() || server_id == displayed)
                {
                    self.archived_until_removed.insert(id.to_owned());
                }
            }
        }
        self.reconcile_track_menu();
    }

    fn track_parent(&self) -> Option<&Parent> {
        self.tracks.parents.get(&self.tracked_agent()?.id)
    }

    pub(crate) fn work_items(&self) -> &[AgentBackgroundWorkItem] {
        self.track_parent()
            .and_then(|p| p.work.as_deref())
            .unwrap_or_default()
    }

    pub(crate) fn work_count(&self) -> usize {
        if !self.tracks.features.background {
            return 0;
        }
        self.track_parent()
            .and_then(|p| p.work.as_ref())
            .map_or_else(
                || self.tracked_agent().map_or(0, |a| a.background_count),
                Vec::len,
            )
    }

    pub(crate) fn work_error(&self) -> Option<&str> {
        self.track_parent()?.work_error.as_deref()
    }

    fn operation(&self, id: &str, stop: bool, server_id: Option<&str>) -> Option<&Option<String>> {
        let parent = self.track_parent()?;
        if stop {
            parent.stops.get(id)
        } else {
            let displayed = crate::state::displayed_host_id(self);
            parent
                .detaches
                .get(&child_host_key(server_id, id, &displayed))
        }
    }

    pub(crate) fn track_pending(&self, id: &str, stop: bool) -> bool {
        self.track_pending_on(id, stop, None)
    }

    pub(crate) fn track_pending_on(&self, id: &str, stop: bool, server_id: Option<&str>) -> bool {
        matches!(self.operation(id, stop, server_id), Some(None))
    }

    pub(crate) fn track_error(&self, id: &str, stop: bool) -> Option<&str> {
        self.track_error_on(id, stop, None)
    }

    pub(crate) fn track_error_on(
        &self,
        id: &str,
        stop: bool,
        server_id: Option<&str>,
    ) -> Option<&str> {
        self.operation(id, stop, server_id)?.as_deref()
    }

    pub(crate) fn detach_child(&mut self, id: &str) {
        self.detach_child_on(id, None);
    }

    pub(crate) fn detach_child_on(&mut self, id: &str, server_id: Option<&str>) {
        if !self.tracks.features.detach
            || self.track_pending_on(id, false, server_id)
            || !self.track_rows().iter().any(|r| !r.provider && r.id == id)
        {
            return;
        }
        let displayed = crate::state::displayed_host_id(self);
        let host = server_id.map(str::to_owned).or_else(|| {
            self.track_rows()
                .into_iter()
                .find(|row| !row.provider && row.id == id)
                .and_then(|row| row.server_id)
        });
        let key = child_host_key(host.as_deref(), id, &displayed);
        let remote = key.0 != displayed;
        let parent = self.selected_agent.clone();
        let sent = if remote {
            self.bridge_commands.as_ref().is_some_and(|tx| {
                tx.send(BridgeCommand::DetachHostAgent {
                    server_id: key.0.clone(),
                    parent: parent.clone(),
                    child: id.into(),
                })
                .is_ok()
            })
        } else {
            self.send_track(TrackCommand::Detach {
                parent: parent.clone(),
                child: id.into(),
                server_id: (!displayed.is_empty()).then(|| displayed.clone()),
            })
        };
        if sent {
            self.tracks
                .parents
                .entry(parent)
                .or_default()
                .detaches
                .insert(key, None);
        }
    }

    pub(crate) fn stop_work(&mut self, item: &AgentBackgroundWorkItem) {
        if !self.tracks.features.stop
            || item.can_stop != Some(true)
            || self.track_pending(&item.id, true)
            || !self.work_items().contains(item)
        {
            return;
        }
        let Some(token) = item.stop_token.clone() else {
            return;
        };
        let parent = self.selected_agent.clone();
        if self.send_track(TrackCommand::Stop {
            parent: parent.clone(),
            item: item.id.clone(),
            token,
        }) {
            self.tracks
                .parents
                .entry(parent)
                .or_default()
                .stops
                .insert(item.id.clone(), None);
        }
    }

    pub(crate) fn open_child(&mut self, row: &ChildRow) {
        self.open_menu = None;
        if !row.provider {
            if let Some(host) = row.remote_host(self).map(str::to_owned) {
                crate::sidebar_actions::open_plugin_agent(self, &host, &row.id);
                return;
            }
            let (workspace, parent) = (self.selected_workspace.clone(), self.active_slot());
            let here = |ws: &Workspace| ws.agents.iter().any(|agent| agent.id == row.id);
            // A subagent of another workspace opens among that workspace's tabs.
            if self.opens_beside(OpenSource::Subagents)
                && !self.pending_archives.contains_key(&row.id)
                && self.selected_workspace().is_some_and(here)
            {
                self.focus_side_pane_for(&WorkspaceTabSlot::Agent(row.id.clone()));
            }
            self.open_listed_agent(&row.id);
            self.remember_parent_tab(&workspace, parent);
        } else if self.tracks.features.timeline {
            let (workspace, parent) = (self.selected_workspace.clone(), self.active_slot());
            let tab = WorkspaceTab::ProviderSubagent {
                parent: self.selected_agent.clone(),
                id: row.id.clone(),
            };
            if self.opens_beside(OpenSource::Subagents) {
                self.focus_side_pane_for(&WorkspaceTabSlot::Other(tab.clone()));
            }
            open_workspace_tab(self, tab);
            self.remember_parent_tab(&workspace, parent);
        }
    }

    /// Opens a child of a provider subagent beside that subagent's own tab.
    pub(crate) fn open_nested_child(&mut self, parent: &str, id: &str) {
        self.open_menu = None;
        let (workspace, opener) = (self.selected_workspace.clone(), self.active_slot());
        let tab = WorkspaceTab::ProviderSubagent {
            parent: parent.into(),
            id: id.into(),
        };
        open_workspace_tab(self, tab);
        self.remember_parent_tab(&workspace, opener);
    }

    /// Opens an agent in whichever workspace lists it.
    pub(crate) fn open_listed_agent(&mut self, id: &str) {
        let workspace = self
            .visible_workspaces()
            .find(|w| w.agents.iter().any(|a| a.id == id))
            .map(|w| w.id.clone());
        if let Some(workspace) = workspace {
            select_agent(self, &workspace, id);
        }
    }

    /// The provider child of a tab, once it is being read.
    pub(crate) fn child_timeline(&self, parent: &str, id: &str) -> Option<&ChildTimeline> {
        self.tracks.children.get(&(parent.into(), id.into()))
    }

    /// The provider child as its parent lists it.
    pub(crate) fn provider_child(&self, parent: &str, id: &str) -> Option<ChildRow> {
        let rows = &self.tracks.parents.get(parent)?.providers;
        let row = rows.iter().find(|row| row.id == id)?;
        Some(provider_row(self.settings.lang(), row))
    }

    /// The parent and id of the provider child that a pane shows.
    fn shown_child(&self, pane: Option<u64>) -> Option<(String, String)> {
        let layout = self.selected_workspace_layout()?;
        let (pane, _) = layout
            .panes()
            .find(|(shown, _)| shown.id == pane.unwrap_or(layout.focused_pane_id))?;
        child_key(pane.selected.as_ref()?)
    }

    /// The provider children whose tabs show.
    pub(crate) fn visible_children(&self) -> impl Iterator<Item = &ChildTimeline> {
        self.viewed_panes()
            .filter_map(|(pane, _)| child_key(pane.selected.as_ref()?))
            .filter_map(|key| self.tracks.children.get(&key))
    }

    /// Reads the children whose tabs came into view and forgets those whose tabs are gone.
    pub(crate) fn sync_children(&mut self) {
        let open: BTreeSet<_> = self
            .workspace_tabs
            .values()
            .flat_map(|layout| layout.panes())
            .flat_map(|(pane, _)| pane.slots.iter().filter_map(child_key))
            .collect();
        self.tracks.children.retain(|key, _| open.contains(key));
        if self.page != Page::Workspace || !self.tracks.features.timeline {
            return;
        }
        let shown: Vec<_> = self
            .viewed_panes()
            .filter_map(|(pane, _)| child_key(pane.selected.as_ref()?))
            .filter(|key| !self.tracks.children.contains_key(key))
            .collect();
        for key in shown {
            let row = self.provider_child(&key.0, &key.1);
            // The selected agent's children are listed anyway.
            if row.is_none() && key.0 != self.selected_agent {
                self.send_track(TrackCommand::List(key.0.clone()));
            }
            let (title, status) = row.map(|row| (row.title, row.status)).unwrap_or_default();
            self.tracks.children.insert(
                key.clone(),
                ChildTimeline {
                    id: key.1.clone(),
                    title,
                    status,
                    ..Default::default()
                },
            );
            self.fetch_child(&key, None);
        }
    }

    fn update_children(&mut self, parent: &str) {
        let rows: Vec<_> = self
            .tracks
            .children
            .keys()
            .filter(|key| key.0 == parent)
            .map(|key| (key.clone(), self.provider_child(&key.0, &key.1)))
            .collect();
        for (key, row) in rows {
            let child = self.tracks.children.get_mut(&key).unwrap();
            match row {
                Some(row) => (child.title, child.status) = (row.title, row.status),
                // Nothing says that it still runs.
                None => child.status = "",
            }
        }
    }

    pub(crate) fn load_older_child(&mut self, parent: &str, id: &str) {
        if let Some(child) = self
            .child_timeline(parent, id)
            .filter(|c| c.has_older && !c.loading)
        {
            let before = child.first.clone();
            self.fetch_child(&(parent.into(), id.into()), before);
        }
    }

    fn fetch_child(&mut self, key: &(String, String), before: Option<AgentTimelineCursor>) {
        let Some(child) = self.tracks.children.get_mut(key) else {
            return;
        };
        child.loading = true;
        child.before = before.clone();
        child.error = None;
        let command = TrackCommand::Timeline {
            parent: key.0.clone(),
            child: key.1.clone(),
            before,
        };
        if !self.send_track(command) {
            self.tracks.children.remove(key);
        }
    }

    fn append_child(
        &mut self,
        key: &(String, String),
        epoch: String,
        seq: u64,
        entry: TimelineEntry,
    ) {
        let Some(stream) = self.tracks.children.get_mut(key) else {
            return;
        };
        if stream.loading && stream.before.is_none() {
            stream.buffered.push((epoch, seq, entry));
            return;
        }
        if stream.epoch.as_ref() == Some(&epoch) && stream.last.is_some_and(|last| seq <= last) {
            return;
        }
        if stream.epoch.as_ref() != Some(&epoch) || stream.last.is_some_and(|last| seq > last + 1) {
            self.fetch_child(key, None);
            return;
        }
        stream.last = Some(seq);
        timeline::apply_live_row(&mut stream.entries, entry);
    }

    fn finish_track(&mut self, command: TrackCommand, error: Option<String>) {
        match command {
            TrackCommand::Stop { parent, item, .. } => {
                let p = self.tracks.parents.entry(parent.clone()).or_default();
                if error.is_some() {
                    p.stops.insert(item, error);
                } else {
                    p.stops.remove(&item);
                    self.send_track(TrackCommand::Background(parent));
                }
            }
            TrackCommand::Detach {
                parent,
                child,
                server_id,
            } => {
                let displayed = crate::state::displayed_host_id(self);
                let key = child_host_key(server_id.as_deref(), &child, &displayed);
                let failed = error.is_some();
                {
                    let p = self.tracks.parents.entry(parent).or_default();
                    if failed {
                        p.detaches.insert(key.clone(), error);
                    } else {
                        p.detaches.remove(&key);
                    }
                }
                if !failed {
                    // The host may not announce a detached agent without a workspace id, so
                    // clear the cached parent link instead of waiting for a directory refresh.
                    // Keep the key hidden too, in case a directory read started before the
                    // detach lands later with the old parent link.
                    if self.child_still_linked(server_id.as_deref(), &child, &displayed) {
                        self.tracks.hidden.insert(key.clone());
                    }
                    let detach_from = |agents: &mut Vec<AgentSession>| {
                        for agent in agents {
                            if agent.id == child {
                                agent.parent_agent_id = None;
                                agent.parent_server_id = None;
                            }
                        }
                    };
                    let host = key.0.as_str();
                    if host == displayed {
                        for workspace in &mut self.workspaces {
                            detach_from(&mut workspace.agents);
                        }
                    } else if let Some(directory) = self.host_directories.get_mut(host) {
                        for workspace in &mut directory.workspaces {
                            detach_from(&mut workspace.agents);
                        }
                    }
                }
            }
            TrackCommand::Background(parent) => {
                self.tracks.parents.entry(parent).or_default().work_error = error
            }
            TrackCommand::List(_) => {}
            TrackCommand::Archive { parent, children } => {
                let entry = self.tracks.parents.entry(parent).or_default();
                let bulk = entry.settle_providers(&children, error.is_some());
                if let Some(error) = error.filter(|_| !bulk) {
                    crate::sidebar_archive::toast(self, error);
                }
            }
            TrackCommand::Timeline {
                parent,
                child,
                before,
            } => {
                if let Some(c) = self
                    .tracks
                    .children
                    .get_mut(&(parent, child))
                    .filter(|c| c.before == before)
                {
                    c.loading = false;
                    c.error = error;
                    c.buffered.clear();
                }
            }
        }
    }

    pub(crate) fn apply_track(&mut self, event: TrackEvent) {
        match event {
            TrackEvent::Features {
                provider,
                background,
                stop,
                detach,
                projected,
                nesting,
                archive,
            } => {
                self.tracks.features = Features {
                    provider,
                    background,
                    detach,
                    stop: background && stop,
                    timeline: provider && projected,
                    nesting: provider && nesting,
                    archive: provider && archive,
                };
                self.refresh_tracks();
            }
            TrackEvent::Providers { parent, rows } => {
                let entry = self.tracks.parents.entry(parent.clone()).or_default();
                entry.replace_providers(rows);
                self.update_children(&parent);
            }
            TrackEvent::Upsert(mut row) => {
                let parent = row.parent_agent_id.clone();
                let entry = self.tracks.parents.entry(parent.clone()).or_default();
                // Only running again brings an archived child back.
                if row.status != ProviderSubagentStatus::Running
                    && let Some(old) = entry.providers.iter().find(|old| old.id == row.id)
                {
                    row.archived_at = row.archived_at.or_else(|| old.archived_at.clone());
                }
                entry.put_provider(row);
                self.update_children(&parent);
            }
            TrackEvent::Archived {
                parent,
                asked,
                archived,
            } => {
                let entry = self.tracks.parents.entry(parent).or_default();
                for done in archived {
                    let mut rows = entry.providers.iter_mut();
                    if let Some(row) = rows.find(|row| row.id == done.subagent_id) {
                        row.archived_at = Some(done.archived_at);
                    }
                }
                entry.settle_providers(&asked, false);
            }
            TrackEvent::Remove { parent, child } => {
                if let Some(p) = self.tracks.parents.get_mut(&parent) {
                    p.providers.retain(|r| r.id != child);
                    p.archiving.remove(&child);
                }
                self.update_children(&parent);
            }
            TrackEvent::Background { parent, mut items } => {
                // Stopping a heartbeat can delete its recurring schedule.
                items.retain(|item| item.kind != "heartbeat");
                let p = self.tracks.parents.entry(parent).or_default();
                p.stops.retain(|id, _| items.iter().any(|i| i.id == *id));
                p.work = Some(items);
                p.work_error = None;
            }
            TrackEvent::Finished { command, error } => self.finish_track(command, error),
            TrackEvent::Live {
                parent,
                child,
                epoch,
                seq,
                entry,
            } => self.append_child(&(parent, child), epoch, seq, *entry),
            TrackEvent::Page {
                parent,
                child,
                descriptor,
                before,
                epoch,
                first,
                last,
                has_older,
                reset,
                entries,
            } => {
                if let Some(row) = descriptor {
                    let entry = self.tracks.parents.entry(parent.clone()).or_default();
                    entry.merge_provider(*row);
                    self.update_children(&parent);
                }
                let key = (parent, child);
                let Some(c) = self
                    .tracks
                    .children
                    .get_mut(&key)
                    .filter(|c| c.before == before && c.loading)
                else {
                    return;
                };
                if before.is_some() {
                    if reset || c.epoch.as_ref() != Some(&epoch) {
                        self.fetch_child(&key, None);
                        return;
                    }
                } else {
                    c.entries.clear();
                    c.last = last.map(|cursor| cursor.seq);
                    c.epoch = Some(epoch);
                }
                timeline::merge_history(&mut c.entries, entries);
                c.loading = false;
                c.has_older = has_older && first.is_some();
                c.first = first;
                for (epoch, seq, entry) in std::mem::take(&mut c.buffered) {
                    self.append_child(&key, epoch, seq, entry);
                }
            }
        }
        self.reconcile_track_menu();
    }
}
