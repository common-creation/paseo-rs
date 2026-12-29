//! Agent Client Protocol (ACP) backend for Copilot, Antigravity, Generic ACP,
//! Mistral Vibe, and opt-in bundled ACP providers (fx, goose, hermes, hoplite).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use paseo_protocol::{
    AgentCapabilityFlags, AgentMode, AgentModelDefinition, AgentOptionControl,
    AgentPermissionResponse, AgentSelectOption, AgentSlashCommand, AgentStreamEvent,
    AgentTimelineItem, McpToolIdentity, NotificationLevel, PermissionRequestKind,
    ProviderSessionConfig, SlashCommandKind, ToolCallStatus,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::control::ClaudeInterruptReceipt;
use crate::error::ClaudeError;
use crate::prompt::ClaudePromptInput;
use crate::session::ClaudeProcessState;
use crate::translator::ObservedUsageWindow;

use super::common::{
    assistant_message, compaction_item, default_provider_capabilities, drain_into_buffer,
    extract_prompt_parts, json_to_map, map_tool_detail, mode_changed, new_id, parse_mcp_tool_name,
    permission_event, permission_is_allow, reasoning_item, timeline_event, todo_item,
    tool_call_item, turn_canceled, turn_completed, turn_failed, turn_started, with_mcp,
};
use super::manifest::{
    ANTIGRAVITY_MODES, AUTO_ACCEPT, COPILOT_AGENT_MODE_ID, COPILOT_ALLOW_ALL_MODE_ID,
    COPILOT_AUTOPILOT_MODE_ID, COPILOT_MODES, VIBE_MODES, acp_option_controls, auto_accept,
};
use super::session::{ProviderCatalogData, ProviderLaunchSpec, wrapped_command};
use super::stdio_rpc::{JsonRpcError, JsonRpcIncoming, JsonRpcProcess};
use super::stream::{assistant_chunk, merge_update};
use super::{antigravity, vibe};
use deferral::Outcome;

mod deferral;
mod elicitation;
pub(super) mod import;
mod probe;
mod thinking;
mod tool_detail;

pub use probe::probe_acp;

const INIT_TIMEOUT: Duration = Duration::from_secs(30);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a new Vibe session gets to name its commands, which are listed only once.
const INITIAL_COMMANDS_TIMEOUT: Duration = Duration::from_secs(1);
/// The silence that ends a replay which goes on after the answer.
const REPLAY_QUIET: Duration = Duration::from_millis(200);

const ANTIGRAVITY_BUILTIN_COMMANDS: &[&str] = &[
    "goal", "compact", "schedule", "browser", "plan", "grill-me", "teamwork", "learn", "boost",
];

/// Provider-specific ACP behavior flavor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AcpFlavor {
    #[default]
    Generic,
    Copilot,
    Antigravity,
    MistralVibe,
}

struct PendingAcpPermission {
    rpc_id: Value,
    asked: Asked,
    /// The turn it was asked in.
    turn_id: Option<String>,
}

struct AcpTurn {
    id: String,
    /// Whether it is being interrupted, so that nothing more is asked.
    cancelling: bool,
    /// Told when everything that came before the end of the turn was handled.
    handled: Option<oneshot::Sender<()>>,
    deferral: deferral::Deferral,
}

enum Asked {
    /// Which of these options to take.
    Tool(Vec<Value>),
    Form(elicitation::Form),
}

impl Asked {
    /// What the agent is told when the user does not answer any more.
    fn withdrawn(&self) -> Value {
        match self {
            Self::Tool(_) => json!({ "outcome": { "outcome": "cancelled" } }),
            Self::Form(_) => json!({ "action": "cancel" }),
        }
    }
}

struct AcpSharedState {
    process_state: ClaudeProcessState,
    session_id: Option<String>,
    current_mode_id: Option<String>,
    /// `None` until the agent names them.
    commands: Option<Vec<AgentSlashCommand>>,
    pending_permissions: HashMap<String, PendingAcpPermission>,
    turn: Option<AcpTurn>,
    config_options: Vec<Value>,
    thinking: Option<String>,
    /// Whether a replay may still go on, so that the conversation is not news before a prompt.
    replaying: bool,
    /// The whole reply of the turn.
    assistant_text: String,
    /// Names the current message of an agent that does not.
    message_id: Option<String>,
    tool_calls: HashMap<String, Value>,
    /// The calls with a row that still runs.
    open_tools: HashSet<String>,
    /// The compactions of the context that still go on.
    compactions: BTreeSet<String>,
    /// The MCP tools behind those calls. Later updates often leave out the name that told.
    mcp_calls: HashMap<String, McpToolIdentity>,
    mcp_servers: Vec<String>,
    auto_accept: bool,
}

/// Live ACP agent session.
pub struct AcpAgentSession {
    provider_id: String,
    flavor: AcpFlavor,
    rpc: Arc<JsonRpcProcess>,
    shared: Arc<Mutex<AcpSharedState>>,
    events_rx: mpsc::UnboundedReceiver<AgentStreamEvent>,
    events_tx: mpsc::UnboundedSender<AgentStreamEvent>,
    event_buf: VecDeque<AgentStreamEvent>,
    bg_task: Option<tokio::task::JoinHandle<()>>,
    turn_task: Option<tokio::task::JoinHandle<()>>,
    capabilities: AgentCapabilityFlags,
    /// Whether the agent can open its sessions again.
    resumable: bool,
    /// Whether an interrupt ended the session with its turn.
    retired: bool,
}

impl AcpAgentSession {
    pub async fn start(spec: ProviderLaunchSpec, flavor: AcpFlavor) -> Result<Self, String> {
        let executable = super::manifest::locate_executable(&spec.executable, &spec.env)?;
        let (executable, args) = wrapped_command(&spec.launch_wrap, executable, &spec.args);
        let (rpc, mut incoming_rx) =
            JsonRpcProcess::spawn(&spec.provider_id, &executable, &args, &spec.cwd, &spec.env)?;
        let rpc = Arc::new(rpc);

        let init_result = rpc
            .request("initialize", initialize_params(&rpc), INIT_TIMEOUT)
            .await
            .map_err(|e| {
                let stderr = rpc.stderr_tail();
                if stderr.is_empty() {
                    format!("ACP initialize failed for {}: {e}", spec.provider_id)
                } else {
                    format!(
                        "ACP initialize failed for {}: {e}\n{stderr}",
                        spec.provider_id
                    )
                }
            })?;

        let agent_caps = init_result
            .get("agentCapabilities")
            .cloned()
            .unwrap_or(Value::Null);
        let supports_load = agent_caps
            .get("loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let supports_resume = agent_caps["sessionCapabilities"]["resume"].is_object();

        let mut mcp_servers = build_acp_mcp_servers(&spec);
        if spec.provider_options.get("supportsMcpServers") == Some(&Value::Bool(false)) {
            mcp_servers.clear();
        }
        if agent_caps.pointer("/mcpCapabilities/http") == Some(&Value::Bool(false)) {
            mcp_servers.retain(|server| server["type"] != "http");
        }
        let mut session_params = json!({
            "cwd": spec.cwd.to_string_lossy(),
            "mcpServers": mcp_servers,
        });
        if flavor == AcpFlavor::Antigravity
            && let Some(sys_prompt) = spec.system_prompt.as_deref().filter(|s| !s.is_empty())
            && agent_caps
                .pointer("/_meta/antigravity/systemPrompt/append")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            session_params["_meta"] = json!({
                "antigravity": {
                    "systemPrompt": { "append": sys_prompt }
                }
            });
        }

        let open_result = if let Some(resume_id) = spec.resume_session_id.as_deref() {
            if !supports_load && !supports_resume {
                rpc.close().await;
                return Err(format!(
                    "Provider '{}' does not advertise ACP session/load support",
                    spec.provider_id
                ));
            }
            let method = if supports_load {
                "session/load"
            } else {
                "session/resume"
            };
            let mut params = session_params;
            params["sessionId"] = Value::String(resume_id.to_owned());
            match rpc.request_in_order(method, params, INIT_TIMEOUT).await {
                Ok(res) => {
                    let mut out = res;
                    if out.get("sessionId").is_none() {
                        out["sessionId"] = Value::String(resume_id.to_owned());
                    }
                    out
                }
                Err(e) => {
                    rpc.close().await;
                    return Err(request_error(flavor, method, e));
                }
            }
        } else {
            match rpc
                .request("session/new", session_params, INIT_TIMEOUT)
                .await
            {
                Ok(res) => res,
                Err(e) => {
                    rpc.close().await;
                    return Err(request_error(flavor, "session/new", e));
                }
            }
        };

        let session_id = open_result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| spec.resume_session_id.clone())
            .ok_or_else(|| "ACP session open did not return sessionId".to_owned())?;

