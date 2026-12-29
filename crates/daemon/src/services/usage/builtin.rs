//! The usage sources that come with the daemon. Upstream ships them as plugins, so they answer
//! like those do.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use paseo_plugin_runtime::PluginUsageSourceMetadata;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::plugin_sources::PluginUsageSource;
use super::vendor::{TIMEOUT, report_json};
use super::{
    antigravity, codex, copilot, cursor, grok, kimi, minimax, mistral_vibe, omp, opencode_go,
    openrouter, zai,
};
pub(super) use crate::integrations::UsageHost;
use crate::integrations::UsageRequest;
use crate::services::workspace::cursor::base64url_decode;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BuiltinSource {
    Antigravity,
    Codex,
    Copilot,
    Cursor,
    Grok,
    Kimi,
    MiniMax,
    MistralVibe,
    Omp,
    OpenCodeGo,
    OpenRouter,
    Zai,
}

impl BuiltinSource {
    /// In the order of upstream's `builtinPlugins`.
    const ALL: [Self; 12] = [
        Self::Antigravity,
        Self::Codex,
        Self::Copilot,
        Self::Cursor,
        Self::Grok,
        Self::Kimi,
        Self::MiniMax,
        Self::MistralVibe,
        Self::Omp,
        Self::OpenCodeGo,
        Self::OpenRouter,
        Self::Zai,
    ];

    fn metadata(self) -> PluginUsageSourceMetadata {
        let named = |id: &str, label: &str, icon: &str| PluginUsageSourceMetadata {
            id: id.into(),
            label: label.into(),
            icon: Some(icon.into()),
            ..PluginUsageSourceMetadata::default()
        };
        let strings = |values: &[&str]| Some(values.iter().map(|&v| v.to_owned()).collect());
        macro_rules! icon {
            ($name:literal) => {
                include_str!(concat!("../../../assets/", $name, "-icon.svg"))
            };
        }
        match self {
            Self::Antigravity => PluginUsageSourceMetadata {
                provider: Some("antigravity".into()),
                providers: strings(&["antigravity"]),
                locator_env_keys: strings(&["ANTIGRAVITY_HOME"]),
                // Each run makes Google count the quota again. Its maintainers ask to do so only
                // when the user asks.
                refresh: Some("manual".into()),
                ..named("antigravity", "Antigravity", icon!("antigravity-usage"))
            },
            Self::Codex => PluginUsageSourceMetadata {
                provider: Some("codex".into()),
                providers: strings(&["codex", "opencode", "pi"]),
                locator_env_keys: strings(&["CODEX_HOME", "OPENCODE_DB", "PI_CODING_AGENT_DIR"]),
                ..named("codex", "Codex", icon!("codex-usage"))
            },
            Self::Copilot => PluginUsageSourceMetadata {
                providers: strings(&["copilot"]),
                ..named("copilot", "GitHub Copilot", icon!("copilot-usage"))
            },
            Self::Cursor => PluginUsageSourceMetadata {
                provider: Some("cursor".into()),
                providers: strings(&["cursor"]),
                locator_env_keys: strings(&["AGENT_CLI_CREDENTIAL_STORE"]),
                ..named("cursor", "Cursor", icon!("cursor-usage"))
            },
            Self::Grok => named("grok", "Grok", icon!("grok-usage")),
            Self::Kimi => PluginUsageSourceMetadata {
                providers: strings(&["kimi"]),
                locator_env_keys: strings(&["KIMI_CODE_HOME"]),
                ..named("kimi", "Kimi", icon!("kimi-usage"))
            },
            Self::MiniMax => named("minimax", "MiniMax", icon!("minimax-usage")),
            Self::MistralVibe => PluginUsageSourceMetadata {
                provider: Some("mistral-vibe".into()),
                providers: strings(&["mistral-vibe"]),
                locator_env_keys: strings(&[
                    "VIBE_HOME",
                    "VIBE_TOKEN_STORE",
                    "VIBE_AUTH_MECHANISM",
                    "VIBE_CLI_OIDC_ENABLED",
                    "VIBE_CLI_OIDC_ISSUER",
                    "VIBE_CLI_OIDC_CLIENT_ID",
                    "VIBE_CLI_OIDC_AUDIENCE",
                    "VIBE_CLI_OIDC_ORGANIZATION_ID",
                    "VIBE_CLI_OIDC_WORKSPACE_ID",
                ]),
                ..named("mistral-vibe", "Mistral Vibe", icon!("mistral-vibe"))
            },
            Self::Omp => PluginUsageSourceMetadata {
                provider: Some("omp".into()),
                providers: strings(&["omp"]),
                locator_env_keys: strings(&[
                    "OMP_PROFILE",
                    "PI_CODING_AGENT_DIR",
                    "PI_CONFIG_DIR",
                    "PI_PROFILE",
                ]),
                ..named("omp", "Oh My Pi", icon!("omp-usage"))
            },
            Self::OpenCodeGo => PluginUsageSourceMetadata {
                providers: strings(&["opencode"]),
                locator_env_keys: strings(&["OPENCODE_CONFIG_DIR", "OPENCODE_DB"]),
                ..named("opencode-go", "OpenCode Go", icon!("opencode-go-usage"))
            },
            // Upstream leaves `openrouter` to the plugin that people can install.
            Self::OpenRouter => named("openrouter-host", "OpenRouter", icon!("openrouter-usage")),
            Self::Zai => named("zai", "Z.ai", icon!("zai-usage")),
        }
    }

