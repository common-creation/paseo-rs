//! The usage behind a launch target, such as an agent profile.
//!
//! Ported from upstream `UsageSourceRegistry.resolveTargetReports` and
//! `agent/tools/usage-projection.ts`. The accounts found here stay out of the host's usage list.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use paseo_protocol::{AvailableUsageReport, UsageEntryReport, UsageReportEntry};
use serde_json::{Map, Value, json};

use super::{
    HARNESS_LABEL, LOCATOR_ENV_KEYS, Login, LoginStore, PI_PROVIDER, SOURCE_ID, SOURCE_LABEL,
    UsageService, locate, provider_locator,
};
use crate::integrations::suppresses_local_claude_auth;
use crate::router::unix_time_ms;
use crate::services::agent::ProviderUsageEnvironment;

/// How long a caller waits for reports; what is still being fetched is pending or stale.
pub(super) const MAX_WAIT: Duration = Duration::from_millis(1_500);

/// How long the accounts of a target nobody asks about are kept (upstream `ttlMs`).
pub(super) const TARGET_TTL_MS: i64 = 5 * 60_000;
/// How long a target's login is not looked for again.
const DISCOVERY_TTL_MS: i64 = 60_000;

/// Provider and model.
pub(crate) type UsageTarget = (String, Option<String>);

/// The Claude login a target runs under.
pub(super) struct TargetLogin {
    pub(super) login: Arc<Login>,
    /// Digest of the target's environment.
    identity: String,
    found_at_ms: i64,
    used_at_ms: i64,
}

/// Upstream `TargetUsageReport`.
#[derive(Clone, Debug)]
pub(crate) enum TargetReport {
    Pending {
        source_id: String,
        source_label: String,
        account: Option<String>,
    },
    Ready {
        entry: Box<UsageReportEntry>,
        stale: bool,
    },
}

impl TargetReport {
    pub(super) fn ready(entry: UsageReportEntry, stale: bool) -> Self {
        Self::Ready {
            entry: Box::new(entry),
            stale,
        }
    }

    /// Upstream `compareTargetReports`: the greater report tells more about the account.
    pub(super) fn compare(&self, other: &Self) -> Ordering {
        fn key(report: &TargetReport) -> (u8, &str) {
            let TargetReport::Ready { entry, stale } = report else {
                return (0, "");
            };
            let rank = match &entry.report {
                UsageEntryReport::Available(_) if *stale => 4,
                UsageEntryReport::Available(_) => 5,
                UsageEntryReport::Error(_) if entry.last_successful.is_some() => 3,
                UsageEntryReport::Unavailable { .. } => 2,
                UsageEntryReport::Error(_) | UsageEntryReport::NotFetched => 1,
            };
            let at = entry.successful_at.as_ref().unwrap_or(&entry.fetched_at);
            (rank, at)
        }
        // Equally good reports still need an order that does not depend on the targets'.
        key(self)
            .cmp(&key(other))
            .then_with(|| self.project().to_string().cmp(&other.project().to_string()))
    }

    /// Upstream `projectCompactUsageReport`: what an agent needs to choose a profile.
    pub(crate) fn project(&self) -> Value {
        let (entry, stale) = match self {
            Self::Pending {
                source_id,
                source_label,
                account,
            } => {
                return present(json!({
                    "status": "pending",
                    "sourceId": source_id,
                    "sourceLabel": source_label,
                    "account": account,
                }));
            }
            Self::Ready { entry, stale } => (entry, *stale),
        };
        let last_successful = entry.last_successful.as_ref();
        let (usage, available) = match &entry.report {
            UsageEntryReport::Available(report) => (Some(report), true),
            _ => (last_successful.map(|success| &success.report.report), false),
        };
        let mut compact = usage.map(project_usage).unwrap_or_default();
        if available {
            compact.insert("status".into(), json!("available"));
        } else {
            // `status`, with the `error` and `retryAt` or the `problem`.
            compact.extend(fields(json!(entry.report)));
        }
        compact.extend(fields(json!({
            "sourceId": entry.source_id,
            "sourceLabel": entry.source_label,
            "account": entry.account.label,
            "refresh": entry.refresh,
            "fetchedAt": entry.fetched_at,
            "successfulAt": entry.successful_at,
            "stale": available.then_some(stale),
            "lastSuccessfulAt": last_successful.map(|success| &success.fetched_at),
        })));
        present(Value::Object(compact))
    }
}

fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

/// Without the fields that have no value.
fn present(value: Value) -> Value {
    let mut fields = fields(value);
    fields.retain(|_, value| !value.is_null());
    Value::Object(fields)
}

/// The report without what only its presentation needs.
fn project_usage(report: &AvailableUsageReport) -> Map<String, Value> {
    let mut usage = fields(json!(report));
    for (list, omitted) in [
        (
            "windows",
            &["shortLabel", "summary", "durationSeconds", "tone"][..],
        ),
        ("balances", &["shortLabel", "tone"]),
        ("details", &["tone"]),
    ] {
        let Some(items) = usage.get_mut(list).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items.iter_mut().filter_map(Value::as_object_mut) {
            item.retain(|key, _| !omitted.contains(&key.as_str()));
        }
        if items.is_empty() && list != "windows" {
            usage.remove(list);
        }
    }
    usage
}

