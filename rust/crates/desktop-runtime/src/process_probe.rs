//! Shared OS-native process identity probes used by both `uninstall` and `takeover`.
//!
//! Matches Go `gopsutil` values on every platform:
//! - macOS: `proc_pidpath` + `proc_pidinfo(PROC_PIDTBSDINFO)` (locale- and TZ-independent Unix ms)
//! - Linux: `/proc/<pid>/exe` (handling `" (deleted)"`) + `/proc/<pid>/stat` starttime + `/proc/stat` btime
//! - Windows: `CreateToolhelp32Snapshot` basename hints + `QueryFullProcessImageNameW` + `GetProcessTimes`

/// Observed role of a live process sharing the Desktop executable path, derived
/// from its OS command line (`argv`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedProcessRole {
    /// Headless background helper (`--daemon` / `-daemon`).
    Daemon,
    /// Interactive GUI window (no `--daemon` and no non-window CLI sub-role flag).
    Window,
    /// Non-window, non-daemon CLI sub-role on the same binary (e.g. `--macvm`,
    /// `--vm-guard`, `--vm-setup`, `--vm-remove`, `--vm-inspect`,
    /// `--vm-earner-password`, `--uninstall-cleanup`).
    Other,
    /// Command line could not be read or parsed; fail closed (never signal, refuse takeover).
    Unknown,
}

