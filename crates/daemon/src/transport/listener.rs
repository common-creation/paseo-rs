use super::{DaemonError, file_download};
use paseo_core::{ListenTarget, parse_listen_string, split_listen};
#[cfg(unix)]
use std::path::PathBuf;
use std::{io, net::SocketAddr, path::Path};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
};

#[derive(Debug)]
pub(super) enum Target {
    Tcp(String, u16),
    #[cfg(unix)]
    Unix(String),
    #[cfg(windows)]
    Pipe(String),
}

pub(super) fn parse(listen: &str) -> Result<(Target, Vec<String>), DaemonError> {
    let invalid = |reason: String| DaemonError::InvalidListen {
        listen: listen.to_owned(),
        reason,
    };
    let mut entries = split_listen(listen)
        .map_err(|error| invalid(error.to_string()))?
        .into_iter();
    let main = entries
        .next()
        .expect("split_listen always returns a main target");
    let target = match parse_listen_string(&main).map_err(|error| invalid(error.to_string()))? {
        ListenTarget::Tcp { host, port } => {
            if port.fract() != 0.0 || !(0.0..=65_535.0).contains(&port) {
                return Err(invalid(format!("invalid TCP port {port}")));
            }
            Target::Tcp(host, port as u16)
        }
        #[cfg(unix)]
        ListenTarget::Socket { path } => Target::Unix(path),
        #[cfg(not(unix))]
        ListenTarget::Socket { .. } => {
            return Err(DaemonError::UnsupportedListen {
                listen: listen.to_owned(),
                reason: "Unix socket listen targets are not supported on this platform".into(),
            });
        }
        #[cfg(windows)]
        ListenTarget::Pipe { path } => Target::Pipe(path),
        #[cfg(not(windows))]
        ListenTarget::Pipe { .. } => {
            return Err(DaemonError::UnsupportedListen {
                listen: listen.to_owned(),
                reason: "Windows named pipe listen targets are not supported on this platform"
                    .into(),
            });
        }
    };
    Ok((target, entries.collect()))
}

pub(crate) enum Listener {
    Tcp(TcpListener, SocketAddr),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener, String, SocketFile),
    /// The end that the next client gets, and the name.
    #[cfg(windows)]
    Pipe(tokio::sync::Mutex<NamedPipeServer>, String),
}

#[cfg(unix)]
pub(crate) struct SocketFile {
    path: std::path::PathBuf,
    inode: u64,
}

#[cfg(unix)]
impl Drop for SocketFile {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        // A replacement daemon may already have reclaimed the path.
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|meta| meta.ino() == self.inode)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn unix_socket_paths(socket: String) -> io::Result<(std::path::PathBuf, String)> {
    if let Some(rest) = socket.strip_prefix("~/") {
        let path = std::env::home_dir()
            .ok_or_else(|| io::Error::other("cannot resolve home directory"))?
            .join(rest.trim_start_matches('/'));
        return Ok((path, socket));
    }

    // Keep the bind and cleanup path short enough for sockaddr_un even in a deep cwd.
    let published = std::path::absolute(&socket)?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("socket path is not UTF-8"))?;
    Ok((socket.into(), published))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    use paseo_core::pid_lock::PidLockSystem;
    paseo_core::pid_lock::NativePidLockSystem.current_uid() as u32
}

/// `$XDG_RUNTIME_DIR/paseo` or `$TMPDIR/paseo-<uid>`, and `/tmp` where that is too long for a
/// socket.
#[cfg(unix)]
fn owner_socket_path(home: &Path) -> io::Result<PathBuf> {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    owner_socket_path_in(home, runtime.trim(), &std::env::temp_dir(), current_uid())
}

#[cfg(unix)]
fn owner_socket_path_in(home: &Path, runtime: &str, temp: &Path, uid: u32) -> io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;

    // `sun_path` of macOS without the NUL.
    const LONGEST: usize = 103;
    let own = format!("paseo-{uid}");
    let directory = if runtime.starts_with('/') {
        Path::new(runtime).join("paseo")
    } else {
        temp.join(&own)
    };
    let hash = Sha256::digest(std::path::absolute(home)?.as_os_str().as_bytes());
    let hash: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!("owner-{hash}.sock");
    let path = directory.join(&name);
    Ok(if path.as_os_str().len() <= LONGEST {
        path
    } else {
        Path::new("/tmp").join(own).join(name)
    })
}

