//! The credits and the spend of the host's OpenRouter keys (upstream
//! `plugins/openrouter-host-usage-source`, adapted there from kiawin/paseo-openrouter-usage).

use paseo_protocol::{AvailableUsageReport, UsageBalance, UsageBalanceUnit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::vendor::{Failure, Report, amount, balance, get, tone_from_remaining};

const API: &str = "OpenRouter usage API";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Meter {
    Key,
    Credits,
}

#[derive(Serialize, Deserialize)]
struct Input {
    meter: Meter,
}

#[derive(Deserialize)]
struct Answer<T> {
    data: T,
}

#[derive(Deserialize)]
struct KeySpend {
    usage_daily: f64,
    usage_weekly: f64,
    usage_monthly: f64,
}

#[derive(Deserialize)]
struct Credits {
    total_credits: f64,
    total_usage: f64,
}

impl Meter {
    fn variable(self) -> &'static str {
        match self {
            Self::Key => "OPENROUTER_API_KEY",
            Self::Credits => "OPENROUTER_MANAGEMENT_KEY",
        }
    }
}

/// An agent has the host's accounts only when it runs an OpenRouter model with the same key.
pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if let Some(provider) = &scope.provider
        && (!["opencode", "pi", "omp"].contains(&provider.as_str())
            || scope.model_provider() != Some("openrouter"))
    {
        return json!([]);
    }
    [
        (Meter::Key, "key", "API key spend"),
        (Meter::Credits, "credits", "Account credits"),
    ]
    .into_iter()
    .filter(|(meter, _, _)| {
        let key = token(host, *meter);
        let own = scope.variables.get(meter.variable()).map(|key| key.trim());
        key.is_some() && key.as_deref() == own
    })
    .map(|(meter, key, label)| json!({"key": key, "label": label, "input": Input { meter }}))
    .collect()
}

fn token(host: &dyn UsageHost, meter: Meter) -> Option<String> {
    let variables = host.variables();
    let key = variables.get(meter.variable())?.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let Input { meter } = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let token = token(host, meter)
        .ok_or_else(|| format!("OpenRouter usage requires {}", meter.variable()))?;
    let balances = match meter {
        Meter::Key => {
            let url = "https://openrouter.ai/api/v1/key";
            let Answer::<KeySpend> { data } = get(host, API, url, &token, &[], None)?;
            let spend = |id, label, short_label, used| UsageBalance {
                used: amount(Some(used)),
                ..balance(id, label, short_label, UsageBalanceUnit::Usd)
            };
            vec![
                spend(
                    "spend_daily",
                    "Spent today (UTC)",
                    "today",
                    data.usage_daily,
                ),
                spend(
                    "spend_weekly",
                    "Spent this week (UTC)",
                    "wk",
                    data.usage_weekly,
                ),
                spend(
                    "spend_monthly",
                    "Spent this month (UTC)",
                    "mo",
                    data.usage_monthly,
                ),
            ]
        }
        Meter::Credits => {
            let url = "https://openrouter.ai/api/v1/credits";
            let Answer::<Credits> { data } = get(host, API, url, &token, &[], None)?;
            let remaining = Some(data.total_credits - data.total_usage);
            vec![UsageBalance {
                remaining: amount(remaining),
                tone: Some(tone_from_remaining(remaining)),
                // The dollar sign already says what the amount is.
                ..balance("credits", "Credits", "", UsageBalanceUnit::Usd)
            }]
        }
    };
    Ok::<_, Failure>(AvailableUsageReport {
        balances: Some(balances),
        ..AvailableUsageReport::default()
    })
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::OpenRouter;
    use super::super::testing::Machine;
    use super::*;

    #[test]
    fn an_agent_with_the_same_key_shows_the_accounts_of_the_host() {
        let mut machine = Machine::new();
        assert!(machine.accounts(OpenRouter).is_empty());
        machine.set("OPENROUTER_API_KEY", " the-key ");
        machine.set("OPENROUTER_MANAGEMENT_KEY", " ");
        let accounts = machine.accounts(OpenRouter);
        let expected = json!([{"key": "key", "label": "API key spend", "input": {"meter": "key"}}]);
        assert_eq!(json!(accounts), expected);
        for provider in ["opencode", "pi", "omp"] {
            let found = machine.session(OpenRouter, provider, "openrouter/qwen/qwen4");
            assert_eq!(found, accounts);
            assert!(
                machine
                    .session(OpenRouter, provider, "openai/gpt-6")
                    .is_empty()
            );
        }
        assert!(
            machine
                .session(OpenRouter, "codex", "openrouter/x")
                .is_empty()
        );
        for env in [json!({}), json!({"OPENROUTER_API_KEY": "another"})] {
            let scope = json!({
                "kind": "session", "provider": "pi", "model": "openrouter/x", "env": env,
            });
            assert!(machine.accounts_of(OpenRouter, scope).is_empty());
        }
    }

    #[test]
    fn each_key_reads_its_own_meter() {
        let mut machine = Machine::new();
        machine.set("OPENROUTER_API_KEY", "the-key");
        machine.answers(
            200,
            json!({"data": {"usage_daily": 0.25, "usage_weekly": 2, "usage_monthly": 7.5}}),
        );
        let report = machine.usage(OpenRouter).unwrap();
        let expected = json!({"status": "available", "windows": [], "balances": [
            {"id": "spend_daily", "label": "Spent today (UTC)", "shortLabel": "today",
             "used": 0.25, "unit": "usd"},
            {"id": "spend_weekly", "label": "Spent this week (UTC)", "shortLabel": "wk",
             "used": 2.0, "unit": "usd"},
            {"id": "spend_monthly", "label": "Spent this month (UTC)", "shortLabel": "mo",
             "used": 7.5, "unit": "usd"},
        ]});
        assert_eq!(report, expected);

        machine.variables.clear();
        machine.set("OPENROUTER_MANAGEMENT_KEY", "management");
        machine.answers(
            200,
            json!({"data": {"total_credits": 10, "total_usage": 10.5}}),
        );
        let report = machine.usage(OpenRouter).unwrap();
        let expected = json!([{"id": "credits", "label": "Credits", "shortLabel": "",
            "remaining": -0.5, "unit": "usd", "tone": "danger"}]);
        assert_eq!(report["balances"], expected);
        let requests = machine.requests();
        let sent = |at: usize| {
            (
                requests[at].0.as_str(),
                requests[at].1["Authorization"].as_str(),
            )
        };
        assert_eq!(
            sent(0),
            ("https://openrouter.ai/api/v1/key", "Bearer the-key")
        );
        assert_eq!(
            sent(1),
            ("https://openrouter.ai/api/v1/credits", "Bearer management")
        );
    }

    #[test]
    fn a_refusal_does_not_repeat_what_the_vendor_says() {
        let mut machine = Machine::new();
        machine.set("OPENROUTER_API_KEY", "the-key");
        machine.answers(401, json!({"error": "the-key is wrong"}));
        let expected =
            json!({"status": "unavailable", "problem": {"kind": "rejected", "status": 401}});
        assert_eq!(machine.usage(OpenRouter), Ok(expected));
        machine.answers(302, json!({}));
        let error = machine.usage(OpenRouter).unwrap_err();
        assert_eq!(error, "OpenRouter usage API returned 302");
        machine.answers(200, json!({"data": {"usage_daily": "1"}}));
        assert!(machine.usage(OpenRouter).is_err());
    }
}
