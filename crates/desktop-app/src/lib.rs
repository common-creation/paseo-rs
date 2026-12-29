//! The daemon and login-shell services for the desktop executable.
#![forbid(unsafe_code)]

mod daemon_process;

use std::{fmt, sync::Arc};

pub use daemon_process::{ProcessDaemonLauncher, RUN_DAEMON_FLAG, run_daemon};

use paseo_daemon::{
    DaemonConfig, DaemonError, DaemonHandle, DaemonIntegrations,
    DaemonLaunchOptions, start_daemon_with_integrations_and_options,
};
use paseo_desktop::daemon_host::{
    BoxFuture, DaemonLauncher, DaemonStartError, DaemonStartRequest, DesktopHost, OwnedDaemon,
    ShellEnvHooks,
};

/// Launches a desktop-managed daemon inside this process with the supplied integrations, for tests.
pub struct InProcessDaemonLauncher {
    integrations: DaemonIntegrations,
}

impl InProcessDaemonLauncher {
    /// Selects the integrations used for each launch and restart.
    pub fn new(integrations: DaemonIntegrations) -> Self {
        Self { integrations }
    }
}

impl fmt::Debug for InProcessDaemonLauncher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InProcessDaemonLauncher")
            .finish_non_exhaustive()
    }
}

impl DaemonLauncher for InProcessDaemonLauncher {
    fn start(
        &self,
        request: DaemonStartRequest,
    ) -> BoxFuture<'_, Result<Box<dyn OwnedDaemon>, DaemonStartError>> {
        Box::pin(async move {
            let handle = start_daemon_with_integrations_and_options(
                DaemonConfig {
                    paseo_home: request.paseo_home,
                    listen: request.listen,
                },
                DaemonLaunchOptions {
                    desktop_managed: true,
                    ..Default::default()
                },
                self.integrations.clone(),
            )
            .await
            .map_err(|error| match error {
                DaemonError::AlreadyRunning => DaemonStartError::AlreadyRunning,
                other => DaemonStartError::Failed(other.to_string()),
            })?;
            Ok(Box::new(InProcessDaemon(handle)) as Box<dyn OwnedDaemon>)
        })
    }
}

struct InProcessDaemon(DaemonHandle);

impl OwnedDaemon for InProcessDaemon {
    fn listen_address(&self) -> String {
        self.0.listen_address()
    }
    fn owner_endpoint(&self) -> Option<String> {
        self.0.owner_endpoint().map(str::to_owned)
    }
    fn restart_listen(&self) -> String {
        self.0.restart_listen()
    }
    fn wait_restart_request(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            self.0.wait_restart_request().await;
        })
    }
    fn wait_stopped(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async {
            tokio::select! {
                biased;
                reason = self.0.wait_fatal() => Some(reason),
                () = self.0.wait_shutdown_request() => None,
            }
        })
    }
    fn keep_terminals(&self) {
        self.0.keep_terminals();
    }
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async move { self.0.shutdown().await.map_err(|error| error.to_string()) })
    }
}

/// Provides both sides of the login-shell environment probe.
pub fn shell_env_hooks() -> ShellEnvHooks {
    ShellEnvHooks {
        print: DaemonIntegrations::print_shell_env,
        load: |dump_command| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .is_ok_and(|runtime| {
                    runtime
                        .block_on(DaemonIntegrations::load_shell_env(dump_command))
                        .is_ok()
                })
        },
    }
}

/// Supplies the production desktop host.
pub fn host() -> DesktopHost {
    DesktopHost {
        daemon_launcher: Arc::new(ProcessDaemonLauncher::new(
            std::env::current_exe().unwrap_or_default(),
        )),
        shell_env: Some(shell_env_hooks()),
    }
}
