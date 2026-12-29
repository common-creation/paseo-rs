//! Workspace layouts as plugins read and arrange them (upstream `plugins/workspace-layout`).
//!
//! A runtime asks from its own thread and waits for the UI, which answers [`PluginLayoutCall`]s
//! and keeps what the plugin reads in its [`LayoutMirror`].
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use paseo_plugin_ui::{
    LayoutCommand, LayoutError, LayoutExplorer, LayoutIntent, LayoutPane, LayoutPlacement,
    LayoutSide, LayoutState, LayoutTab, LayoutTabLocation,
};
use serde_json::{Value, json};

use super::*;
use crate::explorer::ExplorerTab;
use crate::i18n::tr_en;

/// The id that the Explorer has as a pane.
const EXPLORER: &str = "explorer";

type Arranged = Result<Option<LayoutTabLocation>, LayoutError>;

/// The workspaces that a plugin read, as it reads them again. Nothing for one that the window
/// does not know on the plugin's host.
#[derive(Default)]
pub struct LayoutMirror(Mutex<BTreeMap<String, Option<Arc<LayoutState>>>>);

impl LayoutMirror {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Option<Arc<LayoutState>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Nothing at all until the UI was asked for the workspace.
    pub(crate) fn get(&self, workspace: &str) -> Option<Option<Arc<LayoutState>>> {
        self.lock().get(workspace).cloned()
    }
}

/// What a plugin asks about a workspace.
#[derive(Clone)]
pub struct PluginLayoutCall {
    pub plugin_id: String,
    pub workspace: String,
    /// Nothing to only read it.
    pub command: Option<LayoutCommand>,
    pub mirror: Arc<LayoutMirror>,
    pub reply: SyncSender<Arranged>,
}

impl PartialEq for PluginLayoutCall {
    fn eq(&self, other: &Self) -> bool {
        self.plugin_id == other.plugin_id
            && self.workspace == other.workspace
            && self.command == other.command
    }
}

impl std::fmt::Debug for PluginLayoutCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginLayoutCall")
            .field("plugin_id", &self.plugin_id)
            .field("workspace", &self.workspace)
            .finish_non_exhaustive()
    }
}

/// The plugins that read a layout, under the ids they have in the window.
#[derive(Default)]
pub(crate) struct LayoutReaders {
    mirrors: Vec<(String, Weak<LayoutMirror>)>,
    revision: u64,
    changed: bool,
}

/// Where a panel can be.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Places {
    main: bool,
    explorer: bool,
}

impl Places {
    const BOTH: Self = Self {
        main: true,
        explorer: true,
    };
    const MAIN: Self = Self {
        main: true,
        explorer: false,
    };
    const EXPLORER: Self = Self {
        main: false,
        explorer: true,
    };

    fn named(locations: &[String]) -> Self {
        let at = |place: &str| locations.iter().any(|location| location == place);
        Self {
            main: at("workspace"),
            explorer: at("explorer"),
        }
    }

    fn names(self) -> Vec<String> {
        let places = [(self.main, "workspace"), (self.explorer, "explorer")];
        let places = places.into_iter().filter(|(can, _)| *can);
        places.map(|(_, name)| name.to_owned()).collect()
    }
}

/// A placement that the panel and the layout allow.
enum Destination {
    Explorer,
    Focused,
    Pane(u64),
    Beside,
    Split(u64, PaneDirection, f64),
}

/// What an open command asks for.
struct Wanted {
    tab: ExplorerTab,
    places: Places,
    /// Of a plugin's panel.
    params: PanelParams,
    /// Of a file.
    lines: Option<(u64, u64)>,
    /// What the files are to show.
    reveal: Option<String>,
}

/// The id of a tab, the same wherever in its workspace it is, and whichever agent the panel of an
/// identity is about.
pub(crate) fn tab_id(tab: &ExplorerTab) -> String {
    match tab {
        ExplorerTab::Plugin {
            plugin_id,
            panel_id,
            instance,
            ..
        } if instance.key.is_some() => {
            format!(
                "tab-plugin-{plugin_id}:{panel_id}{}",
                instance_key(instance)
            )
        }
        ExplorerTab::Files => "files".into(),
        ExplorerTab::Changes => "changes".into(),
        ExplorerTab::Launcher => "launcher".into(),
        tab => match tab.slot() {
            Some(WorkspaceTabSlot::Other(tab)) => tab.key(),
            Some(WorkspaceTabSlot::Agent(id) | WorkspaceTabSlot::PendingAgent(id)) => {
                format!("tab-{id}")
            }
            None => String::new(),
        },
    }
}

fn pane_name(pane: u64) -> String {
    if pane == EXPLORER_PANE {
        EXPLORER.into()
    } else {
        pane.to_string()
    }
}

fn rejected<T>(message: String) -> Result<T, LayoutError> {
    Err(LayoutError::Rejected(message))
}

