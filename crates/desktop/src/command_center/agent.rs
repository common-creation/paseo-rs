//! What ⌘K changes about the agent of the selected composer: its settings and its latest turn.
use super::{ActionKind, CommandAction, Sublist, selectable_models};
use crate::composer::{self, ConfigChange, ControlsView, ModeChoice, provider_switch};
use crate::i18n::{Lang, tr};
use crate::model_browser::{ProfileRow, profile_rows};
use crate::state::State;
use paseo_protocol::AgentRewindMode;

const PLAN_MODE: &str = "plan_mode";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentChoice {
    Thinking(String),
    Mode(String),
    Toggle { key: String, value: bool },
    Rewind(AgentRewindMode),
}

/// Upstream `isPlanningAgentMode`.
fn plans(mode: &ModeChoice) -> bool {
    mode.color_tier.as_deref() == Some("planning")
        || mode.id == "plan"
        || mode.id.ends_with("#plan")
}

/// The controls of the composer in use, unless its agent is being created.
pub(super) fn controls(state: &State) -> Option<ControlsView> {
    let key = state.focused_composer_key()?;
    composer::controls_view_for_owner(state, &key)
        .filter(|view| !provider_switch::locked(state, &view.target))
}

pub(crate) fn rewind_label(lang: Lang, mode: AgentRewindMode) -> &'static str {
    match mode {
        AgentRewindMode::Conversation => tr(lang, "会話を巻き戻す"),
        AgentRewindMode::Files => tr(lang, "ファイルを巻き戻す"),
        AgentRewindMode::Both => tr(lang, "会話とファイルを巻き戻す"),
    }
}

pub(super) fn profiles(state: &State) -> Vec<ProfileRow> {
    controls(state).map_or_else(Vec::new, |view| profile_rows(state, &view, ""))
}

pub(super) fn sublists(
    state: &State,
) -> impl Iterator<Item = (&'static str, Sublist, &'static [&'static str])> {
    let models: (_, _, &'static [_]) = (
        "switch-model",
        Sublist::Models,
        &[
            "switch model change model set model select model",
            "モデル モデルを切り替え モデルを変更 モデルを設定 モデルを選択",
        ],
    );
    let named: (_, _, &'static [_]) = (
        "apply-profile",
        Sublist::Profiles,
        &[
            "profile apply profile agent profile preset",
            "プロファイル プロファイルを適用 エージェントプロファイル プリセット",
        ],
    );
    let models = selectable_models(state).is_some().then_some(models);
    let named = (!profiles(state).is_empty()).then_some(named);
    models.into_iter().chain(named)
}

/// The settings and rewinds that a query finds (upstream `buildAgentControlContributions`).
pub(super) fn actions(state: &State, list: &mut Vec<CommandAction>) {
    if let Some(view) = controls(state) {
        settings(state, &view, list);
    }
    let lang = state.settings.lang();
    for mode in state.latest_rewind_modes() {
        let conversation: &'static [_] = &["rewind last turn", "rewind chat"];
        let (id, keywords) = match mode {
            AgentRewindMode::Conversation => ("conversation", conversation),
            AgentRewindMode::Files => ("files", &conversation[..1]),
            AgentRewindMode::Both => ("both", conversation),
        };
        list.push(CommandAction {
            id: format!("rewind-{id}"),
            label: rewind_label(lang, mode).into(),
            keywords,
            always_visible: false,
            checked: None,
            kind: ActionKind::Agent(AgentChoice::Rewind(mode)),
        });
    }
}

fn settings(state: &State, view: &ControlsView, list: &mut Vec<CommandAction>) {
    let lang = view.lang;
    let mut push = |id: String, path: [&str; 2], keywords, checked, choice| {
        list.push(CommandAction {
            id,
            label: path.join(" › "),
            keywords,
            always_visible: false,
            checked: Some(checked),
            kind: ActionKind::Agent(choice),
        });
    };
    if view.thinking.len() > 1 {
        for choice in &view.thinking {
            let label = composer::localized_thinking_label(lang, &choice.id, &choice.label);
            push(
                format!("thinking-{}", choice.id),
                [tr(lang, "思考"), &label],
                &["reasoning effort thinking think", "推論 思考レベル 考える"],
                view.thinking_id.as_ref() == Some(&choice.id),
                AgentChoice::Thinking(choice.id.clone()),
            );
        }
    }
    let selected = view.mode_id.as_ref();
    for mode in view.modes.iter().filter(|mode| !plans(mode)) {
        push(
            format!("mode-{}", mode.id),
            [tr(lang, "モード"), &composer::mode_label(mode)],
            &[
                "access permission approval mode",
                "アクセス 権限 承認 モード",
            ],
            selected == Some(&mode.id),
            AgentChoice::Mode(mode.id.clone()),
        );
    }
    let states = [
        (true, "on", tr(lang, "オン")),
        (false, "off", tr(lang, "オフ")),
    ];
    let plan = tr(lang, "プランモード");
    let planning: &'static [_] = &["plan planning plan mode", "プラン 計画 プランモード"];
    if !view.toggles.iter().any(|toggle| toggle.key == PLAN_MODE)
        && let Some(on) = view.modes.iter().find(|mode| plans(mode))
        && let Some(off) = mode_after_planning(state, view)
    {
        for (value, id, label) in states {
            push(
                format!("plan-mode-{id}"),
                [plan, label],
                planning,
                (selected == Some(&on.id)) == value,
                AgentChoice::Mode(if value { &on.id } else { off }.clone()),
            );
        }
    }
    for toggle in &view.toggles {
        let (name, keywords): (_, &'static [_]) = match toggle.key.as_str() {
            PLAN_MODE => (plan, planning),
            "fast_mode" => (
                toggle.label.as_str(),
                &["fast speed low latency", "高速 速度 低遅延"],
            ),
            // Upstream offers only these two here.
            _ => continue,
        };
        for (value, id, label) in states {
            let key = toggle.key.clone();
            push(
                format!("option-{key}-{id}"),
                [name, label],
                keywords,
                toggle.value == value,
                AgentChoice::Toggle { key, value },
            );
        }
    }
}

/// Upstream `resolveNonPlanningModeId`.
fn mode_after_planning<'a>(state: &State, view: &'a ControlsView) -> Option<&'a String> {
    let default = state.compose.catalogue(&view.provider);
    let default = default.and_then(|catalog| catalog.default_mode.as_ref());
    let modes = || view.modes.iter().filter(|mode| !plans(mode));
    modes()
        .find(|mode| Some(&mode.id) == default)
        .or_else(|| modes().next())
        .map(|mode| &mode.id)
}

