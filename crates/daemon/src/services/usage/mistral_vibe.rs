//! The usage of the Mistral Vibe login (upstream `plugins/mistral-vibe-provider`:
//! `credentials.ts` and `usage.ts`). It follows how Vibe 3.2.7 chooses and stores its login, and
//! never writes it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost, get_json, is_wrapper_launch, unavailable};
use super::tone_from_used_pct;
use crate::integrations::sha256_hex;
use crate::router::iso8601_utc_from_unix_ms;
use crate::services::workspace::cursor::base64url_decode;
use crate::services::workspace::iso8601_to_unix_ms;

const PROVIDER: &str = "mistral-vibe";
const API_KEY_ENV: &str = "MISTRAL_API_KEY";
/// Not the older `vibe` service, for which macOS would ask the user.
const API_KEY_SERVICE: &str = "ai.mistral.vibe";
const OIDC_SERVICE: &str = "ai.mistral.vibe.oidc";
const TOKENS: &str = "cli-oidc:v1:tokens";
const TOKENS_FALLBACK: &str = "cli-oidc:v1:tokens:fallback";
const TOKENS_OVERFLOW: &str = "cli-oidc:v1:tokens:overflow";
const MAX_TOKENS_BYTES: u64 = 1_000_000;
const MAX_MECHANISM_BYTES: u64 = 65_536;
const API_ORIGIN: &str = "https://api.mistral.ai";
const DEFAULT_ISSUER: &str = "https://auth.mistral.ai";
/// Issuer, client ID and audience.
const REGISTRATIONS: [(&str, &str, &str); 2] = [
    (
        DEFAULT_ISSUER,
        "829da7e7-628f-4795-829a-8cca609c76d4",
        API_ORIGIN,
    ),
    (
        "https://auth.globalaegis.net",
        "3484b11e-2029-4a52-b289-dc826fc03c00",
        "https://api.globalaegis.net",
    ),
];
const WORKSPACES_PAGE_SIZE: usize = 100;
const WORKSPACES_MAX_PAGES: usize = 10;
const ACCOUNT_SWITCHED: &str =
    "This Mistral Vibe login now belongs to a different account. Refresh the usage list.";

type Variables = BTreeMap<String, String>;