/// Classify a Desktop process's role from its full `argv` (`args[0]` is argv[0],
/// flags start at `args[1..]`), matching Go Desktop 2.x `main.go:48-107` and Rust Desktop CLI.
pub fn classify_process_argv<S: AsRef<str>>(args: &[S]) -> ObservedProcessRole {
    if args.is_empty() {
        return ObservedProcessRole::Unknown;
    }
    let tail = &args[1..];
    if tail.first().is_some_and(|a| a.as_ref() == "--macvm") {
        return ObservedProcessRole::Other;
    }
    let mut is_daemon = false;
    let mut is_other = false;
    let mut idx = 0;
    while idx < tail.len() {
        let arg = tail[idx].as_ref();
        idx += 1;
        if arg == "--" {
            break;
        }
        let Some(rest) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        let (name, val) = match rest.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (rest, None),
        };
        match name {
            "daemon" => match val {
                None => is_daemon = true,
                Some(v) => match v.to_ascii_lowercase().as_str() {
                    "1" | "t" | "true" => is_daemon = true,
                    "0" | "f" | "false" => is_daemon = false,
                    _ => return ObservedProcessRole::Unknown,
                },
            },
            "macvm" | "vm-inspect" | "vm-guard" | "vm-setup" | "vm-remove"
            | "uninstall-cleanup" => {
                is_other = true;
            }
            other
                if other.strip_prefix("vm-earner-").is_some_and(|s| {
                    s.starts_with("pass") && s.ends_with("word") && s.len() == 8
                }) =>
            {
                is_other = true;
            }
            // Value-taking flags whose separate argument must not be inspected as a flag.
            "data-dir" | "once" if val.is_none() && idx < tail.len() => {
                idx += 1;
            }
            _ => {}
        }
    }
    if is_other {
        ObservedProcessRole::Other
    } else if is_daemon {
        ObservedProcessRole::Daemon
    } else {
        ObservedProcessRole::Window
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveProcessIdentity {
    pub exe_path: String,
    pub create_time_ms: i64,
    /// True on Linux when `/proc/<pid>/exe` ended with `" (deleted)"` (replaced binary).
    pub deleted_exe: bool,
    /// Observed role from the process's OS command line (`argv`).
    pub role: ObservedProcessRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveProcessProbe {
    Alive(LiveProcessIdentity),
    NotFound,
    Unreadable {
        exe_hint: Option<String>,
        /// Process start time (Unix ms) if readable from an unprivileged source
        /// (e.g. macOS `sysctl KERN_PROC_PID` or Linux `/proc/<pid>/stat`) even when
        /// the executable path could not be read (Addendum #4).
        create_time_ms: Option<i64>,
        reason: String,
    },
}

/// Strip a trailing Linux `" (deleted)"` suffix from a `/proc/<pid>/exe` target.
/// Returns `(stripped_path, was_deleted)`.
pub fn strip_linux_deleted_suffix(raw: &str) -> (&str, bool) {
    if let Some(stripped) = raw.strip_suffix(" (deleted)") {
        (stripped, true)
    } else {
        (raw, false)
    }
}

/// Probe a live PID using the OS-native kernel APIs (never `ps -o comm=` or `lstart`).
pub fn probe_pid(pid: i32) -> LiveProcessProbe {
    if pid <= 0 {
        return LiveProcessProbe::NotFound;
    }
    #[cfg(target_os = "macos")]
    {
        macos_probe_pid(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux_probe_pid(pid)
    }
    #[cfg(target_os = "windows")]
    {
        windows_probe_pid(pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: "unsupported OS for live process identity probe".to_owned(),
        }
    }
}

/// Probe a PID, attaching an optional exe basename hint (e.g. Windows ToolHelp `szExeFile`)
/// if the process is unreadable.
pub fn probe_pid_with_hint(pid: i32, hint: Option<String>) -> LiveProcessProbe {
    match probe_pid(pid) {
        LiveProcessProbe::Unreadable {
            exe_hint,
            create_time_ms,
            reason,
        } => LiveProcessProbe::Unreadable {
            exe_hint: exe_hint.or(hint),
            create_time_ms,
            reason,
        },
        other => other,
    }
}

/// Read the current process's real start time in Unix milliseconds.
/// Fails closed (`Err`) if our own identity cannot be read — NEVER returns `0`.
pub fn current_start_time_ms() -> Result<i64, String> {
    let pid = std::process::id() as i32;
    match probe_pid(pid) {
        LiveProcessProbe::Alive(id) if id.create_time_ms > 0 => Ok(id.create_time_ms),
        LiveProcessProbe::Alive(id) => Err(format!(
            "current process (pid={pid}) reported non-positive start time {}",
            id.create_time_ms
        )),
        LiveProcessProbe::NotFound => Err(format!(
            "current process (pid={pid}) unexpectedly not found during self-probe"
        )),
        LiveProcessProbe::Unreadable { reason, .. } => Err(format!(
            "cannot read current process (pid={pid}) identity: {reason}"
        )),
    }
}

/// Current process's parent PID on Unix (if available).
pub fn current_parent_pid() -> Option<u32> {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        let ppid = unsafe { libc::getppid() };
        (ppid > 0).then_some(ppid as u32)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Tri-state liveness result for a PID so denied/failed OS queries are never
/// misclassified as an exited process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidLiveness {
    Alive,
    NotFound,
    Unknown(String),
}

/// Classify a Windows `OpenProcess` / `GetExitCodeProcess` result without
/// misclassifying `ERROR_ACCESS_DENIED` or query errors as `NotFound`.
pub fn classify_windows_liveness(
    open_err: Option<u32>,
    exit_code_result: Option<Result<u32, u32>>,
) -> PidLiveness {
    const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;
    const WIN32_STILL_ACTIVE: u32 = 259;

    if let Some(err) = open_err {
        return if err == WIN32_ERROR_INVALID_PARAMETER {
            PidLiveness::NotFound
        } else {
            PidLiveness::Unknown(format!("OpenProcess failed with Win32 error {err}"))
        };
    }
    match exit_code_result {
        Some(Ok(WIN32_STILL_ACTIVE)) => PidLiveness::Alive,
        Some(Ok(_)) => PidLiveness::NotFound,
        Some(Err(err)) => {
            PidLiveness::Unknown(format!("GetExitCodeProcess failed with Win32 error {err}"))
        }
        None => {
            PidLiveness::Unknown("Windows process liveness query returned no result".to_owned())
        }
    }
}

/// Check if a PID is alive, confirmed absent, or indeterminate on the current OS.
pub fn check_pid_liveness(pid: i32) -> PidLiveness {
    if pid <= 0 {
        return PidLiveness::NotFound;
    }
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return PidLiveness::Alive;
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ESRCH) => PidLiveness::NotFound,
            Some(libc::EPERM) => PidLiveness::Alive,
            _ => PidLiveness::Unknown(format!("kill(pid={pid}, 0) failed: {err}")),
        }
    }
    #[cfg(windows)]
    {
        windows_process_liveness(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        PidLiveness::Unknown("unsupported OS for liveness check".to_owned())
    }
}

/// Check if a PID is alive on the current OS.
pub fn is_pid_alive(pid: i32) -> bool {
    matches!(check_pid_liveness(pid), PidLiveness::Alive)
}

/// Stop a verified native process instance, binding the stop request to the
/// verified instance wherever the platform supports it:
/// - Windows: opens one handle with `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE`,
///   verifies image path & creation time on that handle, and calls `TerminateProcess` on it.
/// - Linux: opens `pidfd_open`, verifies `/proc/<pid>` while holding the pidfd, signals via
///   `pidfd_send_signal` (falling back to re-verified `kill` on `ENOSYS`), then waits for exit.
/// - macOS: re-verifies identity immediately before `kill(SIGTERM)`, then waits for exit.
pub fn stop_verified_pid(
    pid: i32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    timeout: std::time::Duration,
) -> Result<(), String> {
    if pid <= 0 {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        linux_stop_verified_pid(pid, expected_exe, expected_create_time_ms, timeout)
    }
    #[cfg(target_os = "macos")]
    {
        macos_stop_verified_pid(pid, expected_exe, expected_create_time_ms, timeout)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = timeout;
        windows_stop_verified_pid(pid as u32, expected_exe, expected_create_time_ms)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (expected_exe, expected_create_time_ms, timeout);
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_verified_pid_exit(
    pid: i32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    timeout: std::time::Duration,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match probe_pid(pid) {
            LiveProcessProbe::NotFound => return Ok(()),
            LiveProcessProbe::Alive(id)
                if id.exe_path != expected_exe || id.create_time_ms != expected_create_time_ms =>
            {
                return Ok(());
            }
            LiveProcessProbe::Unreadable {
                create_time_ms: Some(ct),
                ..
            } if expected_create_time_ms != 0 && ct != expected_create_time_ms => {
                return Ok(());
            }
            _ => {}
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(format!(
                "native process pid={pid} did not exit within {}ms after SIGTERM",
                timeout.as_millis()
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(std::time::Duration::from_millis(25).min(remaining));
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_stop_verified_pid(
    pid: i32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    timeout: std::time::Duration,
) -> Result<(), String> {
    match probe_pid(pid) {
        LiveProcessProbe::NotFound => return Ok(()),
        LiveProcessProbe::Alive(id)
            if id.exe_path != expected_exe || id.create_time_ms != expected_create_time_ms =>
        {
            return Ok(());
        }
        LiveProcessProbe::Alive(_) => {}
        LiveProcessProbe::Unreadable { reason, .. } => {
            return Err(format!(
                "cannot re-verify pid {pid} before stopping: {reason}"
            ));
        }
    }
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        return Err(format!("failed to stop pid {pid}: {err}"));
    }
    wait_for_verified_pid_exit(pid, expected_exe, expected_create_time_ms, timeout)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_stop_verified_pid(
    pid: i32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    timeout: std::time::Duration,
) -> Result<(), String> {
    // Open a pidfd first so the kernel pins this process instance across verification and signalling.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) } as i32;
    let use_pidfd = if pidfd >= 0 {
        true
    } else {
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ESRCH) => return Ok(()),
            Some(libc::ENOSYS) => false,
            _ => {
                return Err(format!("pidfd_open(pid={pid}) failed: {err}"));
            }
        }
    };

    let verify_res = match probe_pid(pid) {
        LiveProcessProbe::NotFound => Ok(false),
        LiveProcessProbe::Alive(id)
            if id.exe_path != expected_exe || id.create_time_ms != expected_create_time_ms =>
        {
            Ok(false)
        }
        LiveProcessProbe::Alive(_) => Ok(true),
        LiveProcessProbe::Unreadable { reason, .. } => Err(format!(
            "cannot re-verify pid {pid} before stopping: {reason}"
        )),
    };

    let should_signal = match verify_res {
        Ok(b) => b,
        Err(e) => {
            if use_pidfd {
                unsafe { libc::close(pidfd) };
            }
            return Err(e);
        }
    };
    if !should_signal {
        if use_pidfd {
            unsafe { libc::close(pidfd) };
        }
        return Ok(());
    }

    let rc = if use_pidfd {
        let r = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd,
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        let err = if r != 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        unsafe { libc::close(pidfd) };
        if let Some(e) = err {
            if e.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(format!("pidfd_send_signal(pid={pid}) failed: {e}"));
        }
        0
    } else {
        unsafe { libc::kill(pid, libc::SIGTERM) }
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        return Err(format!("failed to stop pid {pid}: {err}"));
    }
    wait_for_verified_pid_exit(pid, expected_exe, expected_create_time_ms, timeout)
}

/// List visible candidate PIDs along with an optional exe basename hint (Windows ToolHelp).
pub fn list_candidate_pids() -> Result<Vec<(u32, Option<String>)>, String> {
    #[cfg(target_os = "linux")]
    {
        linux_list_user_pids()
    }
    #[cfg(target_os = "macos")]
    {
        macos_list_user_pids()
    }
    #[cfg(target_os = "windows")]
    {
        windows_list_pids_with_names()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(Vec::new())
    }
}

/// Instance-bound signal: verify `(expected_exe, expected_create_time_ms)` on the
/// live process before signalling.
/// - Windows: opens ONE handle with `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE`
///   and verifies image path + creation time on that handle before `TerminateProcess`
///   (never reopens a terminate-only handle).
/// - Linux: uses `pidfd_open` + `pidfd_send_signal` after verifying `/proc/<pid>`.
/// - macOS: re-verifies identity immediately before `kill(SIGTERM/SIGKILL)`.
pub fn signal_verified_pid(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    kill: bool,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let _ = kill;
        windows_stop_verified_pid(pid, expected_exe, expected_create_time_ms)
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        let signum = if kill { libc::SIGKILL } else { libc::SIGTERM };
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) } as i32;
        if pidfd >= 0 {
            let matches = match probe_pid(pid as i32) {
                LiveProcessProbe::Alive(id) => {
                    id.exe_path == expected_exe && id.create_time_ms == expected_create_time_ms
                }
                LiveProcessProbe::NotFound => false,
                LiveProcessProbe::Unreadable { reason, .. } => {
                    unsafe { libc::close(pidfd) };
                    return Err(format!("cannot verify pid={pid} before signal: {reason}"));
                }
            };
            if !matches {
                unsafe { libc::close(pidfd) };
                return Ok(());
            }
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    signum,
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                )
            };
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(pidfd) };
            if rc != 0 && err.raw_os_error() != Some(libc::ESRCH) {
                return Err(format!("pidfd_send_signal({pid}, {signum}) failed: {err}"));
            }
            return Ok(());
        }
        let open_err = std::io::Error::last_os_error();
        if open_err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        if open_err.raw_os_error() != Some(libc::ENOSYS) {
            return Err(format!("pidfd_open({pid}) failed: {open_err}"));
        }
        // Fallback when pidfd_open is unavailable (ENOSYS): re-verify then kill.
        match probe_pid(pid as i32) {
            LiveProcessProbe::Alive(id)
                if id.exe_path == expected_exe && id.create_time_ms == expected_create_time_ms =>
            {
                signal_pid(pid, kill)
            }
            LiveProcessProbe::NotFound | LiveProcessProbe::Alive(_) => Ok(()),
            LiveProcessProbe::Unreadable { reason, .. } => {
                Err(format!("cannot verify pid={pid} before signal: {reason}"))
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        match probe_pid(pid as i32) {
            LiveProcessProbe::Alive(id)
                if id.exe_path == expected_exe && id.create_time_ms == expected_create_time_ms =>
            {
                signal_pid(pid, kill)
            }
            LiveProcessProbe::NotFound | LiveProcessProbe::Alive(_) => Ok(()),
            LiveProcessProbe::Unreadable { reason, .. } => {
                Err(format!("cannot verify pid={pid} before signal: {reason}"))
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (expected_exe, expected_create_time_ms);
        signal_pid(pid, kill)
    }
}

/// Send SIGTERM/SIGKILL on Unix or `TerminateProcess` on Windows.
/// On Windows, `OpenProcess` failure returns `Err` for everything except `ERROR_INVALID_PARAMETER`
/// (process already gone).
pub fn signal_pid(pid: u32, kill: bool) -> Result<(), String> {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        let signum = if kill { libc::SIGKILL } else { libc::SIGTERM };
        let rc = unsafe { libc::kill(pid as i32, signum) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(format!("kill({pid}, {signum}) failed: {err}"));
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let _ = kill;
        windows_terminate_pid(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (pid, kill);
        Err("unsupported OS for signal_pid".to_owned())
    }
}

// ---------------------------------------------------------------------------
// macOS: proc_pidpath + proc_pidinfo (PROC_PIDTBSDINFO)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_list_user_pids() -> Result<Vec<(u32, Option<String>)>, String> {
    let uid = unsafe { libc::getuid() };
    let out = std::process::Command::new("ps")
        .args(["-u", &uid.to_string(), "-o", "pid="])
        .output()
        .map_err(|e| format!("failed to enumerate user processes: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ps -u failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let pids = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .map(|pid| (pid, None))
        .collect();
    Ok(pids)
}

/// Minimal ABI-matching layout for Darwin 64-bit `struct kinfo_proc` (`<sys/sysctl.h>`):
/// `sizeof(struct kinfo_proc) == 648`, `offsetof(kinfo_proc, kp_proc.p_un.__p_starttime) == 0`.
#[cfg(target_os = "macos")]
#[repr(C)]
struct DarwinKinfoProc {
    p_starttime: libc::timeval,
    _rest: [u8; 648 - std::mem::size_of::<libc::timeval>()],
}

/// Read macOS process start time via unprivileged `sysctl KERN_PROC_PID` (`p_starttime`),
/// matching gopsutil's `getKProc` (Addendum #4: works for root-owned PIDs like PID 1).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_sysctl_create_time_ms(pid: i32) -> Result<Option<i64>, String> {
    let mut mib: [libc::c_int; 4] = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut kp: DarwinKinfoProc = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<DarwinKinfoProc>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            (&mut kp as *mut DarwinKinfoProc).cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(format!("sysctl KERN_PROC_PID(pid={pid}) failed: {err}"));
    }
    if size < std::mem::size_of::<libc::timeval>() {
        return Ok(None);
    }
    let tv = kp.p_starttime;
    let create_time_ms = (tv.tv_sec as i64) * 1_000 + (tv.tv_usec as i64) / 1_000;
    Ok(Some(create_time_ms))
}

/// Read macOS process `argv` via `sysctl KERN_PROCARGS2` so takeover can tell
/// a `--daemon` helper from a GUI window on the same executable path.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_proc_argv(pid: i32) -> Option<Vec<String>> {
    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < std::mem::size_of::<libc::c_int>() {
        return None;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < std::mem::size_of::<libc::c_int>() {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?);
    if argc <= 0 {
        return None;
    }
    // Layout after argc: exec_path (NUL-terminated), 0+ NUL padding bytes,
    // then argc NUL-terminated argv strings.
    let mut pos = 4usize;
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }
    let mut args = Vec::with_capacity(argc as usize);
    for _ in 0..argc {
        if pos >= buf.len() {
            return None;
        }
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        args.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        if pos < buf.len() {
            pos += 1;
        }
    }
    Some(args)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_probe_pid(pid: i32) -> LiveProcessProbe {
    // Addendum #4: Read start time FIRST from unprivileged sysctl KERN_PROC_PID so
    // recycled root PIDs (e.g. pid 1) return their real create_time_ms even when
    // proc_pidpath/proc_pidinfo return EPERM.
    let create_time_ms = match macos_sysctl_create_time_ms(pid) {
        Ok(Some(ms)) => ms,
        Ok(None) => return LiveProcessProbe::NotFound,
        Err(reason) => {
            return LiveProcessProbe::Unreadable {
                exe_hint: None,
                create_time_ms: None,
                reason,
            };
        }
    };

    let mut path_buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let path_len = unsafe {
        libc::proc_pidpath(
            pid,
            path_buf.as_mut_ptr().cast::<libc::c_void>(),
            path_buf.len() as u32,
        )
    };
    if path_len <= 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return LiveProcessProbe::NotFound;
        }
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: Some(create_time_ms),
            reason: format!("proc_pidpath(pid={pid}) failed: {err}"),
        };
    }
    let exe_path = String::from_utf8_lossy(&path_buf[..path_len as usize]).into_owned();
    let role = macos_proc_argv(pid)
        .map(|args| classify_process_argv(&args))
        .unwrap_or(ObservedProcessRole::Unknown);

    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe: false,
        role,
    })
}

