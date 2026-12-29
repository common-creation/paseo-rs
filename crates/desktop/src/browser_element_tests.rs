use super::*;
use crate::browser_webview::{
    WebviewEvent,
    fake::{FakeCall, FakeWebviews},
};
use serde_json::json;

fn with_page() -> (State, String, FakeWebviews) {
    let mut state = State::default();
    state.open_browser_tab(Some("https://example.com/".into()));
    let id = state.browsers.keys().next().unwrap().clone();
    let fake = FakeWebviews::new();
    state.browser_webview_available = true;
    {
        let mut tabs = state.browser_tabs.borrow_mut();
        tabs.set_factory(Some(fake.factory()));
        tabs.ensure(&id, "", None, Arc::new(|_| {})).unwrap();
    }
    fake.take_calls();
    (state, id, fake)
}

fn token(state: &State, id: &str) -> String {
    match &state.browsers[id].element {
        Some(ElementPick::Selecting { token, .. }) => token.clone(),
        _ => panic!("not selecting"),
    }
}

fn report(state: &mut State, id: &str, mut value: serde_json::Value, token: &str) {
    value["paseoElement"] = json!(1);
    value["token"] = json!(token);
    state.apply_browser_event(id, WebviewEvent::Ipc(value.to_string()));
}

fn save_button() -> serde_json::Value {
    json!({"element": {
        "tag": "button",
        "text": " Save\n changes ",
        "selector": "main > button:nth-of-type(2)",
        "url": "https://example.com/form",
        "outerHTML": format!("<button>{}</button>", "あ".repeat(900)),
        "computedStyles": {"font-size": "14px", "display": "block"},
        "boundingRect": {"x": -4, "y": 10, "width": 80, "height": 24},
        "reactSource": {"fileName": "form.tsx", "lineNumber": 12, "columnNumber": null, "componentName": "Save"},
        "parentChain": ["main.page", "body", "html", "x"]
    }})
}

#[test]
fn a_picked_element_joins_the_message_with_its_picture_and_comment() {
    let (mut state, id, fake) = with_page();
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let calls = fake.take_calls();
    assert!(
        matches!(&calls[..], [(_, FakeCall::Evaluate(script)), (_, FakeCall::Focus)]
        if script.contains("__paseo-select-mode"))
    );
    let token = token(&state, &id);

    report(&mut state, &id, save_button(), "another pick");
    assert!(state.browser_annotation_key(&id).is_none());
    report(&mut state, &id, save_button(), &token);
    assert!(state.browser_annotation_key(&id).is_some());
    let call_id = format!("{CALL_PREFIX}{token}");
    assert_eq!(
        fake.take_calls(),
        [
            (id.clone(), FakeCall::TakeScreenshot(call_id.clone(), None)),
            (id.clone(), FakeCall::FocusApp),
        ]
    );
    state.apply_browser_event(
        &id,
        WebviewEvent::Screenshot {
            call_id,
            result: Ok(ScreenshotImage {
                png: vec![1, 2, 3],
                width: 80,
                height: 24,
            }),
        },
    );
    *state.browser_annotation_comment(&id) = TextEdit::new(" Make it green ");
    let key = state.pull_request_chat().unwrap();
    state.attach_browser_element(&id);
    assert!(state.browsers[&id].element.is_none());

    let attached = state.compose.attachments[&key].clone();
    assert_eq!(attached.len(), 1);
    assert_eq!(attached[0].name, "button");
    let (images, ready) = crate::composer::outgoing_attachments(&attached);
    let [image] = &images[..] else {
        panic!("one picture expected");
    };
    assert!(
        matches!(&image.source, ImageSource::File { name, bytes } if name == "element-button.png" && **bytes == [1, 2, 3])
    );
    let [AgentAttachment::Text { title, text, .. }] = &ready[..] else {
        panic!("text expected");
    };
    assert_eq!(
        *title,
        OptionalNullable::Value("Browser element · button".into())
    );
    let html = format!("<button>{}...", "あ".repeat(792));
    assert_eq!(
        *text,
        [
            "<browser-element url=\"https://example.com/form\">",
            "  source: Save @ form.tsx:12",
            "  selector: main > button:nth-of-type(2)",
            "  text: \"Save\\n changes\"",
            "  size: 80x24",
            "  styles: display: block; font-size: 14px",
            "  parents: main.page > body > html",
            "  feedback: Make it green",
            &format!("  html: {html}"),
            "</browser-element>",
        ]
        .join("\n")
    );

    // Another chat of the workspace shows it too.
    crate::state::open_new_agent_tab(&mut state);
    state.sync_composer_owner();
    let draft = state.workspace_composer_key().unwrap();
    assert_ne!(draft, key);
    assert_eq!(state.compose.attachments[&draft], attached);
    assert_eq!(state.compose.attachments[&key], attached);

    // One picked while the chat's agent is being created waits for that agent.
    state.compose.creating.insert(
        draft.clone(),
        crate::composer::Creation {
            prompt: "Start".into(),
            tab_closed: false,
            attachments: Vec::new(),
        },
    );
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let pick = self::token(&state, &id);
    report(&mut state, &id, save_button(), &pick);
    state.attach_browser_element(&id);
    state.sync_composer_owner();
    assert_eq!(state.compose.attachments[&draft].len(), 1);
    state.compose.creating.remove(&draft);
    state.sync_composer_owner();
    assert_eq!(state.compose.attachments[&draft].len(), 2);

    // Closing a chat leaves them to the others. Dropping one drops it everywhere.
    state.compose.forget_draft(&draft);
    state.sync_composer_owner();
    assert_eq!(state.compose.attachments[&draft].len(), 2);
    crate::composer::remove_attachment(&mut state, attached[0].id);
    state.sync_composer_owner();
    assert_eq!(state.compose.attachments[&draft].len(), 1);
    assert!(!state.compose.attachments.contains_key(&key));

    // What was sent comes back to every chat if the send fails.
    let sent = state.compose.take_attachments(&draft);
    state.sync_composer_owner();
    assert!(state.compose.attachments.is_empty());
    state.compose.attachments.insert(key.clone(), sent.clone());
    state.sync_composer_owner();
    assert_eq!(state.compose.attachments[&draft], sent);
}

