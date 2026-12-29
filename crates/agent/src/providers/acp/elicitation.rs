//! Shows a form that an ACP agent asks to fill as questions (upstream
//! `acp-internal/elicitation.ts`).

use std::collections::{HashMap, HashSet};

use paseo_protocol::AgentPermissionResponse;
use serde_json::{Map, Value, json};

use super::super::common::permission_updated_input;
use super::super::omp::questions::split_answer;

pub(super) const METHOD: &str = "elicitation/create";

const OTHER: &str = "other";
const YES: &str = "Yes";
const NO: &str = "No";
const DEFAULT: &str = "Default";
const LONGEST_HEADER: usize = 48;
const LONGEST_TITLE: usize = 120;

struct Choice {
    value: String,
    label: String,
    description: Option<String>,
}

/// The field for a typed answer next to that of the choices.
struct Other {
    key: String,
    /// Whether the choices have a value that announces it.
    announced: bool,
}

enum Kind {
    One {
        /// The label and value of each option.
        options: Vec<(String, String)>,
        default: Option<String>,
        other: Option<Other>,
    },
    Many {
        options: Vec<(String, String)>,
        defaults: Vec<String>,
        other: Option<Other>,
        least: f64,
        /// The label for no choice at all.
        none: Option<String>,
    },
    Switch(Option<bool>),
    Text(Option<String>),
}

struct Field {
    key: String,
    header: String,
    required: bool,
    kind: Kind,
}

/// The fields of a form, and how to answer them.
pub(super) struct Form(Vec<Field>);

pub(super) struct Asked {
    pub title: String,
    pub description: Option<String>,
    pub questions: Vec<Value>,
}

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn cut(text: &str, longest: usize) -> String {
    text.chars().take(longest).collect()
}

fn titled(value: &Value) -> Option<Vec<Choice>> {
    let entries = value.as_array().filter(|entries| !entries.is_empty())?;
    let choice = |entry: &Value| {
        let value = entry["const"].as_str()?;
        let title = &entry["title"];
        (title.is_null() || title.is_string()).then(|| Choice {
            value: value.to_owned(),
            label: text(title).unwrap_or(value).to_owned(),
            description: text(&entry["description"]).map(str::to_owned),
        })
    };
    entries.iter().map(choice).collect()
}

fn listed(value: &Value) -> Option<Vec<Choice>> {
    let entries = value.as_array().filter(|entries| !entries.is_empty())?;
    let choice = |entry: &Value| {
        let value = entry.as_str()?.to_owned();
        Some(Choice {
            label: value.clone(),
            value,
            description: None,
        })
    };
    entries.iter().map(choice).collect()
}

/// The choices of a field: `Ok(None)` when it takes any text, and `Err` for those that cannot be
/// shown.
fn choices(schema: &Value) -> Result<Option<Vec<Choice>>, ()> {
    let given = |value: &Value| !value.is_null();
    if schema["type"] == "array" {
        let items = &schema["items"];
        let found = if given(&items["anyOf"]) {
            titled(&items["anyOf"])
        } else if given(&items["oneOf"]) {
            titled(&items["oneOf"])
        } else {
            listed(&items["enum"])
        };
        return found.map(Some).ok_or(());
    }
    if given(&schema["oneOf"]) {
        titled(&schema["oneOf"]).map(Some).ok_or(())
    } else if given(&schema["enum"]) {
        listed(&schema["enum"]).map(Some).ok_or(())
    } else if given(&schema["anyOf"]) {
        Err(())
    } else {
        Ok(None)
    }
}

fn least(schema: &Value) -> f64 {
    schema["minItems"].as_f64().unwrap_or_default().max(0.)
}

