//! The coding limits of the host's Kimi login (upstream `plugins/kimi-usage-source`).

use std::collections::HashSet;

use paseo_protocol::{AvailableUsageReport, UsageWindow};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::key_store::{KeyStore, host_keys};
use super::vendor::{Report, expired, get, number_in, number_of, text_of, window};
use crate::integrations::sha256_hex;

const API: &str = "Kimi usage API";
const PROVIDER: &str = "kimi";
const MODEL_PROVIDERS: [&str; 2] = ["kimi-for-coding", "kimi"];
const BASE_URL: &str = "https://api.kimi.com/coding/v1";
/// The host that signs in and the API of each deployment of the Kimi CLI.
const DEPLOYMENTS: [(&str, &str); 2] = [
    ("https://auth.kimi.com", BASE_URL),
    ("https://auth.kimi.ai", "https://api.kimi.ai/coding/v1"),
];

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if !scope.runs(PROVIDER, &MODEL_PROVIDERS) {
        return json!([]);
    }
    let store = host_keys(host, scope, &["KIMI_TOKEN", "KIMI_API_KEY"])
        .into_iter()
        .next()
        .or_else(|| file_store(scope));
    store.as_ref().map(KeyStore::account).into_iter().collect()
}

/// The login file with the latest expiry, as a login to another deployment leaves a dead one
/// behind. The legacy home only counts without a login in the current one.
fn file_store(scope: &LoginScope) -> Option<KeyStore> {
    let home = scope.home.as_deref()?;
    let current = scope.variable("KIMI_CODE_HOME").map(Into::into);
    let homes = [
        current.unwrap_or_else(|| home.join(".kimi-code")),
        home.join(".kimi"),
    ];
    homes.iter().find_map(|home| {
        let mut found: Option<(f64, KeyStore)> = None;
        for (auth_host, base_url) in DEPLOYMENTS {
            let name = format!("{}.json", credential_slot(auth_host, base_url));
            let mut store = KeyStore::file("file", &home.join("credentials").join(name));
            store.base_url = Some(base_url.to_owned());
            let Some((_, expires_at)) = read_file(&store.locator) else {
                continue;
            };
            let expires_at = expires_at.unwrap_or(f64::INFINITY);
            if found
                .as_ref()
                .is_none_or(|(latest, _)| expires_at > *latest)
            {
                found = Some((expires_at, store));
            }
        }
        found.map(|(_, store)| store)
    })
}

/// The Kimi CLI's `resolveKimiCodeOAuthKey`.
fn credential_slot(auth_host: &str, base_url: &str) -> String {
    if base_url == BASE_URL {
        return "kimi-code".to_owned();
    }
    let deployment = json!({"oauthHost": auth_host, "baseUrl": base_url}).to_string();
    format!("kimi-code-env-{}", &sha256_hex(deployment.as_bytes())[..16])
}

/// The access token and when it expires, in seconds.
fn read_file(path: &str) -> Option<(String, Option<f64>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let credentials: Value = serde_json::from_str(&text).ok()?;
    let token = credentials["access_token"].as_str()?;
    (!token.is_empty()).then(|| (token.to_owned(), number_of(&credentials["expires_at"])))
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let store = KeyStore::parse(input)?;
    let credentials = match store.store.as_str() {
        "env" => store.token(host, |_| None).map(|token| (token, None)),
        _ => read_file(&store.locator),
    };
    let (token, expires_at) = credentials.ok_or("Kimi login store no longer exists")?;
    // The CLI renews its own login; reading never competes with it.
    let expires_at = expires_at.map(|seconds| (seconds * 1000.0) as i64);
    if let Some(at) = expires_at.filter(|at| *at <= host.now_ms()) {
        return Err(expired(at, Some(PROVIDER)));
    }
    let base_url = store.base_url.as_deref().unwrap_or(BASE_URL);
    let answer: Value = get(host, API, &format!("{base_url}/usages"), &token, &[], None)?;
    if !answer.is_object() {
        return Err(format!("The {API} returned an unexpected answer").into());
    }
    Ok(AvailableUsageReport {
        windows: windows(&answer),
        balances: Some(Vec::new()),
        details: Some(Vec::new()),
        ..AvailableUsageReport::default()
    })
}

