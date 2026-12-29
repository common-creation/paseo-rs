//! The plugin provider adapter against a scripted connection.

use std::collections::BTreeMap;
use std::path::PathBuf;

use paseo_agent::providers::{
    PluginAgentSession, PluginConnection, PluginInput, ProviderKind, ProviderLaunchSpec,
    ProviderSession, read_plugin_session,
};
use paseo_agent::{ClaudeProcessState, ClaudePromptInput};
use paseo_protocol::{AgentStreamEvent, AgentTimelineItem, ProviderSubagentStatus};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Answers a session's inputs the way a provider does, and records them.
struct Provider {
    inputs: mpsc::UnboundedReceiver<PluginInput>,
    events: mpsc::UnboundedSender<Value>,
}

impl Provider {
    async fn next(&mut self) -> Value {
        let input = self.inputs.recv().await.expect("an input");
        input.accepted.send(Ok(())).unwrap();
        input.value
    }

    fn emit(&self, session: &Value, mut event: Value) {
        event["sessionId"] = session.clone();
        self.events.send(event).unwrap();
    }
}

fn spec() -> ProviderLaunchSpec {
    ProviderLaunchSpec {
        provider_id: "example".to_owned(),
        label: "Test".to_owned(),
        kind: ProviderKind::Plugin,
        executable: PathBuf::new(),
        args: Vec::new(),
        env: BTreeMap::new(),
        cwd: PathBuf::from("/tmp"),
        model: None,
        mode_id: None,
        thinking_option_id: None,
        system_prompt: None,
        provider_options: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
        resume_session_id: None,
        native_handle: None,
        disallowed_tools: Vec::new(),
        tool_policy: None,
        launch_wrap: Vec::new(),
        instruction_receipt: None,
        plugin_instructions: false,
        opencode_service: false,
    }
}

async fn open() -> (PluginAgentSession, Provider, Value) {
    let (inputs_tx, inputs) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let mut provider = Provider { inputs, events };
    let connection = PluginConnection {
        capabilities: Vec::new(),
        inputs: inputs_tx,
        events: events_rx,
    };
    let start = tokio::spawn(PluginAgentSession::start(spec(), connection));
    let opening = provider.next().await;
    assert_eq!(opening["type"], "session.open");
    // Values nobody set are left out, as the protocol rejects null.
    assert!(opening["config"].get("model").is_none(), "{opening}");
    assert!(opening.get("persistence").is_none(), "{opening}");
    let session = opening["sessionId"].clone();
    provider.emit(
        &session,
        json!({"type": "session.opened", "requestId": opening["requestId"], "cwd": "/tmp",
            "capabilities": ["prompt.message", "prompt.command", "prompt.output_schema", "prompt.steer",
                "session.can_stop_runtime", "session.persistence"],
            "restoration": "core", "persistence": {"version": 2, "data": "abc"}}),
    );
    provider.emit(
        &session,
        json!({"type": "session.commands", "commands": [{"name": "compact", "description": "Compact"}]}),
    );
    provider.emit(
        &session,
        json!({"type": "session.ready", "requestId": opening["requestId"]}),
    );
    (start.await.unwrap().unwrap(), provider, session)
}

/// Sends `text`, which the provider answers with `result`.
async fn prompt(
    agent: &mut PluginAgentSession,
    provider: &mut Provider,
    session: &Value,
    text: &str,
    result: Value,
) -> (String, Value) {
    let answer = async {
        let input = provider.next().await;
        provider.emit(
            session,
            json!({"type": "session.prompt_result", "result": result,
                "clientMessageId": input["prompt"]["clientMessageId"]}),
        );
        input
    };
    let (turn, input) = tokio::join!(agent.send_prompt(ClaudePromptInput::from(text)), answer);
    (turn.unwrap(), input)
}

