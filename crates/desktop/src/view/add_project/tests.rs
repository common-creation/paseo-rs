use std::sync::mpsc::{Receiver, channel};

use rune::{Env, Ime, Runtime};

use super::*;
use crate::state::onboarding::Suggestion;
use crate::state::{
    HostWorkspaceDirectory, Onboarding, ServerInfoRole, ServerInfoView, Workspace,
    apply_server_info, sample_connected_hosts,
};

const MANAGER: &str = "manager";
const FEATURES: [&str; 6] = [
    "connectedHosts",
    "projectAdd",
    "stableProjectIdentity",
    "projectCreateDirectory",
    "projectGithubClone",
    "workspaceGithubRepositorySearch",
];

type Request = (String, Action, ProjectReply<Result<Response, String>>);

struct Dialog {
    rt: Runtime<State>,
    commands: Receiver<BridgeCommand>,
    /// Another host that is online.
    peer: String,
}

fn workspace(id: &str, root: &str) -> Workspace {
    Workspace {
        id: id.into(),
        project_root_path: root.into(),
        ..Default::default()
    }
}

fn project(id: &str) -> ProjectInfo {
    ProjectInfo {
        id: id.into(),
        name: id.into(),
        root_path: format!("/src/{id}"),
        view_key: format!("remote:{id}"),
        non_git: false,
    }
}

fn state(endpoint: &str) -> (State, Receiver<BridgeCommand>, String) {
    let (commands, received) = channel();
    let mut state = State::default();
    state.live_mode = true;
    state.bridge_commands = Some(commands);
    state.connection = ConnectionStatus::Connected {
        endpoint: endpoint.into(),
    };
    let info = ServerInfoView {
        server_id: MANAGER.into(),
        features: FEATURES.map(str::to_owned).into(),
        ..Default::default()
    };
    apply_server_info(&mut state, info, ServerInfoRole::Manager);
    state.connected_hosts = sample_connected_hosts();
    let peer = state.connected_hosts[0]
        .server_id
        .as_option()
        .cloned()
        .unwrap();
    let features = FEATURES.map(str::to_owned).into();
    state.remote_host_features.insert(peer.clone(), features);
    state.replace_live_workspaces(vec![
        workspace("a", "/src/alpha"),
        workspace("b", "/src/beta"),
        workspace("c", "/src/gamma"),
    ]);
    state.projects = vec![project("alpha")];
    state.projects_loaded = true;
    state.host_directories.insert(
        peer.clone(),
        HostWorkspaceDirectory {
            workspaces: vec![workspace("z", "/work/zeta")],
            ..Default::default()
        },
    );
    (state, received, peer)
}

impl Dialog {
    fn of((state, commands, peer): (State, Receiver<BridgeCommand>, String)) -> Self {
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), Env::default());
        rt.on_key = crate::spec().on_key;
        rt.frame(0.016);
        rt.update(|state, _| crate::sidebar_actions::add_project(state));
        let mut dialog = Self { rt, commands, peer };
        dialog.settle();
        dialog
    }

    fn open() -> Self {
        Self::of(state("127.0.0.1:6767"))
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.rt.update(|state, tx| {
                poll(state, tx);
            });
            self.rt.frame(0.016);
        }
    }

    fn click(&mut self, key: &str) {
        assert!(self.has(key), "{key} is not shown");
        self.rt.click(key);
        self.settle();
    }

    fn has(&self, key: &str) -> bool {
        self.rt.find(key).is_some()
    }

    fn press(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        self.settle();
    }

    fn command(&mut self, digit: char) {
        let mac = cfg!(target_os = "macos");
        self.rt.key(KeyEvent {
            key: Key::Command(digit),
            mods: Mods {
                cmd: true,
                logo: mac,
                ctrl: !mac,
                ..Default::default()
            },
        });
        self.settle();
    }

    fn type_text(&mut self, text: &str) {
        self.rt.paste(text);
        self.settle();
    }

    /// Waits until a search follows what was typed.
    fn search(&mut self) {
        std::thread::sleep(Duration::from_millis(260));
        self.settle();
    }

    fn choose_peer(&mut self) {
        self.click("add-project-host");
        self.click("settings-host-option-reg-online");
    }

    fn form(&self) -> &Form {
        self.rt.state.add_project_dialog.as_ref().unwrap()
    }

    fn shown(&self) -> Shown {
        shown(&self.rt.state, self.form()).unwrap()
    }

    fn active(&self) -> Option<String> {
        let shown = self.shown();
        shown.active.map(|index| shown.rows[index].id.clone())
    }

    fn sent(&self) -> Vec<Request> {
        let sent = self
            .commands
            .try_iter()
            .filter_map(|command| match command {
                BridgeCommand::HostAddProject {
                    server_id,
                    action,
                    reply,
                } => Some((server_id, action, reply)),
                _ => None,
            });
        sent.collect()
    }

    /// The only request sent since the last look.
    fn request(&self) -> Request {
        let mut sent = self.sent();
        let actions: Vec<_> = sent.iter().map(|(_, action, _)| action).collect();
        assert_eq!(sent.len(), 1, "{actions:?}");
        sent.remove(0)
    }
}

