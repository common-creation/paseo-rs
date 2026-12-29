//! Opens a folder the app was launched with (`paseo-rs <folder>`), and the launches that reach the
//! app while it runs (upstream `open-project-routing.ts` and `open-project-launch.ts`).
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, text};
use rune_kit::{Dialog, Kit, TextInput};

use crate::bridge::{
    AddProjectAction, AddProjectResult, BridgeCommand, ProjectReply, supports_project_add,
};
use crate::i18n::tr;
use crate::state::{State, VisibleError, displayed_host_id, select_host};
use crate::theme::{Theme, type_scale};
use crate::view::ScrollBarExt;
use crate::view::settings::host;

pub(crate) struct Launch {
    folder: String,
    stage: Stage,
    /// The connection was lost once after the host was asked.
    retried: bool,
}

enum Stage {
    /// Until the hosts are known.
    Starting,
    Choosing(Box<Chooser>),
    /// Until the chosen host is shown with its projects.
    Connecting(String),
    Adding(String, Receiver<Result<AddProjectResult, String>>),
}

#[derive(Default)]
struct Chooser {
    query: TextEdit,
    active: usize,
}

impl Launch {
    pub(crate) fn new(folder: String) -> Self {
        Self {
            folder,
            stage: Stage::Starting,
            retried: false,
        }
    }
}

/// Switches followed by one existing absolute folder. Anything else is no launch for a folder.
pub(crate) fn folder_argument<A: AsRef<OsStr>>(args: &[A]) -> Option<String> {
    let (folder, switches) = args.split_last()?;
    let switch = |arg: &A| arg.as_ref().to_string_lossy().starts_with('-');
    switches.iter().all(switch).then_some(())?;
    existing_folder(Path::new(folder))
}

fn existing_folder(path: &Path) -> Option<String> {
    let folder = path.is_absolute() && path.is_dir();
    folder.then(|| path.to_str().map(str::to_owned)).flatten()
}

/// Another launch of the app: it opens a window, unless `App::on_open_url` handles its link.
pub(crate) fn launched_again<A: AsRef<OsStr>>(state: &mut State, args: &[A]) {
    let link = |arg: &A| {
        let arg = arg.as_ref().to_str();
        arg.is_some_and(|arg| crate::internal_link::parse_agent_link(arg).is_some())
    };
    if !args.iter().any(link) {
        open_window(state, folder_argument(args));
    }
}

/// Folders the system opens with the app: the one it was started for, or one for the running app.
pub(crate) fn folders_opened(state: &mut State, paths: &[PathBuf]) {
    for folder in paths.iter().filter_map(|path| existing_folder(path)) {
        if !state.directory_loaded && state.launch.is_none() && !state.window_closed {
            state.launch = Some(Launch::new(folder));
        } else {
            open_window(state, Some(folder));
        }
    }
}

fn open_window(state: &mut State, folder: Option<String>) {
    if state.live_mode {
        let guard = state.quit_guard.project();
        rune::open_window(crate::additional_window(crate::live_app(), move || {
            let mut state = State::default();
            state.launch = folder.map(Launch::new);
            state.quit_guard = guard;
            state
        }));
    } else {
        let action = crate::state::MockOutgoingAction::OpenWindow { folder };
        state.outgoing_actions.push(action);
    }
}

pub(crate) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    let Some(mut launch) = state.launch.take() else {
        return false;
    };
    let mut changed = false;
    while let Some(next) = step(state, &mut launch, tx) {
        changed = true;
        match next {
            Next::Stage(stage) => launch.stage = stage,
            Next::Done => return true,
        }
    }
    state.launch = Some(launch);
    changed
}

enum Next {
    Stage(Stage),
    Done,
}