#[tokio::test]
async fn turns_stream_only_new_text_and_accept_steers_and_interrupts() {
    let (mut agent, mut provider, session) = open().await;
    assert_eq!(
        agent.session_id().as_deref(),
        Some(r#"plugin:{"version":2,"data":"abc"}"#)
    );
    let turn = json!({"type": "turn", "turnId": "t1"});
    let (turn_id, input) = prompt(&mut agent, &mut provider, &session, "/unknown x", turn).await;
    assert_eq!(turn_id, "t1");
    assert_eq!(input["prompt"]["input"]["type"], "message");
    assert!(matches!(
        agent.process_state(),
        ClaudeProcessState::InTurn { .. }
    ));

    let item = |item: Value| json!({"type": "timeline.item", "item": item});
    let turn = |state: &str| json!({"type": "session.turn", "turnId": "t1", "state": state});
    let sent = &input["prompt"]["clientMessageId"];
    for event in [
        turn("started"),
        item(json!({"type": "user_message", "id": sent, "text": "x", "clientMessageId": sent})),
        item(json!({"type": "assistant_message", "id": "a", "text": "Hel"})),
        item(json!({"type": "assistant_message", "id": "a", "text": "Hello"})),
    ] {
        provider.emit(&session, event);
    }
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::TurnStarted { .. })
    ));
    for expected in ["Hel", "lo"] {
        let Some(AgentStreamEvent::Timeline { item, turn_id, .. }) = agent.next_event().await
        else {
            panic!("expected a timeline item");
        };
        assert_eq!(turn_id.as_deref(), Some("t1"));
        assert!(
            matches!(&*item, AgentTimelineItem::AssistantMessage { text, .. } if text == expected),
            "{item:?}"
        );
    }

    let steered = async {
        let input = provider.next().await;
        provider.emit(
            &session,
            json!({"type": "session.prompt_result", "result": {"type": "steer", "turnId": "t1"},
                "clientMessageId": input["prompt"]["clientMessageId"]}),
        );
        input
    };
    let (result, input) = tokio::join!(agent.steer("more".into()), steered);
    result.unwrap();
    assert_eq!(input["prompt"]["delivery"], "steer");

    let interrupted = async {
        let input = provider.next().await;
        provider.emit(&session, turn("canceled"));
        provider
            .events
            .send(json!({"type": "request.completed", "requestId": input["requestId"]}))
            .unwrap();
        input
    };
    let (result, input) = tokio::join!(agent.interrupt(), interrupted);
    result.unwrap();
    assert_eq!(input["type"], "session.interrupt");
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::TurnCanceled { .. })
    ));
    assert!(matches!(
        agent.process_state(),
        ClaudeProcessState::Ready { .. }
    ));
    assert!(agent.set_mode("code").await.is_err());
}

#[tokio::test]
async fn a_schema_goes_to_a_provider_that_applies_it() {
    let (agent, mut provider, session) = open().await;
    let mut agent = ProviderSession::Plugin(agent);
    let schema = json!({"type": "object"});
    let answer = async {
        let input = provider.next().await;
        provider.emit(
            &session,
            json!({"type": "session.prompt_result", "result": {"type": "turn", "turnId": "t1"},
                "clientMessageId": input["prompt"]["clientMessageId"]}),
        );
        input
    };
    let (turn, input) = tokio::join!(
        agent.send_structured_prompt("answer".into(), &schema),
        answer
    );
    assert_eq!(turn.unwrap(), "t1");
    assert_eq!(input["prompt"]["outputSchema"], schema);
}

#[tokio::test]
async fn a_command_without_a_turn_still_completes_one() {
    let (mut agent, mut provider, session) = open().await;
    let done = json!({"type": "completed"});
    let (turn_id, input) = prompt(&mut agent, &mut provider, &session, "/compact now", done).await;
    assert_eq!(
        input["prompt"]["input"],
        json!({"type": "command", "name": "compact", "arguments": "now"})
    );
    for _ in 0..2 {
        assert!(matches!(
            agent.next_event().await,
            Some(AgentStreamEvent::TurnStarted { turn_id: id, .. }
                | AgentStreamEvent::TurnCompleted { turn_id: id, .. })
                if id.as_deref() == Some(turn_id.as_str())
        ));
    }
}

