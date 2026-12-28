//! The ChatGPT usage of the logins of Codex, OpenCode and Pi (upstream
//! `plugins/codex-usage-source`).

use std::path::{Path, PathBuf};

use paseo_agent::providers::encode_uri_component;
use paseo_protocol::{
    AvailableUsageReport, OptionalNullable, UsageBalance, UsageBalanceUnit, UsageWindow,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost, claims, is_wrapper_launch};
use super::key_store::open_database;
use super::tone_from_used_pct;
use super::vendor::{
    Report, amount, balance, expired, get, number_of, tone_from_remaining, used_pct_of, window,
};
use crate::integrations::sha256_hex;
use crate::router::iso8601_utc_from_unix_ms;

const API: &str = "Codex usage API";
/// With one of these, Codex does not use the login of its home directory.
const ISOLATING_FLAGS: [&str; 9] = [
    "-c",
    "--config",
    "-p",
    "--profile",
    "--oss",
    "--local-provider",
    "--remote",
    "--remote-auth-token-env",
    "--startup-sign-out",
];

#[derive(Serialize, Deserialize)]
struct Input {
    route: Route,
}

/// Where a login lives. Its JSON names the accounts that tell no id, so it keeps upstream's form.
#[derive(Serialize, Deserialize)]
#[serde(tag = "store", rename_all = "kebab-case")]
enum Route {
    Codex {
        path: PathBuf,
    },
    Opencode {
        path: PathBuf,
    },
    Pi {
        path: PathBuf,
    },
    #[serde(rename_all = "camelCase")]
    OpencodeDb {
        path: PathBuf,
        credential_id: String,
    },
}

#[derive(Default)]
struct Login {
    token: String,
    account_id: Option<String>,
    id_token: Option<String>,
    expires_at_ms: Option<f64>,
}

impl Route {
    fn harness(&self) -> &'static str {
        match self {
            Self::Codex { .. } => "Codex",
            Self::Opencode { .. } | Self::OpencodeDb { .. } => "OpenCode",
            Self::Pi { .. } => "Pi",
        }
    }

    fn provider(&self) -> &'static str {
        match self {
            Self::Codex { .. } => "codex",
            Self::Opencode { .. } | Self::OpencodeDb { .. } => "opencode",
            Self::Pi { .. } => "pi",
        }
    }

    fn read(&self) -> Option<Login> {
        match self {
            Self::Codex { path } => {
                let file = read_json(path)?;
                let tokens = &file["tokens"];
                Some(Login {
                    token: present(&tokens["access_token"])?,
                    account_id: present(&tokens["account_id"]),
                    id_token: present(&tokens["id_token"]),
                    expires_at_ms: None,
                })
            }
            Self::Opencode { path } => oauth_login(&read_json(path)?["openai"]),
            Self::Pi { path } => oauth_login(&read_json(path)?["openai-codex"]),
            Self::OpencodeDb {
                path,
                credential_id,
            } => {
                let (id, login) = database_login(path)?;
                (id == *credential_id).then_some(login)
            }
        }
    }
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn present(value: &Value) -> Option<String> {
    let text = value.as_str().filter(|text| !text.is_empty());
    text.map(str::to_owned)
}

fn oauth_login(stored: &Value) -> Option<Login> {
    (stored["type"] == "oauth").then_some(())?;
    Some(Login {
        token: present(&stored["access"])?,
        account_id: present(&stored["accountId"]),
        id_token: None,
        expires_at_ms: stored["expires"].as_f64(),
    })
}