pub(super) fn apply_profile(state: &mut State, id: &str) {
    if let Some(view) = controls(state) {
        composer::apply_profile(state, &view.target, id);
    }
}

pub(super) fn run(state: &mut State, action: &CommandAction, choice: &AgentChoice) {
    if action.checked == Some(true) {
        return;
    }
    let change = match choice {
        AgentChoice::Thinking(id) => ConfigChange::Thinking(Some(id.clone())),
        AgentChoice::Mode(id) => ConfigChange::Mode(id.clone()),
        AgentChoice::Toggle { key, value } => ConfigChange::Toggle {
            key: key.clone(),
            value: *value,
        },
        AgentChoice::Rewind(mode) => {
            return state.rewind_latest(*mode);
        }
    };
    composer::apply_change(state, change);
}

#[cfg(test)]
mod tests {
    use super::super::{CommandResult, command_results, run_command, toggle_command_center};
    use super::*;
    use crate::bridge::BridgeCommand;
    use crate::state::{Page, TimelineEntry, TimelineKind};
    use rune::{TextEdit, Tx};

    fn found(state: &mut State, query: &str) -> Vec<CommandAction> {
        if state.command_center.is_none() {
            toggle_command_center(state);
        }
        state.command_center.as_mut().unwrap().query = TextEdit::new(query);
        let results = command_results(state).into_iter();
        results
            .filter_map(|result| match result {
                CommandResult::Action(action) => Some(action),
                _ => None,
            })
            .collect()
    }

    fn ids(state: &mut State, query: &str) -> Vec<String> {
        found(state, query).into_iter().map(|a| a.id).collect()
    }

    fn choose(state: &mut State, query: &str, id: &str) {
        let actions = found(state, query);
        let action = actions.into_iter().find(|action| action.id == id);
        let action = action.unwrap_or_else(|| panic!("{id}"));
        run_command(state, &CommandResult::Action(action), &mut Tx::default());
    }

