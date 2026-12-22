//! Guided Windows setup resume across restarts and sign-outs (R33, `SetupResume`).
//!
//! Ported from Go `internal/setupresume/resume.go:1-172`,
//! `internal/setupresume/runonce_windows.go:1-58`,
//! `internal/setupresume/runonce_other.go:1-9`, and
//! `internal/config/config.go:209-224`.

use crate::time_util::parse_rfc3339_nano;
pub use cashpilot_desktop_runtime::config::SetupJournal;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Command-line flag RunOnce passes: `--resume-setup`.
pub const FLAG: &str = "resume-setup";

/// Guided setup flow identifier for the Docker checklist.
pub const FLOW_DOCKER: &str = "docker";

/// Values of `SetupJournal.finish` (Go `internal/setupresume/resume.go:27-30`).
pub const FINISH_RESTART: &str = "restart";
pub const FINISH_SIGNOUT: &str = "signout";

/// Signed-in user's RunOnce registry key under `HKCU`.
pub const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";

/// RunOnce value name. The leading `!` makes Windows delete it only after the
/// command ran, so a failed start keeps it for the next sign-in.
pub const VALUE_NAME: &str = "!CashPilotResumeSetup";

/// Longest command line a RunOnce value may hold (UTF-16 units).
pub const MAX_COMMAND: usize = 260;

/// Values of `SetupResumeView.restarted` (Go `internal/setupresume/resume.go:45-49`).
pub const RESTARTED_YES: &str = "yes";
pub const RESTARTED_NO: &str = "no";
pub const RESTARTED_UNKNOWN: &str = "unknown";

/// 1 second slack absorbs rounding between two readings of one boot time
/// (Go `internal/setupresume/resume.go:154`).
const BOOT_SLACK_NANOS: i128 = 1_000_000_000;

/// View returned by `SetupResume` (Go `setupresume.View`, `internal/setupresume/resume.go:94-118`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupResumeView {
    pub active: bool,
    pub flow: String,
    pub step: String,
    pub restarted: String,
    pub exe_moved: bool,
    pub attempts: i32,
    pub from_run_once: bool,
    pub finish: String,
    pub signed_in: bool,
    #[serde(skip)]
    pub rearm: bool,
}

fn is_windows_abs(exe: &str) -> bool {
    let b = exe.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        return true;
    }
    b.len() >= 2 && b[0] == b'\\' && b[1] == b'\\'
}

/// Build the RunOnce command line for `exe`: `"<exe>" --resume-setup`
/// (Go `setupresume.Command`, `internal/setupresume/resume.go:56-68`), then
/// `--data-dir "<data_dir>"` when the app serves a chosen folder: the setup journal is
/// in that folder, so the app must reopen on it. The length limit covers the whole
/// command. A folder that cannot be passed on exactly is refused, never left out.
pub fn command(exe: &str, data_dir: Option<&Path>) -> Result<String, String> {
    if !is_windows_abs(exe) {
        return Err(format!("{exe:?} is not an absolute Windows path"));
    }
    if exe.chars().any(|c| matches!(c, '"' | '\r' | '\n' | '\0')) {
        return Err("the app's path holds a quote or a line break".to_owned());
    }
    let mut cmd = format!("\"{exe}\" --{FLAG}");
    if let Some(dir) = data_dir {
        let Some(text) = dir.to_str() else {
            return Err(format!("the data folder {dir:?} is not valid Unicode"));
        };
        let drive_path = text.replace('/', "\\");
        if !is_windows_abs(&drive_path) {
            return Err(format!(
                "the data folder {text:?} is not an absolute Windows path"
            ));
        }
        if text.chars().any(|c| matches!(c, '"' | '\r' | '\n' | '\0')) {
            return Err("the data folder's path holds a quote or a line break".to_owned());
        }
        // Backslashes before a closing quote are read as escapes, so they are doubled.
        let trailing = text.len() - text.trim_end_matches('\\').len();
        let escape = "\\".repeat(trailing);
        cmd.push_str(&format!(" --data-dir \"{text}{escape}\""));
    }
    let utf16_len = cmd.encode_utf16().count();
    if utf16_len > MAX_COMMAND {
        return Err(format!(
            "the command is {utf16_len} characters long; RunOnce takes at most {MAX_COMMAND}"
        ));
    }
    Ok(cmd)
}

