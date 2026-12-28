//! First-run setup: its steps and what each one asks of the host (upstream
//! `onboarding/internal`).
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use paseo_protocol::{
    AgentSkillSelection, AgentSkillsState, AgentSkillsStatusPayload, ProjectSuggestion,
};
use rune::Tx;
use serde_json::json;

use super::{State, request_host_providers, select_host, send_host_command};
use crate::bridge::{
    AddProjectAction, AddProjectResult, BridgeCommand, ProjectReply, supports_project_add,
};
use crate::i18n::tr;
use crate::preferences::ONBOARDING_KEY;
use crate::sidebar_model::iso_millis;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Onboarding {
    Pending,
    Hidden,
    Appearance,
    Providers,
    Projects,
    Orchestration,
    Phone,
}

use Onboarding::*;

impl Onboarding {
    /// A small window is a phone's, where pairing a phone makes no sense.
    pub(crate) fn steps(compact: bool) -> &'static [Self] {
        const STEPS: [Onboarding; 5] = [Appearance, Providers, Projects, Orchestration, Phone];
        &STEPS[..STEPS.len() - usize::from(compact)]
    }

    pub(crate) fn is_last(self, compact: bool) -> bool {
        self == Phone || (compact && self == Orchestration)
    }
}

/// What the Orchestration step asks the host about Paseo's skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillsAction {
    Status,
    Reconcile,
    Uninstall,
}

type Reply = Receiver<Result<AddProjectResult, String>>;

/// A folder that agents worked in, offered as a project.
pub(crate) struct Suggestion {
    pub(crate) name: String,
    pub(crate) root: String,
    pub(crate) last_activity: String,
    pub(crate) preselected: bool,
}

struct Adding {
    queue: VecDeque<String>,
    current: Option<(String, Reply)>,
    visit: u64,
    compact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Waiting,
    Sent,
    Done,
    Failed,
}

struct Applying {
    tools: Work,
    skills: Work,
    visit: u64,
    compact: bool,
}

pub(crate) struct Setup {
    /// Changes on every move, so that work which finishes late never moves a step the user left.
    visit: u64,
    /// Whether the steps are a small window's, fixed when the first one is left: resizing never
    /// changes how many remain.
    short: Option<bool>,
    /// The pairing link works like a password, so it shows only once asked for.
    pub(crate) shows_pairing: bool,
    /// `None` until the host answered.
    suggestions: Option<Vec<Suggestion>>,
    /// Whether to ask the host for its suggestions once it can answer.
    wanted: bool,
    /// The providers that have yet to answer. Each is asked on its own, so that a slow one never
    /// holds up the rest.
    reading: Vec<(String, Reply)>,
    /// What each provider answered.
    history: BTreeMap<String, Vec<ProjectSuggestion>>,
    /// What the user chose, over the preselection.
    choices: BTreeMap<String, bool>,
    added: BTreeSet<String>,
    pub(crate) failures: BTreeMap<String, String>,
    adding: Option<Adding>,
    pub(crate) tools: bool,
    skills: bool,
    skills_status: Option<AgentSkillsStatusPayload>,
    applying: Option<Applying>,
    pub(crate) confirm_uninstall: bool,
    pub(crate) errors: Vec<String>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            visit: 0,
            short: None,
            shows_pairing: false,
            suggestions: None,
            wanted: false,
            reading: Vec::new(),
            history: BTreeMap::new(),
            choices: BTreeMap::new(),
            added: BTreeSet::new(),
            failures: BTreeMap::new(),
            adding: None,
            tools: true,
            skills: true,
            skills_status: None,
            applying: None,
            confirm_uninstall: false,
            errors: Vec::new(),
        }
    }
}

impl Setup {
    pub(crate) fn is_short(&self, compact: bool) -> bool {
        self.short.unwrap_or(compact)
    }

    pub(crate) fn is_reading(&self) -> bool {
        let mut reading = self.reading.iter();
        self.suggestions.is_none() || reading.any(|(id, _)| !self.history.contains_key(id))
    }

    pub(crate) fn is_adding(&self) -> bool {
        self.adding.is_some()
    }