/// Whether the daemon was told to listen just where its owner connects.
#[cfg(unix)]
pub(super) fn is_owner_target(home: &Path, target: &Target) -> bool {
    let Target::Unix(path) = target else {
        return false;
    };
    match (owner_socket_path(home), unix_socket_paths(path.clone())) {
        (Ok(owner), Ok((path, _))) => std::path::absolute(path).is_ok_and(|path| path == owner),
        _ => false,
    }
}

#[cfg(windows)]
pub(super) fn is_owner_target(_home: &Path, _target: &Target) -> bool {
    false
}

#[cfg(unix)]
fn ensure_owner_directory(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let owned = || {
        let info = directory.symlink_metadata()?;
        if !info.is_dir() || info.uid() != current_uid() {
            return Err(io::Error::other("Unsafe local IPC directory"));
        }
        Ok(info.mode() & 0o777 == 0o700)
    };
    if !owned()? {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        if !owned()? {
            return Err(io::Error::other("Cannot secure local IPC directory"));
        }
    }
    Ok(())
}

/// Removes a socket nobody listens on any more. Anything else stays.
#[cfg(unix)]
fn remove_stale_socket(path: &Path) -> io::Result<()> {
    use std::os::unix::{fs::FileTypeExt, fs::MetadataExt, net::UnixStream};

    let existing = match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        existing => existing?,
    };
    if !existing.file_type().is_socket() {
        return Err(io::Error::other("Refusing to replace non-socket endpoint"));
    }
    match UnixStream::connect(path) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "Unix socket is in use",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
        Err(error) => return Err(error),
    }
    let stale = path.symlink_metadata()?;
    if (stale.ino(), stale.dev()) != (existing.ino(), existing.dev()) {
        return Err(io::Error::other("Unix socket changed during startup"));
    }
    std::fs::remove_file(path)
}

impl Listener {
    pub(super) async fn bind(target: Target) -> io::Result<Self> {
        match target {
            Target::Tcp(host, port) => {
                let listener = TcpListener::bind((host.as_str(), port)).await?;
                let addr = listener.local_addr()?;
                Ok(Self::Tcp(listener, addr))
            }
            #[cfg(unix)]
            Target::Unix(socket) => {
                use std::os::unix::fs::MetadataExt;
                let (path, published) = unix_socket_paths(socket)?;
                if let Err(error) = std::fs::remove_file(&path)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    return Err(error);
                }
                let listener = tokio::net::UnixListener::bind(&path)?;
                let inode = path.symlink_metadata()?.ino();
                Ok(Self::Unix(listener, published, SocketFile { path, inode }))
            }
            #[cfg(windows)]
            Target::Pipe(path) => {
                let mut options = ServerOptions::new();
                // Another daemon may listen there.
                let server = options.first_pipe_instance(true).create(&path)?;
                Ok(Self::Pipe(server.into(), path))
            }
        }
    }

    /// Where only the programs of this user can connect (upstream `startOwnerListener`).
    #[cfg(unix)]
    pub(super) fn bind_owner(home: &Path) -> io::Result<Self> {
        use std::os::unix::{fs::MetadataExt, fs::PermissionsExt, net};

        let path = owner_socket_path(home)?;
        ensure_owner_directory(path.parent().expect("the socket is in a directory"))?;
        remove_stale_socket(&path)?;
        let listener = net::UnixListener::bind(&path)?;
        let inode = path.symlink_metadata()?.ino();
        let guard = SocketFile {
            path: path.clone(),
            inode,
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let info = path.symlink_metadata()?;
        if info.ino() != inode || info.uid() != current_uid() || info.mode() & 0o777 != 0o600 {
            return Err(io::Error::other("Cannot secure local IPC socket"));
        }
        // Whoever connected before the socket was private is turned away.
        listener.set_nonblocking(true)?;
        while listener.accept().is_ok() {}
        let published = path
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other("socket path is not UTF-8"))?;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        Ok(Self::Unix(listener, published, guard))
    }

    /// The default security of a pipe lets only this user, administrators and the system
    /// connect. Its name tells nothing, so that nobody can take it first.
    #[cfg(windows)]
    pub(super) fn bind_owner(_home: &Path) -> io::Result<Self> {
        let name: String = paseo_core::auth::random_bytes::<16>()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = format!(r"\\.\pipe\paseo-owner-{name}");
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&path)?;
        Ok(Self::Pipe(server.into(), path))
    }

    pub(super) fn address(&self) -> (String, Option<SocketAddr>) {
        match self {
            Self::Tcp(_, address) => (address.to_string(), Some(*address)),
            #[cfg(unix)]
            Self::Unix(_, published, _guard) => (published.clone(), None),
            #[cfg(windows)]
            Self::Pipe(_, path) => (path.clone(), None),
        }
    }

    pub(crate) async fn accept(&self) -> io::Result<Incoming> {
        match self {
            Self::Tcp(listener, _) => {
                let (stream, _) = listener.accept().await?;
                let _ = stream.set_nodelay(true);
                Ok(Incoming::Tcp(stream))
            }
            #[cfg(unix)]
            Self::Unix(listener, ..) => Ok(Incoming::Unix(listener.accept().await?.0)),
            #[cfg(windows)]
            Self::Pipe(server, path) => {
                let mut server = server.lock().await;
                if let Err(error) = server.connect().await {
                    // The client has left already. The next one can come.
                    let _ = server.disconnect();
                    return Err(error);
                }
                let next = ServerOptions::new().create(path)?;
                Ok(Incoming::Pipe(std::mem::replace(&mut *server, next)))
            }
        }
    }
}

