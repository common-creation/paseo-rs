//! Boundary between the desktop shell and the process that hosts it: the executable supplies
//! the daemon and the login-shell environment import, so this crate does not link the daemon.
use std::{
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

use paseo_client::DaemonClient;
use paseo_protocol::SessionOutboundMessage;

/// A sendable future returned through the host interface.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the bridge asks for when it starts the desktop-managed daemon.
#[derive(Clone, Debug)]
pub struct DaemonStartRequest {
    pub paseo_home: PathBuf,
    pub listen: String,
}

/// Failure to start a desktop-managed daemon.
#[derive(Debug)]
pub enum DaemonStartError {
    /// Another process holds the daemon lock for this home.
    AlreadyRunning,
    /// Any other startup failure, already rendered for display.
    Failed(String),
}

/// Starts a desktop-managed daemon.
pub trait DaemonLauncher: fmt::Debug + Send + Sync {
    fn start(
        &self,
        request: DaemonStartRequest,
    ) -> BoxFuture<'_, Result<Box<dyn OwnedDaemon>, DaemonStartError>>;
}

/// A daemon this process started. It stops when the app quits unless the user keeps it.
pub trait OwnedDaemon: Send + Sync {
    fn listen_address(&self) -> String;
    /// Where the programs of this user connect as the owner of the daemon.
    fn owner_endpoint(&self) -> Option<String>;
    /// Listen address to reuse when the daemon is restarted.
    fn restart_listen(&self) -> String;
    /// Resolves when the daemon asks to be restarted.
    fn wait_restart_request(&self) -> BoxFuture<'_, ()>;
    /// Resolves when the daemon has stopped: with the reason when it could not go on, and with
    /// nothing when someone else asked it to.
    fn wait_stopped(&self) -> BoxFuture<'_, Option<String>>;
    /// Makes the shutdown that follows leave the terminals to the next daemon.
    fn keep_terminals(&self);
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, Result<(), String>>;
    /// Lets the daemon go on without the app, where it can.
    fn leave_running(self: Box<Self>) -> BoxFuture<'static, Result<(), String>> {
        self.shutdown()
    }
}

/// Asks the daemon at `endpoint` to stop. One that runs inside an older app refuses.
pub async fn request_stop(
    endpoint: &str,
    home: &Path,
    keep_terminals: bool,
    timeout: Duration,
) -> Result<(), String> {
    let identity = crate::bridge::desktop_identity();
    let client = DaemonClient::connect(endpoint, home, timeout, &identity)
        .await
        .map_err(|error| error.to_string())?;
    stop(client, keep_terminals).await
}

/// Asks the daemon that `client` is connected to to stop.
pub(crate) async fn stop(mut client: DaemonClient, keep_terminals: bool) -> Result<(), String> {
    let id = paseo_client::new_request_id();
    let request = paseo_client::shutdown_server_request(&id, keep_terminals);
    let answer = client.request(request, &id).await;
    client.close().await;
    match answer.map_err(|error| error.to_string())? {
        SessionOutboundMessage::OtherStatus { payload }
            if matches!(payload.shutdown_requested(), Some(Ok(_))) =>
        {
            Ok(())
        }
        _ => Err("unexpected answer to the request to stop".into()),
    }
}

/// Login-shell environment import supplied by the executable.
#[derive(Clone, Copy, Debug)]
pub struct ShellEnvHooks {
    /// Child side of `--paseo-print-shell-env <marker>`: print the marker-delimited dump.
    pub print: fn(marker: &str),
    /// Run the login shell and install the process-wide overlay. Blocks and returns false on failure.
    pub load: fn(dump_command: Vec<String>) -> bool,
}

/// Everything the executable injects into the desktop shell.
#[derive(Clone, Debug)]
pub struct DesktopHost {
    pub daemon_launcher: Arc<dyn DaemonLauncher>,
    pub shell_env: Option<ShellEnvHooks>,
}

static HOST: OnceLock<DesktopHost> = OnceLock::new();

/// Installs the process-wide host before bridge options are constructed.
pub fn install(host: DesktopHost) -> Result<(), String> {
    HOST.set(host).map_err(|_| "desktop already started".into())
}

pub(crate) fn installed() -> Option<&'static DesktopHost> {
    HOST.get()
}

pub(crate) fn default_launcher() -> Arc<dyn DaemonLauncher> {
    match installed() {
        Some(host) => host.daemon_launcher.clone(),
        None => Arc::new(Unavailable),
    }
}

#[derive(Debug)]
struct Unavailable;

impl DaemonLauncher for Unavailable {
    fn start(
        &self,
        _: DaemonStartRequest,
    ) -> BoxFuture<'_, Result<Box<dyn OwnedDaemon>, DaemonStartError>> {
        Box::pin(async {
            Err(DaemonStartError::Failed(
                "this build cannot start a daemon".into(),
            ))
        })
    }
}
