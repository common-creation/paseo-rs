//! The quota that `agy` reports for the login of an Antigravity provider (upstream
//! `plugins/antigravity-provider/server/usage.ts`).

use std::sync::LazyLock;
use std::time::Duration;

use paseo_protocol::{AvailableUsageReport, UsageWindow};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::launches;
use super::vendor::{Report, no_quota, window};
use crate::integrations::{UsageCommand, sha256_hex};
use crate::services::workspace::iso8601_to_unix_ms;

const PROVIDER: &str = "antigravity";
const TIMEOUT: Duration = Duration::from_secs(18);
const FAILED: &str = "Antigravity usage command failed or timed out. Check that agy is signed in.";

#[derive(Serialize, Deserialize)]
struct Input {
    launch: String,
}

#[derive(Deserialize)]
struct Answer {
    status: String,
    error: Option<String>,
    response: Option<String>,
    command: Option<Command>,
}

#[derive(Deserialize)]
struct Command {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    name: String,
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    id: String,
    name: String,
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    let own = scope.provider.as_deref().is_none_or(|id| id == PROVIDER);
    let Some(launch) = scope.launch.clone().filter(|_| own) else {
        return json!([]);
    };
    let home = || {
        let home = launch.env.get("HOME").map(Into::into);
        home.or_else(|| host.home_dir())
    };
    let directory = match launch.env.get("ANTIGRAVITY_HOME") {
        Some(directory) => Some(directory.into()),
        None => home().map(|home| home.join(".gemini").join("antigravity-cli")),
    };
    let directory = directory.and_then(|directory| std::path::absolute(directory).ok());
    let Some(directory) = directory else {
        return json!([]);
    };
    json!([{
        "key": sha256_hex(directory.to_string_lossy().as_bytes()),
        "input": Input { launch: launches::remember(launch) },
    }])
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let Input { launch } = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let launch = launches::recall(&launch).ok_or("Antigravity launch no longer exists")?;
    let acp = launch.args.iter().position(|arg| arg == "acp");
    let acp = acp.ok_or("Antigravity launch does not contain the acp subcommand")?;
    let mut args = launch.args[..acp].to_vec();
    args.extend(["-p", "/usage", "--output-format", "json"].map(str::to_owned));
    let command = UsageCommand {
        program: &launch.command,
        args: &args,
        env: &launch.env,
        timeout: TIMEOUT,
    };
    let output = host.run(&command).map_err(|_| FAILED)?;
    let answer = serde_json::from_str::<Answer>(&output.stdout).map_err(|_| FAILED)?;
    if answer.status != "SUCCESS" {
        // It prints a reason before it fails.
        output.code.ok_or(FAILED)?;
        let texts = [answer.error, answer.response];
        let message = texts.into_iter().flatten().find(|text| !text.is_empty());
        let message = message.unwrap_or_else(|| format!("agy usage returned {}", answer.status));
        return Err(if is_api_key_sign_in(&message) {
            no_quota(
                "Antigravity reports quota only for Google sign-in. API key billing has no \
                 subscription quota.",
            )
        } else {
            message.into()
        });
    }
    if output.code != Some(0) {
        return Err(FAILED.into());
    }
    let command = answer.command.ok_or("agy did not return usage data")?;
    let windows = windows(command.data.groups);
    if windows.is_empty() {
        return Err(no_quota("No usage quota reported by agy"));
    }
    Ok(AvailableUsageReport {
        windows,
        ..AvailableUsageReport::default()
    })
}

/// With an API key, there is no subscription.
fn is_api_key_sign_in(message: &str) -> bool {
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)GEMINI_API_KEY|api[ _-]?key").expect("static regex"));
    KEY.is_match(message)
}

