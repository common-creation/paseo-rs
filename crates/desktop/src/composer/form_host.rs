//! Creates the New workspace form's workspace on another host: the form and what is typed in it
//! move there.
use super::{ComposerDraftKey, ForkProject, set_form_project, workspace_form_mut};
use crate::sidebar_actions::{new_workspace_in, no_project, supports_no_project};
use crate::sidebar_model::ProjectInfo;
use crate::state::{ActiveTab, Page, State, WorkspaceTab, displayed_host_id, select_host};

/// A form whose project the new host has yet to name.
#[derive(Debug)]
pub(crate) struct Unplaced {
    key: ComposerDraftKey,
    /// The project on the host it left: its id and its key across hosts.
    project: (String, String),
    /// The user wants none, although that host had some.
    without: bool,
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
    });
    place(state);
}

/// Chooses the project of a moved form once those of its host are known: the same one, else the
/// first (upstream `reconcileProjectSelection`).
pub(crate) fn place(state: &mut State) {
    if !state.projects_loaded {
        return;
    }
    let Some(unplaced) = state.compose.unplaced.take() else {
        return;
    };
    let key = unplaced.key.clone();
    if workspace_form_mut(state, &key).is_none() {
        return;
    }
    let (id, shared) = &unplaced.project;
    let none = supports_no_project(state).then(no_project);
    let known = || state.projects.iter();
    let same = known()
        .find(|p| p.id == *id)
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

/// Goes on with a project that was just added: in the form in use, else in one of its own.
pub(crate) fn project_added(state: &mut State, project: ProjectInfo) {
    let creating = |key: &ComposerDraftKey| state.compose.creating.contains_key(key);
    let key = state.workspace_composer_key().filter(|key| !creating(key));
    match key.filter(|_| shown(state)) {
        Some(key) => {
            state.compose.unplaced.take_if(|old| old.key == key);
            set_form_project(state, &key, &project);
        }
        None => new_workspace_in(state, project),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeCommand;
    use crate::state::{
        ConnectionStatus, ServerInfoRole, ServerInfoView, ShellMenu, Workspace, apply_server_info,
        finish_host_switch, sample_connected_hosts,
    };
    use rune::{Env, Key, KeyEvent, Mods, Runtime};
    use std::sync::mpsc::{Receiver, channel};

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
}
