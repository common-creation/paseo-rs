//! What the page of a new tab offers (upstream `workspace-tabs/launcher`).

use crate::state::{
    HistoryEntry, Page, PluginPanelEntry, State, WorkspaceTab, open_new_agent_tab,
    open_plugin_panel_tab, open_workspace_tab,
};
use crate::terminal::Profile;
use rune::Tx;

/// Upstream's limit of archived agents on the page.
pub(crate) const ARCHIVED_AGENTS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Agent,
    Terminal,
    Diff,
    Browser,
    PullRequest,
    Plugin(PluginPanelEntry),
    Profile(Profile),
    Archived(Box<HistoryEntry>),
}

impl Item {
    /// The key of its row, without the pane's.
    pub(crate) fn key(&self) -> String {
        let name = match self {
            Self::Agent => "agent".to_owned(),
            Self::Terminal => "terminal".to_owned(),
            Self::Diff => "diff".to_owned(),
            Self::Browser => "browser".to_owned(),
            Self::PullRequest => "pull-request".to_owned(),
            Self::Plugin(panel) => format!("plugin-{}-{}", panel.plugin_id, panel.panel_id),
            Self::Profile(profile) => format!("terminal-profile-{}", profile.id),
            Self::Archived(entry) => format!("archived-{}", entry.agent_id),
        };
        format!("workspace-new-tab-{name}")
    }

    /// Whether it cannot start now: one terminal of a workspace starts at a time.
    pub(crate) fn disabled(&self, state: &State) -> bool {
        matches!(self, Self::Terminal | Self::Profile(_))
            && state.terminals.creating(&state.selected_workspace)
    }

    pub(crate) fn open(&self, state: &mut State) {
        match self {
            Self::Agent => open_new_agent_tab(state),
            Self::Terminal => crate::terminal::create(state, None),
            Self::Diff => open_workspace_tab(state, WorkspaceTab::WorkingDiff),
            Self::Browser => state.open_browser_tab(None),
            Self::PullRequest => open_workspace_tab(state, WorkspaceTab::PullRequest),
            Self::Plugin(panel) => open_plugin_panel_tab(state, &panel.plugin_id, &panel.panel_id),
            Self::Profile(profile) => crate::terminal::create(state, Some(profile)),
            Self::Archived(entry) => crate::internal_link::open_archived(state, entry),
        }
    }
}

/// The tabs that the page opens, above the terminal profiles.
pub(crate) fn items(state: &State) -> Vec<Item> {
    let mut items = vec![Item::Agent, Item::Terminal];
    if state.shows_diffs() && state.narrow_window.get() != Some(true) {
        items.push(Item::Diff);
    }
    items.push(Item::Browser);
    if state.selected_pull_request().is_some() {
        items.push(Item::PullRequest);
    }
    items.extend(
        state
            .available_plugin_panels()
            .into_iter()
            .map(Item::Plugin),
    );
    items
}

pub(crate) fn profiles(state: &State) -> Vec<Item> {
    let profiles = crate::terminal::displayed_profiles(state);
    profiles.into_iter().map(Item::Profile).collect()
}

/// The latest archived agents of the workspace, and whether there are more of them.
pub(crate) fn archived(state: &State) -> (Vec<Item>, bool) {
    let mut agents = crate::command_center::archived::workspace_agents(state);
    let shown = agents.by_ref().take(ARCHIVED_AGENTS);
    let shown = shown.map(|entry| Item::Archived(Box::new(entry.clone())));
    (shown.collect(), agents.next().is_some())
}

/// Opens `item` in the place of the new tab whose page offers it.
pub(crate) fn launch(state: &mut State, new_tab: u32, item: &Item) {
    if !item.disabled(state) {
        state.launch_from(new_tab, |state| item.open(state));
    }
}

/// Gives the keys to the first row of a new tab that comes to the front.
pub(crate) fn poll_focus(state: &mut State, tx: &mut Tx) -> bool {
    let shown = state
        .active_new_tab()
        .filter(|_| state.page == Page::Workspace && state.remote_agent.is_none());
    if shown.is_none() {
        state.focused_new_tab = None;
        return false;
    }
    if state.focused_new_tab == shown || state.open_menu.is_some() || state.command_center.is_some()
    {
        return false;
    }
    state.focused_new_tab = shown;
    let pane = state
        .selected_workspace_layout()
        .filter(|layout| layout.is_split())
        .map(|layout| layout.focused_pane_id);
    tx.focus_when_shown(crate::view::pane_key(pane, &Item::Agent.key()), true);
    true
}

impl State {
    /// Whether the selected workspace is a git checkout, which has changes to show.
    pub(crate) fn shows_diffs(&self) -> bool {
        self.selected_workspace()
            .is_some_and(crate::state::Workspace::supports_worktrees)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ActiveTab, PaneDirection, WorkspaceTabSlot, open_new_tab};
    use rune::{Key, KeyEvent, Runtime};

    fn runtime(state: State) -> Runtime<State> {
        let app = crate::app(crate::spec());
        let mut rt = app.headless_runtime((1280., 800.), rune::Env::default());
        rt.state = state;
        rt.frame(0.);
        rt.frame(0.1);
        rt
    }