fn step(state: &mut State, launch: &mut Launch, tx: &mut Tx) -> Option<Next> {
    let next = match &launch.stage {
        Stage::Starting => {
            let known = state.is_connected()
                && crate::state::host_id(state).is_some()
                && (state.connected_hosts_loaded || !state.manager_supports("connectedHosts"));
            if !known {
                return None;
            }
            match host::matching(state, "").as_slice() {
                [only] => connect(state, only.clone()),
                _ => {
                    crate::host_route::measure(state);
                    Next::Stage(Stage::Choosing(Box::default()))
                }
            }
        }
        Stage::Choosing(_) => return None,
        Stage::Connecting(server_id) => {
            if displayed_host_id(state) != *server_id {
                // The host could not be shown.
                return state.pending_host_switch.is_none().then_some(Next::Done);
            }
            let ready = state.is_connected()
                && state.pending_host_switch.is_none()
                && state.directory_loaded
                && state.saved_directory.is_none()
                && state.projects_loaded;
            if !ready {
                return None;
            }
            add(state, &launch.folder, server_id.clone())
        }
        Stage::Adding(server_id, reply) => match reply.try_recv() {
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(50));
                return None;
            }
            Ok(Ok(AddProjectResult::Added(project))) => {
                state.expanded_groups.insert(project.id.clone());
                state.page = crate::state::Page::Workspace;
                crate::composer::form_host::project_added(state, project);
                Next::Done
            }
            // Adding a folder again gives the same project.
            _ if !state.is_connected() && !launch.retried => {
                launch.retried = true;
                Next::Stage(Stage::Connecting(server_id.clone()))
            }
            Ok(Err(message)) => failed(state, message),
            _ => {
                let message = tr(state.settings.lang(), "ホストに接続できません");
                failed(state, message.to_owned())
            }
        },
    };
    Some(next)
}

fn failed(state: &mut State, message: String) -> Next {
    state.visible_error = Some(VisibleError {
        title: tr(state.settings.lang(), "プロジェクトを追加できません").into(),
        message,
    });
    Next::Done
}

fn connect(state: &mut State, server_id: String) -> Next {
    if displayed_host_id(state) != server_id {
        select_host(state, &server_id);
    }
    Next::Stage(Stage::Connecting(server_id))
}

fn add(state: &mut State, folder: &str, server_id: String) -> Next {
    let features = state.server_info.as_ref().map(|info| &info.features);
    if !features.is_some_and(supports_project_add) {
        crate::sidebar_actions::create_workspace_in_project(state, "", folder);
        return Next::Done;
    }
    let (reply, received) = ProjectReply::channel();
    let action = AddProjectAction::Add(folder.to_owned());
    crate::sidebar_actions::send(state, BridgeCommand::AddProject { action, reply });
    Next::Stage(Stage::Adding(server_id, received))
}

fn chooser(state: &mut State) -> Option<&mut Chooser> {
    match &mut state.launch.as_mut()?.stage {
        Stage::Choosing(chooser) => Some(chooser),
        _ => None,
    }
}

fn choose(state: &mut State, server_id: String) {
    let next = connect(state, server_id);
    if let (Some(launch), Next::Stage(stage)) = (&mut state.launch, next) {
        launch.stage = stage;
    }
}

fn query(chooser: &Chooser) -> String {
    chooser.query.text.trim().to_lowercase()
}

fn chooser_key(state: &mut State, event: &KeyEvent, _: &mut Tx) -> bool {
    let Some(query) = chooser(state).map(|chooser| query(chooser)) else {
        return false;
    };
    let hosts = host::matching(state, &query);
    let Some(chooser) = chooser(state) else {
        return false;
    };
    let last = hosts.len().saturating_sub(1);
    let active = chooser.active.min(last);
    match event.key {
        Key::Down => chooser.active = if active == last { 0 } else { active + 1 },
        Key::Up => chooser.active = if active == 0 { last } else { active - 1 },
        Key::Enter => match hosts.get(active) {
            Some(server_id) => choose(state, server_id.clone()),
            None => return false,
        },
        _ => return false,
    }
    true
}