    #[test]
    fn settings_are_searched_and_changed_for_drafts_and_agents() {
        for draft in [true, false] {
            let mut state = State::default();
            if draft {
                crate::state::open_new_agent_tab(&mut state);
            }
            // Only a query finds them.
            let shown = ids(&mut state, "");
            assert!(!shown.iter().any(|id| id.starts_with("thinking-")));
            assert_eq!(found(&mut state, "low")[0].label, "思考 › Low");
            choose(&mut state, "reasoning effort", "thinking-low");
            let view = |state: &State| composer::controls_view(state).unwrap();
            assert_eq!(view(&state).thinking_id.as_deref(), Some("low"));
            for (query, id) in [
                ("推論", "thinking-"),
                ("権限", "mode-"),
                ("計画", "plan-mode-"),
            ] {
                let found = ids(&mut state, query);
                assert!(!found.is_empty() && found.iter().all(|found| found.starts_with(id)));
            }
            let low = &found(&mut state, "thinking")[..];
            let checked = |actions: &[CommandAction]| -> Vec<String> {
                let checked = actions.iter().filter(|a| a.checked == Some(true));
                checked.map(|a| a.id.clone()).collect()
            };
            assert_eq!(checked(low), ["thinking-low"]);

            // The mode for planning is a switch of its own.
            assert!(!ids(&mut state, "permission").contains(&"mode-plan".into()));
            choose(&mut state, "permission", "mode-default");
            assert_eq!(view(&state).mode_id.as_deref(), Some("default"));
            choose(&mut state, "plan mode", "plan-mode-on");
            assert_eq!(view(&state).mode_id.as_deref(), Some("plan"));
            assert_eq!(checked(&found(&mut state, "plan mode")), ["plan-mode-on"]);
            choose(&mut state, "plan mode", "plan-mode-off");
            assert_eq!(view(&state).mode_id.as_deref(), Some("auto"));

            let fast = |state: &State| {
                let toggles = view(state).toggles;
                toggles.iter().any(|t| t.key == "fast_mode" && t.value)
            };
            assert!(!fast(&state));
            choose(&mut state, "low latency", "option-fast_mode-on");
            assert!(fast(&state));
            let offered = ids(&mut state, "option");
            assert!(!offered.iter().any(|id| id.contains("ultracode")));
            // Choosing what is set already leaves it.
            choose(&mut state, "low latency", "option-fast_mode-on");
            assert!(fast(&state));
        }
    }

    #[test]
    fn profiles_apply_to_the_selected_composer() {
        let mut state = State::default();
        assert!(!ids(&mut state, "").contains(&"apply-profile".into()));
        state.compose.profiles = serde_json::from_value(serde_json::json!([
            {"id": "deep", "name": "Deep work", "provider": "claude", "model": "claude-fable-5-2",
             "thinkingOptionId": "high", "color": "blue"},
            {"id": "other", "name": "Elsewhere", "provider": "missing"}
        ]))
        .unwrap();
        crate::state::open_new_agent_tab(&mut state);
        choose(&mut state, "エージェントプロファイル", "apply-profile");
        assert_eq!(ids(&mut state, ""), ["profile-deep"]);
        // The summary finds it too.
        assert_eq!(ids(&mut state, "fable"), ["profile-deep"]);
        choose(&mut state, "deep", "profile-deep");
        assert!(state.command_center.is_none());
        let view = composer::controls_view(&state).unwrap();
        assert_eq!(view.model_id.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(view.thinking_id.as_deref(), Some("high"));
    }

    #[test]
    fn a_view_that_covers_the_composer_leaves_its_agent_alone() {
        let mut state = State::default();
        for (page, offered) in [
            (Page::Workspace, true),
            (Page::Settings, true),
            (Page::Schedules, false),
        ] {
            state.page = page;
            assert_eq!(
                ids(&mut state, "").contains(&"switch-model".into()),
                offered
            );
        }
        state.page = Page::Workspace;
        state.open_file_tab("a.rs");
        assert!(!ids(&mut state, "").contains(&"switch-model".into()));
        assert!(ids(&mut state, "thinking").is_empty());
    }

    #[test]
    fn the_latest_turn_rewinds() {
        let (commands, received) = std::sync::mpsc::channel();
        let mut state = State::default();
        state.bridge_commands = Some(commands);
        state.supports_rewind = true;
        assert!(ids(&mut state, "rewind").is_empty());
        let id = state.selected_agent.clone();
        let agent = state.agent_by_id_mut(&id).unwrap();
        agent.supports_rewind_conversation = true;
        agent.supports_rewind_files = true;
        let prompt = |id: &str, message: Option<&str>| TimelineEntry {
            id: id.into(),
            kind: TimelineKind::User,
            body: "Prompt".into(),
            message_id: message.map(str::to_owned),
            ..Default::default()
        };
        agent.timeline = vec![prompt("one", Some("m-1")), prompt("two", Some("m-2"))];
        assert_eq!(
            ids(&mut state, "rewind"),
            ["rewind-conversation", "rewind-files"]
        );
        assert_eq!(ids(&mut state, "rewind chat"), ["rewind-conversation"]);
        choose(&mut state, "rewind", "rewind-files");
        let sent = received.try_iter().find_map(|command| match command {
            BridgeCommand::Rewind {
                message_id, mode, ..
            } => Some((message_id, mode)),
            _ => None,
        });
        assert_eq!(sent, Some(("m-2".into(), AgentRewindMode::Files)));
        assert_eq!(state.announced_rewind(), Some(AgentRewindMode::Files));
        // One at a time, and not to the prompt before one the host does not know yet.
        assert!(ids(&mut state, "rewind").is_empty());
        state.pending_rewinds.clear();
        assert!(!ids(&mut state, "rewind").is_empty());
        let agent = state.agent_by_id_mut(&id).unwrap();
        agent.timeline.push(prompt("three", None));
        assert!(ids(&mut state, "rewind").is_empty());
    }
}
