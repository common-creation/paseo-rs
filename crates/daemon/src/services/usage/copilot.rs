//! The quota of the host's GitHub login for Copilot (upstream `plugins/copilot-usage-source`).

use std::collections::BTreeMap;
use std::path::Path;

use paseo_protocol::{AvailableUsageReport, UsageWindow};
use serde::Deserialize;
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::key_store::{KeyStore, first_account, host_keys};
use super::vendor::{Report, TIMEOUT, ask, detail, read, text, window};
use crate::integrations::UsageRequest;

const API: &str = "Copilot usage API";
const MODEL_PROVIDERS: [&str; 2] = ["github-copilot", "github-copilot-enterprise"];

#[derive(Deserialize)]
struct Answer {
    #[serde(default, deserialize_with = "text")]
    copilot_plan: Option<String>,
    #[serde(default, deserialize_with = "text")]
    quota_reset_date: Option<String>,
    #[serde(default, deserialize_with = "text")]
    quota_reset_date_utc: Option<String>,
    #[serde(default)]
    quota_snapshots: Option<Snapshots>,
}

#[derive(Default, Deserialize)]
struct Snapshots {
    premium_interactions: Option<Snapshot>,
    chat: Option<Snapshot>,
    completions: Option<Snapshot>,
}

#[derive(Deserialize)]
struct Snapshot {
    has_quota: Option<bool>,
    entitlement: Option<f64>,
    remaining: Option<f64>,
    percent_remaining: Option<f64>,
    unlimited: Option<bool>,
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if !scope.runs("copilot", &MODEL_PROVIDERS) {
        return json!([]);
    }
    let names = ["COPILOT_TOKEN", "GITHUB_TOKEN", "GITHUB_PAT"];
    let mut stores = host_keys(host, scope, &names);
    if let Some(app_data) = scope.variable("APPDATA") {
        let path = Path::new(app_data).join("GitHub CLI").join("hosts.yml");
        stores.push(KeyStore::file("file", &path));
    }
    if let Some(home) = &scope.home {
        let path = home.join(".config").join("gh").join("hosts.yml");
        stores.push(KeyStore::file("file", &path));
    }
    first_account(host, stores, gh_token)
}

