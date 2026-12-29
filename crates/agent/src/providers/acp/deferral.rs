//! A turn that goes on after the agent answered its prompt, because tools still run in the
//! background (upstream `acp-internal/connection.ts`, `deferTurnOnRunningTools`). ACP v1 does not
//! tell when the agent is done with them, so the turn ends some time after the last sign of it.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{AcpFlavor, AcpSharedState};
use crate::providers::stdio_rpc::JsonRpcProcess;

/// How long a turn stays open after a reply that is complete.
const SETTLE_DELAY: Duration = Duration::from_millis(500);
/// How long it stays open without one.
const QUIET_LIMIT: Duration = Duration::from_secs(120);

/// How far the agent got with what it says after its answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Reply {
    #[default]
    None,
    Open,
    /// The agent reported its usage, which it does at the end of a reply.
    Settled {
        tools_ran: bool,
    },
}

#[derive(Default)]
pub(super) struct Deferral {
    /// Whether the agent answered the last prompt.
    answered: bool,
    reply: Reply,
    /// A tool ended between the answer and the end of the turn.
    crossed: bool,
    /// Prompts that the agent has yet to answer.
    prompts: usize,
    /// Told what happens while the turn waits.
    waiting: Option<mpsc::UnboundedSender<Signal>>,
}

pub(super) enum Signal {
    /// The wait starts again.
    Changed,
    Prompt {
        content: Vec<Value>,
    },
    /// The agent is gone.
    Failed(String),
}

pub(super) enum Outcome {
    Completed,
    Canceled,
    Failed {
        message: String,
        code: Option<String>,
    },
}

/// Whether a tool that still runs keeps the turn open (upstream `keepsTurnOpen` of
/// `plugins/antigravity-provider`).
fn keeps_open(flavor: AcpFlavor, call: &Value) -> bool {
    if flavor != AcpFlavor::Antigravity {
        return false;
    }
    let input = &call["rawInput"];
    let daemon = input["IsDaemon"] == true;
    // A recurring schedule stays in progress after it was registered.
    let recurring = call["name"] == "schedule"
        && input["CronExpression"]
            .as_str()
            .is_some_and(|cron| !cron.trim().is_empty());
    !daemon && !recurring
}

fn open_tools(state: &AcpSharedState, flavor: AcpFlavor) -> bool {
    let mut open = state.open_tools.iter();
    open.any(|id| keeps_open(flavor, &state.tool_calls[id]))
}

fn signal(state: &AcpSharedState, signal: Signal) -> bool {
    let turn = state.turn.as_ref();
    let waiting = turn.and_then(|turn| turn.deferral.waiting.as_ref());
    waiting.is_some_and(|waiting| waiting.send(signal).is_ok())
}

/// Starts the wait again, if the turn waits.
pub(super) fn changed(state: &AcpSharedState) {
    signal(state, Signal::Changed);
}

pub(super) fn failed(state: &AcpSharedState, message: String) {
    signal(state, Signal::Failed(message));
}

pub(super) fn is_waiting(state: &AcpSharedState) -> bool {
    let turn = state.turn.as_ref();
    turn.is_some_and(|turn| turn.deferral.waiting.is_some())
}

/// Notes that everything before the answer to a prompt was handled.
pub(super) fn answered(state: &mut AcpSharedState) {
    if let Some(turn) = &mut state.turn {
        turn.deferral.answered = true;
    }
}

/// Notes text that the agent says, or thinks.
pub(super) fn spoke(state: &mut AcpSharedState, says: bool) {
    let Some(turn) = state.turn.as_mut().filter(|turn| turn.deferral.answered) else {
        return;
    };
    if says {
        turn.deferral.reply = Reply::Open;
    } else if turn.deferral.reply != Reply::Open {
        turn.deferral.reply = Reply::None;
    }
    changed(state);
}

pub(super) fn reported_usage(state: &mut AcpSharedState, flavor: AcpFlavor) {
    let tools_ran = open_tools(state, flavor);
    let Some(turn) = state.turn.as_mut().filter(|turn| turn.deferral.answered) else {
        return;
    };
    if turn.deferral.reply == Reply::Open {
        turn.deferral.reply = Reply::Settled { tools_ran };
        changed(state);
    }
}

/// Notes whether a tool runs now, with what it was before the update that told.
pub(super) fn tool_changed(
    state: &mut AcpSharedState,
    flavor: AcpFlavor,
    id: &str,
    before: &Value,
    open: bool,
) {
    let kept = state.open_tools.contains(id) && keeps_open(flavor, before);
    if open {
        state.open_tools.insert(id.to_owned());
    } else {
        state.open_tools.remove(id);
    }
    let keeps = keeps_open(flavor, &state.tool_calls[id]);
    let Some(turn) = &mut state.turn else {
        return;
    };
    let deferral = &mut turn.deferral;
    if kept == (open && keeps) || !(deferral.answered || deferral.waiting.is_some()) {
        return;
    }
    if deferral.waiting.is_none() && !open && keeps {
        deferral.crossed = true;
    }
    if (open && keeps) || (!open && keeps && deferral.reply == (Reply::Settled { tools_ran: true }))
    {
        deferral.reply = Reply::None;
    }
    changed(state);
}