/// The panel that shows a built-in tab, and its params (upstream `panelPublicReference`).
fn describe(state: &State, workspace: &str, tab: &ExplorerTab) -> (String, PanelParams) {
    let paseo = |panel: &str, params: Value| {
        let params = serde_json::from_value(params).unwrap_or_default();
        (format!("paseo/{panel}"), params)
    };
    let tab = match tab {
        ExplorerTab::Files => return paseo("files", json!({})),
        ExplorerTab::Changes => return paseo("changes", json!({})),
        ExplorerTab::Launcher => return paseo("new_tab", json!({})),
        tab => tab.slot(),
    };
    let tab = match tab {
        Some(WorkspaceTabSlot::Agent(id) | WorkspaceTabSlot::PendingAgent(id)) => {
            return paseo("agent", json!({ "agentId": id }));
        }
        Some(WorkspaceTabSlot::Other(tab)) => tab,
        None => return paseo("new_tab", json!({})),
    };
    let file = tab.file_id();
    match tab.content().clone() {
        WorkspaceTab::ArchivedAgent { agent_id } => paseo("agent", json!({ "agentId": agent_id })),
        WorkspaceTab::NewAgent { .. } => paseo("draft", json!({})),
        WorkspaceTab::NewWorkspace { .. } => paseo("new_tab", json!({})),
        WorkspaceTab::WorkingDiff => paseo("diff", json!({})),
        WorkspaceTab::CommitDiff { sha } => paseo("commit-diff", json!({ "sha": sha })),
        WorkspaceTab::PullRequest => paseo("pull-request", json!({})),
        WorkspaceTab::Setup => paseo("setup", json!({})),
        WorkspaceTab::Browser { browser_id } => {
            paseo("browser", json!({ "browserId": browser_id }))
        }
        WorkspaceTab::Terminal { terminal_id } => {
            paseo("terminal", json!({ "terminalId": terminal_id }))
        }
        WorkspaceTab::ProviderSubagent { parent, id } => paseo(
            "subagent",
            json!({ "parentAgentId": parent, "subagentId": id }),
        ),
        WorkspaceTab::File { path } => {
            let file = file.and_then(|file| state.files.get(&(workspace.to_owned(), file)));
            let mut params = json!({ "path": path });
            if let Some((start, end)) = file.and_then(|file| file.opened_lines) {
                params["lineStart"] = json!(start);
                if end != start {
                    params["lineEnd"] = json!(end);
                }
            }
            paseo("file", params)
        }
        WorkspaceTab::PluginPanel {
            plugin_id,
            panel_id,
            agent_id,
            instance,
        } => {
            let name = format!("{}/{panel_id}", split_host_plugin(&plugin_id).0);
            let target = PluginPanelTarget {
                panel_id,
                agent_id: agent_id.clone(),
                instance,
            };
            let key = (workspace.to_owned(), plugin_id, target);
            let opening = state.panel_openings.get(&key);
            let mut params = opening
                .map(|opening| opening.params.clone())
                .unwrap_or_default();
            if let Some(agent) = agent_id {
                params.insert("agentId".into(), json!(agent));
            }
            (name, params)
        }
        WorkspaceTab::Another { .. } => unreachable!("a tab's content is not another tab"),
    }
}

/// What the tab shows, as the first tab of that has it.
fn content(tab: &ExplorerTab) -> ExplorerTab {
    match tab {
        ExplorerTab::Slot(WorkspaceTabSlot::Other(tab)) => {
            ExplorerTab::of(&WorkspaceTabSlot::Other(tab.content().clone()))
        }
        tab => tab.clone(),
    }
}

/// What a built-in panel shows for `params`. Nothing when it does not accept them.
fn builtin(state: &State, workspace: &str, panel: &str, mut params: PanelParams) -> Option<Wanted> {
    let text = |params: &mut PanelParams, name: &str| match params.remove(name)? {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        _ => None,
    };
    let other = |tab| ExplorerTab::Slot(WorkspaceTabSlot::Other(tab));
    let mut lines = None;
    let mut reveal = None;
    let mut places = Places::BOTH;
    let tab = match panel {
        "agent" => {
            let id = text(&mut params, "agentId")?;
            let mut here = state.workspaces.iter().filter(|ws| ws.id == workspace);
            let listed = here.any(|ws| ws.agents.iter().any(|agent| agent.id == id))
                && !state.pending_archives.contains_key(&id);
            ExplorerTab::Slot(if listed {
                WorkspaceTabSlot::Agent(id)
            } else {
                WorkspaceTabSlot::PendingAgent(id)
            })
        }
        "subagent" => other(WorkspaceTab::ProviderSubagent {
            parent: text(&mut params, "parentAgentId")?,
            id: text(&mut params, "subagentId")?,
        }),
        "terminal" => other(WorkspaceTab::Terminal {
            terminal_id: text(&mut params, "terminalId")?,
        }),
        "browser" => {
            places = Places::MAIN;
            other(WorkspaceTab::Browser {
                browser_id: text(&mut params, "browserId")?,
            })
        }
        "changes" => {
            places = Places::EXPLORER;
            ExplorerTab::Changes
        }
        "files" => {
            places = Places::EXPLORER;
            if params.contains_key("reveal") {
                let path = text(&mut params, "reveal")?.replace('\\', "/");
                let drive = path.as_bytes().get(1) == Some(&b':');
                if drive || path.starts_with('/') || path.split('/').any(|part| part == "..") {
                    return None;
                }
                reveal = Some(path);
            }
            ExplorerTab::Files
        }
        "pull-request" => ExplorerTab::PullRequest,
        "diff" => other(WorkspaceTab::WorkingDiff),
        "commit-diff" => other(WorkspaceTab::CommitDiff {
            sha: text(&mut params, "sha")?,
        }),
        "file" => {
            let path = text(&mut params, "path")?.replace('\\', "/");
            let mut line = |name: &str| match params.remove(name) {
                None => Some(None),
                Some(line) => {
                    let line = line
                        .as_f64()
                        .filter(|line| line.fract() == 0. && *line > 0.)?;
                    Some(Some(line as u64))
                }
            };
            lines = match (line("lineStart")?, line("lineEnd")?) {
                (None, None) => None,
                (Some(start), end) if end.unwrap_or(start) >= start => {
                    Some((start, end.unwrap_or(start)))
                }
                _ => return None,
            };
            other(WorkspaceTab::File { path })
        }
        _ => return None,
    };
    params.is_empty().then_some(Wanted {
        tab,
        places,
        params: PanelParams::new(),
        lines,
        reveal,
    })
}

