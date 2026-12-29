//! What each tool answers, for clients that read the result as data (upstream `outputSchema`).
//! Extra fields stay allowed: a newer host may add some, and clients refuse a result that its
//! schema rules out.
use super::HOST_TOOLS;
use serde_json::{Map, Value, json};

/// Null for a tool that has none.
pub(super) fn schema(tool: &str) -> Value {
    let mut fields = match tool {
        name if name.starts_with("browser_") => return browser(name),
        "list_hosts" => vec![
            (
                "self",
                object(&[("serverId", string()), ("label", string())]),
            ),
            ("hosts", list(host())),
        ],
        "create_workspace" | "update_workspace" => workspace_summary(),
        "list_workspaces" => page("workspaces", workspace_item()),
        "inspect_workspace" => workspace_details(),
        "archive_workspace" => vec![
            ("workspaceId", string()),
            ("archivedAgentIds", list(string())),
            ("removedDirectory", boolean()),
            (
                "directoryLeftBehind?",
                object(&[("path", string()), ("reason", string())]),
            ),
        ],
        "rename_workspace" => vec![
            ("success", boolean()),
            ("workspaceId", string()),
            ("title", string()),
        ],
        "list_workspace_scripts" => vec![("scripts", list(script()))],
        "start_workspace_script" | "stop_workspace_script" => vec![("script", script())],
        "create_agent" => vec![
            ("agentId", string()),
            ("type", string()),
            ("status", agent_status()),
            ("cwd", string()),
            ("workspaceId?", string()),
            ("currentModeId", nullable(string())),
            ("availableModes", list(mode())),
            ("detached?", boolean()),
            ("subscribed?", boolean()),
            ("guidance?", string()),
        ],
        "send_agent_prompt" => vec![
            ("success", boolean()),
            (
                "disposition?",
                one_of(&["turn_started", "out_of_band", "steered"]),
            ),
            ("deliveryStatus?", one_of(&["queued"])),
            ("messageId?", string()),
            (
                "activeTurnBehavior?",
                one_of(&["interrupt", "steer", "queue"]),
            ),
            ("status", agent_status()),
            ("subscribed?", boolean()),
            ("guidance?", string()),
        ],
        "subscribe_agent" => vec![
            (
                "subscription",
                object(&[
                    ("agentId", string()),
                    ("serverId?", string()),
                    ("boundToParent", boolean()),
                    ("createdAt", string()),
                ]),
            ),
            ("targetStatus", agent_status()),
            ("targetWaitingOn", count()),
            ("guidance", string()),
        ],
        "unsubscribe_agent" => vec![
            ("unsubscribed", boolean()),
            ("agentId", string()),
            ("serverId?", string()),
        ],
        "list_agent_subscriptions" => vec![(
            "subscriptions",
            list(object(&[
                ("agentId", string()),
                ("serverId?", string()),
                ("title?", string()),
                ("targetStatus?", agent_status()),
                ("targetWaitingOn?", count()),
                ("boundToParent", boolean()),
                ("createdAt", string()),
            ])),
        )],
        "get_agent_status" => vec![("status", agent_status()), ("snapshot", snapshot())],
        "list_agents" => page("agents", agent_item()),
        "get_agent_activity" => vec![
            ("agentId", string()),
            ("updateCount", number()),
            ("currentModeId", nullable(string())),
            ("content", string()),
        ],
        "set_agent_mode" => vec![("success", boolean()), ("newMode", string())],
        "list_pending_permissions" => vec![(
            "permissions",
            list(object(&[
                ("agentId", string()),
                ("status", agent_status()),
                ("request", permission_request()),
            ])),
        )],
        "cancel_agent"
        | "archive_agent"
        | "kill_agent"
        | "update_agent"
        | "respond_to_permission"
        | "kill_terminal"
        | "send_terminal_keys"
        | "pause_schedule"
        | "resume_schedule"
        | "delete_schedule"
        | "delete_heartbeat" => {
            vec![("success", boolean())]
        }
        "list_providers" => vec![("providers", list(object(&provider("id"))))],
        "inspect_provider" => {
            let mut fields = provider("provider");
            fields.push(("selectedModel", nullable(string())));
            fields.push(("features", list(feature())));
            fields
        }
        "list_models" => vec![("provider", string()), ("models", list(model()))],
        "list_profiles" => vec![
            ("usage?", map(usage_report())),
            ("profiles", list(profile())),
        ],
        "list_terminals" => vec![("terminals", list(object(&terminal())))],
        "create_terminal" => terminal(),
        "capture_terminal" => vec![
            ("terminalId", string()),
            ("lines", list(string())),
            ("totalLines", count()),
        ],
        "create_schedule" | "create_heartbeat" => schedule_summary(),
        "list_schedules" => vec![("schedules", list(object(&schedule_summary())))],
        "inspect_schedule" | "update_schedule" | "run_schedule_once" => {
            let mut fields = schedule_summary();
            fields.push(("runs", list(schedule_run())));
            fields
        }
        "schedule_logs" => vec![("runs", list(schedule_run()))],
        "subscribe_change_request" => {
            let state = || one_of(&["pending", "failed", "passed", "neutral"]);
            let mut stale = boolean();
            stale["description"] =
                json!("The last stored status is shown because a fresh read is pending or failed.");
            vec![
                ("url", string()),
                ("state", one_of(&["open", "closed", "merged"])),
                ("headSha", string()),
                ("checksState", state()),
                (
                    "checks",
                    list(object(&[
                        ("id", string()),
                        ("name", string()),
                        ("url?", string()),
                        ("state", state()),
                    ])),
                ),
                ("reviewDecision", nullable(string())),
                ("subscribed", boolean()),
                ("stale", stale),
            ]
        }
        "unsubscribe_change_request" => vec![("url", string()), ("removed", boolean())],
        _ => return Value::Null,
    };
    if HOST_TOOLS.contains(&tool) {
        fields.push(("serverId?", string()));
    }
    let mut schema = object(&fields);
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema
}

