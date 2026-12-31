//! Shared OS-native process identity probes used by both `uninstall` and `takeover`.
//!
//! Matches Go `gopsutil` values on every platform:
//! - macOS: `proc_pidpath` + `proc_pidinfo(PROC_PIDTBSDINFO)` (locale- and TZ-independent Unix ms)
//! - Linux: `/proc/<pid>/exe` (handling `" (deleted)"`) + `/proc/<pid>/stat` starttime + `/proc/stat` btime
//! - Windows: `CreateToolhelp32Snapshot` basename hints + `QueryFullProcessImageNameW` + `GetProcessTimes`

use std::collections::BTreeMap;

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

/// Wails v2 single-instance mutex name used by Go Desktop 2.x GUI windows on Windows
/// (`UniqueId: "com.cashpilot.desktop.window"` -> `wails-app-com.cashpilot.desktop.windowsim`).
pub const WAILS_WINDOW_MUTEX_NAME: &str = "wails-app-com.cashpilot.desktop.windowsim";

/// Parse a boolean flag value using Go's exact `strconv.ParseBool` set.
fn parse_go_bool(v: &str) -> Option<bool> {
    match v {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Classify a Desktop process's role from its full `argv` (`args[0]` is argv[0],
/// flags start at `args[1..]`), matching Go Desktop 2.x `flag.NewFlagSet(..., ContinueOnError)`
/// (`main.go:48-101`).
///
/// Stops at the first non-flag argument, at `--`, at an undefined flag, or at bad flag syntax.
/// Returns `Unknown` on a malformed boolean value so ambiguous processes are never signalled.
pub fn classify_process_argv<S: AsRef<str>>(args: &[S]) -> ObservedProcessRole {
    if args.is_empty() {
        return ObservedProcessRole::Unknown;
    }
    let tail = &args[1..];
    // Go `main.go:48`: `if len(os.Args) > 2 && os.Args[1] == "--macvm"`.
    if tail.len() >= 2 && tail[0].as_ref() == "--macvm" {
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
        // Go's flag package stops at the first non-flag argument (including bare "-").
        if arg == "-" || !arg.starts_with('-') {
            break;
        }
        let rest = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .unwrap_or("");
        // Bad flag syntax (e.g. "---foo" or "-=foo"): Go stops parsing.
        if rest.is_empty() || rest.starts_with('-') || rest.starts_with('=') {
            break;
        }
        let (name, val) = match rest.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (rest, None),
        };
        match name {
            "daemon" => match val {
                None => is_daemon = true,
                Some(v) => match parse_go_bool(v) {
                    Some(b) => is_daemon = b,
                    None => return ObservedProcessRole::Unknown,
                },
            },
            // Go 2.x defined bool flags that do not select a non-window role (R4-4).
            "resume-setup" | "remove-earners" | "delete-data" => {
                if let Some(v) = val
                    && parse_go_bool(v).is_none()
                {
                    return ObservedProcessRole::Unknown;
                }
            }
            "uninstall-cleanup" | "vm-earner-password" | "native-gate" => match val {
                None => is_other = true,
                Some(v) => match parse_go_bool(v) {
                    Some(true) => is_other = true,
                    Some(false) => {}
                    None => return ObservedProcessRole::Unknown,
                },
            },
            // Go's string flags for CLI sub-roles: consume a separate value when no `=`,
            // and trigger Other only when a non-empty value is supplied (missing value
            // causes Go's FlagSet to error and leave the flag unset).
            "vm-inspect" | "vm-guard" | "vm-setup" | "vm-remove" => {
                let value = match val {
                    Some(v) => Some(v),
                    None if idx < tail.len() => {
                        let v = tail[idx].as_ref();
                        idx += 1;
                        Some(v)
                    }
                    None => None,
                };
                match value {
                    Some(v) if !v.is_empty() => is_other = true,
                    Some(_) => {}
                    None => break,
                }
            }
            // Value-taking string flag whose separate argument must not be inspected as a flag.
            // Note: `data-dir` is NOT a Go 2.x flag and intentionally falls through to `_ => break`.
            "once" => {
                if val.is_none() {
                    if idx < tail.len() {
                        idx += 1;
                    } else {
                        break;
                    }
                }
            }
            // Undefined flag (e.g. macOS `-psn_0_1` or `--data-dir`): Go's
            // `flag.NewFlagSet(..., ContinueOnError)` stops parsing immediately and keeps
            // only the flags parsed before it.
            _ => break,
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

/// Extract an explicit `--data-dir` / `-data-dir` value from a process's OS command line
/// (`argv[1..]`), if present. Preserves exact argument text (including trailing spaces).
pub fn extract_process_data_dir<S: AsRef<str>>(argv: &[S]) -> Option<String> {
    if argv.len() <= 1 {
        return None;
    }
    let tail = &argv[1..];
    let mut idx = 0usize;
    let mut found = None;
    while idx < tail.len() {
        let arg = tail[idx].as_ref();
        idx += 1;
        if arg == "--" {
            break;
        }
        if arg == "--data-dir" || arg == "-data-dir" {
            if idx < tail.len() {
                let val = tail[idx].as_ref();
                idx += 1;
                if !val.is_empty() {
                    found = Some(val.to_owned());
                }
            }
            continue;
        }
        if let Some(val) = arg
            .strip_prefix("--data-dir=")
            .or_else(|| arg.strip_prefix("-data-dir="))
            && !val.is_empty()
        {
            found = Some(val.to_owned());
        }
    }
    found
}

/// Whether the arguments of a node name the folder of its settings (`--config-dir`). Those settings
/// can name a data folder that nothing else tells.
pub fn names_a_settings_folder<S: AsRef<str>>(argv: &[S]) -> bool {
    argv.iter()
        .skip(1)
        .map(AsRef::as_ref)
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')))
        .any(|flag| flag.split('=').next() == Some("config-dir"))
}

/// The environment variables Go 2.4.0 `appDataDir` (and the 3.x resolver) read to
/// choose a data folder. A helper's copy of these decides which folder it serves.
pub const FOLDER_ENV_KEYS: [&str; 5] = [
    crate::paths::DATA_DIR_ENV,
    "HOME",
    "XDG_DATA_HOME",
    "APPDATA",
    "USERPROFILE",
];

/// Extract the folder-locating variables ([`FOLDER_ENV_KEYS`]) from a process's
/// `KEY=VALUE` environment list. Values are kept verbatim (never trimmed), and the
/// first entry for a key wins, as Go's `syscall.Getenv` (`copyenv`) resolves duplicates.
pub fn extract_folder_env<S: AsRef<str>>(envp: &[S]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for entry in envp {
        let Some((key, val)) = entry.as_ref().split_once('=') else {
            continue;
        };
        if FOLDER_ENV_KEYS.contains(&key) && !found.contains_key(key) {
            found.insert(key.to_owned(), val.to_owned());
        }
    }
    found
}

/// Extract `CASHPILOT_DESKTOP_DATA_DIR` from a process's `KEY=VALUE` environment list,
/// verbatim, first entry wins; `None` when absent or empty (Go ignores an empty value).
pub fn extract_env_data_dir<S: AsRef<str>>(envp: &[S]) -> Option<String> {
    extract_folder_env(envp)
        .remove(crate::paths::DATA_DIR_ENV)
        .filter(|v| !v.is_empty())
}

/// Split a Windows command-line string into `argv` tokens following standard
/// Windows `CommandLineToArgvW` quoting and backslash-escaping rules.
pub fn parse_windows_command_line(cmdline: &str) -> Vec<String> {
    let mut args = Vec::new();
    let chars: Vec<char> = cmdline.chars().collect();
    let mut i = 0;
    let n = chars.len();
    while i < n {
        while i < n && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while i < n {
            if !in_quotes && (chars[i] == ' ' || chars[i] == '\t') {
                break;
            }
            if chars[i] == '\\' {
                let mut slashes = 0usize;
                while i < n && chars[i] == '\\' {
                    slashes += 1;
                    i += 1;
                }
                if i < n && chars[i] == '"' {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    if slashes % 2 == 1 {
                        arg.push('"');
                        i += 1;
                    } else {
                        in_quotes = !in_quotes;
                        i += 1;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if chars[i] == '"' {
                if in_quotes && i + 1 < n && chars[i + 1] == '"' {
                    arg.push('"');
                    i += 2;
                } else {
                    in_quotes = !in_quotes;
                    i += 1;
                }
            } else {
                arg.push(chars[i]);
                i += 1;
            }
        }
        args.push(arg);
    }
    args
}

/// Resolve a Windows process's role from its command line (when readable) and
/// the Wails single-instance window mutex fallback (H1).
///
/// - When `cmdline` is readable and classifies to `Daemon`, `Window`, or `Other`,
///   that classification is authoritative.
/// - Fallback when `cmdline` is unavailable or yields `Unknown`: if
///   `window_mutex_exists == Some(false)` (confirmed no 2.x Wails window is open),
///   a same-path process is deliberately promoted to `ObservedProcessRole::Daemon`
///   as the documented minimum fallback (R4-5: may also classify an unreadable
///   same-user CLI sub-role such as `--vm-setup` when command-line query fails).
/// - Otherwise fail closed as `ObservedProcessRole::Unknown`.
pub fn resolve_windows_process_role(
    cmdline: Option<&str>,
    window_mutex_exists: Option<bool>,
) -> ObservedProcessRole {
    if let Some(raw) = cmdline {
        let args = parse_windows_command_line(raw);
        let role = classify_process_argv(&args);
        if role != ObservedProcessRole::Unknown {
            return role;
        }
    }
    if window_mutex_exists == Some(false) {
        ObservedProcessRole::Daemon
    } else {
        ObservedProcessRole::Unknown
    }
}

/// Parse a macOS `KERN_PROCARGS2` buffer into `argv` strings (L5).
///
/// Rejects truncated buffers where any of the `argc` strings (including the last)
/// is missing its terminating NUL byte, returning `None` (-> `Unknown`).
pub fn parse_macos_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    parse_macos_procargs2_with_env(buf).map(|(args, _)| args)
}

/// Parse a macOS `KERN_PROCARGS2` buffer into `(argv, envp)` strings.
///
/// Rejects truncated buffers where any of the `argc` strings (including the last)
/// is missing its terminating NUL byte, returning `None` (-> `Unknown`).
pub fn parse_macos_procargs2_with_env(buf: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    if buf.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes(buf[..4].try_into().ok()?);
    if argc <= 0 {
        return None;
    }
    let mut pos = 4usize;
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    if pos >= buf.len() {
        return None;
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
        if pos >= buf.len() {
            return None;
        }
        args.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        pos += 1;
    }
    let mut envp = Vec::new();
    while pos < buf.len() {
        if buf[pos] == 0 {
            break;
        }
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        if pos < buf.len() {
            envp.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
            pos += 1;
        } else {
            break;
        }
    }
    Some((args, envp))
}

/// The folder-locating variables read from a process environment ([`FOLDER_ENV_KEYS`]).
pub type FolderEnv = BTreeMap<String, String>;

/// Parse a macOS `KERN_PROCARGS2` buffer into `argv` and the folder-locating
/// environment ([`extract_folder_env`]). The environment list ends at its first empty
/// string, so an empty entry inside `envp` hides every entry after it; when a later
/// string still names a folder variable the environment is reported unknown (`None`)
/// rather than read short.
pub fn parse_macos_procargs2_argv_and_folder_env(
    buf: &[u8],
) -> Option<(Vec<String>, Option<FolderEnv>)> {
    let (argv, envp) = parse_macos_procargs2_with_env(buf)?;
    // Locate the end of the parsed environment, then scan the rest of the buffer.
    let mut pos = 4usize;
    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }
    let mut skip = argv.len() + envp.len();
    while skip > 0 && pos < buf.len() {
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        pos += 1;
        skip -= 1;
    }
    let rest = buf.get(pos..).unwrap_or_default();
    let hidden = rest.split(|&b| b == 0).any(|part| {
        let part = String::from_utf8_lossy(part);
        FOLDER_ENV_KEYS.iter().any(|k| {
            part.strip_prefix(k)
                .is_some_and(|tail| tail.starts_with('='))
        })
    });
    if hidden {
        return Some((argv, None));
    }
    Some((argv, Some(extract_folder_env(&envp))))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveProcessIdentity {
    pub exe_path: String,
    pub create_time_ms: i64,
    /// True on Linux when `/proc/<pid>/exe` ended with `" (deleted)"` (replaced binary).
    pub deleted_exe: bool,
    /// Observed role from the process's OS command line (`argv`).
    pub role: ObservedProcessRole,
    /// True when the process's OS command line (`argv`) was actually read.
    pub argv_known: bool,
    /// Explicit `--data-dir` / `-data-dir` binding parsed from `argv`, if any.
    pub data_dir: Option<String>,
    /// See [`names_a_settings_folder`].
    pub settings_dir_named: bool,
    /// True when the process's OS environment (`envp`) was read in full, so `env_vars` is
    /// authoritative. Never on Windows, where [`folder_env_of`] reads it.
    pub env_known: bool,
    /// The folder-locating variables ([`FOLDER_ENV_KEYS`]) from the process's OS
    /// environment, verbatim. Authoritative only when `env_known` is true.
    pub env_vars: BTreeMap<String, String>,
    /// Linux kernel boot UUID (`/proc/sys/kernel/random/boot_id`), if readable.
    pub boot_id: Option<String>,
    /// Linux monotonic process start ticks since boot (`/proc/<pid>/stat` field 22), if readable.
    pub start_ticks: Option<u64>,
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

/// Time to look again at programs that are just ending. Questions that share it wait no longer
/// than this all together, and after that each one gets a single look.
pub struct SecondLooks {
    left: std::sync::Mutex<std::time::Duration>,
}

impl SecondLooks {
    /// For one question about one process, or for all questions of one search.
    pub fn one_second() -> Self {
        Self {
            left: std::sync::Mutex::new(std::time::Duration::from_secs(1)),
        }
    }

    /// For a caller that asks again by itself, or that must not wait.
    pub fn none() -> Self {
        Self {
            left: std::sync::Mutex::default(),
        }
    }

    /// Wait a moment for the next look. `false`, and no wait, when no time is left.
    pub fn wait(&self) -> bool {
        let mut left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        if left.is_zero() {
            return false;
        }
        let start = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(10).min(*left));
        *left = left.saturating_sub(start.elapsed());
        true
    }
}

/// Probe a live PID using the OS-native kernel APIs (never `ps -o comm=` or `lstart`). A
/// process that is just ending gets up to one second.
pub fn probe_pid(pid: i32) -> LiveProcessProbe {
    probe_pid_within(pid, &SecondLooks::one_second())
}

/// [`probe_pid`] with a single look.
pub fn look_at_pid(pid: i32) -> LiveProcessProbe {
    probe_pid_within(pid, &SecondLooks::none())
}

/// [`probe_pid`] with the time that `looks` has left.
pub fn probe_pid_within(pid: i32, looks: &SecondLooks) -> LiveProcessProbe {
    if pid <= 0 {
        return LiveProcessProbe::NotFound;
    }
    #[cfg(target_os = "macos")]
    {
        until_settled(|ending| macos_probe_pid(pid, ending), || looks.wait())
    }
    #[cfg(target_os = "linux")]
    {
        until_settled(
            |ending| linux_probe_pid(std::path::Path::new("/proc"), pid, ending),
            || looks.wait(),
        )
    }
    #[cfg(target_os = "windows")]
    {
        until_settled(
            |ending| {
                let mut unread = None;
                let answer = windows_probe_pid(pid, &mut unread);
                *ending = unread.is_some_and(|why| {
                    windows_may_settle(why, windows_is_of_another_account(pid as u32))
                });
                answer
            },
            || looks.wait(),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = looks;
        LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: "unsupported OS for live process identity probe".to_owned(),
        }
    }
}

/// Look again at a process that is just ending, until it is gone or `wait` says that it took
/// too long. A look sets its flag when the process may be ending: the system then takes the
/// path, the arguments and the environment away one after the other, so what is missing says
/// nothing about the program.
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    all(test, unix)
))]
fn until_settled(
    mut look: impl FnMut(&mut bool) -> LiveProcessProbe,
    mut wait: impl FnMut() -> bool,
) -> LiveProcessProbe {
    loop {
        let mut ending = false;
        let answer = look(&mut ending);
        if !ending || !wait() {
            return answer;
        }
    }
}

/// Probe a PID, attaching an optional exe basename hint (e.g. Windows ToolHelp `szExeFile`)
/// if the process is unreadable.
pub fn probe_pid_with_hint(
    pid: i32,
    hint: Option<String>,
    looks: &SecondLooks,
) -> LiveProcessProbe {
    match probe_pid_within(pid, looks) {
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

/// Whether the system says that another computer account owns this process. `false` also when
/// it does not say. On Unix only this account's processes are listed at all.
pub fn is_of_another_account(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_is_of_another_account(pid) == Some(true)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid;
        false
    }
}

/// Whether the system says that this account owns the process. `false` also when it does not say.
pub fn is_of_this_account(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_is_of_another_account(pid) == Some(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid;
        true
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

/// Classify a Windows process's liveness using `WaitForSingleObject(handle, 0)` first so
/// a process that exited with code `259` (`STILL_ACTIVE`) is never mistaken for alive.
///
/// - `WAIT_OBJECT_0` (0) => confirmed exited (`NotFound`), even if exit code is 259.
/// - `WAIT_TIMEOUT` (258) => confirmed still running (`Alive`).
/// - Without a `SYNCHRONIZE` wait result (`wait_result == None`), exit code `259` cannot
///   distinguish alive from exited-with-259, so it returns `Unknown` (fail closed).
pub fn classify_windows_liveness_with_wait(
    open_err: Option<u32>,
    wait_result: Option<Result<u32, u32>>,
    exit_code_result: Option<Result<u32, u32>>,
) -> PidLiveness {
    const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;
    const WIN32_STILL_ACTIVE: u32 = 259;
    const WIN32_WAIT_OBJECT_0: u32 = 0;
    const WIN32_WAIT_TIMEOUT: u32 = 258;

    if let Some(err) = open_err {
        return if err == WIN32_ERROR_INVALID_PARAMETER {
            PidLiveness::NotFound
        } else {
            PidLiveness::Unknown(format!("OpenProcess failed with Win32 error {err}"))
        };
    }
    match wait_result {
        Some(Ok(WIN32_WAIT_OBJECT_0)) => return PidLiveness::NotFound,
        Some(Ok(WIN32_WAIT_TIMEOUT)) => return PidLiveness::Alive,
        Some(Ok(other)) => {
            return PidLiveness::Unknown(format!(
                "WaitForSingleObject returned unexpected status {other:#x}"
            ));
        }
        Some(Err(err)) => {
            return PidLiveness::Unknown(format!(
                "WaitForSingleObject failed with Win32 error {err}"
            ));
        }
        None => {}
    }
    match exit_code_result {
        Some(Ok(WIN32_STILL_ACTIVE)) => PidLiveness::Unknown(
            "GetExitCodeProcess returned STILL_ACTIVE (259) without SYNCHRONIZE handle check"
                .to_owned(),
        ),
        Some(Ok(_)) => PidLiveness::NotFound,
        Some(Err(err)) => {
            PidLiveness::Unknown(format!("GetExitCodeProcess failed with Win32 error {err}"))
        }
        None => {
            PidLiveness::Unknown("Windows process liveness query returned no result".to_owned())
        }
    }
}

/// Compare Linux monotonic process identity (`boot_id` + `start_ticks`) so a wall-clock
/// adjustment (`btime` shift in `/proc/stat`) never breaks process ownership matching.
///
/// Returns `Some(true)` if both sides match on the same boot and start ticks, `Some(false)`
/// if they differ (PID reused or machine rebooted), or `None` if either side lacks monotonic
/// identity (non-Linux or legacy entry), in which case callers fall back to `create_time_ms`.
pub fn linux_same_boot_ticks(
    recorded_boot_id: &str,
    recorded_ticks: u64,
    live_boot_id: Option<&str>,
    live_ticks: Option<u64>,
) -> Option<bool> {
    if recorded_boot_id.is_empty() || recorded_ticks == 0 {
        return None;
    }
    let live_boot = live_boot_id.filter(|s| !s.is_empty())?;
    let live_t = live_ticks.filter(|&t| t > 0)?;
    Some(recorded_boot_id == live_boot && recorded_ticks == live_t)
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
        windows_stop_verified_pid(
            pid as u32,
            expected_exe,
            expected_create_time_ms,
            Some(timeout),
        )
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
        // This loop asks again by itself, so no look waits past the deadline.
        match look_at_pid(pid) {
            LiveProcessProbe::NotFound => return Ok(()),
            // A process that executes another image keeps its pid and start time, so
            // a new path alone is the same instance still running. Only a different
            // start time proves another instance; the path decides only when the start
            // time was never known.
            LiveProcessProbe::Alive(id)
                if (expected_create_time_ms != 0
                    && id.create_time_ms != expected_create_time_ms)
                    || (expected_create_time_ms == 0 && id.exe_path != expected_exe) =>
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
        LiveProcessProbe::Alive(id) if id.create_time_ms != expected_create_time_ms => {
            return Ok(());
        }
        LiveProcessProbe::Alive(id) if id.exe_path != expected_exe => {
            return Err(format!(
                "pid {pid} kept creation time {expected_create_time_ms} but changed executable from {expected_exe} to {}; refusing to signal or treat as exited",
                id.exe_path
            ));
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
        LiveProcessProbe::Alive(id) if id.create_time_ms != expected_create_time_ms => Ok(false),
        LiveProcessProbe::Alive(id) if id.exe_path != expected_exe => Err(format!(
            "pid {pid} kept creation time {expected_create_time_ms} but changed executable from {expected_exe} to {}; refusing to signal or treat as exited",
            id.exe_path
        )),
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
        if r != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(pidfd) };
            if e.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(format!("pidfd_send_signal(pid={pid}) failed: {e}"));
        }
        // Keep the same pidfd through the exit wait: it becomes readable when this
        // exact process instance exits, even while it stays an unreaped zombie whose
        // `exe` link is gone and whose `/proc` entry still shows its start time.
        let waited = linux_wait_pidfd_exit(pidfd, pid, timeout);
        unsafe { libc::close(pidfd) };
        return waited;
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

/// Wait until `pidfd` reports that its process exited (`POLLIN`), bounded by `timeout`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_wait_pidfd_exit(pidfd: i32, pid: i32, timeout: std::time::Duration) -> Result<(), String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let ms = remaining
            .as_millis()
            .saturating_add(u128::from(
                !remaining.subsec_nanos().is_multiple_of(1_000_000),
            ))
            .min(i32::MAX as u128) as i32;
        let mut fds = libc::pollfd {
            fd: pidfd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut fds, 1, ms) };
        if rc > 0 {
            if fds.revents & libc::POLLIN != 0 {
                return Ok(());
            }
            return Err(format!(
                "waiting for pid={pid} to exit failed: poll revents {:#x}",
                fds.revents
            ));
        }
        if rc == 0 {
            return Err(format!(
                "native process pid={pid} did not exit within {}ms after SIGTERM",
                timeout.as_millis()
            ));
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(format!("waiting for pid={pid} to exit failed: {err}"));
        }
    }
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
    // Sync callers (such as 2.x takeover) do not have their own async retry loop, so use
    // `probe_pid` (up to 1 s) to tolerate transient mid-exit `Unreadable` states.
    signal_verified_inner(
        pid,
        expected_exe,
        expected_create_time_ms,
        None,
        None,
        kill,
        false,
        false,
    )
}

/// [`signal_verified_pid`] with optional Linux monotonic `(boot_id, start_ticks)` identity so
/// wall-clock adjustments never prevent signalling a verified process.
///
/// Signals ONLY the single verified process (never its process group), preserving 2.x
/// takeover compatibility where legacy helpers share a process group with other processes.
/// Uses single-look [`look_at_pid`] so async callers never block a thread for 1 s.
pub fn signal_verified_pid_with_boot(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    expected_boot_id: Option<&str>,
    expected_start_ticks: Option<u64>,
    kill: bool,
) -> Result<(), String> {
    signal_verified_inner(
        pid,
        expected_exe,
        expected_create_time_ms,
        expected_boot_id,
        expected_start_ticks,
        kill,
        false,
        true,
    )
}

/// Like [`signal_verified_pid_with_boot`], but for processes known to have been launched in
/// their own dedicated process group (`setpgid(0, 0)`). On Unix, when the verified process
/// leads its own group (`getpgid(pid) == pid` and distinct from our own pgid), sends a single
/// signal to `-pid` (never double-signalling via both group and pidfd).
pub fn signal_verified_process_group(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    expected_boot_id: Option<&str>,
    expected_start_ticks: Option<u64>,
    kill: bool,
) -> Result<(), String> {
    signal_verified_inner(
        pid,
        expected_exe,
        expected_create_time_ms,
        expected_boot_id,
        expected_start_ticks,
        kill,
        true,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn signal_verified_inner(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    expected_boot_id: Option<&str>,
    expected_start_ticks: Option<u64>,
    kill: bool,
    group: bool,
    single_look: bool,
) -> Result<(), String> {
    let probe = |p: i32| {
        if single_look {
            look_at_pid(p)
        } else {
            probe_pid(p)
        }
    };
    #[cfg(target_os = "windows")]
    {
        // A signal only asks for termination; the caller polls for the exit itself.
        let _ = (expected_boot_id, expected_start_ticks, kill, group, probe);
        windows_stop_verified_pid(pid, expected_exe, expected_create_time_ms, None)
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        let signum = if kill { libc::SIGKILL } else { libc::SIGTERM };
        let identity_matches = |id: &LiveProcessIdentity| -> bool {
            if id.exe_path != expected_exe {
                return false;
            }
            if let (Some(rec_boot), Some(rec_ticks)) = (expected_boot_id, expected_start_ticks)
                && let Some(same) = linux_same_boot_ticks(
                    rec_boot,
                    rec_ticks,
                    id.boot_id.as_deref(),
                    id.start_ticks,
                )
            {
                return same;
            }
            id.create_time_ms == expected_create_time_ms
        };
        let same = || match probe(pid as i32) {
            LiveProcessProbe::Alive(id) => Ok(identity_matches(&id)),
            LiveProcessProbe::NotFound => Ok(false),
            LiveProcessProbe::Unreadable { reason, .. } => {
                Err(format!("cannot verify pid={pid} before signal: {reason}"))
            }
        };
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) } as i32;
        if pidfd >= 0 {
            let leads = match last_look(|| group && leads_a_group(pid), same) {
                Ok(Some(leads)) => leads,
                not_it => {
                    unsafe { libc::close(pidfd) };
                    return not_it.map(drop);
                }
            };
            // Linux 6.9 knows the group by the process too, so not even its number is asked.
            const PIDFD_SIGNAL_PROCESS_GROUP: u32 = 1 << 2;
            let send = |flags: u32| {
                let rc = unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        pidfd,
                        signum,
                        std::ptr::null::<libc::siginfo_t>(),
                        flags,
                    )
                };
                let err = std::io::Error::last_os_error();
                (rc != 0).then_some(err)
            };
            let mut failed = send(if leads { PIDFD_SIGNAL_PROCESS_GROUP } else { 0 });
            if leads && failed.as_ref().and_then(std::io::Error::raw_os_error) == Some(libc::EINVAL)
            {
                failed = signal_group(pid, signum).err();
            }
            unsafe { libc::close(pidfd) };
            return match failed {
                Some(err) if err.raw_os_error() != Some(libc::ESRCH) => {
                    Err(format!("the signal {signum} to {pid} failed: {err}"))
                }
                _ => Ok(()),
            };
        }
        let open_err = std::io::Error::last_os_error();
        if open_err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        if open_err.raw_os_error() != Some(libc::ENOSYS) {
            return Err(format!("pidfd_open({pid}) failed: {open_err}"));
        }
        // Fallback when pidfd_open is unavailable (ENOSYS): re-verify then signal.
        send_after(last_look(|| group && leads_a_group(pid), same)?, pid, kill)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (expected_boot_id, expected_start_ticks);
        let same = || match probe(pid as i32) {
            LiveProcessProbe::Alive(id) => {
                Ok(id.exe_path == expected_exe && id.create_time_ms == expected_create_time_ms)
            }
            LiveProcessProbe::NotFound => Ok(false),
            LiveProcessProbe::Unreadable { reason, .. } => {
                Err(format!("cannot verify pid={pid} before signal: {reason}"))
            }
        };
        send_after(last_look(|| group && leads_a_group(pid), same)?, pid, kill)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (
            expected_exe,
            expected_create_time_ms,
            expected_boot_id,
            expected_start_ticks,
            group,
            probe,
        );
        signal_pid(pid, kill)
    }
}

/// What has to be known before a signal: whether the process leads a group, and whether it is the
/// expected one. The second is asked last, so that nothing comes between its answer and the
/// signal. `None`: it is another process, or it has ended.
#[cfg(unix)]
fn last_look(
    leads: impl FnOnce() -> bool,
    same: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<bool>, String> {
    let leads = leads();
    Ok(same()?.then_some(leads))
}

#[cfg(unix)]
fn send_after(look: Option<bool>, pid: u32, kill: bool) -> Result<(), String> {
    let signum = if kill { libc::SIGKILL } else { libc::SIGTERM };
    match look {
        None => Ok(()),
        Some(false) => signal_pid(pid, kill),
        Some(true) => match signal_group(pid, signum) {
            Err(e) if e.raw_os_error() != Some(libc::ESRCH) => {
                Err(format!("kill(-{pid}, {signum}) failed: {e}"))
            }
            _ => Ok(()),
        },
    }
}

/// Whether `pid` leads a group of its own, and not the one of this process.
#[cfg(unix)]
#[allow(unsafe_code)]
fn leads_a_group(pid: u32) -> bool {
    let pid = pid as i32;
    unsafe { libc::getpgid(pid) == pid && libc::getpgrp() != pid }
}

/// 0 as the signal asks only whether the group has somebody.
#[cfg(unix)]
#[allow(unsafe_code)]
fn signal_group(pgid: u32, signum: i32) -> std::io::Result<()> {
    match unsafe { libc::kill(-(pgid as i32), signum) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Whether a group with this number has somebody. It says nothing about who that is: once the
/// first process of a group has ended and was collected, the number can be somebody else's.
#[cfg(unix)]
pub fn group_has_somebody(pgid: u32) -> bool {
    pgid > 1 && signal_group(pgid, 0).is_ok()
}

/// End everything in the group `pgid`, which this process made with
/// [`configure_detached_process_group`]. Its first process may have ended: until somebody has
/// waited for it, the number is its own, though macOS then says that it leads no group.
#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_owned_process_group(pgid: u32) -> Result<(), String> {
    if pgid <= 1 || pgid as i32 == unsafe { libc::getpgrp() } {
        return Ok(());
    }
    send_after(Some(true), pgid, true)
}

/// [`kill_owned_process_group`] for the group of a direct child that has ended and that nobody has
/// waited for. Until then its number is its own. A child that is gone already can have left its
/// number to another program, so then nothing is sent.
#[cfg(unix)]
pub fn kill_group_of_ended_child(pid: u32) -> Result<(), String> {
    match ended_unreaped(pid) {
        Ok(true) => kill_owned_process_group(pid),
        _ => Ok(()),
    }
}

/// Non-blocking check whether direct child `pid` has exited WITHOUT reaping it (`WNOWAIT`),
/// keeping its PID/PGID pinned until the caller finishes cleaning up its process group.
/// Returns `Ok(true)` if the child is now an unreaped zombie, `Ok(false)` if still running.
#[cfg(unix)]
pub fn wait_child_no_reap(pid: u32) -> Result<bool, String> {
    match ended_unreaped(pid) {
        Err(e) if e.raw_os_error() == Some(libc::ECHILD) => Ok(true),
        ended => ended.map_err(|e| format!("waitid(pid={pid}, WNOWAIT) failed: {e}")),
    }
}

/// `Ok(true)`: it is a direct child that has ended, and it still has its number.
#[cfg(unix)]
#[allow(unsafe_code)]
fn ended_unreaped(pid: u32) -> std::io::Result<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(target_os = "linux")]
    let exited_pid = unsafe { info.si_pid() };
    #[cfg(not(target_os = "linux"))]
    let exited_pid = info.si_pid;
    Ok(exited_pid == pid as i32)
}

/// Unix `--native-gate` exec helper: duplicates the original stderr pipe with `FD_CLOEXEC`
/// before redirecting stdout/stderr to the service log file so `execve` errors are reported
/// back to the parent over the original pipe (while a successful `execve` closes it cleanly).
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn exec_with_error_pipe(
    program: &std::path::Path,
    args: &[String],
    env: &[(String, String)],
    stdout_file: std::fs::File,
    stderr_file: std::fs::File,
) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    let saved_fd = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file));
    let err = cmd.exec();
    let msg = format!("exec {}: {err}", program.display());
    if saved_fd >= 0 {
        let mut pipe = unsafe { std::fs::File::from_raw_fd(saved_fd) };
        let _ = writeln!(pipe, "{msg}");
        let _ = pipe.flush();
    }
    Err(msg)
}

