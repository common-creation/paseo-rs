//! The token plan of the host's MiniMax login (upstream `plugins/minimax-usage-source`).

use paseo_protocol::{AvailableUsageReport, UsageTone, UsageWindow};
use serde::Deserialize;
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::key_store::{KeyStore, host_keys};
use super::vendor::{Report, expired, get, no_quota, number, text, text_of, window};
use crate::router::iso8601_utc_from_unix_ms;
use crate::services::workspace::iso8601_to_unix_ms;

const API: &str = "MiniMax usage API";
const MODEL_PROVIDERS: [&str; 4] = [
    "minimax",
    "minimax-cn",
    "minimax-coding-plan",
    "minimax-cn-coding-plan",
];

struct Login {
    token: String,
    base_url: String,
    expires_at: Option<String>,
}

/// A failure of the account comes with the status 200, a code of its own and no models.
#[derive(Deserialize)]
struct Answer {
    model_remains: Option<Vec<Model>>,
    base_resp: Option<Outcome>,
}

#[derive(Deserialize)]
struct Outcome {
    #[serde(default, deserialize_with = "number")]
    status_code: Option<f64>,
    #[serde(default, deserialize_with = "text")]
    status_msg: Option<String>,
}

#[derive(Deserialize)]
#[serde(default)]
#[derive(Default)]
struct Model {
    #[serde(deserialize_with = "text")]
    model_name: Option<String>,
    #[serde(deserialize_with = "number")]
    end_time: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_interval_total_count: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_interval_usage_count: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_interval_remaining_percent: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_interval_status: Option<f64>,
    #[serde(deserialize_with = "number")]
    weekly_end_time: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_weekly_total_count: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_weekly_usage_count: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_weekly_remaining_percent: Option<f64>,
    #[serde(deserialize_with = "number")]
    current_weekly_status: Option<f64>,
}

/// Every login leads to the one account, in the order in which they are tried.
pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if !scope.runs("minimax", &MODEL_PROVIDERS) {
        return json!([]);
    }
    let mut stores = host_keys(host, scope, &["MINIMAX_API_KEY"]);
    if let Some(home) = &scope.home {
        let directory = home.join(".mmx");
        stores.push(KeyStore::file(
            "credentials",
            &directory.join("credentials.json"),
        ));
        stores.push(KeyStore::file("config", &directory.join("config.json")));
    }
    let present = stores
        .iter()
        .filter(|store| read_login(host, store).is_some());
    present.map(KeyStore::account).collect()
}

fn read_login(host: &dyn UsageHost, store: &KeyStore) -> Option<Login> {
    if store.store == "env" {
        let base_url = host.variables().remove("MINIMAX_BASE_URL");
        return Some(Login {
            token: store.token(host, |_| None)?,
            base_url: base_url_of(base_url, None),
            expires_at: None,
        });
    }
    let file = std::fs::read_to_string(&store.locator).ok()?;
    let file: Value = serde_json::from_str(&file).ok()?;
    let token = |value: &Value| {
        let token = value.as_str().filter(|token| !token.is_empty());
        token.map(str::to_owned)
    };
    if store.store == "credentials" {
        return Some(Login {
            token: token(&file["access_token"])?,
            base_url: base_url_of(text_of(&file["resource_url"]), None),
            expires_at: text_of(&file["expires_at"]),
        });
    }
    let region = file["region"].as_str();
    if let Some(token) = token(&file["api_key"]) {
        return Some(Login {
            token,
            base_url: base_url_of(text_of(&file["base_url"]), region),
            expires_at: None,
        });
    }
    let oauth = &file["oauth"];
    let base_url = text_of(&oauth["resource_url"]).or_else(|| text_of(&file["base_url"]));
    Some(Login {
        token: token(&oauth["access_token"])?,
        base_url: base_url_of(base_url, region),
        expires_at: text_of(&oauth["expires_at"]),
    })
}

fn base_url_of(configured: Option<String>, region: Option<&str>) -> String {
    let vendor = match region {
        Some("cn") => "https://api.minimaxi.com",
        _ => "https://api.minimax.io",
    };
    let configured = configured.filter(|url| url.starts_with("http"));
    configured.unwrap_or_else(|| vendor.to_owned())
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let login =
        read_login(host, &KeyStore::parse(input)?).ok_or("MiniMax login store no longer exists")?;
    let expires_at = login.expires_at.as_deref().and_then(iso8601_to_unix_ms);
    if let Some(at) = expires_at.filter(|at| *at <= host.now_ms()) {
        return Err(expired(at, None));
    }
    let url = format!("{}/v1/token_plan/remains", login.base_url);
    let answer: Answer = get(host, API, &url, &login.token, &[], None)?;
    let no_plan = "No active coding plan";
    if let Some(outcome) = answer.base_resp
        && outcome.status_code.is_some_and(|code| code != 0.0)
    {
        return Err(no_quota(outcome.status_msg.as_deref().unwrap_or(no_plan)));
    }
    let models = answer.model_remains.unwrap_or_default();
    let windows: Vec<_> = models.iter().flat_map(model_windows).collect();
    if windows.is_empty() {
        return Err(no_quota(no_plan));
    }
    Ok(AvailableUsageReport {
        windows,
        balances: Some(Vec::new()),
        details: Some(Vec::new()),
        ..AvailableUsageReport::default()
    })
}

