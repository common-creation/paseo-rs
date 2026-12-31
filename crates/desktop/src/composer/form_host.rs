//! Creates the New workspace form's workspace on another host: the form and what is typed in it
//! move there.
use super::{ComposerDraftKey, ForkProject, set_form_project, workspace_form_mut};
use crate::bridge::BridgeCommand;
use crate::sidebar_actions::{new_workspace_in, new_workspace_on, no_project, supports_no_project};
use crate::sidebar_model::ProjectInfo;
use crate::state::{
    ActiveTab, Onboarding, Page, State, WorkspaceTab, displayed_host_id, select_host,
    send_host_command,
};

/// A form whose project the new host has yet to name.
#[derive(Debug)]
pub(crate) struct Unplaced {
    key: ComposerDraftKey,
    /// The project on the host it left: its id and its key across hosts.
    project: (String, String),
    /// The user wants none, although that host had some.
    without: bool,
    /// The project it moves for, and the host that has it.
    added: Option<(String, ProjectInfo)>,
}

/// The New workspace form in use.
pub(crate) fn shown(state: &State) -> bool {
    state.page == Page::Workspace
        && state.remote_agent.is_none()
        && matches!(
            state.active_tab,
            ActiveTab::Other(WorkspaceTab::NewWorkspace { .. })
        )
}

pub(crate) fn is_unplaced(state: &State, key: &ComposerDraftKey) -> bool {
    let unplaced = state.compose.unplaced.as_ref();
    unplaced.is_some_and(|unplaced| unplaced.key == *key)
}

pub(crate) fn choose_host(state: &mut State, key: &ComposerDraftKey, server_id: &str) {
    move_form(state, key, server_id, None);
}

fn move_form(
    state: &mut State,
    key: &ComposerDraftKey,
    server_id: &str,
    added: Option<ProjectInfo>,
) {
    if displayed_host_id(state) == server_id || state.compose.creating.contains_key(key) {
        return;
    }
    let Some(form) = workspace_form_mut(state, key) else {
        return;
    };
    let id = form.project.id.clone();
    let mut without = id.is_empty() && !state.projects.is_empty();
    let shared = state.projects.iter().find(|project| project.id == id);
    let shared = shared.map_or_else(String::new, |project| project.view_key.clone());
    let mut project = (id, shared);
    if let Some(unplaced) = state.compose.unplaced.take_if(|old| old.key == *key) {
        (project, without) = (unplaced.project, unplaced.without);
    }
    let editor = state.composer_editor_snapshot(key);
    select_host(state, server_id);
    if displayed_host_id(state) != server_id {
        return;
    }
    let mut draft = state.compose.drafts.remove(key);
    if let Some(setup) = draft.as_mut().and_then(|draft| draft.fork.as_mut()) {
        setup.cwd.clear();
        if let Some(form) = &mut setup.new_workspace {
            form.project = ForkProject::from(no_project());
        }
    }
    let attachments = state.compose.attachments.remove(key);
    let target = state.compose.launch_targets.remove(key);
    state.clear_composer_draft(key);
    state.compose.forget_draft(key);
    state.leave_workspace();
    crate::state::open_draft_tab(state, draft);
    let Some(key) = state.workspace_composer_key() else {
        return;
    };
    state.set_composer_text(&key, editor.text.clone());
    *state.composer_mut_for(&key) = editor;
    if let Some(target) = target {
        state.compose.launch_targets.insert(key.clone(), target);
    }
    if let Some(attachments) = attachments {
        state.compose.attachments.insert(key.clone(), attachments);
    }
    state.compose.unplaced = Some(Unplaced {
        key,
        project,
        without,
        added: added.map(|project| (server_id.to_owned(), project)),
    });
    place(state);
}

