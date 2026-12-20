//! Windows setup action runner trait, cross-OS fake, and `#[cfg(windows)]`
//! system implementation (Go `docker_setup.go:49-57`, `docker_setup_windows.go:17-88`,
//! `docker_setup_other.go:11-26`, `docker_guide_windows.go:18-77`,
//! `docker_guide_other.go:7-15`).

use crate::elevated::{CommandError, ElevatedResult};
use crate::engine_local::{PipePingResult, probe_docker_desktop_pipes};
use crate::engine_state::{REASON_RUNNING, REASON_WINDOWS_CONTAINERS};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Error returned by Windows-only actions on other operating systems
/// (Go `errWindowsOnly`, `docker_guide.go:26`).
pub const ERR_WINDOWS_ONLY: &str = "this step exists only on Windows";

/// Error when `DockerCli.exe` is not next to `Docker Desktop.exe`
/// (Go `errDockerCliMissing`, `docker_setup.go:67`).
pub const ERR_DOCKER_CLI_MISSING: &str = "DockerCli.exe is not next to Docker Desktop";

/// Outcome of running an elevated or user setup action, carrying whether the
/// caller's timeout fired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub result: Result<ElevatedResult, CommandError>,
    pub timed_out: bool,
}

impl RunOutcome {
    pub fn ok(res: ElevatedResult) -> Self {
        Self {
            result: Ok(res),
            timed_out: false,
        }
    }

    pub fn err(err: CommandError) -> Self {
        Self {
            result: Err(err),
            timed_out: false,
        }
    }

    pub fn timeout(err: CommandError) -> Self {
        Self {
            result: Err(err),
            timed_out: true,
        }
    }
}

/// Abstraction over Windows setup mutations and launchers so every binding
/// (R26–R32) tests deterministically on macOS, Linux, and Windows.
pub trait SetupRunner: Send + Sync {
    /// Whether this OS supports firmware restart / RunOnce reopening
    /// (Go `firmwareRestartSupported`, `docker_guide_windows.go:18` / `docker_guide_other.go:7`).
    fn firmware_restart_supported(&self) -> bool;

    /// Run an admin PowerShell script with `$CashPilotUserSid` prepended
    /// (Go `setupRunner.elevated`, `docker_setup_windows.go:29-31`).
    fn elevated(&self, script: &str, timeout: Duration) -> RunOutcome;

    /// Open a visible PowerShell window running winget for Docker Desktop
    /// (Go `setupRunner.installDocker`, `docker_setup_windows.go:36-47`).
    fn install_docker(&self, timeout: Duration) -> RunOutcome;

    /// Run `DockerCli.exe -SwitchLinuxEngine` hidden as the user
    /// (Go `setupRunner.switchToLinux`, `docker_setup_windows.go:52-64`).
    fn switch_to_linux(&self, timeout: Duration) -> RunOutcome;

    /// `shutdown.exe /r /t 0` (Go `setupRunner.restart`, `docker_setup_windows.go:69-77`).
    fn restart(&self) -> Result<(), String>;

    /// `shutdown.exe /l` (Go `setupRunner.signOut`, `docker_setup_windows.go:80-88`).
    fn sign_out(&self) -> Result<(), String>;

    /// Launch `Docker Desktop.exe` as the user (Go `launchDockerDesktop`,
    /// `docker_guide_windows.go:41-51`), formatting errors in `locale` (m3).
    fn launch_docker_desktop(&self, locale: &str) -> Result<(), String>;

    /// Check only Docker Desktop's local named pipes via HTTP `GET /_ping`
    /// (M2, Go `dockerDesktopEngineReady`, `docker_guide_windows.go:53-56`).
    fn docker_desktop_engine_ready(&self) -> bool;

    /// Open `ms-settings:windowsupdate` (Go `openWindowsUpdate`,
    /// `docker_guide_windows.go:59-63`).
    fn open_windows_update(&self) -> Result<(), String>;

    /// `shutdown.exe /r /fw /t 0` (Go `restartIntoFirmware`,
    /// `docker_guide_windows.go:69-77`).
    fn restart_into_firmware(&self) -> Result<(), String>;
}