/// Configure a child command so it runs in its own detached process group:
/// - Unix: `setpgid(0, 0)` in `pre_exec`, so `signal_process_group(pid, ...)` ends the service
///   and any helper processes it spawned, and the service survives when the parent exits.
/// - Windows: `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`.
#[allow(unsafe_code)]
pub fn configure_detached_process_group(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setpgid(0, 0)` is async-signal-safe per POSIX.1-2008.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = cmd;
    }
}

/// The process that `cmd` starts gets `file` too, and keeps it when it becomes another program.
/// Every file that Rust opens is closed in a new program otherwise. `file` must be open until the
/// process has started.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn inherit_file(cmd: &mut std::process::Command, file: &std::fs::File) {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    let fd = file.as_raw_fd();
    // SAFETY: `fcntl` is async-signal-safe per POSIX.1-2008. It changes the copy of the child only.
    unsafe {
        cmd.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// The processes that have the file at `path` open, of those that this account may look at.
/// Empty also when the system does not say it.
pub fn processes_with_open_file(path: &std::path::Path) -> Vec<u32> {
    let Ok(path) = std::fs::canonicalize(path) else {
        return Vec::new();
    };
    open_file_holders(&path)
}

#[cfg(target_os = "linux")]
fn open_file_holders(path: &std::path::Path) -> Vec<u32> {
    let has_it = |pid: &u32| {
        std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|files| {
            files
                .flatten()
                .any(|file| std::fs::read_link(file.path()).is_ok_and(|open| open == path))
        })
    };
    let Ok(all) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    all.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(has_it)
        .collect()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn open_file_holders(path: &std::path::Path) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    /// `libproc.h`; the crate `libc` does not have it.
    const PROC_ALL_PIDS: u32 = 1;
    unsafe extern "C" {
        fn proc_listpidspath(
            kind: u32,
            info: u32,
            path: *const libc::c_char,
            flags: u32,
            buffer: *mut libc::c_void,
            size: libc::c_int,
        ) -> libc::c_int;
    }
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    let mut pids = [0_i32; 256];
    // SAFETY: the path ends with a zero, and the size is the one of the buffer.
    let bytes = unsafe {
        proc_listpidspath(
            PROC_ALL_PIDS,
            0,
            path.as_ptr(),
            0,
            pids.as_mut_ptr().cast(),
            size_of_val(&pids) as libc::c_int,
        )
    };
    let found = usize::try_from(bytes).unwrap_or(0) / size_of::<i32>();
    pids.iter()
        .take(found)
        .filter_map(|&pid| u32::try_from(pid).ok().filter(|&pid| pid > 0))
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_file_holders(_path: &std::path::Path) -> Vec<u32> {
    Vec::new()
}

/// Signal a child of this process that nobody has waited for yet, on Unix with everything in the
/// group that it leads. Until somebody waits for it, its number is its own, and so is a group with
/// that number. So this sends to the group at once and does not ask first who leads it: macOS says
/// of a child that is just ending that it leads no group, and what the child started would then
/// get no signal. A child without a group of its own gets the signal alone, and the group of this
/// process never gets one.
#[allow(unsafe_code)]
pub fn signal_process_group(pid: u32, kill: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        let signum = if kill { libc::SIGKILL } else { libc::SIGTERM };
        let ours = pid as i32 == unsafe { libc::getpgrp() };
        if pid > 1 && !ours && signal_group(pid, signum).is_ok() {
            return Ok(());
        }
        signal_pid(pid, kill)
    }
    #[cfg(windows)]
    {
        let _ = kill;
        windows_terminate_pid(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (pid, kill);
        Err("unsupported OS for signal_process_group".to_owned())
    }
}

/// The Windows job of one program. It ends the program with all that it started
/// ([`Self::terminate`]), and it ends nothing when this app goes away, because it has no
/// `KILL_ON_JOB_CLOSE`. Elsewhere it does nothing: there a program has a group of its own.
pub struct NativeJob {
    #[cfg(windows)]
    handle: usize,
}

impl NativeJob {
    /// A job for the process `pid`, if that is still the one with this program and this start.
    /// `None`: it is not. The question and the job use the same handle, so no other process that
    /// gets the number meanwhile can be put into the job.
    #[allow(unsafe_code)]
    pub fn of_process(
        pid: u32,
        exe_path: &str,
        create_time_ms: i64,
    ) -> Result<Option<Self>, String> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{
                CloseHandle, ERROR_INVALID_PARAMETER, GetLastError,
            };
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
                PROCESS_TERMINATE,
            };
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE;
            let process = unsafe { OpenProcess(access, 0, pid) };
            if process.is_null() {
                return match unsafe { GetLastError() } {
                    ERROR_INVALID_PARAMETER => Ok(None),
                    e => Err(format!(
                        "OpenProcess(pid={pid}) failed with Win32 error {e}"
                    )),
                };
            }
            let job = match windows_identity_of(process) {
                Ok((exe, start))
                    if start == create_time_ms
                        && crate::takeover::same_path(
                            &exe,
                            exe_path,
                            crate::paths::TargetOs::Windows,
                        ) =>
                {
                    Self::of_handle(process).map(Some)
                }
                Ok(_) => Ok(None),
                Err(e) => Err(format!(
                    "process {pid} cannot be identified: Win32 error {e}"
                )),
            };
            unsafe { CloseHandle(process) };
            job
        }
        #[cfg(not(windows))]
        {
            let _ = (pid, exe_path, create_time_ms);
            Ok(Some(Self {}))
        }
    }

    /// A job for the process behind `process`, which the caller keeps open.
    #[cfg(windows)]
    #[allow(unsafe_code)]
    pub fn of_handle(process: std::os::windows::io::RawHandle) -> Result<Self, String> {
        let job = Self::new()?;
        job.add(process)?;
        Ok(job)
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    fn new() -> Result<Self, String> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            let e = unsafe { GetLastError() };
            return Err(format!("CreateJobObjectW failed with Win32 error {e}"));
        }
        Ok(Self {
            handle: job as usize,
        })
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    fn add(&self, process: std::os::windows::io::RawHandle) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        if unsafe { AssignProcessToJobObject(self.handle as HANDLE, process as HANDLE) } == 0 {
            let e = unsafe { GetLastError() };
            return Err(format!(
                "AssignProcessToJobObject failed with Win32 error {e}"
            ));
        }
        Ok(())
    }

    /// Whether everything in the job ends when nobody has the job open any more.
    #[cfg(windows)]
    #[allow(unsafe_code)]
    fn ends_with_its_owner(&self, yes: bool) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        if yes {
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        let set = unsafe {
            SetInformationJobObject(
                self.handle as HANDLE,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            let e = unsafe { GetLastError() };
            return Err(format!(
                "SetInformationJobObject failed with Win32 error {e}"
            ));
        }
        Ok(())
    }

    /// Whether nothing in the job runs any more. A question that Windows does not answer is no yes.
    #[allow(unsafe_code)]
    pub fn is_empty(&self) -> bool {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::JobObjects::{
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
                QueryInformationJobObject,
            };
            let mut now: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let read = unsafe {
                QueryInformationJobObject(
                    self.handle as HANDLE,
                    JobObjectBasicAccountingInformation,
                    std::ptr::from_mut(&mut now).cast(),
                    std::mem::size_of_val(&now) as u32,
                    std::ptr::null_mut(),
                )
            };
            read != 0 && now.ActiveProcesses == 0
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    /// Explicitly terminate every process in the job.
    #[allow(unsafe_code)]
    pub fn terminate(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;

            let rc = unsafe { TerminateJobObject(self.handle as HANDLE, 1) };
            if rc == 0 {
                return Err(format!(
                    "TerminateJobObject failed with Win32 error {}",
                    unsafe { GetLastError() }
                ));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for NativeJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        // No KILL_ON_JOB_CLOSE: closing this handle lets the service keep running.
        unsafe { CloseHandle(self.handle as HANDLE) };
    }
}

/// Whether standard input of the current process is a pipe (used by `--native-gate`).
#[allow(unsafe_code)]
pub fn stdin_is_pipe() -> bool {
    #[cfg(unix)]
    {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(0, &mut st) } != 0 {
            return false;
        }
        (st.st_mode & libc::S_IFMT) == libc::S_IFIFO
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
        let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if h.is_null() {
            return false;
        }
        unsafe { GetFileType(h) == FILE_TYPE_PIPE }
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Whether the current process is running as root (UID 0 on Unix).
#[allow(unsafe_code)]
pub fn is_running_as_root() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Executable path of this process's parent process, if readable.
pub fn parent_exe_path() -> Option<String> {
    #[cfg(unix)]
    {
        let ppid = current_parent_pid()?;
        match look_at_pid(ppid as i32) {
            LiveProcessProbe::Alive(id) => Some(id.exe_path),
            _ => None,
        }
    }
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        let my_pid = std::process::id();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ppid = None;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            if entry.th32ProcessID == my_pid {
                ppid = Some(entry.th32ParentProcessID);
                break;
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        let ppid = ppid?;
        match look_at_pid(ppid as i32) {
            LiveProcessProbe::Alive(id) => Some(id.exe_path),
            _ => None,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The start of `program` in the gate, on Windows. The new process is there and has not run yet
/// when `may_run` is asked. It runs only after a yes, and then this returns: the gate ends and the
/// program goes on, so nothing keeps the file of this app busy.
///
/// Nothing is left behind before that. The gate and the new process are in one job that ends both
/// when the gate ends, for whatever reason. The gate goes into it first, so there is no moment
/// without it. An error is one of a gate that must end now: the job lives until then.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn windows_gate(
    program: &std::path::Path,
    args: &[String],
    env: &[(String, String)],
    stdout_file: std::fs::File,
    stderr_file: std::fs::File,
    may_run: impl FnOnce(u32, &str, i64) -> Result<(), String>,
) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess,
    };

    // Never closed here: that would end this process before it could say why.
    let both = std::mem::ManuallyDrop::new(NativeJob::new()?);
    both.ends_with_its_owner(true)?;
    both.add(unsafe { GetCurrentProcess() } as _)?;

    let child = std::process::Command::new(program)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file))
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", program.display()))?;
    let (exe_path, create_time_ms) = windows_identity_of(child.as_raw_handle() as _)
        .map_err(|e| format!("the new process cannot be identified: Win32 error {e}"))?;
    may_run(child.id(), &exe_path, create_time_ms)?;
    // In this order: when this process ends in between, the program ends too, and the list of the
    // app names a program that has ended.
    windows_resume(child.id())?;
    both.ends_with_its_owner(false)
}

/// Let a process run that was started suspended. The caller has it open, so the number is its own.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_resume(pid: u32) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::ResumeThread;

    let thread = windows_main_thread(pid)?;
    // How often it was suspended before. More than once: it still does not run.
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => Ok(()),
        u32::MAX => Err(win32_failed("the new process does not run")),
        before => Err(format!(
            "the new process does not run: it was suspended {before} times"
        )),
    }
}

/// The first thread of a process that the caller has open. The list of threads gives only numbers,
/// and the system can give the number of an ended thread to one of another program. So each one is
/// opened first, and then the handle says whose it is. The oldest is the first one: a thread that
/// another program put there is younger. A listed thread that has ended is left out.
#[cfg(windows)]
fn windows_main_thread(pid: u32) -> Result<std::os::windows::io::OwnedHandle, String> {
    windows_main_thread_with(pid, windows_open_thread)
}

/// A thread by its number, or the Win32 error.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_open_thread(id: u32) -> Result<std::os::windows::io::OwnedHandle, u32> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::{
        OpenThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
    };
    let rights = THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION;
    let thread = unsafe { OpenThread(rights, 0, id) };
    if thread.is_null() {
        return Err(unsafe { GetLastError() });
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(thread) })
}

/// [`windows_main_thread`], with `open` for [`windows_open_thread`].
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_main_thread_with(
    pid: u32,
    open: impl Fn(u32) -> Result<std::os::windows::io::OwnedHandle, u32>,
) -> Result<std::os::windows::io::OwnedHandle, String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::GetProcessIdOfThread;

    let threads = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if threads == INVALID_HANDLE_VALUE {
        return Err(win32_failed("the threads cannot be listed"));
    }
    let threads = unsafe { OwnedHandle::from_raw_handle(threads) };
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut oldest: Option<(u64, OwnedHandle)> = None;
    let mut more = unsafe { Thread32First(threads.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == pid {
            let thread = match open(entry.th32ThreadID) {
                Ok(thread) => thread,
                // No thread has this number any more: it has ended since the list was made.
                Err(ERROR_INVALID_PARAMETER) => {
                    more = unsafe { Thread32Next(threads.as_raw_handle(), &mut entry) };
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "a thread of the new process cannot be opened: Win32 error {e}"
                    ));
                }
            };
            match unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } {
                0 => return Err(win32_failed("the process of a thread cannot be read")),
                its if its == pid => {
                    let made = windows_thread_made(&thread)?;
                    if oldest.as_ref().is_none_or(|(first, _)| made < *first) {
                        oldest = Some((made, thread));
                    }
                }
                _ => {}
            }
        }
        more = unsafe { Thread32Next(threads.as_raw_handle(), &mut entry) };
    }
    if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
        return Err(win32_failed("the threads cannot be listed"));
    }
    match oldest {
        Some((_, thread)) => Ok(thread),
        None => Err("the new process does not run: it has no thread".to_owned()),
    }
}

/// When a thread was made, in the unit of the system.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_thread_made(thread: &std::os::windows::io::OwnedHandle) -> Result<u64, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetThreadTimes;
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [made, ended, kernel, user] = &mut times;
    if unsafe { GetThreadTimes(thread.as_raw_handle(), made, ended, kernel, user) } == 0 {
        return Err(win32_failed("the start of a thread cannot be read"));
    }
    Ok(u64::from(made.dwHighDateTime) << 32 | u64::from(made.dwLowDateTime))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn win32_failed(what: &str) -> String {
    let e = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    format!("{what}: Win32 error {e}")
}

/// The program and the start time of the process behind `process`, or the Win32 error.
#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_identity_of(
    process: windows_sys::Win32::Foundation::HANDLE,
) -> Result<(String, i64), u32> {
    use windows_sys::Win32::Foundation::{FILETIME, GetLastError};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, QueryFullProcessImageNameW};
    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) } == 0 {
        return Err(unsafe { GetLastError() });
    }
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [created, exited, kernel, user] = &mut times;
    if unsafe { GetProcessTimes(process, created, exited, kernel, user) } == 0 {
        return Err(unsafe { GetLastError() });
    }
    let since = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = (since.saturating_sub(WINDOWS_EPOCH_DIFF_100NS) / 10_000) as i64;
    Ok((String::from_utf16_lossy(&buf[..len as usize]), created))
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

/// The list is read while the locks of a takeover are held, so `ps` has a limit.
#[cfg(target_os = "macos")]
fn run_ps(args: &[&str]) -> Result<std::process::Output, String> {
    let mut cmd = std::process::Command::new("ps");
    cmd.args(args);
    crate::helper::run_command_with_timeout(cmd, std::time::Duration::from_secs(10), "ps")
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_list_user_pids() -> Result<Vec<(u32, Option<String>)>, String> {
    let uid = unsafe { libc::getuid() };
    let out = run_ps(&["-u", &uid.to_string(), "-o", "pid="])?;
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

/// Read macOS process `(argv, envp)` via `sysctl KERN_PROCARGS2` so takeover can tell
/// a `--daemon` helper from a GUI window and identify its data folder.
#[cfg(target_os = "macos")]
fn macos_proc_argv_and_env(pid: i32) -> Option<(Vec<String>, Option<FolderEnv>)> {
    parse_macos_procargs2_argv_and_folder_env(&macos_procargs2(pid)?)
}

/// The path a program was started by, from `sysctl KERN_PROCARGS2`: a link or a relative path
/// as it was given. macOS keeps it when the file is deleted.
#[cfg(target_os = "macos")]
fn macos_started_by(pid: i32) -> Option<String> {
    macos_start_path(&macos_procargs2(pid)?)
}

/// The first text of a `KERN_PROCARGS2` buffer. Without its end there is no path.
#[cfg(any(target_os = "macos", test))]
fn macos_start_path(buf: &[u8]) -> Option<String> {
    let rest = buf.get(4..)?;
    let path = &rest[..rest.iter().position(|&b| b == 0)?];
    (!path.is_empty()).then(|| String::from_utf8_lossy(path).into_owned())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_procargs2(pid: i32) -> Option<Vec<u8>> {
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
    Some(buf)
}

/// Whether the process is ending, or has ended since the last look.
#[cfg(target_os = "macos")]
fn macos_is_ending(pid: i32) -> bool {
    /// `PROC_FLAG_INEXIT` of `<sys/proc_info.h>`.
    const IN_EXIT: u32 = 4;
    match macos_bsd_info(pid) {
        Ok(info) => info.pbi_flags & IN_EXIT != 0,
        Err(e) => e.raw_os_error() == Some(libc::ESRCH),
    }
}

/// What the kernel notes about a process of this account.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_bsd_info(pid: i32) -> std::io::Result<libc::proc_bsdinfo> {
    // SAFETY: the struct holds only numbers, and the call writes at most `size` bytes to it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast::<libc::c_void>(),
            size,
        )
    };
    if got <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_probe_pid(pid: i32, ending: &mut bool) -> LiveProcessProbe {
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
        *ending = macos_is_ending(pid);
        // The file of a program that still runs can be deleted, for example by its update.
        return LiveProcessProbe::Unreadable {
            exe_hint: macos_started_by(pid).or_else(|| called_as(pid as u32)),
            create_time_ms: Some(create_time_ms),
            reason: format!("proc_pidpath(pid={pid}) failed: {err}"),
        };
    }
    let exe_path = String::from_utf8_lossy(&path_buf[..path_len as usize]).into_owned();
    let argv_and_env = macos_proc_argv_and_env(pid);
    let argv_known = argv_and_env.is_some();
    let env_known = argv_and_env.as_ref().is_some_and(|(_, env)| env.is_some());
    *ending = !(argv_known && env_known) && macos_is_ending(pid);
    let role = argv_and_env
        .as_ref()
        .map(|(argv, _)| classify_process_argv(argv))
        .unwrap_or(ObservedProcessRole::Unknown);
    let data_dir = argv_and_env
        .as_ref()
        .and_then(|(argv, _)| extract_process_data_dir(argv));
    let settings_dir_named = argv_and_env
        .as_ref()
        .is_some_and(|(argv, _)| names_a_settings_folder(argv));
    let env_vars = argv_and_env
        .as_ref()
        .and_then(|(_, env)| env.clone())
        .unwrap_or_default();

    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe: false,
        role,
        argv_known,
        data_dir,
        settings_dir_named,
        env_known,
        env_vars,
        boot_id: None,
        start_ticks: None,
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

/// Whether a `Z` thread-group leader has really exited: `Some(true)` with one thread,
/// `Some(false)` with more (a live process whose main thread called `pthread_exit`),
/// `None` when no thread count can be read.
#[cfg(any(target_os = "linux", test))]
fn linux_zombie_leader_has_exited(stat_threads: Option<u64>, status: Option<&str>) -> Option<bool> {
    // `num_threads` from the already-read stat record first; `/proc/<pid>/status` only
    // when that is missing. Neither readable means exit is not proven.
    let threads = stat_threads.or_else(|| {
        status?
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"))
            .and_then(|v| v.trim().parse::<u64>().ok())
    })?;
    Some(threads <= 1)
}

/// The kernel keeps only this much of a program's file name.
pub(crate) const LINUX_NAME_BYTES: usize = 15;
/// The same on macOS.
pub(crate) const MACOS_NAME_BYTES: usize = 31;

/// The file name of a program whose path is hidden from this account, such as `ssh-agent`:
/// the kernel's name of the process, completed by the first argument where the kernel has cut
/// it. A program can change either one, so a CashPilot in the first argument counts too.
/// `None`: the kernel gives no name.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_program_name(comm: Option<&[u8]>, cmdline: Option<&[u8]>) -> Option<String> {
    let name = String::from_utf8_lossy(comm?);
    let name = name.trim_end_matches('\n');
    let first = cmdline
        .and_then(|line| line.split(|&b| b == 0).next())
        .map(String::from_utf8_lossy)
        .unwrap_or_default();
    let file = first.rsplit('/').next().unwrap_or_default();
    let completes = name.len() >= LINUX_NAME_BYTES && file.starts_with(name);
    let program = if completes || file.to_ascii_lowercase().starts_with("cashpilot") {
        file
    } else {
        name
    };
    (!program.is_empty()).then(|| program.to_owned())
}

#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_name_of(proc_dir: &std::path::Path) -> Option<String> {
    linux_program_name(
        std::fs::read(proc_dir.join("comm")).ok().as_deref(),
        std::fs::read(proc_dir.join("cmdline")).ok().as_deref(),
    )
}

/// Another name of a program, for one whose path cannot be read. On Linux the start of its
/// command line, whole; a program can change it. On macOS the file name that the kernel noted
/// at the start, also when that went through a link with another name.
pub fn called_as(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let first = line.split(|&b| b == 0).next()?;
        (!first.is_empty()).then(|| String::from_utf8_lossy(first).into_owned())
    }
    #[cfg(target_os = "macos")]
    {
        let info = macos_bsd_info(i32::try_from(pid).ok()?).ok()?;
        let name: Vec<u8> = info.pbi_name.iter().map(|&c| c as u8).collect();
        let name = name.split(|&b| b == 0).next()?;
        (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// The programs that other accounts of this computer run and whose name is `wanted`: process
/// ID, and path or name. Their data folder cannot be read. Only for a note to the user, so
/// what cannot be listed is left out.
pub fn programs_of_other_accounts(wanted: &dyn Fn(&str) -> bool) -> Vec<(u32, String)> {
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    let mut found = {
        // SAFETY: the call has no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        run_ps(&["-axo", "pid=,uid=,comm="])
            .map(|out| of_other_accounts(&String::from_utf8_lossy(&out.stdout), uid))
            .unwrap_or_default()
    };
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    let mut found: Vec<(u32, String)> = {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: the call has no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.metadata().is_ok_and(|meta| meta.uid() != uid))
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse().ok()?;
                Some((pid, linux_name_of(&entry.path())?))
            })
            .collect()
    };
    #[cfg(target_os = "windows")]
    let mut found: Vec<(u32, String)> = windows_list_pids_with_names()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(pid, name)| Some((pid, name?)))
        .filter(|(pid, name)| wanted(name) && is_of_another_account(*pid))
        .collect();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let mut found: Vec<(u32, String)> = Vec::new();
    found.retain(|(_, name)| wanted(name));
    found
}

/// The lines of `ps -axo pid=,uid=,comm=` of other accounts than `uid`. A path has spaces.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn of_other_accounts(listed: &str, uid: u32) -> Vec<(u32, String)> {
    listed
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim().split_once(' ')?;
            let (owner, program) = rest.trim_start().split_once(' ')?;
            (owner.parse::<u32>().ok()? != uid)
                .then(|| Some((pid.parse().ok()?, program.trim_start().to_owned())))?
        })
        .collect()
}

/// The flags of the kernel in a `/proc/<pid>/stat` record: field 9, the 7th from the state.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_flags(after_comm: &str) -> u64 {
    after_comm
        .split_whitespace()
        .nth(6)
        .and_then(|flags| flags.parse().ok())
        .unwrap_or(0)
}

/// Whether the system says that this is not there. Any other error is no answer.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn is_gone(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Whether the process is ending, or has ended since the last look. A main thread that has
/// ended alone says nothing: the process lives for as long as another thread runs.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_is_ending(proc_dir: &std::path::Path) -> bool {
    let Ok(stat) = std::fs::read_to_string(proc_dir.join("stat")) else {
        return is_gone(proc_dir);
    };
    if !linux_has_begun_to_end(&stat) {
        return false;
    }
    match std::fs::read_dir(proc_dir.join("task")) {
        Ok(threads) => threads
            .flatten()
            .all(|thread| linux_thread_is_ending(&thread.path())),
        Err(_) => is_gone(proc_dir),
    }
}

/// Whether this thread is ending, has ended, or may have been told to end with its process.
/// Between the signal and the first sign of the end a thread runs, so one that rests without
/// that signal lives on.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_thread_is_ending(dir: &std::path::Path) -> bool {
    const SIGKILL_WAITS: u64 = 1 << 8;
    // First, because the signal is taken away just before the thread ends.
    let told = std::fs::read_to_string(dir.join("status")).is_ok_and(|status| {
        status
            .lines()
            .find_map(|line| line.strip_prefix("SigPnd:"))
            .and_then(|set| u64::from_str_radix(set.trim(), 16).ok())
            .is_some_and(|set| set & SIGKILL_WAITS != 0)
    });
    let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else {
        return is_gone(dir);
    };
    let rests = stat.rsplit_once(')').is_none_or(|(_, rest)| {
        matches!(rest.split_whitespace().next(), Some("S" | "I" | "T" | "t"))
    });
    told || !rests || linux_has_begun_to_end(&stat)
}

/// What the `stat` record of a process or thread says about its end.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_has_begun_to_end(stat: &str) -> bool {
    const PF_EXITING: u64 = 0x4;
    stat.rsplit_once(')').is_some_and(|(_, rest)| {
        matches!(rest.split_whitespace().next(), Some("Z" | "X" | "x"))
            || linux_flags(rest) & PF_EXITING != 0
    })
}

/// One look at `<proc_root>/<pid>`. `proc_root` is `/proc`, except in a test.
#[cfg(any(target_os = "linux", all(test, unix)))]
#[allow(unsafe_code)]
fn linux_probe_pid(proc_root: &std::path::Path, pid: i32, ending: &mut bool) -> LiveProcessProbe {
    let proc_dir = proc_root.join(pid.to_string());
    if is_gone(&proc_dir) {
        return LiveProcessProbe::NotFound;
    }

    // Addendum #4: Read world-readable `/proc/<pid>/stat` FIRST so a recycled root PID
    // still yields its real `create_time_ms` even when `readlink /proc/<pid>/exe` returns EACCES.
    let stat = match std::fs::read_to_string(proc_dir.join("stat")) {
        Ok(s) => s,
        Err(e) => {
            // "No such process" is another error than "not found".
            if is_gone(&proc_dir) {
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
    let mut stat_fields = after_comm.split_whitespace();
    let Some(state) = stat_fields.next() else {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: format!("missing state in /proc/{pid}/stat"),
        };
    };
    // A zombie (`Z`) or dead (`X`/`x`) process has already exited; `/proc/<pid>` remains
    // until reaped and `readlink /proc/<pid>/exe` returns ENOENT, which would otherwise
    // keep `wait_for_verified_pid_exit` spinning until timeout. A `Z` leader whose other
    // threads still run (the main thread called `pthread_exit`) is a live process, so it
    // continues to the normal probe, which reports it as present.
    if matches!(state, "X" | "x") {
        return LiveProcessProbe::NotFound;
    }
    if state == "Z" {
        // Field 20 (`num_threads`) is the 18th after the state field.
        let stat_threads = after_comm
            .split_whitespace()
            .nth(17)
            .and_then(|s| s.parse::<u64>().ok());
        let status = std::fs::read_to_string(proc_dir.join("status")).ok();
        match linux_zombie_leader_has_exited(stat_threads, status.as_deref()) {
            Some(true) => return LiveProcessProbe::NotFound,
            Some(false) => {}
            None => {
                return LiveProcessProbe::Unreadable {
                    exe_hint: None,
                    create_time_ms: None,
                    reason: format!("cannot count the threads of zombie leader {pid}"),
                };
            }
        }
    }
    let Some(start_ticks) = stat_fields.nth(18).and_then(|s| s.parse::<i64>().ok()) else {
        return LiveProcessProbe::Unreadable {
            exe_hint: None,
            create_time_ms: None,
            reason: format!("missing starttime in /proc/{pid}/stat"),
        };
    };

    let proc_stat = match std::fs::read_to_string(proc_root.join("stat")) {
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
            if is_gone(&proc_dir) {
                return LiveProcessProbe::NotFound;
            }
            // A process that ends loses its program before its state says so.
            *ending = e.kind() == std::io::ErrorKind::NotFound && linux_is_ending(&proc_dir);
            return LiveProcessProbe::Unreadable {
                exe_hint: linux_name_of(&proc_dir),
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
    let argv: Option<Vec<String>> = std::fs::read(proc_dir.join("cmdline"))
        .ok()
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| {
            let trimmed = match bytes.iter().rposition(|&b| b != 0) {
                Some(end) => &bytes[..=end],
                None => &bytes[..0],
            };
            trimmed
                .split(|&b| b == 0)
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect()
        });
    let argv_known = argv.is_some();
    let role = argv
        .as_deref()
        .map(classify_process_argv)
        .unwrap_or(ObservedProcessRole::Unknown);
    let data_dir = argv.as_deref().and_then(extract_process_data_dir);
    let settings_dir_named = argv.as_deref().is_some_and(names_a_settings_folder);
    let envp: Option<Vec<String>> = std::fs::read(proc_dir.join("environ")).ok().map(|bytes| {
        bytes
            .split(|&b| b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    });
    // A process that ends has no arguments, and an environment that is empty or unreadable.
    // One that has just started shows neither for a moment, so both empty say nothing.
    let no_env = envp.as_deref().is_none_or(<[String]>::is_empty);
    let env_known = envp.is_some() && (argv_known || !no_env);
    *ending = (!argv_known || no_env) && linux_is_ending(&proc_dir);
    let env_vars = envp.as_deref().map(extract_folder_env).unwrap_or_default();
    let boot_id = std::fs::read_to_string(proc_root.join("sys/kernel/random/boot_id"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe,
        role,
        argv_known,
        data_dir,
        settings_dir_named,
        env_known,
        env_vars,
        boot_id,
        start_ticks: u64::try_from(start_ticks).ok(),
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

/// Compare the owner of a process with the owner of this one. Terminal Services knows the
/// owner of processes this account may not open. `None`: it does not say.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_is_of_another_account(pid: u32) -> Option<bool> {
    use windows_sys::Win32::Security::EqualSid;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory,
    };

    let mut first: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: the call fills both values, and the list is freed below after its last use.
    let ok =
        unsafe { WTSEnumerateProcessesW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut first, &mut count) };
    if ok == 0 || first.is_null() {
        return None;
    }
    let listed = unsafe { std::slice::from_raw_parts(first, count as usize) };
    let owner = |wanted: u32| {
        listed
            .iter()
            .find(|p| p.ProcessId == wanted)
            .map(|p| p.pUserSid)
            .filter(|sid| !sid.is_null())
    };
    let answer = match (owner(pid), owner(std::process::id())) {
        (Some(theirs), Some(ours)) => Some(unsafe { EqualSid(theirs, ours) } == 0),
        _ => None,
    };
    unsafe { WTSFreeMemory(first.cast()) };
    answer
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct WindowsUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process_handle: windows_sys::Win32::Foundation::HANDLE,
        process_information_class: u32,
        process_information: *mut std::ffi::c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// Read a Windows process's command line via `NtQueryInformationProcess(ProcessCommandLineInformation)`
/// on an already-open `PROCESS_QUERY_LIMITED_INFORMATION` handle (H1).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_query_process_command_line(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Result<String, i32> {
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;

    let mut needed: u32 = 0;
    let _ = unsafe {
        NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if (needed as usize) < std::mem::size_of::<WindowsUnicodeString>() {
        needed = 4096;
    }

    let mut last = 0;
    for _ in 0..2 {
        let cap = (needed as usize)
            .max(std::mem::size_of::<WindowsUnicodeString>())
            .min(1024 * 1024);
        let words = cap.div_ceil(std::mem::size_of::<u64>());
        let mut buf = vec![0u64; words];
        let byte_len = (buf.len() * std::mem::size_of::<u64>()) as u32;
        let mut ret_len: u32 = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr().cast::<std::ffi::c_void>(),
                byte_len,
                &mut ret_len,
            )
        };
        if status >= 0 {
            let us = unsafe { &*(buf.as_ptr().cast::<WindowsUnicodeString>()) };
            if us.buffer.is_null() || us.length == 0 || !us.length.is_multiple_of(2) {
                return Err(status);
            }
            let buf_start = buf.as_ptr() as usize;
            let buf_end = buf_start + buf.len() * std::mem::size_of::<u64>();
            let str_start = us.buffer as usize;
            let str_end = str_start.saturating_add(us.length as usize);
            if str_start < buf_start || str_end > buf_end {
                return Err(status);
            }
            let units = unsafe { std::slice::from_raw_parts(us.buffer, (us.length as usize) / 2) };
            return Ok(String::from_utf16_lossy(units));
        }
        last = status;
        if ret_len <= byte_len {
            break;
        }
        needed = ret_len;
    }
    Err(last)
}

/// Whether a program or a command line that Windows does not give, with this status, may still
/// come or be gone a moment later. A process that ends loses them before its exit code says so.
/// A refusal stays, and so does the answer for processes of the system, which have neither.
#[cfg(any(target_os = "windows", test))]
fn windows_may_settle(status: i32, of_another_account: Option<bool>) -> bool {
    const INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    !matches!(status, WINDOWS_ACCESS_DENIED | INVALID_INFO_CLASS)
        && of_another_account != Some(true)
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;

/// The folder variables ([`FOLDER_ENV_KEYS`]) of the process `pid` that started at `start_time_ms`,
/// for a system where [`probe_pid`] does not read them. `None`: not known.
///
/// Only Windows needs it. There this reads the memory of the other process, so a caller asks only
/// about a program that it has to judge.
pub fn folder_env_of(pid: u32, start_time_ms: i64) -> Option<BTreeMap<String, String>> {
    #[cfg(all(target_os = "windows", target_pointer_width = "64"))]
    {
        windows_folder_env(pid, start_time_ms)
    }
    #[cfg(not(all(target_os = "windows", target_pointer_width = "64")))]
    {
        let _ = (pid, start_time_ms);
        None
    }
}

/// Which sign-in to Windows the process `pid` that started at `start_time_ms` belongs to: the ID
/// that Windows gives each logon session. One account can be signed in more than once, and each
/// sign-in has its own drive letters. `None`: not known, and on every other system.
pub fn sign_in_of(pid: u32, start_time_ms: i64) -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        windows_sign_in_of(pid, start_time_ms)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pid, start_time_ms);
        None
    }
}

/// [`sign_in_of`] for this program.
pub fn own_sign_in() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        windows_own_sign_in()
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_sign_in_of(pid: u32, start_time_ms: i64) -> Option<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: the call takes plain values.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    // While this handle is open, no other process gets the ID.
    let is_the_one =
        windows_identity_of(process).is_ok_and(|(_, created)| created == start_time_ms);
    let sign_in = is_the_one.then(|| windows_sign_in(process)).flatten();
    // SAFETY: the handle is open and is not used after this.
    unsafe { CloseHandle(process) };
    sign_in
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_own_sign_in() -> Option<u64> {
    // SAFETY: the call takes nothing, and its handle needs no closing.
    windows_sign_in(unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() })
}

/// The authentication ID in the token of an open process.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_sign_in(process: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    let mut token = std::ptr::null_mut();
    // SAFETY: the process handle is open, and the call fills the token handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // SAFETY: the structure has only numbers, so all zeros are a value of it.
    let mut found: TOKEN_STATISTICS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<TOKEN_STATISTICS>() as u32;
    let mut filled = 0;
    // SAFETY: the token is open, and the buffer is as long as the call is told.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenStatistics,
            (&raw mut found).cast(),
            size,
            &mut filled,
        )
    };
    // SAFETY: the token is open and is not used after this.
    unsafe { CloseHandle(token) };
    let id = found.AuthenticationId;
    (read != 0 && filled == size)
        .then(|| (u64::from(id.HighPart.cast_unsigned()) << 32) | u64::from(id.LowPart))
}

/// Where a 64-bit Windows keeps the environment of a process, from its process block (PEB) on.
/// These places have been the same since Windows Vista, on x64 and ARM64.
#[cfg(any(target_os = "windows", test))]
mod windows_env {
    use super::FOLDER_ENV_KEYS;
    use std::collections::BTreeMap;

    const PARAMETERS_IN_PEB: u64 = 0x20;
    const LENGTH_IN_PARAMETERS: u64 = 0x04;
    const ENVIRONMENT_IN_PARAMETERS: u64 = 0x80;
    const ENVIRONMENT_SIZE_IN_PARAMETERS: u64 = 0x3F0;
    /// The parameters have at least the fields up to the size of the environment.
    const LEAST_PARAMETERS: u32 = 0x3F8;
    /// The addresses that a program can have. Nothing else is read.
    const PROGRAM_MEMORY: std::ops::Range<u64> = 0x1_0000..0x7FFF_FFFF_0000;
    /// Far more than any environment has.
    const MOST_BYTES: u64 = 1024 * 1024;
    /// A program that Windows still starts is read so many times at most.
    pub(super) const MOST_READINGS: usize = 10;

    /// Fills the buffer from an address of the process. `false`: not all of it could be read.
    pub(super) type Read<'a> = &'a dyn Fn(u64, &mut [u8]) -> bool;

    /// Whether a program is a 64-bit one, from the two answers of `IsWow64Process2`. The first
    /// is not zero for a 32-bit program. The second is the computer: x64, or ARM64, where a
    /// program for x64 has zero too. Nothing else is known here.
    pub(super) fn is_64_bit(program: u16, computer: u16) -> bool {
        const X64: u16 = 0x8664;
        const ARM64: u16 = 0xAA64;
        program == 0 && matches!(computer, X64 | ARM64)
    }

    /// The folder variables, from two equal readings one after the other. While Windows starts a
    /// program, it fills these places and then moves them, so a reading can fail, or differ from
    /// the one before it. Then `wait` is asked for a moment, and it is read again. `None` when no
    /// two readings are equal in [`MOST_READINGS`], or when `wait` says that it is of no use.
    pub(super) fn folder_env(
        peb: u64,
        read: Read<'_>,
        mut wait: impl FnMut() -> bool,
    ) -> Option<BTreeMap<String, String>> {
        let mut before = None;
        for left in (0..MOST_READINGS).rev() {
            let now = block(peb, read);
            if now.is_some() && now == before {
                return variables(&now?.units);
            }
            // The first one that worked is compared at once.
            let is_first = now.is_some() && before.is_none();
            if left > 0 && !is_first && !wait() {
                return None;
            }
            before = now;
        }
        None
    }

    #[derive(PartialEq)]
    struct Block {
        parameters: u64,
        environment: u64,
        units: Vec<u16>,
    }

    fn bytes<const N: usize>(at: u64, read: Read<'_>) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        (in_program(at, N as u64, N as u64) && read(at, &mut bytes)).then_some(bytes)
    }

    fn in_program(at: u64, len: u64, align: u64) -> bool {
        let ends_inside = at
            .checked_add(len)
            .is_some_and(|end| end <= PROGRAM_MEMORY.end);
        at >= PROGRAM_MEMORY.start && ends_inside && at.is_multiple_of(align)
    }

    fn block(peb: u64, read: Read<'_>) -> Option<Block> {
        let field = |base: u64, offset: u64| {
            let at = base.checked_add(offset)?;
            bytes(at, read).map(u64::from_le_bytes)
        };
        let parameters = field(peb, PARAMETERS_IN_PEB)?;
        let length = bytes(parameters.checked_add(LENGTH_IN_PARAMETERS)?, read)?;
        if u32::from_le_bytes(length) < LEAST_PARAMETERS {
            return None;
        }
        let environment = field(parameters, ENVIRONMENT_IN_PARAMETERS)?;
        let size = field(parameters, ENVIRONMENT_SIZE_IN_PARAMETERS)?;
        if size == 0 || size > MOST_BYTES || size % 2 != 0 || !in_program(environment, size, 2) {
            return None;
        }
        let mut raw = vec![0; usize::try_from(size).ok()?];
        if !read(environment, &mut raw) {
            return None;
        }
        let units = raw.as_chunks::<2>().0.iter().copied();
        let units = units.map(u16::from_le_bytes);
        Some(Block {
            parameters,
            environment,
            units: units.collect(),
        })
    }

    /// The folder variables of a block `NAME=value\0...\0\0`. `None` when it has no end, or when
    /// it does not say one thing about a folder. Windows does not mind the case of a name.
    pub(super) fn variables(units: &[u16]) -> Option<BTreeMap<String, String>> {
        const EQUALS: u16 = b'=' as u16;
        let mut found = BTreeMap::new();
        let mut rest = units;
        loop {
            let end = rest.iter().position(|unit| *unit == 0)?;
            let (entry, after) = (&rest[..end], &rest[end + 1..]);
            if entry.is_empty() {
                return Some(found);
            }
            rest = after;
            // `=C:=C:\folder` is what `cmd` notes for a drive.
            if entry[0] == EQUALS {
                continue;
            }
            let split = entry.iter().position(|unit| *unit == EQUALS)?;
            // Only the name is made a text here, and a value only when it is kept.
            let name = String::from_utf16_lossy(&entry[..split]);
            let known = FOLDER_ENV_KEYS
                .iter()
                .find(|key| key.eq_ignore_ascii_case(&name));
            let Some(key) = known else {
                continue;
            };
            let value = String::from_utf16(&entry[split + 1..]).ok()?;
            if found
                .insert((*key).to_owned(), value.clone())
                .is_some_and(|other| other != value)
            {
                return None;
            }
        }
    }
}

/// [`folder_env_of`] on Windows: a 64-bit process of this account that is still the same one
/// after the reading. The rights are for reading only. What cannot change is asked first, so only
/// a program that can be read takes the time of [`windows_env::folder_env`]: under a second.
#[cfg(all(target_os = "windows", target_pointer_width = "64"))]
#[allow(unsafe_code)]
fn windows_folder_env(pid: u32, start_time_ms: i64) -> Option<BTreeMap<String, String>> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, IsWow64Process2, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    const STILL_ACTIVE: u32 = 259;
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    const PROCESS_BASIC_INFORMATION: u32 = 0;

    /// `PROCESS_BASIC_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        exit_status: i32,
        peb: u64,
        affinity: u64,
        priority: i32,
        pid: u64,
        parent: u64,
    }

    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle is open and belongs to this value only.
            unsafe { CloseHandle(self.0) };
        }
    }
    let open = |rights: u32| {
        // SAFETY: the call takes plain values.
        let handle = unsafe { OpenProcess(rights, 0, pid) };
        (!handle.is_null()).then(|| Process(handle))
    };
    let is_the_one = |process: &Process| {
        let none = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut ended, mut kernel, mut user) = (none, none, none, none);
        let mut code = 0;
        // SAFETY: the handle is open, and each call fills only the values it gets here.
        let read = unsafe {
            GetProcessTimes(process.0, &mut created, &mut ended, &mut kernel, &mut user) != 0
                && GetExitCodeProcess(process.0, &mut code) != 0
        };
        let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        let created = (created.saturating_sub(EPOCH_DIFF_100NS) / 10_000) as i64;
        read && code == STILL_ACTIVE && created == start_time_ms
    };

    // While this handle is open, no other process gets the ID.
    let known = open(PROCESS_QUERY_LIMITED_INFORMATION)?;
    if !is_the_one(&known) || windows_is_of_another_account(pid) != Some(false) {
        return None;
    }
    let (mut program, mut computer) = (0, 0);
    // SAFETY: the handle is open, and the call fills two values.
    if unsafe { IsWow64Process2(known.0, &mut program, &mut computer) } == 0
        || !windows_env::is_64_bit(program, computer)
    {
        return None;
    }
    let process = open(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)?;
    let mut basic = Basic::default();
    let size = std::mem::size_of::<Basic>() as u32;
    let mut filled = 0;
    // SAFETY: the buffer is as long as the call is told.
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_BASIC_INFORMATION,
            (&raw mut basic).cast(),
            size,
            &mut filled,
        )
    };
    if status < 0 || filled != size || basic.pid != u64::from(pid) {
        return None;
    }
    let read = |at: u64, into: &mut [u8]| {
        let mut done = 0;
        // SAFETY: the system checks the address of the other process, and writes at most the
        // length of the buffer here.
        let ok = unsafe {
            ReadProcessMemory(
                process.0,
                at as *const std::ffi::c_void,
                into.as_mut_ptr().cast(),
                into.len(),
                &mut done,
            )
        };
        ok != 0 && done == into.len()
    };
    let wait = || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        is_the_one(&process)
    };
    let found = windows_env::folder_env(basic.peb, &read, wait)?;
    is_the_one(&process).then_some(found)
}