fn windows(answer: &Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |id: String, label: String, fields: &Value| {
        let mut unique = id.clone();
        let mut suffix = 2;
        while !seen.insert(unique.clone()) {
            unique = format!("{id}_{suffix}");
            suffix += 1;
        }
        windows.push(window(unique, label, used_pct(fields), reset_time(fields)));
    };
    let usage = &answer["usage"];
    if has_usage(usage) {
        // It tells no period unless it says so.
        let label = label_of(usage)
            .or_else(|| duration_label(duration_of(&usage["duration"])?, &text(usage, "timeUnit")?))
            .unwrap_or_else(|| "Usage limit".to_owned());
        add("coding_usage".to_owned(), label, usage);
    }
    for (index, limit) in answer["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let detail = &limit["detail"];
        let fields = if has_usage(detail) { detail } else { limit };
        if !has_usage(fields) {
            continue;
        }
        let (id, label) = identity(limit, fields, index + 1);
        add(id, label, fields);
    }
    windows
}

fn identity(limit: &Value, fields: &Value, number: usize) -> (String, String) {
    let sources = [&limit["window"], limit, fields];
    let duration = sources
        .iter()
        .find_map(|source| {
            source
                .get("duration")
                .filter(|duration| !duration.is_null())
        })
        .and_then(duration_of);
    let unit = sources.iter().find_map(|source| text(source, "timeUnit"));
    let unit = unit.filter(|unit| !unit.is_empty());
    let label = label_of(limit).or_else(|| label_of(fields));
    let numbered = || format!("Limit {number}");
    match (duration, unit) {
        (Some(duration), Some(unit)) => {
            let id = format!(
                "coding_limit_{}_{}",
                id_part(&duration.to_string()),
                id_part(&unit)
            );
            let label = label.or_else(|| duration_label(duration, &unit));
            (id, label.unwrap_or_else(numbered))
        }
        _ => match label {
            Some(label) => (format!("coding_limit_{}", id_part(&label)), label),
            None => (format!("coding_limit_{number}"), numbered()),
        },
    }
}

fn text(fields: &Value, name: &str) -> Option<String> {
    text_of(&fields[name])
}

fn has_usage(fields: &Value) -> bool {
    ["limit", "used", "remaining"]
        .iter()
        .any(|name| text(fields, name).is_some())
}

fn used_pct(fields: &Value) -> Option<f64> {
    let number = |name| number_in(&text(fields, name)?);
    let limit = number("limit").filter(|limit| *limit > 0.0)?;
    let used = number("used").or_else(|| Some(limit - number("remaining")?))?;
    Some((used / limit * 100.0).clamp(0.0, 100.0))
}

fn reset_time(fields: &Value) -> Option<String> {
    ["resetTime", "resetAt", "reset_time", "reset_at"]
        .iter()
        .find_map(|name| text(fields, name))
}

