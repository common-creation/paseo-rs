//! Antigravity through a script that answers like `agy acp`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use paseo_agent::providers::{
    AcpAgentSession, AcpFlavor, ProviderKind, ProviderLaunchSpec, ProviderOverrideInput,
    ResolvedProviderConfig, discover_provider_catalog, read_importable_session,
    resolve_provider_registry,
};
use paseo_agent::{ClaudeError, ClaudeProcessState};
use paseo_protocol::AgentStreamEvent;
use serde_json::{Value, json};

const AGY: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

version = os.environ.get("FAKE_VERSION", "1.5.15")
LEVELS = {"flash": ["low", "high"], "pro": ["max"], "orchestrator": []}
model = "flash"
level = "high"

def rest(seconds):
    # macOS can hold a sleep back for longer than the silence that ends a replay.
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        pass

def send(*messages):
    sys.stdout.write("".join(json.dumps({"jsonrpc": "2.0", **message}) + "\n" for message in messages))
    sys.stdout.flush()

def update(what, **fields):
    return {"method": "session/update", "params": {"sessionId": "a", "update": {"sessionUpdate": what, **fields}}}

def say(text):
    return update("agent_message_chunk", content={"type": "text", "text": text})

def select(id, category, value, values):
    return {"id": id, "category": category, "type": "select", "currentValue": value,
            "options": [{"value": value, "name": value.capitalize()} for value in values]}

def options():
    found = [select("model", "model", model, LEVELS)]
    if LEVELS[model]:
        found.append(select("effort", "thought_level", level, LEVELS[model]))
    return found

def finish(status="completed"):
    send(update("tool_call_update", toolCallId="job", status=status), say("done"), update("usage_update", used=1, size=2))

def ask(id):
    send({"id": id, "method": "elicitation/create", "params": {
        "sessionId": "a", "mode": "form", "message": "Which one?", "requestedSchema": {
            "type": "object", "properties": {"answer": {"type": "string", "title": "Answer", "description": "Which one?"}}, "required": ["answer"]}}})

for line in sys.stdin:
    message = json.loads(line)
    id, method, params = message.get("id"), message.get("method"), message.get("params")
    if method is None:
        if id == 900:
            send(say(message["result"]["content"]["answer"]))
            finish()
            ask(901)
        continue
    if method == "initialize":
        send({"id": id, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True},
              "agentInfo": {"name": "Antigravity ACP Server", "version": version}}})
    elif method == "session/new":
        send({"id": id, "result": {"sessionId": "a", "configOptions": options()}})
    elif method == "session/load":
        answer = {"id": id, "result": {"configOptions": options()}}
        # What follows the answer comes in the same write, so that it is there at once.
        if version == "1.5.14":
            send(say("old"), answer, say("late"))
            rest(0.1)
            if "FAKE_CRASH" in os.environ:
                sys.exit("out of luck")
            # In parts, which together take longer than the silence at the end.
            whole = json.dumps({"jsonrpc": "2.0", **say("later")}) + "\n"
            for at in range(0, len(whole), 60):
                sys.stdout.write(whole[at:at + 60])
                sys.stdout.flush()
                rest(0.12)
            rest(0.4)
            send(say("live"))
        else:
            call = update("tool_call", toolCallId="mcp", name="mcp_paseo_list_agents", title="MCP", status="completed")
            send(say("old"), call, answer, say("live"))
    elif method == "session/set_config_option":
        if params["configId"] == "model":
            if model != params["value"]:
                level = (LEVELS[params["value"]] or [None])[0]
            model = params["value"]
        elif params["value"] == "low" or params["value"] not in LEVELS[model]:
            send({"id": id, "error": {"code": -32602, "message": "Not now"}})
            continue
        else:
            level = params["value"]
        send({"id": id, "result": {"configOptions": options()}})
    elif method == "session/prompt" and "FAKE_BACKGROUND" in os.environ:
        text = params["prompt"][0]["text"]
        answer = {"id": id, "result": {"stopReason": "end_turn"}}
        if text == "daemon":
            job = update("tool_call", toolCallId="job", name="run_command", title="Serve", status="in_progress",
                         rawInput={"CommandLine": "serve", "IsDaemon": True})
            send(job, answer)
        elif text == "go":
            job = update("tool_call", toolCallId="job", name="run_command", title="Run", status="in_progress",
                         rawInput={"CommandLine": "sleep 10"})
            send(job, answer)
        elif text == "refuse":
            send({"id": id, "error": {"code": -32000, "message": "Not now"}})
        elif text == "ask":
            send(answer)
            ask(900)
        elif text == "compact":
            send(answer)
            send(update("compaction_update", compactionId="c", status="in_progress"))
            finish()
            rest(0.8)
            send(say("compacted"), update("compaction_update", compactionId="c", status="completed"),
                 update("usage_update", used=1, size=2))
    elif method == "session/prompt":
        steps = {"steps": [{"title": "Build", "status": "done"}]}
        send(
            update("tool_call", toolCallId="run", name="run_command", title="Run", kind="execute",
                   rawInput={"CommandLine": "make"}),
            update("tool_call_update", toolCallId="run", status="completed", rawOutput={"output": "done", "exit_code": 2}),
            update("tool_call", toolCallId="edit", name="edit_file", title="Edit", kind="edit", status="completed",
                   content=[{"type": "diff", "path": "/a", "oldText": "x", "newText": "y"}]),
            update("tool_call", toolCallId="mcp", name="call_mcp_tool", title="MCP", kind="other", status="completed",
                   rawInput={"ServerName": "files", "ToolName": "read", "Arguments": {"path": "/a"}}),
            update("tool_call", toolCallId="bad", title="Bad", status="failed", rawOutput={"code": 7}),
            update("tool_call", toolCallId="todo", name="update_steps", title="Steps", rawInput=steps),
            update("tool_call_update", toolCallId="todo", status="completed"),
            {"id": id, "result": {"stopReason": "end_turn"}},
        )
