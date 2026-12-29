//! Asks a vendor's API for usage and builds the report, for the built-in sources.

use std::time::Duration;

use paseo_protocol::{
    AvailableUsageReport, OptionalNullable, UsageBalance, UsageBalanceUnit, UsageDetail,
    UsageEntryReport, UsageTone, UsageWindow,
};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde_json::{Value, json};

use super::builtin::{UsageHost, unavailable};
use super::window_from_used_pct;
use crate::integrations::UsageRequest;
use crate::router::iso8601_utc_from_unix_ms;

/// Upstream aborts each request after 15 s.
pub(super) const TIMEOUT: Duration = Duration::from_secs(15);

/// Why there is no usage to show.
#[derive(Debug)]
pub(super) enum Failure {
    /// The login works but has no usage, or the vendor refuses it.
    Unavailable(Value),
    Error(String),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self::Error(error)
    }
}

impl From<&str> for Failure {
    fn from(error: &str) -> Self {
        Self::Error(error.to_owned())
    }
}

pub(super) type Report = Result<AvailableUsageReport, Failure>;

/// The report as a plugin returns it.
pub(super) fn report_json(report: Report) -> Result<Value, String> {
    match report {
        Ok(report) => serde_json::to_value(UsageEntryReport::Available(report))
            .map_err(|error| error.to_string()),
        Err(Failure::Unavailable(problem)) => Ok(unavailable(problem)),
        Err(Failure::Error(error)) => Err(error),
    }
}

pub(super) fn no_quota(detail: &str) -> Failure {
    Failure::Unavailable(json!({"kind": "no_quota", "detail": detail}))
}

pub(super) fn rejected(status: u16, refreshed_by: Option<&str>) -> Failure {
    let mut problem = json!({"kind": "rejected", "status": status});
    if let Some(provider) = refreshed_by {
        problem["refreshedBy"] = json!(provider);
    }
    Failure::Unavailable(problem)
}

pub(super) fn expired(at_ms: i64, refreshed_by: Option<&str>) -> Failure {
    let mut problem = json!({"kind": "expired", "expiresAt": iso8601_utc_from_unix_ms(at_ms)});
    if let Some(provider) = refreshed_by {
        problem["refreshedBy"] = json!(provider);
    }
    Failure::Unavailable(problem)
}

/// The JSON that `vendor` answers. Errors do not say why, because that may repeat the
/// credentials.
pub(super) fn ask(
    host: &dyn UsageHost,
    vendor: &str,
    request: &UsageRequest,
    refreshed_by: Option<&str>,
) -> Result<Value, Failure> {
    let response = host
        .send(request)
        .map_err(|_| format!("Could not reach the {vendor}"))?;
    match response.status {
        200..=299 => serde_json::from_str(&response.body)
            .map_err(|_| format!("The {vendor} returned an unreadable answer").into()),
        status @ (401 | 403) => Err(rejected(status, refreshed_by)),
        status => Err(format!("{vendor} returned {status}").into()),
    }
}

/// [`ask`] with a bearer token, as `T`.
pub(super) fn get<T: DeserializeOwned>(
    host: &dyn UsageHost,
    vendor: &str,
    url: &str,
    token: &str,
    headers: &[(&str, &str)],
    refreshed_by: Option<&str>,
) -> Result<T, Failure> {
    let authorization = format!("Bearer {token}");
    let mut all = vec![
        ("Authorization", authorization.as_str()),
        ("Accept", "application/json"),
    ];
    all.extend_from_slice(headers);
    let request = UsageRequest {
        url,
        headers: &all,
        body: None,
        timeout: TIMEOUT,
    };
    read(vendor, ask(host, vendor, &request, refreshed_by)?)
}

pub(super) fn read<T: DeserializeOwned>(vendor: &str, answer: Value) -> Result<T, Failure> {
    serde_json::from_value(answer)
        .map_err(|_| format!("The {vendor} returned an unexpected answer").into())
}

/// `z.coerce.number()`, but nothing for null.
pub(super) fn number_of(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => number_in(text),
        _ => None,
    }
}

/// JavaScript's `Number(text)` for a finite number.
pub(super) fn number_in(text: &str) -> Option<f64> {
    match text.trim() {
        "" => Some(0.0),
        text => text.parse().ok().filter(|number: &f64| number.is_finite()),
    }
}

/// `z.coerce.string()` of what has a sensible one.
pub(super) fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

/// An optional number, which may come as a string.
pub(super) fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    lenient(deserializer, number_of)
}

/// An optional text, which may come as a number.
pub(super) fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    lenient(deserializer, text_of)
}

fn lenient<'de, D: Deserializer<'de>, T>(
    deserializer: D,
    read: fn(&Value) -> Option<T>,
) -> Result<Option<T>, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(None),
        value => read(&value)
            .map(Some)
            .ok_or_else(|| D::Error::custom("unexpected type")),
    }
}

pub(super) fn window(
    id: impl Into<String>,
    label: impl Into<String>,
    used_pct: Option<f64>,
    resets_at: Option<String>,
) -> UsageWindow {
    window_from_used_pct(
        id.into(),
        label.into(),
        None,
        false,
        used_pct,
        None,
        resets_at,
    )
}

pub(super) fn balance(
    id: &str,
    label: &str,
    short_label: &str,
    unit: UsageBalanceUnit,
) -> UsageBalance {
    UsageBalance {
        id: id.to_owned(),
        label: label.to_owned(),
        short_label: Some(short_label.to_owned()),
        used: OptionalNullable::Missing,
        remaining: OptionalNullable::Missing,
        limit: OptionalNullable::Missing,
        unit,
        resets_at: OptionalNullable::Missing,
        tone: None,
    }
}

pub(super) fn amount(value: Option<f64>) -> OptionalNullable<f64> {
    value.map_or(OptionalNullable::Missing, OptionalNullable::Value)
}

pub(super) fn detail(id: &str, label: &str, value: String) -> UsageDetail {
    UsageDetail {
        id: id.to_owned(),
        label: label.to_owned(),
        value,
        tone: None,
    }
}

/// Upstream `balanceToneFromRemaining`.
pub(super) fn tone_from_remaining(remaining: Option<f64>) -> UsageTone {
    match remaining {
        None => UsageTone::Default,
        Some(remaining) if remaining <= 0.0 => UsageTone::Danger,
        Some(_) => UsageTone::Ok,
    }
}

/// Upstream `usedPctOf`.
pub(super) fn used_pct_of(used: Option<f64>, limit: Option<f64>) -> Option<f64> {
    let limit = limit.filter(|limit| *limit > 0.0)?;
    Some(used? / limit * 100.0)
}
