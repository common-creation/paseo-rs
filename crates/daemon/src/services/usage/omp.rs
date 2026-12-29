//! What `omp usage --json` reports for each account that Oh My Pi is signed in to (upstream
//! `plugins/omp-usage-source`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use paseo_protocol::{
    AvailableUsageReport, OptionalNullable, UsageBalance, UsageBalanceUnit, UsageTone, UsageWindow,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::builtin::{Launch, LoginScope, UsageHost, is_wrapper_launch};
use super::launches::{plain_env, recall, remember};
use super::tone_from_used_pct;
use super::vendor::{
    Report, amount, balance, expired, rejected, report_json, tone_from_remaining, window,
};
use crate::integrations::{UsageCommand, sha256_hex};
use crate::router::iso8601_utc_from_unix_ms;

const PROVIDER: &str = "omp";
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    launch: String,
    account_key: String,
}

/// The answer of one run of the command.
enum Snapshot {
    Accounts(Vec<Account>),
    /// OMP is missing, or too old for the command.
    Unsupported,
    Unreadable(&'static str),
    Failed(String),
}

struct Account {
    /// The vendor, such as `anthropic`.
    vendor: String,
    key: String,
    label: String,
    report: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    generated_at: Option<f64>,
    reports: Vec<Value>,
    accounts_without_usage: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VendorReport {
    provider: String,
    fetched_at: Option<f64>,
    #[serde(default)]
    limits: Vec<Value>,
    #[serde(default)]
    metadata: Map<String, Value>,
}

#[derive(Deserialize)]
struct Limit {
    id: String,
    label: Option<String>,
    #[serde(default)]
    scope: LimitScope,
    window: Option<LimitWindow>,
    #[serde(default)]
    amount: LimitAmount,
    status: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LimitScope {
    account_id: Option<String>,
    project_id: Option<String>,
    org_id: Option<String>,
    model_id: Option<String>,
    tier: Option<String>,
    window_id: Option<String>,
    shared: Option<bool>,
    shared_group: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitWindow {
    id: Option<String>,
    label: Option<String>,
    duration_ms: Option<f64>,
    resets_at: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LimitAmount {
    used: Option<f64>,
    limit: Option<f64>,
    remaining: Option<f64>,
    used_fraction: Option<f64>,
    remaining_fraction: Option<f64>,
    unit: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SilentAccount {
    provider: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    email: Option<String>,
    account_id: Option<String>,
    project_id: Option<String>,
    org_id: Option<String>,
    org_name: Option<String>,
    expires: Option<f64>,
    usage_auth_rejected: Option<f64>,
}

#[derive(Default)]
struct Identity {
    vendor: String,
    email: Option<String>,
    account_id: Option<String>,
    org_id: Option<String>,
    org_name: Option<String>,
    project_id: Option<String>,
    credential_id: Option<String>,
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Result<Value, String> {
    let agent = scope.provider.is_some();
    if agent && scope.provider.as_deref() != Some(PROVIDER) {
        return Ok(json!([]));
    }
    let launch = match &scope.launch {
        Some(launch) => Launch {
            env: scope.variables.clone(),
            ..launch.clone()
        },
        None => {
            let mut env = host.variables();
            env.extend(scope.variables.clone());
            Launch {
                command: "omp".to_owned(),
                args: Vec::new(),
                env,
            }
        }
    };
    let locator = remember(launch.clone());
    let snapshot = snapshot(host, &locator, &launch);
    let accounts = match &*snapshot {
        Snapshot::Accounts(accounts) => accounts,
        Snapshot::Unsupported | Snapshot::Unreadable(_) => return Ok(json!([])),
        Snapshot::Failed(error) => return Err(error.clone()),
    };
    let vendor = scope.model_provider().map(|id| id.trim().to_lowercase());
    let vendor = vendor.filter(|vendor| !vendor.is_empty());
    let accounts = accounts
        .iter()
        .filter(|account| vendor.as_ref().is_none_or(|own| *own == account.vendor))
        .map(|account| {
            let input = Input {
                launch: locator.clone(),
                account_key: account.key.clone(),
            };
            json!({
                "key": account.key,
                "label": account.label,
                "harness": "OMP",
                "provider": PROVIDER,
                "input": input,
                "report": account.report,
            })
        });
    Ok(accounts.collect())
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Result<Value, String> {
    let input: Input = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let launch = recall(&input.launch).ok_or("Oh My Pi launch no longer exists")?;
    match &*snapshot(host, &input.launch, &launch) {
        Snapshot::Accounts(accounts) => {
            let mut accounts = accounts.iter();
            let account = accounts.find(|account| account.key == input.account_key);
            let account = account.ok_or("Oh My Pi account no longer exists")?;
            Ok(account.report.clone())
        }
        Snapshot::Unsupported => {
            Err("Installed Oh My Pi does not support `omp usage --json`.".to_owned())
        }
        Snapshot::Unreadable(error) => Err((*error).to_owned()),
        Snapshot::Failed(error) => Err(error.clone()),
    }
}

/// Runs the command once for everyone who asks while it runs.
fn snapshot(host: &dyn UsageHost, locator: &str, launch: &Launch) -> Arc<Snapshot> {
    type Running = BTreeMap<String, Arc<OnceLock<Arc<Snapshot>>>>;
    static RUNNING: Mutex<Running> = Mutex::new(BTreeMap::new());
    let running = || RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let shared = Arc::clone(running().entry(locator.to_owned()).or_default());
    let snapshot = shared.get_or_init(|| {
        let snapshot = Arc::new(run(host, launch));
        running().remove(locator);
        snapshot
    });
    Arc::clone(snapshot)
}

fn run(host: &dyn UsageHost, launch: &Launch) -> Snapshot {
    static UNSUPPORTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            "(?i)nonexistent flag|unknown (?:command|flag|option)|unexpected argument\
             |unrecognized (?:option|flag)|no such command|command .* not found\
             |is not recognized as an internal or external command\
             |is not recognized as the name of a cmdlet|did you mean",
        )
        .expect("static regex")
    });
    let mut args = launch.args.clone();
    args.extend(["usage", "--json"].map(str::to_owned));
    let output = host.run(&UsageCommand {
        program: &launch.command,
        args: &args,
        env: &plain_env(launch),
        timeout: TIMEOUT,
    });
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            return match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => Snapshot::Unsupported,
                io::ErrorKind::TimedOut => {
                    Snapshot::Failed("Oh My Pi usage command timed out.".to_owned())
                }
                _ => Snapshot::Failed(error.to_string()),
            };
        }
    };
    if output.code != Some(0) {
        let all = format!("{}\n{}", output.stderr, output.stdout);
        if UNSUPPORTED.is_match(&all) || is_help(&all) {
            return Snapshot::Unsupported;
        }
        let mut lines = output.stderr.lines().chain(output.stdout.lines());
        let reason = lines.find(|line| !line.trim().is_empty());
        let reason = reason.map(|line| line.trim().to_owned());
        return Snapshot::Failed(reason.unwrap_or_else(|| {
            let code = output
                .code
                .map_or("unknown".to_owned(), |code| code.to_string());
            format!("Oh My Pi usage command exited with code {code}.")
        }));
    }
    let text = output.stdout.trim();
    if text.is_empty() || !text.starts_with('{') && is_help(text) {
        return Snapshot::Unsupported;
    }
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return Snapshot::Unreadable("Oh My Pi returned invalid usage JSON.");
    };
    match serde_json::from_value(payload) {
        Ok(payload) => Snapshot::Accounts(accounts(payload, launch, host.now_ms())),
        Err(_) => Snapshot::Unreadable("Oh My Pi returned an unexpected usage payload."),
    }
}

fn is_help(text: &str) -> bool {
    static HELP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:USAGE|Usage:|Commands:|FLAGS)\b").expect("static regex")
    });
    HELP.is_match(text)
}

