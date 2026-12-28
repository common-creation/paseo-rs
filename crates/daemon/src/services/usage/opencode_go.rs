//! The limits of OpenCode Go (upstream `plugins/opencode-go-usage-source`).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use paseo_protocol::{AvailableUsageReport, UsageWindow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::vendor::{
    Failure, Report, TIMEOUT, ask, expired, get, no_quota, number_of, read, window,
};
use crate::integrations::{UsageCommand, UsageRequest, sha256_hex};
use crate::services::workspace::iso8601_to_unix_ms;

const PROVIDER: &str = "opencode";
const API: &str = "OpenCode Go usage API";
const CONSOLE_API: &str = "OpenCode Console Go status";
const CONSOLE: &str = "https://opencode.ai/console";
/// The Console before it moved.
const RETIRED_CONSOLE: &str = "https://console.opencode.ai";
/// A key asks both APIs within the time that the daemon gives a source.
const KEY_CONSOLE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    store: Store,
    /// What an agent sets differently from the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    database: Option<String>,
}

/// OpenCode 1 has its logins in `auth.json`; OpenCode 2 lists its own.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Store {
    File,
    Credentials,
}

/// The OpenCode of the environment.
struct Install {
    env: BTreeMap<String, String>,
    data_home: PathBuf,
}

enum Credential {
    Key(String),
    SignIn {
        token: String,
        expires_at_ms: f64,
        organization: String,
    },
}

/// OpenCode serves Go with the login of the `opencode` integration when its workspace has Go.
#[derive(Default)]
struct Logins {
    opencode: Option<Credential>,
    go: Option<Credential>,
}

impl Install {
    fn new(host: &dyn UsageHost, env: BTreeMap<String, String>) -> Option<Self> {
        let set = |name: &str| env.get(name).filter(|value| !value.is_empty());
        let data_home = match set("XDG_DATA_HOME") {
            Some(data) => PathBuf::from(data),
            None => {
                let home = set("HOME").map(PathBuf::from);
                let home = home.or_else(|| host.home_dir())?;
                home.join(".local").join("share")
            }
        };
        Some(Self { env, data_home })
    }

    fn auth_file(&self) -> PathBuf {
        self.data_home.join("opencode").join("auth.json")
    }

    fn run(&self, host: &dyn UsageHost, args: &[&str], timeout: Duration) -> io::Result<String> {
        let mut env = self.env.clone();
        env.insert("NO_COLOR".into(), "1".into());
        let args: Vec<_> = args.iter().map(|&arg| arg.to_owned()).collect();
        let output = host.run(&UsageCommand {
            program: "opencode",
            args: &args,
            env: &env,
            timeout,
        })?;
        match output.code {
            Some(0) => Ok(output.stdout),
            code => Err(io::Error::other(format!("opencode exited with {code:?}"))),
        }
    }

    fn store(&self, host: &dyn UsageHost) -> Result<Store, String> {
        let version = match self.run(host, &["--version"], Duration::from_secs(5)) {
            Ok(version) => version,
            // That does not tell which one it is.
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Err("OpenCode did not report its version in time.".to_owned());
            }
            // The daemon treats a missing OpenCode as OpenCode 1 too.
            Err(_) => return Ok(Store::File),
        };
        let version = version.trim().to_ascii_lowercase();
        let version = version.strip_prefix("opencode").unwrap_or(&version);
        let version = version.trim_start();
        let version = version.strip_prefix('v').unwrap_or(version);
        let major = version
            .split_once('.')
            .and_then(|(major, _)| major.parse().ok());
        Ok(match major {
            Some(2_u32..) => Store::Credentials,
            _ => Store::File,
        })
    }

    /// Reads the store. A key saved in the file after OpenCode 2 imported it is nowhere else.
    fn logins(&self, host: &dyn UsageHost, store: Store) -> Result<Logins, String> {
        if store == Store::File {
            return Ok(Logins {
                opencode: None,
                go: file_key(&self.auth_file()),
            });
        }
        // Without the flag, the command leaves OpenCode's background service running.
        let args = ["auth", "export", "--standalone"];
        let listed = self.run(host, &args, Duration::from_secs(10)).ok();
        let listed = listed.and_then(|listed| serde_json::from_str::<Vec<Listed>>(&listed).ok());
        // The output has every secret, so nothing of it is passed on.
        let listed = listed
            .ok_or("OpenCode could not list its logins. OpenCode 2.0.20 or newer is required.")?;
        let selected = |integration: &str| {
            let mut listed = listed.iter();
            let entry = listed.find(|e| e.active && e.integration_id == integration)?;
            credential(integration, &entry.value)
        };
        Ok(Logins {
            opencode: selected("opencode"),
            go: selected("opencode-go").or_else(|| file_key(&self.auth_file())),
        })
    }
}

