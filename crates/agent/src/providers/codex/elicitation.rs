//! What MCP servers ask through Codex, such as the approvals of Computer Use (upstream
//! `handleMcpElicitationRequest`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use paseo_protocol::{
    AgentPermissionAction, AgentPermissionRequest, AgentPermissionResponse, AgentStreamEvent,
    McpToolIdentity, PermissionActionBehavior, PermissionActionIntent, PermissionActionVariant,
    PermissionRequestKind,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::common::new_id;
use super::{CodexSharedState, PendingCodexRequest};

pub(super) const METHOD: &str = "mcpServer/elicitation/request";

/// How long an answer lasts beyond the call it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Persist {
    Session,
    Always,
}

impl Persist {
    const ALL: [Self; 2] = [Self::Session, Self::Always];

    fn value(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Always => "always",
        }
    }

    fn action_id(self) -> &'static str {
        match self {
            Self::Session => "mcp_persist_session",
            Self::Always => "mcp_persist_always",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Session => "Allow for this session",
            Self::Always => "Always allow",
        }
    }

    /// The choices `_meta.persist` offers, one or a list. Unknown ones cannot be labelled.
    fn offered(meta: &Value) -> Vec<Self> {
        let persist = &meta["persist"];
        let offers = |choice: Self| match persist.as_array() {
            Some(offered) => offered.iter().any(|offered| offered == choice.value()),
            None => persist == choice.value(),
        };
        Self::ALL
            .into_iter()
            .filter(|choice| offers(*choice))
            .collect()
    }
}

fn actions(persist: &[Persist]) -> Vec<AgentPermissionAction> {
    let allow = |id: &str, label: &str, variant| AgentPermissionAction {
        id: id.to_owned(),
        label: label.to_owned(),
        behavior: PermissionActionBehavior::Allow,
        variant: Some(variant),
        intent: None,
    };
    let mut actions = vec![AgentPermissionAction {
        id: "deny".to_owned(),
        label: "Deny".to_owned(),
        behavior: PermissionActionBehavior::Deny,
        variant: Some(PermissionActionVariant::Danger),
        intent: Some(PermissionActionIntent::Dismiss),
    }];
    actions.extend(persist.iter().map(|choice| {
        allow(
            choice.action_id(),
            choice.label(),
            PermissionActionVariant::Secondary,
        )
    }));
    actions.push(allow(
        "allow_once",
        "Allow once",
        PermissionActionVariant::Primary,
    ));
    actions
}

/// The tool behind a request, which Codex names when it asks to approve a call.
fn approved_tool(server: &str, meta: &Value) -> Option<McpToolIdentity> {
    let tool = meta["tool_name"].as_str().filter(|tool| !tool.is_empty())?;
    (meta["codex_approval_kind"] == "mcp_tool_call").then(|| McpToolIdentity {
        server: server.to_owned(),
        tool: tool.to_owned(),
    })
}

/// Shows a request to the user, or returns the answer to one that a yes or no cannot settle.
pub(super) fn ask(
    provider: &str,
    rpc_id: Value,
    params: Value,
    shared: &Arc<Mutex<CodexSharedState>>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
) -> Result<(), Value> {
    let form = matches!(params["mode"].as_str(), Some("form" | "openai/form"));
    let required = params["requestedSchema"]["required"].as_array();
    if !form || required.is_some_and(|fields| !fields.is_empty()) {
        return Err(json!({"action": "decline", "content": null, "_meta": null}));
    }
    let server = params["serverName"].as_str().unwrap_or_default();
    let meta = &params["_meta"];
    let persist = Persist::offered(meta);
    let mcp = approved_tool(server, meta);
    let id = new_id();
    let request = AgentPermissionRequest {
        id: id.clone(),
        provider: provider.to_owned(),
        name: mcp.as_ref().map_or_else(
            || "CodexMcpElicitation".to_owned(),
            |mcp| format!("{}.{}", mcp.server, mcp.tool),
        ),
        mcp,
        kind: PermissionRequestKind::Tool,
        title: Some(format!("MCP approval: {server}")),
        description: params["message"].as_str().map(str::to_owned),
        input: Some(BTreeMap::from([
            ("mode".to_owned(), params["mode"].clone()),
            (
                "requestedSchema".to_owned(),
                params["requestedSchema"].clone(),
            ),
            ("url".to_owned(), params["url"].clone()),
        ])),
        detail: None,
        suggestions: None,
        actions: (!persist.is_empty()).then(|| actions(&persist)),
        metadata: Some(
            ["threadId", "turnId", "serverName", "elicitationId"]
                .map(|key| (key.to_owned(), params[key].clone()))
                .into(),
        ),
    };
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_permissions
        .insert(
            id,
            PendingCodexRequest {
                rpc_id,
                method: METHOD.to_owned(),
                persist,
            },
        );
    let _ = tx.send(AgentStreamEvent::PermissionRequested {
        provider: provider.to_owned(),
        request: Box::new(request),
    });
    Ok(())
}

pub(super) fn reply(response: &AgentPermissionResponse, persist: &[Persist]) -> Value {
    match response {
        AgentPermissionResponse::Allow {
            selected_action_id, ..
        } => {
            let chosen = persist
                .iter()
                .find(|choice| selected_action_id.as_deref() == Some(choice.action_id()));
            let meta = chosen.map(|choice| json!({"persist": choice.value()}));
            json!({"action": "accept", "content": {}, "_meta": meta})
        }
        AgentPermissionResponse::Deny { interrupt, .. } => {
            let action = if *interrupt == Some(true) {
                "cancel"
            } else {
                "decline"
            };
            json!({"action": action, "content": null, "_meta": null})
        }
    }
}

/// Codex settled a request, which then gets the returned answer. One that was answered here is not
/// pending any more.
pub(super) fn settled(
    provider: &str,
    params: &Value,
    shared: &Arc<Mutex<CodexSharedState>>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
) -> Option<Value> {
    let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
    let pending = &mut state.pending_permissions;
    let found = pending
        .iter()
        .find(|(_, request)| request.method == METHOD && request.rpc_id == params["requestId"]);
    let request_id = found.map(|(id, _)| id.clone())?;
    pending.remove(&request_id);
    let _ = tx.send(AgentStreamEvent::PermissionResolved {
        provider: provider.to_owned(),
        request_id,
        resolution: AgentPermissionResponse::Deny {
            selected_action_id: None,
            message: None,
            interrupt: Some(true),
        },
    });
    Some(json!({"action": "cancel", "content": null, "_meta": null}))
}