        let config_options = open_result
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let initial_mode = open_result
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| current_mode(&config_options))
            .or_else(|| spec.mode_id.clone())
            .or_else(|| {
                if flavor == AcpFlavor::Antigravity {
                    Some("full-access".to_owned())
                } else {
                    None
                }
            });

        let modes = parse_acp_catalog(&spec.provider_id, flavor, &open_result).modes;
        let current_model = open_result["models"]["currentModelId"].as_str();
        let current_model = current_model
            .map(str::to_owned)
            .or_else(|| current_value(&config_options, &["model"]));

        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(AcpSharedState {
            process_state: ClaudeProcessState::Ready {
                session_id: Some(session_id.clone()),
            },
            session_id: Some(session_id.clone()),
            current_mode_id: initial_mode.clone(),
            commands: None,
            pending_permissions: HashMap::new(),
            turn: None,
            thinking: thinking::current(&config_options),
            config_options,
            replaying: spec.resume_session_id.is_some() && replays_late(flavor, &init_result),
            assistant_text: String::new(),
            message_id: None,
            tool_calls: HashMap::new(),
            open_tools: HashSet::new(),
            compactions: BTreeSet::new(),
            mcp_calls: HashMap::new(),
            mcp_servers: spec.mcp_servers.keys().cloned().collect(),
            // Vibe has a mode for it, and agents from before that may still have the option.
            auto_accept: flavor != AcpFlavor::MistralVibe && auto_accept(&spec.provider_options),
        }));

        let rpc_bg = rpc.clone();
        let shared_bg = shared.clone();
        let events_tx_bg = events_tx.clone();
        let provider_bg = spec.provider_id.clone();
        // Loading a session replays the conversation the timeline already has.
        let mut queued = VecDeque::new();
        if spec.resume_session_id.is_some() {
            let late = replays_late(flavor, &init_result);
            let replay = match take_replay(&rpc, &mut incoming_rx, late).await {
                Ok(replay) => replay,
                Err(error) => {
                    rpc.close().await;
                    return Err(error);
                }
            };
            queued.extend(replay.into_iter().filter(|message| !is_history(message)));
        }
        rpc.refuse(None);
        let bg_task = tokio::spawn(async move {
            loop {
                let msg = match queued.pop_front() {
                    Some(message) => message,
                    None => match incoming_rx.recv().await {
                        Some(message) => message,
                        None => break,
                    },
                };
                match msg {
                    JsonRpcIncoming::Notification { method, params } => {
                        if method == "session/update" {
                            handle_session_update(
                                &provider_bg,
                                flavor,
                                &params,
                                &shared_bg,
                                &events_tx_bg,
                            );
                        }
                    }
                    JsonRpcIncoming::ServerRequest { id, method, params } => {
                        if method == "session/request_permission" {
                            handle_permission_request(
                                &provider_bg,
                                flavor,
                                id,
                                params,
                                &rpc_bg,
                                &shared_bg,
                                &events_tx_bg,
                            )
                            .await;
                        } else if method == elicitation::METHOD {
                            let refusal = ask_form(
                                &provider_bg,
                                flavor,
                                &id,
                                &params,
                                &shared_bg,
                                &events_tx_bg,
                            );
                            if let Some(refusal) = refusal {
                                let _ = rpc_bg.respond(id, refusal).await;
                            }
                        } else {
                            let _ = rpc_bg
                                .respond_error(id, -32601, "Unsupported client request")
                                .await;
                        }
                    }
                    JsonRpcIncoming::Answered => {
                        let mut st = shared_bg.lock().unwrap_or_else(|e| e.into_inner());
                        deferral::answered(&mut st);
                        let handled = st.turn.as_mut().and_then(|turn| turn.handled.take());
                        if let Some(handled) = handled {
                            let _ = handled.send(());
                        }
                    }
                    JsonRpcIncoming::Exited { exit_code, stderr } => {
                        let mut st = shared_bg.lock().unwrap_or_else(|e| e.into_inner());
                        let mut message = format!("{provider_bg} process exited");
                        if !stderr.is_empty() {
                            message = format!("{message}: {stderr}");
                        }
                        deferral::failed(&st, message);
                        if !matches!(st.process_state, ClaudeProcessState::Closing) {
                            st.process_state = if exit_code.unwrap_or(0) == 0 && stderr.is_empty() {
                                ClaudeProcessState::Exited {
                                    code: exit_code.or(Some(0)),
                                    signal: None,
                                }
                            } else {
                                ClaudeProcessState::Exited {
                                    code: exit_code,
                                    signal: None,
                                }
                            };
                        }
                        break;
                    }
                }
            }
        });

        let mut session = Self {
            provider_id: spec.provider_id.clone(),
            flavor,
            rpc,
            shared,
            events_rx,
            events_tx,
            event_buf: VecDeque::new(),
            bg_task: Some(bg_task),
            turn_task: None,
            capabilities: default_provider_capabilities(),
            resumable: supports_load || supports_resume,
            retired: false,
        };

        if flavor == AcpFlavor::MistralVibe {
            // Nothing else knows what the modes of a running agent allow.
            let mode = initial_mode.clone();
            let _ = session
                .events_tx
                .send(mode_changed(&spec.provider_id, mode, modes));

            let deadline = tokio::time::Instant::now() + INITIAL_COMMANDS_TIMEOUT;
            while !session.names_commands()
                && matches!(session.process_state(), ClaudeProcessState::Ready { .. })
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        // Apply initial model / mode / thinking selection when specified.
        let selected = session.select(&spec, current_model).await;
        if let Err(error) = selected {
            let level = matches!(
                &error,
                ClaudeError::Unsupported {
                    feature: "set_thinking",
                    ..
                }
            );
            if level || flavor == AcpFlavor::MistralVibe {
                let _ = session.close().await;
                return Err(error.to_string());
            }
        }

        Ok(session)
    }

    /// Fails when a choice was refused, except for an old thinking level that the model does not
    /// have. That one gives way to the level of the agent.
    async fn select(
        &mut self,
        spec: &ProviderLaunchSpec,
        current_model: Option<String>,
    ) -> Result<(), ClaudeError> {
        let mode = match spec.mode_id.as_deref() {
            Some(mode_id) => self.set_mode(mode_id).await,
            None => Ok(()),
        };
        let model = self.set_model(spec.model.as_deref()).await;
        let thinking = spec.thinking_option_id.as_deref();
        // Only another model or an older session explains a level that is not on offer.
        let switched = spec.model.is_some() && spec.model != current_model;
        let explained = switched || spec.resume_session_id.is_some();
        let (offered, is_set) = {
            let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let offered = thinking::is_offered(&state.config_options, thinking);
            (offered, state.thinking.as_deref() == thinking)
        };
        if !is_set && (offered || !explained) {
            self.set_thinking(thinking).await?;
        }
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let known = state.thinking.is_some() || names_all_settings(self.flavor);
        if thinking.is_some() && known && state.thinking.as_deref() != thinking {
            self.report_config(None, state.thinking.clone());
        }
        drop(state);
        mode.and(model)
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn process_state(&self) -> ClaudeProcessState {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .process_state
            .clone()
    }

    pub fn session_id(&self) -> Option<String> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_id
            .clone()
    }

    pub fn capabilities(&self) -> AgentCapabilityFlags {
        self.capabilities.clone()
    }

    pub fn received_event_count(&mut self) -> usize {
        drain_into_buffer(&mut self.events_rx, &mut self.event_buf);
        self.event_buf.len()
    }

    pub fn try_next_event(&mut self) -> Option<AgentStreamEvent> {
        drain_into_buffer(&mut self.events_rx, &mut self.event_buf);
        self.event_buf.pop_front()
    }

    pub async fn next_event(&mut self) -> Option<AgentStreamEvent> {
        if self.retired {
            return self.try_next_event();
        }
        if let Some(ev) = self.event_buf.pop_front() {
            return Some(ev);
        }
        self.events_rx.recv().await
    }

    pub async fn send_prompt(&mut self, input: ClaudePromptInput) -> Result<String, ClaudeError> {
        let session_id = self.session_id().ok_or_else(|| ClaudeError::InvalidState {
            expected: "active ACP session",
            actual: "missing session_id".to_owned(),
        })?;
        let turn_id = new_id();
        let content = prompt_content(&input);
        let (handled_tx, handled_rx) = oneshot::channel();
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.process_state = ClaudeProcessState::InTurn {
                session_id: Some(session_id.clone()),
            };
            st.assistant_text.clear();
            st.message_id = None;
            st.replaying = false;
            st.turn = Some(AcpTurn {
                id: turn_id.clone(),
                cancelling: false,
                handled: Some(handled_tx),
                deferral: deferral::Deferral::default(),
            });
        }
        let _ = self
            .events_tx
            .send(turn_started(&self.provider_id, Some(turn_id.clone())));

        let rpc = self.rpc.clone();
        let shared = self.shared.clone();
        let tx = self.events_tx.clone();
        let provider = self.provider_id.clone();
        let flavor = self.flavor;
        let turn_id_bg = turn_id.clone();
        self.turn_task = Some(tokio::spawn(async move {
            let result = rpc
                .request_unbounded_in_order(
                    "session/prompt",
                    json!({
                        "sessionId": &session_id,
                        "prompt": content,
                    }),
                )
                .await;
            // Without a code the connection failed, and nothing marks the end.
            if !matches!(&result, Err(error) if error.code.is_none()) {
                let _ = handled_rx.await;
            }

            let failure = || {
                let st = shared.lock().unwrap_or_else(|e| e.into_inner());
                executor_failure(flavor, &st.assistant_text).map(|message| Outcome::Failed {
                    message,
                    code: Some("executor_error".to_owned()),
                })
            };
            let outcome = match result {
                Ok(res) => match res["stopReason"].as_str().unwrap_or("end_turn") {
                    "cancelled" => Outcome::Canceled,
                    "end_turn" => {
                        let mut failed = failure();
                        let mut outcome = Outcome::Completed;
                        let waits = if failed.is_none() {
                            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                            deferral::begin(&mut st, flavor)
                        } else {
                            None
                        };
                        if let Some(signals) = waits {
                            let notice = |message: String| {
                                let level = NotificationLevel::Error;
                                let message = format!("Follow-up prompt failed\n{message}");
                                let item = AgentTimelineItem::Notification { level, message };
                                let _ = tx.send(timeline_event(&provider, item));
                            };
                            let wait =
                                deferral::wait(signals, &rpc, &shared, flavor, &session_id, notice);
                            outcome = wait.await;
                            if matches!(outcome, Outcome::Completed) {
                                failed = failure();
                            }
                        }
                        failed.unwrap_or(outcome)
                    }
                    _ => Outcome::Completed,
                },
                Err(err) => Outcome::Failed {
                    code: err.code.map(|c| c.to_string()),
                    message: error_text(flavor, err),
                },
            };

            {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(st.process_state, ClaudeProcessState::InTurn { .. }) {
                    st.process_state = ClaudeProcessState::Ready {
                        session_id: st.session_id.clone(),
                    };
                }
                st.turn.take_if(|turn| turn.id == turn_id_bg);
                for item in end_tools(&mut st, flavor, &outcome) {
                    let _ = tx.send(timeline_event(&provider, item));
                }
            }
            withdraw_permissions(&provider, &rpc, &shared, &tx, Some(&turn_id_bg)).await;

            let turn = Some(turn_id_bg);
            let _ = tx.send(match outcome {
                Outcome::Completed => turn_completed(&provider, turn),
                Outcome::Canceled => turn_canceled(&provider, turn, "interrupted"),
                Outcome::Failed { message, code } => turn_failed(&provider, turn, message, code),
            });
        }));

        Ok(turn_id)
    }

    /// Whether the agent can take a prompt into a turn, which it does only while the turn waits
    /// for its tools.
    pub fn can_steer(&self) -> bool {
        self.flavor == AcpFlavor::Antigravity
    }

    pub async fn steer(&mut self, input: ClaudePromptInput) -> Result<String, ClaudeError> {
        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if deferral::steer(&mut st, prompt_content(&input)) {
            return Ok(new_id());
        }
        Err(ClaudeError::CannotSteer {
            reason: format!(
                "Provider '{}' can only steer while it waits for background tools",
                self.provider_id
            ),
        })
    }

    /// Ends the session together with a turn that waits. ACP does not tell when an agent stopped
    /// what goes on after its answer.
    async fn retire(&mut self, session_id: &str) {
        for task in [self.turn_task.take(), self.bg_task.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
        let cancel = json!({ "sessionId": session_id });
        let cancel = self.rpc.notify("session/cancel", cancel);
        let _ = tokio::time::timeout(CANCEL_TIMEOUT, cancel).await;
        self.withdraw_permissions(None).await;
        self.rpc.close().await;

        let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        st.process_state = ClaudeProcessState::Exited {
            code: Some(0),
            signal: None,
        };
        let turn = st.turn.take().map(|turn| turn.id);
        for item in end_tools(&mut st, self.flavor, &Outcome::Canceled) {
            let _ = self.events_tx.send(timeline_event(&self.provider_id, item));
        }
        let ended = turn_canceled(&self.provider_id, turn, "interrupted");
        let _ = self.events_tx.send(ended);
        drop(st);
        self.retired = true;
    }

    pub async fn interrupt(&mut self) -> Result<ClaudeInterruptReceipt, ClaudeError> {
        let Some(session_id) = self.session_id() else {
            return Ok(ClaudeInterruptReceipt::default());
        };
        let waits = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let waits = deferral::is_waiting(&st);
            if waits && let Some(turn) = &mut st.turn {
                turn.cancelling = true;
            }
            waits
        };
        if waits {
            Box::pin(self.retire(&session_id)).await;
            return Ok(ClaudeInterruptReceipt::default());
        }
        let turn_id = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.turn.as_mut().map(|turn| {
                turn.cancelling = true;
                turn.id.clone()
            })
        };
        let _ = self
            .rpc
            .notify("session/cancel", json!({ "sessionId": session_id }))
            .await;
        if let Some(turn_id) = &turn_id {
            self.withdraw_permissions(Some(turn_id)).await;
        }
        Ok(ClaudeInterruptReceipt::default())
    }

    async fn withdraw_permissions(&self, turn_id: Option<&str>) {
        let tx = &self.events_tx;
        withdraw_permissions(&self.provider_id, &self.rpc, &self.shared, tx, turn_id).await;
    }

    pub async fn respond_permission(
        &mut self,
        request_id: &str,
        response: AgentPermissionResponse,
    ) -> Result<(), ClaudeError> {
        let pending = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_permissions
            .remove(request_id)
            .ok_or_else(|| ClaudeError::UnknownPermission {
                id: request_id.to_owned(),
            })?;
        deferral::changed(&self.shared.lock().unwrap_or_else(|e| e.into_inner()));
        let answer = match &pending.asked {
            Asked::Form(form) => form.answer(&response),
            Asked::Tool(options) => {
                match select_permission_option(options, permission_is_allow(&response)) {
                    Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
                    None => pending.asked.withdrawn(),
                }
            }
        };
        self.rpc
            .respond(pending.rpc_id, answer)
            .await
            .map_err(|e| ClaudeError::Unsupported {
                feature: "respond_permission",
                reason: e.message,
            })
    }

    pub async fn set_mode(&mut self, mode_id: &str) -> Result<(), ClaudeError> {
        let session_id = self.session_id().ok_or_else(|| ClaudeError::InvalidState {
            expected: "active ACP session",
            actual: "missing session_id".to_owned(),
        })?;
        if self.flavor == AcpFlavor::Antigravity && mode_id == "full-access" {
            self.shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_mode_id = Some(mode_id.to_owned());
            let _ = self.events_tx.send(mode_changed(
                &self.provider_id,
                Some(mode_id.to_owned()),
                Vec::new(),
            ));
            return Ok(());
        }
        if self.flavor == AcpFlavor::Copilot {
            let current = self
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .current_mode_id
                .clone();
            if mode_id == COPILOT_ALLOW_ALL_MODE_ID || mode_id == COPILOT_AUTOPILOT_MODE_ID {
                let _ = self
                    .rpc
                    .request(
                        "session/set_mode",
                        json!({ "sessionId": session_id, "modeId": COPILOT_AGENT_MODE_ID }),
                        CONTROL_TIMEOUT,
                    )
                    .await;
                let _ = self
                    .rpc
                    .request(
                        "session/set_config_option",
                        json!({ "sessionId": session_id, "configId": "allow_all", "value": "on" }),
                        CONTROL_TIMEOUT,
                    )
                    .await;
                self.shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .current_mode_id = Some(COPILOT_ALLOW_ALL_MODE_ID.to_owned());
                let _ = self.events_tx.send(mode_changed(
                    &self.provider_id,
                    Some(COPILOT_ALLOW_ALL_MODE_ID.to_owned()),
                    Vec::new(),
                ));
                return Ok(());
            } else if current.as_deref() == Some(COPILOT_ALLOW_ALL_MODE_ID) {
                let _ = self
                    .rpc
                    .request(
                        "session/set_config_option",
                        json!({ "sessionId": session_id, "configId": "allow_all", "value": "off" }),
                        CONTROL_TIMEOUT,
                    )
                    .await;
            }
        }
        let config_id = match self.flavor {
            AcpFlavor::MistralVibe => self.config_id(&["mode"]),
            _ => None,
        };
        if let Some(config_id) = config_id {
            self.set_config_option(&session_id, &config_id, mode_id, "set_mode")
                .await?;
        } else {
            self.rpc
                .request(
                    "session/set_mode",
                    json!({ "sessionId": session_id, "modeId": mode_id }),
                    CONTROL_TIMEOUT,
                )
                .await
                .map_err(|e| ClaudeError::Unsupported {
                    feature: "set_mode",
                    reason: error_text(self.flavor, e),
                })?;
        }
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_mode_id = Some(mode_id.to_owned());
        let _ = self.events_tx.send(mode_changed(
            &self.provider_id,
            Some(mode_id.to_owned()),
            Vec::new(),
        ));
        Ok(())
    }

    pub fn apply_options(&mut self, patch: &BTreeMap<String, Value>) {
        if self.flavor != AcpFlavor::MistralVibe && patch.contains_key(AUTO_ACCEPT) {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.auto_accept = auto_accept(patch);
        }
    }

    pub async fn set_model(&mut self, model: Option<&str>) -> Result<(), ClaudeError> {
        let Some(model) = model.filter(|m| !m.is_empty()) else {
            return Ok(());
        };
        let session_id = self.session_id().ok_or_else(|| ClaudeError::InvalidState {
            expected: "active ACP session",
            actual: "missing session_id".to_owned(),
        })?;
        // Prefer session/set_config_option when a model config option exists.
        if let Some(config_id) = self.config_id(&["model"]) {
            self.set_config_option(&session_id, &config_id, model, "set_model")
                .await?;
        } else {
            self.rpc
                .request(
                    "session/set_model",
                    json!({
                        "sessionId": session_id,
                        "modelId": model,
                    }),
                    CONTROL_TIMEOUT,
                )
                .await
                .map_err(|e| ClaudeError::Unsupported {
                    feature: "set_model",
                    reason: error_text(self.flavor, e),
                })?;
        }
        Ok(())
    }

    pub async fn set_thinking(&mut self, thinking: Option<&str>) -> Result<(), ClaudeError> {
        let Some(thinking) = thinking.filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let session_id = self.session_id().ok_or_else(|| ClaudeError::InvalidState {
            expected: "active ACP session",
            actual: "missing session_id".to_owned(),
        })?;
        let config_id = {
            let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let option = thinking::option_of_session(&state.config_options, Some(thinking));
            option.and_then(|option| option["id"].as_str().map(str::to_owned))
        };
        if let Some(config_id) = config_id {
            self.set_config_option(&session_id, &config_id, thinking, "set_thinking")
                .await?;
        }
        Ok(())
    }

    /// The options that the composer can change.
    pub(super) fn option_controls(&self) -> Vec<AgentOptionControl> {
        option_controls(self.flavor)
    }

    /// Tells the daemon, which keeps the settings, what the agent changed by itself.
    fn report_config(&self, model: Option<String>, thinking: Option<String>) {
        let event = config_changed(&self.provider_id, self.flavor, model, thinking);
        let _ = self.events_tx.send(event);
    }

    fn config_id(&self, categories: &[&str]) -> Option<String> {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let option = config_option(&state.config_options, categories)?;
        option["id"].as_str().map(str::to_owned)
    }

    async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
        feature: &'static str,
    ) -> Result<(), ClaudeError> {
        let params = json!({"sessionId": session_id, "configId": config_id, "value": value});
        let answer = self
            .rpc
            .request("session/set_config_option", params, CONTROL_TIMEOUT)
            .await
            .map_err(|e| ClaudeError::Unsupported {
                feature,
                reason: error_text(self.flavor, e),
            })?;
        // One option can change what the others offer.
        if let Some(options) = answer["configOptions"].as_array() {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.config_options.clone_from(options);
            let level = if feature == "set_thinking" {
                let set = options.iter().find(|option| option["id"] == config_id);
                let set = set.and_then(|option| option["currentValue"].as_str());
                Some(set.unwrap_or(value).to_owned())
            } else {
                thinking::current(options)
            };
            let clears = feature == "set_model" || names_all_settings(self.flavor);
            if level != state.thinking && (level.is_some() || clears) {
                state.thinking.clone_from(&level);
                self.report_config(None, level);
            }
        }
        Ok(())
    }

    fn names_commands(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.commands.is_some()
    }

    pub fn list_commands(&self) -> Vec<AgentSlashCommand> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commands
            .clone()
            .unwrap_or_default()
    }

    pub fn can_stop_runtime(&self) -> bool {
        let st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        self.resumable
            && !matches!(st.process_state, ClaudeProcessState::InTurn { .. })
            && st.pending_permissions.is_empty()
    }

    pub async fn close(&mut self) -> Result<(), ClaudeError> {
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.process_state = ClaudeProcessState::Closing;
        }
        if let Some(task) = self.turn_task.take() {
            task.abort();
        }
        self.withdraw_permissions(None).await;
        self.rpc.close().await;
        if let Some(task) = self.bg_task.take() {
            task.abort();
        }
        Ok(())
    }

    pub fn take_usage_observations(
        &mut self,
    ) -> Option<mpsc::UnboundedReceiver<ObservedUsageWindow>> {
        None
    }
}

