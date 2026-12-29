//! What Antigravity CLI does in its own way over ACP (upstream `plugins/antigravity-provider`:
//! `provider.ts` and `tool-calls.ts`).

use std::collections::HashMap;

use paseo_protocol::{AgentTimelineItem, McpToolIdentity, TodoItem, ToolCallDetail};
use serde_json::{Value, json};

use super::common::todo_item;

/// Whether an agent answers `session/load` only after it replayed the conversation. Before 1.5.15
/// the replay went on after the answer.
pub(super) fn replay_ends_at_answer(agent: &Value) -> bool {
    if agent["name"] != "Antigravity ACP Server" {
        return false;
    }
    let version = agent["version"].as_str().unwrap_or("");
    let release = version.split(['-', '+']).next().unwrap_or("");
    let numbers: Option<Vec<u64>> = release.split('.').map(|part| part.parse().ok()).collect();
    numbers.is_some_and(|numbers| numbers.len() == 3 && numbers >= vec![1, 5, 15])
}

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn detail(fields: Value) -> Option<ToolCallDetail> {
    let Value::Object(mut fields) = fields else {
        return None;
    };
    fields.retain(|_, value| !value.is_null());
    serde_json::from_value(Value::Object(fields)).ok()
}

/// The MCP tool that a call runs through `call_mcp_tool`, with its arguments.
pub(super) fn wrapped_mcp(call: &Value) -> Option<(McpToolIdentity, &Value)> {
    if call["name"] != "call_mcp_tool" {
        return None;
    }
    let input = &call["rawInput"];
    let part = |name: &str| {
        let part = input[name].as_str().filter(|part| !part.is_empty());
        part.map(str::to_owned)
    };
    let identity = McpToolIdentity {
        server: part("ServerName")?,
        tool: part("ToolName")?,
    };
    Some((identity, &input["Arguments"]))
}

/// How a call of one of Antigravity's own tools looks. `None` leaves it to the ACP kind.
pub(super) fn tool_detail(call: &Value) -> Option<ToolCallDetail> {
    let (name, input) = (call["name"].as_str().unwrap_or(""), &call["rawInput"]);
    let output = &call["rawOutput"];
    if let Some((_, arguments)) = wrapped_mcp(call) {
        return Some(ToolCallDetail::Unknown {
            input: arguments.clone(),
            output: output.clone(),
        });
    }
    if name.starts_with("mcp_") {
        let mut input = input.clone();
        if let Some(input) = input.as_object_mut() {
            input.remove("toolSummary");
        }
        let output = output.clone();
        return Some(ToolCallDetail::Unknown { input, output });
    }
    let own = match name {
        "invoke_subagent" => invoke_subagent(input, output),
        "send_message" => send_message(input),
        "manage_subagents" => manage_subagents(input, output),
        "define_subagent" => define_subagent(input),
        "run_command" => input["CommandLine"].as_str().map(|command| {
            json!({
                "type": "shell",
                "command": command,
                "output": output["output"].as_str(),
                "exitCode": output["exit_code"].as_f64(),
            })
        }),
        "write_file" => input["Path"].as_str().map(
            |path| json!({"type": "write", "filePath": path, "content": input["Content"].as_str()}),
        ),
        "search_web" => input["query"]
            .as_str()
            .map(|query| json!({"type": "search", "toolName": "web_search", "query": query})),
        _ => None,
    };
    own.or_else(|| read(call)).and_then(detail)
}

fn read(call: &Value) -> Option<Value> {
    if call["kind"] != "read" {
        return None;
    }
    let input = &call["rawInput"];
    let path = call["locations"][0]["path"].as_str();
    let path = path.or_else(|| input["Path"].as_str());
    let path = path.filter(|path| !path.is_empty())?;
    let line = |name: &str| input[name].as_u64().filter(|line| *line > 0);
    let offset = line("StartLine");
    let limit = offset.zip(line("EndLine"));
    let limit = limit.and_then(|(offset, end)| Some(end.checked_sub(offset)? + 1));
    Some(json!({"type": "read", "filePath": path, "offset": offset, "limit": limit}))
}