/// The fields that only take what the user types instead of a choice, by the field they belong
/// to. Such an answer must not leave out a choice that has to be made.
fn typed_answers<'a>(
    properties: &'a Map<String, Value>,
    required: &HashSet<&str>,
) -> HashMap<&'a str, (String, &'a Value)> {
    let mut found = HashMap::new();
    for (key, schema) in properties {
        let selects = matches!(schema["type"].as_str(), Some("string" | "array"));
        let Some(options) = selects
            .then(|| choices(schema))
            .and_then(Result::ok)
            .flatten()
        else {
            continue;
        };
        let other = format!("{key}_other");
        let Some(typed) = properties.get(&other) else {
            continue;
        };
        let plain = typed["type"] == "string" && matches!(choices(typed), Ok(None));
        let must_choose =
            required.contains(key.as_str()) || (schema["type"] == "array" && least(schema) > 0.);
        let announced = options.iter().any(|option| option.value == OTHER);
        if plain && !required.contains(other.as_str()) && (announced || !must_choose) {
            found.insert(key.as_str(), (other, typed));
        }
    }
    found
}

/// Labels are what the card answers with, so each is unique. It joins several with ", ".
fn labelled(
    choices: &[Choice],
    many: bool,
    defaults: &[String],
) -> (Vec<(String, String)>, Vec<Value>) {
    let clean = |text: &str| {
        if !many {
            return text.to_owned();
        }
        let mut parts = text.split(',');
        let mut joined = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            joined.push(',');
            joined.push_str(part.trim_start());
        }
        joined
    };
    let mut options: Vec<(String, String)> = Vec::new();
    let mut cards = Vec::new();
    for (index, choice) in choices.iter().enumerate() {
        let used = |label: &str| options.iter().any(|(own, _)| own == label);
        let mut label = clean(if choice.label.is_empty() {
            &choice.value
        } else {
            &choice.label
        });
        if used(&label) {
            label = format!("{label} ({})", clean(&choice.value));
        }
        let mut suffix = index + 1;
        while used(&label) {
            label = format!("{label} {suffix}");
            suffix += 1;
        }
        let mut card = json!({"label": label});
        let default = defaults.contains(&choice.value);
        match (&choice.description, default) {
            (Some(text), true) => card["description"] = json!(format!("{text} ({DEFAULT})")),
            (Some(text), false) => card["description"] = json!(text),
            (None, true) => card["description"] = json!(DEFAULT),
            (None, false) => {}
        }
        cards.push(card);
        options.push((label, choice.value.clone()));
    }
    (options, cards)
}

/// The short name of a question, which its answer goes by, and the question itself.
fn worded(
    key: &str,
    schema: &Value,
    fallback: &str,
    used: &mut HashSet<String>,
) -> (String, String) {
    let short = |text: &str| text.encode_utf16().count() <= LONGEST_HEADER && !text.contains('\n');
    let (header, question) = match (text(&schema["title"]), text(&schema["description"])) {
        (Some(title), Some(description)) if title == description => (fallback, title.to_owned()),
        (Some(title), Some(description)) if short(title) => (title, description.to_owned()),
        (Some(title), Some(description)) => (fallback, format!("{title}\n\n{description}")),
        (Some(only), None) | (None, Some(only)) => (fallback, only.to_owned()),
        (None, None) => (if short(key) { key } else { fallback }, key.to_owned()),
    };
    let mut unique = header.to_owned();
    let mut suffix = 2;
    while !used.insert(unique.clone()) {
        unique = format!("{header} ({suffix})");
        suffix += 1;
    }
    (unique, question)
}