/// Discover models and modes from an ACP provider binary.
pub async fn discover_acp_catalog(
    provider_id: &str,
    command: &[String],
    env: &BTreeMap<String, String>,
    flavor: AcpFlavor,
    cwd: Option<&std::path::Path>,
) -> Result<ProviderCatalogData, String> {
    let program = command
        .first()
        .ok_or_else(|| format!("Provider '{provider_id}' has empty command"))?;
    let args = command.get(1..).unwrap_or(&[]);
    let executable = super::manifest::locate_executable(&PathBuf::from(program), env)?;
    let probe_dir = cwd
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);

    let (rpc, mut incoming_rx) =
        JsonRpcProcess::spawn(provider_id, &executable, args, &probe_dir, env)?;
    let drain = tokio::spawn(async move { while incoming_rx.recv().await.is_some() {} });

    let result = async {
        rpc.request("initialize", initialize_params(&rpc), CATALOG_TIMEOUT)
            .await
            .map_err(|e| error_text(flavor, e))?;

        let session = rpc
            .request(
                "session/new",
                json!({
                    "cwd": probe_dir.to_string_lossy(),
                    "mcpServers": [],
                }),
                CATALOG_TIMEOUT,
            )
            .await
            .map_err(|e| error_text(flavor, e))?;

        let mut catalog = parse_acp_catalog(provider_id, flavor, &session);
        if flavor == AcpFlavor::Antigravity {
            read_own_levels(&rpc, &session, &mut catalog.models).await?;
        }
        Ok::<_, String>(catalog)
    }
    .await;

    rpc.close().await;
    drain.abort();

    result
}