/// Check whether the Go Desktop 2.x Wails single-instance window mutex exists (H1 fallback).
/// Returns `Some(true)` if the mutex exists (or exists with `ERROR_ACCESS_DENIED`),
/// `Some(false)` ONLY when `ERROR_FILE_NOT_FOUND` confirms no 2.x window is open,
/// or `None` on any other error.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_wails_window_mutex_exists() -> Option<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, GetLastError,
    };
    use windows_sys::Win32::System::Threading::OpenMutexW;

    const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
    let wide: Vec<u16> = std::ffi::OsStr::new(WAILS_WINDOW_MUTEX_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe { OpenMutexW(SYNCHRONIZE_ACCESS, 0, wide.as_ptr()) };
    if !h.is_null() {
        unsafe { CloseHandle(h) };
        return Some(true);
    }
    match unsafe { GetLastError() } {
        ERROR_FILE_NOT_FOUND => Some(false),
        ERROR_ACCESS_DENIED => Some(true),
        _ => None,
    }
}

/// `unread` gets the status of a program or a command line that Windows did not give.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_probe_pid(pid: i32, unread: &mut Option<i32>) -> LiveProcessProbe {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    };

    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    const STILL_ACTIVE: u32 = 259;

    let mut has_sync = true;
    let mut handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid as u32,
        )
    };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED {
            has_sync = false;
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
        }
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
    let cmdline = if got_name != 0 && got_times != 0 {
        windows_query_process_command_line(handle)
            .map_err(|status| *unread = Some(status))
            .ok()
    } else {
        // `STATUS_UNSUCCESSFUL`, for any error. "Access denied" is no lasting refusal here: the
        // process is open with the right that both questions need. A test run on Windows got it
        // for the program of our own processes that were just ending, while their start time
        // could still be read.
        const FAILED: i32 = 0xC000_0001_u32 as i32;
        *unread = Some(FAILED);
        None
    };
    // An exited process can still be opened while its parent keeps a handle on it. Asked last,
    // because the process can end between the questions above. Use WaitForSingleObject(0) when
    // SYNCHRONIZE was granted so a process that exited with code 259 (STILL_ACTIVE) is never
    // mistaken for alive.
    let has_exited = if has_sync {
        unsafe { WaitForSingleObject(handle, 0) == WAIT_OBJECT_0 }
    } else {
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        ok != 0 && code != STILL_ACTIVE
    };
    unsafe {
        CloseHandle(handle);
    }
    if has_exited {
        *unread = None;
        return LiveProcessProbe::NotFound;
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
    let argv = cmdline.as_deref().map(parse_windows_command_line);
    let argv_known = argv.is_some();
    let role = {
        let from_cmd = argv
            .as_deref()
            .map(classify_process_argv)
            .unwrap_or(ObservedProcessRole::Unknown);
        if from_cmd != ObservedProcessRole::Unknown {
            from_cmd
        } else {
            resolve_windows_process_role(cmdline.as_deref(), windows_wails_window_mutex_exists())
        }
    };
    let data_dir = argv.as_deref().and_then(extract_process_data_dir);
    let settings_dir_named = argv.as_deref().is_some_and(names_a_settings_folder);
    LiveProcessProbe::Alive(LiveProcessIdentity {
        exe_path,
        create_time_ms,
        deleted_exe: false,
        role,
        argv_known,
        data_dir,
        settings_dir_named,
        env_known: false,
        env_vars: BTreeMap::new(),
        boot_id: None,
        start_ticks: None,
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_process_liveness(pid: i32) -> PidLiveness {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_FAILED,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    let mut has_sync = true;
    let mut handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid as u32,
        )
    };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED {
            has_sync = false;
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
        }
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return classify_windows_liveness_with_wait(Some(err), None, None);
        }
    }
    let wait_res = if has_sync {
        let w = unsafe { WaitForSingleObject(handle, 0) };
        if w == WAIT_FAILED {
            Some(Err(unsafe { GetLastError() }))
        } else {
            Some(Ok(w))
        }
    } else {
        None
    };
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
    classify_windows_liveness_with_wait(None, wait_res, Some(exit_res))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_stop_verified_pid(
    pid: u32,
    expected_exe: &str,
    expected_create_time_ms: i64,
    wait_for_exit: Option<std::time::Duration>,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        TerminateProcess, WaitForSingleObject,
    };

    // Open one handle with QUERY, TERMINATE and SYNCHRONIZE so the verified process
    // instance cannot be swapped by PID reuse before TerminateProcess runs, and so the
    // exit wait observes that same instance.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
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

    let (exe_path, create_time_ms) = match windows_identity_of(handle) {
        Ok(found) => found,
        Err(err) => {
            unsafe { CloseHandle(handle) };
            return Err(format!(
                "failed to verify process identity on handle for pid={pid} (Win32 error {err})"
            ));
        }
    };

    if !crate::takeover::same_path(&exe_path, expected_exe, crate::paths::TargetOs::Windows)
        || create_time_ms != expected_create_time_ms
    {
        unsafe { CloseHandle(handle) };
        return Ok(());
    }

    let rc = unsafe { TerminateProcess(handle, 1) };
    if rc == 0 {
        let term_err = unsafe { GetLastError() };
        // A process that is already exiting refuses termination with ACCESS_DENIED.
        // A zero-wait check on the same verified handle tells an exit from a refusal.
        let exited = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
        unsafe { CloseHandle(handle) };
        if exited {
            return Ok(());
        }
        return Err(format!(
            "TerminateProcess(pid={pid}) failed with Win32 error {term_err}"
        ));
    }
    // TerminateProcess returns before the process has necessarily exited. Wait on
    // the verified handle within the caller's budget before reporting success.
    let Some(timeout) = wait_for_exit else {
        unsafe { CloseHandle(handle) };
        return Ok(());
    };
    let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    let wait = unsafe { WaitForSingleObject(handle, ms) };
    let wait_err = unsafe { GetLastError() };
    unsafe { CloseHandle(handle) };
    classify_windows_exit_wait(wait, wait_err, pid, timeout)
}