/// The questions of a form, or `None` for a request that they cannot ask.
pub(super) fn read(params: &Value) -> Option<(Asked, Form)> {
    let schema = &params["requestedSchema"];
    let object = schema.get("type").is_none_or(|kind| kind == "object");
    if params["mode"] != "form" || !object {
        return None;
    }
    let properties = schema["properties"].as_object()?;
    let required = schema["required"].as_array().into_iter().flatten();
    let required: HashSet<&str> = required.filter_map(Value::as_str).collect();
    let typed = typed_answers(properties, &required);
    let absorbed: HashSet<&str> = typed.values().map(|(key, _)| key.as_str()).collect();
    let shown: Vec<_> = properties
        .iter()
        .filter(|(key, _)| !absorbed.contains(key.as_str()))
        .collect();

    let mut headers = HashSet::new();
    let mut questions = Vec::new();
    let mut fields = Vec::new();
    for (index, (key, schema)) in shown.iter().enumerate() {
        let fallback = if shown.len() == 1 {
            "Question".to_owned()
        } else {
            format!("Question {}", index + 1)
        };
        let (header, question) = worded(key, schema, &fallback, &mut headers);
        let mut question = json!({"id": key, "header": header, "question": question});
        let required = required.contains(key.as_str());
        let kind = ask(schema, required, typed.get(key.as_str()), &mut question)?;
        questions.push(question);
        fields.push(Field {
            key: (*key).clone(),
            header,
            required,
            kind,
        });
    }
    let first = questions.first()?;
    let title = match text(&schema["title"]) {
        Some(title) => title,
        None if questions.len() == 1 => {
            let question = first["question"].as_str().unwrap_or_default();
            question.lines().next().unwrap_or_default().trim()
        }
        None => text(&params["message"]).unwrap_or_default(),
    };
    let title = if title.is_empty() {
        format!("Questions ({})", questions.len())
    } else {
        cut(title, LONGEST_TITLE)
    };
    let optional_text =
        |question: &Value| question["options"] == json!([]) && question["allowEmpty"] == true;
    // The card then sends an answer instead of a refusal.
    if questions.iter().all(optional_text) {
        for question in &mut questions {
            question["dismissLabel"] = json!("Skip");
        }
    }
    let asked = Asked {
        title,
        description: text(&params["message"]).map(str::to_owned),
        questions,
    };
    Some((asked, Form(fields)))
}

/// Completes the question of a field, or returns `None` when it cannot be asked.
fn ask(
    schema: &Value,
    required: bool,
    typed: Option<&(String, &Value)>,
    question: &mut Value,
) -> Option<Kind> {
    let mut card = |options: Vec<Value>, many: bool, other: bool, empty: bool| {
        question["options"] = json!(options);
        question["multiSelect"] = json!(many);
        question["allowOther"] = json!(other);
        question["allowEmpty"] = json!(empty);
    };
    let many = schema["type"] == "array";
    match schema["type"].as_str()? {
        "boolean" => {
            let default = schema["default"].as_bool();
            let option = |label: &str, own: bool| {
                if default == Some(own) {
                    json!({"label": label, "description": DEFAULT})
                } else {
                    json!({"label": label})
                }
            };
            card(
                vec![option(YES, true), option(NO, false)],
                false,
                false,
                false,
            );
            return Some(Kind::Switch(default));
        }
        "string" | "array" => {}
        _ => return None,
    }
    let Some(mut choices) = choices(schema).ok()? else {
        let default = schema["default"].as_str();
        let prefilled = default.filter(|text| !text.is_empty());
        let options = prefilled.map(|text| json!({"label": text, "description": DEFAULT}));
        card(
            options.into_iter().collect(),
            false,
            true,
            prefilled.is_some() || !required,
        );
        return Some(Kind::Text(default.map(str::to_owned)));
    };
    let other = typed.map(|(key, _)| {
        let before = choices.len();
        choices.retain(|choice| choice.value != OTHER);
        Other {
            key: key.clone(),
            announced: choices.len() < before,
        }
    });
    let offered = |value: &&str| choices.iter().any(|choice| choice.value == **value);
    let mut defaults: Vec<String> = Vec::new();
    let given = match &schema["default"] {
        Value::Array(values) if many => values.iter().filter_map(Value::as_str).collect(),
        Value::String(value) if !many => vec![value.as_str()],
        _ => Vec::new(),
    };
    for value in given.iter().filter(|value| offered(value)) {
        if !defaults.iter().any(|own| own == value) {
            defaults.push((*value).to_owned());
        }
    }
    let (options, mut cards) = labelled(&choices, many, &defaults);
    let least = if many { least(schema) } else { 0. };
    // The card sends nothing only beside a text input.
    let none = (many && other.is_none() && !required && least == 0.).then(|| {
        let taken = options.iter().any(|(label, _)| label == "None");
        if taken { "No selection" } else { "None" }.to_owned()
    });
    cards.extend(none.iter().map(|label| json!({"label": label})));
    card(cards, many, other.is_some(), !defaults.is_empty());
    let placeholder = typed.and_then(|(_, schema)| text(&schema["description"]));
    if let Some(placeholder) = placeholder {
        question["placeholder"] = json!(placeholder);
    }
    Some(if many {
        Kind::Many {
            options,
            defaults,
            other,
            least,
            none,
        }
    } else {
        Kind::One {
            options,
            default: defaults.pop(),
            other,
        }
    })
}