/// Reads the thinking levels of every model, which Antigravity names only for the selected one.
async fn read_own_levels(
    rpc: &JsonRpcProcess,
    session: &Value,
    models: &mut [AgentModelDefinition],
) -> Result<(), String> {
    let Some(mut options) = session["configOptions"].as_array().cloned() else {
        return Ok(());
    };
    let Some(config_id) =
        config_option(&options, &["model"]).and_then(|option| option["id"].as_str())
    else {
        return Ok(());
    };
    let config_id = config_id.to_owned();
    for model in models {
        if current_value(&options, &["model"]).as_deref() != Some(&model.id) {
            let params = json!({
                "sessionId": session["sessionId"], "configId": config_id, "value": model.id,
            });
            let answer = rpc.request("session/set_config_option", params, CATALOG_TIMEOUT);
            let mut answer = answer.await.map_err(|error| error.message)?;
            if let Value::Array(changed) = answer["configOptions"].take() {
                options = changed;
            }
        }
        let own = thinking::of_session(&options);
        model.thinking_options = own.options;
        model.default_thinking_option_id = own.default;
    }
    Ok(())
}

fn parse_acp_catalog(provider_id: &str, flavor: AcpFlavor, session: &Value) -> ProviderCatalogData {
    let config_options = session
        .get("configOptions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let session_thinking = thinking::of_session(&config_options);

    let mut models = Vec::new();
    if let Some(available) = session
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
    {
        let current = session
            .pointer("/models/currentModelId")
            .and_then(Value::as_str);
        for m in available {
            let Some(id) = m
                .get("modelId")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let label = m
                .get("name")
                .or_else(|| m.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            models.push(AgentModelDefinition {
                provider: provider_id.to_owned(),
                id: id.to_owned(),
                aliases: None,
                is_selectable: None,
                label: label.to_owned(),
                description: m
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                is_default: (current == Some(id)).then_some(true),
                metadata: json_to_map(m["_meta"].clone()),
                context_window_max_tokens: None,
                thinking_options: None,
                default_thinking_option_id: None,
                legacy: None,
            });
        }
    } else if let Some(model_opt) = config_options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("model"))
    {
        let current = model_opt.get("currentValue").and_then(Value::as_str);
        for opt in parse_select_options(model_opt.get("options")) {
            let is_default = (current == Some(opt.id.as_str())).then_some(true);
            models.push(AgentModelDefinition {
                provider: provider_id.to_owned(),
                id: opt.id,
                aliases: None,
                is_selectable: None,
                label: opt.label,
                description: opt.description,
                is_default,
                metadata: opt.metadata,
                context_window_max_tokens: None,
                thinking_options: None,
                default_thinking_option_id: None,
                legacy: None,
            });
        }
    }

    for model in &mut models {
        let is_current = model.is_default == Some(true);
        let own = thinking::of_model(model.metadata.as_ref(), is_current, &session_thinking);
        model.thinking_options = own.options;
        model.default_thinking_option_id = own.default;
    }

    let mut modes = Vec::new();
    if let Some(available) = session
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)
    {
        for m in available {
            let Some(id) = m.get("id").and_then(Value::as_str) else {
                continue;
            };
            if flavor == AcpFlavor::Copilot
                && (id == COPILOT_AUTOPILOT_MODE_ID || id == COPILOT_ALLOW_ALL_MODE_ID)
            {
                continue;
            }
            let label = m.get("name").and_then(Value::as_str).unwrap_or(id);
            let description = m
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned);
            modes.push(decorate_mode(flavor, id, label, description));
        }
    } else if let Some(mode_opt) = config_options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("mode"))
    {
        for opt in parse_select_options(mode_opt.get("options")) {
            if flavor == AcpFlavor::Copilot
                && (opt.id == COPILOT_AUTOPILOT_MODE_ID || opt.id == COPILOT_ALLOW_ALL_MODE_ID)
            {
                continue;
            }
            modes.push(decorate_mode(flavor, &opt.id, &opt.label, opt.description));
        }
    }

    let mut default_mode_id = session
        .pointer("/modes/currentModeId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| current_mode(&config_options));

    match flavor {
        AcpFlavor::Copilot => {
            if modes.is_empty() {
                modes = COPILOT_MODES.iter().map(|m| m.to_agent_mode()).collect();
            } else {
                modes.push(AgentMode {
                    id: COPILOT_ALLOW_ALL_MODE_ID.to_owned(),
                    label: "Allow All".to_owned(),
                    description: Some(
                        "Automatically approves all Copilot tool, path, and URL requests."
                            .to_owned(),
                    ),
                    icon: Some("ShieldOff".to_owned()),
                    color_tier: Some("dangerous".to_owned()),
                    is_unattended: Some(true),
                });
            }
            if default_mode_id.is_none() {
                default_mode_id = Some(COPILOT_AGENT_MODE_ID.to_owned());
            }
        }
        AcpFlavor::Antigravity => {
            if modes.is_empty() {
                modes = ANTIGRAVITY_MODES
                    .iter()
                    .map(|m| m.to_agent_mode())
                    .collect();
            } else if !modes.iter().any(|m| m.id == "full-access") {
                modes.push(AgentMode {
                    id: "full-access".to_owned(),
                    label: "Full access".to_owned(),
                    description: Some("Approve tool requests without asking.".to_owned()),
                    icon: Some("ShieldOff".to_owned()),
                    color_tier: Some("dangerous".to_owned()),
                    is_unattended: Some(true),
                });
            }
            default_mode_id = Some("full-access".to_owned());
        }
        AcpFlavor::MistralVibe | AcpFlavor::Generic => {}
    }

    ProviderCatalogData {
        models,
        modes,
        default_mode_id,
        error: None,
    }
}