fn valid<T: serde::de::DeserializeOwned>(entries: Vec<Value>) -> impl Iterator<Item = T> {
    let entries = entries.into_iter();
    entries.filter_map(|entry| serde_json::from_value(entry).ok())
}

fn accounts(payload: Payload, launch: &Launch, now_ms: i64) -> Vec<Account> {
    let now_ms = payload.generated_at.map_or(now_ms, |at| at as i64);
    let mut found: Vec<(Identity, Report)> = Vec::new();
    for report in valid::<VendorReport>(payload.reports) {
        let limits: Vec<Limit> = valid(report.limits)
            .filter(|limit: &Limit| !limit.id.is_empty())
            .collect();
        let identity = Identity::of_report(&report.provider, &report.metadata, &limits);
        let report = usage_report(&report.metadata, report.fetched_at, &limits);
        found.push((identity, Ok(report)));
    }
    let silent = payload.accounts_without_usage.unwrap_or_default();
    for account in valid::<SilentAccount>(silent) {
        if let Some(report) = silent_report(&account, now_ms) {
            found.push((Identity::of_account(account), report));
        }
    }
    found.retain(|(identity, _)| !identity.vendor.is_empty());

    let mut same_email: HashMap<_, usize> = HashMap::new();
    for (identity, _) in &found {
        *same_email.entry(identity.email_key()).or_default() += 1;
    }
    let store = store_identity(launch);
    let mut slots: HashMap<String, usize> = HashMap::new();
    let mut seeds: HashMap<String, usize> = HashMap::new();
    let accounts = found.into_iter().map(|(identity, report)| {
        let slot = slots.entry(identity.vendor.clone()).or_default();
        let mut seed = identity.seed(&store, *slot);
        *slot += 1;
        let seen = seeds.entry(seed.clone()).or_default();
        if *seen > 0 {
            let credential = identity.credential_id.clone();
            seed = format!("{seed}#{}", credential.unwrap_or_else(|| seen.to_string()));
        }
        *seen += 1;
        let several = identity.email.is_some() && same_email[&identity.email_key()] > 1;
        let digest = sha256_hex(seed.as_bytes());
        Account {
            key: format!("{}.{}", slug(&identity.vendor), &digest[..32]),
            label: identity.label(several),
            vendor: identity.vendor,
            // Neither an available nor an unavailable report is an error.
            report: report_json(report).unwrap_or_default(),
        }
    });
    accounts.collect()
}

