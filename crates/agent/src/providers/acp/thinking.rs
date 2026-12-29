//! The thinking levels of the models of an ACP agent (upstream `deriveACPModelThinking`).

use std::collections::{BTreeMap, HashSet};

use paseo_protocol::AgentSelectOption;
use serde::Deserialize;
use serde_json::{Value, json};

use super::parse_select_options;

const CATEGORIES: &[&str] = &["thought_level", "reasoning_effort"];

/// The levels on offer, `None` when there is nothing to choose, and the one used by default.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Thinking {
    pub(super) options: Option<Vec<AgentSelectOption>>,
    pub(super) default: Option<String>,
}

/// What some agents tell about a model in its `_meta`.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Reasoning {
    supports_reasoning_effort: Option<bool>,
    reasoning_effort: Option<String>,
    reasoning_efforts: Option<Vec<Effort>>,
    /// Mistral Vibe lists only the ids.
    #[serde(rename = "thinking_levels")]
    thinking_levels: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Effort {
    id: String,
    value: Option<String>,
    label: String,
    description: Option<String>,
    #[serde(default)]
    default: bool,
}

impl Effort {
    fn option_id(&self) -> &str {
        self.value.as_deref().unwrap_or(&self.id)
    }
}

/// The option for the level, one that takes `value` if any does. A model can have a toggle for
/// thinking besides its levels, which go first.
pub(super) fn option_of_session<'a>(
    options: &'a [Value],
    value: Option<&str>,
) -> Option<&'a Value> {
    let found = options.iter().filter(|option| {
        let category = option["category"].as_str();
        category.is_some_and(|category| CATEGORIES.contains(&category))
    });
    let choices = |option: &Value| parse_select_options(option.get("options"));
    let takes = |option: &&Value| {
        value.is_none_or(|value| choices(option).iter().any(|choice| choice.id == value))
    };
    let is_toggle = |option: &&Value| {
        let choices = choices(option);
        choices
            .iter()
            .all(|choice| matches!(choice.id.as_str(), "true" | "false"))
    };
    let mut candidates = found.clone().filter(takes);
    let first = candidates.clone().next();
    let levels = candidates.find(|option| !is_toggle(option));
    levels.or(first).or_else(|| found.clone().next())
}

pub(super) fn is_offered(options: &[Value], level: Option<&str>) -> bool {
    let choices = option_of_session(options, level)
        .map(|option| parse_select_options(option.get("options")))
        .unwrap_or_default();
    choices
        .iter()
        .any(|choice| Some(choice.id.as_str()) == level)
}

/// The level that the session is on.
pub(super) fn current(options: &[Value]) -> Option<String> {
    let level = option_of_session(options, None)?["currentValue"].as_str()?;
    Some(level.to_owned())
}

/// The levels of the session, which are those of the model it is on.
pub(super) fn of_session(options: &[Value]) -> Thinking {
    let Some(option) = option_of_session(options, None) else {
        return Thinking::default();
    };
    let mut levels = parse_select_options(option.get("options"));
    let current = option["currentValue"].as_str();
    let mut default = None;
    for level in &mut levels {
        if default.is_none() && current == Some(level.id.as_str()) {
            level.is_default = Some(true);
            default = Some(level.id.clone());
        }
    }
    Thinking {
        options: (!levels.is_empty()).then_some(levels),
        default,
    }
}

/// The levels that `metadata` names for a model, else those of the session. `is_current` tells
/// that the session is on this model.
pub(super) fn of_model(
    metadata: Option<&BTreeMap<String, Value>>,
    is_current: bool,
    session: &Thinking,
) -> Thinking {
    let reasoning = metadata.map(|metadata| serde_json::from_value(json!(metadata)));
    let Ok(reasoning) = reasoning.unwrap_or_else(|| Ok(Reasoning::default())) else {
        return session.clone();
    };
    let detailed = reasoning.reasoning_efforts.is_some();
    let efforts = reasoning.reasoning_efforts.or_else(|| {
        let levels = reasoning.thinking_levels?.into_iter();
        let efforts = levels.map(|id| Effort {
            label: capitalize(&id),
            id,
            value: None,
            description: None,
            default: false,
        });
        Some(efforts.collect())
    });
    if reasoning.supports_reasoning_effort == Some(false)
        || efforts.as_ref().is_some_and(Vec::is_empty)
    {
        return Thinking::default();
    }
    let Some(efforts) = efforts else {
        return session.clone();
    };
    let ids: HashSet<&str> = efforts.iter().map(Effort::option_id).collect();
    if ids.contains("") || ids.len() != efforts.len() {
        return session.clone();
    }
    let on = session.default.as_deref();
    let marked = efforts.iter().find(|effort| effort.default);
    let default = [
        on.filter(|_| is_current),
        reasoning.reasoning_effort.as_deref(),
        marked.map(Effort::option_id),
        // Bare ids come without a default, so the model keeps the level that the agent is on.
        on.filter(|_| !detailed),
    ];
    let default = default.into_iter().flatten().find(|id| ids.contains(id));
    let options = efforts.iter().map(|effort| AgentSelectOption {
        id: effort.option_id().to_owned(),
        label: effort.label.clone(),
        description: effort.description.clone(),
        is_default: (default == Some(effort.option_id())).then_some(true),
        metadata: None,
    });
    Thinking {
        options: Some(options.collect()),
        default: default.map(str::to_owned),
    }
}