/// The token of the active github.com user in the GitHub CLI's `hosts.yml`, never that of another
/// host.
fn gh_token(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Host {
        oauth_token: Option<String>,
        user: Option<String>,
        users: Option<BTreeMap<String, Option<User>>>,
    }
    #[derive(Deserialize)]
    struct User {
        oauth_token: Option<String>,
    }
    // Read at once, a user name of digits stays a text.
    let hosts: BTreeMap<String, Option<Host>> = yaml_serde::from_str(text).ok()?;
    let mut hosts = hosts
        .into_iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("github.com"));
    let (Some((_, host)), None) = (hosts.next(), hosts.next()) else {
        return None;
    };
    let host = host?;
    let token = match host.users {
        Some(mut users) => users.remove(&host.user?)??.oauth_token,
        None => host.oauth_token,
    };
    token.filter(|token| !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()))
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let token = KeyStore::parse(input)?
        .token(host, gh_token)
        .ok_or("Copilot login store no longer exists")?;
    let authorization = format!("token {token}");
    let request = UsageRequest {
        url: "https://api.github.com/copilot_internal/user",
        headers: &[
            ("Authorization", &authorization),
            ("Accept", "application/json"),
            ("Editor-Version", "vscode/1.96.2"),
            ("Editor-Plugin-Version", "copilot-chat/0.26.7"),
            ("User-Agent", "GitHubCopilotChat/0.26.7"),
            ("X-Github-Api-Version", "2025-04-01"),
        ],
        body: None,
        timeout: TIMEOUT,
    };
    let answer: Answer = read(API, ask(host, API, &request, None)?)?;
    let present = |text: Option<String>| text.filter(|text| !text.is_empty());
    let reset_date = present(answer.quota_reset_date);
    let resets_at = present(answer.quota_reset_date_utc).or_else(|| reset_date.clone());
    let mut details = Vec::new();
    details.extend(reset_date.map(|date| detail("reset", "Quota reset", date)));

    let snapshots = answer.quota_snapshots.unwrap_or_default();
    let mut windows = Vec::new();
    for (id, label, snapshot) in [
        (
            "premium_interactions",
            "Premium requests",
            snapshots.premium_interactions,
        ),
        ("chat", "Chat credits", snapshots.chat),
        ("completions", "Inline completions", snapshots.completions),
    ] {
        let Some(snapshot) = snapshot.filter(|snapshot| {
            snapshot.unlimited != Some(true)
                && snapshot.has_quota != Some(false)
                && snapshot.entitlement != Some(0.0)
        }) else {
            continue;
        };
        if let Some(left) = snapshot.percent_remaining {
            let used = (100.0 - left).clamp(0.0, 100.0);
            windows.push(UsageWindow {
                tone: None,
                ..window(id, label, Some(used), resets_at.clone())
            });
        }
        if let ("premium_interactions", Some(left), Some(all)) =
            (id, snapshot.remaining, snapshot.entitlement)
        {
            let value = format!("{} / {all}", left.max(0.0));
            details.push(detail(
                "premium_remaining",
                "Premium requests remaining",
                value,
            ));
        }
    }
    Ok(AvailableUsageReport {
        plan_label: present(answer.copilot_plan),
        windows,
        balances: Some(Vec::new()),
        details: Some(details),
        observed_at: None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Copilot;
    use super::super::testing::Machine;
    use super::*;

    #[test]
    fn only_the_active_github_com_user_has_a_token() {
        for (hosts, token) in [
            (
                "github.com:\n    user: me\n    oauth_token: gho_one\n",
                Some("gho_one"),
            ),
            (
                "ghe.example.com:\n    oauth_token: ghe\n\"GitHub.com\": # mine\n    oauth_token: 'gho_two'\n",
                Some("gho_two"),
            ),
            ("ghe.example.com:\n    oauth_token: ghe\n", None),
            (
                "github.com:\n    users:\n        a:\n            oauth_token: gho_a\n        \"12\":\n            oauth_token: gho_12\n    user: 12\n    oauth_token: gho_old\n",
                Some("gho_12"),
            ),
            (
                "github.com:\n    user: b\n    users:\n        a:\n            oauth_token: gho_a\n        b:\n    oauth_token: gho_old\n",
                None,
            ),
            (
                "github.com:\n    users:\n        a:\n            oauth_token: gho_a\n",
                None,
            ),
            ("github.com:\n    oauth_token: \"with space\"\n", None),
            ("github.com: [", None),
            ("", None),
        ] {
            assert_eq!(gh_token(hosts).as_deref(), token, "{hosts}");
        }
    }

    #[test]
    fn the_login_is_that_of_the_host() {
        let mut machine = Machine::new();
        assert!(machine.accounts(Copilot).is_empty());
        machine.write(
            ".config/gh/hosts.yml",
            "github.com:\n    oauth_token: gho_file\n",
        );
        let file = json!([{"key": "default", "input": {
            "store": "file", "locator": machine.path(".config/gh/hosts.yml")}}]);
        assert_eq!(json!(machine.accounts(Copilot)), file);
        machine.set("GITHUB_TOKEN", "gho_env");
        let env = json!([{"key": "default", "input": {"store": "env", "locator": "GITHUB_TOKEN"}}]);
        assert_eq!(json!(machine.accounts(Copilot)), env);
        assert_eq!(json!(machine.session(Copilot, "copilot", "gpt-6")), env);
        assert_eq!(
            json!(machine.session(Copilot, "opencode", "github-copilot/gpt-6")),
            env
        );
        assert!(
            machine
                .session(Copilot, "opencode", "openai/gpt-6")
                .is_empty()
        );
        assert!(machine.session(Copilot, "codex", "").is_empty());
        // The key of a session of its own is not the host's.
        let home = machine.path("");
        let scope = json!({"kind": "session", "provider": "copilot",
            "env": {"GITHUB_TOKEN": "other", "HOME": home}});
        assert_eq!(json!(machine.accounts_of(Copilot, scope)), file);
    }

    #[test]
    fn quotas_become_windows() {
        let mut machine = Machine::new();
        machine.set("COPILOT_TOKEN", "gho_x").answers(
            200,
            json!({
                "copilot_plan": "individual_pro",
                "quota_reset_date": "2027-01-01",
                "quota_reset_date_utc": "2027-01-01T00:00:00.000Z",
                "quota_snapshots": {
                    "premium_interactions": {"has_quota": true, "entitlement": 300,
                        "remaining": -12, "percent_remaining": -4, "unlimited": false},
                    "chat": {"entitlement": 0, "percent_remaining": 100, "unlimited": true},
                    "completions": {"entitlement": 2000, "percent_remaining": 87.5},
                },
            }),
        );
        let at = "2027-01-01T00:00:00.000Z";
        let expected = json!({
            "status": "available",
            "planLabel": "individual_pro",
            "windows": [
                {"id": "premium_interactions", "label": "Premium requests", "usedPct": 100.0,
                 "remainingPct": 0.0, "resetsAt": at},
                {"id": "completions", "label": "Inline completions", "usedPct": 12.5,
                 "remainingPct": 87.5, "resetsAt": at},
            ],
            "balances": [],
            "details": [
                {"id": "reset", "label": "Quota reset", "value": "2027-01-01"},
                {"id": "premium_remaining", "label": "Premium requests remaining",
                 "value": "0 / 300"},
            ],
        });
        assert_eq!(machine.usage(Copilot), Ok(expected));
        let [(url, headers)] = &machine.requests()[..] else {
            panic!("one request");
        };
        assert_eq!(url, "https://api.github.com/copilot_internal/user");
        assert_eq!(headers["Authorization"], "token gho_x");
    }
}