    pub(crate) fn is_applying(&self) -> bool {
        self.applying.is_some()
    }

    pub(crate) fn is_checked(&self, suggestion: &Suggestion) -> bool {
        let chosen = self.choices.get(&suggestion.root);
        chosen.copied().unwrap_or(suggestion.preselected)
    }

    pub(crate) fn choose(&mut self, root: String, on: bool) {
        self.choices.insert(root, on);
    }

    pub(crate) fn choose_skills(&mut self, on: bool) {
        self.skills = on;
    }

    /// With nothing picked there is nothing to install, so skills read as off.
    pub(crate) fn installs_skills(&self) -> bool {
        self.skills && self.has_selected_skills()
    }

    pub(crate) fn has_selected_skills(&self) -> bool {
        self.skills_status
            .as_ref()
            .is_none_or(|status| match &status.selection {
                AgentSkillSelection::All => !status.available.is_empty(),
                AgentSkillSelection::Custom { skills } => {
                    skills.iter().any(|name| status.available.contains(name))
                }
            })
    }

    pub(crate) fn knows_skills(&self) -> bool {
        self.skills_status.is_some()
    }

    fn installed_skills(&self) -> Option<bool> {
        let status = self.skills_status.as_ref()?;
        Some(status.state != AgentSkillsState::NotInstalled)
    }
}

impl State {
    pub(crate) fn onboarding_decision(&self) -> Onboarding {
        if self.onboarding != Pending
            || !self.live_mode
            || !self.is_connected()
            || !self.projects_loaded
        {
            return self.onboarding;
        }
        if self.projects.is_empty() && self.prefs.get(ONBOARDING_KEY).is_none() {
            Appearance
        } else {
            Hidden
        }
    }

    /// Decides once per launch whether setup opens.
    pub(crate) fn decide_onboarding(&mut self) {
        let decision = self.onboarding_decision();
        if self.onboarding == Pending && decision == Appearance {
            self.open_onboarding();
        } else {
            self.onboarding = decision;
        }
    }

    /// Opens setup at its first step, for the host this app runs on. Projects are those of the
    /// displayed host, so that host is shown first; unsaved changes elsewhere keep setup closed.
    pub(crate) fn open_onboarding(&mut self) {
        select_host(self, "");
        if self.active_host.is_some() {
            return;
        }
        self.select_settings_host(None);
        self.onboarding_setup = Setup {
            visit: self.onboarding_setup.visit + 1,
            // Read from the first step, so that the Projects step rarely waits.
            wanted: true,
            ..Setup::default()
        };
        self.onboarding = Appearance;
        request_host_providers(self);
    }

    pub(crate) fn complete_onboarding(&mut self) {
        self.prefs.set(
            ONBOARDING_KEY,
            json!({"completedAt": crate::locale_time::iso8601_now()}),
        );
        self.move_onboarding(Hidden);
    }

    fn move_onboarding(&mut self, step: Onboarding) {
        self.onboarding = step;
        self.onboarding_setup.visit += 1;
        self.onboarding_setup.confirm_uninstall = false;
        self.onboarding_setup.shows_pairing = false;
        self.remote_settings.devices.confirm = None;
    }

    pub(crate) fn enter_onboarding_step(&mut self, step: Onboarding) {
        self.move_onboarding(step);
        match step {
            Providers => request_host_providers(self),
            Projects => self.onboarding_setup.wanted = true,
            Orchestration => {
                self.onboarding_setup.errors.clear();
                self.request_remote_settings(None);
                if self.offers_skills() {
                    self.ask_skills(SkillsAction::Status);
                }
            }
            Phone => {
                self.request_remote_settings(None);
                self.fetch_host_devices();
            }
            _ => {}
        }
    }

    /// Moves on, or finishes setup from its last step.
    pub(crate) fn leave_onboarding_step(&mut self, compact: bool) {
        let steps = Onboarding::steps(*self.onboarding_setup.short.get_or_insert(compact));
        let next = steps.iter().position(|step| *step == self.onboarding);
        match next.and_then(|at| steps.get(at + 1)) {
            Some(step) => self.enter_onboarding_step(*step),
            None => self.complete_onboarding(),
        }
    }