impl Field {
    /// What the form gets for an answer, or `None` when it does not fit.
    fn values(&self, answer: Option<&str>) -> Option<Vec<(String, Value)>> {
        let own = |value: Value| vec![(self.key.clone(), value)];
        let typed = answer.unwrap_or_default().trim();
        let unanswered = |default: Option<Value>, required: bool| match default {
            Some(default) => Some(own(default)),
            None => (!required).then(Vec::new),
        };
        let value_of = |options: &[(String, String)], label: &str| {
            let (_, value) = options.iter().find(|(own, _)| own == label)?;
            Some(value.clone())
        };
        match &self.kind {
            Kind::Switch(default) => match typed {
                "" => unanswered(default.map(Value::from), self.required),
                YES => Some(own(json!(true))),
                NO => Some(own(json!(false))),
                _ => None,
            },
            Kind::Text(default) => match answer {
                Some(answer) if !typed.is_empty() => Some(own(json!(answer))),
                _ => unanswered(default.as_ref().map(|text| json!(text)), self.required),
            },
            Kind::One {
                options,
                default,
                other,
            } => {
                if typed.is_empty() {
                    return unanswered(default.as_ref().map(|value| json!(value)), self.required);
                }
                if let Some(value) = value_of(options, typed) {
                    return Some(own(json!(value)));
                }
                let other = other.as_ref()?;
                let mut values = Vec::new();
                if other.announced {
                    values = own(json!(OTHER));
                }
                values.push((other.key.clone(), json!(typed)));
                Some(values)
            }
            Kind::Many {
                options,
                defaults,
                other,
                least,
                none,
            } => {
                if typed.is_empty() {
                    let default = (!defaults.is_empty()).then(|| json!(defaults));
                    return unanswered(default, self.required || *least > 0.);
                }
                let labels = options.iter().map(|(label, _)| label).chain(none);
                let labels: Vec<String> = labels.cloned().collect();
                let (picked, custom) = split_answer(typed, &labels);
                let picked = picked.iter().filter_map(|label| value_of(options, label));
                let mut chosen: Vec<String> = picked.collect();
                let custom = match custom {
                    Some(custom) => Some((other.as_ref()?, custom)),
                    None => None,
                };
                if let Some((other, _)) = &custom
                    && other.announced
                {
                    chosen.push(OTHER.to_owned());
                }
                let enough = chosen.len() as f64 >= *least && !(self.required && chosen.is_empty());
                if !enough && custom.as_ref().is_none_or(|(other, _)| other.announced) {
                    return None;
                }
                let mut values = Vec::new();
                if !chosen.is_empty() || (custom.is_none() && none.is_some()) {
                    values = own(json!(chosen));
                }
                if let Some((other, custom)) = custom {
                    values.push((other.key.clone(), json!(custom)));
                }
                Some(values)
            }
        }
    }
}

impl Form {
    pub(super) fn answer(&self, response: &AgentPermissionResponse) -> Value {
        self.content(response).map_or_else(
            || json!({"action": "decline"}),
            |content| json!({"action": "accept", "content": content}),
        )
    }

    fn content(&self, response: &AgentPermissionResponse) -> Option<Map<String, Value>> {
        if matches!(response, AgentPermissionResponse::Deny { .. }) {
            return None;
        }
        let input = permission_updated_input(response);
        let answers = input.and_then(|input| input.get("answers"));
        let mut content = Map::new();
        for field in &self.0 {
            let answer = answers.and_then(|answers| answers.get(&field.header)?.as_str());
            content.extend(field.values(answer)?);
        }
        Some(content)
    }
}

#[cfg(test)]
mod tests;