    fn focused(rt: &mut Runtime<State>) -> String {
        let focused = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let out = focused.clone();
        rt.update(move |_, tx| *out.borrow_mut() = tx.focused().unwrap_or_default().to_owned());
        focused.take()
    }

    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent::from(key));
        rt.frame(0.1);
    }

    fn entry(id: &str) -> HistoryEntry {
        HistoryEntry {
            archive: Some(crate::state::ArchiveMetadata {
                at: "2026-01-01T00:00:00Z".into(),
                name: None,
                project: String::new(),
                branch: None,
            }),
            has_workspace_placement: true,
            agent_id: id.into(),
            workspace_id: Some(State::default().selected_workspace),
            title: format!("Archived {id}"),
            provider: "claude".into(),
            status_label: String::new(),
            archived: true,
            cwd: String::new(),
            updated: String::new(),
        }
    }

    #[test]
    fn the_tab_bar_splits_and_maximizes_its_pane() {
        let mut rt = runtime(State::default());
        assert!(rt.find("maximize-pane").is_none());
        rt.click("pane-actions-button");
        rt.click("pane-actions-split-pane-right");
        rt.frame(0.1);
        assert!(rt.state.active_new_tab().is_some());
        assert!(rt.find("pane-1-workspace-new-tab-panel").is_some());

        // The buttons are about the pane that they are in.
        rt.click("pane-0-maximize-pane");
        rt.frame(0.1);
        assert!(rt.find("pane-1").is_none());
        rt.click("pane-0-maximize-pane");
        rt.frame(0.1);
        assert!(rt.find("pane-1").is_some());
        rt.click("pane-0-pane-actions-button");
        rt.click("pane-0-pane-actions-split-pane-down");
        let layout = rt.state.selected_workspace_layout().unwrap();
        assert_eq!(layout.panes().count(), 3);

        rt.update(|state, _| state.toggle_focus_mode());
        rt.frame(0.1);
        assert!(rt.find("pane-3-pane-actions-button").is_none());
    }

    #[test]
    fn the_first_row_has_the_keys_and_the_arrows_go_around() {
        let mut state = State::default();
        assert!(state.split_pane(PaneDirection::Right));
        let mut rt = runtime(state);
        assert_eq!(focused(&mut rt), "pane-1-workspace-new-tab-agent");
        press(&mut rt, Key::Up);
        assert_eq!(
            focused(&mut rt),
            "pane-1-workspace-new-tab-terminal-profile-pi"
        );
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        assert!(matches!(
            rt.state.selected_workspace_tabs(),
            [WorkspaceTabSlot::Other(WorkspaceTab::NewAgent { .. })]
        ));
    }

    #[test]
    fn what_opens_takes_the_place_of_the_new_tab() {
        let mut state = State::default();
        open_new_tab(&mut state);
        state.open_browser_tab(None);
        let tabs = state.selected_workspace_tabs().to_vec();
        let index = tabs.len() - 2;
        let WorkspaceTabSlot::Other(page) = &tabs[index] else {
            panic!("the new tab");
        };
        crate::state::select_workspace_tab(&mut state, page);
        let mut rt = runtime(state);
        rt.click("workspace-new-tab-browser");
        let now = rt.state.selected_workspace_tabs();
        assert_eq!(now.len(), tabs.len());
        assert_eq!(now[index + 1], tabs[index + 1]);
        assert!(matches!(
            &now[index],
            WorkspaceTabSlot::Other(tab @ WorkspaceTab::Browser { .. })
                if rt.state.active_tab == ActiveTab::Other(tab.clone())
        ));
    }

    #[test]
    fn a_tab_open_elsewhere_shows_there_and_the_new_tab_closes() {
        let mut state = State::default();
        open_workspace_tab(&mut state, WorkspaceTab::WorkingDiff);
        let tabs = state.selected_workspace_tabs().to_vec();
        assert!(state.split_pane(PaneDirection::Right));
        let page = state.active_new_tab().unwrap();
        launch(&mut state, page, &Item::Diff);
        assert_eq!(state.selected_workspace_tabs(), tabs);
        assert_eq!(
            state.active_tab,
            ActiveTab::Other(WorkspaceTab::WorkingDiff)
        );
        assert!(!state.selected_workspace_layout().unwrap().is_split());
    }

    #[test]
    fn three_archived_agents_show_and_open_in_place() {
        let mut state = State::default();
        let rows = ["a", "b", "c", "d"].map(entry).to_vec();
        crate::command_center::archived::set_workspace_agents(&mut state, rows);
        open_new_tab(&mut state);
        let tabs = state.selected_workspace_tabs().len();
        let mut rt = runtime(state);
        assert!(rt.find("workspace-new-tab-archived-c").is_some());
        assert!(rt.find("workspace-new-tab-archived-d").is_none());
        assert!(rt.find("workspace-new-tab-archived-show-all").is_some());
        rt.click("workspace-new-tab-archived-b");
        assert_eq!(rt.state.selected_workspace_tabs().len(), tabs);
        let archived = WorkspaceTab::ArchivedAgent {
            agent_id: "b".into(),
        };
        assert_eq!(rt.state.active_tab, ActiveTab::Other(archived));
    }
}