#[test]
fn the_page_numbers_the_attached_elements() {
    let (mut state, id, fake) = with_page();
    let scripts = |fake: &FakeWebviews| -> Vec<String> {
        fake.take_calls()
            .into_iter()
            .filter_map(|(_, call)| match call {
                FakeCall::Evaluate(script) => Some(script),
                _ => None,
            })
            .collect()
    };
    for url in ["https://example.com/other", "https://example.com/form"] {
        state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
        let pick = token(&state, &id);
        let mut element = save_button();
        element["element"]["url"] = json!(url);
        report(&mut state, &id, element, &pick);
        state.attach_browser_element(&id);
    }
    scripts(&fake);
    state.sync_browser_markers();
    assert!(scripts(&fake).is_empty(), "both came from other pages");

    let form = || WebviewEvent::PageLoadFinished("https://example.com/form".into());
    let numbered = |scripts: &[String]| matches!(scripts, [script] if script.ends_with(r#"([[2,"main > button:nth-of-type(2)"]]);"#));
    state.apply_browser_event(&id, form());
    state.sync_browser_markers();
    assert!(numbered(&scripts(&fake)));
    state.sync_browser_markers();
    assert!(scripts(&fake).is_empty());
    // A reloaded document starts without them.
    state.apply_browser_event(&id, form());
    state.sync_browser_markers();
    assert!(numbered(&scripts(&fake)));

    let last = state.compose.browser_elements[1].1.id;
    crate::composer::remove_attachment(&mut state, last);
    state.sync_browser_markers();
    assert_eq!(scripts(&fake), [CLEAR_MARKERS]);
}

#[test]
fn a_screenshot_goes_to_the_clipboard() {
    let (state, id, fake) = with_page();
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), rune::Env::new(true, 1.));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let png = ClipboardImage::from_rgba(1, 1, &[0, 0, 0, 255])
        .unwrap()
        .png()
        .to_vec();
    for (captured, notice) in [
        (true, "スクリーンショットをクリップボードにコピーしました"),
        (false, "要素をクリップボードにコピーしました"),
    ] {
        rt.state.toggle_browser_element_at(&id, Purpose::Copy, 0);
        let pick = token(&rt.state, &id);
        report(&mut rt.state, &id, save_button(), &pick);
        assert!(rt.state.browser_annotation_key(&id).is_none());
        let calls = fake.take_calls();
        assert!(matches!(
            calls.last(),
            Some((_, FakeCall::TakeScreenshot(..)))
        ));
        let result = if captured {
            Ok(ScreenshotImage {
                png: png.clone(),
                width: 1,
                height: 1,
            })
        } else {
            Err(ScreenshotError::Failed("gone".into()))
        };
        let call_id = format!("{CALL_PREFIX}{pick}");
        rt.state
            .apply_browser_event(&id, WebviewEvent::Screenshot { call_id, result });
        rt.update(|state, tx| state.drain_element_copy(tx));
        for _ in 0..3 {
            rt.frame(0.);
        }
        assert_eq!(
            crate::sidebar_archive::take_toast(&mut rt.state).as_deref(),
            Some(notice)
        );
        let content = clipboard.content().unwrap();
        assert!(content.text().starts_with("<browser-element url="));
        assert!(!content.text().contains("feedback:"));
        assert_eq!(content.image().is_some(), captured);
    }
    assert!(rt.state.compose.browser_elements.is_empty());
}