/// Non-Windows setup runner (Go `docker_setup_other.go` + `docker_guide_other.go`).
#[derive(Debug, Default)]
pub struct UnsupportedSetupRunner;

impl SetupRunner for UnsupportedSetupRunner {
    fn firmware_restart_supported(&self) -> bool {
        false
    }

    fn elevated(&self, _script: &str, _timeout: Duration) -> RunOutcome {
        RunOutcome::err(CommandError::Other(ERR_WINDOWS_ONLY.to_owned()))
    }

    fn install_docker(&self, _timeout: Duration) -> RunOutcome {
        RunOutcome::err(CommandError::Other(ERR_WINDOWS_ONLY.to_owned()))
    }

    fn switch_to_linux(&self, _timeout: Duration) -> RunOutcome {
        RunOutcome::err(CommandError::Other(ERR_WINDOWS_ONLY.to_owned()))
    }

    fn restart(&self) -> Result<(), String> {
        Err(ERR_WINDOWS_ONLY.to_owned())
    }

    fn sign_out(&self) -> Result<(), String> {
        Err(ERR_WINDOWS_ONLY.to_owned())
    }

    fn launch_docker_desktop(&self, _locale: &str) -> Result<(), String> {
        Err(ERR_WINDOWS_ONLY.to_owned())
    }

    fn docker_desktop_engine_ready(&self) -> bool {
        false
    }

    fn open_windows_update(&self) -> Result<(), String> {
        Err(ERR_WINDOWS_ONLY.to_owned())
    }

    fn restart_into_firmware(&self) -> Result<(), String> {
        Err(ERR_WINDOWS_ONLY.to_owned())
    }
}

/// Recorded calls and canned responses for deterministic cross-OS tests.
#[derive(Default)]
pub struct FakeSetupRunner {
    inner: Mutex<FakeSetupRunnerState>,
}

pub struct FakeSetupRunnerState {
    pub firmware_supported: bool,
    pub elevated_outcome: RunOutcome,
    pub install_docker_outcome: RunOutcome,
    pub switch_to_linux_outcome: RunOutcome,
    pub restart_result: Result<(), String>,
    pub sign_out_result: Result<(), String>,
    pub launch_docker_result: Result<(), String>,
    pub engine_ready: bool,
    /// Optional pipe pinger so R30 tests exercise the real `probe_docker_desktop_pipes`
    /// -> `reason == running || windows-containers` path (M2).
    pub pipe_pinger: Option<Arc<dyn Fn(&str) -> PipePingResult + Send + Sync>>,
    pub windows_update_result: Result<(), String>,
    pub firmware_restart_result: Result<(), String>,

    pub elevated_scripts: Vec<String>,
    pub launch_docker_locales: Vec<String>,
    pub install_docker_calls: usize,
    pub switch_to_linux_calls: usize,
    pub restart_calls: usize,
    pub sign_out_calls: usize,
    pub launch_docker_calls: usize,
    pub engine_ready_calls: usize,
    pub windows_update_calls: usize,
    pub firmware_restart_calls: usize,
}

impl Default for FakeSetupRunnerState {
    fn default() -> Self {
        Self {
            firmware_supported: true,
            elevated_outcome: RunOutcome::ok(ElevatedResult::default()),
            install_docker_outcome: RunOutcome::ok(ElevatedResult::default()),
            switch_to_linux_outcome: RunOutcome::ok(ElevatedResult::default()),
            restart_result: Ok(()),
            sign_out_result: Ok(()),
            launch_docker_result: Ok(()),
            engine_ready: false,
            pipe_pinger: None,
            windows_update_result: Ok(()),
            firmware_restart_result: Ok(()),
            elevated_scripts: Vec::new(),
            launch_docker_locales: Vec::new(),
            install_docker_calls: 0,
            switch_to_linux_calls: 0,
            restart_calls: 0,
            sign_out_calls: 0,
            launch_docker_calls: 0,
            engine_ready_calls: 0,
            windows_update_calls: 0,
            firmware_restart_calls: 0,
        }
    }
}