fn config_option<'a>(options: &'a [Value], categories: &[&str]) -> Option<&'a Value> {
    options.iter().find(|option| {
        let category = option["category"].as_str();
        category.is_some_and(|category| categories.contains(&category))
    })
}

fn current_value(options: &[Value], categories: &[&str]) -> Option<String> {
    let option = config_option(options, categories)?;
    option["currentValue"].as_str().map(str::to_owned)
}

fn current_mode(options: &[Value]) -> Option<String> {
    current_value(options, &["mode"])
}

/// Whether a thinking level that is missing from the options is gone. Upstream reads it like that
/// for the agents that it runs as plugins.
fn names_all_settings(flavor: AcpFlavor) -> bool {
    matches!(flavor, AcpFlavor::Antigravity | AcpFlavor::MistralVibe)
}

fn option_controls(flavor: AcpFlavor) -> Vec<AgentOptionControl> {
    match flavor {
        AcpFlavor::MistralVibe => Vec::new(),
        _ => acp_option_controls(),
    }
}

fn config_changed(
    provider: &str,
    flavor: AcpFlavor,
    model: Option<String>,
    thinking: Option<String>,
) -> AgentStreamEvent {
    AgentStreamEvent::SessionConfigChanged {
        provider: provider.to_owned(),
        config: Box::new(ProviderSessionConfig {
            model,
            thinking_option_id: thinking,
            controls: option_controls(flavor),
            ..ProviderSessionConfig::default()
        }),
    }
}