#[test]
fn picking_stops_when_cancelled_navigated_or_out_of_time() {
    let (mut state, id, fake) = with_page();
    let stopped = |fake: &FakeWebviews| {
        fake.take_calls()
            .iter()
            .any(|(_, call)| matches!(call, FakeCall::Evaluate(script) if script == CANCEL))
    };
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    assert!(state.browsers[&id].element.is_none() && stopped(&fake));

    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let pick = token(&state, &id);
    report(&mut state, &id, json!({"cancelled": true}), &pick);
    assert!(state.browsers[&id].element.is_none());
    assert!(crate::sidebar_archive::take_toast(&mut state).is_none());

    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let pick = token(&state, &id);
    report(&mut state, &id, json!({"failed": "loading"}), &pick);
    assert!(state.browsers[&id].element.is_none());
    assert!(crate::sidebar_archive::take_toast(&mut state).is_some());

    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    state.apply_browser_event(&id, WebviewEvent::PageLoadStarted("https://a.test/".into()));
    assert!(state.browsers[&id].element.is_none());
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    assert!(state.browsers[&id].element.is_none(), "still loading");
    assert!(crate::sidebar_archive::take_toast(&mut state).is_some());
    state.apply_browser_event(
        &id,
        WebviewEvent::PageLoadFinished("https://a.test/".into()),
    );

    state.toggle_browser_element_at(&id, Purpose::Annotate, 5);
    fake.take_calls();
    assert_eq!(state.expire_browser_elements(1_005), (false, Some(29_000)));
    assert_eq!(state.expire_browser_elements(30_005), (true, None));
    assert!(state.browsers[&id].element.is_none() && stopped(&fake));
    assert!(crate::sidebar_archive::take_toast(&mut state).is_some());
}

#[test]
fn the_card_takes_a_comment_and_the_keyboard() {
    let (mut state, id, _fake) = with_page();
    state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let pick = token(&state, &id);
    report(&mut state, &id, save_button(), &pick);
    let env = rune::Env::new(true, 1.);
    let mut rt = rune::Runtime::new(state, crate::view, (1280., 800.), env);
    rt.frame(0.);
    let key = comment_key(&id);
    rt.click(&key);
    let press = |rt: &mut rune::Runtime<State>, key: rune::Key, mods: rune::Mods| {
        let mut event = rune::KeyEvent::from(key);
        event.mods = mods;
        rt.key(event);
        rt.frame(0.);
    };
    press(
        &mut rt,
        rune::Key::Text("Bigger".into()),
        Default::default(),
    );
    let save = rune::Mods {
        cmd: true,
        ..Default::default()
    };
    press(&mut rt, rune::Key::Enter, save);
    assert!(rt.find(&key).is_none());
    let chat = rt.state.pull_request_chat().unwrap();
    let attached = |rt: &rune::Runtime<State>| rt.state.compose.attachments[&chat].clone();
    let AttachmentKind::BrowserElement { value, .. } = &attached(&rt)[0].kind else {
        panic!("text expected");
    };
    assert!(
        matches!(&**value, AgentAttachment::Text { text, .. } if text.contains("feedback: Bigger"))
    );

    rt.state
        .toggle_browser_element_at(&id, Purpose::Annotate, 0);
    let pick = token(&rt.state, &id);
    report(&mut rt.state, &id, save_button(), &pick);
    rt.update(|_, _| {});
    rt.frame(0.);
    // The card hears the keys wherever they go.
    let composer = rt.state.composer_input_key(&chat);
    rt.update(move |_, tx| tx.focus(&composer, false));
    rt.frame(0.);
    press(&mut rt, rune::Key::Escape, Default::default());
    assert!(rt.find(&key).is_none());
    assert_eq!(attached(&rt).len(), 1);
}

#[test]
fn the_page_script_reports_the_clicked_element() {
    let source = format!(
        "const start = {SCRIPT};\n{}",
        include_str!("browser_element.test.js")
    );
    let output = std::process::Command::new("node")
        .args(["-e", &source])
        .output();
    match output {
        Ok(output) => assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

#[test]
fn an_element_attached_twice_is_dropped_at_once() {
    let (mut state, id, _fake) = with_page();
    for comment in ["", "", "Another one"] {
        state.toggle_browser_element_at(&id, Purpose::Annotate, 0);
        let pick = token(&state, &id);
        report(&mut state, &id, save_button(), &pick);
        let Some(ElementPick::Annotating(annotation)) =
            &mut state.browsers.get_mut(&id).unwrap().element
        else {
            panic!("a comment is asked for");
        };
        annotation.comment = rune::TextEdit::new(comment);
        state.attach_browser_element(&id);
    }
    let first = state.compose.browser_elements[0].1.id;
    crate::composer::remove_attachment(&mut state, first);
    assert_eq!(state.compose.browser_elements.len(), 1);
}