#[derive(Deserialize)]
struct Listed {
    #[serde(rename = "integrationID")]
    integration_id: String,
    active: bool,
    value: Value,
}

fn present(value: &Value) -> Option<String> {
    let text = value.as_str().filter(|text| !text.is_empty());
    text.map(str::to_owned)
}

fn file_key(path: &Path) -> Option<Credential> {
    let auth: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let login = &auth["opencode-go"];
    (login["type"] == "api").then_some(())?;
    present(&login["key"]).map(Credential::Key)
}

fn credential(integration: &str, value: &Value) -> Option<Credential> {
    let metadata = &value["metadata"];
    let server = metadata["server"].as_str().unwrap_or(CONSOLE);
    let moved = server.strip_prefix(RETIRED_CONSOLE);
    let moved = moved.filter(|rest| rest.is_empty() || rest.starts_with('/'));
    let server = moved.map_or(server.to_owned(), |rest| format!("{CONSOLE}{rest}"));
    // One for another Console never goes to this one.
    if server != CONSOLE {
        return None;
    }
    if value["type"] == "key" {
        return present(&value["key"]).map(Credential::Key);
    }
    let organization = present(&metadata["orgID"])?;
    let id = ["org_", "wrk_"]
        .iter()
        .find_map(|prefix| organization.strip_prefix(prefix))?;
    if value["type"] != "oauth"
        || integration != "opencode"
        || id.is_empty()
        || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(Credential::SignIn {
        token: present(&value["access"])?,
        expires_at_ms: value["expires"].as_f64()?,
        organization,
    })
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Result<Value, String> {
    let agent = scope.provider.is_some();
    if agent
        && (scope.provider.as_deref() != Some(PROVIDER)
            || scope.model_provider() != Some("opencode-go"))
    {
        return Ok(json!([]));
    }
    let Some(install) = Install::new(host, scope.variables.clone()) else {
        return Ok(json!([]));
    };
    let store = install.store(host)?;
    let logins = install.logins(host, store)?;
    if logins.opencode.is_none() && logins.go.is_none() {
        return Ok(json!([]));
    }
    let own = host.variables();
    let own_data = Install::new(host, own.clone()).map(|own| own.data_home);
    let data_home = Some(install.data_home.clone()).filter(|home| Some(home) != own_data.as_ref());
    let database = scope.variable("OPENCODE_DB");
    let database = database.filter(|path| own.get("OPENCODE_DB").map(String::as_str) != Some(path));
    let input = Input {
        store,
        data_home,
        database: database.map(str::to_owned),
    };
    // A data directory has one Go login. The key stays when OpenCode 2 imports it.
    let key = sha256_hex(install.auth_file().to_string_lossy().as_bytes());
    Ok(json!([{"key": key, "input": input}]))
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let input: Input = serde_json::from_value(input).map_err(|error| error.to_string())?;
    let mut env = host.variables();
    if let Some(home) = &input.data_home {
        env.insert("XDG_DATA_HOME".into(), home.to_string_lossy().into_owned());
    }
    if let Some(database) = input.database {
        env.insert("OPENCODE_DB".into(), database);
    }
    let gone = "OpenCode Go login no longer exists";
    let logins = Install::new(host, env)
        .ok_or(gone)?
        .logins(host, input.store)?;
    match (logins.opencode, logins.go) {
        (Some(opencode), Some(go)) => either_login(host, &opencode, &go),
        (Some(opencode), None) => login_usage(host, &opencode, true),
        (None, Some(go)) => login_usage(host, &go, false),
        (None, None) => Err(gone.into()),
    }
}

/// The key serves Go when the Console refuses the first login. After a temporary failure, OpenCode
/// stays with that login, and so does this.
fn either_login(host: &dyn UsageHost, opencode: &Credential, go: &Credential) -> Report {
    let problem = match login_usage(host, opencode, true) {
        Err(Failure::Unavailable(problem)) => problem,
        other => return other,
    };
    match login_usage(host, go, false) {
        // A sign-in explains it better than the key that stands in.
        Err(Failure::Unavailable(refused))
            if refused["kind"] == "rejected" && matches!(opencode, Credential::SignIn { .. }) =>
        {
            Err(Failure::Unavailable(problem))
        }
        other => other,
    }
}

/// `workspace_key` tells a key that opens the whole workspace from one for Go.
fn login_usage(host: &dyn UsageHost, login: &Credential, workspace_key: bool) -> Report {
    match login {
        // OpenCode renews its sign-in itself.
        Credential::SignIn { expires_at_ms, .. }
            if *expires_at_ms > 0.0 && *expires_at_ms as i64 <= host.now_ms() =>
        {
            Err(expired(*expires_at_ms as i64, Some(PROVIDER)))
        }
        Credential::SignIn {
            token,
            organization,
            ..
        } => console_usage(host, token, Some(organization), TIMEOUT),
        Credential::Key(key) => key_usage(host, key, workspace_key),
    }
}

/// The Console has the exact numbers, but only the usage API tells what a failure of a key means.
fn key_usage(host: &dyn UsageHost, key: &str, workspace_key: bool) -> Report {
    #[derive(Deserialize)]
    struct Answer {
        usage: Usage,
    }
    #[derive(Deserialize)]
    struct Usage {
        rolling: Limit,
        weekly: Limit,
        monthly: Limit,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Limit {
        percent: f64,
        resets_at: String,
    }
    if let Ok(report) = console_usage(host, key, None, KEY_CONSOLE_TIMEOUT) {
        return Ok(report);
    }
    let url = "https://opencode.ai/zen/go/v1/usage";
    let answer = get::<Answer>(host, API, url, key, &[], Some(PROVIDER));
    let usage = match answer {
        // The API knows every key of a workspace, and refuses those without Go.
        Err(Failure::Unavailable(problem)) if workspace_key && problem["status"] == 403 => {
            return Err(no_subscription());
        }
        answer => answer?.usage,
    };
    let windows = [
        ("rolling", usage.rolling),
        ("weekly", usage.weekly),
        ("monthly", usage.monthly),
    ];
    let windows = windows.map(|(id, limit)| go_window(id, limit.percent, limit.resets_at));
    Ok(report(windows.into()))
}

fn no_subscription() -> Failure {
    no_quota("No active OpenCode Go subscription")
}

/// What the Go page of the Console shows.
fn console_usage(
    host: &dyn UsageHost,
    token: &str,
    organization: Option<&str>,
    timeout: Duration,
) -> Report {
    #[derive(Deserialize)]
    struct Status {
        product: Option<String>,
        /// Missing after the subscription ended.
        access: Option<Access>,
    }
    #[derive(Deserialize)]
    struct Access {
        meters: Value,
    }
    let authorization = format!("Bearer {token}");
    let mut headers = vec![
        ("Authorization", authorization.as_str()),
        ("Accept", "application/json"),
    ];
    // A key belongs to one workspace already.
    headers.extend(organization.map(|id| ("x-org-id", id)));
    let request = UsageRequest {
        url: "https://opencode.ai/console/api/go/status",
        headers: &headers,
        body: None,
        timeout,
    };
    let answer = ask(host, CONSOLE_API, &request, Some(PROVIDER))?;
    let status: Status = read(CONSOLE_API, answer)?;
    let product = status.product.as_deref();
    let access = status
        .access
        .filter(|_| matches!(product, Some("go" | "go-plus" | "go-teams")))
        .ok_or_else(no_subscription)?;
    let meters = [
        ("fiveHour", "rolling"),
        ("week", "weekly"),
        ("month", "monthly"),
    ];
    let windows: Vec<_> = meters
        .into_iter()
        .filter_map(|(meter, id)| {
            let meter = &access.meters[meter];
            let limit = number_of(&meter["limitMicroCents"]).filter(|limit| *limit > 0.0)?;
            let used = number_of(&meter["usedMicroCents"]).filter(|used| *used >= 0.0)?;
            let resets_at = meter["resetsAt"].as_str()?;
            iso8601_to_unix_ms(resets_at)?;
            let used = (used / limit * 100.0).min(100.0);
            Some(go_window(id, used, resets_at.to_owned()))
        })
        .collect();
    if windows.is_empty() {
        return Err(format!("{CONSOLE_API} has no readable meters").into());
    }
    Ok(report(windows))
}

fn go_window(id: &str, used: f64, resets_at: String) -> UsageWindow {
    let (label, short_label) = match id {
        "weekly" => ("Weekly", "wk"),
        "monthly" => ("Monthly", "mo"),
        // Nothing tells how long it is.
        _ => ("Rolling", ""),
    };
    UsageWindow {
        short_label: Some(short_label.to_owned()),
        ..window(id, label, Some(used), Some(resets_at))
    }
}

fn report(windows: Vec<UsageWindow>) -> AvailableUsageReport {
    AvailableUsageReport {
        plan_label: Some("Go".to_owned()),
        windows,
        ..AvailableUsageReport::default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::OpenCodeGo;
    use super::super::testing::{Machine, NOW};
    use super::*;
    use crate::integrations::UsageCommandOutput;

    const AUTH: &str = ".local/share/opencode/auth.json";
    const STATUS: &str = "https://opencode.ai/console/api/go/status";
    const USAGE: &str = "https://opencode.ai/zen/go/v1/usage";
    const AT: &str = "2027-01-20T00:00:00.000Z";

    fn write_key(machine: &Machine) {
        let auth = json!({"opencode-go": {"type": "api", "key": "file-key"}});
        machine.write(AUTH, &auth.to_string());
    }

    /// OpenCode of a version, with the logins that it lists.
    fn installs(machine: &mut Machine, version: &str, logins: Value) {
        let version = version.to_owned();
        machine.run = Box::new(move |command| {
            assert_eq!(command.program, "opencode");
            assert_eq!(command.env["NO_COLOR"], "1");
            let stdout = match command.args.join(" ").as_str() {
                "--version" => version.clone(),
                "auth export --standalone" => logins.to_string(),
                other => panic!("unexpected {other}"),
            };
            Ok(UsageCommandOutput {
                code: Some(if stdout == "null" { 1 } else { 0 }),
                stdout,
                stderr: String::new(),
            })
        });
    }

    fn sign_in(expires: i64) -> Value {
        json!({"integrationID": "opencode", "active": true, "value": {"type": "oauth",
            "access": "sign-in", "expires": expires, "metadata": {"orgID": "org_1a"}}})
    }

    fn key(integration: &str, key: &str) -> Value {
        json!({"integrationID": integration, "active": true,
            "value": {"type": "key", "key": key}})
    }

    fn meters() -> Value {
        json!({"product": "go", "access": {"meters": {
            "fiveHour": {"limitMicroCents": "400", "usedMicroCents": 100, "resetsAt": AT},
            "week": {"limitMicroCents": 0, "usedMicroCents": 0, "resetsAt": AT},
            "month": {"limitMicroCents": 100, "usedMicroCents": 250, "resetsAt": AT}}}})
    }

    fn limits() -> Value {
        let limit = json!({"status": "ok", "percent": 75, "resetsAt": AT});
        json!({"usage": {"rolling": limit, "weekly": limit, "monthly": limit}})
    }

    /// The Console answers `console` and the usage API `usage`.
    fn answers(machine: &mut Machine, console: (u16, Value), usage: (u16, Value)) {
        machine.answer = Box::new(move |url| {
            Ok(match url {
                STATUS => console.clone(),
                USAGE => usage.clone(),
                other => panic!("unexpected {other}"),
            })
        });
    }

    fn sent(machine: &Machine) -> Vec<(String, String)> {
        let requests = machine.requests().into_iter();
        let sent = requests.map(|(url, headers)| {
            let token = headers["Authorization"].trim_start_matches("Bearer ");
            (url, token.to_owned())
        });
        sent.collect()
    }

    #[test]
    fn the_version_decides_where_the_login_is() {
        let mut machine = Machine::new();
        assert!(machine.accounts(OpenCodeGo).is_empty());
        write_key(&machine);
        let account = |machine: &Machine| machine.accounts(OpenCodeGo).remove(0);
        let first = account(&machine);
        assert_eq!(first["input"], json!({"store": "file"}));
        assert_eq!(first["key"], sha256_hex(machine.path(AUTH).as_bytes()));
        for (version, store) in [
            ("1.18.2\n", "file"),
            ("opencode v2.0.21", "credentials"),
            ("12.0.0", "credentials"),
            ("unknown", "file"),
        ] {
            installs(&mut machine, version, json!([]));
            let found = account(&machine);
            assert_eq!(found["input"]["store"], store, "{version}");
            assert_eq!(found["key"], first["key"]);
        }
        machine.run = Box::new(|_| Err(io::ErrorKind::TimedOut.into()));
        let global = json!({"kind": "global"});
        assert!(OpenCodeGo.discover_on(&machine, &global).is_err());
        installs(&mut machine, "2.0.1", json!(null));
        let error = OpenCodeGo.discover_on(&machine, &global).unwrap_err();
        assert!(error.contains("2.0.20 or newer"), "{error}");
    }

    #[test]
    fn an_agent_names_what_it_sets_differently() {
        let mut machine = Machine::new();
        write_key(&machine);
        let same = machine.session(OpenCodeGo, "opencode", "opencode-go/glm-6");
        assert_eq!(same[0], machine.accounts(OpenCodeGo)[0]);
        assert!(
            machine
                .session(OpenCodeGo, "opencode", "openai/gpt-6")
                .is_empty()
        );
        assert!(
            machine
                .session(OpenCodeGo, "pi", "opencode-go/glm-6")
                .is_empty()
        );
        machine.write(
            "data/opencode/auth.json",
            &json!({"opencode-go": {"type": "api", "key": "other"}}).to_string(),
        );
        let data = machine.path("data");
        let scope = json!({"kind": "session", "provider": "opencode", "model": "opencode-go/x",
            "env": {"HOME": machine.path(""), "XDG_DATA_HOME": data, "OPENCODE_DB": "own.db"}});
        let other = machine.accounts_of(OpenCodeGo, scope).remove(0);
        let input = json!({"store": "file", "dataHome": data, "database": "own.db"});
        assert_eq!(other["input"], input);
        assert_ne!(other["key"], same[0]["key"]);
        answers(&mut machine, (200, meters()), (500, json!(null)));
        OpenCodeGo.fetch_on(&machine, input).unwrap();
        assert_eq!(sent(&machine), [(STATUS.to_owned(), "other".to_owned())]);
    }

    #[test]
    fn only_a_login_of_the_console_is_used() {
        let key = |server: Value| {
            let value = json!({"type": "key", "key": "k", "metadata": {"server": server}});
            credential("opencode-go", &value).is_some()
        };
        assert!(key(json!(null)));
        assert!(key(json!(CONSOLE)));
        assert!(key(json!(RETIRED_CONSOLE)));
        assert!(!key(json!("https://console.opencode.ai.evil.test")));
        assert!(!key(json!("https://other.example")));
        let sign_in = sign_in(0)["value"].clone();
        assert!(credential("opencode", &sign_in).is_some());
        assert!(credential("opencode-go", &sign_in).is_none());
        let mut other = sign_in;
        other["metadata"]["orgID"] = json!("org_1\r\nx: y");
        assert!(credential("opencode", &other).is_none());
    }

    #[test]
    fn a_key_asks_the_console_first() {
        let mut machine = Machine::new();
        write_key(&machine);
        answers(&mut machine, (200, meters()), (200, limits()));
        let report = machine.usage(OpenCodeGo).unwrap();
        let expected = json!({"status": "available", "planLabel": "Go", "windows": [
            {"id": "rolling", "label": "Rolling", "shortLabel": "", "usedPct": 25.0,
             "remainingPct": 75.0, "resetsAt": AT, "tone": "ok"},
            {"id": "monthly", "label": "Monthly", "shortLabel": "mo", "usedPct": 100.0,
             "remainingPct": 0.0, "resetsAt": AT, "tone": "danger"},
        ]});
        assert_eq!(report, expected);
        assert_eq!(sent(&machine).len(), 1);
        for console in [(401, json!(null)), (500, json!(null)), (200, json!({}))] {
            answers(&mut machine, console, (200, limits()));
            let report = machine.usage(OpenCodeGo).unwrap();
            assert_eq!(report["windows"][1]["usedPct"], 75.0);
            let urls: Vec<_> = sent(&machine).into_iter().map(|(url, _)| url).collect();
            assert_eq!(urls, [STATUS, USAGE]);
        }
        answers(&mut machine, (401, json!(null)), (403, json!(null)));
        let problem = json!({"kind": "rejected", "status": 403, "refreshedBy": "opencode"});
        assert_eq!(machine.usage(OpenCodeGo).unwrap()["problem"], problem);
    }

    #[test]
    fn the_key_stands_in_for_a_login_without_go() {
        let mut machine = Machine::new();
        let logins = |first: Value| json!([first, key("opencode-go", "go")]);
        let fresh = (NOW + 60) * 1000;
        let ended = (200, json!({"product": "go"}));
        let tokens = |machine: &Machine| {
            let sent = sent(machine).into_iter();
            sent.map(|(_, token)| token).collect::<Vec<_>>().join(" ")
        };

        installs(&mut machine, "2.1.0", logins(sign_in(fresh)));
        answers(&mut machine, (200, meters()), (200, limits()));
        machine.usage(OpenCodeGo).unwrap();
        let (_, headers) = machine.requests().remove(0);
        assert_eq!(headers["x-org-id"], "org_1a");
        assert_eq!(headers["Authorization"], "Bearer sign-in");

        answers(&mut machine, ended.clone(), (200, limits()));
        assert_eq!(machine.usage(OpenCodeGo).unwrap()["status"], "available");
        assert_eq!(tokens(&machine), "sign-in go go");
        // A sign-in without Go explains a refused key.
        answers(&mut machine, ended.clone(), (401, json!(null)));
        assert_eq!(
            machine.usage(OpenCodeGo).unwrap()["problem"]["kind"],
            "no_quota"
        );
        machine.requests();
        // A temporary failure does not change the login.
        answers(&mut machine, (503, json!(null)), (200, limits()));
        assert!(machine.usage(OpenCodeGo).is_err());
        assert_eq!(tokens(&machine), "sign-in");

        installs(&mut machine, "2.1.0", json!([sign_in(NOW * 1000)]));
        let problem = json!({"kind": "expired", "expiresAt": "2027-01-15T08:00:00.000Z",
            "refreshedBy": "opencode"});
        assert_eq!(machine.usage(OpenCodeGo).unwrap()["problem"], problem);
        assert_eq!(tokens(&machine), "");

        installs(&mut machine, "2.1.0", json!([key("opencode", "workspace")]));
        answers(&mut machine, ended, (403, json!(null)));
        let detail = "No active OpenCode Go subscription";
        let problem = json!({"kind": "no_quota", "detail": detail});
        assert_eq!(machine.usage(OpenCodeGo).unwrap()["problem"], problem);
    }
}
