//! The report on how a provider is set up and what its CLI answers (upstream `getDiagnostic`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use paseo_agent::providers::{
    ProviderKind, ResolvedProviderConfig, omp_config_root, omp_profile_name,
};
use paseo_protocol::{ProviderSnapshotEntry, ProviderStatus};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{
    Inspection, PluginInstallation, ProviderCommand, ProviderInstallationService, VERSION_TIMEOUT,
    signal_name,
};
use crate::services::agent::AgentService;

const REPORT_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const OLDEST_OMP: [u32; 3] = [16, 3, 9];

/// A configured provider and what it runs.
pub(crate) struct DiagnosedProvider {
    pub(crate) config: ResolvedProviderConfig,
    /// Whether the user chose the command.
    pub(crate) overridden: bool,
    pub(crate) runs: DiagnosedLaunch,
}

pub(crate) enum DiagnosedLaunch {
    Cli(ProviderCommand),
    Plugin(Box<PluginInstallation>, bool),
}

/// The rows of a report.
#[derive(Default)]
struct Rows(Vec<String>);

impl Rows {
    fn add(&mut self, label: &str, value: impl AsRef<str>) {
        self.0.push(format!("  {label}: {}", value.as_ref()));
    }

    fn version(&mut self, output: Result<(String, String), String>) {
        self.add(
            "Version",
            match output {
                Ok((stdout, stderr)) => [stdout, stderr]
                    .into_iter()
                    .find(|text| !text.is_empty())
                    .unwrap_or_else(|| "unknown".into()),
                Err(error) => format!("error: {error}"),
            },
        );
    }

    /// Where the daemon finds the command (upstream `buildCommandResolutionDiagnosticRows`).
    async fn command(
        &mut self,
        overridden: bool,
        configured: &[String],
        path: Option<&String>,
        names: &[&str],
    ) {
        let variable = |name: &str| {
            let value = paseo_agent::login_shell::var(name)?;
            Some(value.to_string_lossy().into_owned())
        };
        let source = if overridden { "override" } else { "default" };
        self.add("Command source", source);
        self.add("Configured command", configured.join(" "));
        let path = path.cloned().or_else(|| variable("PATH"));
        let path = path.unwrap_or_default();
        let shown = match truncated(&path) {
            shown if shown.is_empty() => "(empty)".to_owned(),
            shown => shown,
        };
        self.add("Daemon PATH", shown);
        let shell = if cfg!(windows) {
            variable("ComSpec").unwrap_or_else(|| "cmd.exe".into())
        } else {
            variable("SHELL").unwrap_or_else(|| "/bin/sh".into())
        };
        self.add("Daemon shell", &shell);
        let is_name = |name: &&str| !name.trim().is_empty() && !name.contains(['/', '\\']);
        let names: Vec<&str> = names.iter().copied().filter(is_name).collect();
        if names.is_empty() {
            return self.add("PATH matches", "not checked");
        }
        let matches = path_matches(&path, &names);
        let matches = if matches.is_empty() {
            "none".to_owned()
        } else {
            matches.join("\n    ")
        };
        self.add("PATH matches", matches);
        for name in names {
            self.search(&shell, name).await;
        }
    }

    /// What the system itself finds, which may differ from the search of the daemon.
    async fn search(&mut self, shell: &str, name: &str) {
        if cfg!(windows) {
            let found = command_output("where.exe", &[name]).await;
            self.add(&format!("where.exe {name}"), found);
            let script = format!(
                "$ErrorActionPreference = 'Continue'; Get-Command -All {} | \
                 Select-Object CommandType,Source,Name,Definition | Format-List",
                json!(name)
            );
            let args = [
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ];
            let found = command_output("powershell.exe", &args).await;
            return self.add(&format!("powershell Get-Command -All {name}"), found);
        }
        let found = command_output("/usr/bin/which", &["-a", name]).await;
        self.add(&format!("which -a {name}"), found);
        let quoted = format!("type -a '{}'", name.replace('\'', "'\\''"));
        let found = command_output(shell, &["-lc", &quoted]).await;
        let shell = Path::new(shell).file_name().unwrap_or_default();
        let label = format!("{} -lc type -a {name}", shell.to_string_lossy());
        self.add(&label, found);
    }
}

