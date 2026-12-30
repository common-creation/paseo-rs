//! The Explorer's tabs. They open, close and reorder like a workspace's own (upstream
//! `explorer-sidebar/dock`), and tabs can be dragged between the two.
use crate::bridge::BridgeCommand;
use crate::closed_tabs::{self, ClosedTab};
use crate::explorer::ExplorerTab;
use crate::state::{
    EXPLORER_PANE, PaneDirection, PluginPanelTarget, State, WorkspaceTab, WorkspaceTabSlot as Slot,
};

/// What a workspace's Explorer has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExplorerTabs {
    pub(crate) tabs: Vec<ExplorerTab>,
    pub(crate) selected: Option<ExplorerTab>,
    /// Those that showed before, the latest last.
    pub(crate) history: Vec<ExplorerTab>,
}

impl ExplorerTabs {
    pub(crate) fn show(&mut self, tab: Option<ExplorerTab>) {
        if self.selected != tab
            && let Some(previous) = std::mem::replace(&mut self.selected, tab)
        {
            self.history.retain(|shown| *shown != previous);
            self.history.push(previous);
        }
    }
}

impl Default for ExplorerTabs {
    fn default() -> Self {
        Self {
            tabs: vec![ExplorerTab::Files, ExplorerTab::Changes],
            selected: Some(ExplorerTab::Files),
            history: Vec::new(),
        }
    }
}

/// The menu of the Explorer's tabs, and what a close asks about.
#[derive(Default)]
pub(crate) struct ExplorerTabActions {
    pub(crate) menu: Option<(String, ExplorerTab, rune::PointerPress)>,
    /// The tabs to ask about before they close, their workspace, and the question when they
    /// close together. A single one is asked about when it has unsaved changes.
    pub(crate) discard: Option<(String, Vec<ExplorerTab>, Option<&'static str>)>,
}

/// Which tabs a menu closes, seen from its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Closes {
    Left,
    Right,
    Others,
    Itself,
}

impl Closes {
    /// What to ask before closing the tabs together.
    pub(crate) fn question(self) -> Option<&'static str> {
        match self {
            Self::Left => Some("左のタブを閉じますか？"),
            Self::Right => Some("右のタブを閉じますか？"),
            Self::Others => Some("他のタブを閉じますか？"),
            Self::Itself => None,
        }
    }
}

/// A tab on its way to another place, and the pane it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraggedTab {
    pub(crate) workspace: String,
    pub(crate) pane: u64,
    pub(crate) tab: ExplorerTab,
}

/// Where in a pane a tab drops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DropAt {
    /// In front of a tab of its strip, or after the last one.
    Strip(Option<ExplorerTab>),
    /// On its content.
    Pane,
    /// In a new pane at one side of it.
    Side(PaneDirection),
}

impl ExplorerTab {
    /// The tab of a pane, as the Explorer has it.
    pub(crate) fn of(slot: &Slot) -> Self {
        match slot {
            Slot::Other(WorkspaceTab::PullRequest) => Self::PullRequest,
            Slot::Other(WorkspaceTab::PluginPanel {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            }) => Self::Plugin {
                plugin_id: plugin_id.clone(),
                panel_id: panel_id.clone(),
                agent_id: agent_id.clone(),
                instance: instance.clone(),
            },
            slot => Self::Slot(slot.clone()),
        }
    }

    /// What it is in a pane beside the Explorer, if it can be there.
    pub(crate) fn slot(&self) -> Option<Slot> {
        match self {
            Self::Files | Self::Changes | Self::Launcher => None,
            Self::PullRequest => Some(Slot::Other(WorkspaceTab::PullRequest)),
            Self::Plugin {
                plugin_id,
                panel_id,
                agent_id,
                instance,
            } => Some(Slot::Other(WorkspaceTab::PluginPanel {
                plugin_id: plugin_id.clone(),
                panel_id: panel_id.clone(),
                agent_id: agent_id.clone(),
                instance: instance.clone(),
            })),
            Self::Slot(slot) => Some(slot.clone()),
        }
    }
}

impl State {
    fn explorer_strip_mut(&mut self) -> &mut ExplorerTabs {
        self.explorer_strip_of(&self.selected_workspace.clone())
    }

    pub(crate) fn explorer_strip_of(&mut self, workspace: &str) -> &mut ExplorerTabs {
        self.mark_layout_dirty();
        let tabs = self.explorer_order(workspace);
        let strip = self
            .explorer_strips
            .entry(workspace.to_owned())
            .or_default();
        strip.tabs = tabs;
        strip
    }

    /// The tabs of a workspace's Explorer, also those that do not show. The pane has the
    /// workspace's own ones, and may have replaced some since the strip placed them.
    pub(crate) fn explorer_order(&self, workspace: &str) -> Vec<ExplorerTab> {
        let strip = self.explorer_strips.get(workspace);
        let mut tabs = strip.cloned().unwrap_or_default().tabs;
        let layout = self.workspace_tabs.get(workspace);
        let slots = layout.map_or(&[][..], |layout| layout.explorer.slots.as_slice());
        let placed = |tab: &&mut ExplorerTab| matches!(tab, ExplorerTab::Slot(_));
        if tabs.iter_mut().filter(placed).count() == slots.len() {
            for (tab, slot) in tabs.iter_mut().filter(placed).zip(slots) {
                *tab = ExplorerTab::Slot(slot.clone());
            }
            return tabs;
        }
        tabs.retain(|tab| !matches!(tab, ExplorerTab::Slot(slot) if !slots.contains(slot)));
        for (index, slot) in slots.iter().enumerate() {
            let tab = ExplorerTab::Slot(slot.clone());
            if tabs.contains(&tab) {
                continue;
            }
            let before = index.checked_sub(1).map(|index| &slots[index]);
            let after = tabs
                .iter()
                .position(|tab| matches!(tab, ExplorerTab::Slot(slot) if Some(slot) == before));
            tabs.insert(after.map_or(tabs.len(), |after| after + 1), tab);
        }
        tabs
    }