    /// The accounts of a scope, in the form a plugin returns them.
    pub(super) async fn discover(
        self,
        host: Arc<dyn UsageHost>,
        scope: Value,
    ) -> Result<Value, String> {
        blocking(move || self.discover_on(&*host, &scope)).await
    }

    pub(super) fn discover_on(self, host: &dyn UsageHost, scope: &Value) -> Result<Value, String> {
        let scope = LoginScope::read(host, scope);
        Ok(match self {
            Self::Antigravity => antigravity::discover(host, &scope),
            Self::Codex => codex::discover(host, &scope),
            Self::Copilot => copilot::discover(host, &scope),
            Self::Cursor => cursor::discover(host, &scope),
            Self::Grok => grok::discover(host, &scope),
            Self::Kimi => kimi::discover(host, &scope),
            Self::MiniMax => minimax::discover(host, &scope),
            Self::MistralVibe => mistral_vibe::discover(host, &scope),
            Self::Omp => omp::discover(host, &scope)?,
            Self::OpenCodeGo => opencode_go::discover(host, &scope)?,
            Self::OpenRouter => openrouter::discover(host, &scope),
            Self::Zai => zai::discover(host, &scope),
        })
    }

    pub(super) async fn fetch(
        self,
        host: Arc<dyn UsageHost>,
        input: Value,
    ) -> Result<Value, String> {
        blocking(move || self.fetch_on(&*host, input)).await
    }

    pub(super) fn fetch_on(self, host: &dyn UsageHost, input: Value) -> Result<Value, String> {
        report_json(match self {
            Self::Antigravity => antigravity::fetch(host, input),
            Self::Codex => codex::fetch(host, input),
            Self::Copilot => copilot::fetch(host, input),
            Self::Cursor => cursor::fetch(host, input),
            Self::Grok => grok::fetch(host, input),
            Self::Kimi => kimi::fetch(host, input),
            Self::MiniMax => minimax::fetch(host, input),
            Self::MistralVibe => return mistral_vibe::fetch(host, input),
            Self::Omp => return omp::fetch(host, input),
            Self::OpenCodeGo => opencode_go::fetch(host, input),
            Self::OpenRouter => openrouter::fetch(host, input),
            Self::Zai => zai::fetch(host, input),
        })
    }
}

pub(super) fn sources() -> impl Iterator<Item = PluginUsageSource> {
    BuiltinSource::ALL
        .into_iter()
        .map(|builtin| PluginUsageSource {
            plugin_id: String::new(),
            instance: 0,
            metadata: builtin.metadata(),
            builtin: Some(builtin),
        })
}

async fn blocking(
    work: impl FnOnce() -> Result<Value, String> + Send + 'static,
) -> Result<Value, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

/// The environment in which a source looks for a login (upstream `UsageScope`).
pub(super) struct LoginScope {
    /// `None` for the login of the host itself.
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
    pub(super) variables: BTreeMap<String, String>,
    pub(super) home: Option<PathBuf>,
    /// What the provider launches, for the source that owns it.
    pub(super) launch: Option<Launch>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Launch {
    pub(super) command: String,
    pub(super) args: Vec<String>,
    /// The whole environment.
    pub(super) env: BTreeMap<String, String>,
}

impl LoginScope {
    /// The host itself, whatever its providers launch.
    pub(super) fn of_host(host: &dyn UsageHost) -> Self {
        Self::read(host, &json!({"kind": "global"}))
    }