const BUILTIN: [&str; 10] = [
    "agent",
    "subagent",
    "terminal",
    "browser",
    "changes",
    "files",
    "pull-request",
    "diff",
    "commit-diff",
    "file",
];

/// Whether both tabs are about the same thing (upstream `panelResourceKey`).
fn same_resource(open: &ExplorerTab, wanted: &ExplorerTab) -> bool {
    let agent = |tab: &ExplorerTab| match tab {
        ExplorerTab::Slot(WorkspaceTabSlot::Other(WorkspaceTab::ArchivedAgent { agent_id })) => {
            Some(agent_id.clone())
        }
        ExplorerTab::Slot(slot) => slot.agent_id().map(str::to_owned),
        _ => None,
    };
    match (open, wanted) {
        (
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            },
            ExplorerTab::Plugin {
                plugin_id: plugin,
                panel_id: panel,
                agent_id: agent,
                instance: wanted,
            },
        ) => {
            plugin_id == plugin
                && panel_id == panel
                && instance.key == wanted.key
                // The identity of a panel that has one says it all.
                && (instance.key.is_some() || agent_id == agent)
        }
        _ => match agent(wanted) {
            Some(id) => agent(open).as_ref() == Some(&id),
            None => tab_id(&content(open)) == tab_id(wanted),
        },
    }
}

impl State {
    /// The tabs of a workspace and their panes. One of the Explorer that is also beside it shows
    /// there only.
    pub(crate) fn layout_tabs(&self, workspace: &str) -> Vec<(u64, ExplorerTab)> {
        let mut tabs = Vec::new();
        if let Some(layout) = self.workspace_tabs.get(workspace) {
            for pane in layout.root.leaves() {
                let slots = pane.slots.iter().map(ExplorerTab::of);
                tabs.extend(slots.map(|tab| (pane.id, tab)));
            }
        }
        for tab in self.explorer_order(workspace) {
            if tab != ExplorerTab::Launcher && !tabs.iter().any(|(_, open)| *open == tab) {
                tabs.push((EXPLORER_PANE, tab));
            }
        }
        tabs
    }

    fn find_layout_tab(&self, workspace: &str, id: &str) -> Option<(u64, ExplorerTab)> {
        let mut tabs = self.layout_tabs(workspace).into_iter();
        tabs.find(|(_, tab)| tab_id(tab) == id)
    }