#[test]
fn a_project_goes_to_the_host_chosen_in_the_dialog() {
    let mut dialog = Dialog::open();
    assert_eq!(dialog.active().as_deref(), Some("/src/alpha"));
    dialog.choose_peer();
    assert!(!dialog.form().host_open);
    assert_eq!(dialog.active().as_deref(), Some("/work/zeta"));
    dialog.click("add-project-submit");
    let (host, action, _reply) = dialog.request();
    assert_eq!(host, dialog.peer);
    assert_eq!(action, Action::Add("/work/zeta".into()));
}

#[test]
fn the_host_is_only_a_choice_with_several_online() {
    assert!(Dialog::open().has("add-project-host"));
    let mut setup = state("127.0.0.1:6767");
    setup.0.connected_hosts.remove(0);
    assert!(!Dialog::of(setup).has("add-project-host"));
}

#[test]
fn another_host_keeps_what_was_typed_but_not_what_was_picked() {
    let mut dialog = Dialog::open();
    dialog.type_text("a");
    dialog.press(Key::Down);
    assert!(dialog.form().model.existing.selected_id.is_some());
    dialog.choose_peer();
    assert_eq!(dialog.form().model.existing.query.text, "a");
    assert!(dialog.form().model.existing.selected_id.is_none());
}

#[test]
fn the_hosts_can_be_chosen_with_the_keyboard() {
    let mut dialog = Dialog::open();
    dialog.click("add-project-host");
    assert!(crate::host_route::picker_open(&dialog.rt.state));
    dialog.press(Key::Escape);
    assert!(!dialog.form().host_open);
    dialog.click("add-project-host");
    dialog.press(Key::Down);
    dialog.press(Key::Enter);
    assert_eq!(dialog.form().model.host_id.as_ref(), Some(&dialog.peer));
    assert!(dialog.sent().is_empty());
}

#[test]
fn closing_the_hosts_gives_focus_back() {
    let mut dialog = Dialog::open();
    let focus = |dialog: &mut Dialog| {
        let mut within = (false, false);
        dialog.rt.update(|_, tx| {
            within = (tx.focus_within("add-project-host"), tx.focus_within(INPUT));
        });
        within
    };
    dialog.click("add-project-host");
    dialog.press(Key::Escape);
    assert_eq!(focus(&mut dialog), (true, false));
    dialog.choose_peer();
    assert_eq!(focus(&mut dialog), (true, false));

    // The choice goes once only one host is left to choose.
    dialog.click("add-project-host");
    dialog.rt.update(|state, _| {
        state.connected_hosts[0].status = paseo_protocol::HostStatus::Offline;
    });
    dialog.settle();
    dialog.click("settings-host-option-self");
    assert!(!dialog.has("add-project-host"));
    assert_eq!(focus(&mut dialog), (false, true));
}

#[test]
fn nothing_is_added_to_a_host_that_went_offline() {
    let mut dialog = Dialog::open();
    dialog.choose_peer();
    dialog.rt.update(|state, _| {
        state.connected_hosts[0].status = paseo_protocol::HostStatus::Offline;
    });
    dialog.settle();
    assert_eq!(dialog.form().model.host_id.as_ref(), Some(&dialog.peer));
    assert!(dialog.has("add-project-error"));
    assert!(dialog.shown().action.is_none());
    dialog.press(Key::Enter);
    assert!(dialog.sent().is_empty());
}