fn trimmed(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn slug(vendor: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut slug = String::new();
    for c in vendor.chars() {
        if allowed(c) {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(32).collect();
    if slug.is_empty() {
        "account".to_owned()
    } else {
        slug
    }
}

impl Identity {
    fn of_report(vendor: &str, metadata: &Map<String, Value>, limits: &[Limit]) -> Self {
        let named = limits.iter().map(|limit| &limit.scope).find(|scope| {
            let ids = [&scope.account_id, &scope.org_id, &scope.project_id];
            ids.into_iter().flatten().any(|id| !id.is_empty())
        });
        let own = |name: &str| trimmed(metadata.get(name).and_then(Value::as_str));
        let scoped = |id: fn(&LimitScope) -> &Option<String>| trimmed(id(named?).as_deref());
        Self {
            vendor: vendor.trim().to_lowercase(),
            email: own("email"),
            account_id: own("accountId").or_else(|| scoped(|scope| &scope.account_id)),
            org_id: own("orgId").or_else(|| scoped(|scope| &scope.org_id)),
            org_name: own("orgName"),
            project_id: own("projectId").or_else(|| scoped(|scope| &scope.project_id)),
            credential_id: metadata
                .get("credentialId")
                .and_then(super::vendor::text_of),
        }
    }

    fn of_account(account: SilentAccount) -> Self {
        Self {
            vendor: account.provider.trim().to_lowercase(),
            email: trimmed(account.email.as_deref()),
            account_id: trimmed(account.account_id.as_deref()),
            org_id: trimmed(account.org_id.as_deref()),
            org_name: trimmed(account.org_name.as_deref()),
            project_id: trimmed(account.project_id.as_deref()),
            credential_id: None,
        }
    }

    fn email_key(&self) -> (String, Option<String>) {
        let email = self.email.as_ref().map(|email| email.to_lowercase());
        (self.vendor.clone(), email)
    }

    /// What the key of the account comes from: its ids, or else its place in OMP's store.
    fn seed(&self, store: &str, slot: usize) -> String {
        let mut seed = json!({"provider": self.vendor});
        let ids = [
            ("accountId", &self.account_id),
            ("orgId", &self.org_id),
            ("projectId", &self.project_id),
            ("email", &self.email),
        ];
        let mut known = false;
        for (name, id) in ids {
            if let Some(id) = id {
                seed[name] = json!(id.to_lowercase());
                known = true;
            }
        }
        if !known {
            seed["store"] = json!(store);
            match &self.credential_id {
                Some(id) => seed["credentialId"] = json!(id),
                None => seed["slot"] = json!(slot),
            }
        }
        seed.to_string()
    }

    /// `several` accounts of the vendor may have the same email.
    fn label(&self, several: bool) -> String {
        let vendor = vendor_name(&self.vendor);
        let ids = [
            &self.email,
            &self.org_name,
            &self.account_id,
            &self.project_id,
        ];
        let Some(primary) = ids.into_iter().flatten().next() else {
            return vendor;
        };
        let qualifiers = [&self.org_name, &self.org_id, &self.account_id];
        let qualifier = qualifiers.into_iter().flatten().next();
        match qualifier.filter(|id| several && id.to_lowercase() != primary.to_lowercase()) {
            Some(qualifier) => format!("{vendor} · {primary} ({qualifier})"),
            None => format!("{vendor} · {primary}"),
        }
    }
}

fn vendor_name(vendor: &str) -> String {
    let known = match vendor {
        "anthropic" => "Anthropic",
        "openai-codex" => "OpenAI Codex",
        "github-copilot" => "GitHub Copilot",
        "cursor" => "Cursor",
        "kimi-code" | "kimi-code-global" => "Kimi",
        "minimax-code" => "MiniMax",
        "opencode-go" => "OpenCode Go",
        "muse-code" => "Muse Code",
        "xai-oauth" => "xAI",
        "zai" => "Z.AI",
        "ollama" => "Ollama",
        "ollama-cloud" => "Ollama Cloud",
        "kiro" => "Kiro",
        "devin" => "Devin",
        "factory-droid" => "Factory Droid",
        "cline-pass" => "Cline",
        "alibaba-token-plan" => "Alibaba",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let words = vendor.split(['-', '_']).filter(|word| !word.is_empty());
    let words = words.map(|word| {
        let mut letters = word.chars();
        let first = letters.next().into_iter().flat_map(char::to_uppercase);
        first.chain(letters).collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Names the store of logins that a launch uses. Other variables, such as `TZ`, do not change it,
/// but a command of the user's own may.
fn store_identity(launch: &Launch) -> String {
    let set = |name: &str| trimmed(launch.env.get(name).map(String::as_str));
    let (mut profile, mut args) = (None, Vec::new());
    let mut all = launch.args.iter();
    while let Some(arg) = all.next() {
        if arg == "--profile" {
            profile = Some(trimmed(all.next().map(String::as_str)));
        } else if let Some(name) = arg.strip_prefix("--profile=") {
            profile = Some(trimmed(Some(name)));
        } else {
            args.push(arg.clone());
        }
    }
    let profile = profile
        .flatten()
        .or_else(|| match launch.env.get("OMP_PROFILE") {
            Some(_) => set("OMP_PROFILE"),
            None => set("PI_PROFILE"),
        });
    // Written as upstream does, since the ids of reports come from it.
    let broker = set("OMP_AUTH_BROKER_URL");
    let mut identity = match &broker {
        Some(url) => json!({"kind": "broker", "url": normal_url(url)}),
        None => json!({"kind": "local"}),
    };
    if let Some(profile) = profile {
        identity["profile"] = json!(profile);
    }
    if !args.is_empty() || is_wrapper_launch(Some(launch), "omp", &[]) {
        identity["customCommand"] = json!({"command": launch.command, "args": args});
    }
    if broker.is_none() {
        let names = [
            "PI_CODING_AGENT_DIR",
            "PI_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "HOME",
            "USERPROFILE",
        ];
        let set = names
            .into_iter()
            .filter_map(|name| Some((name, set(name)?)));
        identity["dirs"] = set
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .collect();
    }
    identity.to_string()
}

fn normal_url(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/');
    match url::Url::parse(raw) {
        Ok(url) if url.has_host() => {
            let host = url.host_str().unwrap_or_default().to_lowercase();
            let port = url
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let path = url.path().trim_end_matches('/');
            format!("{}://{host}{port}{path}", url.scheme())
        }
        _ => raw.to_lowercase(),
    }
}

/// Of an account that OMP has no usage for, whether its login is the reason.
fn silent_report(account: &SilentAccount, now_ms: i64) -> Option<Report> {
    if account.kind.as_deref() != Some("oauth") {
        return None;
    }
    if let Some(status @ (401.0 | 403.0)) = account.usage_auth_rejected {
        return Some(Err(rejected(status as u16, Some(PROVIDER))));
    }
    let expires = account.expires.map(|at| at as i64);
    let expires = expires.filter(|at| *at <= now_ms)?;
    Some(Err(expired(expires, Some(PROVIDER))))
}

fn usage_report(
    metadata: &Map<String, Value>,
    fetched_at: Option<f64>,
    limits: &[Limit],
) -> AvailableUsageReport {
    let (mut windows, mut spent, mut balances) = (Vec::new(), Vec::new(), Vec::new());
    let (mut window_ids, mut balance_ids) = (HashSet::new(), HashSet::new());
    for limit in limits {
        let label = trimmed(limit.label.as_deref())
            .or_else(|| limit.window.as_ref()?.label.clone())
            .unwrap_or_else(|| limit.id.clone());
        let used = used_pct(&limit.amount);
        let balance = limit_balance(limit, &label, used);
        let is_balance = balance.is_some();
        balances.extend(balance.map(|balance| UsageBalance {
            id: unique(&limit.id, &mut balance_ids),
            ..balance
        }));
        let Some(used) = used else {
            continue;
        };
        let mut window = limit_window(limit, label, used);
        if limit.window.is_some() || !is_balance {
            window.id = unique(&limit.id, &mut window_ids);
            windows.push(window);
        } else {
            window.summary = Some(true);
            spent.push(window);
        }
    }
    // Without a period, a balance only becomes a window when there is no other.
    if windows.is_empty() {
        windows = spent;
        for window in &mut windows {
            window.id = unique(&window.id, &mut window_ids);
        }
    }
    if windows.iter().all(|window| window.summary.is_none()) {
        for window in windows.iter_mut().take(2) {
            window.summary = Some(true);
        }
    }
    let plan = ["subscriptionPlan", "planType", "plan"]
        .iter()
        .find_map(|name| trimmed(metadata.get(*name)?.as_str()));
    let observed_at = fetched_at.filter(|at| *at > 0.0);
    AvailableUsageReport {
        plan_label: plan,
        observed_at: observed_at.map(|at| iso8601_utc_from_unix_ms(at as i64)),
        windows,
        balances: Some(balances),
        details: Some(Vec::new()),
    }
}

fn unique(id: &str, taken: &mut HashSet<String>) -> String {
    let mut candidate = id.to_owned();
    let mut suffix = 2;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{id}_{suffix}");
        suffix += 1;
    }
    candidate
}

fn used_pct(amount: &LimitAmount) -> Option<f64> {
    let limit = amount.limit.filter(|limit| *limit > 0.0);
    let counted = || Some(amount.used? / limit? * 100.0);
    let percent = || {
        amount
            .used
            .filter(|_| amount.unit.as_deref() == Some("percent"))
    };
    let left = || Some((1.0 - amount.remaining_fraction?).max(0.0) * 100.0);
    let used = amount.used_fraction.map(|used| used * 100.0);
    used.or_else(counted).or_else(percent).or_else(left)
}

fn tone(status: Option<&str>, used: f64) -> UsageTone {
    match status {
        Some("exhausted") => UsageTone::Danger,
        Some("warning") => UsageTone::Warning,
        _ => tone_from_used_pct(Some(used)),
    }
}

fn reset_time(limit: &Limit) -> Option<String> {
    let at = limit.window.as_ref()?.resets_at.filter(|at| *at > 0.0)?;
    Some(iso8601_utc_from_unix_ms(at as i64))
}

fn limit_balance(limit: &Limit, label: &str, used_pct: Option<f64>) -> Option<UsageBalance> {
    let LimitAmount {
        used,
        limit: cap,
        remaining,
        ..
    } = limit.amount;
    let unit = match limit.amount.unit.as_deref()? {
        "usd" => UsageBalanceUnit::Usd,
        "credits" => UsageBalanceUnit::Credits,
        "requests" => UsageBalanceUnit::Requests,
        "tokens" => UsageBalanceUnit::Tokens,
        _ => return None,
    };
    used.or(remaining).or(cap)?;
    let remaining = remaining.or_else(|| Some((cap? - used?).max(0.0)));
    Some(UsageBalance {
        short_label: None,
        used: amount(used),
        remaining: amount(remaining),
        limit: amount(cap),
        resets_at: reset_time(limit).map_or(OptionalNullable::Missing, OptionalNullable::Value),
        tone: Some(used_pct.map_or_else(
            || tone_from_remaining(remaining),
            |used| tone(limit.status.as_deref(), used),
        )),
        ..balance(&limit.id, label, "", unit)
    })
}

fn limit_window(limit: &Limit, label: String, used: f64) -> UsageWindow {
    let scope = &limit.scope;
    let period = limit.window.as_ref();
    let seconds = period
        .and_then(|window| window.duration_ms)
        .filter(|ms| *ms > 0.0)
        .map(|ms| (ms / 1000.0).round());
    let id = period.and_then(|window| window.id.as_deref());
    let short = short_period(id.or(scope.window_id.as_deref()), seconds);
    let tier = trimmed(scope.tier.as_deref());
    let short_label = match (short, tier) {
        (Some(period), Some(tier)) => Some(format!("{period} {tier}")),
        (period, tier) => period.or(tier),
    };
    // One that all models share, without a tier of its own.
    let summary = scope.shared == Some(true)
        && scope.model_id.is_none()
        && scope.shared_group.is_none()
        && scope.tier.is_none();
    UsageWindow {
        short_label,
        summary: summary.then_some(true),
        duration_seconds: seconds,
        tone: Some(tone(limit.status.as_deref(), used)),
        ..window(limit.id.clone(), label, Some(used), reset_time(limit))
    }
}

fn short_period(id: Option<&str>, seconds: Option<f64>) -> Option<String> {
    let id = id.map(|id| id.trim().to_lowercase());
    let known = match id.as_deref() {
        Some("5h") => Some("5h"),
        Some("7d" | "weekly") => Some("wk"),
        Some("monthly" | "30d") => Some("mo"),
        Some("daily" | "1d" | "24h") => Some("1d"),
        _ if seconds == Some(604_800.0) => Some("wk"),
        _ => None,
    };
    if let Some(known) = known {
        return Some(known.to_owned());
    }
    let units = [(86_400.0, "d"), (3600.0, "h"), (60.0, "m")];
    let counted = seconds.and_then(|seconds| {
        let (size, unit) = units.into_iter().find(|(size, _)| seconds % size == 0.0)?;
        Some(format!("{}{unit}", seconds / size))
    });
    counted.or(id.filter(|id| !id.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Omp;
    use super::super::testing::{Machine, NOW};
    use super::*;
    use crate::integrations::UsageCommandOutput;

    /// Runs of the same launch are shared, even by tests.
    fn machine() -> Machine {
        let mut machine = Machine::new();
        let home = machine.path("");
        machine.set("HOME", &home);
        machine
    }

    fn shows(machine: &mut Machine, payload: &Value) {
        machine.prints(0, &payload.to_string());
    }

    fn labels(accounts: &[Value]) -> Vec<&str> {
        let labels = accounts.iter().map(|account| account["label"].as_str());
        labels.map(Option::unwrap).collect()
    }

    #[test]
    fn each_account_comes_with_its_report() {
        let mut machine = machine();
        let five_hours = json!({"id": "5h", "durationMs": 18_000_000, "resetsAt": NOW * 1000});
        shows(
            &mut machine,
            &json!({
                "reports": [
                    {"provider": "anthropic", "fetchedAt": NOW * 1000,
                     "metadata": {"email": "Me@example.test", "planType": "max"},
                     "limits": [
                        {"id": "5h", "label": "5 Hour", "window": five_hours,
                         "scope": {"shared": true}, "amount": {"usedFraction": 0.75}},
                        {"id": "opus", "window": {"id": "7d", "label": "Opus week"},
                         "scope": {"tier": "opus"}, "status": "exhausted",
                         "amount": {"unit": "percent", "used": 12}},
                        {"id": "opus", "amount": {"remainingFraction": 0.5}},
                        {"id": "", "amount": {"usedFraction": 1}},
                        {"id": "bad", "amount": "x"},
                     ]},
                    {"provider": "new_vendor", "limits": [
                        {"id": "credits", "label": "Credits", "status": "warning",
                         "amount": {"unit": "credits", "used": 30, "limit": 40}}]},
                    {"limits": []},
                ],
            }),
        );
        let accounts = machine.accounts(Omp);
        assert_eq!(
            labels(&accounts),
            ["Anthropic · Me@example.test", "New Vendor"]
        );
        let at = "2027-01-15T08:00:00.000Z";
        let expected = json!({"status": "available", "planLabel": "max", "observedAt": at,
            "windows": [
                {"id": "5h", "label": "5 Hour", "shortLabel": "5h", "summary": true,
                 "usedPct": 75.0, "remainingPct": 25.0, "resetsAt": at,
                 "durationSeconds": 18000.0, "tone": "warning"},
                {"id": "opus", "label": "Opus week", "shortLabel": "wk opus", "usedPct": 12.0,
                 "remainingPct": 88.0, "resetsAt": null, "tone": "danger"},
                {"id": "opus_2", "label": "opus", "usedPct": 50.0, "remainingPct": 50.0,
                 "resetsAt": null, "tone": "ok"},
            ],
            "balances": [], "details": []});
        assert_eq!(accounts[0]["report"], expected);
        let balance = json!([{"id": "credits", "label": "Credits", "used": 30.0,
            "remaining": 10.0, "limit": 40.0, "unit": "credits", "tone": "warning"}]);
        assert_eq!(accounts[1]["report"]["balances"], balance);
        let window = &accounts[1]["report"]["windows"][0];
        assert_eq!(
            (&window["usedPct"], &window["summary"]),
            (&json!(75.0), &json!(true))
        );
        for account in &accounts {
            let report = Omp.fetch_on(&machine, account["input"].clone());
            assert_eq!(report.as_ref(), Ok(&account["report"]));
        }
        let of = |model: &str| machine.session(Omp, "omp", model).len();
        assert_eq!((of("anthropic/claude"), of("openai/x"), of("")), (1, 0, 2));
        assert!(machine.session(Omp, "pi", "anthropic/claude").is_empty());
    }

    #[test]
    fn accounts_are_told_apart() {
        let mut machine = machine();
        let of = |metadata: Value| json!({"provider": "openai-codex", "metadata": metadata});
        let email = "a@example.test";
        let mut payload = json!({"reports": [
            of(json!({"email": email, "accountId": "one", "orgName": "Work"})),
            of(json!({"email": email, "accountId": "two"})),
            of(json!({"email": email, "accountId": "two"})),
            of(json!({})),
            of(json!({"credentialId": 7})),
        ]});
        shows(&mut machine, &payload);
        let keys = |machine: &Machine| -> Vec<String> {
            let accounts = machine.accounts(Omp).into_iter();
            accounts
                .map(|account| account["key"].as_str().unwrap().to_owned())
                .collect()
        };
        let first = keys(&machine);
        assert_eq!(first.iter().collect::<HashSet<_>>().len(), 5);
        assert!(
            first
                .iter()
                .all(|key| key.starts_with("openai-codex.") && key.len() == 45)
        );
        assert_eq!(
            labels(&machine.accounts(Omp)),
            [
                "OpenAI Codex · a@example.test (Work)",
                "OpenAI Codex · a@example.test (two)",
                "OpenAI Codex · a@example.test (two)",
                "OpenAI Codex",
                "OpenAI Codex",
            ]
        );
        // Neither usage nor unrelated variables change the keys; another store does.
        payload["reports"][0]["metadata"]["plan"] = json!("pro");
        shows(&mut machine, &payload);
        machine.set("TZ", "UTC");
        assert_eq!(keys(&machine), first);
        machine.set("PI_CONFIG_DIR", "/other");
        let other = keys(&machine);
        assert_eq!(other[..3], first[..3]);
        assert_ne!(other[3], first[3]);
        assert_ne!(other[4], first[4]);
    }

    #[test]
    fn a_login_without_usage_says_why() {
        let mut machine = machine();
        shows(
            &mut machine,
            &json!({"generatedAt": 5000, "reports": [], "accountsWithoutUsage": [
                {"provider": "anthropic", "type": "oauth", "usageAuthRejected": 401},
                {"provider": "kiro", "type": "oauth", "expires": 5000, "email": "k@x"},
                {"provider": "devin", "type": "oauth", "expires": 5001},
                {"provider": "zai", "type": "api_key", "expires": 1},
            ]}),
        );
        let accounts = machine.accounts(Omp);
        assert_eq!(labels(&accounts), ["Anthropic", "Kiro · k@x"]);
        let problem = |at: usize| accounts[at]["report"]["problem"].clone();
        let rejected = json!({"kind": "rejected", "status": 401, "refreshedBy": "omp"});
        assert_eq!(problem(0), rejected);
        let expired = json!({"kind": "expired", "expiresAt": "1970-01-01T00:00:05.000Z",
            "refreshedBy": "omp"});
        assert_eq!(problem(1), expired);
    }

    #[test]
    fn an_omp_without_the_command_has_no_accounts() {
        let mut machine = machine();
        assert!(machine.accounts(Omp).is_empty());
        let input = json!({"launch": "unknown", "accountKey": "x"});
        assert!(Omp.fetch_on(&machine, input).is_err());
        for (code, stdout) in [
            (0, ""),
            (0, "Commands:x"),
            (0, "[1"),
            (0, r#"{"reports": 1}"#),
            (1, "Error: unknown command usage"),
        ] {
            machine.prints(code, stdout);
            assert!(machine.accounts(Omp).is_empty(), "{stdout}");
        }
        let global = json!({"kind": "global"});
        let error = |machine: &Machine| Omp.discover_on(machine, &global).unwrap_err();
        machine.prints(3, "\n  network down \nmore");
        assert_eq!(error(&machine), "network down");
        machine.prints(3, "");
        assert_eq!(
            error(&machine),
            "Oh My Pi usage command exited with code 3."
        );
        machine.run = Box::new(|_| Err(io::ErrorKind::TimedOut.into()));
        assert_eq!(error(&machine), "Oh My Pi usage command timed out.");
    }

    #[test]
    fn a_launch_of_its_own_runs_with_its_environment() {
        let mut machine = Machine::new();
        machine.set("HOST_ONLY", "1");
        machine.run = Box::new(|command| {
            assert_eq!(command.program, "/opt/omp");
            assert_eq!(command.args, ["--profile", "work", "usage", "--json"]);
            let env: Vec<_> = command.env.keys().map(String::as_str).collect();
            assert_eq!(env, ["HOME", "NO_COLOR", "OWN"]);
            Ok(UsageCommandOutput {
                code: Some(0),
                stdout: json!({"reports": [{"provider": "kimi-code"}]}).to_string(),
                stderr: String::new(),
            })
        });
        let scope = json!({"kind": "session", "provider": "omp", "env": {"HOME": "/h"},
            "launch": {"command": "/opt/omp", "args": ["--profile", "work"],
                "env": {"OWN": "1"}}});
        assert_eq!(labels(&machine.accounts_of(Omp, scope)), ["Kimi"]);
    }

    #[test]
    fn the_store_is_that_of_the_profile_and_the_broker() {
        let launch = |command: &str, args: &[&str], env: &[(&str, &str)]| {
            store_identity(&Launch {
                command: command.into(),
                args: args.iter().map(|&arg| arg.into()).collect(),
                env: env.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
            })
        };
        assert_eq!(
            launch("my-omp", &["--profile=work", "-x"], &[("HOME", "/h")]),
            r#"{"kind":"local","profile":"work","customCommand":{"command":"my-omp","args":["-x"]},"dirs":{"HOME":"/h"}}"#
        );
        let work = launch("omp", &["--profile", "work"], &[]);
        assert_eq!(
            launch("/x/omp", &["--profile=work"], &[("OMP_PROFILE", "a")]),
            work
        );
        assert_eq!(
            launch("omp", &[], &[("PI_PROFILE", "work"), ("TZ", "x")]),
            work
        );
        assert_ne!(
            launch("omp", &[], &[("PI_PROFILE", "work"), ("OMP_PROFILE", "")]),
            work
        );
        assert_ne!(launch("my-omp", &["--profile", "work"], &[]), work);
        let broker = |url: &str| launch("omp", &[], &[("OMP_AUTH_BROKER_URL", url), ("HOME", url)]);
        assert_ne!(broker("https://a.test/x"), broker("https://b.test/x"));
        assert_eq!(
            normal_url("HTTPS://A.test:8443/x//"),
            "https://a.test:8443/x"
        );
        assert_eq!(normal_url("Broker"), "broker");
    }
}