/// Where to open the folder, asked when there is more than one host (upstream `HostChooserModal`).
pub(crate) fn overlay(state: &State, t: &Theme, kit: &Kit, layer: &mut Vec<El>) {
    let Some(Launch {
        stage: Stage::Choosing(chooser),
        ..
    }) = &state.launch
    else {
        return;
    };
    let lang = state.settings.lang();
    let title = tr(lang, "ホストを選択");
    let placeholder = tr(lang, "ホストを検索...");
    let search = TextInput::new(&chooser.query)
        .label(placeholder)
        .placeholder(placeholder)
        .width(None)
        .on_edit(|state: &mut State| {
            let Some(chooser) = self::chooser(state) else {
                unreachable!("the search belongs to the open chooser");
            };
            &mut chooser.query
        })
        .on_change(|state: &mut State, _| {
            if let Some(chooser) = self::chooser(state) {
                chooser.active = 0;
            }
        })
        .build(kit)
        .key("host-chooser-search")
        .w_full()
        .autofocus();
    let query = query(chooser);
    let hosts = host::matching(state, &query);
    let active = hosts.get(chooser.active.min(hosts.len().saturating_sub(1)));
    let mut options = host::options(
        state,
        t,
        &query,
        active.map(String::as_str),
        |state, server_id| {
            let server_id = server_id.or_else(|| crate::state::host_id(state).map(str::to_owned));
            choose(state, server_id.unwrap_or_default());
        },
    );
    if options.is_empty() {
        options.push(
            text(tr(lang, "一致するホストがありません"))
                .font(type_scale::base())
                .color(t.foreground_muted)
                .px(8.)
                .py(12.),
        );
    }
    let body = col()
        .w_full()
        .padding(16.)
        .gap(12.)
        .on_key_preview(chooser_key)
        .child(
            text(title)
                .font(type_scale::base_medium())
                .color(t.foreground),
        )
        .child(search)
        .child(
            col()
                .key("host-chooser-hosts")
                .w_full()
                .max_h(420.)
                .scroll(ScrollSpec::default())
                .children(options)
                .with_scroll_bar(t),
        );
    Dialog::new("host-chooser", title)
        .open(true)
        .width(640.)
        .fit()
        .header(false)
        .child(body)
        .on_close(|state: &mut State| {
            state
                .launch
                .take_if(|launch| matches!(launch.stage, Stage::Choosing(_)));
        })
        .build(kit, layer);
}