    pub(crate) fn onboarding_back(&mut self) {
        let steps = Onboarding::steps(false);
        let at = steps.iter().position(|step| *step == self.onboarding);
        if let Some(at) = at.filter(|at| *at > 0) {
            self.enter_onboarding_step(steps[at - 1]);
        }
    }

    pub(crate) fn offers_suggestions(&self) -> bool {
        let features = self.server_info.as_ref().map(|info| &info.features);
        self.host_supports("projectSuggestions")
            && self.host_supports("stableProjectIdentity")
            && features.is_some_and(supports_project_add)
    }

    /// Asks about the enabled providers, once they are known.
    fn read_suggestions(&mut self) -> bool {
        if !self.onboarding_setup.wanted || !self.is_connected() || !self.offers_suggestions() {
            return false;
        }
        let Some(Ok(providers)) = &self.host_providers else {
            return false;
        };
        let enabled = providers.iter().filter(|p| p.enabled != Some(false));
        let enabled: BTreeSet<_> = enabled.map(|provider| provider.id.clone()).collect();
        let mut reading = Vec::new();
        for provider in &enabled {
            let ask = AddProjectAction::Recent(Some(provider.clone()));
            let Some(reply) = self.ask_projects(ask) else {
                return false;
            };
            reading.push((provider.clone(), reply));
        }
        let setup = &mut self.onboarding_setup;
        setup.wanted = false;
        setup.reading = reading;
        setup
            .history
            .retain(|provider, _| enabled.contains(provider));
        if enabled.is_empty() || !setup.history.is_empty() {
            self.merge_suggestions();
        }
        true
    }

    fn ask_projects(&self, action: AddProjectAction) -> Option<Reply> {
        let (reply, answer) = ProjectReply::channel();
        let command = BridgeCommand::AddProject { action, reply };
        (self.is_connected() && send_host_command(self, command)).then_some(answer)
    }

    /// The folders offered now, most recent first.
    pub(crate) fn project_suggestions(&self) -> impl Iterator<Item = &Suggestion> {
        let known: BTreeSet<_> = self.projects.iter().map(|p| p.root_path.as_str()).collect();
        let suggestions = self.onboarding_setup.suggestions.iter().flatten();
        suggestions.filter(move |offered| {
            !known.contains(offered.root.as_str())
                && !self.onboarding_setup.added.contains(&offered.root)
        })
    }

    fn checked_suggestions(&self) -> impl Iterator<Item = &Suggestion> {
        self.project_suggestions()
            .filter(|suggestion| self.onboarding_setup.is_checked(suggestion))
    }

    pub(crate) fn checked_suggestion_count(&self) -> usize {
        self.checked_suggestions().count()
    }

    pub(crate) fn add_checked_suggestions(&mut self, compact: bool) {
        if self.onboarding_setup.is_adding() {
            return;
        }
        let queue = self.checked_suggestions().map(|s| s.root.clone()).collect();
        self.onboarding_setup.failures.clear();
        self.onboarding_setup.adding = Some(Adding {
            queue,
            current: None,
            visit: self.onboarding_setup.visit,
            compact,
        });
    }

    pub(crate) fn offers_skills(&self) -> bool {
        self.settings_online() && self.settings_supports("skillManagement")
    }

    fn ask_skills(&self, action: SkillsAction) -> bool {
        self.settings_target_server_id().is_some_and(|id| {
            let server_id = id.to_owned();
            send_host_command(self, BridgeCommand::HostSkills { server_id, action })
        })
    }

    fn host_tools_enabled(&self) -> Option<bool> {
        self.remote_settings.daemon_config.as_ref()?;
        let enabled = self.host_config_bool("/tools/enabled");
        let enabled = enabled.or_else(|| self.host_config_bool("/mcp/injectIntoAgents"));
        Some(enabled.unwrap_or(true))
    }

