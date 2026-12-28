//! How the tools of Paseo itself are named for people.

use serde_json::Value;

/// What JavaScript's `trim` and `\s` take for whitespace.
pub fn whitespace(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// `text` on one line with single spaces.
pub fn normalize(text: &str) -> String {
    text.split(whitespace)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `name` in lower case, but for its first letter.
pub fn sentence(name: String) -> String {
    let lower = name.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => lower,
    }
}

/// Upstream `isSpeakToolName`: Paseo's voice tool, whatever server the name spells out.
pub fn is_speak_tool(name: &str) -> bool {
    name.rsplit(|c: char| !c.is_ascii_alphanumeric())
        .find(|s| !s.is_empty())
        .is_some_and(|word| word.eq_ignore_ascii_case("speak"))
}

/// The Paseo tool that a call runs. `mcp` is the server and tool it reports, and decides when there;
/// the name is read for calls recorded without it.
pub fn paseo_tool(name: &str, mcp: Option<(&str, &str)>) -> Option<String> {
    let name = name.trim_matches(whitespace).to_lowercase();
    let name = name.as_str();
    let server = |s: &str| s == "paseo" || s.starts_with("paseo_");
    if let Some((called, tool)) = mcp {
        let tool = tool.trim().to_lowercase();
        if is_speak_tool(&tool) {
            return None;
        }
        return server(called.trim().to_lowercase().as_str()).then_some(tool);
    }
    if !is_speak_tool(name) {
        if name.contains("__") {
            let parts: Vec<_> = name.split("__").filter(|s| !s.is_empty()).collect();
            if parts.len() >= 3 && parts[0] == "mcp" && server(parts[1]) {
                return Some(parts[2..].join("__"));
            }
        } else if let Some((prefix, leaf)) = name.split_once('.')
            && server(prefix)
        {
            return Some(leaf.into());
        }
    }
    name.strip_prefix("paseo_")
        .filter(|s| !s.starts_with('_'))
        .map(str::to_owned)
}

/// The label of a Paseo tool and what the call is about (upstream
/// `paseo-tool-presentation/catalog.ts`, in context field priority order).
pub fn paseo_tool_display(leaf: &str, input: &Value) -> (String, String) {
    let (label, fields): (&str, &[&str]) = match leaf {
        "create_agent" => ("Create agent", &["title", "initialPrompt"]),
        "send_agent_prompt" => ("Send message", &["prompt"]),
        "subscribe_agent" => ("Subscribe to agent", &["agentId"]),
        "unsubscribe_agent" => ("Unsubscribe from agent", &["agentId"]),
        "list_agent_subscriptions" => ("List agent subscriptions", &[]),
        "get_agent_status" => ("Check agent", &["agentId"]),
        "get_agent_activity" => ("Read agent activity", &["agentId"]),
        "list_agents" => ("List agents", &["query", "workspaceId", "cwd"]),
        "update_agent" => ("Update agent", &["name", "agentId"]),
        "set_agent_mode" => ("Set agent mode", &["modeId"]),
        "cancel_agent" => ("Cancel agent", &["agentId"]),
        "archive_agent" => ("Archive agent", &["agentId"]),
        "kill_agent" => ("Kill agent", &["agentId"]),
        "list_pending_permissions" => ("List permissions", &[]),
        "respond_to_permission" => ("Respond to permission", &["agentId"]),
        "create_workspace" => ("Create workspace", &["title", "branchName", "branch"]),
        "list_hosts" => ("List hosts", &[]),
        "list_workspaces" => ("List workspaces", &["query", "projectId", "cwd"]),
        "inspect_workspace" => ("Inspect workspace", &["workspaceId"]),
        "rename_workspace" => ("Rename workspace", &["title"]),
        "update_workspace" => ("Update workspace", &["title", "workspaceId"]),
        "archive_workspace" => ("Archive workspace", &["workspaceId"]),
        "list_workspace_scripts" => ("List scripts", &[]),
        "start_workspace_script" => ("Start script", &["scriptName"]),
        "stop_workspace_script" => ("Stop script", &["scriptName"]),
        "create_terminal" => ("Create terminal", &["name", "command"]),
        "list_terminals" => ("List terminals", &[]),
        "capture_terminal" => ("Read terminal", &["terminalId"]),
        "send_terminal_keys" => ("Send keys", &["keys"]),
        "kill_terminal" => ("Kill terminal", &["terminalId"]),
        "subscribe_change_request" => ("Watch change request", &["url"]),
        "unsubscribe_change_request" => ("Stop watching change request", &["url"]),
        "change_request_update" => ("Change request update", &[]),
        "create_schedule" => ("Create schedule", &["name", "cron"]),
        "create_heartbeat" => ("Create heartbeat", &["name", "cron"]),
        "update_schedule" => ("Update schedule", &["name", "id"]),
        "list_schedules" => ("List schedules", &[]),
        "inspect_schedule" => ("Inspect schedule", &["id"]),
        "schedule_logs" => ("Read schedule logs", &["id"]),
        "run_schedule_once" => ("Run schedule", &["id"]),
        "pause_schedule" => ("Pause schedule", &["id"]),
        "resume_schedule" => ("Resume schedule", &["id"]),
        "delete_schedule" => ("Delete schedule", &["id"]),
        "delete_heartbeat" => ("Delete heartbeat", &["id"]),
        "list_providers" => ("List providers", &[]),
        "list_models" => ("List models", &["provider"]),
        "list_profiles" => ("List profiles", &[]),
        "inspect_provider" => ("Inspect provider", &["provider"]),
        "browser_list_hosts" => ("List browser hosts", &[]),
        "browser_list_tabs" => ("List browser tabs", &[]),
        "browser_new_tab" => ("Open browser tab", &["url"]),
        "browser_close_tab" => ("Close browser tab", &["browserId"]),
        "browser_navigate" => ("Navigate", &["url"]),
        "browser_back" => ("Go back", &[]),
        "browser_forward" => ("Go forward", &[]),
        "browser_reload" => ("Reload page", &[]),
        "browser_snapshot" => ("Snapshot page", &[]),
        "browser_screenshot" => ("Take screenshot", &[]),
        "browser_click" => ("Click element", &["ref"]),
        "browser_hover" => ("Hover element", &["ref"]),
        "browser_drag" => ("Drag element", &["sourceRef"]),
        "browser_fill" => ("Fill field", &["ref"]),
        "browser_select" => ("Select option", &["value", "ref"]),
        "browser_type" => ("Type text", &["text"]),
        "browser_keypress" => ("Press key", &["key"]),
        "browser_upload" => ("Upload files", &["filePaths"]),
        "browser_wait" => ("Wait for page", &["text", "url"]),
        "browser_scroll" => ("Scroll page", &[]),
        "browser_resize" => ("Resize browser", &[]),
        "browser_logs" => ("Read browser logs", &[]),
        "browser_evaluate" => ("Run JavaScript", &["function"]),
        _ => {
            let words = leaf
                .split(['.', '_', '-'])
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            return (sentence(words), String::new());
        }
    };
    let mut context = String::new();
    for &key in fields {
        let value = &input[key];
        if key == "agentId" && !value.is_string() {
            continue;
        }
        match value {
            Value::String(s) if !s.trim_matches(whitespace).is_empty() => {
                context = short_context(s)
            }
            Value::Number(n) => context = n.to_string(),
            Value::Array(a) if !a.is_empty() => {
                context = short_context(a[0].as_str().unwrap_or_default());
                if !context.is_empty() && a.len() > 1 {
                    context.push_str(&format!(" +{}", a.len() - 1));
                }
            }
            _ => continue,
        }
        break;
    }
    if leaf == "create_workspace"
        && context.is_empty()
        && let Some(path) = input["path"].as_str()
        && let Some(base) = path.rsplit(['/', '\\']).find(|s| !s.is_empty())
    {
        context = short_context(base);
    }
    if leaf == "browser_resize" && input["width"].is_number() && input["height"].is_number() {
        context = format!("{}×{}", input["width"], input["height"]);
    }
    (label.into(), context)
}

fn short_context(value: &str) -> String {
    let window: Vec<_> = value.encode_utf16().take(481).collect();
    let text = normalize(&String::from_utf16_lossy(&window[..window.len().min(480)]));
    if text.is_empty() || (window.len() <= 480 && text.encode_utf16().count() <= 120) {
        return text;
    }
    let mut kept: Vec<_> = text.encode_utf16().take(119).collect();
    if matches!(kept.last(), Some(0xd800..=0xdbff)) {
        kept.pop();
    }
    format!(
        "{}…",
        String::from_utf16_lossy(&kept).trim_end_matches(whitespace)
    )
}