/// The hosts to choose from for a folder.
pub(crate) fn scene(state: &mut State) {
    state.launch = Some(Launch {
        stage: Stage::Choosing(Box::default()),
        ..Launch::new("/project".into())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar_model::ProjectInfo;
    use crate::state::{
        ActiveTab, ConnectionStatus, MockOutgoingAction, ServerInfoRole, ServerInfoView,
        WorkspaceTab, apply_server_info, sample_connected_hosts,
    };
    use rune::{Env, Mods, Runtime};
    use std::sync::mpsc::channel;

    fn info(server_id: &str) -> ServerInfoView {
        ServerInfoView {
            server_id: server_id.into(),
            features: ["connectedHosts".into(), "projectAdd".into()].into(),
            ..Default::default()
        }
    }

    /// The app right after its launch for a folder, before anything arrived.
    fn launched(hosts: bool) -> (Runtime<State>, Receiver<BridgeCommand>) {
        let (commands, received) = channel();
        let mut state = State::default();
        state.live_mode = true;
        state.bridge_commands = Some(commands);
        state.directory_loaded = false;
        state.launch = Some(Launch::new("/work/app".into()));
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), Env::default());
        rt.on_key = crate::spec().on_key;
        rt.frame(0.016);
        rt.update(|state, tx| assert!(!poll(state, tx)));
        rt.update(move |state, tx| {
            state.connection = ConnectionStatus::Connected {
                endpoint: "test".into(),
            };
            apply_server_info(state, info("manager"), ServerInfoRole::Manager);
            assert!(!poll(state, tx), "the hosts are not known yet");
            if hosts {
                state.connected_hosts = sample_connected_hosts();
            }
            state.connected_hosts_loaded = true;
            poll(state, tx);
        });
        rt.frame(0.016);
        (rt, received)
    }

    fn directory_arrives(rt: &mut Runtime<State>) {
        rt.update(|state, tx| {
            state.replace_live_workspaces(Vec::new());
            state.projects_loaded = true;
            poll(state, tx);
        });
    }

    type Answer = ProjectReply<Result<AddProjectResult, String>>;

    fn asked(received: &Receiver<BridgeCommand>) -> Option<Answer> {
        received.try_iter().find_map(|command| match command {
            BridgeCommand::AddProject { action, reply } => {
                assert_eq!(action, AddProjectAction::Add("/work/app".into()));
                Some(reply)
            }
            _ => None,
        })
    }

    #[test]
    fn a_folder_opens_on_the_only_host_once_it_is_ready() {
        let (mut rt, received) = launched(false);
        assert!(asked(&received).is_none());
        directory_arrives(&mut rt);
        let reply = asked(&received).unwrap();
        reply.send(Ok(AddProjectResult::Added(ProjectInfo {
            id: "app".into(),
            name: "app".into(),
            root_path: "/work/app".into(),
            view_key: "app".into(),
            non_git: false,
        })));
        rt.update(|state, tx| assert!(poll(state, tx)));
        assert!(rt.state.launch.is_none());
        assert!(matches!(
            rt.state.active_tab,
            ActiveTab::Other(WorkspaceTab::NewWorkspace { .. })
        ));
    }

    #[test]
    fn a_lost_connection_asks_once_more_and_a_refusal_is_shown() {
        let (mut rt, received) = launched(false);
        directory_arrives(&mut rt);
        drop(asked(&received).unwrap());
        rt.update(|state, tx| {
            let connected = std::mem::replace(
                &mut state.connection,
                ConnectionStatus::Disconnected { reason: "".into() },
            );
            poll(state, tx);
            state.connection = connected;
            poll(state, tx);
        });
        let reply = asked(&received).unwrap();
        reply.send(Err("No such folder".into()));
        rt.update(|state, tx| assert!(poll(state, tx)));
        assert!(rt.state.launch.is_none());
        let error = rt.state.visible_error.as_ref().unwrap();
        assert_eq!(error.message, "No such folder");
    }

    #[test]
    fn the_host_is_asked_for_when_there_are_several() {
        let (mut rt, received) = launched(true);
        assert!(rt.find("host-chooser-search").is_some());
        directory_arrives(&mut rt);
        assert!(asked(&received).is_none());
        let key = |key| KeyEvent {
            key,
            mods: Mods::default(),
        };
        rt.key(key(Key::Down));
        rt.key(key(Key::Enter));
        rt.frame(0.016);
        assert!(rt.find("host-chooser-search").is_none());
        let peer = host::matching(&rt.state, "")[1].clone();
        assert_eq!(displayed_host_id(&rt.state), peer);
        assert!(asked(&received).is_none());

        let (mut rt, _received) = launched(true);
        rt.key(key(Key::Escape));
        rt.frame(0.016);
        assert!(rt.state.launch.is_none());
    }

    #[test]
    fn launches_that_reach_the_running_app_open_windows() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().to_str().unwrap().to_owned();
        let mut state = State::default();
        state.directory_loaded = true;
        launched_again(&mut state, &["paseo://h/server/agent/id"]);
        assert!(state.outgoing_actions.is_empty());
        launched_again::<&str>(&mut state, &[]);
        launched_again(&mut state, &["--verbose", &folder]);
        launched_again(&mut state, &["run", &folder]);
        folders_opened(&mut state, &[PathBuf::from(&folder), "/no/such".into()]);
        let opened: Vec<_> = state
            .outgoing_actions
            .iter()
            .map(|action| match action {
                MockOutgoingAction::OpenWindow { folder } => folder.clone(),
                action => panic!("unexpected {action:?}"),
            })
            .collect();
        let given = Some(folder.clone());
        assert_eq!(opened, [None, given.clone(), None, given]);
        // The system tells the app that it starts for a folder which one it is.
        state.directory_loaded = false;
        folders_opened(&mut state, &[PathBuf::from(folder)]);
        assert!(state.launch.is_some());
        assert_eq!(state.outgoing_actions.len(), 4);
    }
}