/// Keeps the turn open after the agent answered, if something still runs.
pub(super) fn begin(
    state: &mut AcpSharedState,
    flavor: AcpFlavor,
) -> Option<mpsc::UnboundedReceiver<Signal>> {
    let runs = open_tools(state, flavor);
    let turn = state.turn.as_mut().filter(|turn| !turn.cancelling)?;
    if !runs && !turn.deferral.crossed {
        return None;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    turn.deferral.waiting = Some(tx);
    state.message_id = None;
    Some(rx)
}

/// Adds a prompt to a turn that waits. `false` when no turn does.
pub(super) fn steer(state: &mut AcpSharedState, content: Vec<Value>) -> bool {
    if super::is_cancelling(state) || !signal(state, Signal::Prompt { content }) {
        return false;
    }
    if let Some(turn) = &mut state.turn {
        turn.deferral.prompts += 1;
    }
    state.message_id = None;
    true
}

/// How long the turn stays open if nothing happens. `None` while something runs.
fn patience(state: &AcpSharedState, flavor: AcpFlavor) -> Option<Duration> {
    let deferral = &state.turn.as_ref()?.deferral;
    if deferral.prompts > 0
        || !state.pending_permissions.is_empty()
        || !state.compactions.is_empty()
        || open_tools(state, flavor)
    {
        return None;
    }
    Some(match deferral.reply {
        Reply::Settled { .. } => SETTLE_DELAY,
        Reply::None | Reply::Open => QUIET_LIMIT,
    })
}

/// Waits until the turn is over, and sends what the user adds to it. An interrupt aborts this.
pub(super) async fn wait(
    mut signals: mpsc::UnboundedReceiver<Signal>,
    rpc: &JsonRpcProcess,
    shared: &Mutex<AcpSharedState>,
    flavor: AcpFlavor,
    session_id: &str,
    notice: impl Fn(String) + Send + Sync,
) -> Outcome {
    let outcome = run(&mut signals, rpc, shared, flavor, session_id, notice).await;
    let interrupted = {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        let turn = state.turn.as_mut();
        turn.is_some_and(|turn| turn.deferral.waiting.take().is_some() && turn.cancelling)
    };
    if interrupted {
        // The turn ends with the session.
        std::future::pending::<()>().await;
    }
    outcome
}

async fn run(
    signals: &mut mpsc::UnboundedReceiver<Signal>,
    rpc: &JsonRpcProcess,
    shared: &Mutex<AcpSharedState>,
    flavor: AcpFlavor,
    session_id: &str,
    notice: impl Fn(String) + Send + Sync,
) -> Outcome {
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let patience = patience(&lock(), flavor);
        let signal = match patience {
            Some(patience) => tokio::time::timeout(patience, signals.recv()).await,
            None => Ok(signals.recv().await),
        };
        let content = match signal {
            Ok(Some(Signal::Changed)) => continue,
            Ok(Some(Signal::Failed(message))) => {
                return Outcome::Failed {
                    message,
                    code: None,
                };
            }
            Ok(Some(Signal::Prompt { content })) => content,
            Ok(None) => return Outcome::Canceled,
            Err(_) => {
                let mut state = lock();
                // Something happened at the last moment, or the agent asked something.
                let blocked = self::patience(&state, flavor).is_none();
                if blocked || !signals.is_empty() || super::is_cancelling(&state) {
                    continue;
                }
                if let Some(turn) = &mut state.turn {
                    turn.deferral.waiting = None;
                }
                return Outcome::Completed;
            }
        };

        let (handled, all_handled) = oneshot::channel();
        {
            let mut state = lock();
            state.assistant_text.clear();
            if let Some(turn) = &mut state.turn {
                turn.handled = Some(handled);
                turn.deferral.answered = false;
                if turn.deferral.reply == (Reply::Settled { tools_ran: true }) {
                    turn.deferral.reply = Reply::None;
                }
            }
        }
        let prompt = json!({ "sessionId": session_id, "prompt": content });
        let result = rpc
            .request_unbounded_in_order("session/prompt", prompt)
            .await;
        // Without a code the connection failed, and nothing marks the end.
        let connected = !matches!(&result, Err(error) if error.code.is_none());
        if connected {
            let _ = all_handled.await;
        }
        let (last, failure) = {
            let mut state = lock();
            let failure = super::executor_failure(flavor, &state.assistant_text);
            answered(&mut state);
            let Some(turn) = &mut state.turn else {
                return Outcome::Canceled;
            };
            turn.deferral.prompts -= 1;
            (turn.deferral.prompts == 0, failure)
        };
        match result {
            Err(error) if !connected => {
                return Outcome::Failed {
                    message: error.message,
                    code: None,
                };
            }
            Err(error) => notice(error.message),
            Ok(answer) => match answer["stopReason"].as_str().unwrap_or("end_turn") {
                "cancelled" => return Outcome::Canceled,
                "end_turn" => match failure {
                    // The prompts behind this one settle the turn.
                    Some(failure) if !last => notice(failure),
                    Some(message) => {
                        return Outcome::Failed {
                            message,
                            code: Some("executor_error".to_owned()),
                        };
                    }
                    None => {}
                },
                _ if last => return Outcome::Completed,
                _ => {}
            },
        }
    }
}