// ---------------------------------------------------------------------------
// Linux: /proc/<pid>/exe + /proc/<pid>/stat + /proc/stat btime
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_list_user_pids() -> Result<Vec<(u32, Option<String>)>, String> {
    use std::os::unix::fs::MetadataExt;
    let my_uid = unsafe { libc::getuid() };
    let entries = std::fs::read_dir("/proc").map_err(|e| format!("failed to read /proc: {e}"))?;
    let mut pids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Ok(meta) = entry.metadata()
            && meta.uid() == my_uid
        {
            pids.push((pid, None));
        }
    }
    Ok(pids)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_probe_pid(pid: i32) -> LiveProcessProbe {
    let proc_dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return LiveProcessProbe::NotFound;
    }

    // Addendum #4: Read world-readable `/proc/<pid>/stat` FIRST so a recycled root PID
    // still yields its real `create_time_ms` even when `readlink /proc/<pid>/exe` returns EACCES.
    let stat = match std::fs::read_to_string(proc_dir.join("stat")) {
        Ok(s) => s,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound && !proc_dir.exists() {
                return LiveProcessProbe::NotFound;
            }
            return LiveProcessProbe::Unreadable {
                exe_hint: None,
                create_time_ms: None,
                reason: format!("read /proc/{pid}/stat failed: {e}"),
            };
        }
    };
    let Some(after_comm) = stat.rsplit_once(')').map(|(_, r)| r) else {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: format!("malformed /proc/{pid}/stat"),
        };
    };
    let Some(start_ticks) = after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: format!("missing starttime in /proc/{pid}/stat"),
        };
    };

    let proc_stat = match std::fs::read_to_string("/proc/stat") {
        Ok(s) => s,
        Err(e) => {
            return LiveProcessProbe::Unreadable {
                exe_hint: None,
                create_time_ms: None,
                reason: format!("read /proc/stat failed: {e}"),
            };
        }
    };
    let Some(btime_sec) = proc_stat.lines().find_map(|line| {
        line.strip_prefix("btime ")
            .and_then(|rest| rest.trim().parse::<i64>().ok())
    }) else {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: "missing btime in /proc/stat".to_owned(),
        };
    };

    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if clk_tck <= 0 {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: "invalid _SC_CLK_TCK".to_owned(),
        };
    }
    let create_time_ms = btime_sec * 1_000 + (start_ticks * 1_000) / clk_tck;

    let raw_exe = match std::fs::read_link(proc_dir.join("exe")) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound && !proc_dir.exists() {
                return LiveProcessProbe::NotFound;
            }
            return LiveProcessProbe::Unreadable {
                exe_hint: None,
                create_time_ms: Some(create_time_ms),
                reason: format!("readlink /proc/{pid}/exe failed: {e}"),
            };
        }
    };
    let (stripped, deleted_exe) = strip_linux_deleted_suffix(&raw_exe);
    if deleted_exe && stripped.trim().is_empty() {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: Some(create_time_ms),
            reason: format!("unclassifiable deleted exe for pid={pid}"),
        };
    }
    let exe_path = stripped.to_owned();
    let role = std::fs::read(proc_dir.join("cmdline"))
        .ok()
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| {
            let trimmed = match bytes.iter().rposition(|&b| b != 0) {
                Some(end) => &bytes[..=end],
                None => &bytes[..0],
            };
            let args: Vec<String> = trimmed
                .split(|&b| b == 0)
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect();
            classify_process_argv(&args)
        })
        .unwrap_or(ObservedProcessRole::Unknown);

    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe,
        role,
    })
}