type Fields = Vec<(&'static str, Value)>;

fn string() -> Value {
    json!({"type":"string"})
}

fn boolean() -> Value {
    json!({"type":"boolean"})
}

fn number() -> Value {
    json!({"type":"number"})
}

fn count() -> Value {
    json!({"type":"integer","minimum":0})
}

fn one_of(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}

fn nullable(schema: Value) -> Value {
    json!({"anyOf":[schema,{"type":"null"}]})
}

fn list(items: Value) -> Value {
    json!({"type":"array","items":items})
}

fn map(values: Value) -> Value {
    json!({"type":"object","additionalProperties":values})
}

/// Any object.
fn anything() -> Value {
    map(json!({}))
}

/// A name that ends in `?` may be left out.
fn object(fields: &[(&str, Value)]) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (name, schema) in fields {
        let optional = name.strip_suffix('?');
        if optional.is_none() {
            required.push(*name);
        }
        properties.insert(optional.unwrap_or(name).to_owned(), schema.clone());
    }
    json!({"type":"object","properties":properties,"required":required})
}

fn page(name: &'static str, item: Value) -> Fields {
    vec![
        (name, list(item)),
        ("totalCount", count()),
        ("hasMore", boolean()),
    ]
}

fn host() -> Value {
    object(&[
        ("registrationId", string()),
        ("serverId", nullable(string())),
        ("label", nullable(string())),
        ("source", object(&[("id", string()), ("key", string())])),
        ("metadata", map(string())),
        ("enabled", boolean()),
        (
            "status",
            one_of(&["connecting", "online", "offline", "error", "disabled"]),
        ),
        ("targetDescription", string()),
        ("lastOnlineAt", nullable(string())),
        ("nextRetryAt", nullable(string())),
        (
            "error",
            nullable(object(&[("code", string()), ("message", string())])),
        ),
        ("version?", nullable(string())),
        ("permissions?", list(string())),
        ("connectedAt?", nullable(string())),
    ])
}

fn isolation() -> Value {
    one_of(&["local", "worktree", "managed"])
}

fn workspace_summary() -> Fields {
    vec![
        ("parentWorkspaceId?", string()),
        ("workspaceId", string()),
        ("projectId", nullable(string())),
        ("cwd", string()),
        ("isolation", isolation()),
        ("kind", one_of(&["directory", "local_checkout", "worktree"])),
        ("title", nullable(string())),
        ("background?", boolean()),
        ("metadata", anything()),
    ]
}