#[tokio::test]
async fn a_stopped_plugin_fails_only_an_interrupted_turn() {
    let (mut idle, provider, _) = open().await;
    drop(provider);
    assert!(idle.next_event().await.is_none());
    assert!(matches!(
        idle.process_state(),
        ClaudeProcessState::Exited { code: Some(0), .. }
    ));

    let (mut busy, mut provider, session) = open().await;
    let turn = json!({"type": "turn", "turnId": "t1"});
    prompt(&mut busy, &mut provider, &session, "hello", turn).await;
    drop(provider);
    assert!(matches!(
        busy.next_event().await,
        Some(AgentStreamEvent::TurnFailed { .. })
    ));
    assert!(busy.next_event().await.is_none());
    assert!(busy.send_prompt("again".into()).await.is_err());
}

#[tokio::test]
async fn sessions_report_their_settings_metrics_and_subagents() {
    let (mut agent, mut provider, session) = open().await;
    let config = |options: Value| {
        json!({"type": "session.config", "config": {"model": "large", "models": [], "modes": [],
            "thinkingOptions": [], "providerOptions": options,
            "controls": [{"type": "toggle", "key": "fast", "label": "Fast"}]}})
    };
    for (options, patch) in [
        (json!({"fast": true}), json!({"fast": true})),
        (json!({"fast": true}), json!({})),
        (json!({}), json!({"fast": null})),
    ] {
        provider.emit(&session, config(options));
        assert!(matches!(
            agent.next_event().await,
            Some(AgentStreamEvent::ModeChanged { .. })
        ));
        let Some(AgentStreamEvent::SessionConfigChanged { config, .. }) = agent.next_event().await
        else {
            panic!("expected the session config");
        };
        assert_eq!(config.model.as_deref(), Some("large"));
        assert_eq!(config.controls.len(), 1);
        assert_eq!(json!(config.options), patch);
    }
    provider.emit(
        &session,
        json!({"type": "session.metrics", "metrics": [{"label": "Cost", "value": "$1"}]}),
    );
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::SessionMetricsUpdated { metrics, .. }) if metrics[0].value == "$1"
    ));

    let (child, nested) = (json!("child"), json!("nested"));
    let opened = |parent: &Value| {
        json!({"type": "session.opened", "parentSessionId": parent, "toolCallId": "call",
            "title": "Explore", "cwd": "/tmp", "capabilities": [], "restoration": "parent"})
    };
    provider.emit(&json!("stranger"), json!({"type": "session.closed"}));
    provider.emit(&child, opened(&session));
    provider.emit(&nested, opened(&child));
    provider.emit(
        &child,
        json!({"type": "timeline.item", "item": {"type": "assistant_message", "id": "a", "text": "Found"}}),
    );
    provider.emit(
        &child,
        json!({"type": "session.turn", "turnId": "c", "state": "canceled"}),
    );
    provider.emit(&child, json!({"type": "session.closed"}));
    let mut states = Vec::new();
    for _ in 0..5 {
        match agent.next_event().await {
            Some(AgentStreamEvent::ProviderSubagentUpserted { subagent, .. }) => {
                states.push((subagent.id, subagent.parent_subagent_id, subagent.status));
            }
            Some(AgentStreamEvent::ProviderSubagentTimeline {
                subagent_id, item, ..
            }) => {
                assert_eq!(subagent_id, "child");
                assert!(
                    matches!(&item, AgentTimelineItem::AssistantMessage { text, .. } if text == "Found")
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    let state =
        |id: &str, parent: Option<&str>, status| (id.to_owned(), parent.map(str::to_owned), status);
    assert_eq!(
        states,
        [
            state("child", None, ProviderSubagentStatus::Running),
            state("nested", Some("child"), ProviderSubagentStatus::Running),
            state("child", None, ProviderSubagentStatus::Canceled),
            state("child", None, ProviderSubagentStatus::Canceled),
        ]
    );

    for can_stop in [false, true] {
        let answer = async {
            let input = provider.next().await;
            assert_eq!(input["type"], "session.can_stop_runtime");
            provider.emit(
                &session,
                json!({"type": "session.can_stop_runtime", "requestId": input["requestId"],
                    "canStop": can_stop}),
            );
        };
        let (answered, ()) = tokio::join!(agent.confirm_can_stop_runtime(), answer);
        assert_eq!(answered, can_stop);
    }
}

#[tokio::test]
async fn files_go_back_without_a_saved_session_but_the_conversation_does_not() {
    use paseo_agent::ClaudeRewindOutcome;
    use paseo_protocol::AgentRewindMode;

    let (mut agent, mut provider, session) = open().await;
    provider.emit(
        &session,
        json!({"type": "session.opened", "cwd": "/tmp", "restoration": "core",
            "capabilities": ["session.persistence", "session.revert.files",
                "session.revert.conversation"]}),
    );
    provider.emit(
        &session,
        json!({"type": "timeline.item", "item": {"type": "user_message", "id": "m1",
            "text": "one", "revertToken": 1}}),
    );
    assert!(agent.next_event().await.is_some());
    let capabilities = agent.capabilities();
    assert!(capabilities.supports_rewind_files && !capabilities.supports_rewind_conversation);
    assert!(matches!(
        agent.rewind("m1", AgentRewindMode::Conversation).await,
        ClaudeRewindOutcome::NotApplied(_)
    ));
    let answer = async {
        let input = provider.next().await;
        assert_eq!(input["scope"], "files");
        let completed = json!({"type": "request.completed", "requestId": input["requestId"]});
        provider.events.send(completed).unwrap();
    };
    let (outcome, ()) = tokio::join!(agent.rewind("m1", AgentRewindMode::Files), answer);
    assert!(matches!(outcome, ClaudeRewindOutcome::Applied { .. }));
}

/// Answers the opening of a session that can go back, replaying `messages`.
async fn reopen(provider: &mut Provider, messages: &[&str]) -> (Value, Value) {
    reopen_with(provider, messages, None).await
}

/// Like [`reopen`], also replaying a finished subagent.
async fn reopen_with(
    provider: &mut Provider,
    messages: &[&str],
    child: Option<&Value>,
) -> (Value, Value) {
    let opening = provider.next().await;
    assert_eq!(opening["type"], "session.open", "{opening}");
    let session = opening["sessionId"].clone();
    provider.emit(
        &session,
        json!({"type": "session.opened", "requestId": opening["requestId"], "cwd": "/tmp",
            "capabilities": ["prompt.message", "session.persistence",
                "session.revert.conversation"],
            "restoration": "core", "persistence": {"version": 1, "data": "abc"}}),
    );
    for id in messages {
        provider.emit(
            &session,
            json!({"type": "timeline.item", "item": {"type": "user_message", "id": id,
                "text": id, "revertToken": {"before": id}}}),
        );
    }
    if let Some(child) = child {
        for event in [
            json!({"type": "session.opened", "parentSessionId": session, "title": "Explore",
                "capabilities": [], "restoration": "parent"}),
            json!({"type": "timeline.item", "item": {"type": "assistant_message", "id": "c1",
                "text": "Found"}}),
            json!({"type": "session.turn", "turnId": "c", "state": "completed"}),
        ] {
            provider.emit(child, event);
        }
    }
    provider.emit(
        &session,
        json!({"type": "session.ready", "requestId": opening["requestId"]}),
    );
    (session, opening)
}

#[tokio::test]
async fn a_launch_wrap_needs_a_provider_that_applies_it() {
    for supported in [false, true] {
        let (inputs_tx, inputs) = mpsc::unbounded_channel();
        let (events, events_rx) = mpsc::unbounded_channel();
        let mut provider = Provider { inputs, events };
        let connection = PluginConnection {
            capabilities: supported
                .then(|| "session.launch_wrap".to_owned())
                .into_iter()
                .collect(),
            inputs: inputs_tx,
            events: events_rx,
        };
        let spec = ProviderLaunchSpec {
            launch_wrap: vec!["/bin/box".to_owned(), "-x".to_owned()],
            ..spec()
        };
        let start = tokio::spawn(PluginAgentSession::start(spec, connection));
        if supported {
            let opening = provider.next().await;
            assert_eq!(opening["config"]["wrap"], json!(["/bin/box", "-x"]));
            start.abort();
        } else {
            let Err(error) = start.await.unwrap() else {
                panic!("the wrap was dropped");
            };
            assert_eq!(
                error,
                "Provider 'example' cannot run a session behind a launch wrap"
            );
        }
    }
}

#[tokio::test]
async fn a_rewind_cuts_the_conversation_and_opens_its_session_again() {
    use paseo_agent::{ClaudeRewindCut, ClaudeRewindOutcome};
    use paseo_protocol::AgentRewindMode;

    let (inputs_tx, inputs) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let mut provider = Provider { inputs, events };
    let connection = PluginConnection {
        capabilities: vec!["session.revert.conversation".to_owned()],
        inputs: inputs_tx,
        events: events_rx,
    };
    let handle = r#"plugin:{"version":1,"data":"abc"}"#;
    let spec = ProviderLaunchSpec {
        resume_session_id: Some(handle.to_owned()),
        thinking_option_id: Some("high".to_owned()),
        ..spec()
    };
    let start = tokio::spawn(PluginAgentSession::start(spec, connection));
    // What a subagent did before comes with the replayed conversation.
    let earlier = json!("earlier");
    let (session, opening) = reopen_with(&mut provider, &["m1"], Some(&earlier)).await;
    assert_eq!(opening["history"], "replay");
    let mut agent = start.await.unwrap().unwrap();
    assert_eq!(agent.received_event_count(), 0);
    let mut history = agent.take_child_history().unwrap();
    let children = history.recv().await.unwrap();
    assert!(
        matches!(
            children.iter().map(|entry| &entry.event).collect::<Vec<_>>()[..],
            [
                AgentStreamEvent::ProviderSubagentUpserted { .. },
                AgentStreamEvent::ProviderSubagentTimeline { .. },
                AgentStreamEvent::ProviderSubagentUpserted { subagent, .. },
            ] if subagent.id == "earlier" && subagent.status == ProviderSubagentStatus::Completed
        ),
        "{children:?}"
    );
    assert!(agent.take_child_history().is_none());

    let turn = json!({"type": "turn", "turnId": "t2"});
    let (turn_id, input) = prompt(&mut agent, &mut provider, &session, "two", turn).await;
    let sent = &input["prompt"]["clientMessageId"];
    provider.emit(
        &session,
        json!({"type": "timeline.item", "item": {"type": "user_message", "id": "m2",
            "text": "two", "clientMessageId": sent, "revertToken": {"before": "m2"}}}),
    );
    provider.emit(
        &session,
        json!({"type": "session.turn", "turnId": "t2", "state": "completed"}),
    );
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::TurnCompleted { .. })
    ));
    assert_eq!(agent.take_message_ids(), [(turn_id, "m2".to_owned())]);
    assert!(agent.take_message_ids().is_empty());

    for (message, mode) in [
        ("unknown", AgentRewindMode::Conversation),
        ("m2", AgentRewindMode::Files),
    ] {
        assert!(matches!(
            agent.rewind(message, mode).await,
            ClaudeRewindOutcome::NotApplied(_)
        ));
    }
    // Back at its default thinking, and asking for something outside a turn.
    provider.emit(
        &session,
        json!({"type": "session.config", "config": {"model": "large", "modes": []}}),
    );
    provider.emit(
        &session,
        json!({"type": "session.permission", "request": {"id": "p1", "name": "Edit",
            "kind": "tool"}}),
    );
    for _ in 0..3 {
        agent.next_event().await.unwrap();
    }
    let child = json!("m2-child");
    provider.emit(
        &child,
        json!({"type": "session.opened", "parentSessionId": session, "cwd": "/tmp",
            "capabilities": [], "restoration": "core"}),
    );
    assert!(agent.next_event().await.is_some());
    let answers = async {
        let revert = provider.next().await;
        assert_eq!(revert["type"], "session.revert");
        assert_eq!(revert["scope"], "conversation");
        assert_eq!(revert["token"], json!({"before": "m2"}));
        let completed = json!({"type": "request.completed", "requestId": revert["requestId"]});
        provider.events.send(completed).unwrap();
        let denied = provider.next().await;
        assert_eq!(denied["permissionId"], "p1", "{denied}");
        assert_eq!(denied["response"]["behavior"], "deny");
        for id in [&child, &session] {
            let closing = provider.next().await;
            assert_eq!(closing["type"], "session.close");
            assert_eq!(&closing["sessionId"], id);
            provider.emit(id, json!({"type": "session.closed"}));
        }
        reopen(&mut provider, &["m1"]).await
    };
    let (outcome, (reopened, opening)) =
        tokio::join!(agent.rewind("m2", AgentRewindMode::Conversation), answers);
    assert_eq!(
        outcome,
        ClaudeRewindOutcome::Applied {
            cut: ClaudeRewindCut::AtTarget,
            new_session_id: handle.to_owned(),
        }
    );
    assert_ne!(reopened, session);
    assert_eq!(opening["config"]["model"], "large");
    assert!(opening["config"].get("thinkingOption").is_none());
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::PermissionResolved { request_id, .. }) if request_id == "p1"
    ));
    assert_eq!(opening["persistence"], json!({"version": 1, "data": "abc"}));
    assert_eq!(agent.received_event_count(), 0);
    let turn = json!({"type": "turn", "turnId": "t3"});
    prompt(&mut agent, &mut provider, &reopened, "again", turn).await;

    // One that does not close is kept, to close it again before its conversation goes on.
    provider.emit(
        &json!("child"),
        json!({"type": "session.opened", "parentSessionId": reopened, "cwd": "/tmp",
            "capabilities": [], "restoration": "core"}),
    );
    assert!(agent.next_event().await.is_some());
    let answers = async {
        let revert = provider.next().await;
        assert_eq!(revert["type"], "session.revert");
        let completed = json!({"type": "request.completed", "requestId": revert["requestId"]});
        provider.events.send(completed).unwrap();
        assert_eq!(provider.next().await["sessionId"], "child");
        provider.emit(&json!("child"), json!({"type": "session.closed"}));
        answer_close(&mut provider, &reopened, Some("busy")).await;
    };
    let (outcome, ()) = tokio::join!(agent.rewind("m1", AgentRewindMode::Conversation), answers);
    assert!(matches!(outcome, ClaudeRewindOutcome::Applied { .. }));
    assert_eq!(agent.close_failure().as_deref(), Some("busy"));
    assert!(matches!(
        agent.next_event().await,
        Some(AgentStreamEvent::ProviderSubagentUpserted { .. })
    ));
    let (closed, ()) = tokio::join!(agent.close(), answer_close(&mut provider, &reopened, None));
    closed.unwrap();
}

