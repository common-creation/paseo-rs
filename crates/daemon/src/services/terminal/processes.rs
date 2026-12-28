//! The programs that run below terminals. One that ignores the hangup, such as a server started
//! with `nohup`, outlives its shell, so whoever ends the terminals for good has to end it too
//! (upstream `terminal-worker-processes.ts` and `terminal-worker-reaper.ts`).

use std::collections::{HashSet, VecDeque};
use std::io;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use paseo_core::process::{process_exists, signal_process};

use serde::{Deserialize, Serialize};

use super::host::UnconfirmedTerminal;

/// How long a program may take to end when asked.
const GRACE: Duration = Duration::from_secs(2);
/// How long a program that was killed may take to go away.
pub(super) const CONFIRM: Duration = Duration::from_secs(3);
/// The width of a date such as `Thu Dec 24 01:02:03 2026`.
const DATE: usize = 24;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Program {
    pid: u32,
    parent: u32,
    /// The session, which only Linux tells.
    session: Option<u32>,
    /// Tells a program from a later one with the same pid.
    started: String,
}

fn parse(line: &str) -> Option<Program> {
    let mut rest = line;
    let mut word = || {
        let (word, tail) = rest.trim_start().split_once(' ')?;
        rest = tail;
        Some(word)
    };
    let pid = word()?.parse().ok()?;
    let parent = word()?.parse().ok()?;
    let session = match cfg!(target_os = "linux") {
        true => Some(word()?.parse().ok()?),
        false => None,
    };
    let state = word()?;
    let started = rest.trim();
    // One that ended is only waiting for its parent.
    (!state.starts_with('Z')).then(|| Program {
        pid,
        parent,
        session,
        started: started.get(..DATE).unwrap_or(started).to_owned(),
    })
}

fn table() -> io::Result<Vec<Program>> {
    let mut command = Command::new("ps");
    command.args(["-A", "-ww", "-o", "pid=", "-o", "ppid="]);
    if cfg!(target_os = "linux") {
        command.args(["-o", "sid="]);
    }
    let output = command
        .args(["-o", "stat=", "-o", "lstart="])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    let programs: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse)
        .collect();
    match programs.is_empty() {
        true => Err(io::Error::other("ps listed no processes")),
        false => Ok(programs),
    }
}