fn workspace_details() -> Fields {
    let mut fields = workspace_summary();
    fields.extend([
        ("project", nullable(string())),
        ("name", string()),
        ("branch", nullable(string())),
        ("baseBranch", nullable(string())),
        ("labels", list(string())),
        (
            "status",
            one_of(&[
                "needs_input",
                "failed",
                "running",
                "waiting",
                "attention",
                "done",
            ]),
        ),
        ("activityAt", nullable(string())),
        ("createdAt", nullable(string())),
        ("updatedAt", nullable(string())),
        ("lastUserMessageAt", nullable(string())),
    ]);
    fields
}

fn workspace_item() -> Value {
    object(&[
        ("workspaceId", string()),
        ("projectId", nullable(string())),
        ("project", nullable(string())),
        ("name", string()),
        ("branch?", string()),
        ("cwd", string()),
        ("isolation", isolation()),
        ("updatedAt", string()),
        ("background?", boolean()),
        ("hasMetadata?", boolean()),
    ])
}

fn script() -> Value {
    let state = one_of(&["connecting", "ready", "reconnecting", "error", "closed"]);
    let tunnel = object(&[
        ("exposureId", string()),
        ("providerId", string()),
        ("state", state),
        ("url", nullable(string())),
        ("stability", nullable(one_of(&["ephemeral", "stable"]))),
        ("detail", nullable(string())),
        ("error", nullable(string())),
    ]);
    object(&[
        ("scriptName", string()),
        ("type?", one_of(&["script", "service"])),
        ("hostname", string()),
        ("port", nullable(count())),
        ("localProxyUrl?", nullable(string())),
        ("publicProxyUrl?", nullable(string())),
        ("proxyUrl?", nullable(string())),
        ("tunnel?", nullable(tunnel)),
        ("lifecycle", one_of(&["running", "stopped"])),
        ("health", nullable(one_of(&["healthy", "unhealthy"]))),
        ("exitCode?", nullable(number())),
        ("terminalId?", nullable(string())),
    ])
}

fn agent_status() -> Value {
    one_of(&["initializing", "idle", "running", "error", "closed"])
}

fn agent_item() -> Value {
    object(&[
        ("agentId", string()),
        ("title", string()),
        ("status", agent_status()),
        ("waitingOn?", count()),
        ("provider", string()),
        ("workspaceId?", string()),
        ("cwd", string()),
        ("updatedAt", string()),
        ("requiresAttention?", boolean()),
        ("attentionReason?", string()),
        ("background?", boolean()),
        ("archivedAt?", string()),
        ("labels?", map(string())),
    ])
}

fn mode() -> Value {
    object(&[
        ("id", string()),
        ("label?", nullable(string())),
        ("description?", nullable(string())),
        ("icon?", nullable(string())),
        ("colorTier?", nullable(string())),
        ("permissionTier?", nullable(string())),
        ("isUnattended?", nullable(boolean())),
    ])
}

fn select_option() -> Value {
    object(&[
        ("id", string()),
        ("label?", nullable(string())),
        ("description?", nullable(string())),
        ("isDefault?", nullable(boolean())),
        ("metadata?", nullable(anything())),
    ])
}

fn model() -> Value {
    object(&[
        ("provider", string()),
        ("id", string()),
        ("aliases?", list(string())),
        ("isSelectable?", boolean()),
        ("legacy?", boolean()),
        ("label?", nullable(string())),
        ("description?", nullable(string())),
        ("isDefault?", nullable(boolean())),
        ("metadata?", nullable(anything())),
        ("contextWindowMaxTokens?", nullable(number())),
        ("thinkingOptions?", nullable(list(select_option()))),
        ("defaultThinkingOptionId?", nullable(string())),
    ])
}

/// A switch or a choice, as its `type` says.
fn feature() -> Value {
    let kind = |kind: &str, value: Value, more: Fields| {
        let mut fields = vec![
            ("type", literal(kind)),
            ("id", string()),
            ("label", string()),
            ("description?", string()),
            ("tooltip?", string()),
            ("icon?", string()),
            ("value", value),
        ];
        fields.extend(more);
        object(&fields)
    };
    let select = vec![
        ("desktopTrigger?", one_of(&["icon", "label"])),
        ("options", list(select_option())),
    ];
    json!({"oneOf":[
        kind("toggle", boolean(), Vec::new()),
        kind("select", nullable(string()), select),
    ]})
}