/// Whether `args` contains `--resume-setup` or `-resume-setup`
/// (Go `setupresume.HasFlag`, `internal/setupresume/resume.go:72-79`).
pub fn has_flag<S: AsRef<str>>(args: &[S]) -> bool {
    let double = format!("--{FLAG}");
    let single = format!("-{FLAG}");
    args.iter().any(|a| {
        let s = a.as_ref();
        s == double || s == single
    })
}

/// Build the next journal entry before a restart or sign-out
/// (Go `setupresume.Next`, `internal/setupresume/resume.go:84-90`).
pub fn next(
    prev: Option<&SetupJournal>,
    flow: &str,
    step: &str,
    boot_now: &str,
    exe: &str,
) -> SetupJournal {
    let attempts = match prev {
        Some(p) if p.flow == flow && p.step == step => p.attempts + 1,
        _ => 1,
    };
    SetupJournal {
        flow: flow.to_owned(),
        step: step.to_owned(),
        boot_time_before: boot_now.to_owned(),
        exe_path: exe.to_owned(),
        attempts,
        finish: String::new(),
    }
}

/// Decide on startup whether to land on the checklist and what the restart/sign-out did
/// (Go `setupresume.Decide`, `internal/setupresume/resume.go:124-151`).
///
/// `flag` is a request to open the checklist, which any launch can carry. It does not
/// prove that a pending sign-out happened: only a session token that carries the group
/// (`token_has_group`) does. Until then RunOnce stays armed for the next sign-in.
pub fn decide<F>(
    journal: Option<&SetupJournal>,
    boot_now: &str,
    flag: bool,
    token_has_group: bool,
    exists: Option<F>,
) -> SetupResumeView
where
    F: Fn(&str) -> bool,
{
    let Some(j) = journal else {
        if !flag {
            return SetupResumeView::default();
        }
        return SetupResumeView {
            active: true,
            flow: FLOW_DOCKER.to_owned(),
            restarted: RESTARTED_UNKNOWN.to_owned(),
            from_run_once: true,
            ..SetupResumeView::default()
        };
    };
    let finish = if j.finish == FINISH_SIGNOUT {
        FINISH_SIGNOUT
    } else {
        FINISH_RESTART
    };
    let restarted_val = restarted(&j.boot_time_before, boot_now);
    let exe_moved = !j.exe_path.is_empty() && exists.as_ref().is_some_and(|f| !f(&j.exe_path));
    let signed_in = finish == FINISH_SIGNOUT && restarted_val == RESTARTED_NO && token_has_group;
    let rearm = restarted_val == RESTARTED_NO && !signed_in;
    SetupResumeView {
        active: true,
        flow: j.flow.clone(),
        step: j.step.clone(),
        restarted: restarted_val.to_owned(),
        exe_moved,
        attempts: j.attempts,
        from_run_once: flag,
        finish: finish.to_owned(),
        signed_in,
        rearm,
    }
}

/// Compare two RFC 3339 boot times (Go `setupresume.restarted`,
/// `internal/setupresume/resume.go:158-172`).
pub fn restarted(before: &str, now: &str) -> &'static str {
    let (Some(b), Some(n)) = (parse_rfc3339_nano(before), parse_rfc3339_nano(now)) else {
        return RESTARTED_UNKNOWN;
    };
    let d = n.0 - b.0;
    if d < -BOOT_SLACK_NANOS {
        RESTARTED_UNKNOWN
    } else if d <= BOOT_SLACK_NANOS {
        RESTARTED_NO
    } else {
        RESTARTED_YES
    }
}

/// Abstraction over Windows `HKCU\...\RunOnce` so tests run on every OS without
/// mutating the real registry.
pub trait RunOnceStore: Send + Sync {
    /// Reopen `exe` on the checklist at the next sign-in, on `data_dir` when the app
    /// serves a chosen folder.
    fn arm(&self, exe: &str, data_dir: Option<&Path>) -> Result<(), String>;
    fn disarm(&self) -> Result<(), String>;
}

