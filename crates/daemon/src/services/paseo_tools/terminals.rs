use super::{
    ToolContext, ToolDefinition, ToolGroup, ToolOutput, ToolResult, ToolScope, parse_args,
};
use crate::services::terminal::{
    CreateTerminal, TerminalSession, capture_range, keys, resolve_legacy_workspace,
    terminals_for_root,
};
use paseo_protocol::TerminalSize;
use serde_json::{Value, json};

fn tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> ToolDefinition {
    let mut input_schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": properties
    });
    if !required.is_empty() {
        input_schema["required"] = json!(required);
    }
    ToolDefinition {
        name,
        title: Some(title),
        description,
        agent_only: false,
        group: ToolGroup::Orchestration,
        input_schema,
        output_schema: super::output::schema(name),
    }
}

pub(super) fn definitions() -> Vec<ToolDefinition> {
    vec![
        tool(
            "list_terminals",
            "List terminals",
            "List terminals for a working directory or across all working directories.",
            json!({
                "workspaceId": {"type": "string", "minLength": 1, "description": "Filter terminals belonging to this workspace ID."},
                "cwd": {"type": "string", "description": "Optional working directory. Defaults to your current working directory."},
                "all": {"type": "boolean", "description": "List terminals across all working directories."}
            }),
            &[],
        ),
        tool(
            "create_terminal",
            "Create terminal",
            "Create a new PTY-backed terminal in an active workspace.",
            json!({
                "workspaceId": {"type": "string", "minLength": 1, "description": "Active workspace ID to own the terminal."},
                "cwd": {"type": "string", "minLength": 1, "description": "Working directory for the terminal (expands leading ~)."},
                "name": {"type": "string", "minLength": 1, "description": "Optional display name for the terminal."},
                "command": {"type": "string", "minLength": 1, "description": "Optional executable to run instead of the default shell."},
                "args": {"type": "array", "items": {"type": "string"}, "description": "Optional command arguments."},
                "rows": {"type": "integer", "minimum": 1, "description": "Optional initial row count."},
                "cols": {"type": "integer", "minimum": 1, "description": "Optional initial column count."}
            }),
            &[],
        ),
        tool(
            "kill_terminal",
            "Kill terminal",
            "Terminate a running terminal by ID.",
            json!({
                "terminalId": {"type": "string", "minLength": 1, "description": "Terminal ID to terminate."}
            }),
            &["terminalId"],
        ),
        tool(
            "capture_terminal",
            "Capture terminal",
            "Read lines from a terminal's scrollback and screen buffer.",
            json!({
                "terminalId": {"type": "string", "minLength": 1, "description": "Terminal ID to capture."},
                "start": {"type": "integer", "description": "Start line index (negative values count from the end)."},
                "end": {"type": "integer", "description": "End line index inclusive (negative values count from the end)."},
                "scrollback": {"type": "boolean", "description": "Start at the first line of the scrollback."},
                "stripAnsi": {"type": "boolean", "default": true, "description": "Strip ANSI escape sequences (output is always plain text)."}
            }),
            &["terminalId"],
        ),
        tool(
            "send_terminal_keys",
            "Send terminal keys",
            "Send text or a key token: Enter, Tab, Escape, Space, BSpace, Up, Down, Left, Right, Home, End, Insert, Delete, PageUp, PageDown, or F1-F12. Combine C- (Ctrl), M- (Alt), and S- (Shift) prefixes, e.g. C-r, S-Tab, or C-M-Left. Set literal=true to send the text unchanged.",
            json!({
                "terminalId": {"type": "string", "minLength": 1, "description": "Terminal ID to receive input."},
                "keys": {"type": "string", "description": "Text or a key token to send."},
                "literal": {"type": "boolean", "description": "Send the text unchanged."}
            }),
            &["terminalId", "keys"],
        ),
    ]
}

fn terminal_summary(session: &TerminalSession) -> Value {
    json!({
        "id": session.id,
        "name": session.name,
        "cwd": session.cwd,
    })
}

fn optional<T: serde::de::DeserializeOwned>(args: &Value, key: &str) -> Result<Option<T>, String> {
    args.get(key).cloned().map(parse_args).transpose()
}

fn nonempty<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    args.get(key)
        .map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{key} must be a non-empty string"))
        })
        .transpose()
}

pub(super) async fn call(
    ctx: &ToolContext,
    scope: &ToolScope,
    name: &str,
    args: Value,
) -> Option<ToolResult> {
    match name {
        "list_terminals" | "create_terminal" | "kill_terminal" | "capture_terminal"
        | "send_terminal_keys" => Some(
            execute(ctx, scope, name, args)
                .await
                .map(ToolOutput::structured),
        ),
        _ => None,
    }
}