pub(crate) enum Incoming {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Pipe(NamedPipeServer),
}

/// Whom a connection comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Anyone,
    /// It came in where only the owner of the daemon can connect. Nothing a client says makes
    /// it one of these.
    Owner,
}

pub(super) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

impl Incoming {
    pub(super) async fn websocket(
        self,
        services: &crate::services::DaemonServices,
        origin: Origin,
    ) -> Option<Box<dyn Stream>> {
        let routes = match origin {
            Origin::Anyone => file_download::Routes::All,
            Origin::Owner => file_download::Routes::Owner,
        };
        match self {
            Self::Tcp(stream) => {
                let peer = stream.peer_addr().ok()?.ip();
                Some(Box::new(
                    file_download::route(stream.into_split(), services, Some(peer), routes)
                        .await
                        .ok()??,
                ))
            }
            #[cfg(unix)]
            Self::Unix(stream) => Some(Box::new(
                file_download::route(stream.into_split(), services, None, routes)
                    .await
                    .ok()??,
            )),
            #[cfg(windows)]
            Self::Pipe(stream) => Some(Box::new(
                file_download::route(tokio::io::split(stream), services, None, routes)
                    .await
                    .ok()??,
            )),
        }
    }
}

/// Upstream `createLoopbackAgentEndpoint`: where agents on this machine call and report to a
/// daemon whose main listener they cannot reach over loopback.
pub(super) async fn serve_agent_endpoint(
    listener: TcpListener,
    services: std::sync::Arc<crate::services::DaemonServices>,
) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            continue;
        };
        while connections.try_join_next().is_some() {}
        let services = std::sync::Arc::clone(&services);
        connections.spawn(async move {
            let routes = file_download::Routes::Agents;
            let _ =
                file_download::route(stream.into_split(), &services, Some(peer.ip()), routes).await;
        });
    }
}

#[cfg(all(test, unix))]
#[test]
fn relative_unix_target_binds_as_given_and_publishes_absolute_path() {
    let (Target::Unix(socket), _) = parse("unix://p.sock").unwrap() else {
        panic!("expected Unix target");
    };
    let (path, published) = unix_socket_paths(socket).unwrap();
    assert_eq!(path, std::path::Path::new("p.sock"));
    assert_eq!(
        std::path::Path::new(&published),
        std::env::current_dir().unwrap().join("p.sock")
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn owner_socket_is_named_after_the_home_and_fits_an_address() {
        let path = |home: &str, runtime: &str, temp: &str| {
            owner_socket_path_in(Path::new(home), runtime, Path::new(temp), 7).unwrap()
        };
        let own = path("/home/a", "", "/var/t");
        assert_eq!(own.parent(), Some(Path::new("/var/t/paseo-7")));
        let name = own.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("owner-") && name.ends_with(".sock"));
        assert_eq!(name.len(), "owner-0123456789abcdef.sock".len());
        assert_ne!(own, path("/home/b", "", "/var/t"));
        let runtime = path("/home/a", "/run/user/7", "/var/t");
        assert_eq!(runtime, Path::new("/run/user/7/paseo").join(name));
        assert_eq!(path("/home/a", "relative", "/var/t"), own);
        let long = path("/home/a", "", &format!("/{}", "t".repeat(90)));
        assert_eq!(long, Path::new("/tmp/paseo-7").join(name));
    }
}