/// No-op RunOnce store for non-Windows hosts (Go `internal/setupresume/runonce_other.go`).
#[derive(Debug, Default)]
pub struct NoopRunOnceStore;

impl RunOnceStore for NoopRunOnceStore {
    fn arm(&self, _exe: &str, _data_dir: Option<&Path>) -> Result<(), String> {
        Ok(())
    }

    fn disarm(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Real Windows `HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce` store
/// (Go `internal/setupresume/runonce_windows.go:16-58`).
#[cfg(windows)]
#[allow(unsafe_code)]
#[derive(Debug, Default)]
pub struct RegistryRunOnceStore;

#[cfg(windows)]
#[allow(unsafe_code)]
impl RunOnceStore for RegistryRunOnceStore {
    fn arm(&self, exe: &str, data_dir: Option<&Path>) -> Result<(), String> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
            RegCreateKeyExW, RegSetValueExW,
        };

        let cmd = command(exe, data_dir)?;
        if let Err(err) = std::fs::metadata(exe) {
            return Err(format!("the app is not at {exe}: {err}"));
        }
        let subkey: Vec<u16> = OsStr::new(RUN_ONCE_KEY)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let name: Vec<u16> = OsStr::new(VALUE_NAME)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let value: Vec<u16> = OsStr::new(&cmd).encode_wide().chain(Some(0)).collect();

        let mut hkey: HKEY = ptr::null_mut();
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                ptr::null(),
                &mut hkey,
                ptr::null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW failed with error {rc}"));
        }
        let set_rc = unsafe {
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr() as *const u8,
                (value.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if set_rc != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW failed with error {set_rc}"));
        }
        Ok(())
    }

    fn disarm(&self) -> Result<(), String> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
        };

        let subkey: Vec<u16> = OsStr::new(RUN_ONCE_KEY)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let name: Vec<u16> = OsStr::new(VALUE_NAME)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut hkey: HKEY = ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed with error {rc}"));
        }
        let del_rc = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
        unsafe { RegCloseKey(hkey) };
        if del_rc != ERROR_SUCCESS && del_rc != ERROR_FILE_NOT_FOUND {
            return Err(format!("RegDeleteValueW failed with error {del_rc}"));
        }
        Ok(())
    }
}

/// Return the default OS RunOnce store (`RegistryRunOnceStore` on Windows,
/// `NoopRunOnceStore` elsewhere).
pub fn system_run_once_store() -> Box<dyn RunOnceStore> {
    #[cfg(windows)]
    {
        Box::new(RegistryRunOnceStore)
    }
    #[cfg(not(windows))]
    {
        Box::new(NoopRunOnceStore)
    }
}

/// In-memory fake [`RunOnceStore`] for cross-OS tests (mirrors Go `fakeRunOnce`
/// in `docker_guide_test.go:24-67`).
#[derive(Debug, Default)]
pub struct FakeRunOnceStore {
    inner: Mutex<FakeRunOnceState>,
}

#[derive(Debug, Default, Clone)]
pub struct FakeRunOnceState {
    pub armed: String,
    pub armed_data_dir: Option<PathBuf>,
    pub arms: usize,
    pub disarms: usize,
    pub arm_error: Option<String>,
    pub disarm_error: Option<String>,
}

impl FakeRunOnceStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_arm_error(&self, err: Option<String>) {
        self.inner.lock().unwrap().arm_error = err;
    }

    pub fn set_disarm_error(&self, err: Option<String>) {
        self.inner.lock().unwrap().disarm_error = err;
    }

    pub fn state(&self) -> FakeRunOnceState {
        self.inner.lock().unwrap().clone()
    }
}

impl RunOnceStore for FakeRunOnceStore {
    fn arm(&self, exe: &str, data_dir: Option<&Path>) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.arms += 1;
        if let Some(err) = st.arm_error.clone() {
            return Err(err);
        }
        st.armed = exe.to_owned();
        st.armed_data_dir = data_dir.map(Path::to_path_buf);
        Ok(())
    }

    fn disarm(&self) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.disarms += 1;
        if let Some(err) = st.disarm_error.clone() {
            return Err(err);
        }
        st.armed.clear();
        st.armed_data_dir = None;
        Ok(())
    }
}