    /// Where the panel of an open tab can be.
    fn tab_places(&self, tab: &ExplorerTab) -> Places {
        match &content(tab) {
            ExplorerTab::Files | ExplorerTab::Changes => Places::EXPLORER,
            ExplorerTab::Slot(WorkspaceTabSlot::Other(
                WorkspaceTab::Browser { .. }
                | WorkspaceTab::Setup
                | WorkspaceTab::NewWorkspace { .. },
            )) => Places::MAIN,
            // One whose plugin is gone tells nothing, and can be anywhere.
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                ..
            } => self
                .plugin_runtime_snapshots
                .iter()
                .filter(|plugin| plugin.plugin_id == *plugin_id)
                .flat_map(|plugin| &plugin.panels)
                .find(|panel| {
                    panel.panel_id == *panel_id
                        && matches!(&*panel.location, "workspace" | "explorer")
                })
                .map_or(Places::BOTH, |panel| Places::named(&panel.locations)),
            _ => Places::BOTH,
        }
    }

    /// What a tab is called, and whether it has unsaved changes.
    fn layout_title(&self, workspace: &str, tab: &ExplorerTab) -> (String, bool) {
        let lang = self.settings.lang();
        let name = |text| (tr(lang, text).to_owned(), false);
        let slot = match tab {
            ExplorerTab::Files => return name("ファイル"),
            ExplorerTab::Changes => return name("変更"),
            tab => tab.slot(),
        };
        let ws = self.workspaces.iter().find(|ws| ws.id == workspace);
        let tab = match slot {
            Some(WorkspaceTabSlot::Agent(id)) => {
                let mut agents = ws.into_iter().flat_map(|ws| &ws.agents);
                let agent = agents.find(|agent| agent.id == id);
                let title = agent.map(|agent| agent.title.clone()).unwrap_or_default();
                return (title, false);
            }
            Some(WorkspaceTabSlot::PendingAgent(_)) | None => return name("エージェントを作成中"),
            Some(WorkspaceTabSlot::Other(tab)) => tab,
        };
        match tab.content() {
            WorkspaceTab::Another { .. } => unreachable!("a tab's content is not another tab"),
            WorkspaceTab::NewAgent { .. } => name("新しいエージェント"),
            WorkspaceTab::NewWorkspace { .. } => name("新しいワークスペース"),
            WorkspaceTab::WorkingDiff => name("変更"),
            WorkspaceTab::CommitDiff { sha } => (sha.chars().take(7).collect(), false),
            WorkspaceTab::Setup => name("セットアップ"),
            WorkspaceTab::PullRequest => {
                let pull_request = ws.and_then(|ws| ws.pull_request.as_ref());
                let number = pull_request.and_then(|pull_request| pull_request.number);
                match number {
                    Some(number) => (number.to_string(), false),
                    None => name("プルリクエストの詳細"),
                }
            }
            WorkspaceTab::ArchivedAgent { agent_id } => {
                let archived = self.history_controls.archived_tabs.get(agent_id);
                let title = archived.map(|archived| archived.session.title.clone());
                (title.unwrap_or_default(), false)
            }
            WorkspaceTab::ProviderSubagent { parent, id } => {
                match self.provider_child(parent, id) {
                    Some(row) => (row.title, false),
                    None => name("サブエージェント"),
                }
            }
            WorkspaceTab::Browser { browser_id } => match self.browsers.get(browser_id) {
                Some(browser) => (browser.title(), false),
                None => name("ブラウザ"),
            },
            WorkspaceTab::Terminal { terminal_id } => {
                let title = self.terminals.title(terminal_id);
                let unnamed = || tr_en(lang, "ターミナル", "Terminal").to_owned();
                (title.unwrap_or_else(unnamed), false)
            }
            WorkspaceTab::File { path } => {
                let id = crate::state::file_tab::file_id(path, tab.copy());
                let file = self.files.get(&(workspace.to_owned(), id));
                let title = file.and_then(|file| file.panel.title());
                let title = title.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path));
                (title.to_owned(), file.is_some_and(|file| file.unsaved()))
            }
            WorkspaceTab::PluginPanel {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            } => {
                let agent = agent_id.as_deref();
                let mut places = ["workspace", "explorer"].into_iter();
                let mounted = places
                    .find_map(|at| self.plugin_panel(plugin_id, panel_id, agent, instance, at))
                    .filter(|_| workspace == self.selected_workspace);
                let panel = mounted.or_else(|| {
                    let registered = self.registered_panel(plugin_id, panel_id);
                    registered.filter(|_| agent.is_none())
                });
                match panel {
                    Some(panel) => (panel.title.clone(), panel.modified && mounted.is_some()),
                    None => {
                        let plugin = crate::command_center::plugin_name(self, plugin_id);
                        (plugin.to_owned(), false)
                    }
                }
            }
        }
    }

    /// A workspace's layout, unless the window does not have the workspace.
    fn read_layout(&self, workspace: &str) -> Option<LayoutState> {
        if !self.workspaces.iter().any(|ws| ws.id == workspace) {
            return None;
        }
        let shown = workspace == self.selected_workspace;
        let tabs = self.layout_tabs(workspace);
        let of_pane = |pane: u64, active: Option<ExplorerTab>| {
            let own = tabs.iter().filter(|(owner, _)| *owner == pane);
            let own: Vec<_> = own.map(|(_, tab)| tab).collect();
            let active = active.as_ref().filter(|tab| own.contains(tab));
            LayoutPane {
                id: pane_name(pane),
                kind: match pane {
                    EXPLORER_PANE => "explorer",
                    _ => "main",
                },
                active_tab_id: active.or(own.first().copied()).map(tab_id),
                tab_ids: own.into_iter().map(tab_id).collect(),
            }
        };
        let empty = WorkspaceLayout::default();
        let layout = self.workspace_tabs.get(workspace).unwrap_or(&empty);
        // The app has the keys in the Explorer too, which plugins know nothing of.
        let focused = layout.main_pane_id();
        let mut panes: Vec<_> = layout
            .root
            .leaves()
            .map(|pane| {
                let current = (shown && pane.id == layout.focused_pane_id)
                    .then(|| self.active_slot())
                    .flatten()
                    .filter(|slot| pane.slots.contains(slot));
                let selected = current.as_ref().or(pane.selected.as_ref());
                of_pane(pane.id, selected.map(ExplorerTab::of))
            })
            .collect();
        let focused_tab_id = panes
            .iter()
            .find(|pane| pane.id == pane_name(focused))
            .and_then(|pane| pane.active_tab_id.clone());
        let explorer = self.explorer_open_in(workspace);
        if explorer {
            panes.push(of_pane(EXPLORER_PANE, self.explorer_selected(workspace)));
        }
        let describe_tab = |(pane, tab): &(u64, ExplorerTab)| {
            let (panel_id, params) = describe(self, workspace, tab);
            let (title, modified) = self.layout_title(workspace, tab);
            LayoutTab {
                id: tab_id(tab),
                pane_id: pane_name(*pane),
                panel_id,
                params,
                locations: self.tab_places(tab).names(),
                title,
                modified,
            }
        };
        Some(LayoutState {
            revision: 0,
            tabs: tabs.iter().map(describe_tab).collect(),
            panes,
            focused_pane_id: Some(pane_name(focused)),
            focused_tab_id,
            explorer: LayoutExplorer { visible: explorer },
        })
    }

    /// Gives a plugin's mirror what it reads now.
    fn refresh_mirror(&mut self, plugin_id: &str, mirror: &LayoutMirror) {
        let known = self.plugin_on_display(plugin_id) && self.plugin_allowed(plugin_id);
        let read: Vec<_> = mirror.lock().keys().cloned().collect();
        for workspace in read {
            let next = known.then(|| self.read_layout(&workspace)).flatten();
            let mut mirrored = mirror.lock();
            let last = mirrored.get(&workspace).cloned().flatten();
            let same = match (&last, &next) {
                (Some(last), Some(next)) => {
                    last.panes == next.panes
                        && last.tabs == next.tabs
                        && last.focused_pane_id == next.focused_pane_id
                        && last.focused_tab_id == next.focused_tab_id
                        && last.explorer == next.explorer
                }
                (None, None) => true,
                _ => false,
            };
            if same {
                continue;
            }
            self.layout_readers.changed = true;
            let next = next.map(|mut next| {
                self.layout_readers.revision += 1;
                next.revision = self.layout_readers.revision;
                Arc::new(next)
            });
            mirrored.insert(workspace, next);
        }
    }

    /// Tells the plugins that read a layout what changed.
    pub(crate) fn publish_layouts(&mut self) {
        let mut mirrors = std::mem::take(&mut self.layout_readers.mirrors);
        mirrors.retain(|(plugin, mirror)| {
            let mirror = mirror.upgrade();
            if let Some(mirror) = &mirror {
                self.refresh_mirror(plugin, mirror);
            }
            mirror.is_some()
        });
        self.layout_readers.mirrors = mirrors;
        if std::mem::take(&mut self.layout_readers.changed)
            && let Some(commands) = &self.bridge_commands
        {
            let _ = commands.send(BridgeCommand::PluginLayoutsChanged);
        }
    }

    /// Answers a plugin, whose mirror has the outcome by then.
    pub(crate) fn answer_plugin_layout(&mut self, call: PluginLayoutCall) {
        let PluginLayoutCall {
            plugin_id,
            workspace,
            command,
            mirror,
            reply,
        } = call;
        let known = self.plugin_on_display(&plugin_id)
            && self.plugin_allowed(&plugin_id)
            && self.workspaces.iter().any(|ws| ws.id == workspace);
        let done = match command {
            _ if !known => Err(LayoutError::Unavailable),
            Some(command) => self.arrange_workspace(&workspace, &plugin_id, command),
            None => Ok(None),
        };
        mirror.lock().entry(workspace).or_default();
        self.refresh_mirror(&plugin_id, &mirror);
        let mirror = Arc::downgrade(&mirror);
        let readers = &mut self.layout_readers.mirrors;
        if !readers.iter().any(|(_, known)| known.ptr_eq(&mirror)) {
            readers.push((plugin_id, mirror));
        }
        let _ = reply.try_send(done);
    }

    /// Does what a plugin asks. `caller` is its id in the window.
    pub(crate) fn arrange_workspace(
        &mut self,
        workspace: &str,
        caller: &str,
        command: LayoutCommand,
    ) -> Arranged {
        let shown = workspace == self.selected_workspace;
        if shown {
            self.remember_workspace_tab();
        }
        self.workspace_tabs.entry(workspace.to_owned()).or_default();
        match command {
            LayoutCommand::Open {
                panel_id,
                launch,
                intent,
                placement,
                locations,
            } => {
                let wanted = self.wanted_panel(workspace, caller, &panel_id, launch, locations)?;
                let id = self.open_layout_tab(workspace, &panel_id, wanted, intent, &placement)?;
                return Ok(self.locate_layout_tab(workspace, &id));
            }
            LayoutCommand::Focus { tab_id } => {
                if let Some((pane, tab)) = self.find_layout_tab(workspace, &tab_id) {
                    self.reveal_layout_tab(workspace, pane, &tab);
                    self.settle_layout(workspace);
                }
            }
            LayoutCommand::Close { tab_id } => {
                if let Some((pane, tab)) = self.find_layout_tab(workspace, &tab_id) {
                    self.close_layout_tab(workspace, pane, tab);
                }
            }
            LayoutCommand::Move {
                tab_id,
                placement,
                locations,
            } => {
                let locations = locations.as_deref();
                self.move_layout_tab(workspace, &tab_id, &placement, locations)?;
                return Ok(self.locate_layout_tab(workspace, &tab_id));
            }
            LayoutCommand::ClosePane { pane_id } => self.close_layout_pane(workspace, &pane_id),
            LayoutCommand::ToggleExplorer => self.toggle_explorer_of(workspace),
            LayoutCommand::ShowExplorer | LayoutCommand::HideExplorer => {
                let show = matches!(command, LayoutCommand::ShowExplorer);
                if self.explorer_open_in(workspace) != show {
                    self.toggle_explorer_of(workspace);
                }
            }
        }
        Ok(None)
    }

    fn locate_layout_tab(&self, workspace: &str, id: &str) -> Option<LayoutTabLocation> {
        let (pane, _) = self.find_layout_tab(workspace, id)?;
        Some(LayoutTabLocation {
            tab_id: id.to_owned(),
            pane_id: pane_name(pane),
        })
    }

    fn wanted_panel(
        &self,
        workspace: &str,
        caller: &str,
        panel_id: &str,
        launch: PanelLaunch,
        locations: Option<Vec<String>>,
    ) -> Result<Wanted, LayoutError> {
        let unknown = || LayoutError::Rejected(format!("Panel \"{panel_id}\" is not registered"));
        let refused =
            || LayoutError::Rejected(format!("Panel \"{panel_id}\" does not accept these params"));
        let (plugin, panel) = panel_id.split_once('/').ok_or_else(unknown)?;
        if plugin == "paseo" {
            if !BUILTIN.contains(&panel) {
                return Err(unknown());
            }
            return builtin(self, workspace, panel, launch.params).ok_or_else(refused);
        }
        let (own, host) = split_host_plugin(caller);
        let plugin_id = host.map_or_else(|| plugin.to_owned(), |host| host_plugin_id(host, plugin));
        let (launch, places) = match locations {
            // The panel's own runtime has checked them.
            Some(locations)
                if plugin == own || self.registered_panel(&plugin_id, panel).is_some() =>
            {
                (launch, Places::named(&locations))
            }
            _ => return Err(unknown()),
        };
        Ok(Wanted {
            tab: ExplorerTab::Plugin {
                plugin_id,
                panel_id: panel.to_owned(),
                agent_id: launch.agent_id,
                instance: PanelInstance {
                    key: launch.key,
                    copy: 0,
                },
            },
            places,
            params: launch.params,
            lines: None,
            reveal: None,
        })
    }

    /// Upstream `resolveDestination`.
    fn layout_destination(
        &self,
        workspace: &str,
        panel_id: &str,
        places: Places,
        placement: &LayoutPlacement,
    ) -> Result<Destination, LayoutError> {
        let explorer = match placement {
            LayoutPlacement::Explorer => true,
            LayoutPlacement::Pane { pane_id } => pane_id == EXPLORER,
            LayoutPlacement::Focused => !places.main,
            _ => false,
        };
        if explorer {
            if !places.explorer {
                return rejected(format!("Panel \"{panel_id}\" does not allow the Explorer"));
            }
            return Ok(Destination::Explorer);
        }
        if !places.main {
            return rejected(format!("Panel \"{panel_id}\" does not allow a main pane"));
        }
        // A narrow window shows one pane.
        let split =
            matches!(placement, LayoutPlacement::Split { pane_id, .. } if pane_id != EXPLORER);
        let beside = matches!(
            placement,
            LayoutPlacement::Beside | LayoutPlacement::Pane { .. }
        );
        if (split || beside) && self.narrow_window.get() == Some(true) {
            return Ok(Destination::Focused);
        }
        let pane = |id: &str| {
            let layout = self.workspace_tabs.get(workspace);
            id.parse::<u64>()
                .ok()
                .filter(|pane| layout.is_some_and(|layout| layout.root.pane(*pane).is_some()))
                .ok_or_else(|| LayoutError::Rejected(format!("Pane \"{id}\" does not exist")))
        };
        Ok(match placement {
            LayoutPlacement::Focused | LayoutPlacement::Explorer => Destination::Focused,
            LayoutPlacement::Beside => Destination::Beside,
            LayoutPlacement::Pane { pane_id } => Destination::Pane(pane(pane_id)?),
            LayoutPlacement::Split { pane_id, .. } if pane_id == EXPLORER => {
                return rejected("The Explorer cannot be split".into());
            }
            LayoutPlacement::Split {
                pane_id,
                side,
                size,
            } => {
                let side = match side {
                    LayoutSide::Left => PaneDirection::Left,
                    LayoutSide::Right => PaneDirection::Right,
                    LayoutSide::Top => PaneDirection::Up,
                    LayoutSide::Bottom => PaneDirection::Down,
                };
                let share = size.filter(|size| size.is_finite()).unwrap_or(0.5);
                Destination::Split(pane(pane_id)?, side, share.clamp(0.1, 0.9))
            }
        })
    }

    /// The pane of a destination, which is made when it is a new one.
    fn layout_pane(&mut self, workspace: &str, to: &Destination) -> Result<u64, LayoutError> {
        let main = self.workspace_tabs[workspace].main_pane_id();
        Ok(match to {
            Destination::Explorer => EXPLORER_PANE,
            Destination::Focused => main,
            Destination::Pane(pane) => *pane,
            Destination::Beside => self.ensure_side_pane_of(workspace).unwrap_or(main),
            Destination::Split(pane, side, share) => {
                if workspace == self.selected_workspace {
                    self.keep_implicit_composer();
                }
                match self.split_beside(workspace, *pane, *side, *share) {
                    Some(new) => new,
                    None => {
                        return rejected(format!("Pane \"{pane}\" cannot be split any further"));
                    }
                }
            }
        })
    }

    /// Gives the open tab of a panel's identity to the agent that the panel now opens for.
    pub(crate) fn adopt_panel_tab(
        &mut self,
        workspace: &str,
        plugin_id: &str,
        target: &mut PluginPanelTarget,
    ) {
        let mut tab = ExplorerTab::Plugin {
            plugin_id: plugin_id.to_owned(),
            panel_id: target.panel_id.clone(),
            agent_id: target.agent_id.clone(),
            instance: target.instance.clone(),
        };
        let open = self.layout_tabs(workspace);
        if open.iter().any(|(_, open)| *open == tab) {
            return;
        }
        let Some((pane, known)) = open.iter().find(|(_, open)| same_resource(open, &tab)) else {
            return;
        };
        if let (
            ExplorerTab::Plugin {
                instance: known, ..
            },
            ExplorerTab::Plugin { instance, .. },
        ) = (known, &mut tab)
        {
            instance.copy = known.copy;
            target.instance.copy = known.copy;
        }
        if *known != tab {
            self.replace_layout_tab(workspace, *pane, known, &tab);
        }
    }

    /// Upstream `openTab`. Returns the tab's id.
    fn open_layout_tab(
        &mut self,
        workspace: &str,
        panel_id: &str,
        wanted: Wanted,
        intent: LayoutIntent,
        placement: &LayoutPlacement,
    ) -> Result<String, LayoutError> {
        let Wanted {
            mut tab,
            places,
            params,
            lines,
            reveal,
        } = wanted;
        let to = self.layout_destination(workspace, panel_id, places, placement)?;
        let shown = workspace == self.selected_workspace;
        let front = intent != LayoutIntent::Background;
        let parent = self.active_slot().filter(|_| shown && front);
        let open = self.layout_tabs(workspace);
        // The others have one tab for each thing they show.
        let copied = match &tab {
            ExplorerTab::Plugin { .. } => true,
            tab => matches!(tab.slot(), Some(WorkspaceTabSlot::Other(tab)) if tab.has_copies()),
        };
        let another = intent == LayoutIntent::New && copied;
        let existing = open
            .iter()
            .find(|(_, open)| !another && same_resource(open, &tab));
        let mut placeholder = None;
        let pane = match existing {
            Some((pane, open)) => {
                if let (
                    ExplorerTab::Plugin {
                        instance: known, ..
                    },
                    ExplorerTab::Plugin { instance, .. },
                ) = (open, &mut tab)
                {
                    instance.copy = known.copy;
                    if *open != tab {
                        // The same panel, now of another agent.
                        self.replace_layout_tab(workspace, *pane, open, &tab);
                    }
                } else {
                    tab = open.clone();
                }
                *pane
            }
            None => {
                // An identity of a plugin's panel may be open for another agent already.
                let first = tab.slot().filter(|_| copied);
                let mut copy = 0;
                while copied && open.iter().any(|(_, open)| tab_id(open) == tab_id(&tab)) {
                    copy += 1;
                    if let ExplorerTab::Plugin { instance, .. } = &mut tab {
                        instance.copy += 1;
                    } else if let Some(WorkspaceTabSlot::Other(first)) = &first {
                        let another = first.clone().with_copy(copy);
                        tab = ExplorerTab::Slot(WorkspaceTabSlot::Other(another));
                    }
                }
                let pane = self.layout_pane(workspace, &to)?;
                if pane != EXPLORER_PANE {
                    placeholder = self.take_placeholder(workspace, pane);
                }
                if let Some(WorkspaceTabSlot::Other(tab)) = tab.slot() {
                    self.reset_diff_view(workspace, &tab);
                }
                self.add_layout_tab(workspace, pane, &tab);
                pane
            }
        };
        match &tab {
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            } => {
                let target = PluginPanelTarget {
                    panel_id: panel_id.clone(),
                    agent_id: agent_id.clone(),
                    instance: instance.clone(),
                };
                self.note_panel_opening(workspace, plugin_id, target, params);
            }
            ExplorerTab::Slot(slot) => match slot {
                WorkspaceTabSlot::Agent(id) => {
                    self.closed_child_tabs.remove(id);
                }
                WorkspaceTabSlot::Other(WorkspaceTab::Browser { browser_id })
                    if !self.browsers.contains_key(browser_id) =>
                {
                    let host = self.workspace_host(workspace);
                    let host = self.resolve_browser_host(&host);
                    let _ = self.ensure_browser_proxy_for_host(&host);
                    let browser = crate::browser::BrowserState::new(workspace, &host, None);
                    self.browsers.insert(browser_id.clone(), browser);
                }
                WorkspaceTabSlot::Other(tab) => {
                    if let Some(file) = tab.file_id() {
                        self.place_file_tab(workspace, &file, lines);
                    }
                }
                WorkspaceTabSlot::PendingAgent(_) => {}
            },
            _ => {}
        }
        if front {
            self.reveal_layout_tab(workspace, pane, &tab);
        }
        self.settle_layout(workspace);
        if let Some(draft) = placeholder {
            self.forget_placeholder(&draft);
        }
        if pane != EXPLORER_PANE {
            self.remember_parent_tab(workspace, parent);
        }
        if let Some(path) = reveal {
            if shown {
                self.reveal_explorer_entry(&path, false);
            } else {
                self.seek_explorer_entry(workspace, &path);
            }
        }
        Ok(tab_id(&tab))
    }

    /// Adds a tab without showing it, unless its pane has no other.
    fn add_layout_tab(&mut self, workspace: &str, pane: u64, tab: &ExplorerTab) {
        if pane == EXPLORER_PANE {
            let selected = self.explorer_selected(workspace);
            self.place_explorer_tab(workspace, tab, None);
            if selected.is_none() {
                self.show_in_explorer(workspace, tab.clone());
            }
            return;
        }
        let layout = self.workspace_tabs.get_mut(workspace);
        if let Some(pane) = layout.and_then(|layout| layout.pane_mut(pane))
            && let Some(slot) = tab.slot()
        {
            pane.slots.push(slot);
            pane.repair_selection();
        }
        self.layout.dirty = true;
    }

    /// Puts a tab in the place of another one, which keeps its id and what it saved.
    fn replace_layout_tab(
        &mut self,
        workspace: &str,
        pane: u64,
        old: &ExplorerTab,
        new: &ExplorerTab,
    ) {
        let opening = |tab: &ExplorerTab| match tab {
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            } => {
                let target = PluginPanelTarget {
                    panel_id: panel_id.clone(),
                    agent_id: agent_id.clone(),
                    instance: instance.clone(),
                };
                Some((workspace.to_owned(), plugin_id.clone(), target))
            }
            _ => None,
        };
        if let (Some(old), Some(new)) = (opening(old), opening(new))
            && let Some(opened) = self.panel_openings.remove(&old)
        {
            self.panel_openings.insert(new, opened);
        }
        if pane == EXPLORER_PANE {
            let strip = self.explorer_strip_of(workspace);
            for tab in strip
                .tabs
                .iter_mut()
                .chain(&mut strip.selected)
                .chain(&mut strip.history)
            {
                if tab == old {
                    tab.clone_from(new);
                }
            }
            return;
        }
        let (Some(old), Some(new)) = (old.slot(), new.slot()) else {
            return;
        };
        let layout = self.workspace_tabs.get_mut(workspace);
        let pane = layout.and_then(|layout| layout.pane_mut(pane));
        let slots = pane.into_iter().flat_map(|pane| {
            let shown = pane.selected.iter_mut().chain(&mut pane.history);
            pane.slots.iter_mut().chain(shown)
        });
        let parents = self.tab_parents.iter_mut();
        let parents = parents.filter(|(ws, ..)| ws == workspace);
        for slot in slots.chain(parents.flat_map(|(_, tab, parent)| [tab, parent])) {
            if *slot == old {
                slot.clone_from(&new);
            }
        }
    }

    /// Brings a tab to the front. The keys follow it, but never into the Explorer.
    fn reveal_layout_tab(&mut self, workspace: &str, pane: u64, tab: &ExplorerTab) {
        if pane == EXPLORER_PANE {
            self.show_in_explorer(workspace, tab.clone());
            self.set_explorer_open_in(workspace, true);
            return;
        }
        if self.workspace_on_screen(workspace) {
            self.uncover_workspace();
        }
        let Some(layout) = self.workspace_tabs.get_mut(workspace) else {
            return;
        };
        layout.focus(pane);
        if let Some(slot) = tab.slot() {
            layout.focused_mut().select(Some(slot));
        }
        self.layout.dirty = true;
    }

    /// Shows what a command did to the workspace on screen. What the user has open over it stays.
    fn settle_layout(&mut self, workspace: &str) {
        self.layout.dirty = true;
        if workspace != self.selected_workspace {
            return;
        }
        let menu = self.open_menu.take();
        let actions = std::mem::take(&mut self.tab_actions);
        self.pane_changed();
        self.open_menu = menu;
        self.tab_actions = actions;
        self.ensure_explorer_root();
    }

    fn move_layout_tab(
        &mut self,
        workspace: &str,
        id: &str,
        placement: &LayoutPlacement,
        locations: Option<&[String]>,
    ) -> Result<(), LayoutError> {
        let Some((source, tab)) = self.find_layout_tab(workspace, id) else {
            return rejected(format!("Tab \"{id}\" is not open"));
        };
        let places = locations.map_or_else(|| self.tab_places(&tab), Places::named);
        let (panel_id, _) = describe(self, workspace, &tab);
        let to = self.layout_destination(workspace, &panel_id, places, placement)?;
        // There, every pane beside the Explorer is the focused one.
        let narrow = self.narrow_window.get() == Some(true);
        if narrow && matches!(to, Destination::Focused) && source != EXPLORER_PANE {
            return Ok(());
        }
        let pane = self.layout_pane(workspace, &to)?;
        let target = match to {
            Destination::Split(target, ..) => target,
            _ => EXPLORER_PANE,
        };
        let layout = self.workspace_tabs.get_mut(workspace);
        if target == source
            && let Some(alone) = layout.and_then(|layout| layout.pane_mut(source))
            && alone.slots.len() == 1
        {
            // The pane that is split stays, and offers a new agent.
            let id = self.next_draft_id;
            self.next_draft_id += 1;
            let draft = WorkspaceTab::NewAgent { id };
            alone.slots.push(WorkspaceTabSlot::Other(draft));
        }
        if pane != source {
            self.move_tab(workspace, source, &tab, pane, None);
        }
        Ok(())
    }

    /// Upstream `closeWorkspaceTab`. One of a workspace that is not shown stays when it has
    /// something to ask about first.
    fn close_layout_tab(&mut self, workspace: &str, pane: u64, tab: ExplorerTab) {
        if workspace != self.selected_workspace {
            crate::tab_menu::close_hidden(self, workspace, pane, &tab);
        } else if pane == EXPLORER_PANE {
            self.request_explorer_tabs_close(vec![tab], None);
        } else if let Some(slot) = tab.slot() {
            self.in_layout_pane(pane, |state| {
                crate::tab_menu::close(state, slot);
            });
        }
    }

    fn close_layout_pane(&mut self, workspace: &str, id: &str) {
        let shown = workspace == self.selected_workspace;
        if id == EXPLORER {
            if self.explorer_open_in(workspace) {
                self.toggle_explorer_of(workspace);
            }
            return;
        }
        let layout = &self.workspace_tabs[workspace];
        let pane = id.parse().ok().and_then(|id| layout.root.pane(id));
        let Some(pane) = pane.filter(|_| layout.root.leaves().count() > 1) else {
            return;
        };
        let id = pane.id;
        if shown {
            self.in_layout_pane(id, |state| {
                state.close_pane();
            });
        } else if pane.slots.is_empty() {
            self.workspace_tabs
                .get_mut(workspace)
                .and_then(|layout| layout.remove_pane(id));
            self.settle_layout(workspace);
        } else {
            let tabs: Vec<_> = pane.slots.iter().map(ExplorerTab::of).collect();
            crate::tab_menu::close_hidden_pane(self, workspace, id, &tabs);
        }
    }

    /// Does something that is about the focused pane in another one. The keys come back, unless
    /// there is something to answer first.
    fn in_layout_pane(&mut self, pane: u64, act: impl FnOnce(&mut Self)) {
        let focused = self.focused_pane_id();
        if self.tab_actions.asks_to_close() {
            return;
        }
        self.focus_pane(pane);
        act(self);
        if let Some(focused) = focused.filter(|focused| *focused != pane)
            && !self.tab_actions.asks_to_close()
        {
            self.focus_pane(focused);
        }
        self.notify_plugin_workspace();
    }
}

#[cfg(test)]
#[path = "plugin_layout_tests.rs"]
mod tests;