/// A setting that the provider offers, a switch or a choice like [`feature`].
fn control() -> Value {
    let kind = |kind: &str, default: Value, more: Fields| {
        let mut fields = vec![
            ("type", literal(kind)),
            ("key", string()),
            ("label", string()),
            ("description?", string()),
            ("tooltip?", string()),
            ("icon?", string()),
            ("defaultValue?", default),
        ];
        fields.extend(more);
        object(&fields)
    };
    let choice = object(&[
        ("value", string()),
        ("label", string()),
        ("description?", string()),
    ]);
    let select = vec![
        ("desktopTrigger?", one_of(&["icon", "label"])),
        ("choices", list(choice)),
    ];
    json!({"oneOf":[
        kind("toggle", boolean(), Vec::new()),
        kind("select", string(), select),
    ]})
}

fn literal(value: &str) -> Value {
    json!({"type":"string","const":value})
}

fn provider(id: &'static str) -> Fields {
    vec![
        (id, string()),
        ("label?", nullable(string())),
        ("description?", nullable(string())),
        ("enabled", boolean()),
        ("modes?", nullable(list(mode()))),
        ("status", string()),
        ("error?", string()),
    ]
}

fn permission_request() -> Value {
    object(&[
        ("id", string()),
        ("provider", string()),
        ("name", string()),
        ("mcp?", object(&[("server", string()), ("tool", string())])),
        (
            "kind",
            one_of(&["tool", "plan", "question", "mode", "other"]),
        ),
        ("title?", string()),
        ("description?", string()),
        ("input?", anything()),
        ("detail?", anything()),
        ("suggestions?", list(anything())),
        (
            "actions?",
            list(object(&[
                ("id", string()),
                ("label", string()),
                ("behavior", one_of(&["allow", "deny"])),
                ("variant?", one_of(&["primary", "secondary", "danger"])),
                (
                    "intent?",
                    one_of(&["implement", "implement_resume", "dismiss"]),
                ),
            ])),
        ),
        ("metadata?", anything()),
    ])
}

fn snapshot() -> Value {
    let usage = object(&[
        ("inputTokens?", number()),
        ("cachedInputTokens?", number()),
        ("outputTokens?", number()),
        ("totalCostUsd?", number()),
        ("contextWindowMaxTokens?", number()),
        ("contextWindowUsedTokens?", number()),
    ]);
    let work = object(&[
        ("count", count()),
        ("runningCount?", count()),
        ("heartbeatCount?", count()),
    ]);
    let runtime = object(&[
        ("provider", string()),
        ("sessionId", nullable(string())),
        ("model?", nullable(string())),
        ("thinkingOptionId?", nullable(string())),
        ("modeId?", nullable(string())),
        ("extra?", anything()),
    ]);
    let session = object(&[
        ("provider", string()),
        ("sessionId", string()),
        ("nativeHandle?", string()),
        ("metadata?", anything()),
    ]);
    let turn = object(&[("turnId", string()), ("startedAt", nullable(string()))]);
    let metric = object(&[
        ("label", string()),
        ("value", string()),
        ("tone?", one_of(&["default", "ok", "warning", "danger"])),
    ]);
    object(&[
        ("id", string()),
        ("provider", string()),
        ("cwd", string()),
        ("workspaceId?", string()),
        ("model", nullable(string())),
        ("features?", list(feature())),
        ("options?", anything()),
        ("controls?", list(control())),
        ("thinkingOptionId?", nullable(string())),
        ("effectiveThinkingOptionId?", nullable(string())),
        ("createdAt", string()),
        ("updatedAt", string()),
        ("lastUserMessageAt", nullable(string())),
        ("status", agent_status()),
        ("backgroundWork?", work),
        ("waitingOn?", count()),
        ("localWaitingOn?", count()),
        ("activeTurn?", nullable(turn)),
        ("nextTurnPending?", boolean()),
        ("lastSettledTurnId?", nullable(string())),
        ("capabilities", map(boolean())),
        ("currentModeId", nullable(string())),
        ("availableModes", list(mode())),
        ("pendingPermissions", list(permission_request())),
        ("persistence", nullable(session)),
        ("runtimeInfo?", runtime),
        ("usageScopeKey?", string()),
        ("lastUsage?", usage),
        ("sessionMetrics?", list(metric)),
        ("lastError?", string()),
        ("title", nullable(string())),
        ("labels", map(string())),
        ("metadata?", anything()),
        ("requiresAttention?", boolean()),
        ("attentionReason?", nullable(string())),
        ("attentionTimestamp?", nullable(string())),
        ("archivedAt?", nullable(string())),
        ("providerUnavailable?", boolean()),
        ("internal?", boolean()),
        ("background?", boolean()),
    ])
}