fn decorate_mode(
    flavor: AcpFlavor,
    id: &str,
    label: &str,
    description: Option<String>,
) -> AgentMode {
    if flavor == AcpFlavor::MistralVibe {
        let look = VIBE_MODES.iter().find(|(known, _, _)| *known == id);
        return AgentMode {
            id: id.to_owned(),
            label: label.to_owned(),
            description,
            icon: look.map(|(_, icon, _)| (*icon).to_owned()),
            color_tier: look.map(|(_, _, tier)| (*tier).to_owned()),
            is_unattended: (id == "auto-approve").then_some(true),
        };
    }
    let manifest = match flavor {
        AcpFlavor::Copilot => COPILOT_MODES.iter().find(|m| m.id == id),
        AcpFlavor::Antigravity => ANTIGRAVITY_MODES.iter().find(|m| m.id == id),
        AcpFlavor::MistralVibe | AcpFlavor::Generic => None,
    };
    AgentMode {
        id: id.to_owned(),
        label: label.to_owned(),
        description: description.or_else(|| manifest.map(|m| m.description.to_owned())),
        icon: manifest.map(|m| m.icon.to_owned()),
        color_tier: manifest.map(|m| m.color_tier.to_owned()),
        is_unattended: manifest.and_then(|m| m.is_unattended.then_some(true)),
    }
}

fn parse_select_options(value: Option<&Value>) -> Vec<AgentSelectOption> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        if let Some(group) = item.get("options").and_then(Value::as_array) {
            for sub in group {
                if let Some(id) = sub.get("value").and_then(Value::as_str) {
                    out.push(AgentSelectOption {
                        id: id.to_owned(),
                        label: sub
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_owned(),
                        description: sub
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        is_default: None,
                        metadata: json_to_map(sub["_meta"].clone()),
                    });
                }
            }
        } else if let Some(id) = item.get("value").and_then(Value::as_str) {
            out.push(AgentSelectOption {
                id: id.to_owned(),
                label: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_owned(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                is_default: None,
                metadata: json_to_map(item["_meta"].clone()),
            });
        }
    }
    out
}

/// Upstream `normalizeMcpServers`: ACP lists maps as `{name, value}` pairs, and a stdio server
/// has no `type`.
fn build_acp_mcp_servers(spec: &ProviderLaunchSpec) -> Vec<Value> {
    let pairs = |map: &Value| -> Vec<Value> {
        map.as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect()
    };
    spec.mcp_servers
        .iter()
        .map(|(name, config)| {
            if config["type"] == "stdio" {
                return json!({
                    "name": name,
                    "command": config["command"],
                    "args": config.get("args").cloned().unwrap_or_else(|| json!([])),
                    "env": pairs(&config["env"]),
                });
            }
            json!({
                "type": config["type"],
                "name": name,
                "url": config["url"],
                "headers": pairs(&config["headers"]),
            })
        })
        .collect()
}

/// Nobody can answer a form before a turn, so that the agent is refused until
/// [`JsonRpcProcess::refuse`] ends it.
fn initialize_params(rpc: &JsonRpcProcess) -> Value {
    rpc.refuse(Some((elicitation::METHOD, json!({ "action": "decline" }))));
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "elicitation": { "form": {} },
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": {
            "name": "paseo",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

fn prompt_content(input: &ClaudePromptInput) -> Vec<Value> {
    let (text, images) = extract_prompt_parts(input);
    let text = (!text.is_empty()).then(|| json!({ "type": "text", "text": text }));
    let images = images.into_iter().map(|(mime_type, data)| {
        json!({
            "type": "image",
            "mimeType": mime_type,
            "data": data,
        })
    });
    text.into_iter().chain(images).collect()
}

fn error_text(flavor: AcpFlavor, error: JsonRpcError) -> String {
    match vibe::sign_in_message(&error) {
        Some(message) if flavor == AcpFlavor::MistralVibe => message.to_owned(),
        _ => error.message,
    }
}

/// Why a session did not open.
fn request_error(flavor: AcpFlavor, method: &str, error: JsonRpcError) -> String {
    match vibe::sign_in_message(&error) {
        Some(message) if flavor == AcpFlavor::MistralVibe => message.to_owned(),
        _ => format!("ACP {method} failed: {error}"),
    }
}

/// Adds an update, which carries only the fields that changed, to the call so far.
fn merge_tool_call(flavor: AcpFlavor, call: &mut Value, update: &Value) {
    if flavor != AcpFlavor::MistralVibe {
        merge_update(call, update);
        return;
    }
    let previous = call["content"].take();
    merge_update(call, update);
    vibe::join_shell_output(call, previous, update);
}

fn tool_item(
    flavor: AcpFlavor,
    update: &Value,
    mcp: Option<McpToolIdentity>,
) -> Option<AgentTimelineItem> {
    let call_id = update["toolCallId"].as_str().unwrap_or("tool");
    if flavor == AcpFlavor::Antigravity && is_relayed_subagent_tool_call(call_id) {
        return None;
    }
    if flavor == AcpFlavor::Antigravity
        && let Some(list) = antigravity::todo_list(update)
    {
        return list;
    }
    let named = [&update["name"], &update["title"], &update["kind"]];
    // The others name a row by its title.
    let named = &named[usize::from(flavor != AcpFlavor::Antigravity)..];
    let name = named.iter().find_map(|name| name.as_str());
    let mut name = name.unwrap_or("tool").to_owned();
    if let Some(McpToolIdentity { server, tool }) = &mcp
        && flavor == AcpFlavor::Antigravity
    {
        name = format!("{server}.{tool}");
    }
    let status = match update["status"].as_str() {
        Some("completed") => ToolCallStatus::Completed,
        Some("failed") => ToolCallStatus::Failed,
        Some("canceled" | "cancelled") => ToolCallStatus::Canceled,
        _ => ToolCallStatus::Running,
    };
    let input = update.get("rawInput").cloned().unwrap_or_else(|| json!({}));
    let output = update.get("rawOutput").and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    });
    let detail = match flavor {
        AcpFlavor::MistralVibe => tool_detail::standard_detail(update),
        AcpFlavor::Antigravity => {
            antigravity::tool_detail(update).unwrap_or_else(|| tool_detail::standard_detail(update))
        }
        _ => map_tool_detail(&name, &input, output.as_deref()),
    };
    let error = output.filter(|_| status == ToolCallStatus::Failed);
    let mut item = tool_call_item(call_id.to_owned(), name, status, detail, error);
    if let AgentTimelineItem::ToolCall { error, .. } = &mut item
        && status == ToolCallStatus::Failed
        && matches!(flavor, AcpFlavor::Antigravity | AcpFlavor::MistralVibe)
    {
        let output = update["rawOutput"].clone();
        *error = Some(output)
            .filter(|output| !output.is_null())
            .unwrap_or_else(|| json!({"message": "Tool failed"}));
    }
    Some(with_mcp(item, mcp))
}