impl FakeSetupRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn configure(&self, f: impl FnOnce(&mut FakeSetupRunnerState)) {
        let mut st = self.inner.lock().unwrap();
        f(&mut st);
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&FakeSetupRunnerState) -> R) -> R {
        let st = self.inner.lock().unwrap();
        f(&st)
    }
}

impl SetupRunner for FakeSetupRunner {
    fn firmware_restart_supported(&self) -> bool {
        self.inner.lock().unwrap().firmware_supported
    }

    fn elevated(&self, script: &str, _timeout: Duration) -> RunOutcome {
        let mut st = self.inner.lock().unwrap();
        st.elevated_scripts.push(script.to_owned());
        st.elevated_outcome.clone()
    }

    fn install_docker(&self, _timeout: Duration) -> RunOutcome {
        let mut st = self.inner.lock().unwrap();
        st.install_docker_calls += 1;
        st.install_docker_outcome.clone()
    }

    fn switch_to_linux(&self, _timeout: Duration) -> RunOutcome {
        let mut st = self.inner.lock().unwrap();
        st.switch_to_linux_calls += 1;
        st.switch_to_linux_outcome.clone()
    }

    fn restart(&self) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.restart_calls += 1;
        st.restart_result.clone()
    }

    fn sign_out(&self) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.sign_out_calls += 1;
        st.sign_out_result.clone()
    }

    fn launch_docker_desktop(&self, locale: &str) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.launch_docker_calls += 1;
        st.launch_docker_locales.push(locale.to_owned());
        st.launch_docker_result.clone()
    }

    fn docker_desktop_engine_ready(&self) -> bool {
        let (pinger, ready) = {
            let mut st = self.inner.lock().unwrap();
            st.engine_ready_calls += 1;
            (st.pipe_pinger.clone(), st.engine_ready)
        };
        if let Some(p) = pinger {
            let reason = probe_docker_desktop_pipes(|host| p(host));
            reason == REASON_RUNNING || reason == REASON_WINDOWS_CONTAINERS
        } else {
            ready
        }
    }

    fn open_windows_update(&self) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.windows_update_calls += 1;
        st.windows_update_result.clone()
    }

    fn restart_into_firmware(&self) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        st.firmware_restart_calls += 1;
        st.firmware_restart_result.clone()
    }
}