/// The OpenAI login that OpenCode 2 uses, which it keeps in its database and no longer in the
/// file. A login that came from the file has no active flag; the newest one of them counts.
fn database_login(path: &Path) -> Option<(String, Login)> {
    let (id, value): (String, String) = open_database(path)?
        .query_row(
            "SELECT id, value FROM credential \
             WHERE integration_id = 'openai' AND (active = 1 OR active IS NULL) \
             ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    let value: Value = serde_json::from_str(&value).ok()?;
    let account_id = present(&value["metadata"]["accountID"]);
    let login = oauth_login(&value)?;
    Some((
        id,
        Login {
            account_id,
            ..login
        },
    ))
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    let accounts = routes(host, scope).into_iter().filter_map(|route| {
        let login = route.read()?;
        let mut account = identity(&login, &route);
        account["harness"] = json!(route.harness());
        account["provider"] = json!(route.provider());
        account["input"] = json!(Input { route });
        Some(account)
    });
    accounts.collect()
}

fn routes(host: &dyn UsageHost, scope: &LoginScope) -> Vec<Route> {
    let codex = || {
        let own = scope
            .variable("CODEX_HOME")
            .map(|home| Path::new(home).join("auth.json"));
        let default = scope.home.as_ref();
        let default = default.map(|home| home.join(".codex").join("auth.json"));
        let mut paths: Vec<_> = own.into_iter().chain(default).collect();
        paths.dedup();
        if hides_local_login(scope) {
            paths.clear();
        }
        paths.into_iter().map(|path| Route::Codex { path })
    };
    let pi = |scope: &LoginScope| {
        let env = |key: &str| {
            let home = scope.home.as_ref().filter(|_| key == "HOME");
            home.and_then(|home| home.to_str().map(str::to_owned))
                .or_else(|| scope.variables.get(key).cloned())
        };
        let directory = paseo_agent::providers::pi_agent_dir(&env);
        directory.map(|directory| Route::Pi {
            path: directory.join("auth.json"),
        })
    };
    let openai = scope
        .model
        .as_deref()
        .filter(|model| !model.is_empty())
        .is_none_or(|model| model.starts_with("openai/"));
    match scope.provider.as_deref() {
        // The launch is that of Codex only.
        None => {
            let own = LoginScope::of_host(host);
            let others = opencode_route(&own).into_iter().chain(pi(&own));
            codex().chain(others).collect()
        }
        // An agent uses its own login only.
        Some("codex") => codex().take(1).collect(),
        Some("opencode") if openai => opencode_route(scope).into_iter().collect(),
        Some("pi") if openai => pi(scope).into_iter().collect(),
        Some(_) => Vec::new(),
    }
}

/// A login in the database replaces the one in the file, which OpenCode 2 no longer updates.
fn opencode_route(scope: &LoginScope) -> Option<Route> {
    let data = scope.variable("XDG_DATA_HOME").map(PathBuf::from);
    let data = data.or_else(|| Some(scope.home.as_ref()?.join(".local").join("share")))?;
    let directory = data.join("opencode");
    let path = directory.join(scope.variable("OPENCODE_DB").unwrap_or("opencode.db"));
    Some(match database_login(&path) {
        Some((credential_id, _)) => Route::OpencodeDb {
            path,
            credential_id,
        },
        None => Route::Opencode {
            path: directory.join("auth.json"),
        },
    })
}

/// Whether Codex signs in with something else than its `auth.json`. A plain `OPENAI_API_KEY` does
/// not make it do so.
fn hides_local_login(scope: &LoginScope) -> bool {
    is_wrapper_launch(scope.launch.as_ref(), "codex", &ISOLATING_FLAGS)
        || ["CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"]
            .iter()
            .filter_map(|name| scope.variable(name))
            .any(|value| !value.trim().is_empty())
}

/// The key and the label of the account. No token or email becomes a key.
fn identity(login: &Login, route: &Route) -> Value {
    let access = claims(&login.token);
    let id = claims(login.id_token.as_deref().unwrap_or_default());
    let auth = "https://api.openai.com/auth";
    let profile = "https://api.openai.com/profile";
    let key = login
        .account_id
        .clone()
        .or_else(|| present(&access[auth]["chatgpt_account_id"]))
        .or_else(|| present(&access["chatgpt_account_id"]))
        .or_else(|| present(&id[auth]["chatgpt_account_id"]))
        .unwrap_or_else(|| {
            let route = serde_json::to_string(route).unwrap_or_default();
            sha256_hex(route.as_bytes())
        });
    let mut account = json!({"key": key});
    let label = present(&access[profile]["email"])
        .or_else(|| present(&access["email"]))
        .or_else(|| present(&id[profile]["email"]))
        .or_else(|| present(&id["email"]));
    if let Some(label) = label {
        account["label"] = json!(label);
    }
    account
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let Input { route } = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let login = route.read().ok_or("Codex login store no longer exists")?;
    let expires_at = login.expires_at_ms.map(|at| at as i64);
    if let Some(at) = expires_at.filter(|at| *at <= host.now_ms()) {
        return Err(expired(at, Some(route.provider())));
    }
    let mut headers = vec![(
        "User-Agent",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
    )];
    if let Some(id) = &login.account_id {
        headers.push(("ChatGPT-Account-Id", id));
    }
    let url = "https://chatgpt.com/backend-api/wham/usage";
    let refreshed_by = Some(route.provider());
    let usage: Value = get(host, API, url, &login.token, &headers, refreshed_by)?;
    if !usage.is_object() {
        return Err(format!("The {API} returned an unexpected answer").into());
    }
    Ok(report(&usage))
}

fn report(usage: &Value) -> AvailableUsageReport {
    let mut windows = limit_windows(&usage["rate_limit"], None);
    for window in &mut windows {
        window.summary = Some(true);
    }
    let more = usage["additional_rate_limits"].as_array();
    for limit in more.into_iter().flatten() {
        let name = present(&limit["limit_name"]);
        // Without either, nothing tells the limit apart.
        let Some(id) = present(&limit["metered_feature"]).or_else(|| name.clone()) else {
            continue;
        };
        let scope = format!("limit:{}", encode_uri_component(&id));
        let label = name.unwrap_or(id);
        windows.extend(limit_windows(&limit["rate_limit"], Some((&scope, &label))));
    }
    let individual = &usage["spend_control"]["individual_limit"];
    windows.extend(individual_window(individual));
    let review = Some(("code_review", "Code review"));
    windows.extend(limit_windows(&usage["code_review_rate_limit"], review));

    let credits = reported(&usage["credits"]["balance"]);
    let credits = credits.map(|credits| UsageBalance {
        remaining: amount(Some(credits)),
        tone: Some(tone_from_remaining(Some(credits))),
        ..balance("credits", "Credits", "cr", UsageBalanceUnit::Credits)
    });
    AvailableUsageReport {
        plan_label: usage["plan_type"].as_str().map(str::to_owned),
        windows,
        balances: Some(
            credits
                .into_iter()
                .chain(individual_balance(individual))
                .collect(),
        ),
        details: Some(Vec::new()),
        observed_at: None,
    }
}

/// A number, which may come as a text. A blank one is not zero.
fn reported(value: &Value) -> Option<f64> {
    let blank = value.as_str().is_some_and(|text| text.trim().is_empty());
    number_of(value).filter(|_| !blank)
}

fn reset_time(value: &Value) -> Option<String> {
    reported(value).map(|seconds| iso8601_utc_from_unix_ms((seconds * 1000.0) as i64))
}

/// The windows of a limit, which `scope` names by its id and label.
fn limit_windows(limit: &Value, scope: Option<(&str, &str)>) -> Vec<UsageWindow> {
    [
        ("primary_window", "unknown_primary", "Primary limit"),
        ("secondary_window", "unknown_secondary", "Secondary limit"),
    ]
    .into_iter()
    .filter(|(slot, _, _)| limit[slot].is_object())
    .map(|(slot, id, label)| {
        let value = &limit[slot];
        let seconds = reported(&value["limit_window_seconds"]).filter(|seconds| *seconds > 0.0);
        // The slot says nothing about the length.
        let unknown = || (id.to_owned(), label.to_owned(), String::new());
        let (id, label, short_label) = seconds.map_or_else(unknown, period_name);
        let (id, label, short_label) = match scope {
            None => (id, label, short_label),
            Some((scope_id, scope_label)) => (
                format!("{scope_id}:{id}"),
                format!("{scope_label} · {label}"),
                format!("{scope_label} {short_label}").trim_end().to_owned(),
            ),
        };
        UsageWindow {
            short_label: Some(short_label),
            duration_seconds: seconds,
            ..window(
                id,
                label,
                reported(&value["used_percent"]),
                reset_time(&value["reset_at"]),
            )
        }
    })
    .collect()
}

/// Upstream `durationWindowName`: the id, the label and the short label.
fn period_name(seconds: f64) -> (String, String, String) {
    if seconds == 604_800.0 {
        return ("weekly".into(), "Weekly".into(), "wk".into());
    }
    let id = match seconds {
        18_000.0 => "five_hour".to_owned(),
        _ => format!("{seconds}s"),
    };
    let units = [
        (86_400.0, "day", "d"),
        (3600.0, "hour", "h"),
        (60.0, "minute", "m"),
    ];
    let whole = units.into_iter().find(|(size, _, _)| seconds % size == 0.0);
    let (size, name, short) = whole.unwrap_or((1.0, "second", "s"));
    let count = seconds / size;
    (id, format!("{count}-{name}"), format!("{count}{short}"))
}

fn individual_window(limit: &Value) -> Option<UsageWindow> {
    let remaining = reported(&limit["remaining_percent"]);
    let used = reported(&limit["used_percent"]).or_else(|| Some(100.0 - remaining?))?;
    let window = window(
        "individual_limit",
        "Individual spend limit",
        Some(used),
        reset_time(&limit["reset_at"]),
    );
    Some(UsageWindow {
        summary: Some(true),
        remaining_pct: remaining.map_or(window.remaining_pct, OptionalNullable::Value),
        ..window
    })
}

/// The amounts behind the individual limit, whose percentage is rounded. Without a known unit,
/// nothing says what they are.
fn individual_balance(limit: &Value) -> Option<UsageBalance> {
    let unit = limit["unit"].as_str()?.trim().to_ascii_lowercase();
    let (id, label, unit) = match unit.as_str() {
        "credit" | "credits" => (
            "individual_limit_credits",
            "Spend credits",
            UsageBalanceUnit::Credits,
        ),
        "usd" => ("individual_limit_usd", "Spend limit", UsageBalanceUnit::Usd),
        _ => return None,
    };
    let (used, cap) = (reported(&limit["used"]), reported(&limit["limit"]));
    let left = || Some((cap? - used?).max(0.0));
    let remaining = reported(&limit["remaining"]).or_else(left);
    used.or(cap).or(remaining)?;
    Some(UsageBalance {
        used: amount(used),
        remaining: amount(remaining),
        limit: amount(cap),
        tone: Some(tone_from_used_pct(used_pct_of(used, cap))),
        ..balance(id, label, "spend", unit)
    })
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Codex;
    use super::super::testing::{Machine, NOW};
    use super::*;
    use crate::services::workspace::cursor::base64url_encode;

    fn auth(token: &str, account: Option<&str>) -> String {
        json!({"tokens": {"access_token": token, "account_id": account}}).to_string()
    }

    fn token(claims: Value) -> String {
        format!("h.{}.s", base64url_encode(claims.to_string().as_bytes()))
    }

    fn keys(accounts: &[Value]) -> Vec<&str> {
        let keys = accounts.iter().map(|account| account["key"].as_str());
        keys.map(Option::unwrap).collect()
    }

    #[test]
    fn the_host_has_the_logins_of_codex_opencode_and_pi() {
        let mut machine = Machine::new();
        assert!(machine.accounts(Codex).is_empty());
        machine.write(".codex/auth.json", &auth("t1", Some("default")));
        machine.write("work/auth.json", &auth("t2", Some("work")));
        let oauth = |id: &str| json!({"type": "oauth", "access": "t", "accountId": id});
        machine.write(
            ".local/share/opencode/auth.json",
            &json!({"openai": oauth("open")}).to_string(),
        );
        machine.write(
            ".pi/agent/auth.json",
            &json!({"openai-codex": oauth("pi")}).to_string(),
        );
        let work = machine.path("work");
        machine.set("CODEX_HOME", &work);
        let accounts = machine.accounts(Codex);
        assert_eq!(keys(&accounts), ["work", "default", "open", "pi"]);
        let harness = |at: usize| (&accounts[at]["harness"], &accounts[at]["provider"]);
        assert_eq!(harness(0), (&json!("Codex"), &json!("codex")));
        assert_eq!(harness(2), (&json!("OpenCode"), &json!("opencode")));
        assert_eq!(harness(3), (&json!("Pi"), &json!("pi")));

        let of = |provider: &str, model: &str| {
            let accounts = machine.session(Codex, provider, model);
            keys(&accounts).join(",")
        };
        assert_eq!(of("codex", "gpt-6"), "work");
        assert_eq!(of("opencode", "openai/gpt-6"), "open");
        assert_eq!(of("pi", ""), "pi");
        assert_eq!(of("pi", "anthropic/claude"), "");
        assert_eq!(of("claude", ""), "");
        machine.set("OPENAI_API_KEY", "key");
        assert_eq!(keys(&machine.accounts(Codex)).len(), 4);
        machine.set("CODEX_API_KEY", "key");
        assert_eq!(keys(&machine.accounts(Codex)), ["open", "pi"]);
    }

    #[test]
    fn the_launch_of_codex_does_not_move_the_other_logins() {
        let machine = Machine::new();
        machine.write("work/auth.json", &auth("t", Some("work")));
        let pi = json!({"openai-codex": {"type": "oauth", "access": "t", "accountId": "pi"}});
        machine.write(".pi/agent/auth.json", &pi.to_string());
        let env = json!({"HOME": machine.path("other"), "CODEX_HOME": machine.path("work")});
        let accounts = |command: &str| {
            let launch = json!({"command": command, "args": [], "env": env});
            let accounts = machine.accounts_of(Codex, json!({"kind": "global", "launch": launch}));
            keys(&accounts).join(",")
        };
        assert_eq!(accounts("codex"), "work,pi");
        assert_eq!(accounts("codex-proxy"), "pi");
    }

    #[test]
    fn a_launch_of_its_own_decides_the_login() {
        let machine = Machine::new();
        machine.write(".codex/auth.json", &auth("t1", Some("default")));
        machine.write("work/auth.json", &auth("t2", Some("work")));
        let (home, work) = (machine.path(""), machine.path("work"));
        for (command, args, mut env, account) in [
            ("codex", vec!["--search"], json!({}), "default"),
            ("/opt/codex", vec![], json!({"CODEX_HOME": work}), "work"),
            ("/opt/codex-proxy", vec![], json!({"CODEX_HOME": work}), ""),
            ("codex", vec!["--profile", "work"], json!({}), ""),
            ("codex", vec![], json!({"OPENAI_BASE_URL": "https://x"}), ""),
        ] {
            env["HOME"] = json!(home);
            let scope = json!({"kind": "session", "provider": "codex", "env": {"HOME": home},
                "launch": {"command": command, "args": args, "env": env}});
            let accounts = machine.accounts_of(Codex, scope);
            assert_eq!(keys(&accounts).join(","), account, "{command} {args:?}");
        }
    }

    #[test]
    fn an_account_without_an_id_is_known_by_its_token_or_its_file() {
        let machine = Machine::new();
        let account = |content: &str| {
            machine.write(".codex/auth.json", content);
            machine.accounts(Codex).remove(0)
        };
        let ids = json!({"https://api.openai.com/auth": {"chatgpt_account_id": "work-id"}});
        assert_eq!(account(&auth(&token(ids), None))["key"], "work-id");
        let path = machine.path(".codex/auth.json");
        let route = json!({"store": "codex", "path": path}).to_string();
        let opaque = account(&auth("opaque", None));
        assert_eq!(opaque["key"], sha256_hex(route.as_bytes()));
        assert_eq!(opaque.get("label"), None);
        let id_token = token(json!({"email": "id@example.test"}));
        let tokens = json!({"access_token": "opaque", "id_token": id_token, "account_id": "a"});
        let labelled = account(&json!({"tokens": tokens}).to_string());
        assert_eq!(labelled["label"], "id@example.test");
    }

    #[test]
    fn a_login_in_the_opencode_database_replaces_the_file() {
        let mut machine = Machine::new();
        let old = json!({"type": "oauth", "access": "old", "expires": 500});
        machine.write(
            ".local/share/opencode/auth.json",
            &json!({"openai": old}).to_string(),
        );
        let path = machine
            .home
            .path()
            .join(".local/share/opencode/opencode.db");
        let database = rusqlite::Connection::open(&path).unwrap();
        database
            .execute_batch(
                "CREATE TABLE credential (id TEXT PRIMARY KEY, integration_id TEXT, value TEXT, \
                 active INTEGER, time_created INTEGER)",
            )
            .unwrap();
        let session = |machine: &Machine| machine.session(Codex, "opencode", "openai/gpt-6");
        assert_eq!(session(&machine)[0]["input"]["route"]["store"], "opencode");
        for (id, active, created) in [("a", Some(1), 1), ("b", Some(0), 3), ("c", None, 2)] {
            let value = json!({"type": "oauth", "access": format!("token-{id}"),
                "expires": (NOW + 1) * 1000, "metadata": {"accountID": format!("account-{id}")}});
            let row = rusqlite::params![id, value.to_string(), active, created];
            let insert = "INSERT INTO credential VALUES (?1, 'openai', ?2, ?3, ?4)";
            database.execute(insert, row).unwrap();
        }
        let accounts = session(&machine);
        assert_eq!(keys(&accounts), ["account-a"]);
        let route = json!({"store": "opencode-db", "path": path, "credentialId": "a"});
        assert_eq!(accounts[0]["input"], json!({"route": route}));
        machine.answers(200, json!({}));
        Codex
            .fetch_on(&machine, accounts[0]["input"].clone())
            .unwrap();
        let (_, headers) = machine.requests().remove(0);
        assert_eq!(headers["Authorization"], "Bearer token-a");
        assert_eq!(headers["ChatGPT-Account-Id"], "account-a");

        let switch = "UPDATE credential SET active = id = 'b'";
        database.execute(switch, []).unwrap();
        assert_eq!(keys(&session(&machine)), ["account-b"]);
        let gone = Codex.fetch_on(&machine, accounts[0]["input"].clone());
        assert_eq!(gone.unwrap_err(), "Codex login store no longer exists");
    }

    #[test]
    fn a_refused_or_expired_login_names_who_renews_it() {
        let mut machine = Machine::new();
        machine.write(".codex/auth.json", &auth("t", None));
        machine.answers(403, json!(null));
        let rejected = json!({"kind": "rejected", "status": 403, "refreshedBy": "codex"});
        assert_eq!(machine.usage(Codex).unwrap()["problem"], rejected);
        machine.answers(500, json!(null));
        assert!(machine.usage(Codex).unwrap_err().ends_with("returned 500"));
        machine.requests();

        let old = json!({"type": "oauth", "access": "old", "expires": NOW * 1000});
        machine.write("pi/auth.json", &json!({"openai-codex": old}).to_string());
        machine.set("PI_CODING_AGENT_DIR", "~/pi");
        let account = machine.session(Codex, "pi", "").remove(0);
        let report = Codex.fetch_on(&machine, account["input"].clone()).unwrap();
        let expired = json!({"kind": "expired", "expiresAt": "2027-01-15T08:00:00.000Z",
            "refreshedBy": "pi"});
        assert_eq!(report["problem"], expired);
        assert!(machine.requests().is_empty());
    }

    #[test]
    fn each_window_is_named_by_its_length() {
        let report = report(&json!({
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {"used_percent": "96", "limit_window_seconds": 604800,
                    "reset_at": 1_800_000_000},
                "secondary_window": {"used_percent": null, "limit_window_seconds": " "},
            },
            "additional_rate_limits": [
                {"limit_name": "Spark", "metered_feature": "codex/spark",
                 "rate_limit": {"primary_window": {"used_percent": 0, "limit_window_seconds": 18000}}},
                {"rate_limit": {"primary_window": {"used_percent": 5}}},
                {"metered_feature": "x", "rate_limit": null},
            ],
            "code_review_rate_limit": {"primary_window": {"used_percent": 3}},
        }));
        let windows = serde_json::to_value(&report.windows).unwrap();
        let expected = json!([
            {"id": "weekly", "label": "Weekly", "shortLabel": "wk", "summary": true,
             "usedPct": 96.0, "remainingPct": 4.0, "resetsAt": "2027-01-15T08:00:00.000Z",
             "durationSeconds": 604800.0, "tone": "danger"},
            {"id": "unknown_secondary", "label": "Secondary limit", "shortLabel": "",
             "summary": true, "usedPct": null, "remainingPct": null, "resetsAt": null,
             "tone": "default"},
            {"id": "limit:codex%2Fspark:five_hour", "label": "Spark · 5-hour",
             "shortLabel": "Spark 5h", "usedPct": 0.0, "remainingPct": 100.0, "resetsAt": null,
             "durationSeconds": 18000.0, "tone": "ok"},
            {"id": "code_review:unknown_primary", "label": "Code review · Primary limit",
             "shortLabel": "Code review", "usedPct": 3.0, "remainingPct": 97.0,
             "resetsAt": null, "tone": "ok"},
        ]);
        assert_eq!(windows, expected);
        assert_eq!(report.plan_label.as_deref(), Some("pro"));
        assert_eq!(report.balances, Some(Vec::new()));
        for (seconds, name) in [
            (86_400.0, ("86400s", "1-day", "1d")),
            (7200.0, ("7200s", "2-hour", "2h")),
            (90.0, ("90s", "90-second", "90s")),
        ] {
            let (id, label, short) = period_name(seconds);
            assert_eq!((id.as_str(), label.as_str(), short.as_str()), name);
        }
    }

    #[test]
    fn the_individual_limit_has_a_window_and_a_balance() {
        let read = |limit: Value| {
            let report = report(&json!({
                "credits": {"balance": "0"},
                "spend_control": {"individual_limit": limit},
            }));
            let balances = serde_json::to_value(&report.balances.unwrap()[1..]).unwrap();
            (serde_json::to_value(&report.windows).unwrap(), balances)
        };
        let (windows, balances) = read(json!({"unit": "Credits", "limit": "2500", "used": 2000,
            "remaining_percent": 20, "reset_at": 1_800_000_000}));
        assert_eq!(
            windows,
            json!([{"id": "individual_limit", "label": "Individual spend limit", "summary": true,
                "usedPct": 80.0, "remainingPct": 20.0, "resetsAt": "2027-01-15T08:00:00.000Z",
                "tone": "warning"}])
        );
        assert_eq!(
            balances,
            json!([{"id": "individual_limit_credits", "label": "Spend credits",
                "shortLabel": "spend", "used": 2000.0, "remaining": 500.0, "limit": 2500.0,
                "unit": "credits", "tone": "warning"}])
        );
        let (windows, balances) = read(json!({"unit": "usd", "limit": 40, "used": "?"}));
        assert_eq!(windows, json!([]));
        assert_eq!(
            balances,
            json!([{"id": "individual_limit_usd", "label": "Spend limit", "shortLabel": "spend",
                "limit": 40.0, "unit": "usd", "tone": "default"}])
        );
        for limit in [
            json!({"unit": "usd", "used_percent": 5}),
            json!({"used": 5, "limit": 10}),
            json!(null),
        ] {
            assert_eq!(read(limit).1, json!([]));
        }
        let credits = report(&json!({"credits": {"balance": "0"}}))
            .balances
            .unwrap();
        let expected = json!([{"id": "credits", "label": "Credits", "shortLabel": "cr",
            "remaining": 0.0, "unit": "credits", "tone": "danger"}]);
        assert_eq!(serde_json::to_value(credits).unwrap(), expected);
    }
}