#[test]
fn without_a_host_the_dialog_offers_to_add_one() {
    let mut setup = state("127.0.0.1:6767");
    setup.0.connection = ConnectionStatus::Disconnected {
        reason: "gone".into(),
    };
    let mut dialog = Dialog::of(setup);
    assert!(dialog.has("add-project-no-hosts"));
    dialog.click("add-project-add-host");
    assert!(dialog.rt.state.add_project_dialog.is_none());
}

#[test]
fn nothing_can_be_changed_while_a_project_is_added() {
    let mut dialog = Dialog::open();
    dialog.press(Key::Enter);
    let (host, _, reply) = dialog.request();
    assert_eq!(host, MANAGER);
    assert!(dialog.has("add-project-submitting"));
    dialog.click("add-project-host");
    assert!(!dialog.form().host_open);
    dialog.command('2');
    assert!(dialog.form().model.tab == Tab::Existing);
    dialog.type_text("x");
    assert_eq!(dialog.form().model.existing.query.text, "");
    dialog.press(Key::Enter);
    assert!(dialog.sent().is_empty());

    reply.send(Err(String::new()));
    dialog.settle();
    let failure = tr(
        dialog.rt.state.settings.lang(),
        "プロジェクトを追加できません",
    );
    assert_eq!(dialog.form().model.failure(), Some(failure));
    assert!(dialog.has("add-project-error"));
    dialog.press(Key::Enter);
    assert_eq!(dialog.sent().len(), 1);
}

#[test]
fn an_answer_after_closing_is_dropped() {
    let mut dialog = Dialog::open();
    dialog.press(Key::Enter);
    let (_, _, reply) = dialog.request();
    dialog.click("add-project-close");
    assert!(dialog.rt.state.add_project_dialog.is_none());
    dialog
        .rt
        .update(|state, _| crate::sidebar_actions::add_project(state));
    reply.send(Ok(Response::Added(project("new"))));
    dialog.settle();
    assert!(!dialog.form().model.submitting());
    assert!(!dialog.has("new-workspace-form"));
}

#[test]
fn the_keys_choose_tabs_and_rows() {
    let mut dialog = Dialog::open();
    dialog.press(Key::Down);
    assert_eq!(dialog.active().as_deref(), Some("/src/beta"));
    dialog.press(Key::Up);
    dialog.press(Key::Up);
    assert_eq!(dialog.active().as_deref(), Some("/src/gamma"));
    dialog.command('2');
    assert!(dialog.form().model.tab == Tab::Clone);
    dialog.command('3');
    assert!(dialog.form().model.tab == Tab::NewFolder);
    // The field of each tab takes what is typed.
    dialog.type_text("app");
    assert_eq!(dialog.form().model.new_folder.name.text, "app");
    dialog.command('1');
    assert_eq!(dialog.active().as_deref(), Some("/src/gamma"));
    dialog.sent();
    dialog.press(Key::Enter);
    assert_eq!(dialog.request().1, Action::Add("/src/gamma".into()));
}

#[test]
fn enter_that_ends_a_composition_adds_nothing() {
    let mut dialog = Dialog::open();
    let preedit = Ime::Preedit("あ".into(), Some((0, 3)), Vec::new());
    dialog.rt.ime(preedit);
    dialog.settle();
    dialog.press(Key::Enter);
    dialog.press(Key::Down);
    assert!(dialog.sent().is_empty());
    assert!(dialog.form().model.existing.selected_id.is_none());
}

#[test]
fn enter_waits_for_the_rows_of_the_current_search() {
    let mut dialog = Dialog::open();
    dialog.type_text("one");
    dialog.search();
    let (_, action, reply) = dialog.request();
    assert_eq!(action, Action::Directories("one".into()));
    reply.send(Ok(Response::Directories(vec!["/found/one".into()])));
    dialog.settle();
    assert_eq!(dialog.active().as_deref(), Some("/found/one"));

    dialog.type_text("two");
    dialog.press(Key::Enter);
    assert!(dialog.sent().is_empty());
    dialog.search();
    let (_, action, reply) = dialog.request();
    assert_eq!(action, Action::Directories("onetwo".into()));
    dialog.press(Key::Enter);
    assert!(dialog.sent().is_empty());
    reply.send(Ok(Response::Directories(vec!["/found/onetwo".into()])));
    dialog.settle();
    dialog.press(Key::Enter);
    assert_eq!(dialog.request().1, Action::Add("/found/onetwo".into()));
}

/// Lets the time for an answer run out.
fn expire(asked: &mut Option<Asked>) {
    asked.as_mut().unwrap().due = Instant::now();
}

