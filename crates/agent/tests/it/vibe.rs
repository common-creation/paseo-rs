//! Mistral Vibe through a script that answers like `vibe-acp`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use paseo_agent::providers::{
    AcpAgentSession, AcpFlavor, ProviderKind, ProviderLaunchSpec, ProviderOverrideInput,
    ResolvedProviderConfig, check_vibe, discover_provider_catalog, list_session_commands,
    resolve_provider_registry,
};
use paseo_protocol::AgentStreamEvent;
use serde_json::{Value, json};

const VIBE: &str = r#"#!/usr/bin/env python3
import json, os, sys

if "--version" in sys.argv:
    print(os.environ.get("FAKE_VERSION", "vibe-acp 3.2.5"))
    sys.exit()

def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

def update(what, **fields):
    send(method="session/update", params={"sessionId": "v", "update": {"sessionUpdate": what, **fields}})

def text(value):
    return [{"type": "content", "content": {"type": "text", "text": value}}]

auth = json.loads(os.environ.get("FAKE_AUTH", '{"authenticated": true}'))
for line in sys.stdin:
    message = json.loads(line)
    id, method, result = message.get("id"), message.get("method"), {}
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {}}
    elif method == "_auth/status":
        if auth == "exit":
            sys.exit(3)
        result = auth
    elif method == "session/new":
        if "FAKE_SIGNED_OUT" in os.environ:
            send(id=id, error={"code": -32000, "message": "Authentication required"})
            continue
        model = lambda id, *levels: {"modelId": id, "name": id, "_meta": {"thinking_levels": levels}}
        result = {
            "sessionId": "v",
            "models": {"currentModelId": "large", "availableModels": [
                model("large", "off", "high"), model("small", "off"), model("none"),
                model("odd", "off", "off"), {"modelId": "plain", "name": "Plain"}]},
            "modes": {"currentModeId": "ask", "availableModes": [
                {"id": "ask", "name": "Ask"}, {"id": "auto-approve", "name": "Auto"}, {"id": "new", "name": "New"}]},
            "configOptions": [{"id": "thinking", "category": "thought_level", "type": "select", "currentValue": "high",
                "options": [{"value": "off", "name": "Off"}, {"value": "high", "name": "High"}]}]}
        if "FAKE_CONFIG" in os.environ:
            # The thinking level is there only for the other model.
            select = lambda id, category, value: {"id": id, "category": category, "type": "select", "currentValue": value, "options": []}
            options = [select("approval", "mode", "ask"), select("model", "model", "small")]
            options[0]["options"] = [{"value": "ask", "name": "Ask"}, {"value": "auto-approve", "name": "Auto"}]
            result = {"sessionId": "v", "configOptions": options}
    elif method in ("session/set_config_option", "session/set_mode"):
        params = message["params"]
        with open("calls", "a") as calls:
            print(method, params.get("configId"), params.get("value"), file=calls)
        if params.get("value") == "refused":
            send(id=id, error={"code": -32602, "message": "No such value"})
            continue
        if params.get("value") == "large":
            options.append(select("effort", "thought_level", "off"))
            options[-1]["options"] = [{"value": "off", "name": "Off"}, {"value": "high", "name": "High"}]
        next(option for option in options if option["id"] == params["configId"])["currentValue"] = params["value"]
        result = {"configOptions": options}
    elif method == "session/prompt":
        if message["params"]["prompt"][0]["text"] == "sign out":
            send(id=id, error={"code": -32000, "message": "Authentication required"})
            continue
        update("tool_call", toolCallId="c", title="Run", kind="execute", rawInput={"command": "make"}, content=text("one\n"))
        update("tool_call_update", toolCallId="c", content=text("two\n"))
        update("tool_call_update", toolCallId="c", status="in_progress")
        update("tool_call_update", toolCallId="c", status="completed", rawOutput={"stdout": "one\ntwo\nthree", "stderr": "bad"})
        result = {"stopReason": "end_turn"}
    send(id=id, result=result)
    if method == "session/set_config_option" and params["value"] == "high":
        options[0]["options"].append({"value": "new", "name": "New"})
        update("config_option_update", configOptions=options)
    if method == "session/new":
        update("available_commands_update", availableCommands=[{"name": "compact"}, {"name": "my-skill"}])