/// The command line of a process, or `None` once it ended.
pub(super) fn command_line(pid: u32) -> io::Result<Option<String>> {
    let output = Command::new("ps")
        .args(["-ww", "-o", "stat=", "-o", "args=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    if text.is_empty() {
        return match process_exists(pid) {
            true => Err(io::Error::other("ps did not list the process")),
            false => Ok(None),
        };
    }
    let (state, command) = text.split_once(' ').unwrap_or((text, ""));
    Ok((!state.starts_with('Z')).then(|| command.trim_start().to_owned()))
}

/// The programs that `roots` started, directly or not, and on Linux also the members of their
/// sessions. This process is none of them, even when it runs in such a terminal.
fn below(table: &[Program], roots: &[u32]) -> Vec<Program> {
    let own = std::process::id();
    let mut seen: HashSet<u32> = roots.iter().copied().chain([own]).collect();
    let mut queue: VecDeque<u32> = roots.iter().copied().collect();
    let mut found = Vec::new();
    while let Some(parent) = queue.pop_front() {
        for program in table {
            if (program.parent == parent || program.session == Some(parent))
                && seen.insert(program.pid)
            {
                queue.push_back(program.pid);
                found.push(program.clone());
            }
        }
    }
    found
}

/// The programs of terminals that are about to end. They have to be found before, since a program
/// loses its parent with its shell.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Programs(Vec<Program>);

impl Programs {
    /// `roots` and everything below them.
    pub(super) fn of(roots: &[u32]) -> Self {
        Self::find(|table| {
            let named = table.iter().filter(|program| roots.contains(&program.pid));
            named.cloned().chain(below(table, roots)).collect()
        })
    }

    /// Everything below the process that holds a terminal.
    pub(super) fn below(host: u32) -> Self {
        Self::find(|table| below(table, &[host]))
    }

    /// As [`Self::below`], for a caller that must not end the host without knowing them.
    pub(super) fn try_below(host: u32) -> io::Result<Self> {
        Ok(Self(below(&table()?, &[host])))
    }

    fn find(select: impl Fn(&[Program]) -> Vec<Program>) -> Self {
        match table() {
            Ok(table) => Self(select(&table)),
            Err(error) => {
                tracing::warn!(%error, "Cannot list the programs of the terminals");
                Self(Vec::new())
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn extend(&mut self, other: Self) {
        for program in other.0 {
            if !self.0.contains(&program) {
                self.0.push(program);
            }
        }
    }

    /// Those that still run, or may.
    pub(super) fn running(mut self) -> Self {
        self.keep_running();
        self
    }

    /// Those that still run, and what they started since. Fails with the programs unchanged when
    /// nothing tells what they started: ending them would hide it.
    pub(super) fn with_descendants(mut self) -> Result<Self, Self> {
        // The same listing has to tell both: a pid may mean another program in the next one.
        let mut listed = Vec::new();
        let verified = self.keep_listed(|| {
            listed = table()?;
            Ok(listed.clone())
        });
        if !verified {
            return Err(self);
        }
        let pids: Vec<u32> = self.0.iter().map(|program| program.pid).collect();
        self.extend(Self(below(&listed, &pids)));
        Ok(self)
    }

    /// Ends what the terminals left running, and returns what may still run.
    pub(super) fn finish(mut self) -> Self {
        for (force, wait) in [(false, GRACE), (true, CONFIRM)] {
            if !self.keep_running() {
                return self;
            }
            for program in &self.0 {
                let _ = signal_process(program.pid, force);
            }
            let deadline = Instant::now() + wait;
            while !self.0.is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
                self.0.retain(|program| process_exists(program.pid));
            }
        }
        self.running()
    }

    pub(super) fn unconfirmed(&self) -> impl Iterator<Item = UnconfirmedTerminal> {
        self.0.iter().map(|program| UnconfirmedTerminal {
            role: "terminal program",
            ..UnconfirmedTerminal::new(program.pid, "its end could not be confirmed".to_owned())
        })
    }

    /// Without the table nothing tells whether a pid still means the same program. All are kept
    /// then, and none may be signaled.
    fn keep_running(&mut self) -> bool {
        self.keep_listed(table)
    }

    fn keep_listed(&mut self, table: impl FnOnce() -> io::Result<Vec<Program>>) -> bool {
        self.0.retain(|program| process_exists(program.pid));
        if self.0.is_empty() {
            return true;
        }
        match table() {
            Ok(table) => {
                self.0.retain(|program| {
                    table
                        .iter()
                        .any(|now| now.pid == program.pid && now.started == program.started)
                });
                true
            }
            Err(error) => {
                tracing::warn!(%error, "Cannot tell whether the programs of a terminal ended");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(pid: u32, parent: u32, session: Option<u32>) -> Program {
        Program {
            pid,
            parent,
            session,
            started: String::new(),
        }
    }

    #[test]
    fn finds_what_runs_below_a_shell() {
        let table = [
            program(12, 11, None),
            program(10, 1, None),
            program(11, 10, None),
            program(13, 1, Some(10)),
            program(14, 13, None),
            program(20, 1, None),
            program(std::process::id(), 11, None),
        ];
        let pids = |roots: &[u32]| -> Vec<u32> {
            let mut pids: Vec<_> = below(&table, roots).iter().map(|own| own.pid).collect();
            pids.sort_unstable();
            pids
        };
        assert_eq!(pids(&[10]), [11, 12, 13, 14]);
        assert_eq!(pids(&[20, 11]), [12]);
    }

    #[test]
    fn programs_are_kept_while_nothing_tells_them_apart() {
        let own = program(std::process::id(), 1, None);
        let mut programs = Programs(vec![own.clone()]);
        assert!(!programs.keep_listed(|| Err(io::Error::other("no ps"))));
        assert_eq!(programs.0.len(), 1);
        assert!(programs.keep_listed(|| Ok(vec![own.clone()])));
        assert_eq!(programs.0.len(), 1);
        let later = Program {
            started: "later".into(),
            ..own
        };
        assert!(programs.keep_listed(|| Ok(vec![later])));
        assert!(programs.is_empty());
    }

    #[test]
    fn lists_this_process() {
        let table = table().unwrap();
        let own = table.iter().find(|own| own.pid == std::process::id());
        let own = own.expect("ps lists every process");
        assert_eq!(own.parent, std::os::unix::process::parent_id());
        assert_eq!(own.started.len(), DATE, "{own:?}");
    }
}
