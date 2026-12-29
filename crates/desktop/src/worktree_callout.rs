//! Suggests setup commands for the worktrees of a project that has none (upstream
//! `worktree-setup-callout-source.tsx`).
use crate::bridge::BridgeCommand;
use crate::i18n::tr;
use crate::state::{
    SettingsSection, State, displayed_host_id, host_id, open_settings, select_settings_section,
    send_host_command,
};
use crate::theme::Theme;
use crate::view::update::{button, frame, paragraph};
use rune::El;
use serde_json::Value;

const DISMISSED_KEY: &str = "@paseo:sidebar-callout-dismissals";

#[derive(Clone, Debug, PartialEq)]
struct Project {
    server_id: String,
    id: String,
    name: String,
    root: String,
}

impl Project {
    fn key(&self) -> String {
        format!("worktree-setup-missing:{}:{}", self.server_id, self.id)
    }
}

/// The selected workspace's project, and whether its config is known to have no setup.
#[derive(Default)]
pub(crate) struct WorktreeCallout {
    project: Option<Project>,
    missing: bool,
}

fn active_project(state: &State) -> Option<Project> {
    let workspace = state.selected_workspace()?;
    let root = workspace.project_root_path.trim();
    let server_id = displayed_host_id(state);
    (workspace.supports_worktrees()
        && !workspace.project_id.trim().is_empty()
        && !root.is_empty()
        && !server_id.is_empty())
    .then(|| Project {
        server_id,
        id: workspace.project_id.clone(),
        name: workspace.project_name.clone(),
        root: root.to_owned(),
    })
}

/// Reads the config of the project that was just selected.
pub(crate) fn sync(state: &mut State) {
    if !state.is_connected() {
        return;
    }
    let project = active_project(state);
    if project == state.worktree_callout.project {
        return;
    }
    if let Some(project) = &project {
        let command = BridgeCommand::HostProjectConfigRead {
            server_id: project.server_id.clone(),
            repo_root: project.root.clone(),
        };
        if !send_host_command(state, command) {
            return;
        }
    }
    state.worktree_callout = WorktreeCallout {
        project,
        missing: false,
    };
}

/// A config that was read, or saved in the settings.
pub(crate) fn config_received(state: &mut State, server_id: &str, root: &str, config: &Value) {
    let callout = &mut state.worktree_callout;
    let project = callout.project.as_ref();
    if project.is_some_and(|project| project.server_id == server_id && project.root == root) {
        callout.missing = !has_setup(&config["worktree"]["setup"]);
    }
}

fn has_setup(setup: &Value) -> bool {
    let command = |value: &Value| value.as_str().is_some_and(|text| !text.trim().is_empty());
    command(setup)
        || setup
            .as_array()
            .is_some_and(|list| list.iter().any(command))
}

fn dismissed(state: &State) -> Vec<Value> {
    let keys = state.prefs.get(DISMISSED_KEY).and_then(Value::as_array);
    keys.cloned().unwrap_or_default()
}

fn shown(state: &State) -> Option<&Project> {
    let WorktreeCallout { project, missing } = &state.worktree_callout;
    let project = project.as_ref().filter(|_| *missing)?;
    (!dismissed(state).contains(&project.key().into())).then_some(project)
}

pub(crate) fn view(state: &State, t: &Theme) -> Option<El> {
    let project = shown(state)?.clone();
    let lang = state.settings.lang();
    let key = project.key();
    let description = paragraph(
        tr(
            lang,
            "新しいワークツリーが依存関係をインストールして自動的に準備できるようにセットアップコマンドを追加してください。",
        )
        .to_owned(),
        t,
    );
    let open = button(
        "worktree-setup-callout-action",
        tr(lang, "プロジェクト設定を開く"),
        t.surface0,
        t.foreground,
        t.foreground,
    )
    .on_press_tx(move |state: &mut State, tx| {
        open_settings(state);
        let remote = host_id(state) != Some(project.server_id.as_str());
        state.select_settings_host(remote.then(|| project.server_id.clone()));
        select_settings_section(state, SettingsSection::Projects);
        let Project { id, name, root, .. } = &project;
        crate::view::settings::projects::edit(state, id, name, root, tx);
    });
    Some(frame(
        "worktree-setup-callout",
        tr(lang, "ワークツリースクリプトを設定"),
        None,
        t.border,
        description,
        vec![open],
        move |state: &mut State| {
            let mut keys = dismissed(state);
            keys.push(key.clone().into());
            state.prefs.set(DISMISSED_KEY, keys.into());
        },
        lang,
        t,
    ))
}