"#;

fn provider(dir: &Path, version: &str) -> ResolvedProviderConfig {
    let script = dir.join("agy");
    std::fs::write(&script, AGY).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let own = ProviderOverrideInput {
        command: Some(vec![script.to_string_lossy().into_owned()]),
        env: Some([("FAKE_VERSION".to_owned(), version.to_owned())].into()),
        ..Default::default()
    };
    let overrides = BTreeMap::from([("antigravity".to_owned(), own)]);
    let mut registry = resolve_provider_registry(&overrides).into_iter();
    registry.find(|found| found.id == "antigravity").unwrap()
}

fn spec(dir: &Path, version: &str) -> ProviderLaunchSpec {
    let provider = provider(dir, version);
    ProviderLaunchSpec {
        provider_id: provider.id,
        label: provider.label,
        kind: ProviderKind::Antigravity,
        executable: provider.command[0].clone().into(),
        args: Vec::new(),
        env: provider.env,
        cwd: dir.to_path_buf(),
        model: None,
        mode_id: None,
        thinking_option_id: None,
        provider_options: BTreeMap::new(),
        resume_session_id: None,
        native_handle: None,
        system_prompt: None,
        mcp_servers: BTreeMap::new(),
        disallowed_tools: Vec::new(),
        tool_policy: None,
        launch_wrap: Vec::new(),
        instruction_receipt: None,
        plugin_instructions: false,
        opencode_service: false,
    }
}

async fn next(session: &mut AcpAgentSession) -> AgentStreamEvent {
    let event = tokio::time::timeout(Duration::from_secs(5), session.next_event());
    event.await.unwrap().unwrap()
}

#[tokio::test]
async fn antigravity_lists_the_levels_of_each_model() {
    let dir = tempfile::tempdir().unwrap();
    let provider = provider(dir.path(), "1.5.15");
    let catalog = discover_provider_catalog(&provider, None).await.unwrap();
    let models = catalog.models.iter().map(|model| {
        let options = model.thinking_options.iter().flatten();
        let ids: Vec<&str> = options.map(|option| option.id.as_str()).collect();
        json!([model.id, ids, model.default_thinking_option_id])
    });
    assert_eq!(
        models.collect::<Vec<_>>(),
        [
            json!(["flash", ["low", "high"], "high"]),
            json!(["pro", ["max"], "max"]),
            json!(["orchestrator", [], null]),
        ]
    );
}

#[tokio::test]
async fn antigravity_tools_show_what_they_did() {
    let dir = tempfile::tempdir().unwrap();
    let start = AcpAgentSession::start(spec(dir.path(), "1.5.15"), AcpFlavor::Antigravity);
    let mut session = start.await.unwrap();
    session.send_prompt("go".into()).await.unwrap();
    let mut rows = Vec::new();
    loop {
        match next(&mut session).await {
            AgentStreamEvent::Timeline { item, .. } => rows.push(json!(item)),
            AgentStreamEvent::TurnCompleted { .. } => break,
            _ => {}
        }
    }
    let seen: Vec<Value> = rows
        .iter()
        .map(|row| match row["type"].as_str() {
            Some("todo") => json!(row["items"][0]["text"]),
            _ => json!([row["name"], row["status"], row["detail"]]),
        })
        .collect();
    let shell = |rest: Value| {
        let mut detail = json!({"type": "shell", "command": "make"});
        detail
            .as_object_mut()
            .unwrap()
            .extend(rest.as_object().unwrap().clone());
        detail
    };
    let done = shell(json!({"output": "done", "exitCode": 2.0}));
    let edit = json!({"type": "edit", "filePath": "/a", "oldString": "x", "newString": "y"});
    let mcp = json!({"type": "unknown", "input": {"path": "/a"}, "output": null});
    assert_eq!(
        seen,
        [
            json!(["run_command", "running", shell(json!({}))]),
            json!(["run_command", "completed", done]),
            json!(["edit_file", "completed", edit]),
            json!(["files.read", "completed", mcp]),
            json!(["Bad", "failed", {"type": "unknown", "input": null, "output": {"code": 7}}]),
            json!("Build"),
        ]
    );
    assert_eq!(rows[4]["error"], json!({"code": 7}));
    assert_eq!(rows[3]["mcp"], json!({"server": "files", "tool": "read"}));
    session.close().await.unwrap();
}

