//! The log of the app itself, for what went wrong before or while it closed. Like upstream's it
//! starts over at 1 MiB and keeps one old file.
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 1024 * 1024;
const TAIL_LINES: usize = 100;
const TAIL_BYTES: u64 = 256 * 1024;

static LOG: Mutex<Option<Log>> = Mutex::new(None);

struct Log {
    path: PathBuf,
    file: File,
    /// Whether everything written to standard error goes to the file too.
    redirects: bool,
}

impl Log {
    fn open(path: PathBuf, redirects: bool) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(&path).is_ok_and(|meta| meta.len() >= MAX_BYTES) {
            fs::rename(&path, path.with_extension("old.log"))?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        if redirects {
            paseo_core::process::redirect_stderr(file.try_clone()?)?;
        }
        Ok(Self {
            path,
            file,
            redirects,
        })
    }

    fn write(&mut self, message: &str) -> io::Result<()> {
        if self.file.metadata()?.len() >= MAX_BYTES {
            *self = Self::open(self.path.clone(), self.redirects)?;
        }
        let now = crate::pull_request::now_millis();
        let time = paseo_core::pid_lock::format_unix_ms_iso8601(now);
        self.file
            .write_all(format!("[{time}] {message}\n").as_bytes())
    }
}

pub(crate) fn path(home: &Path) -> PathBuf {
    home.join("desktop/app.log")
}

/// Starts the log of this process. An app that was not started from a terminal, and is no
/// development build, has nobody who reads its standard error, so that goes to the file.
pub(crate) fn start(home: &Path) {
    let redirects = !cfg!(debug_assertions) && !io::stderr().is_terminal();
    match Log::open(path(home), redirects) {
        Ok(log) => *LOG.lock().expect("app log") = Some(log),
        Err(error) => {
            eprintln!("paseo-desktop: cannot write the log of the app: {error}");
            return;
        }
    }
    note(&format!(
        "Paseo.rs v{} started on {}/{}, PID {}, home {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id(),
        home.display()
    ));
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        note(&format!("{info}"));
        report(info);
    }));
}

/// Adds a line to the log. Without a log, as in tests, it does nothing.
pub(crate) fn note(message: &str) {
    // The panic hook can run while this thread holds the lock.
    if let Ok(mut log) = LOG.try_lock()
        && let Some(log) = log.as_mut()
    {
        let _ = log.write(message);
    }
}

/// The last lines of the log at `path`.
pub(crate) fn tail(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<_> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_starts_over_when_it_is_full_and_keeps_the_old_one() {
        let home = tempfile::tempdir().unwrap();
        let path = path(home.path());
        let mut log = Log::open(path.clone(), false).unwrap();
        log.write("first").unwrap();
        assert!(tail(&path).unwrap().ends_with("Z] first"));

        fs::write(&path, "x\n".repeat(MAX_BYTES as usize / 2)).unwrap();
        log.write("second").unwrap();
        let now = tail(&path).unwrap();
        assert!(now.ends_with("Z] second"), "{now}");
        assert_eq!(now.lines().count(), 1);
        let old = home.path().join("desktop/app.old.log");
        assert_eq!(fs::metadata(old).unwrap().len(), MAX_BYTES);
    }

    #[test]
    fn the_tail_has_the_last_lines() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("long.log");
        let lines: Vec<_> = (0..300).map(|line| line.to_string()).collect();
        fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(tail(&path).unwrap(), lines[200..].join("\n"));
        assert!(tail(&home.path().join("none.log")).is_err());
    }
}