// ---------------------------------------------------------------------------
// Windows: ToolHelp basename + OpenProcess + QueryFullProcessImageNameW + GetProcessTimes
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_list_pids_with_names() -> Result<Vec<(u32, Option<String>)>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Err("CreateToolhelp32Snapshot failed".to_owned());
    }
    let mut pids = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let nul = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let basename = String::from_utf16_lossy(&entry.szExeFile[..nul]);
        let hint = if basename.is_empty() {
            None
        } else {
            Some(basename)
        };
        pids.push((entry.th32ProcessID, hint));
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        CloseHandle(snap);
    }
    Ok(pids)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_probe_pid(pid: i32) -> LiveProcessProbe {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_INVALID_PARAMETER {
            return LiveProcessProbe::NotFound;
        }
        // ACCESS_DENIED (5) or any other error is Unreadable, NEVER Gone/NotFound (Finding 8).
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: format!("OpenProcess(pid={pid}) failed with Win32 error {err}"),
        };
    }

    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let got_name = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    let name_err = if got_name == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let got_times =
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    let times_err = if got_times == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe {
        CloseHandle(handle);
    }

    let create_time_ms_opt = if got_times != 0 {
        let filetime_100ns =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        Some((filetime_100ns.saturating_sub(WINDOWS_EPOCH_DIFF_100NS) / 10_000) as i64)
    } else {
        None
    };

    if got_name == 0 {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: create_time_ms_opt,
            reason: format!(
                "QueryFullProcessImageNameW(pid={pid}) failed with Win32 error {name_err}"
            ),
        };
    }
    let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
    let Some(create_time_ms) = create_time_ms_opt else {
        return LiveProcessProbe::Unreadable {
            exe_hint: Some(exe_path),
            create_time_ms: None,
            reason: format!("GetProcessTimes(pid={pid}) failed with Win32 error {times_err}"),
        };
    };
    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe: false,
        role: ObservedProcessRole::Unknown,
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_process_liveness(pid: i32) -> PidLiveness {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        return classify_windows_liveness(Some(err), None);
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    let exit_res = if ok != 0 {
        Ok(code)
    } else {
        Err(unsafe { GetLastError() })
    };
    unsafe {
        CloseHandle(handle);
    }
    classify_windows_liveness(None, Some(exit_res))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_stop_verified_pid(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess,
    };

    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    // Open one handle with both QUERY and TERMINATE so the verified process instance
    // cannot be swapped by PID reuse before TerminateProcess runs.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_INVALID_PARAMETER {
            return Ok(());
        }
        return Err(format!(
            "OpenProcess(QUERY|TERMINATE, pid={pid}) failed with Win32 error {err}"
        ));
    }

    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let got_name = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let got_times =
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };

    if got_name == 0 || got_times == 0 {
        let err = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        return Err(format!(
            "failed to verify process identity on handle for pid={pid} (Win32 error {err})"
        ));
    }
    let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
    let filetime_100ns =
        (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    let create_time_ms = (filetime_100ns.saturating_sub(WINDOWS_EPOCH_DIFF_100NS) / 10_000) as i64;

    if !crate::takeover::same_path(&exe_path, expected_exe, crate::paths::TargetOs::Windows)
        || create_time_ms != expected_create_time_ms
    {
        unsafe { CloseHandle(handle) };
        return Ok(());
    }

    let rc = unsafe { TerminateProcess(handle, 1) };
    let term_err = if rc == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe { CloseHandle(handle) };
    if rc == 0 {
        return Err(format!(
            "TerminateProcess(pid={pid}) failed with Win32 error {term_err}"
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_terminate_pid(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_INVALID_PARAMETER {
            return Ok(());
        }
        return Err(format!(
            "OpenProcess(PROCESS_TERMINATE, pid={pid}) failed with Win32 error {err}"
        ));
    }
    let rc = unsafe { TerminateProcess(handle, 1) };
    let term_err = if rc == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe {
        CloseHandle(handle);
    }
    if rc == 0 {
        return Err(format!(
            "TerminateProcess(pid={pid}) failed with Win32 error {term_err}"
        ));
    }
    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
mod windows_verified_kill_tests {
    use super::*;

    #[test]
    fn r3_windows_verified_kill_skips_on_identity_mismatch() {
        let own_pid = std::process::id();
        // Mismatched expected_exe + create_time_ms must NOT terminate the current process.
        let res = signal_verified_pid(own_pid, r"C:\NonExistent\other-process.exe", 1, true);
        assert!(
            res.is_ok(),
            "identity mismatch must cleanly skip termination without error: {res:?}"
        );
    }
}
