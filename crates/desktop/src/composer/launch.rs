//! What the New workspace form starts: a chat, a terminal, or, when nothing was typed, neither.
use serde_json::{Value, json};

use super::{
    ComposerDraftKey, Creation, NewWorkspaceForm, WorkspaceIsolation, request_default_base,
    workspace_form_mut,
};
use crate::bridge::BridgeCommand;
use crate::i18n::tr;
use crate::state::{State, VisibleError};
use crate::terminal::{Launch, Profile};
use crate::terminal_profiles;

/// A terminal without a profile: the host's shell. Its id in the preferences is upstream's.
const BLANK: &str = "blank";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LaunchTarget {
    #[default]
    Chat,
    Shell,
    /// By the profile's id.
    Profile(String),
}

impl LaunchTarget {
    fn from_preference(value: &Value) -> Self {
        match (value["kind"].as_str(), value["profileId"].as_str()) {
            (Some("terminal"), Some(BLANK)) => Self::Shell,
            (Some("terminal"), Some(id)) => Self::Profile(id.to_owned()),
            _ => Self::Chat,
        }
    }

    fn to_preference(&self) -> Value {
        match self {
            Self::Chat => json!({"kind":"chat"}),
            Self::Shell => json!({"kind":"terminal","profileId":BLANK}),
            Self::Profile(id) => json!({"kind":"terminal","profileId":id}),
        }
    }
}

/// `workspace.create.request` for a workspace without a first agent.
#[derive(Clone, Debug, PartialEq)]
pub struct NewWorkspaceRequest {
    /// The form's draft, which the answer names.
    pub workspace_id: String,
    pub draft_id: String,
    /// The same for every attempt of one unchanged form, so that the host creates one workspace.
    pub creation_id: String,
    /// What the host names the workspace after.
    pub prompt: String,
    pub form: NewWorkspaceForm,
}

fn form<'a>(state: &'a State, key: &ComposerDraftKey) -> Option<&'a NewWorkspaceForm> {
    let draft = state.compose.drafts.get(key)?;
    draft.fork.as_ref()?.new_workspace.as_ref()
}

/// What the form of `key` starts: the user's choice, else the last one. A profile that is gone
/// makes it a chat.
pub(crate) fn target(state: &State, key: &ComposerDraftKey) -> LaunchTarget {
    if form(state, key).is_none() {
        return LaunchTarget::Chat;
    }
    let chosen = state.compose.launch_targets.get(key).cloned();
    let target = chosen.unwrap_or_else(|| {
        LaunchTarget::from_preference(&state.prefs.create_agent_preferences()["launchTarget"])
    });
    match &target {
        LaunchTarget::Profile(id) if find(state, id).is_none() => LaunchTarget::Chat,
        _ => target,
    }
}

fn find(state: &State, id: &str) -> Option<Profile> {
    let mut profiles = crate::terminal::displayed_profiles(state).into_iter();
    profiles.find(|profile| profile.id == id)
}

/// The profile that the form's terminal starts with. The shell and a chat have none.
pub(crate) fn profile(state: &State, key: &ComposerDraftKey) -> Option<Profile> {
    match target(state, key) {
        LaunchTarget::Profile(id) => find(state, &id),
        _ => None,
    }
}

/// Whether what is typed goes to a terminal, so that the composer is only a text box.
pub(crate) fn is_terminal(state: &State, key: &ComposerDraftKey) -> bool {
    target(state, key) != LaunchTarget::Chat
}

pub(crate) fn choose(state: &mut State, key: &ComposerDraftKey, target: LaunchTarget) {
    if form(state, key).is_some() && !state.compose.creating.contains_key(key) {
        state.compose.launch_targets.insert(key.clone(), target);
    }
}

/// The command line of a terminal that takes no text, shown in place of the text box.
pub(crate) fn fixed_command(state: &State, key: &ComposerDraftKey) -> Option<String> {
    let profile = profile(state, key).filter(|profile| !terminal_profiles::takes_prompt(profile));
    profile.map(|profile| terminal_profiles::command_line(&profile, ""))
}

/// Puts a new form into the isolation that was chosen last.
pub(crate) fn restore_isolation(state: &mut State, key: &ComposerDraftKey) {
    let worktree = state.prefs.create_agent_preferences()["isolation"] == "worktree";
    let Some(form) = workspace_form_mut(state, key).filter(|form| form.project.is_git) else {
        return;
    };
    if worktree {
        form.isolation = WorkspaceIsolation::Worktree;
        state.compose.branches.entry(key.clone()).or_default();
        request_default_base(state, key);
    }
}

