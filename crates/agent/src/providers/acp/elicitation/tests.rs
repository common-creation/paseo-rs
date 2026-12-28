use super::*;

fn form(properties: Value, required: &[&str]) -> Value {
    json!({"sessionId": "s", "mode": "form", "message": "The agent has a question.",
        "requestedSchema": {"type": "object", "required": required, "properties": properties}})
}

fn ask(properties: Value, required: &[&str]) -> (Asked, Form) {
    read(&form(properties, required)).expect("questions")
}

fn answer(form: &Form, answers: Value) -> Value {
    form.answer(&AgentPermissionResponse::Allow {
        selected_action_id: None,
        updated_input: Some([("answers".to_owned(), answers)].into()),
        updated_permissions: None,
    })
}

fn accepted(content: Value) -> Value {
    json!({"action": "accept", "content": content})
}

fn labels(question: &Value) -> Vec<&str> {
    let options = question["options"].as_array().unwrap().iter();
    options
        .map(|option| option["label"].as_str().unwrap())
        .collect()
}

#[test]
fn a_choice_takes_a_typed_answer_through_its_other_field() {
    let (asked, form) = ask(
        json!({
            "q1": {"type": "string", "title": "Pick a color:", "oneOf": [
                {"const": "1", "title": "(Recommended) Red"}, {"const": "2", "title": "Blue"}]},
            "q1_other": {"type": "string", "title": "Other", "description": "Your own color"},
        }),
        &[],
    );
    assert_eq!(asked.title, "Pick a color:");
    assert_eq!(
        asked.description.as_deref(),
        Some("The agent has a question.")
    );
    assert_eq!(
        asked.questions,
        [json!({
            "id": "q1", "header": "Question", "question": "Pick a color:",
            "options": [{"label": "(Recommended) Red"}, {"label": "Blue"}],
            "multiSelect": false, "allowOther": true, "allowEmpty": false,
            "placeholder": "Your own color",
        })]
    );
    let blue = answer(&form, json!({"Question": "Blue"}));
    assert_eq!(blue, accepted(json!({"q1": "2"})));
    let green = answer(&form, json!({"Question": "Green"}));
    assert_eq!(green, accepted(json!({"q1_other": "Green"})));
    let deny = AgentPermissionResponse::Deny {
        selected_action_id: None,
        message: None,
        interrupt: None,
    };
    assert_eq!(form.answer(&deny), json!({"action": "decline"}));
}

#[test]
fn an_other_choice_is_named_next_to_what_the_user_typed() {
    let other = json!({"const": "other", "title": "Other answer"});
    let (asked, form) = ask(
        json!({
            "a": {"type": "string", "title": "Approach", "description": "How?",
                "oneOf": [{"const": "0", "title": "Palette"}, {"const": "1", "title": "File"}, other]},
            "a_other": {"type": "string", "title": "Approach: Other answer"},
            "b": {"type": "array", "title": "Platforms", "description": "Which?", "minItems": 1,
                "items": {"anyOf": [{"const": "0", "title": "Web"}, {"const": "1", "title": "iOS"}, other]}},
            "b_other": {"type": "string", "title": "Platforms: Other answer"},
        }),
        &["a", "b"],
    );
    assert_eq!(asked.questions.len(), 2);
    assert_eq!(labels(&asked.questions[0]), ["Palette", "File"]);
    assert_eq!(labels(&asked.questions[1]), ["Web", "iOS"]);
    for (approach, platforms, content) in [
        ("File", "Web, iOS", json!({"a": "1", "b": ["0", "1"]})),
        (
            "Hybrid",
            "Web, Android",
            json!({"a": "other", "a_other": "Hybrid", "b": ["0", "other"], "b_other": "Android"}),
        ),
        (
            "Palette",
            "Desktop only",
            json!({"a": "0", "b": ["other"], "b_other": "Desktop only"}),
        ),
    ] {
        let given = answer(&form, json!({"Approach": approach, "Platforms": platforms}));
        assert_eq!(given, accepted(content));
    }
}