fn profile() -> Value {
    object(&[
        ("id", string()),
        ("name", string()),
        ("icon?", string()),
        ("color?", string()),
        ("provider", string()),
        ("model?", string()),
        ("modeId?", string()),
        ("thinkingOptionId?", string()),
        ("options?", anything()),
        ("systemPrompt?", string()),
        ("notes?", string()),
        ("usageReportIds?", list(string())),
    ])
}

fn usage_report() -> Value {
    let amount = || nullable(number());
    let window = object(&[
        ("id", string()),
        ("label", string()),
        ("usedPct?", amount()),
        ("remainingPct?", amount()),
        ("resetsAt?", nullable(string())),
        ("runsOutAt?", nullable(string())),
        ("shortfallPct?", amount()),
    ]);
    let balance = object(&[
        ("id", string()),
        ("label", string()),
        ("used?", amount()),
        ("remaining?", amount()),
        ("limit?", amount()),
        ("unit", one_of(&["usd", "credits", "requests", "tokens"])),
        ("resetsAt?", nullable(string())),
    ]);
    let detail = object(&[("id", string()), ("label", string()), ("value", string())]);
    let problem = object(&[
        ("kind", one_of(&["expired", "rejected", "no_quota"])),
        ("expiresAt?", string()),
        ("status?", number()),
        ("refreshedBy?", string()),
        ("detail?", string()),
    ]);
    object(&[
        ("sourceId", string()),
        ("sourceLabel", string()),
        ("account?", string()),
        ("refresh?", one_of(&["automatic", "manual"])),
        (
            "status",
            one_of(&[
                "pending",
                "available",
                "not_fetched",
                "unavailable",
                "error",
            ]),
        ),
        ("fetchedAt?", string()),
        ("successfulAt?", string()),
        ("lastSuccessfulAt?", string()),
        ("stale?", boolean()),
        ("planLabel?", string()),
        ("observedAt?", string()),
        ("error?", string()),
        ("retryAt?", string()),
        ("problem?", problem),
        ("windows?", list(window)),
        ("balances?", list(balance)),
        ("details?", list(detail)),
    ])
}

fn terminal() -> Fields {
    vec![("id", string()), ("name", string()), ("cwd", string())]
}

fn schedule_summary() -> Fields {
    let cadence = json!({"oneOf":[
        object(&[("type", literal("every")), ("everyMs", count())]),
        object(&[("type", literal("cron")), ("expression", string()), ("timezone?", string())]),
    ]});
    let config = object(&[
        ("provider", string()),
        ("cwd", string()),
        ("modeId?", string()),
        ("model?", string()),
        ("thinkingOptionId?", string()),
        ("archiveOnFinish?", boolean()),
        ("isolation?", one_of(&["local", "worktree"])),
        ("title?", nullable(string())),
        ("providerOptions?", anything()),
        ("featureValues?", anything()),
        ("systemPrompt?", string()),
        ("mcpServers?", anything()),
    ]);
    let target = json!({"oneOf":[
        object(&[("type", literal("agent")), ("agentId", string())]),
        object(&[("type", literal("new-agent")), ("config", config)]),
    ]});
    vec![
        ("id", string()),
        ("name", nullable(string())),
        ("prompt", string()),
        ("cadence", cadence),
        ("target", target),
        ("status", one_of(&["active", "paused", "completed"])),
        ("createdAt", string()),
        ("updatedAt", string()),
        ("nextRunAt", nullable(string())),
        ("lastRunAt", nullable(string())),
        ("pausedAt", nullable(string())),
        ("expiresAt", nullable(string())),
        ("maxRuns", nullable(count())),
    ]
}

fn schedule_run() -> Value {
    object(&[
        ("id", string()),
        ("scheduledFor", string()),
        ("startedAt", string()),
        ("endedAt", nullable(string())),
        ("status", one_of(&["running", "succeeded", "failed"])),
        ("agentId", nullable(string())),
        ("workspaceId?", nullable(string())),
        ("output", nullable(string())),
        ("error", nullable(string())),
    ])
}

