//! The desktop-managed daemon as a process of its own, like upstream's desktop runs it: it can go
//! on when the app quits. The program is the app itself, so both always have the same version.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use paseo_client::{normalize_host_target, read_running_lock};
use paseo_core::config::{read_persisted_config, resolve_managed_listen_address};
use paseo_core::pid_lock::PidLockInfo;
use paseo_daemon::{
    AgentHookFiles, DaemonConfig, DaemonIntegrations, DaemonLaunchOptions,
    start_daemon_with_integrations_and_options,
};
use paseo_desktop::daemon_host::{
    BoxFuture, DaemonLauncher, DaemonStartError, DaemonStartRequest, OwnedDaemon, request_stop,
};
use tokio::process::{Child, Command};

/// `<app> --paseo-run-daemon <home>` runs the daemon instead of the app.
pub const RUN_DAEMON_FLAG: &str = "--paseo-run-daemon";
/// What the line in the log that says why the daemon failed starts with.
const FAILURE: &str = "paseo-desktop: ";
const POLL: Duration = Duration::from_millis(50);
const STOP_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Starts the daemon in a process that can outlive the app.
#[derive(Debug)]
pub struct ProcessDaemonLauncher {
    program: PathBuf,
    env: Vec<(String, String)>,
}

impl ProcessDaemonLauncher {
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            env: Vec::new(),
        }
    }

    /// Adds to the environment that the daemon inherits.
    pub fn with_env(mut self, env: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env.extend(env);
        self
    }

    fn spawn(&self, home: &Path, log: File) -> std::io::Result<Child> {
        let mut command = Command::new(&self.program);
        command
            .arg(RUN_DAEMON_FLAG)
            .arg(home)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .envs(DaemonIntegrations::shell_env())
            .envs(self.env.iter().map(|(key, value)| (key, value)));
        for name in [
            "PASEO_LISTEN",
            "PORT",
            "PASEO_HOST",
            "PASEO_DESKTOP_MANAGED",
            "PASEO_RS_HOME",
        ] {
            command.env_remove(name);
        }
        command.env("PASEO_HOME", home);
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        command.spawn()
    }
}

impl DaemonLauncher for ProcessDaemonLauncher {
    fn start(
        &self,
        request: DaemonStartRequest,
    ) -> BoxFuture<'_, Result<Box<dyn OwnedDaemon>, DaemonStartError>> {
        Box::pin(async move {
            let home = request.paseo_home;
            let failed = |error: std::io::Error| DaemonStartError::Failed(error.to_string());
            let log = Log::open(&home).map_err(failed)?;
            let mut child = self
                .spawn(&home, log.file.try_clone().map_err(failed)?)
                .map_err(failed)?;
            let pid = child.id().map(u64::from);
            loop {
                let lock = running_lock(&home).await;
                if lock.as_ref().is_some_and(|lock| Some(lock.pid) != pid) {
                    return Err(DaemonStartError::AlreadyRunning);
                }
                if let Some(status) = child.try_wait().map_err(failed)? {
                    return Err(DaemonStartError::Failed(log.failure(status)));
                }
                if let Some(address) = lock.as_ref().and_then(Address::of) {
                    return Ok(Box::new(ProcessDaemon {
                        child: tokio::sync::Mutex::new(child),
                        pid,
                        home,
                        log,
                        address: Mutex::new(address),
                        keep_terminals: AtomicBool::new(false),
                    }) as Box<dyn OwnedDaemon>);
                }
                tokio::time::sleep(POLL).await;
            }
        })
    }
}

async fn running_lock(home: &Path) -> Option<PidLockInfo> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || read_running_lock(&home).ok())
        .await
        .ok()
        .flatten()
}

#[derive(Clone)]
struct Address {
    listen: String,
    owner_endpoint: Option<String>,
}

impl Address {
    fn of(lock: &PidLockInfo) -> Option<Self> {
        let listen = lock.listen.as_deref().filter(|listen| !listen.is_empty())?;
        Some(Self {
            listen: normalize_host_target(listen).ok()?,
            owner_endpoint: lock.owner_endpoint.clone(),
        })
    }
}

/// `daemon.log`, where the daemons that the CLI starts write too.
struct Log {
    path: PathBuf,
    file: File,
    /// Where this daemon starts to write.
    start: u64,
}

impl Log {
    fn open(home: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(home)?;
        let path = home.join("daemon.log");
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        let start = file.metadata()?.len();
        Ok(Self { path, file, start })
    }

    /// Why the daemon ended: what it said last, or how it exited.
    fn failure(&self, status: std::process::ExitStatus) -> String {
        let mut text = Vec::new();
        let _ = File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.start))?;
            file.read_to_end(&mut text)
        });
        String::from_utf8_lossy(&text)
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(FAILURE))
            .map_or_else(|| status.to_string(), str::to_owned)
    }
}