impl ProviderInstallationService {
    pub(crate) async fn diagnostic(
        &self,
        agent: &AgentService,
        provider: &str,
    ) -> Result<String, String> {
        let Some(diagnosed) = agent.diagnosed_provider(provider).await? else {
            return Ok(format!(
                "{provider}\n  Error: Provider {provider} is not configured"
            ));
        };
        let label = &diagnosed.config.label;
        let report = tokio::time::timeout(
            REPORT_TIMEOUT,
            Box::pin(self.diagnose(agent, provider, &diagnosed)),
        );
        let (report, entry) = tokio::join!(report, agent.checked_provider(provider));
        let (name, mut rows) = report.unwrap_or_else(|_| {
            let mut rows = Rows::default();
            let timeout = REPORT_TIMEOUT.as_millis();
            let error = format!("Timed out collecting {label} diagnostic after {timeout}ms");
            rows.add("Error", error);
            (label.clone(), rows)
        });
        let models = match &entry {
            Some(entry) if entry.status == ProviderStatus::Ready => {
                entry.models.as_ref().map_or(0, Vec::len).to_string()
            }
            _ => "—".to_owned(),
        };
        rows.add("Models", models);
        rows.add("Status", status(entry.as_ref()));
        Ok(format!("{name}\n{}", rows.0.join("\n")))
    }

    async fn diagnose(
        &self,
        agent: &AgentService,
        provider: &str,
        diagnosed: &DiagnosedProvider,
    ) -> (String, Rows) {
        let config = &diagnosed.config;
        let overridden = diagnosed.overridden;
        let mut rows = Rows::default();
        let command = match &diagnosed.runs {
            DiagnosedLaunch::Plugin(plugin, has_status) => {
                self.diagnose_plugin(agent, provider, diagnosed, plugin, &mut rows)
                    .await;
                if let Err(error) = plugin_status(plugin, *has_status, &mut rows).await {
                    rows.add("Error", error);
                }
                return (config.label.clone(), rows);
            }
            DiagnosedLaunch::Cli(command) => command,
        };
        let (name, binary) = match command.kind {
            ProviderKind::Claude => ("Claude Code", "claude"),
            ProviderKind::Codex => ("Codex", "codex"),
            ProviderKind::Copilot => ("Copilot", "copilot"),
            ProviderKind::OpenCode => ("OpenCode", "opencode"),
            ProviderKind::Pi => ("Pi", "pi"),
            ProviderKind::Omp => ("Oh My Pi (OMP)", "omp"),
            ProviderKind::GenericAcp => {
                diagnose_acp(config, command, &mut rows).await;
                return (format!("{} (ACP)", config.label), rows);
            }
            ProviderKind::Antigravity
            | ProviderKind::MistralVibe
            | ProviderKind::Muse
            | ProviderKind::Plugin => {
                let program = config.program().unwrap_or_default();
                let path = config.env.get("PATH");
                rows.command(overridden, &config.command, path, &[program])
                    .await;
                let path = command.locate();
                rows.add("Resolved path", resolved(path.as_deref()));
                if path.is_some() {
                    rows.add("Version", self.inspected(agent, provider).await);
                }
                return (config.label.clone(), rows);
            }
        };
        if command.kind == ProviderKind::OpenCode
            && let Some(url) = paseo_agent::providers::opencode_server_url(config).await
        {
            let url = url.unwrap_or_else(|error| format!("Error - {error}"));
            rows.add("OpenCode server", url);
            return (name.to_owned(), rows);
        }
        let program = command.executable.to_string_lossy().into_owned();
        let mut configured = vec![program.clone()];
        configured.extend(command.args.iter().cloned());
        let is_omp = command.kind == ProviderKind::Omp;
        let names = match command.kind {
            ProviderKind::Pi => vec![program.as_str()],
            ProviderKind::Omp if program != binary => vec![binary, &program],
            _ => vec![binary],
        };
        let path = command.env.get("PATH").filter(|_| is_omp);
        rows.command(overridden, &configured, path, &names).await;
        let label = if overridden {
            "Binary (override)"
        } else {
            "Binary"
        };
        let version = rows.binary(label, command, &[]).await;
        if let Some(path) = command.locate() {
            match command.kind {
                ProviderKind::Claude => {
                    if let Some(auth) = claude_auth(command, &path).await {
                        rows.add("Auth", auth);
                    }
                }
                ProviderKind::OpenCode => {
                    let auth = command.read(&path, &["auth", "list"], VERSION_TIMEOUT);
                    rows.add("Auth", listed(auth.await));
                }
                _ => {}
            }
        }
        match command.kind {
            ProviderKind::Pi => {
                let home = std::env::home_dir().unwrap_or_default();
                let found = home.join(".pi/agent/auth.json").exists();
                rows.add(
                    "Auth config (~/.pi/agent/auth.json)",
                    if found { "found" } else { "not found" },
                );
            }
            ProviderKind::Omp => {
                rows.add("Version support", omp_support(&version));
                if let Err(error) = omp_paths(command, &mut rows) {
                    rows.add("Error", error);
                }
                // Upstream names the Bun that runs its daemon. This one has none, so it is the one
                // that would run OMP.
                let bun = ProviderCommand {
                    executable: "bun".into(),
                    args: Vec::new(),
                    ..command.clone()
                };
                let version = match bun.locate() {
                    Some(path) => bun.read(&path, &["--version"], VERSION_TIMEOUT).await.ok(),
                    None => None,
                };
                let version = version.map_or_else(|| "unavailable".into(), |(stdout, _)| stdout);
                let runtime = format!("{version}; npm-installed OMP requires Bun >= 1.3.14");
                rows.add("Bun runtime", runtime);
            }
            _ => {}
        }
        (name.to_owned(), rows)
    }