async fn execute(
    ctx: &ToolContext,
    scope: &ToolScope,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    if !args.is_object() {
        return Err("Expected tool arguments object".into());
    }
    let workspace = ctx.workspace()?;
    let terminals = workspace.terminals();
    match name {
        "list_terminals" => {
            let workspace_id = nonempty(&args, "workspaceId")?;
            let all = optional::<bool>(&args, "all")?.unwrap_or(false);
            let sessions = if let Some(id) = workspace_id {
                terminals
                    .all()
                    .into_iter()
                    .filter(|session| session.workspace_id == id)
                    .collect()
            } else if all {
                terminals.all()
            } else {
                let cwd = scope.resolve_cwd(optional::<String>(&args, "cwd")?.as_deref())?;
                terminals_for_root(terminals, &cwd, None, &[])
            };
            let items: Vec<Value> = sessions.iter().map(|s| terminal_summary(s)).collect();
            Ok(json!({"terminals": items}))
        }
        "create_terminal" => {
            let refs = workspace.active_workspace_refs().await;
            let req_workspace_id = nonempty(&args, "workspaceId")?.map(str::to_owned);
            let req_cwd =
                nonempty(&args, "cwd")?.map(paseo_core::workspace_provisioning::expand_tilde);
            let caller = scope.resolved_caller()?;
            let (workspace_id, cwd) = match (req_workspace_id, req_cwd) {
                (Some(id), Some(cwd)) => {
                    if !refs.iter().any(|(ref_id, _)| ref_id == &id) {
                        return Err(format!("Workspace {id} is not active or does not exist"));
                    }
                    (id, cwd)
                }
                (Some(id), None) => {
                    let cwd = refs
                        .iter()
                        .find(|(ref_id, _)| ref_id == &id)
                        .map(|(_, cwd)| cwd.clone())
                        .ok_or_else(|| format!("Workspace {id} is not active or does not exist"))?;
                    (id, cwd)
                }
                (None, Some(cwd)) => {
                    let id = resolve_legacy_workspace(&cwd, &refs)
                        .ok_or_else(|| "workspaceId is required".to_owned())?;
                    (id, cwd)
                }
                (None, None) => {
                    let caller =
                        caller.ok_or_else(|| "workspaceId or cwd is required".to_owned())?;
                    let id = caller
                        .workspace_id
                        .clone()
                        .or_else(|| resolve_legacy_workspace(&caller.cwd, &refs))
                        .ok_or_else(|| "workspaceId is required".to_owned())?;
                    if !refs.iter().any(|(ref_id, _)| ref_id == &id) {
                        return Err(format!("Workspace {id} is not active or does not exist"));
                    }
                    (id, caller.cwd.clone())
                }
            };
            let name = nonempty(&args, "name")?.map(str::to_owned);
            let command = nonempty(&args, "command")?.map(str::to_owned);
            let command_args = optional::<Vec<String>>(&args, "args")?.unwrap_or_default();
            let rows = optional::<u32>(&args, "rows")?;
            let cols = optional::<u32>(&args, "cols")?;
            let size = match (rows, cols) {
                (Some(0), _) | (_, Some(0)) => {
                    return Err("rows and cols must be positive integers".into());
                }
                (Some(rows), Some(cols)) => Some(TerminalSize { rows, cols }),
                (Some(rows), None) => Some(TerminalSize { rows, cols: 80 }),
                (None, Some(cols)) => Some(TerminalSize { rows: 24, cols }),
                (None, None) => None,
            };
            let session = terminals
                .create(CreateTerminal {
                    cwd,
                    workspace_id,
                    source: "agent",
                    input: None,
                    name,
                    command,
                    args: command_args,
                    size,
                    default_colors: None,
                    initial_palette_owner: None,
                    is_script: false,
                    extra_env: Vec::new(),
                    remove_env: Vec::new(),
                })
                .await?;
            Ok(terminal_summary(&session))
        }
        "kill_terminal" => {
            let terminal_id = nonempty(&args, "terminalId")?.ok_or("terminalId is required")?;
            if terminals.get(terminal_id).is_none() {
                return Err(format!("Terminal not found: {terminal_id}"));
            }
            terminals.kill(terminal_id).await;
            Ok(json!({"success": true}))
        }
        "capture_terminal" => {
            let terminal_id = nonempty(&args, "terminalId")?.ok_or("terminalId is required")?;
            let session = terminals
                .get(terminal_id)
                .ok_or_else(|| format!("Terminal not found: {terminal_id}"))?;
            let start = match optional::<bool>(&args, "scrollback")? {
                Some(true) => Some(0),
                _ => optional::<i64>(&args, "start")?,
            };
            let end = optional::<i64>(&args, "end")?;
            let (lines, total) = capture_range(session.capture(), start, end);
            Ok(json!({
                "terminalId": terminal_id,
                "lines": lines,
                "totalLines": total,
            }))
        }
        "send_terminal_keys" => {
            let terminal_id = nonempty(&args, "terminalId")?.ok_or("terminalId is required")?;
            let session = terminals
                .get(terminal_id)
                .ok_or_else(|| format!("Terminal not found: {terminal_id}"))?;
            let keys = args
                .get("keys")
                .and_then(Value::as_str)
                .ok_or("keys must be a string")?;
            if optional::<bool>(&args, "literal")?.unwrap_or(false) {
                session.write_input(keys.as_bytes());
            } else {
                let keys = keys::resolve(keys, session.key_mode());
                session.write_input(keys.as_bytes());
            }
            Ok(json!({"success": true}))
        }
        _ => unreachable!(),
    }
}