#[test]
fn every_way_to_list_choices_is_read() {
    let titled = json!([{"const": "a", "title": "Alpha"}, {"const": "b", "title": "Beta"}]);
    let (_, form) = ask(
        json!({
            "size": {"type": "string", "title": "Size", "description": "?", "enum": ["S", "M"]},
            "any": {"type": "array", "title": "Any", "description": "?", "items": {"anyOf": titled}},
            "one": {"type": "array", "title": "One", "description": "?", "items": {"oneOf": titled}},
            "flags": {"type": "array", "title": "Flags", "description": "?",
                "items": {"type": "string", "enum": ["fast", "strict"]}},
        }),
        &[],
    );
    let given = json!({"Size": "M", "Any": "Alpha, Beta", "One": "Beta", "Flags": "fast"});
    assert_eq!(
        answer(&form, given),
        accepted(json!({"size": "M", "any": ["a", "b"], "one": ["b"], "flags": ["fast"]}))
    );
}

#[test]
fn labels_stay_unique_and_apart_from_a_joined_answer() {
    let (asked, form) = ask(
        json!({
            "t": {"type": "array", "title": "Pick targets", "items": {"anyOf": [
                {"const": "ab", "title": "A, B"}, {"const": "a", "title": "A"},
                {"const": "b", "title": "B"}]}},
            "t_other": {"type": "string"},
        }),
        &[],
    );
    assert_eq!(labels(&asked.questions[0]), ["A,B", "A", "B"]);
    for (given, content) in [
        ("A, B", json!({"t": ["a", "b"]})),
        ("A,B", json!({"t": ["ab"]})),
        (
            "A,B, Teal, Navy",
            json!({"t": ["ab"], "t_other": "Teal, Navy"}),
        ),
        ("Teal, Navy", json!({"t_other": "Teal, Navy"})),
    ] {
        let given = answer(&form, json!({"Question": given}));
        assert_eq!(given, accepted(content));
    }

    let (asked, form) = ask(
        json!({"plan": {"type": "string", "title": "Plan", "description": "?", "oneOf": [
            {"const": "v1", "title": "Standard"}, {"const": "v2", "title": "Standard"},
            {"const": "v2", "title": "Standard"}]}}),
        &[],
    );
    let shown = labels(&asked.questions[0]);
    assert_eq!(shown, ["Standard", "Standard (v2)", "Standard (v2) 3"]);
    let given = answer(&form, json!({"Plan": "Standard (v2)"}));
    assert_eq!(given, accepted(json!({"plan": "v2"})));
}

#[test]
fn headers_are_short_and_unique() {
    let long = "Which deployment strategy should we use for the upcoming multi-region migration?";
    let (asked, _) = ask(
        json!({
            "first": {"type": "string", "title": long, "description": "Choose carefully."},
            "second": {"type": "string", "title": "Scope", "description": "First scope"},
            "third": {"type": "string", "title": "Scope", "description": "Second scope"},
            "fourth": {"type": "string", "title": "Same", "description": "Same"},
            "fifth": {"type": "string"},
        }),
        &[],
    );
    let headers: Vec<_> = asked.questions.iter().map(|q| &q["header"]).collect();
    assert_eq!(
        headers,
        ["Question 1", "Scope", "Scope (2)", "Question 4", "fifth"]
    );
    assert_eq!(
        asked.questions[0]["question"],
        format!("{long}\n\nChoose carefully.")
    );
    // Several questions go by what the agent said.
    assert_eq!(asked.title, "The agent has a question.");
}

#[test]
fn defaults_are_marked_and_stand_in_for_a_missing_answer() {
    let (asked, form) = ask(
        json!({
            "env": {"type": "string", "title": "Env", "description": "?", "default": "prod",
                "oneOf": [{"const": "dev", "title": "Dev"},
                    {"const": "prod", "title": "Prod", "description": "Live"}]},
            "regions": {"type": "array", "title": "Regions", "description": "?", "default": ["eu"],
                "items": {"anyOf": [{"const": "us", "title": "US"}, {"const": "eu", "title": "EU"}]}},
            "dry": {"type": "boolean", "title": "Dry run", "description": "?", "default": true},
            "tag": {"type": "string", "title": "Tag", "description": "?", "default": "v1"},
        }),
        &[],
    );
    let options: Vec<_> = asked
        .questions
        .iter()
        .map(|q| q["options"].clone())
        .collect();
    assert_eq!(
        options,
        [
            json!([{"label": "Dev"}, {"label": "Prod", "description": "Live (Default)"}]),
            json!([{"label": "US"}, {"label": "EU", "description": "Default"}, {"label": "None"}]),
            json!([{"label": "Yes", "description": "Default"}, {"label": "No"}]),
            json!([{"label": "v1", "description": "Default"}]),
        ]
    );
    assert_eq!(
        answer(&form, json!({})),
        accepted(json!({"env": "prod", "regions": ["eu"], "dry": true, "tag": "v1"}))
    );
    let given = json!({"Env": "Dev", "Regions": "None", "Dry run": "No", "Tag": " v2"});
    assert_eq!(
        answer(&form, given),
        accepted(json!({"env": "dev", "regions": [], "dry": false, "tag": " v2"}))
    );
}