/// Where a login lives, without its secrets.
#[derive(Serialize, Deserialize)]
#[serde(tag = "store", rename_all = "lowercase")]
enum Input {
    Env,
    Keychain,
    Dotenv { path: PathBuf },
    Oidc(Box<OidcInput>),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OidcInput {
    vibe_home: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_store: Option<TokenStore>,
    issuer: String,
    client_id: String,
    audience: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    organization_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    subject_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_org_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TokenStore {
    Keyring,
    File,
}

#[derive(Clone, Deserialize)]
struct Tokens {
    version: u32,
    issuer: String,
    client_id: String,
    audience: String,
    subject: String,
    id_token: String,
    expires_at: f64,
    #[serde(default)]
    id_token_expires_at: Option<f64>,
    #[serde(default)]
    tenant: Option<StoredTenant>,
}

#[derive(Clone, Deserialize)]
struct StoredTenant {
    #[serde(default)]
    selection: String,
    organization_id: String,
    #[serde(default)]
    workspace_id: String,
}

struct Tenant {
    organization: String,
    workspace: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mechanism {
    Oidc,
    ApiKey,
}

#[derive(Deserialize)]
struct PersistedMechanism {
    mechanism: Mechanism,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    ignore_shell_api_key: Option<bool>,
}

/// The accounts of `scope`: the one login that Vibe would use.
pub(super) fn discover(host: &dyn UsageHost, scope: &Value) -> Value {
    let scope = LoginScope::read(host, scope);
    let own = scope.provider.as_deref().is_none_or(|id| id == PROVIDER);
    if !own || is_wrapper_launch(scope.command.as_deref(), "vibe-acp") {
        return json!([]);
    }
    discover_login(host, &scope).into_iter().collect()
}

fn discover_login(host: &dyn UsageHost, scope: &LoginScope) -> Option<Value> {
    let variables = &scope.variables;
    let vibe_home = vibe_home(variables, scope.home.as_deref()?)?;
    let oidc = || oidc_account(host, &vibe_home, variables);
    let api_key = || api_key_account(host, &vibe_home, variables);
    match mechanism(variables, &vibe_home) {
        Some(Mechanism::Oidc) => oidc(),
        Some(Mechanism::ApiKey) => api_key(),
        None if oidc_enabled(variables) => oidc().or_else(api_key),
        None => api_key().or_else(oidc),
    }
}

/// Vibe's `resolve_cli_auth_mechanism`. `None` when the user has not chosen.
fn mechanism(variables: &Variables, vibe_home: &Path) -> Option<Mechanism> {
    if trimmed(variables, "VIBE_AUTH_MECHANISM").is_some_and(|v| v.eq_ignore_ascii_case("api_key"))
    {
        return Some(Mechanism::ApiKey);
    }
    let path = vibe_home.join("auth_mechanism.json");
    let persisted = read_file(&path, MAX_MECHANISM_BYTES)
        .and_then(|text| serde_json::from_str::<PersistedMechanism>(&text).ok());
    if trimmed(variables, API_KEY_ENV).is_none() {
        return persisted.map(|persisted| persisted.mechanism);
    }
    let pinned = persisted.is_some_and(|persisted| {
        persisted.mechanism == Mechanism::Oidc
            && persisted.source.as_deref() == Some("explicit")
            && persisted.ignore_shell_api_key == Some(true)
    });
    Some(if pinned && !is_ci(variables) && oidc_enabled(variables) {
        Mechanism::Oidc
    } else {
        Mechanism::ApiKey
    })
}

fn is_ci(variables: &Variables) -> bool {
    [
        "CI",
        "GITHUB_ACTIONS",
        "BUILDKITE",
        "GITLAB_CI",
        "JENKINS_URL",
        "CIRCLECI",
        "TF_BUILD",
    ]
    .iter()
    .filter_map(|name| trimmed(variables, name))
    .any(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
}

fn oidc_enabled(variables: &Variables) -> bool {
    let value = trimmed(variables, "VIBE_CLI_OIDC_ENABLED").unwrap_or("");
    !["0", "false", "no", "off"]
        .iter()
        .any(|off| value.eq_ignore_ascii_case(off))
}

fn trimmed<'a>(variables: &'a Variables, name: &str) -> Option<&'a str> {
    let value = variables.get(name)?.trim();
    (!value.is_empty()).then_some(value)
}

fn vibe_home(variables: &Variables, home: &Path) -> Option<PathBuf> {
    let Some(configured) = trimmed(variables, "VIBE_HOME") else {
        return Some(home.join(".vibe"));
    };
    if configured == "~" {
        return Some(home.to_path_buf());
    }
    let below_home = configured
        .strip_prefix("~/")
        .or_else(|| configured.strip_prefix("~\\"));
    match below_home {
        Some(rest) => Some(home.join(rest)),
        None => std::path::absolute(configured).ok(),
    }
}

fn read_file(path: &Path, max_bytes: u64) -> Option<String> {
    // Opening something else, such as a FIFO, may block.
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn read_keyring(
    host: &dyn UsageHost,
    variables: &Variables,
    service: &str,
    account: &str,
) -> Option<String> {
    if variables
        .get("VIBE_TEST_DISABLE_KEYRING")
        .map(String::as_str)
        == Some("1")
    {
        return None;
    }
    host.read_keyring(service, account)
}

fn api_key_account(host: &dyn UsageHost, vibe_home: &Path, variables: &Variables) -> Option<Value> {
    if let Some(key) = variables.get(API_KEY_ENV).filter(|key| !key.is_empty()) {
        // Another key than the daemon's cannot be read again, and what Vibe stored is not the
        // account that this one belongs to.
        return (host.variables().get(API_KEY_ENV) == Some(key))
            .then(|| key_account(&Input::Env, "env", API_KEY_ENV));
    }
    let path = vibe_home.join(".env");
    if dotenv_key(&path).is_some() {
        let locator = path.to_string_lossy().into_owned();
        return Some(key_account(&Input::Dotenv { path }, "dotenv", &locator));
    }
    read_keyring(host, variables, API_KEY_SERVICE, API_KEY_ENV)
        .map(|_| key_account(&Input::Keychain, "keychain", API_KEY_SERVICE))
}

fn key_account(input: &Input, store: &str, locator: &str) -> Value {
    json!({
        "key": sha256_hex(format!("mistral-vibe:{store}:{locator}").as_bytes()),
        "harness": "Vibe",
        "provider": PROVIDER,
        "input": input,
    })
}

/// The API key in Vibe's `.env`, read as python-dotenv does: an optional `export`, quotes and a
/// comment after the value. The last assignment wins, even an empty one.
fn dotenv_key(path: &Path) -> Option<String> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^\s*(?:export\s+)?(?:'([^']+)'|([^=#\s]+))\s*=\s*(?:'((?:\\'|[^'])*)'|"((?:\\"|[^"])*)"|(.*))"#,
        )
        .expect("static regex")
    });
    static ESCAPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\\(["'\\])"#).expect("static regex"));
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+#.*").expect("static regex"));
    // Users may link to the file.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let mut found = None;
    for line in text.split(['\n', '\r']) {
        let Some(parts) = LINE.captures(line) else {
            continue;
        };
        let name = parts.get(1).or_else(|| parts.get(2));
        if name.is_none_or(|name| name.as_str() != API_KEY_ENV) {
            continue;
        }
        found = Some(match parts.get(3).or_else(|| parts.get(4)) {
            Some(quoted) => ESCAPE.replace_all(quoted.as_str(), "$1").into_owned(),
            None => {
                let bare = parts.get(5).map_or("", |bare| bare.as_str());
                COMMENT.replace(bare, "").trim_end().to_owned()
            }
        });
    }
    found.filter(|key| !key.is_empty())
}

fn oidc_account(host: &dyn UsageHost, vibe_home: &Path, variables: &Variables) -> Option<Value> {
    let store = trimmed(variables, "VIBE_TOKEN_STORE").map(str::to_ascii_lowercase);
    let token_store = match store.as_deref() {
        None => None,
        Some("keyring") => Some(TokenStore::Keyring),
        Some("file") => Some(TokenStore::File),
        // Such as `memory`, which nobody else can read.
        Some(_) => return None,
    };
    let own = |name: &str| trimmed(variables, name).map(str::to_owned);
    let issuer = own("VIBE_CLI_OIDC_ISSUER").unwrap_or_else(|| DEFAULT_ISSUER.to_owned());
    let known = REGISTRATIONS.iter().find(|(known, _, _)| *known == issuer);
    let client_id =
        own("VIBE_CLI_OIDC_CLIENT_ID").or_else(|| known.map(|(_, id, _)| (*id).to_owned()))?;
    let audience = own("VIBE_CLI_OIDC_AUDIENCE")
        .or_else(|| known.map(|(_, _, audience)| (*audience).to_owned()))?;
    if !is_https_origin(&issuer) || !is_https_origin(&audience) {
        return None;
    }
    let mut input = OidcInput {
        vibe_home: vibe_home.to_path_buf(),
        token_store,
        issuer,
        client_id,
        audience,
        organization_id: own("VIBE_CLI_OIDC_ORGANIZATION_ID"),
        workspace_id: own("VIBE_CLI_OIDC_WORKSPACE_ID"),
        subject_key: String::new(),
        expected_org_id: None,
    };
    let tokens = read_tokens(host, variables, &input)?;
    input.subject_key = subject_key(&tokens);
    input.expected_org_id = known_tenant(&tokens, &input).map(|tenant| tenant.organization);
    let organization = input.expected_org_id.as_deref().unwrap_or("");
    let workspace = match organization {
        "" => input.workspace_id.as_deref().unwrap_or(""),
        _ => "",
    };
    let identity = json!([
        tokens.issuer,
        tokens.client_id,
        tokens.audience,
        tokens.subject,
        organization,
        workspace
    ]);
    let mut account = json!({
        "key": sha256_hex(format!("mistral-vibe:oidc:{identity}").as_bytes()),
        "harness": "Vibe",
        "provider": PROVIDER,
    });
    let claims = claims(&tokens.id_token);
    let email = claims["email"].as_str().map(str::trim);
    if let Some(email) = email.filter(|email| !email.is_empty()) {
        account["label"] = json!(email);
    }
    account["input"] = json!(Input::Oidc(Box::new(input)));
    Some(account)
}

fn is_https_origin(value: &str) -> bool {
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    url::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| !host.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.path(), "" | "/")
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// The tokens in the store that Vibe would read.
fn read_tokens(host: &dyn UsageHost, variables: &Variables, input: &OidcInput) -> Option<Tokens> {
    let keyring = || {
        let raw = read_keyring(host, variables, OIDC_SERVICE, TOKENS)?;
        parse_tokens(&raw, input)
    };
    let entries = || {
        let path = input.vibe_home.join("oidc_tokens.json");
        let stored: Value = serde_json::from_str(&read_file(&path, MAX_TOKENS_BYTES)?).ok()?;
        (stored["version"] == 1).then(|| stored["entries"].clone())
    };
    let entry = |entries: &Option<Value>, name: &str| {
        parse_tokens(entries.as_ref()?.get(name)?.as_str()?, input)
    };
    match input.token_store {
        Some(TokenStore::File) => return entry(&entries(), TOKENS),
        Some(TokenStore::Keyring) => return keyring(),
        None => {}
    }
    let keyring = keyring();
    let entries = entries();
    let fallback = entry(&entries, TOKENS_FALLBACK);
    let plain = entry(&entries, TOKENS);
    match host.os() {
        "macos" => fresher(keyring, fallback).or(plain),
        "linux" if keyring.is_some() => fresher(keyring, fallback),
        "linux" => fresher(fallback, plain),
        _ => fresher(keyring, fresher(entry(&entries, TOKENS_OVERFLOW), plain)).or(fallback),
    }
}

fn parse_tokens(raw: &str, input: &OidcInput) -> Option<Tokens> {
    let raw = raw.trim();
    // `security` prints what is not ASCII as hex.
    let decoded = (!raw.starts_with('{')).then(|| decode_hex(raw)).flatten();
    let tokens: Tokens = serde_json::from_str(decoded.as_deref().unwrap_or(raw)).ok()?;
    let complete = tokens.version == 1
        && !tokens.subject.is_empty()
        && !tokens.id_token.is_empty()
        && tokens
            .tenant
            .as_ref()
            .is_none_or(|tenant| !tenant.organization_id.is_empty());
    let same_client = tokens.issuer == input.issuer
        && tokens.client_id == input.client_id
        && tokens.audience == input.audience;
    (complete && same_client).then_some(tokens)
}

fn decode_hex(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// The claims in a JSON web token, `Null` when it has none.
fn claims(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    let [_, payload, _] = parts[..] else {
        return Value::Null;
    };
    base64url_decode(payload.trim_end_matches('='))
        .and_then(|payload| serde_json::from_slice(&payload).ok())
        .unwrap_or_default()
}

/// The newer of two logins, the first one when neither is.
fn fresher(first: Option<Tokens>, second: Option<Tokens>) -> Option<Tokens> {
    let (Some(one), Some(other)) = (&first, &second) else {
        return first.or(second);
    };
    let issued = |tokens: &Tokens| claims(&tokens.id_token)["iat"].as_f64();
    let newer = match (issued(other), issued(one)) {
        (Some(other), Some(one)) if other != one => other > one,
        _ if other.expires_at != one.expires_at => other.expires_at > one.expires_at,
        _ => other.tenant.is_some() && one.tenant.is_none(),
    };
    if newer { second } else { first }
}

fn known_tenant(tokens: &Tokens, input: &OidcInput) -> Option<Tenant> {
    if let Some(organization) = &input.organization_id {
        return Some(Tenant {
            organization: organization.clone(),
            workspace: input.workspace_id.clone(),
        });
    }
    let selection = input.workspace_id.as_deref().unwrap_or("");
    let stored = tokens.tenant.as_ref()?;
    (stored.selection == selection).then(|| Tenant {
        organization: stored.organization_id.clone(),
        workspace: Some(stored.workspace_id.clone()).filter(|id| !id.is_empty()),
    })
}

fn subject_key(tokens: &Tokens) -> String {
    let identity = json!([
        tokens.issuer,
        tokens.client_id,
        tokens.audience,
        tokens.subject
    ]);
    sha256_hex(format!("mistral-vibe:oidc-subject:{identity}").as_bytes())
}

/// The usage of a login that [`discover`] found.
pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Result<Value, String> {
    let gone = || "Mistral Vibe login store no longer exists".to_owned();
    let input: Input = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let variables = host.variables();
    let key = match input {
        Input::Oidc(input) => {
            let tokens = read_tokens(host, &variables, &input).ok_or_else(gone)?;
            return fetch_oidc(host, &input, &tokens);
        }
        Input::Env => variables.get(API_KEY_ENV).cloned(),
        Input::Keychain => read_keyring(host, &variables, API_KEY_SERVICE, API_KEY_ENV),
        Input::Dotenv { path } => dotenv_key(&path),
    };
    let key = key.filter(|key| !key.is_empty()).ok_or_else(gone)?;
    if !is_sendable(&key) {
        return Err(
            "Mistral Vibe login is not a valid API key (check for stray whitespace)".into(),
        );
    }
    fetch_budget(host, API_ORIGIN, &key, &[], "The key")
}

/// Whether an HTTP header can carry the text.
fn is_sendable(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn fetch_oidc(host: &dyn UsageHost, input: &OidcInput, tokens: &Tokens) -> Result<Value, String> {
    if !is_https_origin(&input.audience) {
        return Err("Mistral Vibe OIDC configuration has an invalid audience URL".into());
    }
    if subject_key(tokens) != input.subject_key {
        return Err(ACCOUNT_SWITCHED.to_owned());
    }
    let expires_at = tokens
        .id_token_expires_at
        .or_else(|| claims(&tokens.id_token)["exp"].as_f64())
        .unwrap_or(tokens.expires_at);
    let expires_at_ms = (expires_at * 1000.0) as i64;
    if expires_at_ms <= host.now_ms() {
        return Ok(unavailable(json!({
            "kind": "expired",
            "expiresAt": iso8601_utc_from_unix_ms(expires_at_ms),
            "refreshedBy": "vibe",
        })));
    }
    if !is_sendable(&tokens.id_token) {
        return Err("Mistral Vibe OIDC token is invalid".into());
    }
    let tenant = match known_tenant(tokens, input) {
        Some(tenant) => tenant,
        None => match find_tenant(host, input, &tokens.id_token)? {
            Ok(tenant) => tenant,
            Err(report) => return Ok(report),
        },
    };
    if input
        .expected_org_id
        .as_ref()
        .is_some_and(|expected| *expected != tenant.organization)
    {
        return Err(ACCOUNT_SWITCHED.to_owned());
    }
    let mut headers = vec![("x-external-organization-id", tenant.organization.as_str())];
    if let Some(workspace) = &tenant.workspace {
        headers.push(("x-external-workspace-id", workspace));
    }
    if let Some((name, _)) = headers.iter().find(|(_, value)| !is_sendable(value)) {
        return Err(format!("Mistral Vibe request header {name} is invalid"));
    }
    let actor = "Your account";
    fetch_budget(host, &input.audience, &tokens.id_token, &headers, actor)
}

/// The selected workspace of the account, or its first one. The inner error is a report.
fn find_tenant(
    host: &dyn UsageHost,
    input: &OidcInput,
    token: &str,
) -> Result<Result<Tenant, Value>, String> {
    let base = input.audience.trim_end_matches('/');
    for page in 0..WORKSPACES_MAX_PAGES {
        let offset = page * WORKSPACES_PAGE_SIZE;
        let url =
            format!("{base}/v1/users/me/workspaces?limit={WORKSPACES_PAGE_SIZE}&offset={offset}");
        let (status, body) =
            get_json(host, &url, token, &[]).ok_or("Could not reach the Mistral workspace API")?;
        match status {
            200..=299 => {}
            401 => return Ok(Err(rejected(status))),
            _ => return Err(format!("Mistral workspace API returned {status}")),
        }
        let body = body.ok_or("Mistral returned an unreadable workspace response")?;
        let text = |value: &Value| {
            let text = value.as_str().filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        let workspaces = body["workspaces"].as_array().and_then(|workspaces| {
            let ids = workspaces.iter().map(|workspace| {
                Some((
                    text(&workspace["id"])?,
                    text(&workspace["organization_id"])?,
                ))
            });
            ids.collect::<Option<Vec<_>>>()
        });
        let workspaces = workspaces.ok_or("Mistral returned an invalid workspace response")?;
        let last = workspaces.len() < WORKSPACES_PAGE_SIZE;
        let wanted = input.workspace_id.as_ref();
        let selected = workspaces
            .into_iter()
            .find(|(id, _)| wanted.is_none_or(|wanted| wanted == id));
        if let Some((workspace, organization)) = selected {
            return Ok(Ok(Tenant {
                organization,
                workspace: Some(workspace),
            }));
        }
        if last {
            break;
        }
    }
    let detail = "No accessible Mistral workspace found for this account.";
    Ok(Err(no_quota(detail)))
}

fn rejected(status: u16) -> Value {
    unavailable(json!({"kind": "rejected", "status": status, "refreshedBy": "vibe"}))
}

fn no_quota(detail: &str) -> Value {
    unavailable(json!({"kind": "no_quota", "detail": detail}))
}

fn fetch_budget(
    host: &dyn UsageHost,
    origin: &str,
    token: &str,
    headers: &[(&str, &str)],
    actor: &str,
) -> Result<Value, String> {
    let url = format!("{}/v1/billing/budget", origin.trim_end_matches('/'));
    let (status, body) =
        get_json(host, &url, token, headers).ok_or("Could not reach the Mistral billing API")?;
    match status {
        200..=299 => {}
        401 => return Ok(rejected(status)),
        403 => {
            return Ok(no_quota(&format!(
                "Mistral denied billing access (403). {actor} may lack see_org_inference_usage permission."
            )));
        }
        404 => {
            return Ok(no_quota(
                "Mistral's billing allowance endpoint is unavailable for this account (404).",
            ));
        }
        _ => return Err(format!("Mistral billing API returned {status}")),
    }
    let body = body.ok_or("Mistral returned an unreadable billing response")?;
    if !body.is_object() {
        return Err("Mistral returned an invalid billing response".into());
    }
    Ok(budget_report(&body))
}

fn budget_report(body: &Value) -> Value {
    let (mut windows, mut details) = (Vec::new(), Vec::new());
    for (field, id, label, short_label, extra_id, extra_label) in [
        (
            "vibe_budget",
            "monthly",
            "Monthly",
            "mo",
            "extra_usage",
            "Extra usage",
        ),
        (
            "api_budget",
            "api_monthly",
            "API · Monthly",
            "API",
            "api_extra_usage",
            "API extra usage",
        ),
    ] {
        let budget = &body[field];
        if budget.is_null() {
            continue;
        }
        let Some((used, resets_at, extra)) = read_budget(budget) else {
            details.push(json!({
                "id": format!("{id}_invalid"),
                "label": label,
                "value": "Usage unavailable: invalid allowance data",
            }));
            continue;
        };
        windows.push(json!({
            "id": id,
            "label": label,
            "shortLabel": short_label,
            "summary": true,
            "usedPct": used,
            "remainingPct": (100.0 - used).max(0.0),
            "resetsAt": resets_at,
            "tone": tone_from_used_pct(Some(used)),
        }));
        if let Some(enabled) = extra {
            let value = if enabled { "Enabled" } else { "Disabled" };
            details.push(json!({"id": extra_id, "label": extra_label, "value": value}));
        }
    }
    if windows.is_empty() {
        return no_quota(
            "Mistral returned no valid Vibe or API allowance. Missing data is not zero usage.",
        );
    }
    json!({"status": "available", "windows": windows, "details": details})
}

/// The used percentage, when it resets and whether usage beyond it is paid for.
fn read_budget(budget: &Value) -> Option<(f64, Option<String>, Option<bool>)> {
    let used = budget["usage_percentage"].as_f64();
    let used = used.filter(|used| *used >= 0.0)?;
    let resets_at = match &budget["reset_at"] {
        Value::Null => None,
        at => {
            let at = iso8601_to_unix_ms(at.as_str()?)?;
            Some(iso8601_utc_from_unix_ms(at).to_string())
        }
    };
    let extra = match &budget["payg_enabled"] {
        Value::Null => None,
        enabled => Some(enabled.as_bool()?),
    };
    Some((used, resets_at, extra))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::integrations::ClaudeHttpResponse;
    use crate::services::workspace::cursor::base64url_encode;

    const NOW: i64 = 1_800_000_000;
    const BUDGET_URL: &str = "https://api.mistral.ai/v1/billing/budget";

    type Request = (String, BTreeMap<String, String>);
    type Answer = Box<dyn Fn(&str) -> Result<(u16, Value), String> + Send + Sync>;

    /// A machine of its own, so that a developer's login never takes part.
    struct Machine {
        home: tempfile::TempDir,
        variables: BTreeMap<String, String>,
        keyring: BTreeMap<(&'static str, &'static str), String>,
        os: &'static str,
        answer: Answer,
        requests: Mutex<Vec<Request>>,
    }

    impl Machine {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
                variables: BTreeMap::new(),
                keyring: BTreeMap::new(),
                os: "macos",
                answer: Box::new(|_| Err("offline".into())),
                requests: Mutex::default(),
            }
        }

        fn set(&mut self, name: &str, value: &str) -> &mut Self {
            self.variables.insert(name.into(), value.into());
            self
        }

        fn write(&self, name: &str, content: &str) {
            let path = self.home.path().join(".vibe").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn write_tokens(&self, entries: &[(&str, &Value)]) {
            let entries: BTreeMap<_, _> = entries
                .iter()
                .map(|(name, tokens)| (*name, tokens.to_string()))
                .collect();
            let file = json!({"version": 1, "entries": entries});
            self.write("oidc_tokens.json", &file.to_string());
        }

        fn answers(&mut self, status: u16, body: Value) {
            self.answer = Box::new(move |_| Ok((status, body.clone())));
        }

        /// The one account of the host, as (store, label).
        fn found(&self) -> Option<(String, Option<String>)> {
            let account = self.account()?;
            let store = account["input"]["store"].as_str().unwrap().to_owned();
            Some((store, account["label"].as_str().map(str::to_owned)))
        }

        fn store(&self) -> Option<String> {
            self.found().map(|(store, _)| store)
        }

        fn label(&self) -> Option<String> {
            self.found().and_then(|(_, label)| label)
        }

        fn account(&self) -> Option<Value> {
            let accounts = discover(self, &json!({"kind": "global"}));
            accounts.as_array().unwrap().first().cloned()
        }

        fn report(&self) -> Result<Value, String> {
            fetch(self, self.account().expect("an account")["input"].clone())
        }

        fn requests(&self) -> Vec<Request> {
            std::mem::take(&mut self.requests.lock().unwrap())
        }
    }

    impl UsageHost for Machine {
        fn variables(&self) -> BTreeMap<String, String> {
            self.variables.clone()
        }

        fn home_dir(&self) -> Option<PathBuf> {
            Some(self.home.path().to_path_buf())
        }

        fn os(&self) -> &str {
            self.os
        }

        fn now_ms(&self) -> i64 {
            NOW * 1000
        }

        fn read_keyring(&self, service: &str, account: &str) -> Option<String> {
            let mut entries = self.keyring.iter();
            entries
                .find(|((s, a), _)| (*s, *a) == (service, account))
                .map(|(_, secret)| secret.clone())
        }

        fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<ClaudeHttpResponse, String> {
            let headers = headers.iter().map(|(k, v)| ((*k).into(), (*v).into()));
            let request = (url.to_owned(), headers.collect());
            self.requests.lock().unwrap().push(request);
            (self.answer)(url).map(|(status, body)| ClaudeHttpResponse {
                status,
                retry_after: None,
                body: body.to_string(),
            })
        }
    }

    fn id_token(claims: Value) -> String {
        format!(
            "e30.{}.sig",
            base64url_encode(claims.to_string().as_bytes())
        )
    }

    /// The stored login of `name`, issued at `iat`.
    fn tokens(name: &str, iat: i64) -> Value {
        let email = format!("{name}@example.com");
        json!({
            "version": 1,
            "issuer": DEFAULT_ISSUER,
            "client_id": REGISTRATIONS[0].1,
            "audience": API_ORIGIN,
            "subject": name,
            "access_token": "access",
            "id_token": id_token(json!({"email": email, "iat": iat, "exp": NOW + 3600})),
            "expires_at": NOW + 3600,
            "tenant": {"selection": "", "organization_id": "org-1", "workspace_id": "ws-1"},
        })
    }

    fn without_tenant(mut tokens: Value) -> Value {
        tokens.as_object_mut().unwrap().remove("tenant");
        tokens
    }

    #[test]
    fn an_api_key_comes_from_the_environment_then_the_file_then_the_keyring() {
        let mut machine = Machine::new();
        assert_eq!(machine.store(), None);
        let api_key = (API_KEY_SERVICE, API_KEY_ENV);
        machine.keyring.insert(api_key, "stored-key".into());
        assert_eq!(machine.store().as_deref(), Some("keychain"));
        machine.set("VIBE_TEST_DISABLE_KEYRING", "1");
        assert_eq!(machine.store(), None);
        machine.write(".env", "OTHER=1\nMISTRAL_API_KEY=file-key\n");
        assert_eq!(machine.store().as_deref(), Some("dotenv"));
        machine.set(API_KEY_ENV, "env-key");
        assert_eq!(machine.store().as_deref(), Some("env"));

        let account = machine.account().unwrap().to_string();
        assert!(!account.contains("-key\""), "{account}");
        machine.answers(200, json!({"vibe_budget": {"usage_percentage": 5}}));
        machine.report().unwrap();
        let [(url, headers)] = &machine.requests()[..] else {
            panic!("one request");
        };
        assert_eq!(url, BUDGET_URL);
        assert_eq!(headers["Authorization"], "Bearer env-key");
        assert_eq!(headers.len(), 2);
    }

    #[test]
    fn a_dotenv_file_is_read_like_python_does() {
        let machine = Machine::new();
        let path = machine.home.path().join(".vibe/.env");
        for (content, key) in [
            ("MISTRAL_API_KEY=plain", Some("plain")),
            ("export MISTRAL_API_KEY = spaced  # note", Some("spaced")),
            (
                "MISTRAL_API_KEY='single # kept' # note",
                Some("single # kept"),
            ),
            (r#"MISTRAL_API_KEY="a\"b""#, Some(r#"a"b"#)),
            ("MISTRAL_API_KEY=a#b", Some("a#b")),
            (
                "MISTRAL_API_KEY=one\r\nMISTRAL_API_KEY=two\r\n",
                Some("two"),
            ),
            ("MISTRAL_API_KEY=one\nMISTRAL_API_KEY=", None),
            ("# MISTRAL_API_KEY=off", None),
            ("MISTRAL_API_KEY_OLD=other", None),
        ] {
            machine.write(".env", content);
            assert_eq!(dotenv_key(&path).as_deref(), key, "{content:?}");
        }
    }

    #[test]
    fn the_chosen_mechanism_decides_which_login_counts() {
        let explicit =
            json!({"mechanism": "oidc", "source": "explicit", "ignore_shell_api_key": true});
        let api_key = json!({"mechanism": "api_key"});
        let oidc = json!({"mechanism": "oidc"});
        // Whether there is a stored sign-in, the choice, the variables and the store found.
        for (signed_in, choice, variables, store) in [
            (true, None, vec![], Some("oidc")),
            (true, None, vec!["VIBE_CLI_OIDC_ENABLED=0"], Some("dotenv")),
            (true, None, vec!["MISTRAL_API_KEY=key"], Some("env")),
            (
                true,
                Some(&explicit),
                vec!["MISTRAL_API_KEY=key"],
                Some("oidc"),
            ),
            (
                true,
                Some(&explicit),
                vec!["MISTRAL_API_KEY=key", "CI=true"],
                Some("env"),
            ),
            (
                true,
                Some(&explicit),
                vec!["MISTRAL_API_KEY=key", "CI=false"],
                Some("oidc"),
            ),
            (
                true,
                Some(&explicit),
                vec!["VIBE_AUTH_MECHANISM=api_key"],
                Some("dotenv"),
            ),
            (true, Some(&api_key), vec![], Some("dotenv")),
            (false, Some(&oidc), vec![], None),
            (false, None, vec![], Some("dotenv")),
        ] {
            let mut machine = Machine::new();
            machine.write(".env", "MISTRAL_API_KEY=file-key");
            if signed_in {
                machine.write_tokens(&[(TOKENS, &tokens("alice", NOW))]);
            }
            if let Some(choice) = choice {
                machine.write("auth_mechanism.json", &choice.to_string());
            }
            for variable in &variables {
                let (name, value) = variable.split_once('=').unwrap();
                machine.set(name, value);
            }
            assert_eq!(
                machine.store().as_deref(),
                store,
                "{choice:?} {variables:?}"
            );
        }
    }

    #[test]
    fn a_sign_in_is_read_from_the_store_that_vibe_uses() {
        let (old, new) = (tokens("old", NOW - 60), tokens("new", NOW));
        // The system, the keyring, the entries of the file and whose login it is.
        for (os, keyring, entries, name) in [
            ("macos", Some(&old), vec![(TOKENS_FALLBACK, &new)], "new"),
            ("macos", Some(&new), vec![(TOKENS_FALLBACK, &old)], "new"),
            ("macos", Some(&old), vec![(TOKENS, &new)], "old"),
            ("macos", None, vec![(TOKENS, &new)], "new"),
            ("linux", Some(&old), vec![(TOKENS, &new)], "old"),
            (
                "linux",
                None,
                vec![(TOKENS_FALLBACK, &old), (TOKENS, &new)],
                "new",
            ),
            (
                "windows",
                None,
                vec![(TOKENS_OVERFLOW, &old), (TOKENS, &new)],
                "new",
            ),
            (
                "windows",
                None,
                vec![(TOKENS_FALLBACK, &new), (TOKENS, &old)],
                "old",
            ),
        ] {
            let mut machine = Machine::new();
            machine.os = os;
            machine.write_tokens(&entries);
            if let Some(keyring) = keyring {
                let secret = keyring.to_string();
                machine.keyring.insert((OIDC_SERVICE, TOKENS), secret);
            }
            let label = format!("{name}@example.com");
            assert_eq!(machine.label(), Some(label), "{os} {entries:?}");
        }

        let mut machine = Machine::new();
        machine.write_tokens(&[(TOKENS, &new)]);
        for (store, found) in [("memory", false), ("keyring", false), ("file", true)] {
            machine.set("VIBE_TOKEN_STORE", store);
            assert_eq!(machine.label().is_some(), found, "{store}");
        }
        // As `security` prints a secret with other characters than ASCII.
        let hex = new
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        machine.keyring.insert((OIDC_SERVICE, TOKENS), hex);
        machine.set("VIBE_TOKEN_STORE", "keyring");
        assert_eq!(machine.label().as_deref(), Some("new@example.com"));
        // The sign-in belongs to another issuer.
        machine.set("VIBE_CLI_OIDC_ISSUER", REGISTRATIONS[1].0);
        assert_eq!(machine.label(), None);
    }

    #[test]
    fn a_sign_in_names_its_organization_to_the_billing_api() {
        let mut machine = Machine::new();
        let alice = tokens("alice", NOW);
        machine.write_tokens(&[(TOKENS, &alice)]);
        machine.answers(200, json!({"vibe_budget": {"usage_percentage": 5}}));
        assert_eq!(machine.report().unwrap()["status"], "available");
        let [(url, headers)] = &machine.requests()[..] else {
            panic!("one request");
        };
        let bearer = format!("Bearer {}", alice["id_token"].as_str().unwrap());
        assert_eq!(url, BUDGET_URL);
        assert_eq!(headers["Authorization"], bearer);
        assert_eq!(headers["x-external-organization-id"], "org-1");
        assert_eq!(headers["x-external-workspace-id"], "ws-1");

        machine.set("VIBE_CLI_OIDC_ORGANIZATION_ID", "org-2");
        machine.report().unwrap();
        let (_, headers) = machine.requests().remove(0);
        assert_eq!(headers["x-external-organization-id"], "org-2");
        assert!(!headers.contains_key("x-external-workspace-id"));
    }

    #[test]
    fn a_sign_in_without_an_organization_looks_for_its_workspace() {
        let mut machine = Machine::new();
        machine.write_tokens(&[(TOKENS, &without_tenant(tokens("alice", NOW)))]);
        machine.set("VIBE_CLI_OIDC_WORKSPACE_ID", "wanted");
        machine.answer = Box::new(|url| {
            let page = |ids: Vec<String>, organization: &str| {
                let workspaces = ids.iter();
                let workspaces = workspaces
                    .map(|id| json!({"id": id, "organization_id": organization}))
                    .collect::<Vec<_>>();
                json!({"workspaces": workspaces})
            };
            Ok((
                200,
                match url.split_once("offset=") {
                    Some((_, "0")) => page((0..100).map(|i| format!("ws-{i}")).collect(), "first"),
                    Some(_) => page(vec!["wanted".into()], "second"),
                    None => json!({"vibe_budget": {"usage_percentage": 42}}),
                },
            ))
        });
        assert_eq!(machine.report().unwrap()["windows"][0]["usedPct"], 42.0);
        let requests = machine.requests();
        let urls: Vec<&str> = requests.iter().map(|(url, _)| url.as_str()).collect();
        let workspaces = "https://api.mistral.ai/v1/users/me/workspaces?limit=100";
        let pages = [0, 100].map(|offset| format!("{workspaces}&offset={offset}"));
        assert_eq!(urls, [&pages[0], &pages[1], BUDGET_URL]);
        assert_eq!(requests[2].1["x-external-organization-id"], "second");
        assert_eq!(requests[2].1["x-external-workspace-id"], "wanted");

        machine.answers(401, json!({}));
        assert_eq!(machine.report(), Ok(rejected(401)));
        machine.answers(200, json!({"workspaces": []}));
        assert_eq!(machine.report().unwrap()["problem"]["kind"], "no_quota");
    }

    #[test]
    fn an_expired_sign_in_is_not_sent() {
        let mut expired = tokens("alice", NOW - 7200);
        expired["id_token_expires_at"] = json!(NOW - 600);
        let machine = Machine::new();
        machine.write_tokens(&[(TOKENS, &expired)]);
        let problem = json!({
            "kind": "expired",
            "expiresAt": "2027-01-15T07:50:00.000Z",
            "refreshedBy": "vibe",
        });
        assert_eq!(machine.report(), Ok(unavailable(problem)));
        assert!(machine.requests().is_empty());
    }

    #[test]
    fn a_report_does_not_move_to_another_account() {
        let mut machine = Machine::new();
        machine.write_tokens(&[(TOKENS, &tokens("alice", NOW))]);
        let input = machine.account().unwrap()["input"].clone();
        let switched = Err(ACCOUNT_SWITCHED.to_owned());

        machine.write_tokens(&[(TOKENS, &tokens("bob", NOW))]);
        assert_eq!(fetch(&machine, input.clone()), switched);
        let mut moved = tokens("alice", NOW);
        moved["tenant"]["organization_id"] = json!("org-2");
        machine.write_tokens(&[(TOKENS, &moved)]);
        assert_eq!(fetch(&machine, input.clone()), switched);
        assert!(machine.requests().is_empty());

        machine.write_tokens(&[(TOKENS, &without_tenant(tokens("alice", NOW)))]);
        let other = json!({"id": "ws-2", "organization_id": "org-2"});
        machine.answers(200, json!({"workspaces": [other]}));
        assert_eq!(fetch(&machine, input), switched);
        assert_eq!(machine.requests().len(), 1);
    }

    #[test]
    fn a_session_reads_the_login_of_its_own_environment() {
        let machine = Machine::new();
        machine.write_tokens(&[(TOKENS, &tokens("alice", NOW))]);
        let work = machine.home.path().join(".vibe/work");
        std::fs::create_dir(&work).unwrap();
        let entries = json!({TOKENS: tokens("bob", NOW).to_string()});
        let file = json!({"version": 1, "entries": entries});
        std::fs::write(work.join("oidc_tokens.json"), file.to_string()).unwrap();

        let labels = |scope: Value| {
            let accounts = discover(&machine, &scope);
            let accounts = accounts.as_array().unwrap().iter();
            accounts.map(|a| a["label"].clone()).collect::<Vec<_>>()
        };
        let launch = |command: &str, env: Value| json!({"kind": "global", "launch": {"command": command, "args": [], "env": env}});
        let session = |provider: &str| json!({"kind": "session", "provider": provider, "env": {"VIBE_HOME": work}});
        assert_eq!(labels(session(PROVIDER)), ["bob@example.com"]);
        assert!(labels(session("claude")).is_empty());
        assert_eq!(labels(launch("vibe-acp", json!({}))), ["alice@example.com"]);
        assert!(labels(launch("/bin/my-wrapper", json!({}))).is_empty());
        // Whose key this is cannot be found out.
        assert!(labels(launch("vibe-acp", json!({"MISTRAL_API_KEY": "other"}))).is_empty());
    }

    #[test]
    fn both_allowances_are_reported() {
        let mut machine = Machine::new();
        machine.set(API_KEY_ENV, "env-key");
        machine.answers(
            200,
            json!({
                "vibe_budget": {
                    "usage_percentage": 37.5,
                    "reset_at": "2027-02-01T00:00:00Z",
                    "payg_enabled": true,
                },
                "api_budget": {"usage_percentage": 120, "payg_enabled": false},
            }),
        );
        let report = machine.report().unwrap();
        let [vibe, api] = &report["windows"].as_array().unwrap()[..] else {
            panic!("two windows: {report}");
        };
        assert_eq!(
            (&vibe["id"], &vibe["usedPct"]),
            (&json!("monthly"), &json!(37.5))
        );
        assert_eq!(vibe["remainingPct"], 62.5);
        assert_eq!(vibe["resetsAt"], "2027-02-01T00:00:00.000Z");
        assert_eq!(
            (&api["id"], &api["remainingPct"]),
            (&json!("api_monthly"), &json!(0.0))
        );
        assert_eq!(report["details"][0]["value"], "Enabled");
        assert_eq!(report["details"][1]["value"], "Disabled");

        let budgets = json!({"vibe_budget": {"usage_percentage": "?"},
            "api_budget": {"usage_percentage": 1}});
        machine.answers(200, budgets);
        let report = machine.report().unwrap();
        assert_eq!(report["windows"][0]["id"], "api_monthly");
        assert_eq!(report["details"][0]["id"], "monthly_invalid");
        machine.answers(200, json!({"vibe_budget": null}));
        assert_eq!(machine.report().unwrap()["problem"]["kind"], "no_quota");
    }

    #[test]
    fn a_failure_never_repeats_the_key() {
        let mut machine = Machine::new();
        machine.set(API_KEY_ENV, "env-key");
        for (status, kind) in [(401, "rejected"), (403, "no_quota"), (404, "no_quota")] {
            machine.answers(status, json!({}));
            assert_eq!(machine.report().unwrap()["problem"]["kind"], kind);
        }
        machine.answers(500, json!("env-key"));
        assert_eq!(
            machine.report().unwrap_err(),
            "Mistral billing API returned 500"
        );
        machine.answers(302, json!({}));
        let unreachable = "Could not reach the Mistral billing API";
        assert_eq!(machine.report().unwrap_err(), unreachable);
        machine.answer = Box::new(|_| Err("bad header: Bearer env-key".into()));
        assert_eq!(machine.report().unwrap_err(), unreachable);

        machine.requests();
        machine.set(API_KEY_ENV, "env-key\nX-Other: 1");
        assert!(!machine.report().unwrap_err().contains("env-key"));
        assert!(machine.requests().is_empty());
    }
}