fn model_windows(model: &Model) -> impl Iterator<Item = UsageWindow> + use<> {
    let name = model.model_name.as_deref().unwrap_or("token-plan");
    let interval = period_window(
        format!("interval_{name}"),
        format!("{name} · Interval"),
        model.current_interval_remaining_percent,
        model
            .current_interval_usage_count
            .zip(model.current_interval_total_count),
        model.end_time,
        model.current_interval_status,
    );
    let weekly = period_window(
        format!("weekly_{name}"),
        format!("{name} · Weekly"),
        model.current_weekly_remaining_percent,
        model
            .current_weekly_usage_count
            .zip(model.current_weekly_total_count),
        model.weekly_end_time,
        model.current_weekly_status,
    );
    [interval, weekly].into_iter().flatten()
}

/// `count` is what was used and the limit. Not every model has a limit in every period.
fn period_window(
    id: String,
    label: String,
    remaining_pct: Option<f64>,
    count: Option<(f64, f64)>,
    ends_at_ms: Option<f64>,
    status: Option<f64>,
) -> Option<UsageWindow> {
    let counted = || {
        let (used, limit) = count.filter(|(_, limit)| *limit > 0.0)?;
        Some(used / limit * 100.0)
    };
    let used = remaining_pct.map(|left| 100.0 - left).or_else(counted)?;
    let ends_at = ends_at_ms.filter(|at| *at > 0.0);
    let ends_at = ends_at.map(|at| iso8601_utc_from_unix_ms(at as i64));
    Some(UsageWindow {
        tone: Some(match status {
            Some(2.0) => UsageTone::Danger,
            Some(3.0) => UsageTone::Default,
            _ => UsageTone::Ok,
        }),
        ..window(id, label, Some(used.clamp(0.0, 100.0)), ends_at)
    })
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::MiniMax;
    use super::super::testing::Machine;
    use super::*;

    #[test]
    fn every_login_leads_to_one_account() {
        let mut machine = Machine::new();
        assert!(machine.accounts(MiniMax).is_empty());
        machine.write(
            ".mmx/credentials.json",
            &json!({"access_token": "oauth", "resource_url": "https://own.example",
                "expires_at": "2027-01-15T08:00:01Z"})
            .to_string(),
        );
        machine.write(
            ".mmx/config.json",
            &json!({"api_key": "file", "region": "cn"}).to_string(),
        );
        machine.set("MINIMAX_API_KEY", "env");
        machine.answers(200, json!({"model_remains": null}));
        let accounts = machine.accounts(MiniMax);
        let sent: Vec<_> = accounts
            .iter()
            .map(|account| {
                assert_eq!(account["key"], "default");
                MiniMax
                    .fetch_on(&machine, account["input"].clone())
                    .unwrap();
                let (url, headers) = machine.requests().remove(0);
                (url, headers["Authorization"].clone())
            })
            .collect();
        let path = "/v1/token_plan/remains";
        let expected = [
            ("https://api.minimax.io", "env"),
            ("https://own.example", "oauth"),
            ("https://api.minimaxi.com", "file"),
        ];
        let expected =
            expected.map(|(host, key)| (format!("{host}{path}"), format!("Bearer {key}")));
        assert_eq!(sent, expected);
        assert_eq!(
            machine.session(MiniMax, "opencode", "minimax-cn/m3"),
            accounts
        );
        assert!(
            machine
                .session(MiniMax, "opencode", "openai/gpt-6")
                .is_empty()
        );
    }

    #[test]
    fn an_expired_login_is_not_sent() {
        let machine = Machine::new();
        let credentials = json!({"access_token": "old", "expires_at": "2027-01-15T08:00:00Z"});
        machine.write(
            ".mmx/config.json",
            &json!({"oauth": credentials}).to_string(),
        );
        let report = machine.usage(MiniMax).unwrap();
        let problem = json!({"kind": "expired", "expiresAt": "2027-01-15T08:00:00.000Z"});
        assert_eq!(report["problem"], problem);
        assert!(machine.requests().is_empty());
    }

    #[test]
    fn a_model_has_a_window_for_each_limit() {
        let mut machine = Machine::new();
        machine.set("MINIMAX_API_KEY", "key").answers(
            200,
            json!({
                "base_resp": {"status_code": 0},
                "model_remains": [
                    {"model_name": "MiniMax-M3", "current_interval_total_count": 200,
                     "current_interval_usage_count": "50", "end_time": 1_800_000_000_000_i64,
                     "current_weekly_remaining_percent": 0, "current_weekly_status": 2,
                     "current_weekly_total_count": 0},
                    {"current_interval_total_count": 0, "current_interval_usage_count": 0},
                ],
            }),
        );
        let report = machine.usage(MiniMax).unwrap();
        let expected = json!([
            {"id": "interval_MiniMax-M3", "label": "MiniMax-M3 · Interval", "usedPct": 25.0,
             "remainingPct": 75.0, "resetsAt": "2027-01-15T08:00:00.000Z", "tone": "ok"},
            {"id": "weekly_MiniMax-M3", "label": "MiniMax-M3 · Weekly", "usedPct": 100.0,
             "remainingPct": 0.0, "resetsAt": null, "tone": "danger"},
        ]);
        assert_eq!(report["windows"], expected);
        for (body, detail) in [
            (
                json!({"model_remains": null,
                    "base_resp": {"status_code": 2062, "status_msg": "no plan"}}),
                "no plan",
            ),
            (json!({"model_remains": []}), "No active coding plan"),
        ] {
            machine.answers(200, body);
            let report = machine.usage(MiniMax).unwrap();
            assert_eq!(
                report["problem"],
                json!({"kind": "no_quota", "detail": detail})
            );
        }
    }
}
