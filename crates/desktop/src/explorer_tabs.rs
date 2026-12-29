//! The Explorer's tabs. They open, close and reorder like a workspace's own (upstream
//! `explorer-sidebar/dock`), but stay in the Explorer.
use crate::bridge::BridgeCommand;
use crate::closed_tabs::{self, ClosedTab};
use crate::explorer::ExplorerTab;
use crate::state::{PluginPanelTarget, State};

/// What a workspace's Explorer has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExplorerTabs {
    pub(crate) tabs: Vec<ExplorerTab>,
    pub(crate) selected: Option<ExplorerTab>,
}

impl Default for ExplorerTabs {
    fn default() -> Self {
        Self {
            tabs: vec![ExplorerTab::Files, ExplorerTab::Changes],
            selected: Some(ExplorerTab::Files),
        }
    }
}

/// The menu and the drag of the Explorer's tabs, and what a close asks about.
#[derive(Default)]
pub(crate) struct ExplorerTabActions {
    pub(crate) menu: Option<(String, ExplorerTab, rune::PointerPress)>,
    /// Workspace, source and drop target.
    pub(crate) drag: Option<(String, ExplorerTab, ExplorerTab)>,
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

impl State {
    fn explorer_strip_mut(&mut self) -> &mut ExplorerTabs {
        self.mark_layout_dirty();
        self.explorer_strips
            .entry(self.selected_workspace.clone())
            .or_default()
    }

    /// The tabs that the Explorer of the selected workspace shows. One of a plugin that is gone,
    /// or of a pull request that is not found, keeps its place for when it is back.
    pub(crate) fn explorer_tabs(&self) -> Vec<ExplorerTab> {
        let tabs = match self.explorer_strips.get(&self.selected_workspace) {
            Some(strip) => strip.tabs.clone(),
            None => ExplorerTabs::default().tabs,
        };
        let shown = |tab: &ExplorerTab| match tab {
            ExplorerTab::Launcher => false,
            ExplorerTab::Files | ExplorerTab::Changes => true,
            ExplorerTab::PullRequest => {
                self.selected_pull_request().is_some() && !self.pull_request_in_main()
            }
            // Agent panels only get a tree after we request their exact target.
            ExplorerTab::Plugin {
                agent_id: Some(_), ..
            } => true,
            ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id: None,
            } => self
                .plugin_panel(plugin_id, panel_id, None, "explorer")
                .is_some(),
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
        let selected = match self.explorer_strips.get(&self.selected_workspace) {
            Some(strip) => strip.selected.clone(),
            None => ExplorerTabs::default().selected,
        };
        selected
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
                }),
        );
        launches
    }

    pub(crate) fn launch_explorer_tab(&mut self, tab: ExplorerTab) {
        self.open_menu = None;
        // It is never both in the Explorer and beside it.
        if tab == ExplorerTab::PullRequest && self.pull_request_in_main() {
            self.open_pull_request(self.narrow_window.get() == Some(true));
        } else {
            self.select_explorer_tab(tab);
        }
    }

    pub(crate) fn select_explorer_tab(&mut self, tab: ExplorerTab) {
        self.explorer_model_mut().menu = None;
        let strip = self.explorer_strip_mut();
        if !strip.tabs.contains(&tab) {
            strip.tabs.push(tab.clone());
        }
        strip.selected = Some(tab);
        self.ensure_explorer_root();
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
            self.explorer_open = true;
        }
        self.select_explorer_tab(tab);
    }

    /// Moves a tab to the place of another.
    pub(crate) fn move_explorer_tab(&mut self, tab: &ExplorerTab, target: &ExplorerTab) {
        let strip = self.explorer_strip_mut();
        let place = |tab: &ExplorerTab| strip.tabs.iter().position(|open| open == tab);
        if let (Some(from), Some(to)) = (place(tab), place(target)) {
            let moved = strip.tabs.remove(from);
            strip.tabs.insert(to, moved);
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
                } => self.plugin_panel(plugin_id, panel_id, agent_id.as_deref(), "explorer"),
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
        if together.is_some() || self.modified_explorer_tabs(&tabs).next().is_some() {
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

    /// Closing the last tab closes the Explorer too.
    fn close_explorer_tabs(&mut self, closed: &[ExplorerTab]) {
        let selected = self.explorer_tab();
        let order = self.explorer_tabs();
        let remembered = |tabs: &[ExplorerTab]| -> Vec<_> {
            tabs.iter().cloned().map(ClosedTab::Explorer).collect()
        };
        closed_tabs::remember(self, 0, &remembered(&order), &remembered(closed), &[]);
        let next = order.iter().position(|tab| *tab == selected).and_then(|i| {
            let mut near = order[i..].iter().chain(order[..i].iter().rev());
            near.find(|tab| !closed.contains(tab)).cloned()
        });
        let strip = self.explorer_strip_mut();
        strip.tabs.retain(|tab| !closed.contains(tab));
        strip.selected = next.clone();
        for tab in closed {
            let ExplorerTab::Plugin {
                plugin_id,
                panel_id,
                agent_id,
            } = tab
            else {
                continue;
            };
            let target = PluginPanelTarget {
                panel_id: panel_id.clone(),
                agent_id: agent_id.clone(),
            };
            crate::plugin_view::forget_text_inputs(self, plugin_id, &target, "explorer");
            if let Some(commands) = &self.bridge_commands {
                let tab =
                    crate::plugin_panel::panel_tab(&target, "explorer", &self.selected_workspace);
                let _ = commands.send(BridgeCommand::PluginPanelTabClosed {
                    plugin_id: plugin_id.clone(),
                    tab,
                });
            }
        }
        if next.is_none() && self.explorer_open {
            self.toggle_explorer();
        } else {
            self.ensure_explorer_root();
            self.notify_plugin_workspace();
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
        state.explorer_open = true;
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
        state.explorer_open = true;
        for narrow in [false, true] {
            state.narrow_window.set(Some(narrow));
            state.launch_explorer_tab(ExplorerTab::PullRequest);
            assert!(state.pull_request_in_main());
            assert_eq!(state.explorer_open, !narrow);
        }
    }

    #[test]
    fn tabs_reorder_close_and_open_again() {
        let mut rt = runtime(State::default());
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes]);
        assert!(rt.find("explorer-tab-files-close").is_none());
        let (x, y) = center(&rt, "explorer-tab-files");
        let (to, _) = center(&rt, "explorer-tab-changes");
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
        assert!(!rt.state.explorer_open);
        rt.state.toggle_explorer();
        rt.frame(1.);
        assert_eq!(rt.state.explorer_tab(), Launcher);
        rt.click("explorer-launch-tab-changes");
        rt.frame(0.1);
        assert_eq!(rt.state.explorer_tabs(), [Changes]);

        rt.state.explorer_open = false;
        assert!(closed_tabs::reopen(&mut rt.state));
        assert!(rt.state.explorer_open);
        assert_eq!(rt.state.explorer_tabs(), [Files, Changes]);
        // The tab of the changes is open again already.
        assert!(!closed_tabs::reopen(&mut rt.state));
    }
}