/// Chooses the project of a moved form once those of its host are known: the same one, else the
/// first (upstream `reconcileProjectSelection`).
pub(crate) fn place(state: &mut State) {
    if !state.projects_loaded {
        return;
    }
    // Until the switch is confirmed, the projects may still be those of the host it left.
    let switching = state.pending_host_switch.is_some();
    let ready = |unplaced: &mut Unplaced| !switching || unplaced.added.is_none();
    let Some(unplaced) = state.compose.unplaced.take_if(ready) else {
        return;
    };
    let key = unplaced.key.clone();
    if workspace_form_mut(state, &key).is_none() {
        return;
    }
    let (id, shared) = &unplaced.project;
    let none = supports_no_project(state).then(no_project);
    let known = || state.projects.iter();
    // The form is back on the host it left if the switch failed.
    let displayed = displayed_host_id(state);
    let added = unplaced.added.as_ref();
    let added = added.filter(|(server_id, _)| *server_id == displayed);
    let id = added.map_or(id, |(_, project)| &project.id);
    let same = known()
        .find(|p| p.id == *id)
        // The host may have yet to list what was just added to it.
        .or(added.map(|(_, project)| project))
        .or_else(|| known().find(|p| !shared.is_empty() && p.view_key == *shared));
    let found = match same {
        None if unplaced.without && none.is_some() => none,
        same => same.or_else(|| known().next()).cloned().or(none),
    };
    match found {
        Some(found) => set_form_project(state, &key, &found),
        None => state.compose.unplaced = Some(unplaced),
    }
}

/// The form in use, unless it is creating its workspace already.
fn in_use(state: &State) -> Option<ComposerDraftKey> {
    let key = state.workspace_composer_key().filter(|_| shown(state))?;
    (!state.compose.creating.contains_key(&key)).then_some(key)
}

/// Goes on with a project that was just added: in the form in use, else in one of its own.
pub(crate) fn project_added(state: &mut State, project: ProjectInfo) {
    match in_use(state) {
        Some(key) => {
            state.compose.unplaced.take_if(|old| old.key == key);
            set_form_project(state, &key, &project);
        }
        None => new_workspace_in(state, project),
    }
}