    /// The tab that a workspace's Explorer is to show, which may not be one of its tabs now.
    pub(crate) fn explorer_selected(&self, workspace: &str) -> Option<ExplorerTab> {
        let layout = self.workspace_tabs.get(workspace);
        let focused = layout.is_some_and(|layout| layout.focused_pane_id == EXPLORER_PANE);
        let slot = || {
            let active = (focused && workspace == self.selected_workspace)
                .then(|| self.active_slot())
                .flatten();
            let slot = active.or_else(|| layout?.explorer.selected.clone())?;
            Some(ExplorerTab::Slot(slot))
        };
        if focused {
            return slot();
        }
        let strip = self.explorer_strips.get(workspace);
        match strip.map_or_else(|| ExplorerTabs::default().selected, |s| s.selected.clone()) {
            Some(ExplorerTab::Slot(_)) => slot(),
            selected => selected,
        }
    }

    /// Whether the Explorer shows one of the workspace's own tabs.
    pub(crate) fn explorer_shows_slot(&self) -> bool {
        self.explorer_visible() && matches!(self.explorer_tab(), ExplorerTab::Slot(_))
    }

    /// Shows the tab of the Explorer's pane that is selected there.
    pub(crate) fn show_explorer_slot(&mut self) {
        self.set_explorer_open(true);
        let selected = self
            .selected_workspace_layout()
            .and_then(|layout| layout.explorer.selected.clone());
        if let Some(slot) = selected {
            self.explorer_strip_mut()
                .show(Some(ExplorerTab::Slot(slot)));
        }
    }

