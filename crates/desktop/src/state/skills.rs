//! Paseo's skills on the host whose settings show (upstream `agent-skills`).
use paseo_protocol::{
    AgentSkillOperation, AgentSkillOperationKind, AgentSkillSelection, AgentSkillsState,
    AgentSkillsStatusPayload,
};

use super::{Onboarding, State, send_host_command};
use crate::bridge::BridgeCommand;
use crate::i18n::tr;

/// What the app asks a host about Paseo's skills.
#[derive(Clone, Debug, PartialEq)]
pub enum SkillsAction {
    Status,
    Reconcile,
    Uninstall,
    /// Saves which skills to have, and deletes the `confirmed` ones that are not among them.
    Save {
        selection: AgentSkillSelection,
        confirmed: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SkillsReply {
    pub status: AgentSkillsStatusPayload,
    /// The skills that a save deletes, which it did not do yet because it has to be asked first.
    pub removals: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillsConfirm {
    Update,
    Uninstall,
}

/// The picker's selection until it is saved.
#[derive(Clone, Debug)]
pub(crate) struct SkillsDraft {
    pub(crate) selection: AgentSkillSelection,
    /// The skills to delete that the owner is asked about.
    pub(crate) removals: Option<Vec<String>>,
    pub(crate) failed: bool,
}

#[derive(Default)]
pub(crate) struct HostSkills {
    pub(crate) status: Option<AgentSkillsStatusPayload>,
    pub(crate) working: bool,
    pub(crate) confirm: Option<SkillsConfirm>,
    pub(crate) draft: Option<SkillsDraft>,
}

impl HostSkills {
    /// In any form, current or not.
    pub(crate) fn installed(&self) -> Option<bool> {
        let status = self.status.as_ref()?;
        Some(status.state != AgentSkillsState::NotInstalled)
    }

    /// Whether the saved selection names any skill there is to install.
    pub(crate) fn has_selected(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| match &status.selection {
                AgentSkillSelection::All => !status.available.is_empty(),
                AgentSkillSelection::Custom { skills } => {
                    skills.iter().any(|name| status.available.contains(name))
                }
            })
    }

    /// What an update would do. Deleting a deselected skill is a choice made in the picker, not an
    /// update to offer.
    pub(crate) fn updates(&self) -> Vec<&AgentSkillOperation> {
        let status = self.status.as_ref();
        let Some(status) = status.filter(|status| status.state == AgentSkillsState::Drift) else {
            return Vec::new();
        };
        let rank = |op: &AgentSkillOperation| u8::from(op.kind != AgentSkillOperationKind::Add);
        let ops = status.ops.iter();
        let mut ops: Vec<_> = ops
            .filter(|op| op.kind != AgentSkillOperationKind::Delete)
            .collect();
        ops.sort_by(|a, b| (rank(a), &a.name).cmp(&(rank(b), &b.name)));
        ops
    }
}

impl SkillsDraft {
    pub(crate) fn has(&self, name: &str) -> bool {
        match &self.selection {
            AgentSkillSelection::All => true,
            AgentSkillSelection::Custom { skills } => skills.iter().any(|skill| skill == name),
        }
    }

    /// Leaving `all` keeps every skill checked, so that it is a starting point.
    pub(crate) fn choose_all(&mut self, all: bool, available: &[String]) {
        self.selection = if all {
            AgentSkillSelection::All
        } else {
            AgentSkillSelection::Custom {
                skills: available.to_vec(),
            }
        };
    }

    pub(crate) fn toggle(&mut self, name: &str) {
        let AgentSkillSelection::Custom { skills } = &mut self.selection else {
            return;
        };
        if let Some(at) = skills.iter().position(|skill| skill == name) {
            skills.remove(at);
        } else {
            skills.push(name.to_owned());
            skills.sort();
        }
    }
}

impl State {
    pub(crate) fn offers_skills(&self) -> bool {
        self.settings_online() && self.settings_supports("skillManagement")
    }

    /// Whether the host was asked. A failure comes with [`State::apply_skills`].
    pub(crate) fn ask_skills(&mut self, action: SkillsAction) -> bool {
        let changes = action != SkillsAction::Status;
        if changes && self.remote_settings.skills.working {
            return false;
        }
        let sent = self.settings_target_server_id().is_some_and(|id| {
            let server_id = id.to_owned();
            let action = action.clone();
            send_host_command(self, BridgeCommand::HostSkills { server_id, action })
        });
        if sent {
            self.remote_settings.skills.working |= changes;
        }
        sent
    }

    pub(crate) fn refresh_skills(&mut self) {
        if self.offers_skills() {
            self.ask_skills(SkillsAction::Status);
        }
    }

    /// Asks the host, and says so when that is not possible.
    fn change_skills(&mut self, action: SkillsAction) {
        if !self.remote_settings.skills.working && !self.ask_skills(action.clone()) {
            self.skills_failed(&action);
        }
    }

    /// Removing skills deletes whole folders, so that asks first.
    pub(crate) fn install_skills(&mut self, on: bool) {
        if on {
            self.change_skills(SkillsAction::Reconcile);
        } else {
            self.remote_settings.skills.confirm = Some(SkillsConfirm::Uninstall);
        }
    }

    pub(crate) fn confirm_skills(&mut self) {
        match self.remote_settings.skills.confirm.take() {
            Some(SkillsConfirm::Update) => self.change_skills(SkillsAction::Reconcile),
            Some(SkillsConfirm::Uninstall) => self.change_skills(SkillsAction::Uninstall),
            None => {}
        }
    }

    pub(crate) fn choose_skills(&mut self) {
        let skills = &mut self.remote_settings.skills;
        skills.draft = skills.status.as_ref().map(|status| SkillsDraft {
            selection: status.selection.clone(),
            removals: None,
            failed: false,
        });
    }

    pub(crate) fn close_skill_picker(&mut self) {
        if !self.remote_settings.skills.working {
            self.remote_settings.skills.draft = None;
        }
    }

    /// Saves the picker's selection, with the deletions the owner agreed to.
    pub(crate) fn save_skills(&mut self) {
        let Some(draft) = &mut self.remote_settings.skills.draft else {
            return;
        };
        draft.failed = false;
        let action = SkillsAction::Save {
            selection: draft.selection.clone(),
            confirmed: draft.removals.take().unwrap_or_default(),
        };
        self.change_skills(action);
    }

    fn skills_failed(&mut self, action: &SkillsAction) {
        let message = match action {
            SkillsAction::Status => "オーケストレーションスキルのステータスを確認できません。",
            SkillsAction::Reconcile => "オーケストレーションスキルを更新できません。",
            SkillsAction::Uninstall => "オーケストレーションスキルをアンインストールできません。",
            SkillsAction::Save { .. } => {
                if let Some(draft) = &mut self.remote_settings.skills.draft {
                    draft.failed = true;
                }
                "オーケストレーションスキルの選択を保存できません。"
            }
        };
        let message = tr(self.settings.lang(), message);
        if self.onboarding == Onboarding::Orchestration {
            self.onboarding_setup.errors.push(message.to_owned());
        } else {
            crate::sidebar_archive::toast(self, message);
        }
    }

    pub(super) fn apply_skills(
        &mut self,
        action: SkillsAction,
        result: Result<SkillsReply, String>,
    ) {
        let skills = &mut self.remote_settings.skills;
        if action != SkillsAction::Status {
            skills.working = false;
        }
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("paseo-desktop: Paseo skills: {error}");
                if action == SkillsAction::Status || !self.setup_skills_done(false) {
                    self.skills_failed(&action);
                }
                return;
            }
        };
        let installed = reply.status.state != AgentSkillsState::NotInstalled;
        skills.status = Some(reply.status);
        match action {
            SkillsAction::Status => {}
            SkillsAction::Reconcile => _ = self.setup_skills_done(installed),
            SkillsAction::Uninstall => _ = self.setup_skills_done(!installed),
            SkillsAction::Save { confirmed, .. } => match (reply.removals, &mut skills.draft) {
                (None, draft) => *draft = None,
                (_, None) => {}
                // Something else changed the folders again meanwhile: never delete those unasked.
                (Some(_), Some(draft)) if !confirmed.is_empty() => draft.failed = true,
                (removals, Some(draft)) => draft.removals = removals,
            },
        }
    }
}
