//! The plan usage of the logins of Cursor and its CLI (upstream `plugins/cursor-usage-source`).

use std::path::{Path, PathBuf};

use paseo_protocol::{
    AvailableUsageReport, OptionalNullable, UsageBalance, UsageBalanceUnit, UsageWindow,
};
use rusqlite::types::ValueRef;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost, claims};
use super::key_store::open_database;
use super::tone_from_used_pct;
use super::vendor::{
    Report, TIMEOUT, amount, ask, balance, number, number_in, read, text, used_pct_of, window,
};
use crate::integrations::{UsageRequest, sha256_hex};
use crate::router::iso8601_utc_from_unix_ms;
use crate::services::workspace::iso8601_to_unix_ms;

const API: &str = "Cursor usage API";
const URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
/// Where the CLI keeps its login on macOS.
const KEYCHAIN_SERVICE: &str = "cursor-access-token";
const KEYCHAIN_ACCOUNT: &str = "cursor-user";
/// What only Cursor itself can decrypt.
const ENCRYPTED_PREFIX: &str = "cursor-safe-storage:";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Input {
    store: Store,
    locator: String,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Store {
    Env,
    File,
    Sqlite,
    Keychain,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    plan_usage: Option<PlanUsage>,
    #[serde(default, deserialize_with = "text")]
    billing_cycle_end: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PlanUsage {
    #[serde(deserialize_with = "number")]
    total_spend: Option<f64>,
    #[serde(deserialize_with = "number")]
    remaining: Option<f64>,
    #[serde(deserialize_with = "number")]
    limit: Option<f64>,
    #[serde(deserialize_with = "number")]
    total_percent_used: Option<f64>,
    #[serde(deserialize_with = "number")]
    auto_percent_used: Option<f64>,
    #[serde(deserialize_with = "number")]
    api_percent_used: Option<f64>,
}

impl Input {
    fn path(store: Store, path: &Path) -> Self {
        Self {
            store,
            locator: path.to_string_lossy().into_owned(),
        }
    }

    fn keychain() -> Self {
        Self {
            store: Store::Keychain,
            locator: KEYCHAIN_SERVICE.to_owned(),
        }
    }

    fn token(&self, host: &dyn UsageHost) -> Option<String> {
        let path = Path::new(&self.locator);
        match self.store {
            Store::Env => usable(&host.variables().remove(&self.locator)?),
            Store::File => auth_token(&std::fs::read_to_string(path).ok()?),
            Store::Sqlite => {
                let database = open_database(path)?;
                let value = |key: &str| {
                    let query = "SELECT value FROM ItemTable WHERE key = ?1";
                    let read = |row: &rusqlite::Row| {
                        Ok(match row.get_ref(0)? {
                            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                                Some(String::from_utf8_lossy(bytes).into_owned())
                            }
                            _ => None,
                        })
                    };
                    database.query_row(query, [key], read).ok().flatten()
                };
                value("cursorAuth/accessToken")
                    .and_then(|token| usable(&token))
                    // Older versions.
                    .or_else(|| auth_token(&value("cursorAuthStatus")?))
            }
            Store::Keychain if host.os() == "macos" => {
                usable(&host.read_keyring(&self.locator, KEYCHAIN_ACCOUNT)?)
            }
            Store::Keychain => None,
        }
    }

    /// Joins the logins of one user, and keeps those of another apart.
    fn account(&self, token: &str) -> Value {
        let user = claims(token)["sub"].as_str().map(str::to_owned);
        let key = match user.filter(|user| !user.is_empty()) {
            Some(user) => format!("account-{}", sha256_hex(user.as_bytes())),
            None => {
                let input = serde_json::to_string(self).unwrap_or_default();
                format!("store-{}", sha256_hex(input.as_bytes()))
            }
        };
        json!({"key": key, "input": self})
    }
}

fn usable(token: &str) -> Option<String> {
    let token = token.trim();
    (!token.is_empty() && !token.starts_with(ENCRYPTED_PREFIX)).then(|| token.to_owned())
}

fn auth_token(text: &str) -> Option<String> {
    let auth: Value = serde_json::from_str(text).ok()?;
    usable(auth["accessToken"].as_str()?)
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    let stores = match scope.provider.as_deref() {
        None => host_stores(host, &LoginScope::of_host(host)),
        Some("cursor") => cli_store(host, scope).into_iter().collect(),
        Some(_) => Vec::new(),
    };
    let mut seen = Vec::new();
    let accounts = stores.into_iter().filter_map(|input| {
        let token = input.token(host)?;
        if seen.contains(&token) {
            return None;
        }
        let account = input.account(&token);
        seen.push(token);
        Some(account)
    });
    accounts.collect()
}

fn app_data(host: &dyn UsageHost, scope: &LoginScope) -> Option<PathBuf> {
    let configured = scope.variable("APPDATA").map(PathBuf::from);
    configured.or_else(|| {
        let home = scope.home.as_ref().filter(|_| host.os() == "windows")?;
        Some(home.join("AppData").join("Roaming"))
    })
}

fn host_stores(host: &dyn UsageHost, scope: &LoginScope) -> Vec<Input> {
    let app_data = app_data(host, scope);
    let xdg = scope.variable("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = |path: &str| scope.home.as_ref().map(|home| home.join(path));
    let library = home("Library").map(|library| library.join("Application Support"));

    let mut stores: Vec<_> = ["CURSOR_ACCESS_TOKEN", "CURSOR_TOKEN"]
        .into_iter()
        .map(|name| Input {
            store: Store::Env,
            locator: name.to_owned(),
        })
        .collect();
    let state = |directory: PathBuf| {
        let directory = directory.join("Cursor").join("User").join("globalStorage");
        Input::path(Store::Sqlite, &directory.join("state.vscdb"))
    };
    let configs = [app_data.clone(), library, xdg.clone(), home(".config")];
    stores.extend(configs.into_iter().flatten().map(state));
    let auth = |directory: PathBuf| Input::path(Store::File, &directory.join("auth.json"));
    let directories = [
        app_data.map(|directory| directory.join("Cursor")),
        xdg.map(|directory| directory.join("cursor")),
        home(".config").map(|directory| directory.join("cursor")),
        home(".cursor").filter(|_| host.os() == "macos"),
    ];
    stores.extend(directories.into_iter().flatten().map(auth));
    stores.push(Input::keychain());
    stores
}

/// The one login that `cursor-agent` uses. One in its environment cannot be read again.
fn cli_store(host: &dyn UsageHost, scope: &LoginScope) -> Option<Input> {
    let store = scope.variable("AGENT_CLI_CREDENTIAL_STORE");
    if ["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"]
        .iter()
        .any(|name| scope.variable(name).is_some())
        || store == Some("memory")
    {
        return None;
    }
    let directory = match host.os() {
        "macos" if store != Some("file") => return Some(Input::keychain()),
        "macos" => scope.home.as_ref()?.join(".cursor"),
        "windows" => app_data(host, scope)?.join("Cursor"),
        _ => match scope.variable("XDG_CONFIG_HOME") {
            Some(config) => Path::new(config).join("cursor"),
            None => scope.home.as_ref()?.join(".config").join("cursor"),
        },
    };
    Some(Input::path(Store::File, &directory.join("auth.json")))
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let input: Input = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let token = input
        .token(host)
        .ok_or("Cursor login store no longer exists")?;
    let authorization = format!("Bearer {token}");
    let request = UsageRequest {
        url: URL,
        headers: &[
            ("Authorization", &authorization),
            ("Content-Type", "application/json"),
            ("Connect-Protocol-Version", "1"),
        ],
        body: Some("{}"),
        timeout: TIMEOUT,
    };
    let answer: Answer = read(API, ask(host, API, &request, None)?)?;
    let resets_at = answer.billing_cycle_end.as_deref().and_then(cycle_time);
    let Some(plan) = answer.plan_usage else {
        return Ok(report(Vec::new(), Vec::new()));
    };
    // The amounts include bonus credits. Only the percentages measure the quota.
    let windows: Vec<_> = [
        ("plan_usage", "Total", plan.total_percent_used),
        ("cursor_usage", "Cursor", plan.auto_percent_used),
        ("third_party_usage", "Third Party", plan.api_percent_used),
    ]
    .into_iter()
    .filter(|(_, _, used)| used.is_some())
    .map(|(id, label, used)| UsageWindow {
        summary: (id == "plan_usage").then_some(true),
        ..window(id, label, used, resets_at.clone())
    })
    .collect();
    if !windows.is_empty() {
        return Ok(report(windows, Vec::new()));
    }
    let dollars = |cents: Option<f64>| cents.map(|cents| cents / 100.0);
    let (used, limit) = (dollars(plan.total_spend), dollars(plan.limit));
    let spend = UsageBalance {
        used: amount(used),
        remaining: amount(dollars(plan.remaining)),
        limit: amount(limit),
        resets_at: resets_at.map_or(OptionalNullable::Null, OptionalNullable::Value),
        tone: Some(tone_from_used_pct(used_pct_of(used, limit))),
        // The dollar amounts already say what the balance is.
        ..balance("plan_usage", "Plan usage", "", UsageBalanceUnit::Usd)
    };
    Ok(report(Vec::new(), vec![spend]))
}

fn report(windows: Vec<UsageWindow>, balances: Vec<UsageBalance>) -> AvailableUsageReport {
    AvailableUsageReport {
        windows,
        balances: Some(balances),
        details: Some(Vec::new()),
        ..AvailableUsageReport::default()
    }
}

/// A date, or a number of seconds or milliseconds.
fn cycle_time(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let ms = match number_in(value) {
        Some(seconds) if seconds.abs() < 10_000_000_000.0 => (seconds * 1000.0) as i64,
        Some(ms) => ms as i64,
        None => iso8601_to_unix_ms(value)?,
    };
    Some(iso8601_utc_from_unix_ms(ms))
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Cursor;
    use super::super::testing::Machine;
    use super::*;
    use crate::services::workspace::cursor::base64url_encode;

    fn token(user: &str, session: u32) -> String {
        let claims = json!({"sub": user, "session": session}).to_string();
        format!("h.{}.s", base64url_encode(claims.as_bytes()))
    }

    fn auth(token: &str) -> String {
        json!({"accessToken": token}).to_string()
    }

    fn stores(accounts: &[Value]) -> Vec<&str> {
        let stores = accounts
            .iter()
            .map(|account| account["input"]["store"].as_str());
        stores.map(Option::unwrap).collect()
    }

    fn write_state(machine: &Machine, rows: &[(&str, &str)]) {
        let directory = "Library/Application Support/Cursor/User/globalStorage";
        machine.write(&format!("{directory}/x"), "");
        let path = machine.home.path().join(directory).join("state.vscdb");
        let database = rusqlite::Connection::open(path).unwrap();
        let create = "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE, value BLOB);
             DELETE FROM ItemTable;";
        database.execute_batch(create).unwrap();
        for (key, value) in rows {
            let insert = "INSERT INTO ItemTable VALUES (?1, ?2)";
            database.execute(insert, [key, value]).unwrap();
        }
    }

    #[test]
    fn every_store_of_the_host_is_read_once_per_token() {
        let mut machine = Machine::new();
        assert!(machine.accounts(Cursor).is_empty());
        let alice = token("alice", 1);
        write_state(&machine, &[("cursorAuth/accessToken", &alice)]);
        machine.write(".config/cursor/auth.json", &auth(&alice));
        machine.write(".cursor/auth.json", &auth(&token("alice", 2)));
        let keychain = (KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        machine.keyring.insert(keychain, "opaque".into());
        machine.set("CURSOR_TOKEN", &token("bob", 1));
        let accounts = machine.accounts(Cursor);
        assert_eq!(stores(&accounts), ["env", "sqlite", "file", "keychain"]);
        let key = |at: usize| accounts[at]["key"].as_str().unwrap();
        assert_eq!(key(1), key(2));
        assert_ne!(key(0), key(1));
        assert!(key(0).starts_with("account-") && key(3).starts_with("store-"));
        machine.os = "linux";
        assert_eq!(stores(&machine.accounts(Cursor)), ["env", "sqlite"]);
    }

    #[test]
    fn the_database_of_cursor_has_three_shapes() {
        let machine = Machine::new();
        let found = |rows: &[(&str, &str)]| {
            write_state(&machine, rows);
            machine.accounts(Cursor).len()
        };
        let encrypted = ("cursorAuth/accessToken", "cursor-safe-storage:v1:abc");
        let legacy = auth("legacy");
        assert_eq!(found(&[encrypted]), 0);
        assert_eq!(found(&[encrypted, ("cursorAuthStatus", &legacy)]), 1);
        assert_eq!(found(&[("cursorAuthStatus", "{")]), 0);
        assert_eq!(found(&[]), 0);
    }

    #[test]
    fn an_agent_uses_the_login_of_the_cli() {
        let mut machine = Machine::new();
        let keychain = (KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        machine.keyring.insert(keychain, "keychain".into());
        machine.write(".cursor/auth.json", &auth("mac"));
        machine.write(".config/cursor/auth.json", &auth("linux"));
        machine.write("AppData/Roaming/Cursor/auth.json", &auth("windows"));
        let locator = |machine: &Machine| {
            let accounts = machine.session(Cursor, "cursor", "");
            let locator = accounts.first()?["input"]["locator"].as_str()?;
            Some(locator.to_owned())
        };
        assert_eq!(locator(&machine).as_deref(), Some(KEYCHAIN_SERVICE));
        machine.set("AGENT_CLI_CREDENTIAL_STORE", "file");
        assert_eq!(locator(&machine), Some(machine.path(".cursor/auth.json")));
        machine.os = "linux";
        let linux = machine.path(".config/cursor/auth.json");
        assert_eq!(locator(&machine), Some(linux));
        machine.os = "windows";
        let windows = machine.path("AppData/Roaming/Cursor/auth.json");
        assert_eq!(locator(&machine), Some(windows));
        machine.set("AGENT_CLI_CREDENTIAL_STORE", "memory");
        assert_eq!(locator(&machine), None);
        machine.variables.clear();
        machine.set("CURSOR_API_KEY", "key");
        assert_eq!(locator(&machine), None);
        assert!(machine.session(Cursor, "opencode", "cursor/x").is_empty());
    }

    #[test]
    fn percentages_come_before_amounts() {
        let mut machine = Machine::new();
        machine.set("CURSOR_ACCESS_TOKEN", "key").answers(
            200,
            json!({"billingCycleEnd": "1800000000000", "planUsage": {
                "totalSpend": 2500, "limit": 2000, "totalPercentUsed": 71.5,
                "autoPercentUsed": 0, "apiPercentUsed": null}}),
        );
        let at = "2027-01-15T08:00:00.000Z";
        let report = machine.usage(Cursor).unwrap();
        let expected = json!([
            {"id": "plan_usage", "label": "Total", "summary": true, "usedPct": 71.5,
             "remainingPct": 28.5, "resetsAt": at, "tone": "warning"},
            {"id": "cursor_usage", "label": "Cursor", "usedPct": 0.0, "remainingPct": 100.0,
             "resetsAt": at, "tone": "ok"},
        ]);
        assert_eq!(report["windows"], expected);
        assert_eq!(report["balances"], json!([]));
        let (url, headers) = machine.requests().remove(0);
        assert_eq!(
            (url.as_str(), headers["Authorization"].as_str()),
            (URL, "Bearer key")
        );

        machine.answers(
            200,
            json!({"billingCycleEnd": 1_800_000_000, "planUsage": {
                "totalSpend": "1950", "remaining": 50, "limit": 2000}}),
        );
        let report = machine.usage(Cursor).unwrap();
        let expected = json!([{"id": "plan_usage", "label": "Plan usage", "shortLabel": "",
            "used": 19.5, "remaining": 0.5, "limit": 20.0, "unit": "usd", "resetsAt": at,
            "tone": "danger"}]);
        assert_eq!(report["balances"], expected);
        machine.answers(200, json!({}));
        let report = machine.usage(Cursor).unwrap();
        assert_eq!(
            (&report["windows"], &report["balances"]),
            (&json!([]), &json!([]))
        );
        for (date, expected) in [
            ("2027-01-15T08:00:00Z", Some(at)),
            (" ", None),
            ("soon", None),
        ] {
            assert_eq!(cycle_time(date).as_deref(), expected);
        }
    }
}