#[tokio::test]
async fn only_what_follows_the_replay_is_new() {
    let dir = tempfile::tempdir().unwrap();
    for (version, replayed) in [("1.5.15", "old"), ("1.5.14", "oldlatelater")] {
        let mut resumed = spec(dir.path(), version);
        resumed.resume_session_id = Some("a".into());
        let start = AcpAgentSession::start(resumed, AcpFlavor::Antigravity);
        let mut session = start.await.unwrap();
        if version == "1.5.14" {
            // Nothing tells what comes before a prompt from the rest of the replay.
            tokio::time::sleep(Duration::from_millis(700)).await;
            session.send_prompt("go".into()).await.unwrap();
        }
        let first = loop {
            if let AgentStreamEvent::Timeline { item, .. } = next(&mut session).await {
                break json!(item);
            }
        };
        match version {
            "1.5.14" => assert_eq!(first["name"], "run_command"),
            _ => assert_eq!(first["text"], "live"),
        }
        session.close().await.unwrap();

        let provider = provider(dir.path(), version);
        let imported = read_importable_session(&provider, "a", dir.path(), None)
            .await
            .unwrap();
        let rows: Vec<Value> = imported.history.iter().map(|row| json!(row.item)).collect();
        assert_eq!(rows[0]["text"], replayed, "{version}");
        let calls: Vec<&Value> = rows[1..].iter().map(|row| &row["name"]).collect();
        let expected = if version == "1.5.15" {
            vec!["paseo.list_agents"]
        } else {
            vec![]
        };
        assert_eq!(calls, expected);
    }
}

#[tokio::test]
async fn half_a_replay_is_not_a_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = provider(dir.path(), "1.5.14");
    provider.env.insert("FAKE_CRASH".into(), "1".into());
    let error = read_importable_session(&provider, "a", dir.path(), None).await;
    let error = error.err().unwrap();
    assert!(error.ends_with("the session: out of luck"), "{error}");

    let mut resumed = spec(dir.path(), "1.5.14");
    resumed.env = provider.env;
    resumed.resume_session_id = Some("a".into());
    let started = AcpAgentSession::start(resumed, AcpFlavor::Antigravity).await;
    assert_eq!(started.err(), Some(error));
}

#[tokio::test]
async fn a_level_that_the_model_lacks_gives_way() {
    let dir = tempfile::tempdir().unwrap();
    let start = |model: Option<&str>, level: &str| {
        let mut chosen = spec(dir.path(), "1.5.15");
        chosen.model = model.map(str::to_owned);
        chosen.thinking_option_id = Some(level.into());
        AcpAgentSession::start(chosen, AcpFlavor::Antigravity)
    };
    let mut session = start(Some("pro"), "low").await.unwrap();
    let config = loop {
        if let AgentStreamEvent::SessionConfigChanged { config, .. } = next(&mut session).await {
            break config;
        }
    };
    assert_eq!(config.thinking_option_id.as_deref(), Some("max"));
    session.close().await.unwrap();
    // The model has the first one, and nothing explains the others, so the choice stands.
    for (model, level) in [
        (Some("flash"), "low"),
        (Some("flash"), "max"),
        (None, "max"),
    ] {
        let error = start(model, level).await.err().unwrap();
        assert!(error.contains("Not now"), "{error}");
    }
}

#[tokio::test]
async fn a_new_model_brings_its_own_level() {
    let dir = tempfile::tempdir().unwrap();
    let start = AcpAgentSession::start(spec(dir.path(), "1.5.15"), AcpFlavor::Antigravity);
    let mut session = start.await.unwrap();
    for (model, level) in [("pro", Some("max")), ("orchestrator", None)] {
        session.set_model(Some(model)).await.unwrap();
        let config = loop {
            if let AgentStreamEvent::SessionConfigChanged { config, .. } = next(&mut session).await
            {
                break config;
            }
        };
        assert_eq!(config.thinking_option_id.as_deref(), level, "{model}");
        assert!(!config.controls.is_empty());
    }
    session.close().await.unwrap();
}

