//! What an ACP agent answers when it starts, for the report on its provider (upstream
//! `buildACPProbeDiagnosticRows`).

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::manifest::{ResolvedProviderConfig, locate_executable};
use super::super::stdio_rpc::JsonRpcProcess;
use super::{AcpFlavor, initialize_params, parse_acp_catalog};

const PHASE_TIMEOUT: Duration = Duration::from_secs(20);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

type Row = (&'static str, String);

/// Starts the agent, opens a session and stops it again. Each step is a row, up to the one that
/// fails.
pub async fn probe_acp(provider: &ResolvedProviderConfig) -> Vec<Row> {
    let started = Instant::now();
    let cwd = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
    let mut env = provider.env.clone();
    env.insert("NO_BROWSER".into(), "true".into());
    let program = provider.program().unwrap_or_default();
    let spawned = locate_executable(Path::new(program), &env)
        .and_then(|path| JsonRpcProcess::spawn(&provider.id, &path, provider.args(), &cwd, &env));
    let (rpc, mut incoming) = match spawned {
        Ok(spawned) => spawned,
        Err(error) => return vec![("ACP spawn", format!("error: {error}"))],
    };
    let drain = tokio::spawn(async move { while incoming.recv().await.is_some() {} });
    let mut rows = vec![("ACP spawn", passed(started, ""))];
    let session = open_session(&rpc, provider, &cwd, &mut rows).await;
    let stderr = rpc.stderr_tail();
    if !stderr.is_empty() {
        rows.push(("ACP stderr", stderr));
    }
    let cleanup = Instant::now();
    if let Some(params) = session {
        let _ = rpc.request("session/close", params, CLOSE_TIMEOUT).await;
    }
    rpc.close().await;
    drain.abort();
    rows.push(("ACP cleanup", passed(cleanup, "")));
    rows
}

/// The parameters that close the session, when the agent can close one.
async fn open_session(
    rpc: &JsonRpcProcess,
    provider: &ResolvedProviderConfig,
    cwd: &Path,
    rows: &mut Vec<Row>,
) -> Option<Value> {
    let started = Instant::now();
    let answer = rpc.request("initialize", initialize_params(rpc), PHASE_TIMEOUT);
    let initialized = match answer.await {
        Ok(answer) => answer,
        Err(error) => {
            rows.push(("ACP initialize", format!("error: {error}")));
            return None;
        }
    };
    rows.push(("ACP initialize", passed(started, "")));
    let started = Instant::now();
    let params = json!({"cwd": cwd.to_string_lossy(), "mcpServers": []});
    let session = match rpc.request("session/new", params, PHASE_TIMEOUT).await {
        Ok(session) => session,
        Err(error) => {
            rows.push(("ACP session/new", format!("error: {error}")));
            return None;
        }
    };
    let catalog = parse_acp_catalog(&provider.id, AcpFlavor::Generic, &session);
    let (models, modes) = (catalog.models.len(), catalog.modes.len());
    let listed = format!("; models={models}; modes={modes}");
    rows.push(("ACP session/new", passed(started, &listed)));
    let closes = &initialized["agentCapabilities"]["sessionCapabilities"]["close"];
    (!closes.is_null()).then(|| json!({"sessionId": session["sessionId"]}))
}

fn passed(started: Instant, more: &str) -> String {
    format!("ok ({}ms{more})", started.elapsed().as_millis())
}