/// The MCP tool behind a call, from the name the agent gives in `update` or, for Copilot, from
/// the title of `call`.
fn mcp_tool(
    flavor: AcpFlavor,
    update: &Value,
    call: &Value,
    servers: &[String],
) -> Option<McpToolIdentity> {
    let name = [&update["name"], &update["_meta"]["tool_name"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|name| !name.is_empty());
    if let Some(found) = name.and_then(|name| parse_mcp_tool_name(name, servers)) {
        return Some(found);
    }
    if flavor == AcpFlavor::Antigravity {
        // A replay can name Paseo's own server when it is not configured.
        let own = name.and_then(|name| parse_mcp_tool_name(name, &["paseo".to_owned()]));
        return own.or_else(|| antigravity::wrapped_mcp(call).map(|(tool, _)| tool));
    }
    // Upstream `transformCopilotToolSnapshot`: `<server>-<tool>`.
    if flavor != AcpFlavor::Copilot || call["kind"] != "other" {
        return None;
    }
    let title = call["title"].as_str()?;
    let mut matches = servers.iter().filter_map(|server| {
        let tool = title.strip_prefix(server.as_str())?.strip_prefix('-')?;
        (!tool.is_empty()).then(|| McpToolIdentity {
            server: server.clone(),
            tool: tool.to_owned(),
        })
    });
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn plan_item(update: &Value) -> AgentTimelineItem {
    let items = update["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let status = entry["status"].as_str().unwrap_or("pending");
            let text = entry["content"].as_str().unwrap_or("").to_owned();
            todo_item(text, status, None)
        })
        .collect();
    AgentTimelineItem::Todo { items }
}

/// Whether an update belongs to the conversation that `session/load` replays.
fn is_history(message: &JsonRpcIncoming) -> bool {
    matches!(
        message,
        JsonRpcIncoming::Notification { method, params }
            if method == "session/update" && is_conversation_update(params)
    )
}

/// Whether an agent with this answer to `initialize` replays a session after it answered.
fn replays_late(flavor: AcpFlavor, initialized: &Value) -> bool {
    flavor == AcpFlavor::Antigravity
        && !antigravity::replay_ends_at_answer(&initialized["agentInfo"])
}

/// What came while the agent loaded a session. Later updates are news. `late` tells that the
/// replay goes on after the answer, until the agent is silent for a while.
async fn take_replay(
    rpc: &JsonRpcProcess,
    incoming: &mut mpsc::UnboundedReceiver<JsonRpcIncoming>,
    late: bool,
) -> Result<Vec<JsonRpcIncoming>, String> {
    let mut taken = Vec::new();
    while let Ok(message) = incoming.try_recv() {
        if matches!(message, JsonRpcIncoming::Answered) {
            break;
        }
        taken.push(message);
    }
    let mut end = tokio::time::Instant::now() + REPLAY_QUIET;
    if !late {
        return Ok(taken);
    }
    loop {
        let message = match tokio::time::timeout_at(end, incoming.recv()).await {
            Ok(Some(message)) => message,
            Ok(None) => break,
            // A long message arrives in parts.
            Err(_) => match rpc.part_read().map(|read| read + REPLAY_QUIET) {
                Some(later) if later > end => {
                    end = later;
                    continue;
                }
                _ => break,
            },
        };
        if is_history(&message) {
            end = tokio::time::Instant::now() + REPLAY_QUIET;
        }
        if let JsonRpcIncoming::Exited { stderr, .. } = &message {
            let error = format!("ACP process exited while it loaded the session: {stderr}");
            return Err(error.trim_end_matches([':', ' ']).to_owned());
        }
        taken.push(message);
    }
    Ok(taken)
}

fn is_conversation_update(params: &Value) -> bool {
    matches!(
        params["update"]["sessionUpdate"].as_str(),
        Some(
            "user_message_chunk"
                | "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
                | "compaction_update"
        )
    )
}

fn handle_session_update(
    provider: &str,
    flavor: AcpFlavor,
    params: &Value,
    shared: &Arc<Mutex<AcpSharedState>>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
) {
    let Some(update) = params.get("update") else {
        return;
    };
    if is_conversation_update(params) && shared.lock().unwrap_or_else(|e| e.into_inner()).replaying
    {
        return;
    }
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(
        kind,
        "user_message_chunk" | "agent_thought_chunk" | "tool_call" | "plan"
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).message_id = None;
    }
    match kind {
        "agent_message_chunk" => {
            let chunk = update
                .pointer("/content/text")
                .and_then(Value::as_str)
                .unwrap_or("");
            if chunk.is_empty() {
                return;
            }
            let message_id = {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                st.assistant_text.push_str(chunk);
                deferral::spoke(&mut st, true);
                match update["messageId"].as_str().filter(|id| !id.is_empty()) {
                    Some(id) => {
                        st.message_id = None;
                        id.to_owned()
                    }
                    None => st.message_id.get_or_insert_with(new_id).clone(),
                }
            };
            let item = assistant_chunk(chunk.to_owned(), Some(message_id));
            let _ = tx.send(timeline_event(provider, item));
        }
        "agent_thought_chunk" => {
            let chunk = update
                .pointer("/content/text")
                .and_then(Value::as_str)
                .unwrap_or("");
            if chunk.is_empty() {
                return;
            }
            let _ = tx.send(timeline_event(provider, reasoning_item(chunk.to_owned())));
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            deferral::spoke(&mut st, false);
        }
        "tool_call" | "tool_call_update" => {
            let id = update["toolCallId"].as_str().unwrap_or("tool");
            // Updates carry only the fields that changed.
            let item = {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                let st = &mut *st;
                let before = st.tool_calls.get(id).cloned().unwrap_or(Value::Null);
                let call = st
                    .tool_calls
                    .entry(id.to_owned())
                    .or_insert_with(|| json!({}));
                if kind == "tool_call" {
                    *call = json!({});
                    st.mcp_calls.remove(id);
                }
                merge_tool_call(flavor, call, update);
                if let Some(mcp) = mcp_tool(flavor, update, call, &st.mcp_servers) {
                    st.mcp_calls.insert(id.to_owned(), mcp);
                }
                let item = tool_item(flavor, call, st.mcp_calls.get(id).cloned());
                let open = matches!(
                    &item,
                    Some(AgentTimelineItem::ToolCall {
                        status: ToolCallStatus::Running,
                        ..
                    })
                );
                deferral::tool_changed(st, flavor, id, &before, open);
                item
            };
            if let Some(item) = item {
                let _ = tx.send(timeline_event(provider, item));
            }
        }
        "usage_update" => {
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            deferral::reported_usage(&mut st, flavor);
        }
        "compaction_update" => {
            let runs = update["status"] != "completed";
            let _ = tx.send(timeline_event(provider, compaction_item(runs, None)));
            let id = update["compactionId"].as_str().unwrap_or_default();
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            if runs {
                st.compactions.insert(id.to_owned());
            } else {
                st.compactions.remove(id);
            }
            deferral::changed(&st);
        }
        "plan" => {
            let _ = tx.send(timeline_event(provider, plan_item(update)));
        }
        "available_commands_update" => {
            let cmds = update
                .get("availableCommands")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let parsed: Vec<AgentSlashCommand> = cmds
                .iter()
                .filter_map(|c| {
                    let name = c.get("name").and_then(Value::as_str)?;
                    let builtin = match flavor {
                        AcpFlavor::Antigravity => ANTIGRAVITY_BUILTIN_COMMANDS.contains(&name),
                        AcpFlavor::MistralVibe => vibe::BUILTIN_COMMANDS.contains(&name),
                        _ => true,
                    };
                    let kind = if builtin {
                        SlashCommandKind::Command
                    } else {
                        SlashCommandKind::Skill
                    };
                    Some(AgentSlashCommand {
                        name: name.to_owned(),
                        description: c
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        argument_hint: c
                            .pointer("/input/hint")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        kind: Some(kind),
                    })
                })
                .collect();
            shared.lock().unwrap_or_else(|e| e.into_inner()).commands = Some(parsed);
        }
        "current_mode_update" => {
            if let Some(mode_id) = update.get("currentModeId").and_then(Value::as_str) {
                shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .current_mode_id = Some(mode_id.to_owned());
                let _ = tx.send(mode_changed(provider, Some(mode_id.to_owned()), Vec::new()));
            }
        }
        "config_option_update" => {
            if let Some(opts) = update.get("configOptions").and_then(Value::as_array) {
                let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                let before = current_value(&state.config_options, &["model"]);
                let model =
                    current_value(opts, &["model"]).filter(|now| before.as_ref() != Some(now));
                let kept = state.thinking.clone();
                let kept = kept.filter(|_| !names_all_settings(flavor));
                let level = thinking::current(opts).or(kept);
                if model.is_some() || level != state.thinking {
                    state.thinking.clone_from(&level);
                    let _ = tx.send(config_changed(provider, flavor, model, level));
                }
                state.config_options.clone_from(opts);
                let mode = current_mode(opts).filter(|_| flavor == AcpFlavor::MistralVibe);
                if mode.is_some() {
                    state.current_mode_id.clone_from(&mode);
                    let modes = parse_acp_catalog(provider, flavor, update).modes;
                    let _ = tx.send(mode_changed(provider, mode, modes));
                }
            }
        }
        _ => {}
    }
}