    /// Brings the host in line with the switches. Removing skills deletes whole folders, so that
    /// asks first.
    pub(crate) fn apply_orchestration(&mut self, compact: bool, confirmed: bool) {
        if self.onboarding_setup.is_applying() {
            return;
        }
        let removes = self.offers_skills()
            && !self.onboarding_setup.installs_skills()
            && self.onboarding_setup.installed_skills() != Some(false);
        if removes && !confirmed {
            self.onboarding_setup.confirm_uninstall = true;
            return;
        }
        self.onboarding_setup.confirm_uninstall = false;
        self.onboarding_setup.errors.clear();
        self.onboarding_setup.applying = Some(Applying {
            tools: Work::Waiting,
            skills: Work::Waiting,
            visit: self.onboarding_setup.visit,
            compact,
        });
    }

    pub(super) fn apply_skills(
        &mut self,
        action: SkillsAction,
        result: Result<AgentSkillsStatusPayload, String>,
    ) {
        let done = result.as_ref().is_ok_and(|status| {
            (status.state == AgentSkillsState::NotInstalled) == (action == SkillsAction::Uninstall)
        });
        if let Ok(status) = result {
            self.onboarding_setup.skills_status = Some(status);
        } else if action == SkillsAction::Status {
            let failed = "オーケストレーションスキルのステータスを確認できません。";
            let failed = tr(self.settings.lang(), failed).to_owned();
            self.onboarding_setup.errors.push(failed);
        }
        if action != SkillsAction::Status
            && let Some(applying) = &mut self.onboarding_setup.applying
            && applying.skills == Work::Sent
        {
            applying.skills = if done { Work::Done } else { Work::Failed };
        }
    }