#[tokio::test]
async fn an_import_keeps_the_metrics_and_subagents_of_the_replay() {
    let (inputs_tx, inputs) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let mut provider = Provider { inputs, events };
    let connection = PluginConnection {
        capabilities: Vec::new(),
        inputs: inputs_tx,
        events: events_rx,
    };
    let mut start = spec();
    start.resume_session_id = Some(r#"plugin:{"version":2,"data":"abc"}"#.to_owned());
    let reading = tokio::spawn(read_plugin_session(start, connection));
    let opening = provider.next().await;
    assert_eq!(opening["history"], "replay", "{opening}");
    let session = opening["sessionId"].clone();
    let child = json!("child");
    let at = "2026-12-01T00:00:00.000Z";
    let item = |kind: &str, id: &str| {
        json!({"type": "timeline.item", "timestamp": at,
            "item": {"type": kind, "id": id, "text": id}})
    };
    provider.emit(
        &session,
        json!({"type": "session.opened", "requestId": opening["requestId"], "cwd": "/tmp",
            "capabilities": ["prompt.message", "session.persistence"], "restoration": "core",
            "persistence": {"version": 2, "data": "abc"}}),
    );
    for turn in ["one", "two"] {
        let state = |state: &str| json!({"type": "session.turn", "turnId": turn, "state": state});
        provider.emit(&session, state("started"));
        provider.emit(&session, item("user_message", turn));
        if turn == "one" {
            provider.emit(
                &child,
                json!({"type": "session.opened", "parentSessionId": session, "title": "Explore",
                    "toolCallId": "call", "capabilities": [], "restoration": "parent"}),
            );
            provider.emit(&child, item("assistant_message", "Found"));
            provider.emit(
                &child,
                json!({"type": "session.turn", "turnId": "c", "state": "completed"}),
            );
        }
        provider.emit(&session, item("assistant_message", &format!("{turn} done")));
        let mut done = state("completed");
        done["metrics"] = json!([{"label": "Cost", "value": turn}]);
        provider.emit(&session, done);
    }
    provider.emit(
        &session,
        json!({"type": "session.ready", "requestId": opening["requestId"]}),
    );
    assert_eq!(provider.next().await["type"], "session.close");
    provider.emit(&session, json!({"type": "session.closed"}));
    let read = reading.await.unwrap().unwrap();

    let rows: Vec<_> = read
        .history
        .iter()
        .map(|row| {
            let item = json!(row.item);
            let cost = row.turn_metrics.first().map(|cost| cost.value.clone());
            (item["text"].as_str().unwrap().to_owned(), cost)
        })
        .collect();
    let row = |text: &str, cost: Option<&str>| (text.to_owned(), cost.map(str::to_owned));
    assert_eq!(
        rows,
        [
            row("one", None),
            row("one done", Some("one")),
            row("two", None),
            row("two done", Some("two")),
        ]
    );
    let children: Vec<_> = read.children.iter().map(|entry| &entry.event).collect();
    assert!(
        matches!(
            children[..],
            [
                AgentStreamEvent::ProviderSubagentUpserted { .. },
                AgentStreamEvent::ProviderSubagentTimeline { .. },
                AgentStreamEvent::ProviderSubagentUpserted { subagent, .. },
            ] if subagent.id == "child" && subagent.status == ProviderSubagentStatus::Completed
        ),
        "{children:?}"
    );
    assert_eq!(read.children[1].timestamp.as_deref(), Some(at));
}

/// Answers the next request to close `session`: `error` refuses it.
async fn answer_close(provider: &mut Provider, session: &Value, error: Option<&str>) {
    let input = provider.next().await;
    assert_eq!(input["type"], "session.close", "{input}");
    assert_eq!(&input["sessionId"], session);
    let answer = match error {
        None => json!({"type": "request.completed", "requestId": input["requestId"]}),
        Some(message) => json!({"type": "request.failed", "requestId": input["requestId"],
            "error": {"message": message}}),
    };
    provider.events.send(answer).unwrap();
}

#[tokio::test]
async fn a_session_that_did_not_close_goes_on_until_it_does() {
    let (mut agent, mut provider, session) = open().await;
    let says = |text: &str| {
        json!({"type": "timeline.item",
            "item": {"type": "assistant_message", "id": text, "text": text}})
    };
    let failing = async {
        provider.emit(&session, says("meanwhile"));
        answer_close(&mut provider, &session, Some("busy")).await;
    };
    let (closed, ()) = tokio::join!(agent.close(), failing);
    assert!(closed.unwrap_err().to_string().contains("busy"));
    assert_eq!(agent.close_failure().as_deref(), Some("busy"));
    provider.emit(&session, says("later"));
    for expected in ["meanwhile", "later"] {
        let event = agent.next_event().await;
        let Some(AgentStreamEvent::Timeline { item, .. }) = event else {
            panic!("unexpected {event:?}");
        };
        assert!(
            matches!(&*item, AgentTimelineItem::AssistantMessage { text, .. } if text == expected)
        );
    }
    // It may still run, but takes nothing any more.
    let refused = agent.send_prompt(ClaudePromptInput::from("more")).await;
    assert!(refused.unwrap_err().to_string().contains("busy"));

    let closing = async {
        provider.emit(&session, says("noise"));
        answer_close(&mut provider, &session, None).await;
    };
    let (closed, ()) = tokio::join!(agent.close(), closing);
    closed.unwrap();
    assert_eq!(agent.close_failure(), None);
    assert!(agent.next_event().await.is_none());
}

#[tokio::test]
async fn a_child_that_did_not_close_is_closed_again_without_its_parent() {
    let (mut agent, mut provider, session) = open().await;
    let child = |restoration: &str| {
        json!({"type": "session.opened", "parentSessionId": session, "cwd": "/tmp",
            "capabilities": [], "restoration": restoration})
    };
    provider.emit(&json!("with-parent"), child("parent"));
    provider.emit(&json!("done"), child("core"));
    provider.emit(&json!("done"), json!({"type": "session.closed"}));
    let stuck = json!("stuck");
    provider.emit(&stuck, child("core"));
    provider.emit(&json!("last"), child("core"));
    for _ in 0..5 {
        assert!(agent.next_event().await.is_some());
    }
    let failing = async {
        answer_close(&mut provider, &session, None).await;
        answer_close(&mut provider, &stuck, Some("still busy")).await;
    };
    let (closed, ()) = tokio::join!(agent.close(), failing);
    assert!(closed.is_err());
    let retry = async {
        let input = provider.next().await;
        assert_eq!(input["sessionId"], stuck);
        provider.emit(&json!("last"), json!({"type": "session.closed"}));
        provider.emit(&stuck, json!({"type": "session.closed"}));
    };
    let (closed, ()) = tokio::join!(agent.close(), retry);
    closed.unwrap();
    assert!(agent.next_event().await.is_none());
}

#[tokio::test]
async fn children_wait_for_their_parent_and_may_run_again() {
    let (mut agent, provider, session) = open().await;
    let opened = |parent: &Value, title: &str| {
        json!({"type": "session.opened", "parentSessionId": parent, "title": title,
            "cwd": "/tmp", "capabilities": [], "restoration": "parent"})
    };
    let (parent, nested) = (json!("parent"), json!("nested"));
    let turn = |state: &str| json!({"type": "session.turn", "turnId": "t", "state": state});
    provider.emit(&nested, opened(&parent, "Nested"));
    provider.emit(&nested, turn("failed"));
    provider.emit(&parent, opened(&session, "First run"));
    provider.emit(&parent, turn("canceled"));
    provider.emit(&parent, json!({"type": "session.closed"}));
    provider.emit(&parent, turn("started"));
    provider.emit(&json!("late"), opened(&parent, "Late"));
    provider.emit(&parent, opened(&session, "Second run"));
    provider.emit(&parent, json!({"type": "session.closed"}));
    use ProviderSubagentStatus::{Canceled, Completed, Failed, Running};
    for (id, owner, title, status) in [
        ("parent", None, Some("First run"), Running),
        ("nested", Some("parent"), Some("Nested"), Running),
        ("nested", None, None, Failed),
        ("parent", None, None, Canceled),
        ("parent", None, None, Canceled),
        // An empty text removes what the first run had.
        ("parent", Some(""), Some("Second run"), Running),
        ("late", Some("parent"), Some("Late"), Running),
        ("parent", None, None, Completed),
    ] {
        let event = agent.next_event().await;
        let Some(AgentStreamEvent::ProviderSubagentUpserted { subagent, .. }) = event else {
            panic!("unexpected {event:?}");
        };
        assert_eq!(subagent.id, id);
        assert_eq!(subagent.parent_subagent_id.as_deref(), owner);
        assert_eq!(subagent.title.as_deref(), title);
        assert_eq!(subagent.status, status);
    }
}