    pub(super) fn read(host: &dyn UsageHost, scope: &Value) -> Self {
        let read = |value: &Value| {
            let entries = value.as_object().into_iter().flatten();
            let entries =
                entries.filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())));
            entries.collect::<BTreeMap<String, String>>()
        };
        let session = scope["kind"] == "session";
        let launch: Option<Launch> = Deserialize::deserialize(&scope["launch"]).ok();
        let mut variables = if session {
            read(&scope["env"])
        } else {
            host.variables()
        };
        variables.extend(launch.iter().flat_map(|launch| launch.env.clone()));
        let own_home = ["HOME", "USERPROFILE"]
            .iter()
            .filter_map(|key| variables.get(*key))
            .find(|home| !home.is_empty())
            .filter(|_| session || launch.is_some());
        Self {
            provider: scope["provider"].as_str().map(str::to_owned),
            model: scope["model"].as_str().map(str::to_owned),
            home: own_home.map(PathBuf::from).or_else(|| host.home_dir()),
            variables,
            launch,
        }
    }

    /// A variable that is set to something.
    pub(super) fn variable(&self, name: &str) -> Option<&str> {
        let value = self.variables.get(name)?;
        (!value.is_empty()).then_some(value)
    }

    /// What a model such as `openrouter/qwen` names before its first slash.
    pub(super) fn model_provider(&self) -> Option<&str> {
        self.model.as_deref()?.split_once('/').map(|(id, _)| id)
    }

    /// Whether the login of `provider` is asked for: by the host, by the provider itself or by
    /// OpenCode with a model of one of `model_providers`.
    pub(super) fn runs(&self, provider: &str, model_providers: &[&str]) -> bool {
        match self.provider.as_deref() {
            None => true,
            Some("opencode") => self
                .model_provider()
                .is_some_and(|id| model_providers.contains(&id)),
            Some(own) => own == provider,
        }
    }
}

/// Whether a launch runs something else than `binary`, or has one of the `isolating` flags before
/// `--`. Its login is then unknown.
pub(super) fn is_wrapper_launch(launch: Option<&Launch>, binary: &str, isolating: &[&str]) -> bool {
    let Some(launch) = launch.filter(|launch| !launch.command.trim().is_empty()) else {
        return false;
    };
    let command = launch.command.trim();
    let base = command.rsplit(['/', '\\']).next().unwrap_or_default();
    let base = base.to_ascii_lowercase();
    let stem = [".exe", ".cmd", ".bat", ".ps1"]
        .iter()
        .find_map(|extension| base.strip_suffix(extension));
    if stem.unwrap_or(&base) != binary {
        return true;
    }
    let isolates = |arg: &String| {
        isolating.iter().any(|flag| match arg.strip_prefix(flag) {
            Some(value) => !flag.starts_with("--") || value.is_empty() || value.starts_with('='),
            None => false,
        })
    };
    let own = launch.args.iter().take_while(|arg| *arg != "--");
    own.into_iter().any(isolates)
}

/// The claims in a JSON web token, `Null` when it has none.
pub(super) fn claims(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    let [_, payload, _] = parts[..] else {
        return Value::Null;
    };
    base64url_decode(payload.trim_end_matches('='))
        .and_then(|payload| serde_json::from_slice(&payload).ok())
        .unwrap_or_default()
}

pub(super) fn unavailable(problem: Value) -> Value {
    json!({"status": "unavailable", "problem": problem})
}

/// The status of the answer and its body, which is `None` when it is not JSON. A failure has no
/// reason, because that may repeat the credentials.
pub(super) fn get_json(
    host: &dyn UsageHost,
    url: &str,
    token: &str,
    headers: &[(&str, &str)],
) -> Option<(u16, Option<Value>)> {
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
    let response = host.send(&request).ok()?;
    // The credentials are not for where a redirect leads.
    let redirects = (300..400).contains(&response.status);
    (!redirects).then(|| (response.status, serde_json::from_str(&response.body).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_hides_the_login() {
        let launch = |command: &str, args: &[&str]| Launch {
            command: command.into(),
            args: args.iter().map(|&arg| arg.into()).collect(),
            ..Launch::default()
        };
        assert!(!is_wrapper_launch(None, "codex", &[]));
        for (command, wrapped) in [
            (" ", false),
            ("codex", false),
            ("/opt/bin/codex", false),
            (r"C:\bin\Codex.EXE", false),
            ("/opt/bin/my-codex", true),
            ("npx", true),
        ] {
            let found = is_wrapper_launch(Some(&launch(command, &["-c"])), "codex", &[]);
            assert_eq!(found, wrapped, "{command:?}");
        }
        for (args, isolated) in [
            (&["--search", "-C", "/x"][..], false),
            (&["--", "--oss"], false),
            (&["--ossify"], false),
            (&["--oss"], true),
            (&["--search", "--oss=x"], true),
            (&["-pwork"], true),
            (&["-p", "work"], true),
        ] {
            let launch = launch("codex", args);
            let found = is_wrapper_launch(Some(&launch), "codex", &["-p", "--oss"]);
            assert_eq!(found, isolated, "{args:?}");
        }
    }
}