/// A session with a turn that waits for a job after the agent answered.
async fn waiting(dir: &Path) -> AcpAgentSession {
    let mut background = spec(dir, "1.5.15");
    background.env.insert("FAKE_BACKGROUND".into(), "1".into());
    let start = AcpAgentSession::start(background, AcpFlavor::Antigravity);
    let mut session = start.await.unwrap();
    let steered = session.steer("early".into()).await;
    assert!(matches!(steered, Err(ClaudeError::CannotSteer { .. })));
    session.send_prompt("go".into()).await.unwrap();
    // The answer comes right after the job, and nothing tells of it.
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if session.steer("refuse".into()).await.is_ok() {
            return session;
        }
    }
    panic!("the turn does not wait");
}

#[tokio::test]
async fn a_turn_goes_on_while_a_job_runs_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = waiting(dir.path()).await;
    let mut asked = 0;
    let mut rows = Vec::new();
    loop {
        match next(&mut session).await {
            AgentStreamEvent::Timeline { item, .. } => {
                let row = json!(item);
                if row["type"] == "notification" {
                    session.steer("ask".into()).await.unwrap();
                }
                let said = [&row["message"], &row["text"], &row["status"]];
                rows.push(said.into_iter().find_map(Value::as_str).unwrap().to_owned());
            }
            AgentStreamEvent::PermissionRequested { request, .. } => {
                // The second question comes after the job, and keeps the turn open by itself.
                asked += 1;
                tokio::time::sleep(Duration::from_millis(600)).await;
                let answer = serde_json::from_value(json!({
                    "behavior": "allow",
                    "updatedInput": {"answers": {"Answer": "this"}},
                }));
                session
                    .respond_permission(&request.id, answer.unwrap())
                    .await
                    .unwrap();
            }
            AgentStreamEvent::TurnCompleted { .. } => break,
            AgentStreamEvent::TurnFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    }
    assert_eq!(asked, 2);
    let refused = "Follow-up prompt failed\nNot now";
    assert_eq!(rows, ["running", refused, "this", "completed", "done"]);
    let steered = session.steer("late".into()).await;
    assert!(matches!(steered, Err(ClaudeError::CannotSteer { .. })));

    // Nobody waits for a daemon. Its row ends with the turn.
    session.send_prompt("daemon".into()).await.unwrap();
    let mut seen = Vec::new();
    loop {
        match next(&mut session).await {
            AgentStreamEvent::Timeline { item, .. } => seen.push(json!(item)["status"].clone()),
            AgentStreamEvent::TurnCompleted { .. } => break,
            _ => {}
        }
    }
    assert_eq!(seen, ["running", "completed"]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_turn_goes_on_while_the_context_is_compacted() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = waiting(dir.path()).await;
    session.steer("compact".into()).await.unwrap();
    let mut rows = Vec::new();
    loop {
        match next(&mut session).await {
            AgentStreamEvent::Timeline { item, .. } => {
                let row = json!(item);
                let kind = row["type"].as_str().unwrap().to_owned();
                match kind.as_str() {
                    "assistant_message" => rows.push(row["text"].as_str().unwrap().to_owned()),
                    "compaction" => {
                        rows.push(format!("{kind} {}", row["status"].as_str().unwrap()))
                    }
                    _ => {}
                }
            }
            AgentStreamEvent::TurnCompleted { .. } => break,
            AgentStreamEvent::TurnFailed { error, .. } => panic!("{error}"),
            _ => {}
        }
    }
    let expected = [
        "compaction loading",
        "done",
        "compacted",
        "compaction completed",
    ];
    assert_eq!(rows, expected);
    session.close().await.unwrap();
}

#[tokio::test]
async fn stopping_a_turn_that_waits_ends_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = waiting(dir.path()).await;
    session.interrupt().await.unwrap();
    let mut seen = Vec::new();
    while let Some(event) = session.next_event().await {
        match event {
            AgentStreamEvent::Timeline { item, .. } => seen.push(json!(item)["status"].clone()),
            AgentStreamEvent::TurnCanceled { turn_id, .. } => seen.push(json!(turn_id.is_some())),
            _ => {}
        }
    }
    seen.retain(|row| !row.is_null());
    assert_eq!(seen, [json!("running"), json!("canceled"), json!(true)]);
    assert!(matches!(
        session.process_state(),
        ClaudeProcessState::Exited { code: Some(0), .. }
    ));
}