/// Classify `WaitForSingleObject` on a terminated process handle: exited, timed out
/// (the termination request succeeded but the process is still there), or failed.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_windows_exit_wait(
    wait: u32,
    last_error: u32,
    pid: u32,
    timeout: std::time::Duration,
) -> Result<(), String> {
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    match wait {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(format!(
            "process pid={pid} was asked to terminate but did not exit within {}ms",
            timeout.as_millis()
        )),
        other => Err(format!(
            "waiting for process pid={pid} to exit failed (wait result {other:#x}, Win32 error {last_error})"
        )),
    }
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

    #[test]
    fn an_exited_process_is_gone_while_its_parent_keeps_the_handle() {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit 3"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        assert_eq!(probe_pid(child.id() as i32), LiveProcessProbe::NotFound);
    }

    /// A child of this test with a known environment.
    #[test]
    fn the_folder_variables_of_a_windows_child_are_read_from_it() {
        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .env_remove(crate::paths::DATA_DIR_ENV)
            .env_remove("HOME")
            .env_remove("XDG_DATA_HOME")
            .env("APPDATA", "C:\\the child\\\u{e4}")
            .env("USERPROFILE", "D:\\its home")
            .env("CASHPILOT_TEST_OTHER", "not kept")
            .spawn()
            .unwrap();
        let pid = child.id();
        let LiveProcessProbe::Alive(id) = probe_pid(pid as i32) else {
            panic!("the child does not run");
        };
        let found = folder_env_of(pid, id.create_time_ms);
        let of_another_start = folder_env_of(pid, id.create_time_ms + 1);
        let sign_in = sign_in_of(pid, id.create_time_ms);
        let sign_in_of_another_start = sign_in_of(pid, id.create_time_ms + 1);
        child.kill().unwrap();
        child.wait().unwrap();
        let expected = [
            ("APPDATA", "C:\\the child\\\u{e4}"),
            ("USERPROFILE", "D:\\its home"),
        ];
        let expected = expected.map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(found, Some(BTreeMap::from(expected)));
        assert_eq!(of_another_start, None);
        // A child belongs to the sign-in of its parent, and the system itself to none of ours.
        assert!(sign_in.is_some());
        assert_eq!(sign_in, own_sign_in());
        assert_eq!(sign_in_of_another_start, None);
        assert_eq!(sign_in_of(4, 0), None);
        // The handle of the parent keeps the ID, and the process has ended.
        assert_eq!(folder_env_of(pid, id.create_time_ms), None);
        // The system itself.
        assert_eq!(folder_env_of(4, 0), None);
    }

    #[test]
    fn h1_windows_probe_reads_own_command_line() {
        let own_pid = std::process::id() as i32;
        let probe = probe_pid(own_pid);
        let LiveProcessProbe::Alive(id) = probe else {
            panic!("expected Alive for own process, got {probe:?}");
        };
        assert!(!id.exe_path.is_empty());
        // The test runner has no `--daemon` flag, so `NtQueryInformationProcess`
        // must classify it as `Window` (not fall back to `Daemon` via the absent
        // Wails mutex when command-line reading breaks; R4-3).
        let own_args: Vec<String> = std::env::args().collect();
        assert_eq!(
            classify_process_argv(&own_args),
            ObservedProcessRole::Window
        );
        assert_eq!(
            id.role,
            ObservedProcessRole::Window,
            "NtQueryInformationProcess(ProcessCommandLineInformation) must classify own process as Window"
        );
    }
}