    /// The tabs that the Explorer of the selected workspace shows. One of a plugin that is gone,
    /// or of a pull request that is not found, keeps its place for when it is back.
    pub(crate) fn explorer_tabs(&self) -> Vec<ExplorerTab> {
        let tabs = self.explorer_order(&self.selected_workspace);
        let shown = |tab: &ExplorerTab| match tab {
            ExplorerTab::Launcher => false,
            ExplorerTab::Files | ExplorerTab::Changes | ExplorerTab::Slot(_) => true,
            // It is in one place, though a plugin can have more tabs of it elsewhere.
            ExplorerTab::PullRequest => {
                let main = Slot::Other(WorkspaceTab::PullRequest);
                self.selected_pull_request().is_some() && !self.main_pane_has(&main)
            }
            // Agent panels only get a tree after we request their exact target.
            ExplorerTab::Plugin {
                agent_id: Some(_), ..
            } => true,
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id: None,
                ..
            } => self.panel_fits(plugin_id, panel_id, "explorer"),
        };
        tabs.into_iter().filter(shown).collect()
    }

    /// Those of any workspace. Whether one that is not shown can show them is not known.
    pub(crate) fn explorer_tabs_of(&self, workspace: &str) -> Vec<ExplorerTab> {
        if workspace == self.selected_workspace {
            return self.explorer_tabs();
        }
        let strip = self.explorer_strips.get(workspace);
        strip.map(|strip| strip.tabs.clone()).unwrap_or_default()
    }

    pub(crate) fn explorer_tab(&self) -> ExplorerTab {
        let tabs = self.explorer_tabs();
        self.explorer_selected(&self.selected_workspace)
            .filter(|tab| tabs.contains(tab))
            .or_else(|| tabs.into_iter().next())
            .unwrap_or(ExplorerTab::Launcher)
    }

    /// What the "+" of the Explorer opens: the views it has no tab of.
    pub(crate) fn explorer_launches(&self) -> Vec<ExplorerTab> {
        let open = self.explorer_tabs();
        let views = [ExplorerTab::Changes, ExplorerTab::Files];
        let mut launches: Vec<_> = views
            .into_iter()
            .filter(|tab| !open.contains(tab))
            .collect();
        if self.selected_pull_request().is_some() {
            launches.push(ExplorerTab::PullRequest);
        }
        launches.extend(
            self.explorer_plugin_panels()
                .map(|panel| ExplorerTab::Plugin {
                    plugin_id: panel.plugin_id.clone(),
                    panel_id: panel.panel_id.clone(),
                    agent_id: None,
                    instance: paseo_plugin_ui::PanelInstance {
                        key: panel.launch.as_ref().and_then(|launch| launch.key.clone()),
                        copy: 0,
                    },
                }),
        );
        launches
    }

    /// Whether a panel that is not an agent's can be somewhere now.
    fn panel_fits(&self, plugin_id: &str, panel_id: &str, place: &str) -> bool {
        if !self.live_mode {
            let panels = self.available_plugin_panels();
            return place == "workspace"
                && panels
                    .iter()
                    .any(|panel| panel.plugin_id == plugin_id && panel.panel_id == panel_id);
        }
        self.plugin_runtime_snapshots
            .iter()
            .filter(|plugin| plugin.plugin_id == plugin_id)
            .flat_map(|plugin| plugin.panels.iter())
            .any(|panel| {
                panel.panel_id == panel_id
                    && panel.workspace_id == self.selected_workspace
                    && panel.registers(place)
            })
    }

    pub(crate) fn launch_explorer_tab(&mut self, tab: ExplorerTab) {
        self.open_menu = None;
        // It is never both in the Explorer and beside it.
        if tab == ExplorerTab::PullRequest && self.pull_request_in_main() {
            self.open_pull_request(self.narrow_window.get() == Some(true));
        } else if let ExplorerTab::Plugin {
            plugin_id,
            panel_id,
            ..
        } = &tab
        {
            crate::state::launch_plugin_panel(self, plugin_id, panel_id, true);
        } else {
            self.select_explorer_tab(tab);
        }
    }

    pub(crate) fn select_explorer_tab(&mut self, tab: ExplorerTab) {
        self.explorer_model_mut().menu = None;
        if let ExplorerTab::Slot(slot) = tab {
            self.select_explorer_slot(slot);
            return;
        }
        self.leave_explorer();
        let strip = self.explorer_strip_mut();
        if !strip.tabs.contains(&tab) {
            strip.tabs.push(tab.clone());
        }
        strip.show(Some(tab));
        self.ensure_explorer_root();
        self.notify_plugin_workspace();
    }

    /// Shows a tab of the Explorer's pane. The keys stay where they are, as upstream leaves them.
    fn select_explorer_slot(&mut self, slot: Slot) {
        let Some(layout) = self.workspace_tabs.get_mut(&self.selected_workspace) else {
            return;
        };
        if layout.focused_pane_id == EXPLORER_PANE {
            self.select_slot(Some(slot));
        } else if layout.explorer.slots.contains(&slot) {
            layout.explorer.select(Some(slot));
        }
        self.show_explorer_slot();
        self.explorer_pane_changed();
    }

    /// Follows what the Explorer shows now.
    fn explorer_pane_changed(&mut self) {
        self.ensure_explorer_root();
        self.notify_selected_agent();
        self.notify_plugin_workspace();
    }

    /// Adds a tab for a pull request that was just found, next to the changes it is about.
    pub(crate) fn add_explorer_pull_request(&mut self) {
        let strip = self.explorer_strip_mut();
        if !strip.tabs.contains(&ExplorerTab::PullRequest) {
            let changes = strip.tabs.iter().position(|t| *t == ExplorerTab::Changes);
            let index = changes.map_or(strip.tabs.len(), |index| index + 1);
            strip.tabs.insert(index, ExplorerTab::PullRequest);
        }
    }

    /// Opens a closed tab again where it was.
    pub(crate) fn restore_explorer_tab(
        &mut self,
        tab: ExplorerTab,
        after: Option<&ExplorerTab>,
        index: usize,
    ) {
        let strip = self.explorer_strip_mut();
        if !strip.tabs.contains(&tab) {
            let after = strip.tabs.iter().position(|open| Some(open) == after);
            let index = after.map_or(index.min(strip.tabs.len()), |after| after + 1);
            strip.tabs.insert(index, tab.clone());
        }
        // A narrow window has no room to show it beside the workspace.
        if self.narrow_window.get() != Some(true) {
            self.set_explorer_open(true);
        }
        self.select_explorer_tab(tab);
    }

    /// Whether a pane has a place for a tab that comes from another one (upstream
    /// `panelTargetSupportsHost`).
    fn tab_fits(&self, tab: &ExplorerTab, pane: u64) -> bool {
        let explorer = pane == EXPLORER_PANE;
        match tab {
            ExplorerTab::Launcher => false,
            ExplorerTab::Files | ExplorerTab::Changes => explorer,
            ExplorerTab::PullRequest => true,
            // One whose plugin is gone tells nothing, and can be anywhere.
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id: Some(agent),
                instance,
            } => {
                let place = if explorer { "explorer" } else { "workspace" };
                ["workspace", "explorer"]
                    .into_iter()
                    .find_map(|at| {
                        self.plugin_panel(plugin_id, panel_id, Some(agent), instance, at)
                    })
                    .is_none_or(|panel| panel.locations.iter().any(|at| at == place))
            }
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id: None,
                ..
            } => {
                let place = if explorer { "explorer" } else { "workspace" };
                self.panel_fits(plugin_id, panel_id, place)
            }
            ExplorerTab::Slot(slot) => match slot {
                Slot::PendingAgent(_) => false,
                Slot::Other(tab) => {
                    !explorer
                        || !matches!(
                            tab.content(),
                            WorkspaceTab::Browser { .. }
                                | WorkspaceTab::Setup
                                | WorkspaceTab::NewTab { .. }
                                | WorkspaceTab::NewWorkspace { .. }
                        )
                }
                Slot::Agent(_) => true,
            },
        }
    }

    pub(crate) fn accepts_tab(&self, dragged: &DraggedTab, pane: u64) -> bool {
        dragged.workspace == self.selected_workspace
            && (dragged.pane == pane || self.tab_fits(&dragged.tab, pane))
    }

    /// Puts a tab where the user dropped it.
    pub(crate) fn drop_tab(&mut self, dragged: &DraggedTab, pane: u64, at: DropAt) {
        self.tab_drag = None;
        if !self.accepts_tab(dragged, pane) {
            return;
        }
        let DraggedTab {
            pane: source, tab, ..
        } = dragged;
        let before = match at {
            DropAt::Strip(before) => before,
            // It is there already.
            DropAt::Pane if *source == pane => return,
            DropAt::Side(side) if pane != EXPLORER_PANE => {
                self.drop_at_side(*source, tab, pane, side);
                return;
            }
            DropAt::Pane | DropAt::Side(_) => None,
        };
        if *source == pane {
            if before.as_ref() != Some(tab) {
                self.reorder_tab(tab, pane, before.as_ref());
            }
        } else {
            let workspace = self.selected_workspace.clone();
            self.move_tab(&workspace, *source, tab, pane, before.as_ref());
        }
    }

    /// Takes a tab of any workspace to another of its panes.
    pub(crate) fn move_tab(
        &mut self,
        workspace: &str,
        source: u64,
        tab: &ExplorerTab,
        pane: u64,
        before: Option<&ExplorerTab>,
    ) {
        if pane == EXPLORER_PANE {
            self.move_to_explorer(workspace, source, tab, before);
        } else {
            self.move_to_pane(workspace, source, tab, pane, before);
        }
    }

    fn drop_at_side(&mut self, source: u64, tab: &ExplorerTab, pane: u64, side: PaneDirection) {
        let layout = self.selected_workspace_layout();
        // The pane would only lose its one tab to its own half.
        let alone = source == pane
            && layout
                .and_then(|layout| layout.pane(pane))
                .is_none_or(|pane| pane.slots.len() < 2);
        if tab.slot().is_none() || alone {
            return;
        }
        self.remember_workspace_tab();
        let workspace = self.selected_workspace.clone();
        if let Some(new) = self.split_beside(&workspace, pane, side, 0.5) {
            self.move_to_pane(&workspace, source, tab, new, None);
        }
    }

    fn reorder_tab(&mut self, tab: &ExplorerTab, pane: u64, before: Option<&ExplorerTab>) {
        if pane != EXPLORER_PANE {
            let (Some(slot), before) = (tab.slot(), before.and_then(ExplorerTab::slot)) else {
                return;
            };
            self.mark_layout_dirty();
            if let Some(pane) = self
                .workspace_tabs
                .get_mut(&self.selected_workspace)
                .and_then(|layout| layout.pane_mut(pane))
                && let Some(from) = pane.slots.iter().position(|open| *open == slot)
            {
                pane.slots.remove(from);
                let to = pane
                    .slots
                    .iter()
                    .position(|open| Some(open) == before.as_ref());
                pane.slots.insert(to.unwrap_or(pane.slots.len()), slot);
            }
            return;
        }
        self.place_explorer_tab(&self.selected_workspace.clone(), tab, before);
    }

    /// Puts a tab in the Explorer's strip, `before` another one or at the end.
    pub(crate) fn place_explorer_tab(
        &mut self,
        workspace: &str,
        tab: &ExplorerTab,
        before: Option<&ExplorerTab>,
    ) {
        let strip = self.explorer_strip_of(workspace);
        strip.tabs.retain(|open| open != tab);
        let to = strip.tabs.iter().position(|open| Some(open) == before);
        let to = to.unwrap_or(strip.tabs.len());
        strip.tabs.insert(to, tab.clone());
        let slots: Vec<_> = strip
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                ExplorerTab::Slot(slot) => Some(slot.clone()),
                _ => None,
            })
            .collect();
        if let Some(layout) = self.workspace_tabs.get_mut(workspace) {
            layout.explorer.slots = slots;
        }
    }

    /// Takes a tab from its pane into the Explorer. The keys stay beside it.
    fn move_to_explorer(
        &mut self,
        workspace: &str,
        source: u64,
        tab: &ExplorerTab,
        before: Option<&ExplorerTab>,
    ) {
        let Some(slot) = tab.slot() else {
            return;
        };
        let shown = workspace == self.selected_workspace;
        if shown {
            self.remember_workspace_tab();
        }
        let Some(pane) = self
            .workspace_tabs
            .get_mut(workspace)
            .and_then(|layout| layout.pane_mut(source))
        else {
            return;
        };
        let Some(index) = pane.slots.iter().position(|open| *open == slot) else {
            return;
        };
        pane.detach(index);
        if pane.slots.is_empty() {
            // The pane stays.
            let id = self.next_new_tab_id;
            self.next_new_tab_id += 1;
            let page = Slot::Other(WorkspaceTab::NewTab { id });
            pane.slots.push(page.clone());
            pane.select(Some(page));
        }
        if shown {
            self.forget_panel_inputs(tab, "workspace");
        }
        self.place_explorer_tab(workspace, tab, before);
        self.show_in_explorer(workspace, tab.clone());
        if shown {
            self.pane_changed();
            self.ensure_explorer_root();
        }
    }

    /// Makes one of its tabs the one that a workspace's Explorer shows, once it is open.
    pub(crate) fn show_in_explorer(&mut self, workspace: &str, tab: ExplorerTab) {
        if let Some(layout) = self.workspace_tabs.get_mut(workspace) {
            if let ExplorerTab::Slot(slot) = &tab {
                layout.explorer.select(Some(slot.clone()));
            } else if layout.focused_pane_id == EXPLORER_PANE {
                layout.focus(layout.main_pane_id());
            }
        }
        self.explorer_strip_of(workspace).show(Some(tab));
    }

    /// Takes a tab from another pane or the Explorer to a pane, and focuses it there.
    fn move_to_pane(
        &mut self,
        workspace: &str,
        source: u64,
        tab: &ExplorerTab,
        pane: u64,
        before: Option<&ExplorerTab>,
    ) {
        let Some(slot) = tab.slot() else {
            return;
        };
        let shown = workspace == self.selected_workspace;
        let current = if shown {
            self.remember_workspace_tab();
            Some(self.explorer_tab())
        } else {
            self.explorer_selected(workspace)
        };
        let before = before.and_then(ExplorerTab::slot);
        // The Explorer goes back to what it showed last.
        let next = (source == EXPLORER_PANE && current.as_ref() == Some(tab)).then(|| {
            let mut left = match shown {
                true => self.explorer_tabs(),
                false => self.explorer_order(workspace),
            };
            let index = left.iter().position(|open| open == tab).unwrap_or(0);
            left.retain(|open| open != tab);
            let strip = self.explorer_strips.get(workspace);
            let mut shown = strip
                .into_iter()
                .flat_map(|strip| strip.history.iter().rev());
            shown
                .find(|shown| left.contains(shown))
                .or_else(|| left.get(index).or(left.last()))
                .cloned()
        });
        if source == EXPLORER_PANE && !matches!(tab, ExplorerTab::Slot(_)) {
            // It has no slot in the Explorer's pane until it leaves.
            self.explorer_strip_of(workspace)
                .tabs
                .retain(|open| open != tab);
            if shown {
                self.forget_panel_inputs(tab, "explorer");
            }
            if let Some(layout) = self.workspace_tabs.get_mut(workspace) {
                layout.explorer.slots.push(slot.clone());
            }
        }
        let index = self
            .workspace_tabs
            .get(workspace)
            .and_then(|layout| layout.pane(source))
            .and_then(|pane| pane.slots.iter().position(|open| *open == slot));
        if let Some(index) = index {
            self.move_slot(workspace, source, index, pane, before.as_ref());
            if let Some(next) = next.flatten() {
                self.show_in_explorer(workspace, next);
            }
            if shown {
                self.explorer_pane_changed();
            }
        }
    }

    pub(crate) fn explorer_tabs_closed_by(
        &self,
        tab: &ExplorerTab,
        closes: Closes,
    ) -> Vec<ExplorerTab> {
        let tabs = self.explorer_tabs();
        let Some(place) = tabs.iter().position(|open| open == tab) else {
            return Vec::new();
        };
        let closed = |index: usize| match closes {
            Closes::Left => index < place,
            Closes::Right => index > place,
            Closes::Others => index != place,
            Closes::Itself => index == place,
        };
        let tabs = tabs.into_iter().enumerate();
        tabs.filter(|(index, _)| closed(*index))
            .map(|(_, tab)| tab)
            .collect()
    }

    /// The panels of the tabs that have unsaved changes.
    pub(crate) fn modified_explorer_tabs(
        &self,
        tabs: &[ExplorerTab],
    ) -> impl Iterator<Item = &crate::state::PluginWorkspacePanelSnapshot> {
        tabs.iter()
            .filter_map(|tab| match tab {
                ExplorerTab::Plugin {
                    plugin_id,
                    panel_id,
                    agent_id,
                    instance,
                } => {
                    let agent = agent_id.as_deref();
                    self.plugin_panel(plugin_id, panel_id, agent, instance, "explorer")
                }
                _ => None,
            })
            .filter(|panel| panel.modified)
    }

    /// Asks first when several tabs close `together`, or when a panel has unsaved changes.
    pub(crate) fn request_explorer_tabs_close(
        &mut self,
        tabs: Vec<ExplorerTab>,
        together: Option<&'static str>,
    ) {
        let slots: Vec<_> = tabs
            .iter()
            .filter_map(|tab| match tab {
                ExplorerTab::Slot(slot) => Some(slot.clone()),
                _ => None,
            })
            .collect();
        if !slots.is_empty() {
            crate::tab_menu::request_explorer_close(self, slots, tabs, together);
        } else if together.is_some() || self.modified_explorer_tabs(&tabs).next().is_some() {
            self.explorer_tab_actions.discard =
                Some((self.selected_workspace.clone(), tabs, together));
        } else {
            self.close_explorer_tabs(&tabs);
        }
    }

    pub(crate) fn resolve_explorer_discard(&mut self, discard: bool) {
        if let Some((workspace, tabs, _)) = self.explorer_tab_actions.discard.take()
            && discard
            && workspace == self.selected_workspace
        {
            self.close_explorer_tabs(&tabs);
        }
    }

    /// Closing the last tab closes the Explorer too. `close_slots` closes those of the pane.
    pub(crate) fn close_explorer_tabs_with(
        &mut self,
        closed: &[ExplorerTab],
        close_slots: impl FnOnce(&mut Self),
    ) {
        let selected = self.explorer_tab();
        let order = self.explorer_tabs();
        // The pane's tabs are remembered with it.
        let remembered = |tabs: &[ExplorerTab]| -> Vec<_> {
            tabs.iter()
                .filter(|tab| !matches!(tab, ExplorerTab::Slot(_)))
                .cloned()
                .map(ClosedTab::Explorer)
                .collect()
        };
        let views = remembered(closed);
        if !views.is_empty() {
            closed_tabs::remember(self, 0, &remembered(&order), &views, &[]);
        }
        // The tab that the one it shows was opened from comes before its neighbours.
        let parent = self
            .tab_parents
            .iter()
            .find(|(workspace, tab, _)| {
                *workspace == self.selected_workspace && ExplorerTab::of(tab) == selected
            })
            .map(|(_, _, parent)| ExplorerTab::of(parent))
            .filter(|parent| order.contains(parent));
        close_slots(self);
        // One that could not close is still there.
        let left = self.explorer_order(&self.selected_workspace);
        let gone = |tab: &ExplorerTab| {
            closed.contains(tab) && !(matches!(tab, ExplorerTab::Slot(_)) && left.contains(tab))
        };
        let next = order.iter().position(|tab| *tab == selected).and_then(|i| {
            let near = order[i..].iter().chain(order[..i].iter().rev());
            let kept = (!gone(&selected)).then_some(&selected);
            let mut next = kept.into_iter().chain(&parent).chain(near);
            next.find(|tab| !gone(tab)).cloned()
        });
        self.explorer_strip_mut().tabs.retain(|tab| !gone(tab));
        for tab in closed {
            self.panel_closed(&self.selected_workspace.clone(), tab, "explorer");
        }
        match &next {
            Some(ExplorerTab::Slot(slot)) => self.select_explorer_slot(slot.clone()),
            _ => {
                self.leave_explorer();
                self.explorer_strip_mut().show(next.clone());
            }
        }
        if next.is_none() && self.explorer_open() {
            self.toggle_explorer();
        } else {
            self.explorer_pane_changed();
        }
    }

    fn close_explorer_tabs(&mut self, closed: &[ExplorerTab]) {
        self.close_explorer_tabs_with(closed, |_| {});
    }

    /// Lets go of the text inputs that a plugin panel had where it was.
    fn forget_panel_inputs(&mut self, tab: &ExplorerTab, location: &str) {
        if let ExplorerTab::Plugin {
            plugin_id,
            panel_id,
            agent_id,
            instance,
        } = tab
        {
            let target = PluginPanelTarget {
                panel_id: panel_id.clone(),
                agent_id: agent_id.clone(),
                instance: instance.clone(),
            };
            crate::plugin_view::forget_text_inputs(self, plugin_id, &target, location);
        }
    }

    /// Lets go of what a plugin panel had, once its tab is closed.
    pub(crate) fn panel_closed(&mut self, workspace: &str, tab: &ExplorerTab, location: &str) {
        if workspace == self.selected_workspace {
            self.forget_panel_inputs(tab, location);
        }
        // A new tab of the changes starts without the commits.
        if *tab == ExplorerTab::Changes && self.commits_shown.remove(workspace) {
            self.mark_layout_dirty();
        }
        // The other place may have it too.
        let open = self.layout_tabs(workspace);
        if let ExplorerTab::Plugin {
            plugin_id,
            panel_id,
            agent_id,
            instance,
        } = tab
            && !open.iter().any(|(_, open)| open == tab)
            && let Some(commands) = &self.bridge_commands
        {
            let target = PluginPanelTarget {
                panel_id: panel_id.clone(),
                agent_id: agent_id.clone(),
                instance: instance.clone(),
            };
            let tab = crate::plugin_panel::panel_tab(&target, location, workspace);
            let _ = commands.send(BridgeCommand::PluginPanelTabClosed {
                plugin_id: plugin_id.clone(),
                tab,
            });
        }
    }

    /// Takes the pull request out of the Explorer, to show it beside.
    pub(crate) fn take_explorer_pull_request(&mut self) {
        if self.explorer_tabs().contains(&ExplorerTab::PullRequest) {
            let strip = self.explorer_strip_mut();
            strip.tabs.retain(|tab| *tab != ExplorerTab::PullRequest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ExplorerTab::{Changes, Files, Launcher};
    use rune::{PointerButton, Runtime};

    fn runtime(mut state: State) -> Runtime<State> {
        state.set_explorer_open(true);
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), rune::Env::default());
        rt.frame(0.);
        rt.frame(0.1);
        rt
    }

    fn center(rt: &Runtime<State>, key: &str) -> (f32, f32) {
        let ([x, y, w, h], _) = rt.presented(key).unwrap();
        (x + w / 2., y + h / 2.)
    }

    #[test]
    fn a_narrow_window_uncovers_the_pull_request_beside_the_explorer() {
        let mut state = State::default();
        for ws in &mut state.workspaces {
            ws.pull_request = Some(crate::state::mock_pull_request(12));
        }
        crate::state::open_workspace_tab(&mut state, crate::state::WorkspaceTab::PullRequest);
        state.set_explorer_open(true);
        for narrow in [false, true] {
            state.narrow_window.set(Some(narrow));
            state.launch_explorer_tab(ExplorerTab::PullRequest);
            assert!(state.pull_request_in_main());
            assert_eq!(state.explorer_open(), !narrow);
        }
    }

    #[test]
    fn tabs_reorder_close_and_open_again() {
        let mut rt = runtime(State::default());
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes]);
        assert!(rt.find("explorer-tab-files-close").is_none());
        let (x, y) = center(&rt, "explorer-tab-files");
        // The later half of a tab is behind it.
        let to = center(&rt, "explorer-tab-changes").0 + 1.;
        rt.pointer_down(x, y);
        rt.pointer_move(to, y);
        rt.frame(0.1);
        assert!(rt.find("explorer-tab-drop-indicator").is_some());
        rt.pointer_up(to, y);
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes, Files]);
        assert_eq!(rt.state.explorer_tab(), Files);

        let (x, y) = center(&rt, "explorer-tab-files");
        rt.button_down(x, y, PointerButton::Middle);
        rt.button_up(x, y, PointerButton::Middle);
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes]);
        assert_eq!(rt.state.explorer_tab(), Changes);
        rt.click("explorer-new-tab-button");
        rt.frame(0.1);
        assert!(rt.find("explorer-new-tab-changes").is_none());
        rt.click("explorer-new-tab-files");
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes, Files]);
        assert_eq!(rt.state.explorer_tab(), Files);

        let (x, y) = center(&rt, "explorer-tab-files");
        for (answer, tabs) in [("tab-cancel", 2), ("tab-archive", 1)] {
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            rt.frame(0.1);
            rt.click("explorer-tab-menu-left");
            rt.frame(1.);
            assert_eq!(rt.state.explorer_tabs().len(), 2);
            let texts: Vec<_> = rt.elements().into_iter().filter_map(|e| e.text).collect();
            for wanted in ["左のタブを閉じますか？", "1件のタブを閉じます。"] {
                assert!(texts.iter().any(|text| *text == *wanted), "{texts:?}");
            }
            rt.click(answer);
            rt.frame(1.);
            rt.frame(1.);
            assert_eq!(rt.state.explorer_tabs().len(), tabs);
        }
        assert_eq!(rt.state.explorer_tabs(), [Files]);

        // The last one closes the Explorer, which then offers what it can open.
        rt.state.request_explorer_tabs_close(vec![Files], None);
        assert!(!rt.state.explorer_open());
        rt.state.toggle_explorer();
        rt.frame(1.);
        assert_eq!(rt.state.explorer_tab(), Launcher);
        rt.click("explorer-launch-tab-changes");
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes]);

        rt.state.set_explorer_open(false);
        assert!(closed_tabs::reopen(&mut rt.state));
        assert!(rt.state.explorer_open());
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes]);
        // The tab of the changes is open again already.
        assert!(!closed_tabs::reopen(&mut rt.state));
    }

    fn drag(rt: &mut Runtime<State>, key: &str, to: (f32, f32)) {
        let (x, y) = center(rt, key);
        rt.pointer_down(x, y);
        rt.pointer_move(to.0, to.1);
        rt.frame(0.1);
        rt.pointer_up(to.0, to.1);
        for _ in 0..20 {
            rt.frame(1. / 60.);
        }
    }

    fn agent(id: &str) -> Slot {
        Slot::Agent(id.into())
    }

    #[test]
    fn an_agent_moves_into_the_explorer_and_back() {
        let mut rt = runtime(State::default());
        rt.state.select_explorer_tab(Changes);
        rt.frame(0.1);
        let into = center(
            &rt,
            &crate::view::pane_key(Some(EXPLORER_PANE), "drop-target"),
        );
        drag(&mut rt, "tab-agent-review", into);
        let review = ExplorerTab::Slot(agent("agent-review"));
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes, review.clone()]);
        assert_eq!(rt.state.explorer_tab(), review);
        assert_eq!(rt.state.selected_workspace_tabs(), [agent("agent-claude")]);
        assert_eq!(rt.state.selected_agent, "agent-claude");
        assert!(rt.find("explorer-pane").is_some());
        // The one pane beside it still fills the workspace.
        let bottom = |[_, y, _, h]: [f32; 4]| y + h;
        let beside = rt.presented("pane-0").unwrap().0;
        assert_eq!(bottom(beside), 800.);

        // A press in it moves the keys there, and one beside it takes them back.
        rt.click("explorer-pane");
        rt.frame(0.1);
        assert_eq!(rt.state.focused_pane_id(), Some(EXPLORER_PANE));
        assert_eq!(rt.state.selected_agent, "agent-review");
        // The tabs beside it are the ones that ⌘T and ⌘W are about.
        let mods = rune::Mods {
            cmd: true,
            ..Default::default()
        };
        rt.on_key = crate::spec().on_key;
        rt.key(rune::KeyEvent {
            key: rune::Key::Command('t'),
            mods,
        });
        rt.frame(0.1);
        assert!(rt.find("pane-0-workspace-new-tab-agent").is_some());
        let page = rt.state.active_slot();
        rt.update(|s, _| {
            s.close_active_tab();
        });
        assert_ne!(rt.state.active_slot(), page);
        assert_eq!(rt.state.selected_agent, "agent-claude");
        rt.frame(1.);
        rt.click("explorer-pane");
        rt.frame(0.1);
        assert_eq!(rt.state.selected_agent, "agent-review");
        rt.click("pane-0-composer-box");
        rt.frame(0.1);
        assert_eq!(rt.state.selected_agent, "agent-claude");
        assert_eq!(rt.state.explorer_tab(), review);

        let main = rt.state.selected_workspace_layout().unwrap().main_pane_id();
        let dragged = DraggedTab {
            workspace: rt.state.selected_workspace.clone(),
            pane: EXPLORER_PANE,
            tab: review,
        };
        let before = ExplorerTab::of(&agent("agent-claude"));
        rt.state
            .drop_tab(&dragged, main, DropAt::Strip(Some(before)));
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes]);
        // What it showed before.
        assert_eq!(rt.state.explorer_tab(), Changes);
        assert_eq!(
            rt.state.selected_workspace_tabs(),
            [agent("agent-review"), agent("agent-claude")]
        );
        assert_eq!(rt.state.selected_agent, "agent-review");
    }

    #[test]
    fn the_close_key_leaves_the_agent_of_the_explorer_alone() {
        let mut s = State::default();
        crate::state::open_new_agent_tab(&mut s);
        let draft = s.active_slot().unwrap();
        let dragged = DraggedTab {
            workspace: s.selected_workspace.clone(),
            pane: s.focused_pane_id().unwrap(),
            tab: ExplorerTab::Slot(agent("agent-review")),
        };
        s.drop_tab(&dragged, EXPLORER_PANE, DropAt::Pane);
        let mut rt = runtime(s);
        rt.click("explorer-pane");
        rt.frame(0.1);
        assert_eq!(rt.state.focused_pane_id(), Some(EXPLORER_PANE));
        rt.on_key = crate::spec().on_key;
        rt.key(rune::KeyEvent {
            key: rune::Key::Command('w'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tab(), dragged.tab);
        assert!(!rt.state.selected_workspace_tabs().contains(&draft));
        assert_eq!(rt.state.selected_workspace_tabs(), [agent("agent-claude")]);
    }

    #[test]
    fn closing_a_tab_shows_the_one_it_was_opened_from() {
        let mut s = State::default();
        s.set_explorer_open(true);
        let parent = agent("agent-review");
        let ws = s.selected_workspace.clone();
        crate::state::open_new_agent_tab(&mut s);
        let draft = s.active_slot().unwrap();
        s.remember_parent_tab(&ws, Some(parent.clone()));
        for slot in [&parent, &draft] {
            let dragged = DraggedTab {
                workspace: ws.clone(),
                pane: s.focused_pane_id().unwrap(),
                tab: ExplorerTab::Slot(slot.clone()),
            };
            s.drop_tab(&dragged, EXPLORER_PANE, DropAt::Strip(Some(Files)));
        }
        let (parent, draft) = (ExplorerTab::Slot(parent), ExplorerTab::Slot(draft));
        s.reorder_tab(&parent, EXPLORER_PANE, None);
        assert_eq!(
            s.explorer_tabs(),
            [draft.clone(), Files, Changes, parent.clone()]
        );
        assert_eq!(s.explorer_tab(), draft);
        s.request_explorer_tabs_close(vec![draft], None);
        assert_eq!(s.explorer_tab(), parent);
    }

    #[test]
    fn the_last_tab_of_a_pane_leaves_a_new_one_behind() {
        let mut s = State::default();
        let main = s.focused_pane_id().unwrap();
        for id in ["agent-claude", "agent-review"] {
            let dragged = DraggedTab {
                workspace: s.selected_workspace.clone(),
                pane: main,
                tab: ExplorerTab::Slot(agent(id)),
            };
            s.drop_tab(&dragged, EXPLORER_PANE, DropAt::Pane);
        }
        assert!(matches!(
            s.selected_workspace_tabs(),
            [Slot::Other(WorkspaceTab::NewTab { .. })]
        ));
        let slots = &s.selected_workspace_layout().unwrap().explorer.slots;
        assert_eq!(*slots, [agent("agent-claude"), agent("agent-review")]);
    }

    #[test]
    fn tabs_stay_out_of_where_they_cannot_be() {
        let mut s = State::default();
        crate::state::open_workspace_tab(&mut s, WorkspaceTab::Setup);
        let main = s.focused_pane_id().unwrap();
        let setup = DraggedTab {
            workspace: s.selected_workspace.clone(),
            pane: main,
            tab: ExplorerTab::Slot(Slot::Other(WorkspaceTab::Setup)),
        };
        assert!(!s.accepts_tab(&setup, EXPLORER_PANE));
        assert!(s.accepts_tab(&setup, main));
        let files = DraggedTab {
            pane: EXPLORER_PANE,
            tab: Files,
            ..setup.clone()
        };
        assert!(!s.accepts_tab(&files, main));
        assert!(s.accepts_tab(&files, EXPLORER_PANE));
        // One of another workspace.
        let other = DraggedTab {
            workspace: "other".into(),
            tab: ExplorerTab::Slot(agent("agent-claude")),
            ..setup
        };
        assert!(!s.accepts_tab(&other, main));
    }

    #[test]
    fn a_tab_dropped_at_a_side_gets_its_own_pane() {
        let mut rt = runtime(State::default());
        let ([x, y, w, h], _) = rt.presented("pane-0-drop-target").unwrap();
        let (from_x, from_y) = center(&rt, "tab-agent-review");
        rt.pointer_down(from_x, from_y);
        rt.pointer_move(x + 20., y + h / 2.);
        rt.frame(0.1);
        rt.frame(0.1);
        let ([px, _, pw, _], _) = rt.presented("split-drop-preview").unwrap();
        assert!((px - x).abs() < 1. && (pw - w / 2.).abs() < 1.);
        rt.pointer_up(x + 20., y + h / 2.);
        rt.frame(0.1);
        assert!(rt.find("split-drop-preview").is_none());
        let layout = rt.state.selected_workspace_layout().unwrap();
        let panes: Vec<_> = layout.panes().map(|(pane, _)| pane.slots.clone()).collect();
        assert_eq!(panes, [[agent("agent-review")], [agent("agent-claude")]]);
        assert_eq!(rt.state.selected_agent, "agent-review");
    }

    #[test]
    fn closing_an_agent_in_the_explorer_archives_it() {
        let mut s = State::default();
        s.set_explorer_open(true);
        let dragged = DraggedTab {
            workspace: s.selected_workspace.clone(),
            pane: s.focused_pane_id().unwrap(),
            tab: ExplorerTab::Slot(agent("agent-review")),
        };
        s.drop_tab(&dragged, EXPLORER_PANE, DropAt::Strip(Some(Files)));
        assert_eq!(s.explorer_tabs(), [dragged.tab.clone(), Files, Changes]);
        s.request_explorer_tabs_close(vec![dragged.tab], None);
        assert_eq!(s.explorer_tabs(), [Files, Changes]);
        assert_eq!(s.explorer_tab(), Files);
        assert_eq!(s.selected_agent, "agent-claude");
        assert_eq!(s.selected_workspace_tabs(), [agent("agent-claude")]);
    }

    #[test]
    fn one_more_tab_of_the_pull_request_leaves_that_of_the_explorer() {
        let mut state = State::default();
        for ws in &mut state.workspaces {
            ws.pull_request = Some(crate::state::mock_pull_request(12));
        }
        state.set_explorer_open(true);
        state.select_explorer_tab(ExplorerTab::PullRequest);
        let another = WorkspaceTab::PullRequest.with_copy(1);
        crate::state::open_workspace_tab(&mut state, another);
        assert!(state.pull_request_in_main());
        assert!(state.explorer_tabs().contains(&ExplorerTab::PullRequest));
        state.select_explorer_tab(Files);
        state.open_pull_request(false);
        assert_eq!(state.explorer_tab(), ExplorerTab::PullRequest);
    }

    #[test]
    fn a_new_tab_of_the_changes_does_not_list_the_commits() {
        let mut state = State::default();
        state.set_explorer_open(true);
        state.select_explorer_tab(Changes);
        state.toggle_commits();
        state.request_explorer_tabs_close(vec![Changes], None);
        assert!(!state.commits_open());
        // The closed one is as it was.
        assert!(crate::closed_tabs::reopen(&mut state));
        assert!(state.commits_open());
        state.request_explorer_tabs_close(vec![Changes], None);
        state.launch_explorer_tab(Changes);
        assert_eq!(state.explorer_tab(), Changes);
        assert!(!state.commits_open());
    }

    #[test]
    fn the_middle_of_a_dragged_tab_tells_where_it_drops() {
        let mut rt = runtime(State::default());
        let ([x, y, w, h], _) = rt.presented("explorer-tab-files").unwrap();
        // The handle of the Explorer is before that.
        let (from, at) = (x + 14., y + h / 2.);
        let to = center(&rt, "explorer-tab-changes").0 - 4.;
        rt.pointer_down(from, at);
        rt.pointer_move(to, at);
        rt.frame(0.1);
        assert!(w / 2. > 18.);
        rt.pointer_up(to, at);
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes, Files]);

        // Nothing splits while that is outside of the pane.
        let ([x, y, w, h], _) = rt.presented("pane-0-drop-target").unwrap();
        let ([tab_x, tab_y, _, tab_h], _) = rt.presented("tab-agent-review").unwrap();
        let to = (x + w - 4., y + h / 2.);
        rt.pointer_down(tab_x + 4., tab_y + tab_h / 2.);
        rt.pointer_move(to.0, to.1);
        rt.frame(0.1);
        rt.frame(0.1);
        assert!(rt.find("split-drop-preview").is_none());
        rt.pointer_up(to.0, to.1);
        rt.frame(0.1);
        assert!(!rt.state.selected_workspace_layout().unwrap().is_split());
    }
}