fn label_of(fields: &Value) -> Option<String> {
    let label = ["name", "title", "scope"]
        .iter()
        .find_map(|name| text(fields, name))?;
    let label = label.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

fn duration_of(value: &Value) -> Option<f64> {
    number_of(value).filter(|duration| *duration > 0.0)
}

fn duration_label(duration: f64, unit: &str) -> Option<String> {
    let unit = unit.to_ascii_uppercase();
    let unit = unit.strip_prefix("TIME_UNIT_").unwrap_or(&unit);
    let (duration, name) = match unit {
        "MINUTE" if duration % 60.0 == 0.0 => (duration / 60.0, "hour"),
        "MINUTE" => (duration, "minute"),
        "HOUR" => (duration, "hour"),
        "DAY" => (duration, "day"),
        "WEEK" => (duration, "week"),
        "SECOND" => (duration, "second"),
        _ => return None,
    };
    Some(format!("{duration}-{name} limit"))
}

/// Lower case, with one `_` for each run of anything but letters and digits.
fn id_part(text: &str) -> String {
    let lower = text.to_lowercase();
    let parts = lower.split(|c: char| !c.is_ascii_alphanumeric());
    let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
    parts.join("_")
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Kimi;
    use super::super::testing::{Machine, NOW};
    use super::*;

    const GLOBAL_SLOT: &str = "kimi-code-env-";

    fn login(token: &str, expires_at: Option<i64>) -> String {
        json!({"access_token": token, "refresh_token": null, "expires_at": expires_at}).to_string()
    }

    fn global_slot() -> String {
        let slot = credential_slot(DEPLOYMENTS[1].0, DEPLOYMENTS[1].1);
        assert!(slot.starts_with(GLOBAL_SLOT) && slot.len() == GLOBAL_SLOT.len() + 16);
        slot
    }

    #[test]
    fn the_freshest_login_of_the_first_home_wins() {
        let mut machine = Machine::new();
        machine.answers(200, json!({}));
        let sent = |machine: &Machine| {
            machine.usage(Kimi).unwrap();
            let (url, headers) = machine.requests().remove(0);
            (url, headers["Authorization"].clone())
        };
        let expect = |url: &str, token: &str| (url.to_owned(), format!("Bearer {token}"));
        let com = "https://api.kimi.com/coding/v1/usages";
        let ai = "https://api.kimi.ai/coding/v1/usages";
        machine.write(".kimi/credentials/kimi-code.json", &login("legacy", None));
        assert_eq!(sent(&machine), expect(com, "legacy"));
        machine.write(
            ".kimi-code/credentials/kimi-code.json",
            &login("com", Some(NOW + 60)),
        );
        assert_eq!(sent(&machine), expect(com, "com"));
        let slot = format!(".kimi-code/credentials/{}.json", global_slot());
        machine.write(&slot, &login("ai", Some(NOW + 90)));
        assert_eq!(sent(&machine), expect(ai, "ai"));
        machine.write(
            "own/credentials/kimi-code.json",
            &login("own", Some(NOW + 1)),
        );
        let own = machine.path("own");
        machine.set("KIMI_CODE_HOME", &own);
        assert_eq!(sent(&machine), expect(com, "own"));
        machine.set("KIMI_API_KEY", "env");
        assert_eq!(sent(&machine), expect(com, "env"));
        assert_eq!(machine.session(Kimi, "kimi", "k3").len(), 1);
        assert!(machine.session(Kimi, "opencode", "openai/gpt-6").is_empty());
    }

    #[test]
    fn an_expired_login_is_not_sent() {
        let machine = Machine::new();
        machine.write(
            ".kimi-code/credentials/kimi-code.json",
            &login("old", Some(NOW)),
        );
        let problem = json!({"kind": "expired", "expiresAt": "2027-01-15T08:00:00.000Z",
            "refreshedBy": "kimi"});
        let expected = json!({"status": "unavailable", "problem": problem});
        assert_eq!(machine.usage(Kimi), Ok(expected));
        assert!(machine.requests().is_empty());
    }

    #[test]
    fn limits_name_their_period() {
        let found = windows(&json!({
            "usage": {"limit": "2048", "used": "512", "resetTime": "2027-01-20T00:00:00Z"},
            "limits": [
                {"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                 "detail": {"limit": "200", "remaining": "150", "reset_at": "2027-01-15T13:00:00Z"}},
                "broken",
                {"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                 "detail": {"limit": 200, "used": 300}},
                {"name": "Daily Tokens", "limit": 0, "used": 1},
                {"used": 3, "duration": 2, "timeUnit": "HOURGLASS"},
                {"limit": 10, "used": 1},
            ],
        }));
        let found: Vec<_> = found
            .iter()
            .map(|window| {
                let used = window.used_pct.as_value().copied();
                (window.id.as_str(), window.label.as_str(), used)
            })
            .collect();
        assert_eq!(
            found,
            [
                ("coding_usage", "Usage limit", Some(25.0)),
                (
                    "coding_limit_300_time_unit_minute",
                    "5-hour limit",
                    Some(25.0)
                ),
                (
                    "coding_limit_300_time_unit_minute_2",
                    "5-hour limit",
                    Some(100.0)
                ),
                ("coding_limit_daily_tokens", "Daily Tokens", None),
                ("coding_limit_2_hourglass", "Limit 5", None),
                ("coding_limit_6", "Limit 6", Some(10.0)),
            ]
        );
    }
}