/// The reports of one target by id, filled in while a caller may already have stopped waiting.
#[derive(Clone, Default)]
pub(super) struct TargetReports(Arc<Mutex<BTreeMap<String, TargetReport>>>);

impl TargetReports {
    pub(super) fn put(&self, id: &str, report: TargetReport) {
        self.lock().insert(id.to_owned(), report);
    }

    /// For an account that discovery has not dropped meanwhile.
    pub(super) fn update(&self, id: &str, report: TargetReport) {
        if let Some(known) = self.lock().get_mut(id) {
            *known = report;
        }
    }

    /// Replaces everything the source reported.
    pub(super) fn replace(&self, source_id: &str, reports: Vec<(String, TargetReport)>) {
        let prefix = format!("{source_id}:");
        let mut known = self.lock();
        known.retain(|id, _| !id.starts_with(&prefix));
        known.extend(reports);
    }

    pub(super) fn get(&self) -> BTreeMap<String, TargetReport> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, TargetReport>> {
        self.0.lock().expect("target usage mutex poisoned")
    }
}

/// Upstream `sessionRoutes`: the Claude login an agent launched this way would use.
fn login_store(environment: &ProviderUsageEnvironment, model: Option<&str>) -> Option<LoginStore> {
    if environment.provider == PI_PROVIDER {
        return model
            .is_none_or(|model| model.is_empty() || model.starts_with("anthropic/"))
            .then(|| LoginStore::pi(|key| environment.env.get(key).cloned()));
    }
    let locator = provider_locator(environment)?;
    let own = |key: &str| std::env::var(key).ok();
    // The daemon's own variables may turn its login off, but not the provider's.
    let shared = locator == locate(&LOCATOR_ENV_KEYS, own) && !suppresses_local_claude_auth(&own);
    Some(if shared {
        LoginStore::Daemon
    } else {
        LoginStore::Provider(locator)
    })
}

impl UsageService {
    /// Forgets the logins of targets that nobody asked about lately or that cannot launch.
    pub(super) fn prune_targets(&self) {
        let now = unix_time_ms();
        self.state()
            .targets
            .retain(|_, known| now - known.used_at_ms < TARGET_TTL_MS);
    }

    /// Whether an earlier call found the target's login.
    pub(super) fn knows_target(&self, target: &UsageTarget, identity: &str) -> bool {
        let state = self.state();
        let known = state.targets.get(target);
        known.is_some_and(|known| known.identity == identity)
    }

    /// Adds the report of the Claude account the target runs under. `identity` stands for the
    /// environment, so a login found earlier answers without another discovery. With `answered`
    /// the target has other reports and does not wait for one either.
    pub(super) async fn resolve_target(
        &self,
        target: &UsageTarget,
        identity: &str,
        environment: &ProviderUsageEnvironment,
        answered: bool,
        reports: &TargetReports,
    ) {
        let now = unix_time_ms();
        let previous = self
            .state()
            .targets
            .get_mut(target)
            .filter(|known| known.identity == identity)
            .map(|known| {
                known.used_at_ms = now;
                (known.login.clone(), known.found_at_ms)
            });
        let discover = || {
            let service = self.clone();
            let (target, identity) = (target.clone(), identity.to_owned());
            let (environment, reports) = (environment.clone(), reports.clone());
            tokio::spawn(async move {
                service
                    .discover_target(&target, &identity, &environment, &reports)
                    .await;
            })
        };
        let Some((login, found_at_ms)) = previous else {
            let discovery = discover();
            if !answered {
                let _ = discovery.await;
            }
            return;
        };
        let known = self.known_target(&login);
        let fresh = matches!(known, TargetReport::Ready { stale: false, .. });
        reports.put(&login.id, known);
        if now - found_at_ms >= DISCOVERY_TTL_MS {
            discover();
        }
        if !fresh {
            let entry = self.fetch_login(&login, false, None).await;
            reports.update(&login.id, TargetReport::ready(entry, false));
        }
    }

    async fn discover_target(
        &self,
        target: &UsageTarget,
        identity: &str,
        environment: &ProviderUsageEnvironment,
        reports: &TargetReports,
    ) {
        let store = login_store(environment, target.1.as_deref());
        let own = matches!(store, Some(LoginStore::Daemon));
        let harness = if own {
            HARNESS_LABEL
        } else {
            &environment.label
        };
        let found = match store {
            Some(store) => self.find_login(store, harness).await,
            None => None,
        };
        if own {
            // What agents on the daemon's login observe updates this account.
            self.set_active_report(found.as_ref());
            if let Some(found) = &found {
                self.state().remember_own(found.login.clone());
            }
        }
        let Some(found) = found else {
            self.state().targets.remove(target);
            reports.replace(SOURCE_ID, Vec::new());
            return;
        };
        let now = unix_time_ms();
        let login = TargetLogin {
            login: found.login.clone(),
            identity: identity.to_owned(),
            found_at_ms: now,
            used_at_ms: now,
        };
        self.state().targets.insert(target.clone(), login);
        let id = found.login.id.clone();
        let known = self.known_target(&found.login);
        let fresh = matches!(known, TargetReport::Ready { stale: false, .. });
        reports.replace(SOURCE_ID, vec![(id.clone(), known)]);
        if !fresh || found.mismatch {
            let entry = self.fetch_found(found, false).await;
            reports.update(&id, TargetReport::ready(entry, false));
        }
    }