    async fn diagnose_plugin(
        &self,
        agent: &AgentService,
        provider: &str,
        diagnosed: &DiagnosedProvider,
        plugin: &PluginInstallation,
        rows: &mut Rows,
    ) {
        let Ok(Some(launch)) = &plugin.launch else {
            return;
        };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let args = launch["args"].as_array().into_iter().flatten().map(text);
        // The located program replaces the configured one in the launch.
        let program = diagnosed.config.program().unwrap_or_default();
        let configured: Vec<_> = std::iter::once(program.to_owned()).chain(args).collect();
        let path = launch["env"]["PATH"].as_str().map(str::to_owned);
        let overridden = diagnosed.overridden;
        rows.command(overridden, &configured, path.as_ref(), &[program])
            .await;
        if launch["resolved"] != true {
            rows.add("Resolved path", "not found");
            return;
        }
        rows.add("Resolved path", text(&launch["command"]));
        if plugin.metadata.has_inspect {
            rows.add("Version", self.inspected(agent, provider).await);
        }
    }

    /// The version as the Installation row shows it.
    async fn inspected(&self, agent: &AgentService, provider: &str) -> String {
        let installation = Box::pin(self.inspect(agent, provider, true)).await;
        match installation.map(|found| found.and_then(|found| found.inspection)) {
            Ok(Some(Inspection::NotInstalled)) => "not installed".into(),
            Ok(Some(Inspection::Error { message })) => format!("error: {message}"),
            Ok(Some(Inspection::Installed {
                version: Some(version),
            })) if !version.trim().is_empty() => version.trim().to_owned(),
            Ok(_) => "unknown".into(),
            Err(error) => format!("error: {error}"),
        }
    }
}