#[test]
fn optional_answers_can_be_skipped_and_required_ones_cannot() {
    let extras = json!({"type": "array", "title": "Extras", "description": "?",
        "items": {"enum": ["None", "Docs"]}});
    let (asked, form) = ask(json!({"extras": extras}), &[]);
    let shown = labels(&asked.questions[0]);
    assert_eq!(shown, ["None", "Docs", "No selection"]);
    let given = answer(&form, json!({"Extras": "No selection"}));
    assert_eq!(given, accepted(json!({"extras": []})));

    let texts = json!({
        "name": {"type": "string", "title": "Name", "description": "?"},
        "note": {"type": "string", "title": "Note", "description": "?"},
    });
    let (asked, form) = ask(texts.clone(), &[]);
    assert!(asked.questions.iter().all(|q| q["dismissLabel"] == "Skip"));
    let given = answer(&form, json!({"Name": "", "Note": ""}));
    assert_eq!(given, accepted(json!({})));
    let (asked, form) = ask(texts, &["name"]);
    assert!(asked.questions.iter().all(|q| q["dismissLabel"].is_null()));
    let declined = json!({"action": "decline"});
    assert_eq!(answer(&form, json!({"Note": "x"})), declined);

    let (_, form) = ask(
        json!({
            "choice": {"type": "string", "title": "Choice", "description": "?", "enum": ["A"]},
            "flag": {"type": "boolean", "title": "Flag", "description": "?"},
        }),
        &["choice", "flag"],
    );
    for given in [
        json!({"Choice": "B", "Flag": "Yes"}),
        json!({"Choice": "A", "Flag": "Maybe"}),
        json!("bad"),
    ] {
        assert_eq!(answer(&form, given), declined);
    }
}

#[test]
fn a_typed_answer_does_not_replace_a_choice_that_must_be_made() {
    let mode = json!({"type": "string", "title": "Mode", "description": "?", "enum": ["fast"]});
    let notes = json!({"type": "string", "title": "Notes", "description": "?"});
    for required in ["q", "q_other"] {
        let (asked, _) = ask(json!({"q": mode, "q_other": notes}), &[required]);
        assert_eq!(asked.questions.len(), 2, "{required}");
    }
    let tags = json!({"type": "array", "title": "Tags", "description": "?", "minItems": 1,
        "items": {"enum": ["a", "b"]}});
    let (asked, form) = ask(json!({"tags": tags, "tags_other": notes}), &[]);
    assert_eq!(asked.questions.len(), 2);
    let given = answer(&form, json!({"Tags": "a", "Notes": ""}));
    assert_eq!(given, accepted(json!({"tags": ["a"]})));
}

#[test]
fn a_form_that_questions_cannot_ask_is_refused() {
    for field in [
        json!({"type": "number"}),
        json!({"type": "integer"}),
        json!({"type": "object"}),
        json!({"type": "string", "oneOf": []}),
        json!({"type": "string", "oneOf": [{"title": "Alpha"}]}),
        json!({"type": "string", "oneOf": [{"const": 1}]}),
        json!({"type": "string", "enum": []}),
        json!({"type": "string", "enum": [1]}),
        json!({"type": "string", "anyOf": [{"const": "a"}]}),
        json!({"type": "array"}),
        json!({"type": "array", "items": {"anyOf": []}}),
        json!({"type": "array", "items": {"oneOf": [{"title": "x"}]}}),
        json!("text"),
    ] {
        assert!(read(&form(json!({"f": field}), &[])).is_none(), "{field}");
    }
    assert!(read(&form(json!({}), &[])).is_none());
    let mut url = form(json!({"f": {"type": "string"}}), &[]);
    assert!(read(&url).is_some());
    url["mode"] = json!("url");
    assert!(read(&url).is_none());
}