fn windows(groups: Vec<Group>) -> Vec<UsageWindow> {
    static MODELS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:^|\s+)models$").expect("static regex"));
    let several = groups.len() > 1;
    let mut windows = Vec::new();
    for mut group in groups {
        let name = MODELS.replace(group.name.trim(), "").trim().to_owned();
        // The shortest first, as in the reports of Codex and Claude.
        group
            .buckets
            .sort_by_key(|bucket| period(bucket).map_or(u32::MAX, |(seconds, _)| seconds));
        let buckets = group.buckets.iter();
        windows.extend(buckets.filter_map(|bucket| bucket_window(bucket, &name, several)));
    }
    windows
}

/// The rough length of the bucket's period in seconds, and its short name.
fn period(bucket: &Bucket) -> Option<(u32, &'static str)> {
    let window = bucket.window.as_deref()?.trim().to_ascii_lowercase();
    match window.as_str() {
        "5h" => Some((5 * 3600, "5h")),
        "weekly" => Some((7 * 86_400, "wk")),
        "monthly" => Some((30 * 86_400, "mo")),
        _ => None,
    }
}

fn bucket_window(bucket: &Bucket, group: &str, several: bool) -> Option<UsageWindow> {
    static REMAINING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:\s+Limit)?\s+Remaining$").expect("static regex"));
    let used = match bucket.disabled {
        true => None,
        false => Some((1.0 - bucket.remaining_fraction?) * 100.0),
    };
    let period = period(bucket);
    let name = match period {
        Some((_, "5h")) => "5h".into(),
        _ => REMAINING.replace(bucket.name.trim(), ""),
    };
    let label = [group, &name, if bucket.disabled { "Disabled" } else { "" }];
    let label: Vec<_> = label.into_iter().filter(|part| !part.is_empty()).collect();
    let short_label = bucket.window.as_deref().map(|window| {
        let short = period.map_or(window.trim(), |(_, short)| short);
        match several && !group.is_empty() {
            true => format!("{group} {short}"),
            false => short.to_owned(),
        }
    });
    // An unused window resets at the Unix epoch.
    let resets_at = bucket.reset_time.clone().filter(|at| {
        !bucket.disabled && !at.is_empty() && iso8601_to_unix_ms(at).is_none_or(|at| at > 0)
    });
    Some(UsageWindow {
        short_label,
        summary: (!bucket.disabled && bucket.window.as_deref() == Some("weekly")).then_some(true),
        // A month has no fixed length.
        duration_seconds: period
            .filter(|(_, short)| *short != "mo")
            .map(|(seconds, _)| f64::from(seconds)),
        ..window(bucket.id.clone(), label.join(" · "), used, resets_at)
    })
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::super::builtin::BuiltinSource::Antigravity;
    use super::super::testing::Machine;
    use super::*;
    use crate::integrations::UsageCommandOutput;

    fn session(machine: &Machine, env: Value) -> Value {
        json!({"kind": "session", "provider": "antigravity", "env": {}, "launch": {
            "command": "agy", "args": ["--profile", "x", "acp", "--more"],
            "env": {"HOME": machine.path("home"), "OWN": env}}})
    }

    fn report(machine: &Machine) -> Result<Value, String> {
        let accounts = machine.accounts_of(Antigravity, session(machine, json!("1")));
        Antigravity.fetch_on(machine, accounts[0]["input"].clone())
    }

    fn answer(groups: Value) -> String {
        let command = json!({"name": "usage", "data": {"groups": groups}});
        json!({"status": "SUCCESS", "command": command}).to_string()
    }

    #[test]
    fn an_account_belongs_to_the_launch_of_the_provider() {
        let machine = Machine::new();
        assert!(machine.accounts(Antigravity).is_empty());
        let mut scope = session(&machine, json!("1"));
        let first = machine.accounts_of(Antigravity, scope.clone()).remove(0);
        assert!(!first.to_string().contains("home"), "{first}");
        let second = machine.accounts_of(Antigravity, session(&machine, json!("2")));
        assert_eq!(second[0]["key"], first["key"]);
        assert_ne!(second[0]["input"], first["input"]);
        scope["launch"]["env"]["ANTIGRAVITY_HOME"] = json!("/other");
        let other = machine.accounts_of(Antigravity, scope.clone()).remove(0);
        assert_ne!(other["key"], first["key"]);
        let host = json!({"kind": "global", "launch": session(&machine, json!("1"))["launch"]});
        assert_eq!(machine.accounts_of(Antigravity, host), [first]);
        scope["provider"] = json!("codex");
        assert!(machine.accounts_of(Antigravity, scope).is_empty());
        let unknown = Antigravity.fetch_on(&machine, json!({"launch": "x"}));
        assert_eq!(unknown.unwrap_err(), "Antigravity launch no longer exists");
    }

    #[test]
    fn the_shortest_window_of_each_group_comes_first() {
        let mut machine = Machine::new();
        let at = "2026-11-19T14:25:08Z";
        let stdout = answer(json!([
            {"name": "Gemini Models", "buckets": [
                {"id": "gw", "name": "Weekly Limit Remaining", "window": "weekly",
                 "remaining_fraction": 0.75, "reset_time": at},
                {"id": "g5", "name": "Five Hour Limit Remaining", "window": "5h",
                 "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"},
            ]},
            {"name": "models", "buckets": [
                {"id": "off", "name": "Weekly", "window": "weekly", "disabled": true,
                 "remaining_fraction": 1, "reset_time": at},
                {"id": "silent", "name": "Weekly", "remaining_fraction": null},
                {"id": "bare", "name": "Total Remaining", "remaining_fraction": 0},
            ]},
        ]));
        machine.run = Box::new(move |command| {
            let args = ["--profile", "x", "-p", "/usage", "--output-format", "json"];
            assert_eq!(
                (command.program, command.args),
                ("agy", &args.map(String::from)[..])
            );
            assert_eq!(command.env["OWN"], "1");
            Ok(UsageCommandOutput {
                code: Some(0),
                stdout: stdout.clone(),
                stderr: String::new(),
            })
        });
        let expected = json!({"status": "available", "windows": [
            {"id": "g5", "label": "Gemini · 5h", "shortLabel": "Gemini 5h", "usedPct": 0.0,
             "remainingPct": 100.0, "resetsAt": null, "durationSeconds": 18000.0, "tone": "ok"},
            {"id": "gw", "label": "Gemini · Weekly", "shortLabel": "Gemini wk", "summary": true,
             "usedPct": 25.0, "remainingPct": 75.0, "resetsAt": at,
             "durationSeconds": 604800.0, "tone": "ok"},
            {"id": "off", "label": "Weekly · Disabled", "shortLabel": "wk", "usedPct": null,
             "remainingPct": null, "resetsAt": null, "durationSeconds": 604800.0,
             "tone": "default"},
            {"id": "bare", "label": "Total", "usedPct": 100.0, "remainingPct": 0.0,
             "resetsAt": null, "tone": "danger"},
        ]});
        assert_eq!(report(&machine), Ok(expected));
    }

    #[test]
    fn a_failure_shows_the_reason_that_agy_prints() {
        let mut machine = Machine::new();
        let error = |text: &str| json!({"status": "ERROR", "error": text}).to_string();
        for (code, stdout, expected) in [
            (
                1,
                error("Authentication required"),
                "Authentication required",
            ),
            (
                0,
                error("Authentication required"),
                "Authentication required",
            ),
            (
                0,
                json!({"status": "BUSY"}).to_string(),
                "agy usage returned BUSY",
            ),
            (
                0,
                json!({"status": "SUCCESS"}).to_string(),
                "agy did not return usage data",
            ),
            (1, answer(json!([])), FAILED),
            (1, "secret".into(), FAILED),
        ] {
            machine.prints(code, &stdout);
            assert_eq!(report(&machine).unwrap_err(), expected);
        }
        machine.run = Box::new(|_| Err(io::ErrorKind::TimedOut.into()));
        assert_eq!(report(&machine).unwrap_err(), FAILED);
        for stdout in [error("GEMINI_API_KEY is in use"), answer(json!([]))] {
            machine.prints(0, &stdout);
            assert_eq!(report(&machine).unwrap()["problem"]["kind"], "no_quota");
        }
    }
}