impl Rows {
    /// The program, where it was found and its version, with `prefix` before `--version`. Returns
    /// the version.
    async fn binary(&mut self, label: &str, command: &ProviderCommand, prefix: &[&str]) -> String {
        self.add(label, command.executable.to_string_lossy());
        let path = command.locate();
        self.add("Resolved path", resolved(path.as_deref()));
        let output = match &path {
            Some(path) => {
                let args: Vec<_> = prefix.iter().copied().chain(["--version"]).collect();
                command.read(path, &args, VERSION_TIMEOUT).await
            }
            None => Ok(Default::default()),
        };
        let version = output.as_ref().map(|(stdout, stderr)| {
            let text = if stdout.is_empty() { stderr } else { stdout };
            text.clone()
        });
        let version = version.unwrap_or_default();
        self.version(output);
        version
    }
}

async fn diagnose_acp(config: &ResolvedProviderConfig, command: &ProviderCommand, rows: &mut Rows) {
    rows.add("Provider ID", &config.id);
    rows.add("Configured command", config.command.join(" "));
    // Its arguments start the agent, except for those that tell a runner which package to run.
    let prefix = package_prefix(config.program().unwrap_or_default(), config.args());
    let launcher = ProviderCommand {
        args: Vec::new(),
        ..command.clone()
    };
    rows.binary("Launcher binary", &launcher, &prefix).await;
    let mut line = vec![config.program().unwrap_or_default()];
    line.extend(prefix);
    line.push("--version");
    rows.add("Version command", line.join(" "));
    for (label, value) in paseo_agent::providers::probe_acp(config).await {
        rows.add(label, truncated(&value));
    }
}

/// The arguments of a package runner up to the package.
fn package_prefix<'a>(launcher: &str, args: &'a [String]) -> Vec<&'a str> {
    if !["npx", "bunx", "pnpm", "uvx"].contains(&launcher) {
        return Vec::new();
    }
    let mut args = args.iter().map(String::as_str).peekable();
    let mut prefix: Vec<_> = args.next_if_eq(&"dlx").into_iter().collect();
    while let Some(arg) = args.next() {
        prefix.push(arg);
        if arg == "--package" || arg == "-p" {
            prefix.extend(args.next());
        } else if !arg.starts_with('-') {
            break;
        }
    }
    prefix
}

/// What the plugin says about its provider, one row per line.
async fn plugin_status(
    plugin: &PluginInstallation,
    has_status: bool,
    rows: &mut Rows,
) -> Result<(), String> {
    let launch = plugin.launch.as_ref().map_err(Clone::clone)?;
    if let Some(launch) = launch
        && launch["resolved"] != true
    {
        let command = launch["command"].as_str().unwrap_or_default();
        return Err(format!("{command} not found on PATH"));
    }
    if !has_status {
        return Ok(());
    }
    let request = match launch {
        Some(launch) => json!({ "launch": launch }),
        None => json!({}),
    };
    let (id, provider) = (&plugin.plugin_id, &plugin.provider_id);
    let status = plugin
        .service
        .provider_status(id, provider, request)
        .await?;
    let text = status["diagnostic"].as_str().unwrap_or_default();
    if status["available"] != true {
        return Err(text.to_owned());
    }
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    rows.0.extend(lines.map(|line| format!("  {line}")));
    Ok(())
}

fn status(entry: Option<&ProviderSnapshotEntry>) -> String {
    let Some(entry) = entry else {
        return "Unavailable".into();
    };
    match entry.status {
        ProviderStatus::Ready => "Ready".into(),
        ProviderStatus::Unavailable => "Unavailable".into(),
        ProviderStatus::Error => {
            let error = entry.error.as_deref().unwrap_or("Unknown error");
            format!("Error: {error}")
        }
        _ => "Loading".into(),
    }
}

fn resolved(path: Option<&Path>) -> String {
    path.map_or_else(|| "not found".into(), |path| path.display().to_string())
}