#[test]
fn a_search_without_an_answer_fails_and_can_be_repeated() {
    let mut dialog = Dialog::open();
    let lang = dialog.rt.state.settings.lang();
    dialog.type_text("one");
    dialog.search();
    let (_, _, late) = dialog.request();
    assert!(dialog.form().folders_asked.is_some());
    dialog.rt.update(|state, _| {
        expire(&mut state.add_project_dialog.as_mut().unwrap().folders_asked);
    });
    dialog.settle();
    assert!(dialog.form().folders_asked.is_none());
    let failure = tr(lang, "フォルダを検索できません");
    let error = |dialog: &Dialog| match dialog.shown().notice {
        Some(Notice::Error(error)) => Some(error),
        _ => None,
    };
    assert_eq!(error(&dialog).as_deref(), Some(failure));
    late.send(Ok(Response::Directories(vec!["/found/late".into()])));
    dialog.settle();
    assert_eq!(error(&dialog).as_deref(), Some(failure));
    assert!(dialog.sent().is_empty());

    dialog.type_text("two");
    dialog.search();
    let (_, action, reply) = dialog.request();
    assert_eq!(action, Action::Directories("onetwo".into()));
    reply.send(Ok(Response::Directories(vec!["/found/onetwo".into()])));
    dialog.settle();
    assert_eq!(error(&dialog), None);
    assert_eq!(dialog.active().as_deref(), Some("/found/onetwo"));

    dialog.command('2');
    dialog.request();
    dialog.rt.update(|state, _| {
        let form = state.add_project_dialog.as_mut().unwrap();
        expire(&mut form.repositories_asked);
    });
    dialog.settle();
    let failure = tr(lang, "GitHub を検索できません");
    assert_eq!(error(&dialog).as_deref(), Some(failure));
}

#[test]
fn a_host_found_too_old_closes_the_locations() {
    for tab in ['2', '3'] {
        let mut setup = state("127.0.0.1:6767");
        setup.0.remote_host_features.clear();
        let mut dialog = Dialog::of(setup);
        dialog.choose_peer();
        dialog.command(tab);
        dialog.click("add-project-location");
        dialog.type_text("/tmp/clones");
        dialog.search();
        let mut sent = dialog.sent();
        let (_, action, reply) = sent.pop().unwrap();
        assert_eq!(action, Action::Directories("/tmp/clones".into()));
        // Typed, but not searched for yet.
        dialog.type_text("/more");
        let before = dialog.shown().location;

        let peer = dialog.peer.clone();
        dialog.rt.update(move |state, _| {
            state.remote_host_features.insert(peer, Default::default());
        });
        dialog.settle();
        assert!(dialog.form().location.is_none());
        assert!(!dialog.has("add-project-location-search"));
        reply.send(Ok(Response::Directories(vec!["/tmp/clones/a".into()])));
        dialog.search();
        dialog.click("add-project-location");
        assert!(dialog.form().location.is_none());
        // A press on a row that was still drawn.
        dialog
            .rt
            .update(|state, tx| location::choose(state, "/tmp/clones".into(), tx));
        dialog.press(Key::Enter);
        assert_eq!(dialog.shown().location, before);
        assert!(dialog.sent().is_empty());
    }
}

#[test]
fn a_repository_is_cloned_into_the_chosen_location() {
    let mut dialog = Dialog::open();
    dialog.command('2');
    let (_, action, reply) = dialog.request();
    assert_eq!(action, Action::Search(String::new()));
    reply.send(Ok(Response::Repositories(vec![RepositoryMatch {
        name_with_owner: "acme/app".into(),
        clone_url: "https://github.com/acme/app.git".into(),
        description: None,
    }])));
    dialog.settle();
    dialog.click("add-project-location");
    dialog.type_text("/tmp/clones");
    dialog.search();
    dialog.sent();
    dialog.press(Key::Enter);
    assert!(dialog.form().location.is_none());
    assert_eq!(dialog.shown().destination, "/tmp/clones/app");
    dialog.press(Key::Enter);
    let (_, action, reply) = dialog.request();
    let Action::Clone {
        repo,
        target_directory,
        ..
    } = action
    else {
        panic!("not a clone");
    };
    assert_eq!(repo, "https://github.com/acme/app.git");
    assert_eq!(target_directory, "/tmp/clones");

    // The next project of the host goes there too.
    reply.send(Ok(Response::Added(project("app"))));
    dialog.settle();
    assert!(dialog.rt.state.add_project_dialog.is_none());
    dialog
        .rt
        .update(|state, _| crate::sidebar_actions::add_project(state));
    dialog.settle();
    dialog.command('3');
    assert_eq!(dialog.shown().location, "/tmp/clones");
    dialog.choose_peer();
    assert_ne!(dialog.shown().location, "/tmp/clones");
}

