//! Process operations for daemon owners.
use std::io;

/// Send SIGTERM or, with force, SIGKILL. A missing process returns Ok(false).
pub fn signal_process(pid: u32, force: bool) -> io::Result<bool> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
    }
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process};
        let pid = Pid::from_raw(pid as i32).expect("positive pid");
        match kill_process(pid, if force { Signal::KILL } else { Signal::TERM }) {
            Ok(()) => Ok(true),
            Err(rustix::io::Errno::SRCH) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = force;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Send SIGTERM or, with force, SIGKILL to a process group. A missing group returns Ok(false).
pub fn signal_process_group(pgid: u32, force: bool) -> io::Result<bool> {
    if pgid == 0 || pgid > i32::MAX as u32 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pgid"));
    }
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let pgid = Pid::from_raw(pgid as i32).expect("positive pgid");
        match kill_process_group(pgid, if force { Signal::KILL } else { Signal::TERM }) {
            Ok(()) => Ok(true),
            Err(rustix::io::Errno::SRCH) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = force;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Leaves the session of the process that started this one, and with it its terminal and group.
#[cfg(unix)]
pub fn start_session() -> io::Result<()> {
    rustix::process::setsid()?;
    Ok(())
}

/// Sends what this process and the ones it starts write to standard error to `file`.
pub fn redirect_stderr(file: std::fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        Ok(rustix::stdio::dup2_stderr(file)?)
    }
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use std::os::windows::io::IntoRawHandle;
        const STD_ERROR_HANDLE: u32 = -12_i32 as u32;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
        }
        // SAFETY: the call takes over a valid handle, which nothing closes afterwards.
        if unsafe { SetStdHandle(STD_ERROR_HANDLE, file.into_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// How wide the terminal on standard output is, when that is one.
pub fn terminal_columns() -> Option<u16> {
    #[cfg(unix)]
    {
        let size = rustix::termios::tcgetwinsize(io::stdout()).ok()?;
        (size.ws_col > 0).then_some(size.ws_col)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Windows only answers these through calls that Rust counts as unsafe.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 0x102;
    /// From 1601, where Windows starts to count, to 1970.
    const UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetProcessId(process: *mut c_void) -> u32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn GetProcessTimes(
            process: *mut c_void,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        safe fn GetTickCount64() -> u64;
    }

    fn open(pid: u32) -> io::Result<OwnedHandle> {
        // SAFETY: the call takes no pointers.
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just opened, and nothing else owns it.
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        // Windows ignores the lowest two bits of the pid it is asked for.
        // SAFETY: the handle is open.
        if unsafe { GetProcessId(process.as_raw_handle()) } != pid {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(process)
    }

    /// A process that ended can still be opened while anyone holds a handle to it.
    pub(crate) fn is_running(pid: u32) -> bool {
        match open(pid) {
            // SAFETY: the handle is open.
            Ok(process) => unsafe {
                WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT
            },
            Err(error) => error.kind() == io::ErrorKind::PermissionDenied,
        }
    }

    pub(crate) fn started_unix_ms(pid: u32) -> Option<i64> {
        let process = open(pid).ok()?;
        let [mut created, mut exited, mut kernel, mut user] =
            std::array::from_fn(|_| FileTime::default());
        // SAFETY: the handle is open, and the pointers are to writable values of that layout.
        let read = unsafe {
            GetProcessTimes(
                process.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        let ticks = (u64::from(created.high) << 32) | u64::from(created.low);
        (read != 0).then(|| (ticks / 10_000) as i64 - UNIX_EPOCH_MS)
    }

    pub(crate) fn uptime_ms() -> u64 {
        GetTickCount64()
    }
}

/// Permission denied still indicates a live process.
pub fn process_exists(pid: u32) -> bool {
    use crate::{NativePidLockSystem, PidLockSystem};
    NativePidLockSystem.pid_running(pid.into())
}

#[cfg(all(test, unix))]
#[test]
fn daemon_ops_signals() {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(
        signal_process(0, false).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(!process_exists(0));
    for force in [false, true] {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        assert!(process_exists(pid));
        assert!(signal_process(pid, force).unwrap());
        assert_eq!(
            child.wait().unwrap().signal(),
            Some(if force { 9 } else { 15 })
        );
        assert!(!process_exists(pid));
        assert!(!signal_process(pid, force).unwrap());
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_tells_running_processes_from_ended_ones() {
    let own = std::process::id();
    assert!(process_exists(own));
    assert!(!process_exists(own + 1));
    assert!(!process_exists(0));
    let mut child = std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(process_exists(pid));
    let started = windows::started_unix_ms(pid).unwrap();
    assert!(started >= windows::started_unix_ms(own).unwrap());
    child.kill().unwrap();
    child.wait().unwrap();
    // `child` still holds a handle to it.
    assert!(!process_exists(pid));
    assert!(windows::uptime_ms() > 0);
}
