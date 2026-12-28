//! The billing period of the host's Grok login (upstream `plugins/grok-usage-source`).

use paseo_protocol::{AvailableUsageReport, UsageBalance, UsageBalanceUnit, UsageWindow};
use serde::Deserialize;
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::key_store::{KeyStore, first_account, host_keys};
use super::tone_from_used_pct;
use super::vendor::{Report, amount, balance, get, number, text, used_pct_of, window};

const API: &str = "Grok usage API";
const MODEL_PROVIDERS: [&str; 2] = ["xai", "grok"];

#[derive(Deserialize)]
struct Answer {
    config: Option<Config>,
    usage: Option<LegacyUsage>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    monthly_limit: Option<Amount>,
    used: Option<Amount>,
    #[serde(default, deserialize_with = "number")]
    credit_usage_percent: Option<f64>,
    current_period: Option<Period>,
}

#[derive(Deserialize)]
struct Amount {
    #[serde(default, deserialize_with = "number")]
    val: Option<f64>,
}

#[derive(Default, Deserialize)]
struct Period {
    #[serde(default, rename = "type", deserialize_with = "text")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "text")]
    end: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyUsage {
    #[serde(default, deserialize_with = "number")]
    credit_usage: Option<f64>,
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if !scope.runs("grok", &MODEL_PROVIDERS) {
        return json!([]);
    }
    let mut stores = host_keys(host, scope, &["GROK_API_KEY", "GROK_TOKEN"]);
    if let Some(home) = &scope.home {
        stores.push(KeyStore::file(
            "file",
            &home.join(".grok").join("auth.json"),
        ));
    }
    first_account(host, stores, file_token)
}

/// The token in `~/.grok/auth.json`, which older versions kept at the top.
fn file_token(text: &str) -> Option<String> {
    let auth: Value = serde_json::from_str(text).ok()?;
    let auth = auth.as_object()?;
    let present = |value: Option<&Value>| {
        let text = value?.as_str().filter(|text| !text.is_empty());
        text.map(str::to_owned)
    };
    let key = |(_, entry): (&String, &Value)| present(entry.get("key"));
    let current = |(name, _): &(&String, &Value)| name.starts_with("https://auth.x.ai::");
    present(auth.get("access_token")).or_else(|| {
        if auth.iter().any(|entry| current(&entry)) {
            auth.iter().filter(current).find_map(key)
        } else {
            auth.iter().find_map(key)
        }
    })
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let token = KeyStore::parse(input)?
        .token(host, file_token)
        .ok_or("Grok login store no longer exists")?;
    // Without the format, accounts with unified billing get zeros.
    let url = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
    let headers = [("X-XAI-Token-Auth", "xai-grok-cli")];
    let answer: Answer = get(host, API, url, &token, &headers, None)?;
    let config = answer.config.unwrap_or_default();
    let limit = config.monthly_limit.and_then(|limit| limit.val);
    let used = config.used.and_then(|used| used.val);
    let used = used.or_else(|| answer.usage?.credit_usage);
    Ok(AvailableUsageReport {
        windows: config
            .credit_usage_percent
            .map(|used| period_window(used, config.current_period.unwrap_or_default()))
            .into_iter()
            .collect(),
        balances: Some(credit_balance(used, limit).into_iter().collect()),
        details: Some(Vec::new()),
        ..AvailableUsageReport::default()
    })
}

fn credit_balance(used: Option<f64>, limit: Option<f64>) -> Option<UsageBalance> {
    if used.is_none() && limit.is_none() {
        return None;
    }
    // Only a monthly allowance makes the credits monthly.
    let (id, label, short_label) = match limit {
        Some(_) => ("monthly_credits", "Monthly credits", "cr mo"),
        None => ("credits", "Credits", "cr"),
    };
    let remaining = limit.zip(used).map(|(limit, used)| (limit - used).max(0.0));
    Some(UsageBalance {
        used: amount(used),
        remaining: amount(remaining),
        limit: amount(limit),
        tone: Some(tone_from_used_pct(used_pct_of(used, limit))),
        ..balance(id, label, short_label, UsageBalanceUnit::Credits)
    })
}

fn period_window(used: f64, period: Period) -> UsageWindow {
    let kind = period.kind.filter(|kind| !kind.is_empty());
    let (id, label, short_label) = match kind.as_deref() {
        Some("USAGE_PERIOD_TYPE_WEEKLY") => ("weekly".to_owned(), "Weekly".to_owned(), "wk"),
        Some("USAGE_PERIOD_TYPE_MONTHLY") => ("monthly".to_owned(), "Monthly".to_owned(), "mo"),
        // An unknown one says nothing about its length.
        Some(kind) => (format!("period:{kind}"), kind.to_owned(), ""),
        None => ("period:unknown".to_owned(), "Current period".to_owned(), ""),
    };
    UsageWindow {
        short_label: Some(short_label.to_owned()),
        ..window(id, label, Some(used), period.end)
    }
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Grok;
    use super::super::testing::Machine;
    use super::*;

    #[test]
    fn the_token_file_has_two_shapes() {
        for (auth, token) in [
            (
                json!({"access_token": "old", "x": {"key": "k"}}),
                Some("old"),
            ),
            (
                json!({"other": {"key": "k1"}, "more": {"key": "k2"}}),
                Some("k1"),
            ),
            (
                json!({"other": {"key": "k1"}, "https://auth.x.ai::abc": {"key": "k2"}}),
                Some("k2"),
            ),
            (
                json!({"other": {"key": "k1"}, "https://auth.x.ai::abc": {"key": ""}}),
                None,
            ),
            (json!({"access_token": "", "x": "y"}), None),
            (json!([]), None),
        ] {
            assert_eq!(file_token(&auth.to_string()).as_deref(), token, "{auth}");
        }
    }

    #[test]
    fn the_login_is_that_of_the_host() {
        let mut machine = Machine::new();
        machine.write(".grok/auth.json", r#"{"access_token": "file"}"#);
        let accounts = machine.accounts(Grok);
        assert_eq!(
            accounts[0]["input"]["locator"],
            machine.path(".grok/auth.json")
        );
        assert_eq!(machine.session(Grok, "opencode", "xai/grok-5"), accounts);
        assert!(machine.session(Grok, "opencode", "openai/gpt-6").is_empty());
        machine.set("GROK_TOKEN", "env");
        assert_eq!(machine.accounts(Grok)[0]["input"]["locator"], "GROK_TOKEN");
    }

    #[test]
    fn each_billing_shape_is_read() {
        let mut machine = Machine::new();
        machine.set("GROK_API_KEY", "key");
        let monthly = |used: f64, left: f64, tone: &str| {
            json!([{"id": "monthly_credits", "label": "Monthly credits", "shortLabel": "cr mo",
                "used": used, "remaining": left, "limit": 100.0, "unit": "credits", "tone": tone}])
        };
        for (body, windows, balances) in [
            (
                json!({"config": {"monthlyLimit": {"val": "100"}, "used": {"val": 75}}}),
                json!([]),
                monthly(75.0, 25.0, "warning"),
            ),
            (
                json!({"config": {"monthlyLimit": {"val": 100}}, "usage": {"creditUsage": 0}}),
                json!([]),
                monthly(0.0, 100.0, "ok"),
            ),
            (
                json!({"usage": {"creditUsage": 5}}),
                json!([]),
                json!([{"id": "credits", "label": "Credits", "shortLabel": "cr", "used": 5.0,
                    "unit": "credits", "tone": "default"}]),
            ),
            (
                json!({"config": {"creditUsagePercent": 25, "currentPeriod": {
                    "type": "USAGE_PERIOD_TYPE_WEEKLY", "end": "2027-01-01T00:00:00Z"}}}),
                json!([{"id": "weekly", "label": "Weekly", "shortLabel": "wk", "usedPct": 25.0,
                    "remainingPct": 75.0, "resetsAt": "2027-01-01T00:00:00Z", "tone": "ok"}]),
                json!([]),
            ),
            (
                json!({"config": {"creditUsagePercent": 25, "currentPeriod": null}}),
                json!([{"id": "period:unknown", "label": "Current period", "shortLabel": "",
                    "usedPct": 25.0, "remainingPct": 75.0, "resetsAt": null, "tone": "ok"}]),
                json!([]),
            ),
        ] {
            machine.answers(200, body);
            let report = machine.usage(Grok).unwrap();
            assert_eq!(report["windows"], windows);
            assert_eq!(report["balances"], balances);
        }
        let headers = &machine.requests()[0].1;
        assert_eq!(headers["Authorization"], "Bearer key");
        assert_eq!(headers["X-XAI-Token-Auth"], "xai-grok-cli");
    }
}