#[test]
fn escape_closes_the_locations_before_the_dialog() {
    let mut dialog = Dialog::open();
    dialog.command('3');
    dialog.click("add-project-location");
    assert!(dialog.has("add-project-location-search"));
    dialog.press(Key::Escape);
    assert!(dialog.form().location.is_none());
    dialog.press(Key::Escape);
    assert!(dialog.rt.state.add_project_dialog.is_none());
}

#[test]
fn a_folder_is_created_once_its_name_is_valid() {
    let mut dialog = Dialog::open();
    dialog.command('3');
    dialog.press(Key::Enter);
    assert!(!dialog.has("add-project-name-hint"));
    dialog.type_text("a/b");
    assert!(dialog.has("add-project-name-hint"));
    dialog.press(Key::Enter);
    assert!(dialog.sent().is_empty());
    dialog.rt.update(|state, _| {
        let form = state.add_project_dialog.as_mut().unwrap();
        form.model.new_folder.name = TextEdit::new("app");
    });
    dialog.settle();
    dialog.press(Key::Enter);
    let create = Action::Create {
        parent_path: "/src".into(),
        name: "app".into(),
    };
    assert_eq!(dialog.request().1, create);
}

#[test]
fn a_host_is_asked_for_its_features_once() {
    let mut setup = state("127.0.0.1:6767");
    setup.0.remote_host_features.clear();
    let mut dialog = Dialog::of(setup);
    let asked = |dialog: &Dialog| {
        let commands = dialog.commands.try_iter();
        commands
            .filter(|command| matches!(command, BridgeCommand::FetchRemoteSettings { .. }))
            .count()
    };
    asked(&dialog);
    dialog.choose_peer();
    dialog.settle();
    assert_eq!(asked(&dialog), 1);
    let peer = dialog.peer.clone();
    dialog.rt.update(move |state, _| {
        state.remote_host_features.insert(peer, Default::default());
    });
    dialog.settle();
    assert!(dialog.shown().outdated.is_some());
    assert!(dialog.shown().action.is_none());
}

#[test]
fn a_host_that_was_offline_is_asked_again_while_another_is_chosen() {
    use paseo_protocol::HostStatus;

    let mut setup = state("127.0.0.1:6767");
    setup.0.remote_host_features.clear();
    let mut dialog = Dialog::of(setup);
    dialog.choose_peer();
    dialog.click("add-project-host");
    dialog.press(Key::Up);
    dialog.press(Key::Enter);
    assert_eq!(dialog.form().model.host_id.as_deref(), Some(MANAGER));
    assert!(dialog.form().features_asked.contains(&dialog.peer));
    for status in [HostStatus::Offline, HostStatus::Online] {
        dialog
            .rt
            .update(move |state, _| state.connected_hosts[0].status = status);
        dialog.settle();
    }
    dialog.commands.try_iter().for_each(drop);
    dialog.choose_peer();
    let asked = dialog.commands.try_iter().any(|command| match command {
        BridgeCommand::FetchRemoteSettings { server_id } => server_id == dialog.peer,
        _ => false,
    });
    assert!(asked);
}

#[test]
fn only_the_host_of_this_computer_can_be_browsed() {
    let mut dialog = Dialog::open();
    assert!(dialog.has("add-project-browse"));
    dialog
        .rt
        .update(|state, _| browsed(state, MANAGER, "/picked"));
    assert_eq!(dialog.request().1, Action::Add("/picked".into()));

    let mut dialog = Dialog::open();
    dialog.choose_peer();
    assert!(!dialog.has("add-project-browse"));
    // The folder was chosen for the host before.
    dialog
        .rt
        .update(|state, _| browsed(state, MANAGER, "/picked"));
    assert!(dialog.sent().is_empty());
    assert!(!Dialog::of(state("daemon.example:6767")).has("add-project-browse"));
}