/// Everything Claude says of its sign-in. It fails while signed out, and says so on stdout.
async fn claude_auth(command: &ProviderCommand, path: &Path) -> Option<String> {
    let output = command.output(path, &["auth", "status"], VERSION_TIMEOUT);
    let text = match output.await {
        Ok((stdout, stderr, failure)) => {
            let stderr = Some(stderr).filter(|text| !text.is_empty()).or(failure);
            [stdout, stderr.unwrap_or_default()].join("\n")
        }
        Err(error) => error,
    };
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

fn listed(output: Result<(String, String), String>) -> String {
    match output {
        Ok((stdout, stderr)) => match if stdout.is_empty() { stderr } else { stdout } {
            text if text.is_empty() => "(empty)".into(),
            text => text.replace('\n', "\n    "),
        },
        Err(error) => format!("Error - {error}"),
    }
}

fn omp_support(version: &str) -> String {
    let [major, minor, patch] = OLDEST_OMP;
    let oldest = format!("minimum {major}.{minor}.{patch}");
    let pattern = regex::Regex::new(r"(\d+)\.(\d+)\.(\d+)\b").expect("static regex");
    let numbers = pattern.captures(version).and_then(|found| {
        let number = |at: usize| found[at].parse::<u32>().ok();
        Some([number(1)?, number(2)?, number(3)?])
    });
    let Some(numbers) = numbers else {
        return format!("unknown ({oldest})");
    };
    let supported = if numbers >= OLDEST_OMP {
        "supported"
    } else {
        "unsupported"
    };
    let [major, minor, patch] = numbers;
    format!("{major}.{minor}.{patch} ({supported}; {oldest})")
}

/// Where OMP keeps its files (upstream `resolveOmpDiagnosticPaths`).
fn omp_paths(command: &ProviderCommand, rows: &mut Rows) -> Result<(), String> {
    let env = paseo_agent::login_shell::launch_env(command.env.clone());
    let set = |name: &str| env.get(name).filter(|value| !value.is_empty());
    let profile = env.get("OMP_PROFILE").or_else(|| env.get("PI_PROFILE"));
    let profile = omp_profile_name(profile.map_or("", String::as_str))?;
    let in_profile = |root: PathBuf| match &profile {
        Some(profile) => root.join("profiles").join(profile),
        None => root,
    };
    let home = std::env::home_dir().unwrap_or_default();
    let config = in_profile(omp_config_root(
        &home,
        set("PI_CONFIG_DIR").map(String::as_str),
    ));
    let default_agent = config.join("agent");
    let agent = set("PI_CODING_AGENT_DIR")
        .filter(|_| profile.is_none())
        .and_then(|directory| std::path::absolute(directory).ok())
        .unwrap_or_else(|| default_agent.clone());
    let xdg = |name: &str| {
        let base = set(name).filter(|_| cfg!(unix) && agent == default_agent)?;
        Some(in_profile(Path::new(base).join("omp"))).filter(|root| root.exists())
    };
    let data = xdg("XDG_DATA_HOME");
    let database = data.as_ref().unwrap_or(&agent).join("agent.db");
    let found = if database.exists() {
        "found"
    } else {
        "not found"
    };
    rows.add("Active profile", profile.as_deref().unwrap_or("default"));
    rows.add("Config root", config.to_string_lossy());
    rows.add("Agent directory", agent.to_string_lossy());
    rows.add(
        "Agent database",
        format!("{} ({found})", database.display()),
    );
    let roots = [
        ("XDG data root", data),
        ("XDG state root", xdg("XDG_STATE_HOME")),
        ("XDG cache root", xdg("XDG_CACHE_HOME")),
    ];
    for (label, root) in roots {
        rows.add(label, root.as_ref().unwrap_or(&config).to_string_lossy());
    }
    Ok(())
}

/// Every program of these names in a search path.
fn path_matches(path: &str, names: &[&str]) -> Vec<String> {
    let extensions = if cfg!(windows) {
        let known = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        known.split(';').map(str::to_owned).collect()
    } else {
        Vec::new()
    };
    let mut matches: Vec<String> = Vec::new();
    for directory in std::env::split_paths(path) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        for name in names {
            let own = std::iter::once((*name).to_owned());
            let extended = extensions.iter().filter(|_| !name.contains('.'));
            for name in own.chain(extended.map(|extension| format!("{name}{extension}"))) {
                let candidate = directory.join(name);
                let shown = candidate.display().to_string();
                if is_program(&candidate) && !matches.contains(&shown) {
                    matches.push(shown);
                }
            }
        }
    }
    matches
}