    fn poll_suggestions(&mut self) -> bool {
        let setup = &mut self.onboarding_setup;
        if setup.reading.is_empty() {
            return self.read_suggestions();
        }
        let before = setup.reading.len();
        let history = &mut setup.history;
        let mut closed = false;
        setup.reading.retain(|(provider, reply)| {
            match reply.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => closed = true,
                Ok(Ok(AddProjectResult::Recent(found))) => {
                    history.insert(provider.clone(), found);
                }
                // A provider that cannot read its history adds nothing.
                Ok(_) => _ = history.entry(provider.clone()).or_default(),
            }
            false
        });
        if closed {
            // The connection is gone: ask again on the next one.
            setup.reading.clear();
            setup.wanted = true;
        }
        if setup.reading.len() == before {
            return false;
        }
        self.merge_suggestions();
        true
    }

    /// One row per folder, most recent first, over every provider that answered.
    fn merge_suggestions(&mut self) {
        const WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;
        const MIN_SESSIONS: u64 = 3;
        let now = self.access_now_ms();
        let mut folders = BTreeMap::<&str, ProjectSuggestion>::new();
        for found in self.onboarding_setup.history.values().flatten() {
            folders
                .entry(&found.root_path)
                .and_modify(|folder| {
                    folder.session_count += found.session_count;
                    if folder.last_activity_at < found.last_activity_at {
                        folder.last_activity_at.clone_from(&found.last_activity_at);
                    }
                })
                .or_insert_with(|| found.clone());
        }
        let mut merged: Vec<_> = folders
            .into_values()
            .map(|folder| Suggestion {
                preselected: folder.session_count >= MIN_SESSIONS
                    && iso_millis(&folder.last_activity_at).is_some_and(|at| now - at <= WINDOW_MS),
                name: folder.display_name,
                root: folder.root_path,
                last_activity: folder.last_activity_at,
            })
            .collect();
        merged.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
        self.onboarding_setup.suggestions = Some(merged);
    }

    /// Adds the checked folders one by one, in the order shown.
    fn poll_adding(&mut self) -> bool {
        let Some(mut adding) = self.onboarding_setup.adding.take() else {
            return false;
        };
        if self.active_host.is_some() {
            // Setup was closed and another host is shown: the rest is not for that one.
            return true;
        }
        let mut changed = false;
        loop {
            if let Some((root, reply)) = &adding.current {
                let result = match reply.try_recv() {
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => Err(String::new()),
                    Ok(result) => result,
                };
                match result {
                    Ok(_) => _ = self.onboarding_setup.added.insert(root.clone()),
                    Err(error) => _ = self.onboarding_setup.failures.insert(root.clone(), error),
                }
                adding.current = None;
                changed = true;
            }
            let Some(root) = adding.queue.pop_front() else {
                let clean = self.onboarding_setup.failures.is_empty()
                    && self.checked_suggestion_count() == 0;
                if clean && adding.visit == self.onboarding_setup.visit {
                    self.leave_onboarding_step(adding.compact);
                }
                return true;
            };
            match self.ask_projects(AddProjectAction::Add(root.clone())) {
                Some(reply) => adding.current = Some((root, reply)),
                None => _ = self.onboarding_setup.failures.insert(root, String::new()),
            }
        }
        self.onboarding_setup.adding = Some(adding);
        changed
    }

    fn poll_orchestration(&mut self) -> bool {
        let Some(mut applying) = self.onboarding_setup.applying.take() else {
            return false;
        };
        if self.managed_host.is_some() {
            // Setup was closed and the settings show another host: what waits is not for that one.
            return true;
        }
        let before = (applying.tools, applying.skills);
        let settings = &self.remote_settings;
        let settled = !settings.busy && !settings.daemon_config_saving;
        let wanted = Some(self.onboarding_setup.tools);
        match applying.tools {
            Work::Waiting if settled && self.host_tools_enabled() == wanted => {
                applying.tools = Work::Done;
            }
            Work::Waiting if settled => {
                let enabled = self.onboarding_setup.tools;
                self.set_host_daemon_config(if self.settings_supports("daemonToolsConfig") {
                    json!({"tools": {"enabled": enabled}})
                } else {
                    json!({"mcp": {"injectIntoAgents": enabled}})
                });
                applying.tools = Work::Sent;
            }
            Work::Sent if settled => {
                applying.tools = if self.host_tools_enabled() == wanted {
                    Work::Done
                } else {
                    Work::Failed
                };
            }
            _ => {}
        }
        if applying.skills == Work::Waiting {
            let wanted = self.onboarding_setup.installs_skills();
            let action = if wanted {
                SkillsAction::Reconcile
            } else {
                SkillsAction::Uninstall
            };
            let settled =
                !self.offers_skills() || self.onboarding_setup.installed_skills() == Some(wanted);
            applying.skills = if settled {
                Work::Done
            } else if self.ask_skills(action) {
                Work::Sent
            } else {
                Work::Failed
            };
        } else if applying.skills == Work::Sent && !self.settings_online() {
            applying.skills = Work::Failed;
        }
        let after = (applying.tools, applying.skills);
        let open = |work| matches!(work, Work::Waiting | Work::Sent);
        if open(after.0) || open(after.1) {
            self.onboarding_setup.applying = Some(applying);
            return before != after;
        }
        let lang = self.settings.lang();
        if after.0 == Work::Failed {
            let failed = tr(lang, "ツールを更新できませんでした。");
            self.onboarding_setup.errors.push(failed.to_owned());
        }
        if after.1 == Work::Failed {
            let failed = if self.onboarding_setup.installs_skills() {
                "オーケストレーションスキルを更新できません。"
            } else {
                "オーケストレーションスキルをアンインストールできません。"
            };
            self.onboarding_setup
                .errors
                .push(tr(lang, failed).to_owned());
        }
        if after == (Work::Done, Work::Done) && applying.visit == self.onboarding_setup.visit {
            self.leave_onboarding_step(applying.compact);
        }
        true
    }

    pub(crate) fn poll_onboarding(&mut self, tx: &mut Tx) -> bool {
        let changed = self.poll_suggestions() | self.poll_adding() | self.poll_orchestration();
        let setup = &self.onboarding_setup;
        if !setup.reading.is_empty() || setup.is_adding() || setup.is_applying() {
            tx.wake_after(Duration::from_millis(50));
        }
        changed
    }
}

impl Setup {
    /// What a scene shows without a host.
    pub(crate) fn preview(&mut self, suggestions: Vec<Suggestion>, skills: serde_json::Value) {
        self.suggestions = Some(suggestions);
        self.skills_status = serde_json::from_value(skills).ok();
    }
}