#[test]
fn a_project_of_the_displayed_host_opens_its_form() {
    let mut dialog = Dialog::open();
    dialog.press(Key::Enter);
    let (_, _, reply) = dialog.request();
    reply.send(Ok(Response::Added(project("new"))));
    dialog.settle();
    assert!(dialog.rt.state.add_project_dialog.is_none());
    assert!(dialog.has("new-workspace-form"));
    assert_eq!(displayed_host_id(&dialog.rt.state), MANAGER);
    assert!(dialog.rt.state.expanded_groups.contains("new"));
}

#[test]
fn a_project_of_another_host_switches_to_it() {
    let mut dialog = Dialog::open();
    dialog.choose_peer();
    dialog.click("add-project-submit");
    let (_, _, reply) = dialog.request();
    reply.send(Ok(Response::Added(project("new"))));
    dialog.settle();
    assert!(dialog.rt.state.add_project_dialog.is_none());
    assert_eq!(displayed_host_id(&dialog.rt.state), dialog.peer);
    // The form opens once the host is displayed.
    dialog.rt.update(|state, _| {
        state.directory_loaded = true;
        state.resolve_pending_host_workspace();
    });
    dialog.settle();
    assert!(dialog.has("new-workspace-form"));
    assert!(dialog.rt.state.expanded_groups.contains("new"));
}

/// Setup at its Projects step, with a folder of the manager that is checked.
fn onboarding() -> Dialog {
    let (mut state, received, peer) = state("127.0.0.1:6767");
    state.enter_onboarding_step(Onboarding::Projects);
    state.onboarding_setup.preview(vec![Suggestion {
        name: "local".into(),
        root: "/src/local".into(),
        last_activity: String::new(),
        preselected: true,
    }]);
    let dialog = Dialog::of((state, received, peer));
    assert!(dialog.has("onboarding-next"));
    dialog
}

#[test]
fn a_project_of_another_host_ends_setup() {
    let mut dialog = onboarding();
    dialog
        .rt
        .update(|state, _| state.add_checked_suggestions(false));
    dialog.choose_peer();
    dialog.click("add-project-submit");
    let (_, _, reply) = dialog.request();
    reply.send(Ok(Response::Added(project("new"))));
    dialog.settle();
    assert_eq!(dialog.rt.state.onboarding, Onboarding::Hidden);
    let prefs = &dialog.rt.state.prefs;
    assert!(prefs.get(crate::preferences::ONBOARDING_KEY).is_some());
    dialog.rt.update(|state, tx| {
        state.directory_loaded = true;
        state.resolve_pending_host_workspace();
        state.poll_onboarding(tx);
    });
    dialog.settle();
    assert!(dialog.has("new-workspace-form"));
    assert!(!dialog.has("onboarding-next"));
    // The folders of the manager are not for this host.
    assert!(!dialog.rt.state.onboarding_setup.is_adding());
    let sent = |command| matches!(command, BridgeCommand::AddProject { .. });
    assert!(!dialog.commands.try_iter().any(sent));
}

#[test]
fn a_project_of_the_displayed_host_goes_on_with_setup() {
    let mut dialog = onboarding();
    dialog.press(Key::Enter);
    let (_, _, reply) = dialog.request();
    reply.send(Ok(Response::Added(project("new"))));
    dialog.settle();
    assert_eq!(dialog.rt.state.onboarding, Onboarding::Projects);
    assert!(dialog.has("onboarding-next"));
}

#[test]
fn every_part_fits_the_dialog_in_both_languages() {
    for language in ["ja", "en"] {
        for scene in [scene, hosts_scene, clone_scene, new_folder_scene] {
            let mut state = State::default();
            scene(&mut state);
            state.settings.language = language.into();
            let mut rt = Runtime::new(state, crate::view, (1200., 800.), Env::default());
            rt.frame(0.016);
            let elements = rt.elements();
            let rect = |key: &str| {
                let mut found = elements.iter();
                let found = found.find(|element| element.key.as_deref() == Some(key));
                found.unwrap_or_else(|| panic!("{key} is not shown")).rect
            };
            let dialog = rect("add-project-dialog-dialog");
            for key in ["add-project-tabs", "add-project-submit", INPUT] {
                let part = rect(key);
                assert!(part[0] >= dialog[0], "{key}");
                assert!(part[0] + part[2] <= dialog[0] + dialog[2], "{key}");
                assert!(part[1] + part[3] <= dialog[1] + dialog[3], "{key}");
            }
        }
    }
}