/// Shows a form to the user, or returns the answer to one that is not asked.
fn ask_form(
    provider: &str,
    flavor: AcpFlavor,
    rpc_id: &Value,
    params: &Value,
    shared: &Mutex<AcpSharedState>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
) -> Option<Value> {
    let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
    if is_cancelling(&st) {
        return Some(json!({ "action": "cancel" }));
    }
    let own = params["sessionId"].as_str();
    let turn_id = st.turn.as_ref().map(|turn| turn.id.clone());
    let answerable = turn_id.is_some() && own.is_some() && own == st.session_id.as_deref();
    let Some((asked, form)) = answerable.then(|| elicitation::read(params)).flatten() else {
        return Some(json!({ "action": "decline" }));
    };
    let call = params["toolCallId"].as_str();
    let name = call.and_then(|id| {
        let mcp = st.mcp_calls.get(id).cloned();
        match tool_item(flavor, st.tool_calls.get(id)?, mcp)? {
            AgentTimelineItem::ToolCall { name, .. } => Some(name),
            _ => None,
        }
    });
    let request_id = new_id();
    let mut event = permission_event(
        provider,
        request_id.clone(),
        name.unwrap_or_else(|| "Question".to_owned()),
        PermissionRequestKind::Question,
        asked.description,
        json!({ "questions": asked.questions }),
    );
    if let AgentStreamEvent::PermissionRequested { request, .. } = &mut event {
        request.title = Some(asked.title);
    }
    let pending = PendingAcpPermission {
        rpc_id: rpc_id.clone(),
        asked: Asked::Form(form),
        turn_id,
    };
    st.pending_permissions.insert(request_id, pending);
    let _ = tx.send(event);
    None
}

/// Ends the rows of the tools and compactions that still run at the end of a turn.
fn end_tools(
    state: &mut AcpSharedState,
    flavor: AcpFlavor,
    outcome: &Outcome,
) -> Vec<AgentTimelineItem> {
    let (ended, reason) = match outcome {
        Outcome::Completed => (ToolCallStatus::Completed, Value::Null),
        Outcome::Canceled => (ToolCallStatus::Canceled, Value::Null),
        Outcome::Failed { .. } => (ToolCallStatus::Failed, json!({"message": "Turn failed"})),
    };
    let open = std::mem::take(&mut state.open_tools);
    let rows = open.iter().filter_map(|id| {
        let mcp = state.mcp_calls.get(id).cloned();
        let mut item = tool_item(flavor, state.tool_calls.get(id)?, mcp)?;
        if let AgentTimelineItem::ToolCall { status, error, .. } = &mut item {
            *status = ended;
            error.clone_from(&reason);
        }
        Some(item)
    });
    let compactions = std::mem::take(&mut state.compactions);
    rows.chain(compactions.iter().map(|_| compaction_item(false, None)))
        .collect()
}

fn is_cancelling(state: &AcpSharedState) -> bool {
    matches!(state.process_state, ClaudeProcessState::Closing)
        || state.turn.as_ref().is_some_and(|turn| turn.cancelling)
}

/// Ends what the user was asked in a turn that is over or being interrupted, or everything
/// without one.
async fn withdraw_permissions(
    provider: &str,
    rpc: &JsonRpcProcess,
    shared: &Mutex<AcpSharedState>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
    turn_id: Option<&str>,
) {
    let pending: Vec<_> = {
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        let ends =
            |own: &PendingAcpPermission| turn_id.is_none() || own.turn_id.as_deref() == turn_id;
        st.pending_permissions
            .extract_if(|_, own| ends(own))
            .collect()
    };
    for (request_id, permission) in pending {
        let answer = permission.asked.withdrawn();
        let _ = rpc.respond(permission.rpc_id, answer).await;
        let _ = tx.send(AgentStreamEvent::PermissionResolved {
            provider: provider.to_owned(),
            request_id,
            resolution: AgentPermissionResponse::Deny {
                selected_action_id: None,
                message: None,
                interrupt: Some(true),
            },
        });
    }
}

async fn handle_permission_request(
    provider: &str,
    flavor: AcpFlavor,
    rpc_id: Value,
    params: Value,
    rpc: &Arc<JsonRpcProcess>,
    shared: &Arc<Mutex<AcpSharedState>>,
    tx: &mpsc::UnboundedSender<AgentStreamEvent>,
) {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let cancelling = is_cancelling(&shared.lock().unwrap_or_else(|e| e.into_inner()));
    if cancelling {
        let _ = rpc.respond(rpc_id, Asked::Tool(options).withdrawn()).await;
        return;
    }
    let accept = {
        let state = shared.lock().unwrap_or_else(|e| e.into_inner());
        let full = flavor == AcpFlavor::Antigravity
            && state.current_mode_id.as_deref() == Some("full-access");
        full || (state.auto_accept && !is_choice(&options))
    };
    if accept {
        let outcome = match select_permission_option(&options, true) {
            Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
            None => json!({ "outcome": "cancelled" }),
        };
        let _ = rpc.respond(rpc_id, json!({ "outcome": outcome })).await;
        return;
    }

    let request_id = new_id();
    let tool_call = params.get("toolCall").cloned().unwrap_or(Value::Null);
    let name = tool_call
        .get("title")
        .or_else(|| tool_call.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("Tool")
        .to_owned();
    let description = tool_call
        .get("title")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let input = tool_call.get("rawInput").cloned().unwrap_or(Value::Null);

    let mcp = {
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        let turn_id = st.turn.as_ref().map(|turn| turn.id.clone());
        st.pending_permissions.insert(
            request_id.clone(),
            PendingAcpPermission {
                rpc_id,
                asked: Asked::Tool(options),
                turn_id,
            },
        );
        let known = tool_call["toolCallId"].as_str();
        let known = known.and_then(|id| st.mcp_calls.get(id).cloned());
        known.or_else(|| mcp_tool(flavor, &tool_call, &tool_call, &st.mcp_servers))
    };
    let mut event = permission_event(
        provider,
        request_id,
        name,
        PermissionRequestKind::Tool,
        description,
        input,
    );
    if let AgentStreamEvent::PermissionRequested { request, .. } = &mut event {
        request.mcp = mcp;
    }
    let _ = tx.send(event);
}

/// Whether the user picks one of several things to allow, which nothing can do for them.
fn is_choice(options: &[Value]) -> bool {
    let mut kinds = HashSet::new();
    options
        .iter()
        .filter_map(|option| option["kind"].as_str())
        .any(|kind| kind.starts_with("allow") && !kinds.insert(kind))
}

fn select_permission_option(options: &[Value], allow: bool) -> Option<String> {
    let preferred: &[&str] = if allow {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for kind in preferred {
        if let Some(opt) = options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(*kind))
            && let Some(id) = opt.get("optionId").and_then(Value::as_str)
        {
            return Some(id.to_owned());
        }
    }
    if allow {
        options
            .first()
            .and_then(|o| o.get("optionId").and_then(Value::as_str))
            .map(str::to_owned)
    } else {
        None
    }
}

/// An error that the agent tells as the end of its reply.
fn executor_failure(flavor: AcpFlavor, text: &str) -> Option<String> {
    (flavor == AcpFlavor::Antigravity)
        .then(|| detect_antigravity_executor_error(text))
        .flatten()
}

fn is_relayed_subagent_tool_call(id: &str) -> bool {
    let Some((prefix, _)) = id.split_once(':') else {
        return false;
    };
    prefix.len() == 36 && prefix.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn detect_antigravity_executor_error(text: &str) -> Option<String> {
    let trimmed = text.trim_end_matches('\n');
    if let Some(idx) = text.rfind("\n⚠ ") {
        let rest = &text[idx + "\n⚠ ".len()..];
        let line = rest.lines().next().unwrap_or("").trim();
        if line.starts_with("agent executor error:")
            || line.starts_with("failed to construct executor:")
        {
            return Some(line.to_owned());
        }
    }
    let candidate = trimmed
        .strip_prefix("⚠\u{fe0f}")
        .or_else(|| trimmed.strip_prefix('⚠'))
        .unwrap_or(trimmed)
        .trim();
    if candidate.starts_with("agent executor error:")
        || candidate.starts_with("failed to construct executor:")
    {
        return Some(candidate.lines().next().unwrap_or(candidate).to_owned());
    }
    None
}