fn capitalize(text: &str) -> String {
    let mut characters = text.chars();
    let first = characters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(characters).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_go_before_a_toggle() {
        let select = |id: &str, current: &str, values: &[&str]| {
            let options: Vec<Value> = values.iter().map(|value| json!({"value": value})).collect();
            json!({"id": id, "category": "thought_level", "currentValue": current, "options": options})
        };
        let toggle = select("toggle", "true", &["true", "false"]);
        let options = [toggle, select("effort", "high", &["low", "high"])];
        assert_eq!(current(&options).as_deref(), Some("high"));
        for (value, id) in [("low", "effort"), ("false", "toggle"), ("other", "toggle")] {
            let found = option_of_session(&options, Some(value)).unwrap();
            assert_eq!(found["id"], id, "{value}");
        }
        assert_eq!(current(&options[..1]).as_deref(), Some("true"));
    }

    #[test]
    fn a_model_has_its_own_levels() {
        let options = [json!({
            "id": "effort", "category": "thought_level", "currentValue": "high",
            "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}],
        })];
        let session = of_session(&options);
        let shared = json!([["low", "Low"], ["high", "High"]]);
        let efforts = json!([
            {"id": "a", "value": "low", "label": "Little"},
            {"id": "max", "label": "Most", "description": "Slow", "default": true},
        ]);
        let own = json!([["low", "Little"], ["max", "Most"]]);
        for (metadata, is_current, levels, default) in [
            (json!({}), false, shared.clone(), json!("high")),
            (
                json!({"reasoningEfforts": efforts}),
                false,
                own.clone(),
                json!("max"),
            ),
            (
                json!({"reasoningEfforts": efforts, "reasoningEffort": "low"}),
                false,
                own.clone(),
                json!("low"),
            ),
            (
                json!({"reasoningEfforts": efforts, "reasoningEffort": "gone"}),
                false,
                own,
                json!("max"),
            ),
            (
                json!({"reasoningEfforts": [
                    {"id": "high", "label": "High"},
                    {"id": "low", "label": "Low", "default": true},
                ]}),
                true,
                json!([["high", "High"], ["low", "Low"]]),
                json!("high"),
            ),
            (
                json!({"thinking_levels": ["off"]}),
                false,
                json!([["off", "Off"]]),
                Value::Null,
            ),
            (
                json!({"thinking_levels": ["off", "high"]}),
                false,
                json!([["off", "Off"], ["high", "High"]]),
                json!("high"),
            ),
            // Nothing to choose.
            (json!({"thinking_levels": []}), true, json!([]), Value::Null),
            (
                json!({"supportsReasoningEffort": false, "reasoningEfforts": efforts}),
                true,
                json!([]),
                Value::Null,
            ),
            // What makes no sense says nothing.
            (
                json!({"thinking_levels": ["a", "a"]}),
                false,
                shared.clone(),
                json!("high"),
            ),
            (
                json!({"reasoningEfforts": "many"}),
                false,
                shared,
                json!("high"),
            ),
        ] {
            let map: BTreeMap<String, Value> = serde_json::from_value(metadata.clone()).unwrap();
            let found = of_model(Some(&map), is_current, &session);
            let options = found.options.iter().flatten();
            let marked: Vec<&str> = options
                .clone()
                .filter(|option| option.is_default == Some(true))
                .map(|option| option.id.as_str())
                .collect();
            let options: Vec<Value> = options
                .map(|option| json!([option.id, option.label]))
                .collect();
            assert_eq!(
                json!([options, found.default]),
                json!([levels, default]),
                "{metadata}"
            );
            assert_eq!(marked, Vec::from_iter(default.as_str()), "{metadata}");
        }
    }
}