/// A row with the robot of a subagent. `lines` are its header.
fn subagent_row(
    label: Option<String>,
    lines: &[Option<String>],
    sections: [Option<&str>; 2],
) -> Value {
    let lines: Vec<&str> = lines.iter().flatten().map(String::as_str).collect();
    let header = lines.join("\n");
    let header = Some(header.as_str()).filter(|header| !header.is_empty());
    let sections: Vec<&str> = [header, sections[0], sections[1]]
        .into_iter()
        .flatten()
        .collect();
    json!({
        "type": "plain_text",
        "icon": "bot",
        "label": label.filter(|label| !label.is_empty()),
        "text": (!sections.is_empty()).then(|| sections.join("\n\n")),
    })
}

fn output_text(output: &Value) -> Option<String> {
    match output {
        Value::Null => None,
        Value::String(_) => text(output).map(str::to_owned),
        other => Some(other.to_string()),
    }
}

fn invoke_subagent(input: &Value, output: &Value) -> Option<Value> {
    let [role, kind, model, prompt, workspace] =
        ["Role", "TypeName", "Model", "Prompt", "Workspace"].map(|name| text(&input[name]));
    [role, kind, model, prompt, workspace]
        .iter()
        .flatten()
        .next()?;
    let label: Vec<String> = [
        role.or(kind).map(str::to_owned),
        model.map(|model| format!("({model})")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let lines = [
        ("Role", role),
        ("Type", kind),
        ("Model", model),
        ("Workspace", workspace),
    ]
    .map(|(name, value)| value.map(|value| format!("{name}: {value}")));
    let output = output_text(output);
    let sections = [prompt, output.as_deref()];
    Some(subagent_row(Some(label.join(" ")), &lines, sections))
}

fn send_message(input: &Value) -> Option<Value> {
    let (recipient, message) = (text(&input["Recipient"]), text(&input["Message"]));
    recipient.or(message)?;
    let label = recipient.map_or("Send message".to_owned(), |name| format!("To {name}"));
    Some(subagent_row(Some(label), &[], [message, None]))
}

fn manage_subagents(input: &Value, output: &Value) -> Option<Value> {
    let action = text(&input["Action"]);
    let ids: Vec<&str> = input["ConversationIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text)
        .collect();
    let output = output_text(output);
    if action.is_none() && ids.is_empty() && output.is_none() {
        return None;
    }
    let label = action.map(|action| match ids.len() {
        0 => action.to_owned(),
        count => format!("{action} ({count})"),
    });
    let lines = [
        action.map(|action| format!("Action: {action}")),
        (!ids.is_empty()).then(|| format!("Conversation IDs: {}", ids.join(", "))),
    ];
    Some(subagent_row(label, &lines, [output.as_deref(), None]))
}

fn define_subagent(input: &Value) -> Option<Value> {
    let [name, description, prompt] =
        ["Name", "Description", "SystemPrompt"].map(|name| text(&input[name]));
    name.or(description).or(prompt)?;
    let label = name.map(str::to_owned);
    Some(subagent_row(label, &[], [description, prompt]))
}

/// The todo list that an `update_steps` call stands for, `Some(None)` while it still runs. `None`
/// leaves the call as it is.
pub(super) fn todo_list(call: &Value) -> Option<Option<AgentTimelineItem>> {
    if call["name"] != "update_steps" || call["status"] == "failed" {
        return None;
    }
    if call["status"] != "completed" {
        return Some(None);
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut items = Vec::new();
    for step in call["rawInput"]["steps"].as_array()? {
        let (title, status) = (step["title"].as_str()?.trim(), step["status"].as_str()?);
        let (status, note) = match status {
            "done" | "completed" => ("completed", ""),
            "skipped" => ("completed", " (skipped)"),
            "failed" => ("pending", " (failed)"),
            "pending" | "in_progress" => (status, ""),
            _ => return None,
        };
        if title.is_empty() {
            continue;
        }
        let occurrence = seen.entry(title).or_default();
        *occurrence += 1;
        items.push(TodoItem {
            id: Some(json!([title, occurrence]).to_string()),
            ..todo_item(format!("{title}{note}"), status, None)
        });
    }
    Some(Some(AgentTimelineItem::Todo { items }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_replay_ends_at_the_answer_since_1_5_15() {
        let name = "Antigravity ACP Server";
        for (name, version, ends) in [
            (name, "1.5.15", true),
            (name, "1.5.30-beta.1", true),
            (name, "1.6.0", true),
            (name, "2.0.0+7", true),
            (name, "1.5.14", false),
            (name, "1.5", false),
            (name, "next", false),
            ("other", "1.5.15", false),
        ] {
            let agent = json!({"name": name, "version": version});
            assert_eq!(replay_ends_at_answer(&agent), ends, "{agent}");
        }
        assert!(!replay_ends_at_answer(&Value::Null));
    }

    #[test]
    fn tools_look_like_what_they_do() {
        for (call, expected) in [
            (
                json!({"name": "run_command", "rawInput": {"CommandLine": "make"},
                    "rawOutput": {"output": "done", "exit_code": 2}}),
                json!({"type": "shell", "command": "make", "output": "done", "exitCode": 2.0}),
            ),
            (
                json!({"name": "write_file", "rawInput": {"Path": "/a", "Content": "x"}}),
                json!({"type": "write", "filePath": "/a", "content": "x"}),
            ),
            (
                json!({"name": "search_web", "kind": "fetch", "rawInput": {"query": "rust"}}),
                json!({"type": "search", "toolName": "web_search", "query": "rust"}),
            ),
            (
                json!({"name": "read_file", "kind": "read", "locations": [{"path": "/b"}],
                    "rawInput": {"Path": "/a", "StartLine": 5, "EndLine": 9}}),
                json!({"type": "read", "filePath": "/b", "offset": 5.0, "limit": 5.0}),
            ),
            (
                json!({"name": "mcp_files_read", "rawInput": {"path": "/a", "toolSummary": "x"},
                    "rawOutput": "text"}),
                json!({"type": "unknown", "input": {"path": "/a"}, "output": "text"}),
            ),
            (
                json!({"name": "call_mcp_tool", "rawInput": {
                    "ServerName": "files", "ToolName": "read", "Arguments": {"path": "/a"}}}),
                json!({"type": "unknown", "input": {"path": "/a"}, "output": null}),
            ),
            (
                json!({"name": "invoke_subagent", "rawOutput": "started", "rawInput": {
                    "Role": "Tester", "TypeName": "self", "Model": "fast", "Prompt": " Test it "}}),
                json!({"type": "plain_text", "icon": "bot", "label": "Tester (fast)",
                    "text": "Role: Tester\nType: self\nModel: fast\n\nTest it\n\nstarted"}),
            ),
            (
                json!({"name": "send_message", "rawInput": {"Recipient": "a", "Message": "Hi"}}),
                json!({"type": "plain_text", "icon": "bot", "label": "To a", "text": "Hi"}),
            ),
            (
                json!({"name": "manage_subagents", "rawInput": {
                    "Action": "kill", "ConversationIds": ["a", " ", "b"]}}),
                json!({"type": "plain_text", "icon": "bot", "label": "kill (2)",
                    "text": "Action: kill\nConversation IDs: a, b"}),
            ),
            (
                json!({"name": "define_subagent", "rawInput": {
                    "Name": "Critic", "Description": "Finds faults"}}),
                json!({"type": "plain_text", "icon": "bot", "label": "Critic",
                    "text": "Finds faults"}),
            ),
        ] {
            assert_eq!(json!(tool_detail(&call)), expected, "{call}");
        }
        for call in [
            json!({"name": "edit_file", "kind": "edit", "rawInput": {"Path": "/a"}}),
            json!({"name": "run_command", "kind": "execute", "rawInput": {}}),
            json!({"name": "send_message", "rawInput": {}}),
        ] {
            assert_eq!(tool_detail(&call), None, "{call}");
        }
    }

    #[test]
    fn steps_become_a_todo_list() {
        let call = |status: &str, step: &str| {
            json!({"name": "update_steps", "status": status, "rawInput": {"steps": [
                {"title": "Build", "status": "done"},
                {"title": " Build ", "status": step},
                {"title": " ", "status": "pending"},
            ]}})
        };
        let found = todo_list(&call("completed", "skipped")).unwrap();
        let items = json!(found)["items"].take();
        assert_eq!(items[0]["id"], r#"["Build",1]"#);
        assert_eq!(items[1]["id"], r#"["Build",2]"#);
        assert_eq!(items[1]["text"], "Build (skipped)");
        assert_eq!(items[1]["completed"], true);
        assert_eq!(items.as_array().unwrap().len(), 2);
        assert_eq!(todo_list(&call("in_progress", "done")), Some(None));
        assert_eq!(todo_list(&call("failed", "done")), None);
        assert_eq!(todo_list(&call("completed", "odd")), None);
        assert_eq!(todo_list(&json!({"name": "other"})), None);
    }
}