#[cfg(test)]
mod r4_probe_unit_tests {

    /// Between the look at the process and the signal is nothing else: whoever gets the number of
    /// an ended process during the other question gets no signal.
    #[cfg(unix)]
    #[test]
    fn the_last_question_before_a_signal_is_who_it_is() {
        use super::last_look;
        let has_changed = std::cell::Cell::new(false);
        let leads = || {
            has_changed.set(true);
            true
        };
        assert_eq!(last_look(leads, || Ok(!has_changed.get())), Ok(None));
        assert_eq!(last_look(|| true, || Ok(true)), Ok(Some(true)));
        let unread = || Err("cannot be read".to_owned());
        assert_eq!(last_look(|| true, unread), Err("cannot be read".to_owned()));
    }

    /// Only a process that runs from now on counts as started.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn a_process_that_is_suspended_twice_does_not_run_yet() {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_SUSPENDED, SuspendThread};
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let thread = super::windows_main_thread(child.id());
        let before = thread
            .as_ref()
            .map(|thread| unsafe { SuspendThread(thread.as_raw_handle()) });
        let answers = [(); 3].map(|()| super::windows_resume(child.id()).is_ok());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(before, Ok(1));
        assert_eq!(answers, [false, true, false]);
    }

    /// This test runs in a younger thread than the first one, and there is a still younger one.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn the_first_thread_is_the_oldest_one() {
        use std::os::windows::io::{AsRawHandle, OwnedHandle};
        let id = |thread: &OwnedHandle| unsafe {
            windows_sys::Win32::System::Threading::GetThreadId(thread.as_raw_handle())
        };
        let own = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let (end, ends) = std::sync::mpsc::channel::<()>();
        let younger = std::thread::spawn(move || ends.recv());
        let first = super::windows_main_thread(std::process::id());
        let younger_id =
            unsafe { windows_sys::Win32::System::Threading::GetThreadId(younger.as_raw_handle()) };
        drop(end);
        let _ = younger.join();
        let first = id(&first.unwrap());
        assert!(![0, own, younger_id].contains(&first));
    }

    /// A listed thread can end before it is opened. Only that is left out.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn a_listed_thread_that_has_ended_is_left_out() {
        use super::{windows_main_thread, windows_main_thread_with, windows_open_thread};
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};
        use windows_sys::Win32::System::Threading::{GetCurrentThreadId, GetThreadId};
        let pid = std::process::id();
        let own = unsafe { GetCurrentThreadId() };
        let first = windows_main_thread(pid).unwrap();
        let first = unsafe { GetThreadId(first.as_raw_handle()) };
        // What the system says about a number that no thread has.
        assert_eq!(windows_open_thread(0).unwrap_err(), ERROR_INVALID_PARAMETER);

        let without = |number: u32, error: u32| {
            windows_main_thread_with(pid, move |id| {
                if id == number {
                    Err(error)
                } else {
                    windows_open_thread(id)
                }
            })
            .map(|thread| unsafe { GetThreadId(thread.as_raw_handle()) })
        };
        // This test runs in a younger thread than the first one.
        assert_eq!(without(own, ERROR_INVALID_PARAMETER), Ok(first));
        let next = without(first, ERROR_INVALID_PARAMETER).unwrap();
        assert!(![0, first].contains(&next));
        assert_eq!(
            without(own, ERROR_ACCESS_DENIED).unwrap_err(),
            "a thread of the new process cannot be opened: Win32 error 5"
        );
        let none = windows_main_thread_with(pid, |_| Err(ERROR_INVALID_PARAMETER));
        assert_eq!(
            none.unwrap_err(),
            "the new process does not run: it has no thread"
        );
    }

    /// A question that fails, here because the handle is one of a process, is no end.
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn a_job_that_gives_no_answer_has_not_ended() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let job = std::mem::ManuallyDrop::new(super::NativeJob {
            handle: unsafe { GetCurrentProcess() } as usize,
        });
        assert!(job.terminate().is_err());
        assert!(!job.is_empty());
        assert!(super::NativeJob::new().unwrap().is_empty());
    }

    /// The number was given to another process: that one does not come into the job, and so it
    /// does not end with it.
    #[cfg(windows)]
    #[test]
    fn only_the_process_that_was_noted_comes_into_the_job() {
        use super::{LiveProcessProbe, NativeJob, look_at_pid};
        let mut other = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = other.id();
        let LiveProcessProbe::Alive(id) = look_at_pid(pid as i32) else {
            panic!("it does not run");
        };
        let (exe, start) = (id.exe_path.as_str(), id.create_time_ms);
        for (exe, start) in [(exe, start + 1), (r"C:\other.exe", start)] {
            assert!(NativeJob::of_process(pid, exe, start).unwrap().is_none());
        }
        let job = NativeJob::of_process(pid, exe, start).unwrap().unwrap();
        assert!(!job.is_empty() && other.try_wait().unwrap().is_none());
        job.terminate().unwrap();
        other.wait().unwrap();
        assert!(job.is_empty());
    }
    /// `ssh-agent`, `(sd-pam)` and others hide their path, but not their name.
    #[cfg(unix)]
    #[test]
    fn a_hidden_program_has_the_name_the_kernel_gives() {
        for (comm, cmdline, name) in [
            (&b"(sd-pam)\n"[..], &b"(sd-pam)\0"[..], "(sd-pam)"),
            (b"ssh-agent\n", b"", "ssh-agent"),
            (b"sshd\n", b"sshd: me@pts/0\0", "sshd"),
            // Cut by the kernel: the first argument completes it, or it stays cut.
            (
                b"CashPilot Deskt\n",
                b"/opt/x/CashPilot Desktop\0--daemon\0",
                "CashPilot Desktop",
            ),
            (b"CashPilot Deskt\n", b"", "CashPilot Deskt"),
            (
                b"mattermost-desk\n",
                b"/opt/m/m --path=/x/y\0",
                "mattermost-desk",
            ),
            // A name that the program has changed itself.
            (
                b"worker\n",
                b"/opt/x/CashPilot Desktop\0--daemon\0",
                "CashPilot Desktop",
            ),
            // Cut in the middle of a letter.
            (b"caf\xc3\n", b"", "caf\u{fffd}"),
        ] {
            assert_eq!(
                super::linux_program_name(Some(comm), Some(cmdline)).as_deref(),
                Some(name)
            );
        }
        assert_eq!(super::linux_program_name(None, Some(b"/usr/bin/x\0")), None);
        assert_eq!(super::linux_program_name(Some(b"\n"), None), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_programs_of_other_accounts_are_read_with_their_whole_path() {
        let listed = "    1     0 /sbin/launchd\n  812   501 /Applications/CashPilot Desktop.app/x\n 4711   502 /Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop\nbroken\n";
        assert_eq!(
            super::of_other_accounts(listed, 501),
            [
                (1, "/sbin/launchd".to_owned()),
                (
                    4711,
                    "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop"
                        .to_owned()
                )
            ]
        );
    }

    #[test]
    fn r7_zombie_leader_with_live_threads_is_not_reported_gone() {
        use super::linux_zombie_leader_has_exited;
        // CodeRabbit #1434 process_probe.rs:1082: no readable thread count is not an exit.
        assert_eq!(linux_zombie_leader_has_exited(None, None), None);
        assert_eq!(
            linux_zombie_leader_has_exited(None, Some("Name:\tx\nState:\tZ (zombie)\n")),
            None
        );
        assert_eq!(linux_zombie_leader_has_exited(Some(1), None), Some(true));
        assert_eq!(linux_zombie_leader_has_exited(Some(3), None), Some(false));
        assert_eq!(
            linux_zombie_leader_has_exited(
                None,
                Some("Name:\tx\nState:\tZ (zombie)\nThreads:\t1\n")
            ),
            Some(true)
        );
        assert_eq!(
            linux_zombie_leader_has_exited(
                None,
                Some("Name:\tx\nState:\tZ (zombie)\nThreads:\t3\n")
            ),
            Some(false)
        );
    }
    use super::*;

    /// A `/proc` with one process, 7, that runs `/opt/cashpilot-desktop --daemon`.
    #[cfg(unix)]
    struct FakeProc(tempfile::TempDir);

    #[cfg(unix)]
    impl FakeProc {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("stat"), "btime 1700000000\n").unwrap();
            let one = Self(root);
            std::fs::create_dir(one.dir()).unwrap();
            std::fs::create_dir_all(one.dir().join("task/7")).unwrap();
            one.state("R", 0);
            std::os::unix::fs::symlink("/opt/cashpilot-desktop", one.dir().join("exe")).unwrap();
            one.write("cmdline", "/opt/cashpilot-desktop\0--daemon\0");
            one.write("environ", "HOME=/home/a\0");
            one
        }
        fn dir(&self) -> std::path::PathBuf {
            self.0.path().join("7")
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.dir().join(name), text).unwrap();
        }
        fn state(&self, state: &str, flags: u64) {
            let threads = std::fs::read_dir(self.dir().join("task")).unwrap().count();
            let stat = format!(
                "7 (cash) pilot) {state} 1 7 7 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 {threads} 0 500 0 0\n"
            );
            self.write("stat", &stat);
            self.write("task/7/stat", &stat);
        }
        /// A second thread, with the signals that wait for it.
        fn thread(&self, state: &str, flags: u64, signals: &str) {
            std::fs::create_dir_all(self.dir().join("task/8")).unwrap();
            self.write(
                "task/8/stat",
                &format!("8 (worker) {state} 1 7 7 0 -1 {flags} 0\n"),
            );
            self.write(
                "task/8/status",
                &format!("Name:\tworker\nSigPnd:\t{signals}\n"),
            );
        }
        fn remove(&self, name: &str) {
            std::fs::remove_file(self.dir().join(name)).unwrap();
        }
        /// The answer, with `then` done in the first of at most three waits, and the waits.
        fn probe(&self, then: impl Fn(&Self)) -> (LiveProcessProbe, usize) {
            let mut waits = 0;
            let answer = until_settled(
                |ending| linux_probe_pid(self.0.path(), 7, ending),
                || {
                    if waits == 0 {
                        then(self);
                    }
                    waits += 1;
                    waits < 3
                },
            );
            (answer, waits)
        }
    }

    /// An old version that is just closing must not stop the start of this one: it is gone a
    /// moment later.
    #[cfg(unix)]
    #[test]
    fn a_process_that_is_ending_is_looked_at_again_until_it_is_gone() {
        const ENDING: u64 = 0x4;
        let nothing = |_: &FakeProc| {};
        let zombie = |of: &FakeProc| of.state("Z", ENDING);
        let reaped = |of: &FakeProc| std::fs::remove_dir_all(of.dir()).unwrap();
        // Its program is gone first, and the state still says that it runs.
        for then in [&zombie as &dyn Fn(&FakeProc), &reaped] {
            let of = FakeProc::new();
            of.state("R", ENDING);
            of.remove("exe");
            assert_eq!(of.probe(then), (LiveProcessProbe::NotFound, 1));
            // It ends between two reads: the path is there, and the rest is not.
            let of = FakeProc::new();
            of.state("R", ENDING);
            of.write("cmdline", "");
            of.write("environ", "");
            assert_eq!(of.probe(then), (LiveProcessProbe::NotFound, 1));
            // The arguments were read just before.
            let of = FakeProc::new();
            of.state("R", ENDING);
            of.remove("environ");
            assert_eq!(of.probe(then), (LiveProcessProbe::NotFound, 1));
        }

        // What stays as it is gets the answer that it always got, after all waits.
        let of = FakeProc::new();
        of.state("R", ENDING);
        of.remove("exe");
        let (answer, waits) = of.probe(nothing);
        assert!(
            matches!(answer, LiveProcessProbe::Unreadable { .. }),
            "{answer:?}"
        );
        assert_eq!(waits, 3);

        // No wait for a thread of the kernel, for another error, and for a process that lives
        // without arguments or an environment.
        let kernel = FakeProc::new();
        kernel.state("S", 0x20_0000);
        kernel.remove("exe");
        let denied = FakeProc::new();
        denied.remove("exe");
        denied.write("exe", "not a link");
        for of in [kernel, denied] {
            let (answer, waits) = of.probe(nothing);
            assert!(
                matches!(answer, LiveProcessProbe::Unreadable { .. }),
                "{answer:?}"
            );
            assert_eq!(waits, 0);
        }
        let of = FakeProc::new();
        of.write("cmdline", "");
        of.write("environ", "");
        let (answer, waits) = of.probe(nothing);
        let LiveProcessProbe::Alive(id) = answer else {
            panic!("{answer:?}")
        };
        assert!(!id.argv_known && !id.env_known);
        assert_eq!(waits, 0);
        // An empty environment beside arguments is one that is known.
        let of = FakeProc::new();
        of.write("environ", "");
        let (answer, waits) = of.probe(nothing);
        assert!(
            matches!(&answer, LiveProcessProbe::Alive(id)
                if id.argv_known && id.env_known && id.env_vars.is_empty()),
            "{answer:?}"
        );
        assert_eq!(waits, 0);
    }

    /// The main thread can end alone, and the program lives on in the others. Then there is
    /// nothing to wait for. A program that ends as a whole can look the same for a moment, but
    /// its other threads are ending too.
    #[cfg(unix)]
    #[test]
    fn a_program_whose_main_thread_has_ended_gets_its_answer_at_once() {
        const ENDING: u64 = 0x4;
        const NONE: &str = "0000000000000000";
        const KILL: &str = "0000000000000100";
        for (state, flags, signals, waits) in [
            ("S", 0, NONE, 0),
            ("T", 0, NONE, 0),
            ("S", 0, KILL, 3),
            ("R", 0, NONE, 3),
            ("R", ENDING, NONE, 3),
            ("Z", ENDING, NONE, 3),
        ] {
            for no_program in [true, false] {
                let of = FakeProc::new();
                of.thread(state, flags, signals);
                of.state("Z", ENDING);
                of.write("cmdline", "");
                of.write("environ", "");
                if no_program {
                    of.remove("exe");
                }
                let (answer, waited) = of.probe(|_| {});
                assert_eq!(waited, waits, "{state} {flags} {signals}");
                match answer {
                    LiveProcessProbe::Unreadable { .. } if no_program => {}
                    LiveProcessProbe::Alive(id) if !no_program && !id.argv_known => {}
                    other => panic!("{other:?}"),
                }
            }
        }
    }

    /// "Gone" is what the system says, and not that it could not be asked.
    #[cfg(unix)]
    #[test]
    fn a_process_that_cannot_be_asked_for_is_not_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ending = false;
        assert_eq!(
            linux_probe_pid(tmp.path(), 7, &mut ending),
            LiveProcessProbe::NotFound
        );
        // No folder, so the system answers with another error than "not found".
        let file = tmp.path().join("file");
        std::fs::write(&file, "").unwrap();
        let answer = linux_probe_pid(&file, 7, &mut ending);
        assert!(
            matches!(answer, LiveProcessProbe::Unreadable { .. }),
            "{answer:?}"
        );
        assert!(!ending);
    }

    /// Many programs that never finish ending keep a search waiting for one second in all.
    #[cfg(unix)]
    #[test]
    fn all_questions_of_one_search_share_their_time() {
        let stuck = FakeProc::new();
        stuck.state("D", 0x4);
        stuck.remove("exe");
        let looks = SecondLooks::one_second();
        let looked = std::cell::Cell::new(0);
        for _ in 0..20 {
            let answer = until_settled(
                |ending| {
                    looked.set(looked.get() + 1);
                    linux_probe_pid(stuck.0.path(), 7, ending)
                },
                || looks.wait(),
            );
            assert!(
                matches!(answer, LiveProcessProbe::Unreadable { .. }),
                "{answer:?}"
            );
        }
        // One look each, and one more after every wait of 10 ms. The last wait can be shorter.
        assert!((21..=121).contains(&looked.get()), "{}", looked.get());
        assert!(!looks.wait());
        assert!(!SecondLooks::none().wait());
    }

    /// [`probe_pid`]. On Windows it also notes the status of each look that lacked something.
    fn probe_and_note(pid: i32, unread: &mut Vec<i32>) -> LiveProcessProbe {
        #[cfg(windows)]
        {
            let looks = SecondLooks::one_second();
            until_settled(
                |ending| {
                    let mut why = None;
                    let answer = windows_probe_pid(pid, &mut why);
                    *ending = why.is_some_and(|why| {
                        windows_may_settle(why, windows_is_of_another_account(pid as u32))
                    });
                    unread.extend(why);
                    answer
                },
                || looks.wait(),
            )
        }
        #[cfg(not(windows))]
        {
            let _ = unread;
            probe_pid(pid)
        }
    }

    const PEB: u64 = 0x20_0000;
    const PARAMETERS: u64 = 0x30_0000;
    const ENVIRONMENT: u64 = 0x40_0000;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// The memory of a process with this environment, by address.
    fn memory(environment: &str) -> BTreeMap<u64, Vec<u8>> {
        let block: Vec<u8> = units(environment)
            .iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let mut parameters = vec![0; 0x3F8];
        parameters[0x04..0x08].copy_from_slice(&0x3F8_u32.to_le_bytes());
        parameters[0x80..0x88].copy_from_slice(&ENVIRONMENT.to_le_bytes());
        parameters[0x3F0..].copy_from_slice(&(block.len() as u64).to_le_bytes());
        let mut peb = vec![0; 0x40];
        peb[0x20..0x28].copy_from_slice(&PARAMETERS.to_le_bytes());
        BTreeMap::from([(PEB, peb), (PARAMETERS, parameters), (ENVIRONMENT, block)])
    }

    fn read_from(memory: &BTreeMap<u64, Vec<u8>>, at: u64, into: &mut [u8]) -> bool {
        let part = memory.range(..=at).next_back().and_then(|(start, bytes)| {
            let from = usize::try_from(at - start).ok()?;
            bytes.get(from..from.checked_add(into.len())?)
        });
        part.map(|part| into.copy_from_slice(part)).is_some()
    }

    const FOLDERS: &str = "=C:=C:\\x\0AppData=C:\\Users\\\u{e4}\\Roaming\0OTHER=kept nowhere\0Path=C:\\a;b=c\0USERPROFILE=C:\\Users\\\u{e4}\0\0";

    #[test]
    fn only_the_folder_variables_of_a_windows_process_are_kept() {
        let memory = memory(FOLDERS);
        let read = |at: u64, into: &mut [u8]| read_from(&memory, at, into);
        let found = windows_env::folder_env(PEB, &read, || panic!("nothing changes")).unwrap();
        let expected = [
            ("APPDATA", "C:\\Users\\\u{e4}\\Roaming"),
            ("USERPROFILE", "C:\\Users\\\u{e4}"),
        ];
        let expected = expected.map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(found, BTreeMap::from(expected));
    }

    /// What does not fit is not known, and no address is read that a program cannot have.
    #[test]
    fn a_windows_environment_that_cannot_be_trusted_is_not_known() {
        type Break = fn(&mut BTreeMap<u64, Vec<u8>>);
        fn put(memory: &mut BTreeMap<u64, Vec<u8>>, part: u64, at: usize, bytes: &[u8]) {
            memory.get_mut(&part).unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        }
        let breaks: [(&str, Break); 13] = [
            ("no parameters", |m| put(m, PEB, 0x20, &[0; 8])),
            ("an odd address", |m| {
                put(m, PEB, 0x20, &(PARAMETERS + 1).to_le_bytes())
            }),
            ("an address at the end", |m| {
                put(m, PEB, 0x20, &(u64::MAX - 7).to_le_bytes())
            }),
            ("an address of the system", |m| {
                put(
                    m,
                    PARAMETERS,
                    0x80,
                    &0xFFFF_8000_0000_0000_u64.to_le_bytes(),
                )
            }),
            ("short parameters", |m| {
                put(m, PARAMETERS, 0x04, &0x3F0_u32.to_le_bytes())
            }),
            ("no environment", |m| put(m, PARAMETERS, 0x80, &[0; 8])),
            ("no size", |m| put(m, PARAMETERS, 0x3F0, &[0; 8])),
            ("an odd size", |m| {
                put(m, PARAMETERS, 0x3F0, &9_u64.to_le_bytes())
            }),
            ("a size of more than it has", |m| {
                put(m, PARAMETERS, 0x3F0, &4096_u64.to_le_bytes())
            }),
            ("a size without a limit", |m| {
                put(m, PARAMETERS, 0x3F0, &0x7000_0000_0000_u64.to_le_bytes())
            }),
            // Without the last two units it has no end.
            ("a cut block", |m| {
                let size = m[&ENVIRONMENT].len() as u64 - 4;
                put(m, PARAMETERS, 0x3F0, &size.to_le_bytes());
            }),
            ("no parameters to read", |m| {
                m.remove(&PARAMETERS);
            }),
            ("no block to read", |m| {
                m.remove(&ENVIRONMENT);
            }),
        ];
        for (name, break_it) in breaks {
            let mut memory = memory(FOLDERS);
            break_it(&mut memory);
            let read = |at: u64, into: &mut [u8]| {
                assert!((0x1_0000..0x7FFF_FFFF_0000).contains(&at), "{name}: {at:x}");
                assert!(into.len() <= 1024 * 1024, "{name}: {}", into.len());
                let align = if into.len() <= 8 { into.len() } else { 2 };
                assert!(at.is_multiple_of(align as u64), "{name}: {at:x}");
                read_from(&memory, at, into)
            };
            assert_eq!(windows_env::folder_env(PEB, &read, || true), None, "{name}");
        }
    }

    /// The same process after Windows moved its environment.
    fn moved(environment: &str) -> BTreeMap<u64, Vec<u8>> {
        const TO: u64 = ENVIRONMENT + 0x10_0000;
        let mut memory = memory(environment);
        let block = memory[&ENVIRONMENT].clone();
        memory.insert(TO, block);
        memory.get_mut(&PARAMETERS).unwrap()[0x80..0x88].copy_from_slice(&TO.to_le_bytes());
        memory
    }

    /// What is found when each reading sees the next one of `states`, over and over, and how many
    /// readings and waits it took. No more is waited for after `waits`.
    fn read_while_it_starts(
        states: &[&BTreeMap<u64, Vec<u8>>],
        waits: usize,
    ) -> (Option<String>, usize, usize) {
        let (readings, waited) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let read = |at: u64, into: &mut [u8]| {
            // Each reading begins there.
            readings.set(readings.get() + usize::from(at == PEB + 0x20));
            read_from(states[(readings.get() - 1) % states.len()], at, into)
        };
        let found = windows_env::folder_env(PEB, &read, || {
            waited.set(waited.get() + 1);
            waited.get() <= waits
        });
        let folder = found.map(|vars| vars["APPDATA"].clone());
        (folder, readings.get(), waited.get())
    }

    #[test]
    fn a_windows_environment_is_read_again_while_the_program_starts() {
        const MOST: usize = windows_env::MOST_READINGS;
        let [one, two] = ["C:\\one", "C:\\two"].map(|at| format!("APPDATA={at}\0\0"));
        let (old, new) = (memory(&one), moved(&one));
        let (other, other_moved) = (memory(&two), moved(&two));
        let mut not_filled = memory(&one);
        not_filled.get_mut(&PEB).unwrap().fill(0);
        let mut cut = memory(&one);
        cut.remove(&PARAMETERS);
        let found = |states: &[_]| read_while_it_starts(states, usize::MAX);
        let is = |folder: &str, readings, waits| (Some(folder.to_owned()), readings, waits);

        assert_eq!(found(&[&old]), is("C:\\one", 2, 0));
        assert_eq!(found(&[&old, &new, &new]), is("C:\\one", 3, 1), "moved");
        for failed in [&not_filled, &cut] {
            assert_eq!(found(&[failed, &old, &old]), is("C:\\one", 3, 1));
            assert_eq!(found(&[&old, failed, &new, &new]), is("C:\\one", 4, 1));
            // The one before a failed reading does not count any more.
            let states = [&old, failed, &old, &other, &other];
            assert_eq!(found(&states), is("C:\\two", 5, 2));
        }
        // Another folder: the one that stays, and never a part of each.
        assert_eq!(found(&[&old, &other, &other]), is("C:\\two", 3, 1));
        let states = [&old, &other, &other_moved, &other_moved];
        assert_eq!(found(&states), is("C:\\two", 4, 2));

        assert_eq!(found(&[&old, &new]), (None, MOST, MOST - 2), "always moves");
        assert_eq!(found(&[&old, &other]), (None, MOST, MOST - 2));
        assert_eq!(found(&[&not_filled]), (None, MOST, MOST - 1));
        // The process has ended.
        assert_eq!(read_while_it_starts(&[&not_filled], 0), (None, 1, 1));
        assert_eq!(read_while_it_starts(&[&old, &new], 1), (None, 3, 2));
    }

    #[test]
    fn only_a_64_bit_program_of_a_known_computer_is_read() {
        let (x86, arm, x64, arm64) = (0x014C, 0x01C4, 0x8664, 0xAA64);
        assert!(windows_env::is_64_bit(0, x64));
        assert!(windows_env::is_64_bit(0, arm64));
        for (program, computer) in [
            (x86, x64),
            (x86, arm64),
            (arm, arm64),
            (x64, arm64),
            (0, x86),
            (0, 0),
        ] {
            assert!(!windows_env::is_64_bit(program, computer), "{program:x}");
        }
    }

    #[test]
    fn a_windows_block_says_one_thing_about_a_folder_or_nothing() {
        let read = |block: &str| windows_env::variables(&units(block));
        assert_eq!(read("\0"), Some(BTreeMap::new()));
        assert_eq!(
            read("A=1\0\0appdata=C:\\after the end\0\0"),
            Some(BTreeMap::new())
        );
        assert!(read("APPDATA=C:\\a\0appdata=C:\\a\0\0").is_some());
        assert_eq!(read("APPDATA=C:\\a\0appdata=C:\\b\0\0"), None);
        assert_eq!(read("APPDATA=C:\\a\0broken\0\0"), None);
        assert_eq!(read(""), None);
        // Half of a letter: the folder is not that text.
        let mut half = units("APPDATA=C:\\");
        half.extend([0xD83D, 0, 0]);
        assert_eq!(windows_env::variables(&half), None);
    }

    /// Nothing waits for an answer that Windows refuses, and for the processes of the system.
    #[test]
    fn windows_looks_again_only_at_what_can_settle() {
        const ENDS: i32 = 0xC000_010A_u32 as i32;
        const OLD_WINDOWS: i32 = 0xC000_0003_u32 as i32;
        for (status, of_another_account, again) in [
            (ENDS, Some(false), true),
            (ENDS, None, true),
            (0, Some(false), true),
            (ENDS, Some(true), false),
            (0, Some(true), false),
            (WINDOWS_ACCESS_DENIED, Some(false), false),
            (OLD_WINDOWS, Some(false), false),
        ] {
            assert_eq!(
                windows_may_settle(status, of_another_account),
                again,
                "{status:x} {of_another_account:?}"
            );
        }
    }

    /// Start a program and look at it until it is gone, or until an answer lacks what the
    /// system gives.
    fn follow_to_the_end(command: &mut std::process::Command) -> LiveProcessProbe {
        const MARK: (&str, &str) = ("XDG_DATA_HOME", "/the/child");
        let mut child = command.env(MARK.0, MARK.1).spawn().unwrap();
        let pid = child.id() as i32;
        let start = std::time::Instant::now();
        // On Linux a start can return while the child is still a copy of this program, and a
        // new program shows neither arguments nor environment for a moment. The mark says
        // that both are over.
        let mut has_started = !cfg!(target_os = "linux");
        let mut unread = Vec::new();
        let answer = loop {
            match probe_and_note(pid, &mut unread) {
                LiveProcessProbe::Alive(id)
                    if start.elapsed() < std::time::Duration::from_secs(20) =>
                {
                    let known = id.argv_known && (cfg!(windows) || id.env_known);
                    if has_started && !known {
                        eprintln!("looks without an answer, and their status: {unread:x?}");
                        break LiveProcessProbe::Alive(id);
                    }
                    has_started |= id.env_vars.get(MARK.0).is_some_and(|v| v == MARK.1);
                }
                answer => break answer,
            }
        };
        assert!(child.wait().unwrap().success());
        answer
    }

    /// The program of the next test. It does nothing when it runs as a test.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_with_threads() {
        if std::env::var_os("CASHPILOT_TEST_THREADS").is_some() {
            for _ in 0..16 {
                std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_secs(60)));
            }
            std::process::exit(0);
        }
    }

    /// The main thread of a program that ends is often gone before the others.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_with_threads_is_never_unreadable_while_it_ends() {
        for _ in 0..200 {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "process_probe::r4_probe_unit_tests::a_program_with_threads",
                ])
                .env("CASHPILOT_TEST_THREADS", "1")
                .stdout(std::process::Stdio::null());
            assert_eq!(follow_to_the_end(&mut command), LiveProcessProbe::NotFound);
        }
    }

    /// Real programs that end while they are looked at. Nobody has collected their exit yet,
    /// so the system still lists them.
    #[test]
    fn a_short_program_is_never_unreadable_while_it_ends() {
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| {
                    for _ in 0..60 {
                        let mut command = if cfg!(windows) {
                            let mut cmd = std::process::Command::new("cmd.exe");
                            cmd.args(["/C", "exit"]);
                            cmd
                        } else {
                            std::process::Command::new("true")
                        };
                        assert_eq!(follow_to_the_end(&mut command), LiveProcessProbe::NotFound);
                    }
                });
            }
        });
    }

    /// CodeRabbit #1446 4949085597: a successful termination request is not an
    /// exit. Timeout and failure are reported separately from success.
    #[test]
    fn r7_windows_exit_wait_reports_timeout_separately() {
        let t = std::time::Duration::from_millis(1500);
        assert!(classify_windows_exit_wait(0, 0, 7, t).is_ok());
        let timeout = classify_windows_exit_wait(258, 0, 7, t).unwrap_err();
        assert!(timeout.contains("did not exit within 1500ms"), "{timeout}");
        let failed = classify_windows_exit_wait(u32::MAX, 6, 7, t).unwrap_err();
        assert!(failed.contains("Win32 error 6"), "{failed}");
        assert!(!failed.contains("did not exit"), "{failed}");
    }

    /// CodeRabbit #1446 4949103142: stopping an unreaped child must succeed once it
    /// exits. The verified stop waits on the pidfd it signalled, so the zombie (whose
    /// `exe` link is gone and whose start time still matches) counts as exited.
    #[cfg(target_os = "linux")]
    #[test]
    fn r7_linux_verified_stop_waits_for_exit_of_unreaped_child() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        // A start can return a moment before the child shows its own program.
        let LiveProcessProbe::Alive(this) = probe_pid(std::process::id() as i32) else {
            panic!("this program must be readable");
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let id = loop {
            match probe_pid(pid) {
                LiveProcessProbe::Alive(id)
                    if id.exe_path == this.exe_path && std::time::Instant::now() < until =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                LiveProcessProbe::Alive(id) => break id,
                other => panic!("child must be alive: {other:?}"),
            }
        };
        let start = std::time::Instant::now();
        stop_verified_pid(
            pid,
            &id.exe_path,
            id.create_time_ms,
            std::time::Duration::from_secs(10),
        )
        .expect("the verified stop succeeds once the child exits, before it is reaped");
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // Not reaped yet: the exit was observed without the parent's wait.
        assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    /// Linux: the verified stop returns only after the signalled process has exited,
    /// not as soon as the signal is sent.
    #[cfg(target_os = "linux")]
    #[test]
    fn r7_linux_verified_stop_returns_only_after_the_process_exits() {
        struct ChildGuard(Option<std::process::Child>);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                if let Some(mut c) = self.0.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
        // The shell needs about a second to exit after SIGTERM.
        let child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("trap 'sleep 1; exit 0' TERM; while :; do sleep 0.05; done")
            .spawn()
            .unwrap();
        let mut guard = ChildGuard(Some(child));
        let pid = guard.0.as_ref().unwrap().id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(200));
        let id = match probe_pid(pid) {
            LiveProcessProbe::Alive(id) => id,
            other => panic!("child must be alive: {other:?}"),
        };
        stop_verified_pid(
            pid,
            &id.exe_path,
            id.create_time_ms,
            std::time::Duration::from_secs(10),
        )
        .expect("the verified stop succeeds once the child exits");
        // The child has exited (a zombie until reaped) by the time stop returns.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let state = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        assert_eq!(
            state, "Z",
            "stop returned while the process was still running"
        );
        if let Some(mut c) = guard.0.take() {
            let _ = c.wait();
        }
    }

    /// Windows: the verified stop returns only after the process has exited.
    #[cfg(target_os = "windows")]
    #[test]
    fn r7_windows_verified_stop_returns_after_exit() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/C", "ping -n 60 127.0.0.1 > NUL"])
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let id = match probe_pid(pid) {
            LiveProcessProbe::Alive(id) => id,
            other => panic!("child must be alive: {other:?}"),
        };
        stop_verified_pid(
            pid,
            &id.exe_path,
            id.create_time_ms,
            std::time::Duration::from_secs(10),
        )
        .expect("verified stop");
        assert!(
            child.try_wait().unwrap().is_some(),
            "the process must already have exited when the stop returns"
        );
    }

    #[test]
    fn h1_windows_cmdline_and_wails_mutex_fallback() {
        // Quoted path with spaces + --daemon -> Daemon directly from command line.
        assert_eq!(
            resolve_windows_process_role(
                Some(r#""C:\Program Files\CashPilot\CashPilot.exe" --daemon"#),
                Some(true),
            ),
            ObservedProcessRole::Daemon
        );
        // Window command line stays Window even if mutex check says absent.
        assert_eq!(
            resolve_windows_process_role(
                Some(r#""C:\Program Files\CashPilot\CashPilot.exe""#),
                Some(false),
            ),
            ObservedProcessRole::Window
        );
        // Command line unavailable + Wails window mutex confirmed absent -> Daemon fallback.
        assert_eq!(
            resolve_windows_process_role(None, Some(false)),
            ObservedProcessRole::Daemon
        );
        // Command line unavailable + Wails window mutex present or indeterminate -> Unknown (fail closed).
        assert_eq!(
            resolve_windows_process_role(None, Some(true)),
            ObservedProcessRole::Unknown
        );
        assert_eq!(
            resolve_windows_process_role(None, None),
            ObservedProcessRole::Unknown
        );
    }

    #[test]
    fn l5_macos_procargs2_rejects_truncated_last_string_without_nul() {
        // Valid buffer: argc=2, exec="/bin/sh\0", padding "\0\0", argv0="CashPilot\0", argv1="--daemon\0".
        let mut valid = Vec::new();
        valid.extend_from_slice(&2i32.to_ne_bytes());
        valid.extend_from_slice(b"/bin/sh\0\0\0CashPilot\0--daemon\0");
        assert_eq!(
            parse_macos_procargs2(&valid),
            Some(vec!["CashPilot".to_owned(), "--daemon".to_owned()])
        );

        // Truncated last argv string (missing trailing NUL) must return None -> Unknown.
        let truncated = &valid[..valid.len() - 1];
        assert_eq!(
            parse_macos_procargs2(truncated),
            None,
            "truncated last KERN_PROCARGS2 string without NUL must be rejected"
        );

        assert_eq!(macos_start_path(&valid).as_deref(), Some("/bin/sh"));
        for without_a_path in [&valid[..11], &valid[..4], &[], b"\x01\0\0\0\0/bin/sh\0"] {
            assert_eq!(macos_start_path(without_a_path), None, "{without_a_path:?}");
        }
    }

    #[test]
    fn n1_gap3_windows_exit_259_uses_handle_wait_state() {
        // Exited with code 259 (STILL_ACTIVE), WaitForSingleObject == WAIT_OBJECT_0 (0) => NotFound!
        assert_eq!(
            classify_windows_liveness_with_wait(None, Some(Ok(0)), Some(Ok(259))),
            PidLiveness::NotFound
        );
        // Still running, WaitForSingleObject == WAIT_TIMEOUT (258) => Alive!
        assert_eq!(
            classify_windows_liveness_with_wait(None, Some(Ok(258)), Some(Ok(259))),
            PidLiveness::Alive
        );
        // No SYNCHRONIZE handle check + code 259 => Unknown (never blindly Alive!).
        assert!(matches!(
            classify_windows_liveness_with_wait(None, None, Some(Ok(259))),
            PidLiveness::Unknown(_)
        ));
        // No SYNCHRONIZE + non-259 exit code => NotFound.
        assert_eq!(
            classify_windows_liveness_with_wait(None, None, Some(Ok(0))),
            PidLiveness::NotFound
        );
        // OpenProcess ERROR_INVALID_PARAMETER => NotFound; ERROR_ACCESS_DENIED => Unknown.
        assert_eq!(
            classify_windows_liveness_with_wait(Some(87), None, None),
            PidLiveness::NotFound
        );
        assert!(matches!(
            classify_windows_liveness_with_wait(Some(5), None, None),
            PidLiveness::Unknown(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn n1_gap4_linux_boot_id_and_start_ticks_survive_wall_clock_change() {
        let fake = FakeProc::new();
        let boot_dir = fake.0.path().join("sys/kernel/random");
        std::fs::create_dir_all(&boot_dir).unwrap();
        std::fs::write(
            boot_dir.join("boot_id"),
            "11111111-2222-3333-4444-555555555555\n",
        )
        .unwrap();

        let mut ending = false;
        let LiveProcessProbe::Alive(before) = linux_probe_pid(fake.0.path(), 7, &mut ending) else {
            panic!("expected Alive before clock jump");
        };
        assert_eq!(
            before.boot_id.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(before.start_ticks, Some(500));

        // Simulate NTP / manual wall-clock jump of +1 hour: /proc/stat btime moves!
        std::fs::write(fake.0.path().join("stat"), "btime 1700003600\n").unwrap();
        let LiveProcessProbe::Alive(after) = linux_probe_pid(fake.0.path(), 7, &mut ending) else {
            panic!("expected Alive after clock jump");
        };
        assert_ne!(
            before.create_time_ms, after.create_time_ms,
            "wall-clock create_time_ms shifts when btime moves"
        );
        assert_eq!(
            linux_same_boot_ticks(
                before.boot_id.as_deref().unwrap(),
                before.start_ticks.unwrap(),
                after.boot_id.as_deref(),
                after.start_ticks,
            ),
            Some(true),
            "boot_id + start_ticks must still match after wall-clock jump"
        );

        // Simulate a reboot (different boot_id, same pid and same start_ticks).
        std::fs::write(
            boot_dir.join("boot_id"),
            "99999999-8888-7777-6666-555555555555\n",
        )
        .unwrap();
        let LiveProcessProbe::Alive(after_reboot) = linux_probe_pid(fake.0.path(), 7, &mut ending)
        else {
            panic!("expected Alive after reboot");
        };
        assert_eq!(
            linux_same_boot_ticks(
                before.boot_id.as_deref().unwrap(),
                before.start_ticks.unwrap(),
                after_reboot.boot_id.as_deref(),
                after_reboot.start_ticks,
            ),
            Some(false),
            "different boot_id must not match even with identical start_ticks"
        );
    }

    #[test]
    fn n1_minor16_native_gate_classified_as_other_not_window() {
        assert_eq!(
            classify_process_argv(&["CashPilot", "--native-gate"]),
            ObservedProcessRole::Other
        );
        assert_eq!(
            classify_process_argv(&["CashPilot.exe", "-native-gate"]),
            ObservedProcessRole::Other
        );
    }
}