fn is_program(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

/// As much of a text as a report shows.
fn truncated(text: &str) -> String {
    let mut units = text.trim().encode_utf16();
    let mut shown = String::from_utf16_lossy(&units.by_ref().take(4096).collect::<Vec<_>>());
    if units.next().is_some() {
        shown.push_str("…(truncated)");
    }
    shown
}

/// What a command prints, or how it failed.
async fn command_output(program: &str, args: &[&str]) -> String {
    async fn read(
        pipe: impl AsyncRead + Unpin,
        bytes: &mut Vec<u8>,
        stream: &str,
    ) -> Result<(), String> {
        const LIMIT: usize = 32 * 1024;
        pipe.take((LIMIT + 1) as u64)
            .read_to_end(bytes)
            .await
            .map_err(|e| e.to_string())?;
        if bytes.len() > LIMIT {
            bytes.truncate(LIMIT);
            return Err(format!(
                "{stream} maxBuffer length exceeded\nexit code: ERR_CHILD_PROCESS_STDIO_MAXBUFFER"
            ));
        }
        Ok(())
    }

    let mut command = tokio::process::Command::new(program);
    paseo_core::bounded_command::configure_background_command(command.as_std_mut());
    command.envs(paseo_agent::login_shell::child_env());
    crate::services::process::strip_daemon_password(command.as_std_mut());
    let spawned = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            let code = match error.kind() {
                std::io::ErrorKind::NotFound => "ENOENT",
                std::io::ErrorKind::PermissionDenied => "EACCES",
                _ => return error.to_string(),
            };
            return format!("spawn {program} {code}\nexit code: {code}");
        }
    };
    let out = child.stdout.take().expect("piped stdout");
    let err = child.stderr.take().expect("piped stderr");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        tokio::try_join!(
            async { child.wait().await.map_err(|e| e.to_string()) },
            read(out, &mut stdout, "stdout"),
            read(err, &mut stderr, "stderr"),
        )
    })
    .await;
    let stdout = truncated(&String::from_utf8_lossy(&stdout));
    let stderr = truncated(&String::from_utf8_lossy(&stderr));
    let failure = match result {
        Ok(Ok((status, (), ()))) if status.success() => None,
        Ok(Err(message)) => Some(message),
        result => {
            let mut message = format!("Command failed: {program} {}", args.join(" "));
            if !stderr.is_empty() {
                message.push_str(&format!("\n{stderr}"));
            }
            message.push_str(&match result {
                Ok(Ok((status, (), ()))) => match status.code() {
                    Some(code) => format!("\nexit code: {code}"),
                    None => format!("\nsignal: {}", signal_name(status)),
                },
                _ => "\nsignal: SIGKILL".to_owned(),
            });
            Some(message)
        }
    };
    let mut sections = Vec::new();
    let stderr = (!stderr.is_empty()).then(|| format!("stderr: {stderr}"));
    match failure {
        Some(message) => {
            sections.push(message);
            sections.extend(stderr);
            if !stdout.is_empty() {
                sections.push(format!("stdout: {stdout}"));
            }
        }
        None => {
            if !stdout.is_empty() {
                sections.push(stdout);
            }
            sections.extend(stderr);
        }
    }
    if sections.is_empty() {
        sections.push("(no output)".into());
    }
    sections.join("\n")
}
