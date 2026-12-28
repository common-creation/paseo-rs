//! What Mistral Vibe does differently from other ACP agents, and whether it can run
//! (upstream `plugins/mistral-vibe-provider`).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use paseo_protocol::{AgentModelDefinition, AgentSelectOption};
use serde_json::{Value, json};

use super::manifest::{ResolvedProviderConfig, cli_version_output, locate_executable};
use super::stdio_rpc::{JsonRpcError, JsonRpcProcess};

/// Every other command is a skill that the user can invoke.
pub(super) const BUILTIN_COMMANDS: &[&str] = &[
    "help",
    "compact",
    "reload",
    "log",
    "mcp",
    "teleport",
    "proxy-setup",
    "retry",
    "leanstall",
    "unleanstall",
    "data-retention",
    "usage",
];

const MIN_VERSION: [u64; 3] = [3, 2, 5];
const MIN_VERSION_LABEL: &str = "3.2.5";
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// What ACP answers when the user has to sign in first.
const AUTH_REQUIRED: i64 = -32000;

const SIGN_IN_MESSAGE: &str = "Mistral Vibe is not signed in. Run `vibe --setup` in a terminal, or configure MISTRAL_API_KEY or ~/.vibe/config.toml.";

/// The release that `vibe-acp --version` reports, or its first line when it names none.
pub async fn vibe_version(
    executable: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    let output = cli_version_output(executable, args, env).await?;
    if !output.status.success() {
        return Err(format!(
            "{} --version exited with {}",
            executable.display(),
            output.status
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some((_, version)) = release(&stdout) {
        return Ok(Some(version.to_owned()));
    }
    let line = stdout.trim().lines().next().unwrap_or("").trim();
    Ok((!line.is_empty()).then(|| line.to_owned()))
}

/// The first `1.2.3` in `text`, and the word it starts. A suffix like `-rc.1` does not count.
fn release(text: &str) -> Option<([u64; 3], &str)> {
    let mut previous = None;
    for (start, character) in text.char_indices() {
        let word = previous.is_some_and(|c: char| c.is_ascii_alphanumeric() || c == '_');
        previous = Some(character);
        if word || !character.is_ascii_digit() {
            continue;
        }
        let rest = text[start..].split_whitespace().next()?;
        let mut parts = rest.splitn(3, '.').map(|part| {
            let digits = part.find(|c: char| !c.is_ascii_digit());
            (digits.unwrap_or(part.len()), part)
        });
        let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if major.0 != major.1.len() || minor.0 != minor.1.len() {
            continue;
        }
        let number = |(digits, part): (usize, &str)| part[..digits].parse().ok();
        if let (Some(major), Some(minor), Some(patch)) =
            (number(major), number(minor), number(patch))
        {
            return Some(([major, minor, patch], rest));
        }
    }
    None
}

/// Why Vibe cannot run although it is installed, or `Ok` when it can.
pub async fn check_vibe(provider: &ResolvedProviderConfig) -> Result<(), String> {
    let program = provider
        .program()
        .ok_or_else(|| "Empty provider command".to_owned())?;
    let executable = locate_executable(Path::new(program), &provider.env)?;
    let version = vibe_version(&executable, provider.args(), &provider.env).await;
    let version = version.ok().flatten().unwrap_or_default();
    let Some((found, _)) = release(&version) else {
        return Err(format!(
            "Mistral Vibe CLI did not report its version. Install or upgrade to {MIN_VERSION_LABEL} or later."
        ));
    };
    if found < MIN_VERSION {
        return Err(format!(
            "Mistral Vibe {version} is older than {MIN_VERSION_LABEL}. Upgrade to {MIN_VERSION_LABEL} or later."
        ));
    }
    let status = auth_status(provider, &executable)
        .await
        .map_err(|error| format!("Could not verify Mistral Vibe sign-in status: {error}"))?;
    if let Some(error) = status["configError"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        return Err(format!(
            "Mistral Vibe config error: {error}. Check ~/.vibe/config.toml or run `vibe --setup`."
        ));
    }
    if status["authenticated"] != true {
        return Err(SIGN_IN_MESSAGE.to_owned());
    }
    Ok(())
}

async fn auth_status(
    provider: &ResolvedProviderConfig,
    executable: &Path,
) -> Result<Value, String> {
    let (rpc, mut incoming) = JsonRpcProcess::spawn(
        "vibe-acp",
        executable,
        provider.args(),
        &std::env::temp_dir(),
        &provider.env,
    )?;
    let drain = tokio::spawn(async move { while incoming.recv().await.is_some() {} });
    let ask = async {
        let hello = json!({"protocolVersion": 1, "clientCapabilities": {}});
        rpc.request("initialize", hello, AUTH_TIMEOUT).await?;
        rpc.request("_auth/status", json!({}), AUTH_TIMEOUT).await
    };
    let answer = tokio::time::timeout(AUTH_TIMEOUT, ask).await;
    rpc.close().await;
    drain.abort();
    let status = answer
        .map_err(|_| "Timed out checking Mistral Vibe sign-in status.".to_owned())?
        .map_err(|error| error.message)?;
    if !status["authenticated"].is_boolean() {
        return Err("vibe-acp returned an unexpected _auth/status payload.".to_owned());
    }
    Ok(status)
}

/// What the user reads instead of the bare code with which Vibe asks for a sign-in.
pub(super) fn sign_in_message(error: &JsonRpcError) -> Option<&'static str> {
    (error.code == Some(AUTH_REQUIRED)).then_some(SIGN_IN_MESSAGE)
}

/// Vibe names the thinking levels that each of its models has.
pub(super) fn apply_thinking_levels(model: &mut AgentModelDefinition, current: Option<&str>) {
    let levels = model.metadata.as_ref();
    let Some(levels) = levels.and_then(|metadata| metadata.get("thinking_levels")) else {
        return;
    };
    let Some(levels) = levels.as_array().and_then(|levels| {
        let levels = levels.iter().map(Value::as_str);
        levels.collect::<Option<Vec<&str>>>()
    }) else {
        return;
    };
    let distinct: HashSet<&str> = levels.iter().copied().collect();
    if distinct.contains("") || distinct.len() != levels.len() {
        return;
    }
    let default = current.filter(|current| distinct.contains(current));
    let options = levels.iter().map(|level| AgentSelectOption {
        id: (*level).to_owned(),
        label: capitalize(level),
        description: None,
        is_default: (default == Some(*level)).then_some(true),
        metadata: None,
    });
    let options = options.collect();
    model.default_thinking_option_id = default.map(str::to_owned);
    model.thinking_options = Some(options);
}

fn capitalize(text: &str) -> String {
    let mut characters = text.chars();
    let first = characters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(characters).collect()
}

/// Restores the whole output of a command in `call`, which `update` was merged into. Vibe sends
/// only what the output gained, while ACP replaces the `content` that was there before.
pub(super) fn join_shell_output(call: &mut Value, previous: Value, update: &Value) {
    let updated = !update["content"].is_null();
    if call["kind"] != "execute" {
        if !updated && !previous.is_null() {
            call["content"] = previous;
        }
        return;
    }
    let before = text_content(&previous);
    let text = transcript(&call["rawOutput"]).or_else(|| {
        let added = updated.then(|| text_content(&update["content"])).flatten();
        match (before, added) {
            (Some(before), Some(added)) => Some(before + &added),
            (before, added) => before.or(added),
        }
    });
    if let Some(text) = text {
        call["content"] = json!([{"type": "content", "content": {"type": "text", "text": text}}]);
    }
}

fn text_content(content: &Value) -> Option<String> {
    let blocks = content.as_array()?.iter();
    let texts: Vec<&str> = blocks
        .filter(|block| block["type"] == "content" && block["content"]["type"] == "text")
        .filter_map(|block| block["content"]["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.concat())
}

/// The complete output that Vibe reports once a command ended.
fn transcript(output: &Value) -> Option<String> {
    let (stdout, stderr) = (output["stdout"].as_str()?, output["stderr"].as_str()?);
    let streamed = output["output"].as_str().unwrap_or("");
    let text = if !streamed.is_empty() {
        streamed.to_owned()
    } else if !stdout.is_empty() && !stderr.is_empty() && !stdout.ends_with('\n') {
        format!("{stdout}\n{stderr}")
    } else {
        format!("{stdout}{stderr}")
    };
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_release_in_a_version_line() {
        for (text, expected) in [
            ("vibe-acp 3.2.5\n", Some(([3, 2, 5], "3.2.5"))),
            ("vibe 3.10.0rc1 (x)", Some(([3, 10, 0], "3.10.0rc1"))),
            ("py 3.12 vibe 3.2.5-rc.1", Some(([3, 2, 5], "3.2.5-rc.1"))),
            ("v3.2.5", None),
            ("3.2", None),
            ("", None),
        ] {
            assert_eq!(release(text), expected, "{text}");
        }
    }

    #[test]
    fn joins_what_a_command_prints() {
        let text =
            |text: &str| json!([{"type": "content", "content": {"type": "text", "text": text}}]);
        let step = |previous: Value, kind: &str, output: Value, update: Value| {
            let mut call = json!({"kind": kind, "rawOutput": output});
            if !update["content"].is_null() {
                call["content"] = update["content"].clone();
            }
            join_shell_output(&mut call, previous, &update);
            call["content"].take()
        };
        let added = json!({"content": text("b\n")});
        let nothing = json!({});
        let none = Value::Null;
        for (previous, kind, output, update, expected) in [
            (none.clone(), "execute", none.clone(), &added, text("b\n")),
            (text("a\n"), "execute", none.clone(), &added, text("a\nb\n")),
            (text("a\n"), "execute", none.clone(), &nothing, text("a\n")),
            (text("a\n"), "read", none.clone(), &added, text("b\n")),
            (text("a\n"), "read", none.clone(), &nothing, text("a\n")),
            (
                none.clone(),
                "execute",
                none.clone(),
                &nothing,
                none.clone(),
            ),
            (
                text("a\n"),
                "execute",
                json!({"stdout": "all", "stderr": "bad"}),
                &added,
                text("all\nbad"),
            ),
            (
                text("a\n"),
                "execute",
                json!({"stdout": "all", "stderr": "bad", "output": "mixed"}),
                &nothing,
                text("mixed"),
            ),
            (
                text("a\n"),
                "execute",
                json!({"stdout": "", "stderr": ""}),
                &nothing,
                text("a\n"),
            ),
        ] {
            assert_eq!(step(previous, kind, output, update.clone()), expected);
        }
    }
}