/// [`project_added`] on a host that is not displayed, which it switches to.
pub(crate) fn project_added_on(state: &mut State, server_id: &str, project: ProjectInfo) {
    let command = BridgeCommand::FetchHostWorkspaceDirectory {
        server_id: server_id.to_owned(),
    };
    send_host_command(state, command);
    let id = project.id.clone();
    match in_use(state) {
        Some(key) => move_form(state, &key, server_id, Some(project)),
        None => new_workspace_on(state, server_id, project),
    }
    if displayed_host_id(state) == server_id {
        state.expanded_groups.insert(id);
        // Setup is about the host that was left, and covers the form.
        if !matches!(state.onboarding, Onboarding::Pending | Onboarding::Hidden) {
            state.complete_onboarding();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{BridgeEvent, ConnectListen};
    use crate::state::{
        ConnectionStatus, ServerInfoRole, ServerInfoView, ShellMenu, Workspace, WorkspaceTabSlot,
        apply_server_info, finish_host_switch, open_workspace_tab, sample_connected_hosts,
    };
    use rune::{Env, Key, KeyEvent, Mods, Runtime};
    use std::sync::mpsc::{Receiver, Sender, channel};

    fn project(id: &str, view_key: &str) -> ProjectInfo {
        ProjectInfo {
            id: id.into(),
            name: id.into(),
            root_path: format!("/{id}"),
            view_key: view_key.into(),
            non_git: false,
        }
    }

    /// The form of a project, with something typed in it, and the id of another host.
    fn form() -> (Runtime<State>, Receiver<BridgeCommand>, String) {
        let (commands, received) = channel();
        let mut state = State::default();
        state.live_mode = true;
        state.bridge_commands = Some(commands);
        state.connection = ConnectionStatus::Connected {
            endpoint: "test".into(),
        };
        let info = ServerInfoView {
            server_id: "manager".into(),
            features: ["connectedHosts".into()].into(),
            ..Default::default()
        };
        apply_server_info(&mut state, info, ServerInfoRole::Manager);
        state.connected_hosts = sample_connected_hosts();
        let peer = state
            .connected_hosts
            .iter()
            .find_map(|host| host.server_id.as_option().cloned());
        state.replace_live_workspaces(vec![Workspace {
            id: "ws".into(),
            ..Default::default()
        }]);
        state.projects = vec![project("other", "o"), project("app", "remote:app")];
        state.projects_loaded = true;
        crate::sidebar_actions::new_workspace_in(&mut state, project("app", "remote:app"));
        state.selected_composer_mut().replace_text("Fix it");
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), Env::default());
        rt.on_key = crate::spec().on_key;
        rt.frame(0.016);
        (rt, received, peer.unwrap())
    }

    fn chosen(state: &State) -> &ForkProject {
        let key = state.workspace_composer_key().unwrap();
        let setup = state.compose.drafts[&key].fork.as_ref().unwrap();
        &setup.new_workspace.as_ref().unwrap().project
    }

    fn switch(rt: &mut Runtime<State>, received: &Receiver<BridgeCommand>, peer: &str) -> u64 {
        rt.click("new-workspace-host");
        rt.frame(0.016);
        let registration = |host: &&paseo_protocol::ConnectedHost| {
            host.server_id.as_option().is_some_and(|id| id == peer)
        };
        let hosts = &rt.state.connected_hosts;
        let id = hosts.iter().find(registration).unwrap();
        rt.click(&format!("settings-host-option-{}", id.registration_id));
        rt.frame(0.016);
        assert_eq!(displayed_host_id(&rt.state), peer);
        let request = received.try_iter().find_map(|command| match command {
            BridgeCommand::SelectHost { request_id, .. } => Some(request_id),
            _ => None,
        });
        request.unwrap()
    }

    #[test]
    fn the_form_moves_to_another_host_with_what_was_typed() {
        for (projects, placed) in [
            // Hosts name the same project differently.
            (vec![project("x", "x"), project("p1", "remote:app")], "p1"),
            (vec![project("x", "x")], "x"),
        ] {
            let (mut rt, received, peer) = form();
            switch(&mut rt, &received, &peer);
            assert!(rt.find("new-workspace-host").is_some());
            assert_eq!(rt.state.composer.text, "Fix it");
            assert!(!crate::composer::can_send(&rt.state));
            // The workspaces and projects of the host arrive.
            rt.update(move |state, _| {
                state.replace_live_workspaces(vec![Workspace {
                    id: "theirs".into(),
                    ..Default::default()
                }]);
                state.projects = projects.clone();
                state.projects_loaded = true;
                place(state);
            });
            rt.frame(0.016);
            assert_eq!(chosen(&rt.state).id, placed);
            assert_eq!(rt.state.composer.text, "Fix it");
            assert!(crate::composer::can_send(&rt.state));
        }
    }

    #[test]
    fn a_host_that_cannot_be_reached_leaves_the_form_where_it_was() {
        let (mut rt, received, peer) = form();
        let request = switch(&mut rt, &received, &peer);
        rt.update(move |state, _| finish_host_switch(state, request, false, None));
        rt.frame(0.016);
        assert_eq!(displayed_host_id(&rt.state), "manager");
        assert!(rt.find("new-workspace-host").is_some());
        assert_eq!(chosen(&rt.state).id, "app");
        assert_eq!(rt.state.composer.text, "Fix it");
    }

    #[test]
    fn the_form_moves_to_the_host_of_an_added_project() {
        let (mut rt, received, peer) = form();
        let server_id = peer.clone();
        rt.update(move |state, _| project_added_on(state, &server_id, project("new", "n")));
        rt.frame(0.016);
        let commands: Vec<_> = received.try_iter().collect();
        assert!(commands.iter().any(|command| matches!(command,
            BridgeCommand::FetchHostWorkspaceDirectory { server_id } if *server_id == peer)));
        assert_eq!(displayed_host_id(&rt.state), peer);
        let request = commands.iter().find_map(|command| match command {
            BridgeCommand::SelectHost { request_id, .. } => Some(*request_id),
            _ => None,
        });
        rt.update(move |state, _| finish_host_switch(state, request.unwrap(), true, Some(peer)));
        // The host has yet to list the project.
        projects_arrive(&mut rt, &[project("x", "x")]);
        rt.frame(0.016);
        assert_eq!(chosen(&rt.state).id, "new");
        assert_eq!(rt.state.composer.text, "Fix it");
        assert!(rt.state.expanded_groups.contains("new"));
    }

    /// The projects of the displayed host arrive.
    fn projects_arrive(rt: &mut Runtime<State>, projects: &[ProjectInfo]) {
        let projects = projects.to_vec();
        rt.update(move |state, _| {
            state.projects = projects;
            state.projects_loaded = true;
            place(state);
        });
    }

    /// The form, on its way to the host of an added project, and the request to switch.
    fn following() -> (Runtime<State>, u64) {
        let (mut rt, received, peer) = form();
        rt.update(move |state, _| project_added_on(state, &peer, project("new", "n")));
        let request = received.try_iter().find_map(|command| match command {
            BridgeCommand::SelectHost { request_id, .. } => Some(request_id),
            _ => None,
        });
        (rt, request.unwrap())
    }

    #[test]
    fn a_form_that_could_not_follow_an_added_project_keeps_its_own() {
        // The host it leaves may still report its projects.
        for late in [false, true] {
            let (mut rt, request) = following();
            if late {
                let own = [project("other", "o"), project("app", "remote:app")];
                projects_arrive(&mut rt, &own);
                assert!(rt.state.compose.unplaced.is_some());
            }
            rt.update(move |state, _| finish_host_switch(state, request, false, None));
            rt.frame(0.016);
            assert_eq!(displayed_host_id(&rt.state), "manager");
            assert!(rt.state.compose.unplaced.is_none());
            assert_eq!(chosen(&rt.state).id, "app");
            assert_eq!(rt.state.composer.text, "Fix it");
        }
    }

    #[test]
    fn an_added_project_is_placed_once_its_host_is_confirmed() {
        let (mut rt, request) = following();
        projects_arrive(&mut rt, &[project("app", "remote:app")]);
        let peer = Some(displayed_host_id(&rt.state));
        rt.update(move |state, _| finish_host_switch(state, request, true, peer));
        projects_arrive(&mut rt, &[project("x", "x")]);
        rt.frame(0.016);
        assert!(rt.state.compose.unplaced.is_none());
        assert_eq!(chosen(&rt.state).id, "new");
        assert_eq!(rt.state.composer.text, "Fix it");
    }

    #[test]
    fn the_shortcut_for_a_new_workspace_chooses_the_project_of_the_form() {
        let (mut rt, _received, _) = form();
        let key = rt.state.workspace_composer_key();
        let mac = cfg!(target_os = "macos");
        rt.key(KeyEvent {
            key: Key::Command('n'),
            mods: Mods {
                cmd: mac,
                ctrl: !mac,
                ..Default::default()
            },
        });
        rt.frame(0.016);
        assert_eq!(rt.state.open_menu, Some(ShellMenu::WorkspaceProject));
        assert_eq!(rt.state.workspace_composer_key(), key);
        assert_eq!(rt.state.composer.text, "Fix it");
    }

    #[test]
    fn an_added_project_is_chosen_in_the_form() {
        let (mut rt, _received, _) = form();
        rt.click("new-workspace-project");
        rt.frame(0.016);
        rt.click("new-workspace-project-add");
        assert!(rt.state.add_project_dialog.is_some());
        rt.update(|state, _| project_added(state, project("added", "")));
        assert_eq!(chosen(&rt.state).id, "added");
        assert_eq!(rt.state.composer.text, "Fix it");
    }

    #[test]
    fn no_project_goes_along_only_when_it_was_chosen() {
        for picked in [true, false] {
            let (mut rt, received, peer) = form();
            let features = [paseo_protocol::PROJECTLESS_WORKSPACES_FEATURE.to_owned()];
            let supported = features.clone();
            rt.update(move |state, _| {
                state
                    .server_info
                    .as_mut()
                    .unwrap()
                    .features
                    .extend(supported);
                let key = state.workspace_composer_key().unwrap();
                crate::composer::choose_project(state, &key, "");
                if !picked {
                    state.projects.clear();
                }
            });
            switch(&mut rt, &received, &peer);
            rt.update(move |state, _| {
                let info = state.server_info.get_or_insert_default();
                info.features.extend(features);
                state.projects = vec![project("x", "x")];
                state.projects_loaded = true;
                place(state);
            });
            assert_eq!(chosen(&rt.state).id, if picked { "" } else { "x" });
        }
    }

    #[test]
    fn the_host_menu_leads_to_adding_one() {
        let (mut rt, _received, _) = form();
        rt.click("new-workspace-host");
        rt.frame(0.016);
        rt.click("new-workspace-host-add");
        assert_eq!(rt.state.page, Page::Settings);
    }

    /// A [`form`] whose tabs are saved, fed the events of the bridge.
    struct Session {
        rt: Runtime<State>,
        events: Sender<BridgeEvent>,
        received: Receiver<BridgeCommand>,
        peer: String,
        _dir: tempfile::TempDir,
    }

    impl Session {
        fn new() -> Self {
            let (mut rt, received, peer) = form();
            let (events, incoming) = channel();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("desktop-layout.json");
            rt.update(move |state, _| {
                state.bridge_events = Some(incoming);
                state.set_layout_store_path(path);
                state.connect_layout("manager", "test");
            });
            let mut session = Self {
                rt,
                events,
                received,
                peer,
                _dir: dir,
            };
            session.lists("ws", &own_projects(), false);
            assert_eq!(session.rt.state.composer.text, "Fix it");
            session
        }

        fn deliver(&mut self, event: BridgeEvent) {
            self.events.send(event).unwrap();
            self.rt.update(|state, tx| {
                crate::live::poll(state, 0., tx);
            });
            self.rt.frame(0.016);
        }

        fn lists(&mut self, workspace: &str, projects: &[ProjectInfo], projects_first: bool) {
            let workspaces = vec![Workspace {
                id: workspace.into(),
                ..Default::default()
            }];
            let mut events = [
                BridgeEvent::Directory { workspaces },
                BridgeEvent::Projects {
                    projects: projects.to_vec(),
                },
            ];
            if projects_first {
                events.reverse();
            }
            for event in events {
                self.deliver(event);
            }
        }

        /// The bridge leaves the host it was on, and reports whether it reached the next one.
        fn switched(&mut self, reached: bool) {
            let request = self.received.try_iter().find_map(|command| match command {
                BridgeCommand::SelectHost { request_id, .. } => Some(request_id),
                _ => None,
            });
            self.deliver(BridgeEvent::ConnectionChanged(
                ConnectionStatus::Disconnected {
                    reason: "switching".into(),
                },
            ));
            self.deliver(BridgeEvent::SelectHostFinished {
                request_id: request.unwrap(),
                result: reached.then_some(()).ok_or_else(|| "unreachable".into()),
                active_host: reached.then(|| self.peer.clone()),
            });
        }

        /// The handshake of a host, up to its directory.
        fn connected(&mut self, server_id: &str) {
            let (role, features) = if server_id == "manager" {
                let features = ["connectedHosts".to_owned()].into();
                (ServerInfoRole::Manager, features)
            } else {
                (ServerInfoRole::Routed(server_id.into()), Default::default())
            };
            let info = ServerInfoView {
                server_id: server_id.into(),
                features,
                ..Default::default()
            };
            self.deliver(BridgeEvent::ServerInfo(info, role));
            self.deliver(BridgeEvent::ConnectionChanged(
                ConnectionStatus::Connected {
                    endpoint: "test".into(),
                },
            ));
            self.deliver(BridgeEvent::ServerIdentity {
                supports_rewind: false,
                agent_history_search: false,
                archived_agents_filter: false,
                server_id: server_id.into(),
                endpoint: "test".into(),
                connect_listen: ConnectListen::new("test"),
                local_daemon: false,
                home: std::env::temp_dir(),
            });
        }

        /// Goes to the peer: for a project added there, else by the form's own choice.
        fn leave(&mut self, added: bool) {
            let peer = self.peer.clone();
            self.rt.update(move |state, _| {
                if added {
                    project_added_on(state, &peer, project("new", "n"));
                } else {
                    let key = state.workspace_composer_key().unwrap();
                    choose_host(state, &key, &peer);
                }
            });
            self.rt.frame(0.016);
            assert_eq!(displayed_host_id(&self.rt.state), self.peer);
        }

        /// The form shows on its own, with the project and the text.
        fn assert_form(&self, project: &str, text: &str) {
            let state = &self.rt.state;
            assert!(state.standalone_form());
            assert!(self.rt.find("new-workspace-host").is_some());
            assert_eq!(chosen(state).id, project);
            assert_eq!(state.composer.text, text);
            let ActiveTab::Other(tab) = &state.active_tab else {
                panic!("the form is not shown");
            };
            assert_eq!(
                state.selected_workspace_tabs(),
                [WorkspaceTabSlot::Other(tab.clone())]
            );
        }
    }

    fn own_projects() -> [ProjectInfo; 2] {
        [project("other", "o"), project("app", "remote:app")]
    }

    #[test]
    fn the_form_outlives_the_handshake_of_the_host_it_moves_to() {
        for (added, placed) in [(true, "new"), (false, "p1")] {
            for text in ["Fix it", ""] {
                for projects_first in [false, true] {
                    let mut session = Session::new();
                    session.rt.update(move |state, _| {
                        state.selected_composer_mut().replace_text(text);
                    });
                    session.leave(added);
                    session.switched(true);
                    let peer = session.peer.clone();
                    session.connected(&peer);
                    let theirs = [project("x", "x"), project("p1", "remote:app")];
                    session.lists("theirs", &theirs, projects_first);
                    session.assert_form(placed, text);
                    // The host lists its workspaces again whenever they change.
                    session.lists("theirs", &theirs, projects_first);
                    session.assert_form(placed, text);
                }
            }
        }
    }

    #[test]
    fn the_form_returns_to_its_host_when_the_other_is_not_reached() {
        for added in [false, true] {
            for text in ["Fix it", ""] {
                let mut session = Session::new();
                session.rt.update(move |state, _| {
                    state.selected_composer_mut().replace_text(text);
                });
                session.leave(added);
                session.switched(false);
                assert_eq!(displayed_host_id(&session.rt.state), "manager");
                session.assert_form("app", text);
                session.connected("manager");
                session.lists("ws", &own_projects(), false);
                session.assert_form("app", text);
            }
        }
    }

    #[test]
    fn only_the_moved_form_follows_to_another_host() {
        for added in [false, true] {
            let mut session = Session::new();
            session.rt.update(|state, _| {
                // Tabs of the workspace, and two forms outside of it.
                let path = "/ws/a.rs".to_owned();
                open_workspace_tab(state, WorkspaceTab::File { path });
                state.open_browser_tab(Some("https://example.com/".into()));
                assert_eq!(state.browsers.len(), 1);
                state.leave_workspace();
                new_workspace_in(state, project("other", "o"));
                state.selected_composer_mut().replace_text("Stays behind");
                new_workspace_in(state, project("app", "remote:app"));
                state.selected_composer_mut().replace_text("Goes along");
                assert_eq!(state.selected_workspace_tabs().len(), 2);
            });
            session.leave(added);
            session.switched(true);
            let peer = session.peer.clone();
            session.connected(&peer);
            let state = &session.rt.state;
            assert!(state.workspace_tabs.keys().all(String::is_empty));
            assert!(state.files.is_empty() && state.browsers.is_empty());
            session.lists("theirs", &[project("p1", "remote:app")], false);
            session.assert_form(if added { "new" } else { "p1" }, "Goes along");
        }
    }

    #[test]
    fn an_added_project_opens_a_form_on_its_host_when_none_is_in_use() {
        for projects_first in [false, true] {
            let mut session = Session::new();
            session.rt.update(|state, _| {
                state.active_tab = ActiveTab::Agent;
                assert!(in_use(state).is_none());
            });
            session.leave(true);
            session.switched(true);
            let peer = session.peer.clone();
            session.connected(&peer);
            session.lists("theirs", &[project("x", "x")], projects_first);
            let state = &session.rt.state;
            assert!(shown(state));
            assert_eq!(chosen(state).id, "new");
            assert_eq!(state.composer.text, "");
            assert!(session.rt.find("new-workspace-host").is_some());
        }
    }
}