/// The notice for the selected workspace's project.
pub(crate) fn scene(state: &mut State) {
    state.worktree_callout = WorktreeCallout {
        project: active_project(state),
        missing: true,
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ConnectionStatus, ServerInfoRole, ServerInfoView, apply_server_info};
    use rune::{Env, Runtime};
    use serde_json::json;
    use std::sync::mpsc::{Receiver, channel};

    fn runtime() -> (Runtime<State>, Receiver<BridgeCommand>) {
        let (commands, received) = channel();
        let mut state = State::default();
        let mut workspaces = std::mem::take(&mut state.workspaces);
        workspaces.truncate(1);
        workspaces[0].git_project = true;
        workspaces[0].project_id = "app".into();
        workspaces[0].project_name = "App".into();
        workspaces[0].project_root_path = "/app".into();
        state.live_mode = true;
        state.bridge_commands = Some(commands);
        state.connection = ConnectionStatus::Connected {
            endpoint: "test".into(),
        };
        let info = ServerInfoView {
            server_id: "manager".into(),
            ..Default::default()
        };
        apply_server_info(&mut state, info, ServerInfoRole::Manager);
        state.replace_live_workspaces(workspaces);
        let mut rt = Runtime::new(state, crate::view, (1200., 800.), Env::default());
        rt.frame(0.016);
        (rt, received)
    }

    fn reads(received: &Receiver<BridgeCommand>) -> usize {
        let read = |command: &BridgeCommand| {
            matches!(command, BridgeCommand::HostProjectConfigRead { server_id, repo_root }
                if server_id == "manager" && repo_root == "/app")
        };
        received.try_iter().filter(read).count()
    }

    fn receive(rt: &mut Runtime<State>, config: Value) {
        rt.update(move |state, _| config_received(state, "manager", "/app", &config));
        rt.frame(0.016);
    }

    #[test]
    fn a_project_without_setup_commands_leads_to_its_settings() {
        let (mut rt, received) = runtime();
        rt.update(|state, _| sync(state));
        rt.update(|state, _| sync(state));
        assert_eq!(reads(&received), 1);
        assert!(rt.find("worktree-setup-callout").is_none());
        for (setup, missing) in [
            (json!("npm install"), false),
            (json!([" ", "make"]), false),
            (json!(["", " "]), true),
            (json!(" "), true),
            (Value::Null, true),
        ] {
            receive(&mut rt, json!({"worktree": {"setup": setup}}));
            assert_eq!(rt.find("worktree-setup-callout").is_some(), missing);
        }
        rt.click("worktree-setup-callout-action");
        rt.frame(0.016);
        assert_eq!(rt.state.settings_section, SettingsSection::Projects);
        assert_eq!(rt.state.remote_settings.project.id, "app");
        assert_eq!(reads(&received), 1);
    }

    #[test]
    fn a_dismissed_project_stays_quiet() {
        let (mut rt, _received) = runtime();
        rt.update(|state, _| sync(state));
        receive(&mut rt, json!({}));
        rt.click("worktree-setup-callout-dismiss");
        rt.frame(0.016);
        assert!(rt.find("worktree-setup-callout").is_none());
        let stored = rt.state.prefs.get(DISMISSED_KEY);
        assert_eq!(stored, Some(&json!(["worktree-setup-missing:manager:app"])));
    }
}