"#;

fn provider(dir: &Path, env: &[(&str, &str)]) -> ResolvedProviderConfig {
    let script = dir.join("vibe-acp");
    std::fs::write(&script, VIBE).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
    let own = ProviderOverrideInput {
        command: Some(vec![script.to_string_lossy().into_owned()]),
        env: Some(env.collect()),
        ..Default::default()
    };
    let overrides = BTreeMap::from([("mistral-vibe".to_owned(), own)]);
    let mut registry = resolve_provider_registry(&overrides).into_iter();
    registry.find(|found| found.id == "mistral-vibe").unwrap()
}

fn spec(dir: &Path, env: &[(&str, &str)]) -> ProviderLaunchSpec {
    let provider = provider(dir, env);
    ProviderLaunchSpec {
        provider_id: provider.id,
        label: provider.label,
        kind: ProviderKind::MistralVibe,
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

#[tokio::test]
async fn vibe_says_why_it_cannot_run() {
    let dir = tempfile::tempdir().unwrap();
    for (env, expected) in [
        (vec![], ""),
        (
            vec![(
                "FAKE_AUTH",
                r#"{"authenticated": true, "configError": null}"#,
            )],
            "",
        ),
        (
            vec![("FAKE_VERSION", "vibe-acp 3.2.4")],
            "3.2.4 is older than 3.2.5",
        ),
        (
            vec![("FAKE_VERSION", "vibe-acp")],
            "did not report its version",
        ),
        (
            vec![("FAKE_AUTH", r#"{"authenticated": false}"#)],
            "is not signed in",
        ),
        (
            vec![(
                "FAKE_AUTH",
                r#"{"authenticated": true, "configError": "bad key"}"#,
            )],
            "config error: bad key. Check",
        ),
        (vec![("FAKE_AUTH", "{}")], "unexpected _auth/status payload"),
        (vec![("FAKE_AUTH", r#""exit""#)], "Could not verify"),
    ] {
        let found = check_vibe(&provider(dir.path(), &env)).await;
        let found = found.err().unwrap_or_default();
        assert!(found.contains(expected), "{env:?}: {found}");
        assert_eq!(found.is_empty(), expected.is_empty(), "{env:?}: {found}");
    }
}

#[tokio::test]
async fn vibe_lists_the_thinking_levels_of_each_model() {
    let dir = tempfile::tempdir().unwrap();
    let provider = provider(dir.path(), &[]);
    let catalog = discover_provider_catalog(&provider, None).await.unwrap();
    let models: Vec<Value> = catalog
        .models
        .iter()
        .map(|model| {
            let options = model.thinking_options.iter().flatten();
            let labels: Vec<&str> = options.map(|option| option.label.as_str()).collect();
            json!([model.id, labels, model.default_thinking_option_id])
        })
        .collect();
    let shared = json!(["Off", "High"]);
    assert_eq!(
        models,
        [
            json!(["large", ["Off", "High"], "high"]),
            json!(["small", ["Off"], null]),
            json!(["none", [], null]),
            json!(["odd", shared, "high"]),
            json!(["plain", shared, "high"]),
        ]
    );
    let modes: Vec<Value> = catalog
        .modes
        .iter()
        .map(|mode| json!([mode.id, mode.icon, mode.color_tier, mode.is_unattended]))
        .collect();
    assert_eq!(
        modes,
        [
            json!(["ask", "Shield", "safe", null]),
            json!(["auto-approve", "ShieldOff", "dangerous", true]),
            json!(["new", null, null, null]),
        ]
    );
    assert_eq!(catalog.default_mode_id.as_deref(), Some("ask"));
}

#[tokio::test]
async fn vibe_applies_what_was_chosen_through_its_options() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = |mode: &str, model: &str, thinking: &str| {
        let mut spec = spec(dir.path(), &[("FAKE_CONFIG", "1")]);
        spec.mode_id = Some(mode.to_owned());
        spec.model = Some(model.to_owned());
        spec.thinking_option_id = Some(thinking.to_owned());
        AcpAgentSession::start(spec, AcpFlavor::MistralVibe)
    };
    let mut session = chosen("auto-approve", "large", "high").await.unwrap();
    let mut named = Vec::new();
    while named.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(5), session.next_event());
        if let AgentStreamEvent::ModeChanged {
            current_mode_id,
            available_modes,
            ..
        } = event.await.unwrap().unwrap()
            && !available_modes.is_empty()
        {
            let unattended = available_modes.iter().map(|mode| mode.is_unattended);
            named.push(json!([current_mode_id, unattended.collect::<Vec<_>>()]));
        }
    }
    // The session names its modes at the start, and the agent then announced another one.
    let expected = [
        json!(["ask", [null, true]]),
        json!(["auto-approve", [null, true, null]]),
    ];
    assert_eq!(named, expected);
    session.close().await.unwrap();
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    let set = "session/set_config_option";
    let expected = ["approval auto-approve", "model large", "effort high"];
    let expected = expected.map(|call| format!("{set} {call}"));
    assert_eq!(calls.lines().collect::<Vec<_>>(), expected);

    let configured = provider(dir.path(), &[("FAKE_CONFIG", "1")]);
    let catalog = discover_provider_catalog(&configured, None).await.unwrap();
    assert_eq!(catalog.default_mode_id.as_deref(), Some("ask"));

    // It must not go on with a mode or a model that nobody chose.
    for (mode, model) in [("refused", "large"), ("ask", "refused")] {
        let error = chosen(mode, model, "high").await.err().unwrap();
        assert!(error.contains("No such value"), "{error}");
    }
    let mut session = chosen("ask", "large", "refused").await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn vibe_sessions_keep_shell_output_and_explain_a_missing_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let start = |spec| AcpAgentSession::start(spec, AcpFlavor::MistralVibe);
    let signed_out = start(spec(dir.path(), &[("FAKE_SIGNED_OUT", "1")])).await;
    let error = signed_out.err().unwrap();
    assert!(
        error.starts_with("Mistral Vibe is not signed in"),
        "{error}"
    );

    let commands = list_session_commands(spec(dir.path(), &[])).await.unwrap();
    let kinds: Vec<Value> = commands
        .iter()
        .map(|command| json!([command.name, command.kind]))
        .collect();
    assert_eq!(
        kinds,
        [json!(["compact", "command"]), json!(["my-skill", "skill"])]
    );

    let mut session = start(spec(dir.path(), &[])).await.unwrap();
    session.send_prompt("build".into()).await.unwrap();
    let mut outputs = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), session.next_event());
        match event.await.unwrap().unwrap() {
            AgentStreamEvent::Timeline { item, .. } => {
                let detail = &json!(item)["detail"];
                assert_eq!(detail["command"], "make");
                outputs.push(detail["output"].as_str().unwrap().to_owned());
            }
            AgentStreamEvent::TurnCompleted { .. } => break,
            _ => {}
        }
    }
    let streamed = "one\ntwo\n";
    assert_eq!(
        outputs,
        ["one\n", streamed, streamed, "one\ntwo\nthree\nbad"]
    );

    session.send_prompt("sign out".into()).await.unwrap();
    let error = loop {
        let event = tokio::time::timeout(Duration::from_secs(5), session.next_event());
        if let AgentStreamEvent::TurnFailed { error, .. } = event.await.unwrap().unwrap() {
            break error;
        }
    };
    assert!(
        error.starts_with("Mistral Vibe is not signed in"),
        "{error}"
    );
    session.close().await.unwrap();
}