fn browser(tool: &str) -> Value {
    let point = || [("x?", number()), ("y?", number())];
    let host = object(&[
        ("browserHostId", string()),
        ("label", string()),
        ("canOpenTabs", boolean()),
    ]);
    let command = tool.trim_start_matches("browser_");
    let mut fields: Fields = vec![("command", literal(command))];
    if command != "list_tabs" {
        fields.push(("browserId", string()));
    }
    match command {
        "list_hosts" => return object(&[("browserHosts", list(host))]),
        "list_tabs" => {
            let tab = object(&[
                ("browserId", string()),
                ("workspaceId?", string()),
                ("url", string()),
                ("title", string()),
                ("isActive", boolean()),
                ("isLoading", boolean()),
                ("canGoBack?", boolean()),
                ("canGoForward?", boolean()),
                ("browserHost", host.clone()),
            ]);
            fields.push(("tabs", list(tab)));
        }
        "new_tab" => fields.extend([
            ("workspaceId", string()),
            ("url", string()),
            ("browserHost", host.clone()),
        ]),
        "snapshot" => {
            let stats = object(&[
                ("nodeCount", count()),
                ("refCount", count()),
                ("textLength", count()),
                ("iframeCount?", count()),
                ("maxDepth?", count()),
            ]);
            fields.extend([
                ("workspaceId?", string()),
                ("url", string()),
                ("title", string()),
                ("format", one_of(&["aria-yaml"])),
                ("snapshot", string()),
                ("truncated", boolean()),
                ("stats", stats),
            ]);
        }
        "click" | "hover" => {
            fields.push(("ref", string()));
            fields.extend(point());
        }
        "fill" => fields.push(("ref", string())),
        "type" | "keypress" => {
            if command == "keypress" {
                fields.push(("key", string()));
            }
            fields.push(("ref?", string()));
            fields.extend(point());
        }
        "select" => fields.extend([("ref", string()), ("value", string())]),
        "upload" => fields.extend([("ref", string()), ("filePaths", list(string()))]),
        "drag" => fields.extend([
            ("sourceRef", string()),
            ("targetRef", string()),
            ("sourceX?", number()),
            ("sourceY?", number()),
            ("targetX?", number()),
            ("targetY?", number()),
        ]),
        "scroll" => {
            fields.extend([
                ("ref?", string()),
                ("deltaX", number()),
                ("deltaY", number()),
            ]);
            fields.extend(point());
        }
        "wait" => fields.push(("matched", one_of(&["text", "url"]))),
        "navigate" => fields.push(("url", string())),
        // The picture itself is in the content.
        "screenshot" => fields.extend([
            ("mimeType", one_of(&["image/png"])),
            ("width", count()),
            ("height", count()),
        ]),
        "resize" => fields.extend([("width", count()), ("height", count())]),
        "evaluate" => fields.extend([("resultJson", string()), ("truncated", boolean())]),
        "logs" => {
            let console = object(&[
                ("level", string()),
                ("message", string()),
                ("source?", string()),
                ("line?", json!({"type":"integer"})),
                ("timestamp", number()),
            ]);
            let network = object(&[
                ("url", string()),
                ("method?", string()),
                ("status?", json!({"type":"integer"})),
                ("type?", string()),
                ("startTime", number()),
                ("duration", number()),
                ("transferSize?", number()),
            ]);
            fields.extend([("console", list(console)), ("network", list(network))]);
        }
        "back" | "forward" | "reload" | "close_tab" => {}
        _ => return Value::Null,
    }
    let dialog = object(&[
        (
            "type",
            one_of(&["alert", "confirm", "prompt", "beforeunload"]),
        ),
        ("message", string()),
        ("defaultValue?", string()),
        ("action", one_of(&["accepted", "dismissed"])),
        ("promptText?", string()),
        ("timestamp", number()),
    ]);
    let context = object(&[
        ("agentId?", string()),
        ("cwd?", string()),
        ("workspaceId?", string()),
        ("browserId?", string()),
    ]);
    let error = object(&[
        ("code", string()),
        ("message", string()),
        ("retryable", boolean()),
        ("browserHosts?", list(host)),
    ]);
    let outcome = |ok: bool, name: &str, value: Value| {
        object(&[
            ("ok", json!({"type":"boolean","const":ok})),
            (name, value),
            ("dialogs?", list(dialog.clone())),
            ("context", context.clone()),
        ])
    };
    json!({
        "$schema":"https://json-schema.org/draft/2020-12/schema",
        "type":"object",
        "oneOf":[
            outcome(true, "result", object(&fields)),
            outcome(false, "error", error),
        ]
    })
}
