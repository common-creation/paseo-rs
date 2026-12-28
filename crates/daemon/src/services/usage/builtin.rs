//! The usage sources that come with the daemon. Upstream ships them as plugins, so they answer
//! like those do.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use paseo_plugin_runtime::PluginUsageSourceMetadata;
use serde_json::{Value, json};

use super::mistral_vibe;
use super::plugin_sources::PluginUsageSource;
pub(super) use crate::integrations::UsageHost;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BuiltinSource {
    MistralVibe,
}

impl BuiltinSource {
    const ALL: [Self; 1] = [Self::MistralVibe];

    fn metadata(self) -> PluginUsageSourceMetadata {
        match self {
            Self::MistralVibe => PluginUsageSourceMetadata {
                id: "mistral-vibe".into(),
                label: "Mistral Vibe".into(),
                provider: Some("mistral-vibe".into()),
                providers: Some(vec!["mistral-vibe".into()]),
                locator_env_keys: Some(
                    [
                        "VIBE_HOME",
                        "VIBE_TOKEN_STORE",
                        "VIBE_AUTH_MECHANISM",
                        "VIBE_CLI_OIDC_ENABLED",
                        "VIBE_CLI_OIDC_ISSUER",
                        "VIBE_CLI_OIDC_CLIENT_ID",
                        "VIBE_CLI_OIDC_AUDIENCE",
                        "VIBE_CLI_OIDC_ORGANIZATION_ID",
                        "VIBE_CLI_OIDC_WORKSPACE_ID",
                    ]
                    .map(str::to_owned)
                    .to_vec(),
                ),
                icon: Some(include_str!("../../../assets/mistral-vibe-icon.svg").into()),
                refresh: None,
                cache_ttl_ms: None,
            },
        }
    }

    /// The accounts of a scope, in the form a plugin returns them.
    pub(super) async fn discover(
        self,
        host: Arc<dyn UsageHost>,
        scope: Value,
    ) -> Result<Value, String> {
        blocking(move || match self {
            Self::MistralVibe => Ok(mistral_vibe::discover(&*host, &scope)),
        })
        .await
    }

    pub(super) async fn fetch(
        self,
        host: Arc<dyn UsageHost>,
        input: Value,
    ) -> Result<Value, String> {
        blocking(move || match self {
            Self::MistralVibe => mistral_vibe::fetch(&*host, input),
        })
        .await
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
    pub(super) variables: BTreeMap<String, String>,
    pub(super) home: Option<PathBuf>,
    /// The command that the provider launches.
    pub(super) command: Option<String>,
}

impl LoginScope {
    pub(super) fn read(host: &dyn UsageHost, scope: &Value) -> Self {
        let read = |value: &Value| {
            let entries = value.as_object().into_iter().flatten();
            let entries =
                entries.filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())));
            entries.collect::<BTreeMap<String, String>>()
        };
        let session = scope["kind"] == "session";
        let launch = &scope["launch"];
        let mut variables = if session {
            read(&scope["env"])
        } else {
            host.variables()
        };
        variables.extend(read(&launch["env"]));
        let own_home = ["HOME", "USERPROFILE"]
            .iter()
            .filter_map(|key| variables.get(*key))
            .find(|home| !home.is_empty())
            .filter(|_| session || launch.is_object());
        Self {
            provider: scope["provider"].as_str().map(str::to_owned),
            home: own_home.map(PathBuf::from).or_else(|| host.home_dir()),
            variables,
            command: launch["command"].as_str().map(str::to_owned),
        }
    }
}

/// Whether a launch runs something else than `binary`, whose login is then unknown.
pub(super) fn is_wrapper_launch(command: Option<&str>, binary: &str) -> bool {
    let command = command.map(str::trim).filter(|command| !command.is_empty());
    command.is_some_and(|command| {
        let base = command.rsplit(['/', '\\']).next().unwrap_or_default();
        let base = base.to_ascii_lowercase();
        let stem = [".exe", ".cmd", ".bat", ".ps1"]
            .iter()
            .find_map(|extension| base.strip_suffix(extension));
        stem.unwrap_or(&base) != binary
    })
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
    let response = host.get(url, &all).ok()?;
    // The credentials are not for where a redirect leads.
    let redirects = (300..400).contains(&response.status);
    (!redirects).then(|| (response.status, serde_json::from_str(&response.body).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_hides_the_login() {
        for (command, wrapped) in [
            (None, false),
            (Some(" "), false),
            (Some("vibe-acp"), false),
            (Some("/opt/bin/vibe-acp"), false),
            (Some(r"C:\bin\Vibe-ACP.EXE"), false),
            (Some("/opt/bin/my-vibe-acp"), true),
            (Some("uvx"), true),
        ] {
            let found = is_wrapper_launch(command, "vibe-acp");
            assert_eq!(found, wrapped, "{command:?}");
        }
    }
}