struct ProcessDaemon {
    child: tokio::sync::Mutex<Child>,
    pid: Option<u64>,
    home: PathBuf,
    log: Log,
    /// Where it listened when last seen: it lets go of the lock while it restarts itself.
    address: Mutex<Address>,
    keep_terminals: AtomicBool,
}

impl ProcessDaemon {
    fn address(&self) -> Address {
        let mut address = self.address.lock().expect("daemon address");
        if let Some(current) = read_running_lock(&self.home)
            .ok()
            .filter(|lock| Some(lock.pid) == self.pid)
            .as_ref()
            .and_then(Address::of)
        {
            *address = current;
        }
        address.clone()
    }
}

impl OwnedDaemon for ProcessDaemon {
    fn listen_address(&self) -> String {
        self.address().listen
    }
    fn owner_endpoint(&self) -> Option<String> {
        self.address().owner_endpoint
    }
    fn restart_listen(&self) -> String {
        self.address().listen
    }
    // The process starts the daemon that follows itself.
    fn wait_restart_request(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
    fn wait_stopped(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async {
            match self.child.lock().await.wait().await {
                Ok(status) if status.success() => None,
                Ok(status) => Some(self.log.failure(status)),
                Err(error) => Some(error.to_string()),
            }
        })
    }
    fn keep_terminals(&self) {
        self.keep_terminals.store(true, Ordering::SeqCst);
    }
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, Result<(), String>> {
        Box::pin(async move {
            let Address {
                listen,
                owner_endpoint,
            } = self.address();
            // Upstream keeps none on Windows: they run this program, which an update replaces.
            let keep = cfg!(unix) && self.keep_terminals.load(Ordering::SeqCst);
            let mut child = self.child.into_inner();
            let failed = |error: std::io::Error| error.to_string();
            if child.try_wait().map_err(failed)?.is_some() {
                return Ok(());
            }
            let asked = request_stop(
                owner_endpoint.as_deref().unwrap_or(&listen),
                &self.home,
                keep,
                STOP_REQUEST_TIMEOUT,
            )
            .await;
            if asked.is_err()
                && let Some(pid) = child.id()
                && paseo_core::process::signal_process(pid, false).is_err()
            {
                child.start_kill().map_err(failed)?;
            }
            child.wait().await.map(drop).map_err(failed)
        })
    }
    fn leave_running(self: Box<Self>) -> BoxFuture<'static, Result<(), String>> {
        // Dropping the child does not end it.
        Box::pin(async { Ok(()) })
    }
}

/// Runs the daemon of `home`, and the ones that follow when it is asked to restart, until it is
/// told to stop. This is `paseo-rs daemon run --managed` for the daemon of the app.
pub fn run_daemon(home: PathBuf) -> Result<(), String> {
    // Signals for the terminal that the app was started from are not for the daemon.
    #[cfg(unix)]
    let _ = paseo_core::process::start_session();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?
        .block_on(serve(home))
}

async fn serve(home: PathBuf) -> Result<(), String> {
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut previous: Option<(String, String)> = None;
    loop {
        let config = read_persisted_config(&home, true).map_err(|error| error.to_string())?;
        let resolved = resolve_managed_listen_address(&config);
        // Keep allocated ports only for an unchanged launch.
        let listen = match previous.take() {
            Some((prior, bound)) if prior == resolved => bound,
            _ => resolved.clone(),
        };
        let daemon = start_daemon_with_integrations_and_options(
            DaemonConfig {
                paseo_home: home.clone(),
                listen,
            },
            DaemonLaunchOptions {
                desktop_managed: true,
                agent_hooks: AgentHookFiles::of_user(),
                opencode_service: true,
                relay: Some(Default::default()),
                ..Default::default()
            },
            DaemonIntegrations::default(),
        )
        .await
        .map_err(|error| error.to_string())?;
        println!("listening on {}", daemon.listen_address());
        let restart = tokio::select! {
            biased;
            result = &mut shutdown => {
                result.map_err(|error| error.to_string())?;
                false
            }
            () = daemon.wait_shutdown_request() => false,
            reason = daemon.wait_fatal() => {
                let _ = daemon.shutdown().await;
                return Err(reason);
            }
            request = daemon.wait_restart_request() => {
                println!("daemon restart requested (reason: {:?})", request.reason);
                true
            }
        };
        previous = Some((resolved, daemon.restart_listen()));
        daemon.shutdown().await.map_err(|error| error.to_string())?;
        println!("daemon stopped");
        if !restart {
            return Ok(());
        }
    }
}

#[cfg(unix)]
async fn shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}