    /// The login's cached report, else a fresh one through another login of the account.
    fn known_target(&self, login: &Login) -> TargetReport {
        let mut state = self.state();
        let now = unix_time_ms();
        state.promote_due(&login.cache_key, now, None);
        let exact = state.cache.get(&login.cache_key);
        let cached = exact
            .filter(|cached| now < cached.stale_at_ms)
            .or_else(|| {
                state.cache.values().find(|cached| {
                    cached.entry.id == login.id
                        && now < cached.stale_at_ms
                        && matches!(cached.entry.report, UsageEntryReport::Available(_))
                })
            })
            .or(exact);
        match cached {
            Some(cached) => {
                TargetReport::ready(login.present(&cached.entry), now >= cached.stale_at_ms)
            }
            None => TargetReport::Pending {
                source_id: SOURCE_ID.to_owned(),
                source_label: SOURCE_LABEL.to_owned(),
                account: login.account.label.clone(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(report: Value, extra: Value) -> UsageReportEntry {
        let mut entry = json!({
            "id": "acme:me",
            "account": {"label": "me"},
            "fetchedAt": "2026-12-14T00:00:00.000Z",
            "sourceId": "acme",
            "sourceLabel": "Acme",
            "icon": "<svg/>",
            "report": report,
        });
        entry.as_object_mut().unwrap().extend(fields(extra));
        serde_json::from_value(entry).unwrap()
    }

    fn usage() -> Value {
        json!({
            "status": "available",
            "planLabel": "Pro",
            "windows": [{
                "id": "weekly", "label": "Weekly", "shortLabel": "wk", "summary": true,
                "usedPct": 40.0, "remainingPct": 60.0, "resetsAt": "2026-12-20T00:00:00.000Z",
                "durationSeconds": 604_800.0, "tone": "default",
            }],
            "balances": [{
                "id": "credits", "label": "Credits", "shortLabel": "cr", "remaining": 4.5,
                "unit": "usd", "tone": "warning",
            }],
            "details": [],
        })
    }

    #[test]
    fn projection_keeps_what_a_choice_needs() {
        let at = "2026-12-14T00:00:00.000Z";
        let mut expected = json!({
            "status": "available", "sourceId": "acme", "sourceLabel": "Acme", "account": "me",
            "fetchedAt": at, "successfulAt": at, "stale": true, "planLabel": "Pro",
            "windows": [{
                "id": "weekly", "label": "Weekly", "usedPct": 40.0, "remainingPct": 60.0,
                "resetsAt": "2026-12-20T00:00:00.000Z",
            }],
            "balances": [{"id": "credits", "label": "Credits", "remaining": 4.5, "unit": "usd"}],
        });
        let available = entry(usage(), json!({"successfulAt": at}));
        assert_eq!(TargetReport::ready(available, true).project(), expected);

        // A failure still tells what the account had before.
        let failed = entry(
            json!({"status": "error", "error": "busy", "retryAt": "2026-12-14T01:00:00.000Z"}),
            json!({"lastSuccessful": {"fetchedAt": at, "report": usage()}, "refresh": "manual"}),
        );
        let fields = expected.as_object_mut().unwrap();
        fields.remove("stale");
        fields.remove("successfulAt");
        expected["status"] = json!("error");
        expected["error"] = json!("busy");
        expected["retryAt"] = json!("2026-12-14T01:00:00.000Z");
        expected["lastSuccessfulAt"] = json!(at);
        expected["refresh"] = json!("manual");
        assert_eq!(TargetReport::ready(failed, false).project(), expected);

        let pending = TargetReport::Pending {
            source_id: "acme".into(),
            source_label: "Acme".into(),
            account: None,
        };
        assert_eq!(
            pending.project(),
            json!({"status": "pending", "sourceId": "acme", "sourceLabel": "Acme"})
        );
    }

    #[test]
    fn the_most_telling_report_of_an_account_wins() {
        let at = "2026-12-14T00:00:00.000Z";
        let error = json!({"status": "error", "error": "busy"});
        let success = json!({"lastSuccessful": {"fetchedAt": at, "report": usage()}});
        let ordered = [
            TargetReport::Pending {
                source_id: "acme".into(),
                source_label: "Acme".into(),
                account: None,
            },
            TargetReport::ready(entry(error.clone(), json!({})), false),
            TargetReport::ready(entry(error, success), false),
            TargetReport::ready(entry(usage(), json!({})), true),
            TargetReport::ready(entry(usage(), json!({})), false),
            TargetReport::ready(
                entry(usage(), json!({"successfulAt": "2026-12-14T02:00:00.000Z"})),
                false,
            ),
        ];
        assert!(ordered.is_sorted_by(|a, b| a.compare(b).is_lt()));
    }
}