/// Submits the form of `key` unless it starts a chat with what is in the composer.
pub(super) fn submit(state: &mut State, key: &ComposerDraftKey, empty: bool) -> bool {
    let Some(form) = form(state, key).cloned() else {
        return false;
    };
    let target = target(state, key);
    let remembered = target.to_preference();
    let prefs = &mut state.prefs;
    prefs.remember_workspace_choice("launchTarget", remembered);
    if target == LaunchTarget::Chat && !empty {
        return false;
    }
    let text = state.composer_text(key).to_owned();
    let profile = profile(state, key);
    let takes_text = profile.as_ref().is_none_or(terminal_profiles::takes_prompt);
    let prompt = match target {
        LaunchTarget::Chat => String::new(),
        _ if !takes_text => String::new(),
        _ => text.trim().to_owned(),
    };
    let launch = (target != LaunchTarget::Chat).then(|| match profile {
        Some(profile) => {
            let (command, args) = terminal_profiles::resolve(&profile, &text);
            Launch {
                name: Some(profile.name),
                command: Some(command),
                args: Some(args),
                input: None,
            }
        }
        None => Launch {
            input: (!prompt.is_empty()).then(|| prompt.clone()),
            ..Launch::default()
        },
    });
    if !state.live_mode {
        if let crate::state::ActiveTab::Other(tab) = state.active_tab.clone() {
            crate::state::close_workspace_tab(state, &tab);
        }
        let project = form.project;
        crate::sidebar_actions::create_workspace_in_project(state, &project.id, &project.checkout);
        return true;
    }
    let fingerprint = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        (&form, &prompt, &target).hash(&mut hasher);
        hasher.finish()
    };
    let earlier = state.compose.creation_ids.get(key);
    let creation_id = earlier
        .filter(|(sent, _)| *sent == fingerprint)
        .map_or_else(paseo_client::new_request_id, |(_, id)| id.clone());
    let ids = &mut state.compose.creation_ids;
    ids.insert(key.clone(), (fingerprint, creation_id.clone()));
    let request = NewWorkspaceRequest {
        workspace_id: key.workspace_id.clone(),
        draft_id: key.agent_id.clone(),
        creation_id,
        prompt,
        form,
    };
    let sent = state.bridge_commands.as_ref().is_some_and(|commands| {
        let command = BridgeCommand::CreateFormWorkspace(Box::new(request));
        commands.send(command).is_ok()
    });
    if sent {
        // The text stays in the locked composer until the workspace is there.
        let creation = Creation {
            prompt: String::new(),
            tab_closed: false,
            attachments: Vec::new(),
        };
        state.compose.creating.insert(key.clone(), creation);
        if let Some(launch) = launch {
            state.compose.launches.insert(key.clone(), launch);
        }
    } else {
        let message = tr(state.settings.lang(), "デーモンブリッジを利用できません");
        crate::sidebar_actions::workspace_create_failed(state, message.to_owned());
    }
    true
}

/// The host answered: `result` is the workspace's id.
pub(crate) fn finished(
    state: &mut State,
    workspace_id: &str,
    draft_id: &str,
    result: Result<String, String>,
) {
    let key = ComposerDraftKey::new(workspace_id, draft_id);
    let launch = state.compose.launches.remove(&key);
    let creation = state.compose.creating.remove(&key);
    match result {
        Ok(created) => {
            let tab_closed = creation.is_some_and(|creation| creation.tab_closed);
            let shown = super::leave_draft(state, &key, tab_closed, None);
            state.reconcile_workspace_tabs();
            if let Some(launch) = launch {
                crate::terminal::launch(state, &created, launch);
            }
            if shown {
                crate::sidebar_actions::workspace_created(state, &created);
            }
            state.sync_composer_owner();
        }
        Err(message) => {
            if let Some(creation) = creation {
                super::restore_creation(state, &key, creation);
                state.reconcile_workspace_tabs();
            }
            let lang = state.settings.lang();
            state.visible_error = Some(VisibleError {
                title: tr(lang, "ワークスペースを作成できませんでした").to_owned(),
                message: tr(lang, &message).to_owned(),
            });
        }
    }
}