/// Real Windows setup runner (Go `docker_setup_windows.go` + `docker_guide_windows.go`).
#[cfg(windows)]
#[allow(unsafe_code)]
#[derive(Debug, Default)]
pub struct SystemSetupRunner;

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_runner {
    use super::*;
    use crate::elevated::{elevated_args, elevated_outcome, encode_command, windows_powershell_in};
    use crate::engine_local::docker_desktop_engine_reason;
    use crate::setupsteps::{docker_install_script, restart_codes};
    use cashpilot_desktop_app::i18n;
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command};
    use std::ptr;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn system_directory() -> Result<String, String> {
        let mut buf = vec![0u16; 260];
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 || (len as usize) >= buf.len() {
            return Err("GetSystemDirectoryW failed".to_owned());
        }
        Ok(OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned())
    }

    fn system_tool(parts: &[&str]) -> Result<PathBuf, String> {
        let mut p = PathBuf::from(system_directory()?);
        for part in parts {
            p.push(part);
        }
        Ok(p)
    }

    fn docker_desktop_exe(locale: &str) -> Result<PathBuf, String> {
        let mut paths = Vec::new();
        if let Ok(pf) = std::env::var("ProgramFiles")
            && !pf.is_empty()
        {
            paths.push(
                PathBuf::from(pf)
                    .join("Docker")
                    .join("Docker")
                    .join("Docker Desktop.exe"),
            );
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.is_empty()
        {
            paths.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("DockerDesktop")
                    .join("Docker Desktop.exe"),
            );
        }
        for p in paths {
            if std::fs::metadata(&p).is_ok() {
                return Ok(p);
            }
        }
        Err(i18n::t(locale, "go.app.setup.dockerDesktopMissing", &[]))
    }

    fn current_user_sid_and_elevation() -> Result<(String, bool), String> {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(format!("OpenProcessToken failed: {}", unsafe {
                GetLastError()
            }));
        }
        let mut needed: u32 = 0;
        unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut _,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            unsafe { CloseHandle(token) };
            return Err(format!("GetTokenInformation(TokenUser) failed: {err}"));
        }
        let user_sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        let mut sid_ptr: *mut u16 = ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user_sid, &mut sid_ptr) } == 0 {
            let err = unsafe { GetLastError() };
            unsafe { CloseHandle(token) };
            return Err(format!("ConvertSidToStringSidW failed: {err}"));
        }
        let mut len = 0usize;
        while unsafe { *sid_ptr.add(len) } != 0 {
            len += 1;
        }
        let sid = OsString::from_wide(unsafe { std::slice::from_raw_parts(sid_ptr, len) })
            .to_string_lossy()
            .into_owned();
        unsafe { LocalFree(sid_ptr as *mut _) };

        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut elev_len = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let elev_ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&mut elev as *mut TOKEN_ELEVATION) as *mut _,
                elev_len,
                &mut elev_len,
            )
        };
        unsafe { CloseHandle(token) };
        let is_elevated = elev_ok != 0 && elev.TokenIsElevated != 0;
        Ok((sid, is_elevated))
    }

    fn wait_child_bounded(
        child: &mut Child,
        timeout: Duration,
        kill_on_timeout: bool,
    ) -> Result<Result<(), CommandError>, ()> {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return Ok(Ok(()));
                    }
                    let code = status.code().map(|c| c as u32);
                    return Ok(match code {
                        Some(c) => Err(CommandError::ExitCode(c)),
                        None => Err(CommandError::Other(format!("exit status {status}"))),
                    });
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        if kill_on_timeout {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        return Err(());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Ok(Err(CommandError::Other(e.to_string()))),
            }
        }
    }

    impl SetupRunner for SystemSetupRunner {
        fn firmware_restart_supported(&self) -> bool {
            true
        }

        fn elevated(&self, script: &str, timeout: Duration) -> RunOutcome {
            let (sid, is_elevated) = match current_user_sid_and_elevation() {
                Ok(v) => v,
                Err(e) => {
                    return RunOutcome::err(CommandError::Other(format!(
                        "could not read which Windows account is signed in: {e}"
                    )));
                }
            };
            let args = match elevated_args(script, &sid, is_elevated) {
                Ok(a) => a,
                Err(e) => return RunOutcome::err(CommandError::Other(e)),
            };
            let sys_dir = match system_directory() {
                Ok(d) => d,
                Err(e) => return RunOutcome::err(CommandError::Other(e)),
            };
            let ps = match windows_powershell_in(&sys_dir) {
                Ok(p) => p,
                Err(e) => return RunOutcome::err(CommandError::Other(e)),
            };
            let mut child = match Command::new(ps)
                .args(["-NoProfile", "-NonInteractive"])
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => return RunOutcome::err(CommandError::Other(e.to_string())),
            };
            // m11: kill the unelevated launcher process at timeout (Go exec.CommandContext,
            // internal/runtime/firewall_windows.go:71-84).
            match wait_child_bounded(&mut child, timeout, true) {
                Ok(res) => RunOutcome {
                    result: elevated_outcome(res),
                    timed_out: false,
                },
                Err(()) => RunOutcome::timeout(CommandError::Other(
                    "the admin step did not finish in time".to_owned(),
                )),
            }
        }

        fn install_docker(&self, timeout: Duration) -> RunOutcome {
            let ps = match system_tool(&["WindowsPowerShell", "v1.0", "powershell.exe"]) {
                Ok(p) => p,
                Err(e) => return RunOutcome::err(CommandError::Other(e)),
            };
            let enc = encode_command(&docker_install_script());
            let mut child = match Command::new(ps)
                .args(["-NoProfile", "-EncodedCommand", &enc])
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => return RunOutcome::err(CommandError::Other(e.to_string())),
            };
            // Never kill the winget window on timeout (Go docker_setup.go:213-224).
            match wait_child_bounded(&mut child, timeout, false) {
                Ok(res) => RunOutcome {
                    result: restart_codes(res),
                    timed_out: false,
                },
                Err(()) => {
                    RunOutcome::timeout(CommandError::Other("context deadline exceeded".to_owned()))
                }
            }
        }

        fn switch_to_linux(&self, timeout: Duration) -> RunOutcome {
            let exe = match docker_desktop_exe("en") {
                Ok(p) => p,
                Err(_) => {
                    return RunOutcome::err(CommandError::Other(ERR_DOCKER_CLI_MISSING.to_owned()));
                }
            };
            let Some(dir) = exe.parent() else {
                return RunOutcome::err(CommandError::Other(ERR_DOCKER_CLI_MISSING.to_owned()));
            };
            let cli = dir.join("DockerCli.exe");
            if std::fs::metadata(&cli).is_err() {
                return RunOutcome::err(CommandError::Other(ERR_DOCKER_CLI_MISSING.to_owned()));
            }
            let mut child = match Command::new(cli)
                .arg("-SwitchLinuxEngine")
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => return RunOutcome::err(CommandError::Other(e.to_string())),
            };
            match wait_child_bounded(&mut child, timeout, true) {
                Ok(Ok(())) => RunOutcome::ok(ElevatedResult::default()),
                Ok(Err(e)) => RunOutcome::err(e),
                Err(()) => {
                    RunOutcome::timeout(CommandError::Other("context deadline exceeded".to_owned()))
                }
            }
        }

        fn restart(&self) -> Result<(), String> {
            let shutdown = system_tool(&["shutdown.exe"])?;
            let status = Command::new(shutdown)
                .args(["/r", "/t", "0"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("exit status {}", status.code().unwrap_or(1)))
            }
        }

        fn sign_out(&self) -> Result<(), String> {
            let shutdown = system_tool(&["shutdown.exe"])?;
            let status = Command::new(shutdown)
                .arg("/l")
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("exit status {}", status.code().unwrap_or(1)))
            }
        }

        fn launch_docker_desktop(&self, locale: &str) -> Result<(), String> {
            let exe = docker_desktop_exe(locale)?;
            let _child = Command::new(exe).spawn().map_err(|e| e.to_string())?;
            Ok(())
        }

        fn docker_desktop_engine_ready(&self) -> bool {
            // M2: real HTTP GET /_ping over Docker Desktop's local named pipes
            // (Go docker_guide_windows.go:53-56, engine_local_windows.go:12-27).
            let reason = docker_desktop_engine_reason(Duration::from_secs(1));
            reason == REASON_RUNNING || reason == REASON_WINDOWS_CONTAINERS
        }

        fn open_windows_update(&self) -> Result<(), String> {
            let verb = wide_null("open");
            let target = wide_null("ms-settings:windowsupdate");
            let rc = unsafe {
                ShellExecuteW(
                    ptr::null_mut(),
                    verb.as_ptr(),
                    target.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
            if (rc as isize) <= 32 {
                Err(format!("ShellExecuteW failed with code {}", rc as isize))
            } else {
                Ok(())
            }
        }

        fn restart_into_firmware(&self) -> Result<(), String> {
            let shutdown = system_tool(&["shutdown.exe"])?;
            let status = Command::new(shutdown)
                .args(["/r", "/fw", "/t", "0"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("exit status {}", status.code().unwrap_or(1)))
            }
        }
    }
}

/// Return the default OS setup runner (`SystemSetupRunner` on Windows,
/// `UnsupportedSetupRunner` elsewhere).
pub fn system_setup_runner() -> Box<dyn SetupRunner> {
    #[cfg(windows)]
    {
        Box::new(SystemSetupRunner)
    }
    #[cfg(not(windows))]
    {
        Box::new(UnsupportedSetupRunner)
    }
}
