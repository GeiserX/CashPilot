//! Background helper (`--daemon`) registration, rendering, verified stop-and-wait,
//! and one-shot daemon-to-window handoff (C1, §3.7, §5.1 step 1, §7 #25, matrix rows 24 & 26).
//!
//! Frozen OS identifiers matching Go `internal/bgservice`:
//! - macOS LaunchAgent label: `cloud.cashpilot.desktop.helper`
//! - Windows Scheduled Task:  `CashPilot\Helper`
//! - Linux systemd user unit: `cashpilot-helper.service`

use crate::crypto::write_private_atomic;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const DEFAULT_LABEL: &str = "cloud.cashpilot.desktop.helper";
pub const WINDOWS_TASK_NAME: &str = r"CashPilot\Helper";
pub const LINUX_UNIT_NAME: &str = "cashpilot-helper.service";
pub const HELPER_RECORD_FILE: &str = "helper-version";
pub const HELPER_DESCRIPTION: &str =
    "CashPilotClub Desktop background helper (native earner supervisor)";

pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_STOP_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperRecord {
    pub version: String,
    pub exe: String,
    pub pid: u32,
    pub started: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
}

/// Abstraction over the OS service manager so tests on any OS can verify
/// stopping the 2.x helper, waiting for stop, rejecting self-stop, uninstalling,
/// and re-registering with `--data-dir`.
pub trait HelperManager {
    fn status(&self) -> Result<HelperStatus, String>;
    fn stop(&self) -> Result<(), String>;
    fn uninstall(&self) -> Result<(), String>;
    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String>;
}

/// Build the helper's argument list: `["--daemon"]` plus `["--data-dir", "<dir>"]`
/// when a custom data folder is active (§7 #25, matrix row 26).
pub fn helper_args(custom_data_dir: Option<&Path>) -> Vec<String> {
    let mut args = vec!["--daemon".to_owned()];
    if let Some(dir) = custom_data_dir {
        let s = dir.to_string_lossy();
        if !s.trim().is_empty() {
            args.push("--data-dir".to_owned());
            args.push(s.into_owned());
        }
    }
    args
}

/// Read `<appDir>/helper-version` if present.
pub fn read_helper_record(app_dir: &Path) -> Option<HelperRecord> {
    let raw = fs::read_to_string(app_dir.join(HELPER_RECORD_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Write `<appDir>/helper-version` (0600, atomic).
pub fn write_helper_record(app_dir: &Path, record: &HelperRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec(record)
        .map_err(|e| format!("failed to serialize helper-version: {e}"))?;
    write_private_atomic(&app_dir.join(HELPER_RECORD_FILE), &bytes)
        .map_err(|e| format!("failed to write helper-version: {e}"))
}

/// Stop the registered helper and poll `status()` until it is no longer running
/// (matching Go `internal/bgservice/agent_windows.go:96-125`).
pub fn stop_and_wait(
    manager: &dyn HelperManager,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), String> {
    manager.stop()?;
    let deadline = Instant::now() + timeout;
    loop {
        let st = manager.status()?;
        if !st.running {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the helper ({}) did not stop within {}ms",
                st.label,
                timeout.as_millis()
            ));
        }
        if !poll_interval.is_zero() {
            std::thread::sleep(poll_interval);
        }
    }
}

/// Unescape basic XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`).
pub fn xml_unescape(s: &str) -> String {
    s.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

/// Escape text for XML / macOS plist nodes.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Quote one argument for Windows Task Scheduler `<Arguments>` (CommandLineToArgvW rules),
/// ensuring paths with spaces (e.g. `C:\Users\Jane Doe\My CashPilot Data`) stay intact.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Quote one token for systemd `ExecStart=` (matching Go `internal/bgservice/render.go:80-86`).
pub fn systemd_quote(s: &str) -> String {
    if s.is_empty() || s.contains([' ', '\t', '"', '\\']) {
        let escaped = s.replace('\\', r"\\").replace('"', r#"\""#);
        format!("\"{escaped}\"")
    } else {
        s.to_owned()
    }
}

/// Render a macOS LaunchAgent plist matching Go `internal/bgservice/render.go:22-44`.
pub fn render_launch_agent_plist(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
) -> String {
    render_launch_agent_plist_preserving_env(label, exec_path, args, stdout_path, stderr_path, None)
}

/// Render a macOS LaunchAgent plist, preserving any `<key>EnvironmentVariables</key><dict>...</dict>`
/// block present in an existing 2.x plist (`C1B-SPEC.md` Step 8).
pub fn render_launch_agent_plist_preserving_env(
    label: &str,
    exec_path: &str,
    args: &[String],
    stdout_path: &str,
    stderr_path: &str,
    existing_plist: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    out.push_str("<plist version=\"1.0\">\n<dict>\n");
    out.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{}</string>\n",
        xml_escape(label)
    ));
    out.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(exec_path)));
    for arg in args {
        out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(arg)));
    }
    out.push_str("\t</array>\n");
    out.push_str("\t<key>RunAtLoad</key>\n\t<true/>\n");
    out.push_str("\t<key>KeepAlive</key>\n\t<true/>\n");
    out.push_str("\t<key>ThrottleInterval</key>\n\t<integer>30</integer>\n");
    out.push_str("\t<key>ProcessType</key>\n\t<string>Background</string>\n");
    out.push_str(&format!(
        "\t<key>StandardOutPath</key>\n\t<string>{}</string>\n",
        xml_escape(stdout_path)
    ));
    out.push_str(&format!(
        "\t<key>StandardErrorPath</key>\n\t<string>{}</string>\n",
        xml_escape(stderr_path)
    ));
    if let Some(env_block) = existing_plist.and_then(extract_plist_env_block) {
        out.push_str(&env_block);
        if !env_block.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("</dict>\n</plist>\n");
    out
}

fn extract_plist_env_block(plist: &str) -> Option<String> {
    let key_pos = plist.find("<key>EnvironmentVariables</key>")?;
    let line_start = plist[..key_pos].rfind('\n').map_or(0, |i| i + 1);
    let after_key = &plist[key_pos..];
    let dict_end = after_key.find("</dict>")?;
    let end = key_pos + dict_end + "</dict>".len();
    Some(plist[line_start..end].to_owned())
}

/// Render a Linux systemd `--user` unit matching Go `internal/bgservice/render.go:53-66`.
pub fn render_systemd_user_unit(exec_path: &str, args: &[String], description: &str) -> String {
    let mut exec_parts = Vec::with_capacity(args.len() + 1);
    exec_parts.push(systemd_quote(exec_path));
    for arg in args {
        exec_parts.push(systemd_quote(arg));
    }
    format!(
        "[Unit]\nDescription={description}\nStartLimitIntervalSec=0\n\n\
         [Service]\nType=simple\nExecStart={}\nRestart=always\nRestartSec=5\n\n\
         [Install]\nWantedBy=default.target\n",
        exec_parts.join(" ")
    )
}

/// Render a Windows Task Scheduler XML definition with properly quoted `<Arguments>`
/// so `--data-dir` paths containing spaces work cleanly (fixes Go `render.go:95`).
pub fn render_windows_task_xml(
    exec_path: &str,
    args: &[String],
    user_id: &str,
    description: &str,
) -> String {
    let command = xml_escape(exec_path);
    let joined_args = args
        .iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let arguments = xml_escape(&joined_args);
    let desc = xml_escape(description);
    let uid = xml_escape(user_id);

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n");
    out.push_str(
        "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
    );
    out.push_str(&format!(
        "  <RegistrationInfo>\n    <Description>{desc}</Description>\n  </RegistrationInfo>\n"
    ));
    out.push_str("  <Triggers>\n    <LogonTrigger>\n      <Enabled>true</Enabled>\n");
    if !user_id.is_empty() {
        out.push_str(&format!("      <UserId>{uid}</UserId>\n"));
    }
    out.push_str("    </LogonTrigger>\n  </Triggers>\n");
    out.push_str("  <Principals>\n    <Principal id=\"Author\">\n");
    if !user_id.is_empty() {
        out.push_str(&format!("      <UserId>{uid}</UserId>\n"));
    }
    out.push_str("      <LogonType>InteractiveToken</LogonType>\n");
    out.push_str("      <RunLevel>LeastPrivilege</RunLevel>\n");
    out.push_str("    </Principal>\n  </Principals>\n");
    out.push_str("  <Settings>\n");
    out.push_str("    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n");
    out.push_str("    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n");
    out.push_str("    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n");
    out.push_str("    <AllowHardTerminate>true</AllowHardTerminate>\n");
    out.push_str("    <StartWhenAvailable>true</StartWhenAvailable>\n");
    out.push_str("    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n");
    out.push_str("    <AllowStartOnDemand>true</AllowStartOnDemand>\n");
    out.push_str("    <Enabled>true</Enabled>\n");
    out.push_str("    <Hidden>false</Hidden>\n");
    out.push_str("    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n");
    out.push_str(
        "    <RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>3</Count>\n    </RestartOnFailure>\n",
    );
    out.push_str("  </Settings>\n");
    out.push_str("  <Actions Context=\"Author\">\n    <Exec>\n");
    out.push_str(&format!("      <Command>{command}</Command>\n"));
    if !arguments.is_empty() {
        out.push_str(&format!("      <Arguments>{arguments}</Arguments>\n"));
    }
    out.push_str("    </Exec>\n  </Actions>\n</Task>\n");
    out
}

/// Encode XML as UTF-16LE with BOM, as required by `schtasks.exe /create /xml`.
pub fn utf16le_with_bom(s: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(2 + s.len() * 2);
    buf.extend_from_slice(&[0xFF, 0xFE]);
    for unit in s.encode_utf16() {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

/// Live OS helper manager.
pub struct OsHelperManager {
    pub log_dir: PathBuf,
}

impl OsHelperManager {
    pub fn new(app_dir: &Path) -> Self {
        Self {
            log_dir: app_dir.join("logs"),
        }
    }
}

impl HelperManager for OsHelperManager {
    fn status(&self) -> Result<HelperStatus, String> {
        #[cfg(target_os = "macos")]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: DEFAULT_LABEL.to_owned(),
            };
            if let Ok(home) = std::env::var("HOME") {
                let plist = Path::new(&home)
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{DEFAULT_LABEL}.plist"));
                if plist.exists() {
                    st.installed = true;
                }
            }
            let uid = current_uid_string();
            let target = format!("gui/{uid}/{DEFAULT_LABEL}");
            if let Ok(out) = Command::new("launchctl").args(["print", &target]).output()
                && out.status.success()
            {
                st.installed = true;
                let text = String::from_utf8_lossy(&out.stdout);
                st.running = text.contains("state = running");
            }
            Ok(st)
        }
        #[cfg(target_os = "windows")]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: WINDOWS_TASK_NAME.to_owned(),
            };
            if let Ok(out) = Command::new("schtasks")
                .args(["/query", "/tn", WINDOWS_TASK_NAME, "/fo", "list"])
                .output()
                && out.status.success()
            {
                st.installed = true;
                st.running = query_windows_task_running(WINDOWS_TASK_NAME)?;
            }
            Ok(st)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let mut st = HelperStatus {
                installed: false,
                running: false,
                label: LINUX_UNIT_NAME.to_owned(),
            };
            if let Ok(home) = std::env::var("HOME") {
                let unit = Path::new(&home)
                    .join(".config")
                    .join("systemd")
                    .join("user")
                    .join(LINUX_UNIT_NAME);
                if unit.exists() {
                    st.installed = true;
                }
            }
            if let Ok(out) = Command::new("systemctl")
                .args(["--user", "is-active", LINUX_UNIT_NAME])
                .output()
                && out.status.success()
            {
                st.installed = true;
                st.running = true;
            }
            Ok(st)
        }
    }

    fn stop(&self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let uid = current_uid_string();
            let target = format!("gui/{uid}/{DEFAULT_LABEL}");
            let out = Command::new("launchctl")
                .args(["bootout", &target])
                .output()
                .map_err(|e| format!("failed to run launchctl bootout: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                // "could not find service" / "no such process" means already stopped.
                if !stderr.contains("could not find")
                    && !stderr.contains("no such process")
                    && !stderr.contains("not loaded")
                {
                    return Err(format!("launchctl bootout failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let out = Command::new("schtasks")
                .args(["/end", "/tn", WINDOWS_TASK_NAME])
                .output()
                .map_err(|e| format!("failed to run schtasks /end: {e}"))?;
            if !out.status.success() {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .to_ascii_lowercase();
                if !combined.contains("not currently running")
                    && !combined.contains("cannot find")
                    && !combined.contains("does not exist")
                {
                    return Err(format!("schtasks /end failed: {}", combined.trim()));
                }
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let out = Command::new("systemctl")
                .args(["--user", "stop", LINUX_UNIT_NAME])
                .output()
                .map_err(|e| format!("failed to run systemctl --user stop: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("not loaded") && !stderr.contains("not found") {
                    return Err(format!("systemctl --user stop failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
    }

    fn uninstall(&self) -> Result<(), String> {
        let _ = stop_and_wait(self, DEFAULT_STOP_TIMEOUT, DEFAULT_STOP_POLL);
        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                let plist = Path::new(&home)
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{DEFAULT_LABEL}.plist"));
                if plist.exists() {
                    fs::remove_file(&plist)
                        .map_err(|e| format!("failed to remove LaunchAgent plist: {e}"))?;
                }
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let out = Command::new("schtasks")
                .args(["/delete", "/tn", WINDOWS_TASK_NAME, "/f"])
                .output()
                .map_err(|e| format!("failed to run schtasks /delete: {e}"))?;
            if !out.status.success() {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .to_ascii_lowercase();
                if !combined.contains("cannot find") && !combined.contains("does not exist") {
                    return Err(format!("schtasks /delete failed: {}", combined.trim()));
                }
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = Command::new("systemctl")
                .args(["--user", "disable", "--now", LINUX_UNIT_NAME])
                .output();
            if let Ok(home) = std::env::var("HOME") {
                let unit = Path::new(&home)
                    .join(".config")
                    .join("systemd")
                    .join("user")
                    .join(LINUX_UNIT_NAME);
                if unit.exists() {
                    fs::remove_file(&unit)
                        .map_err(|e| format!("failed to remove systemd unit: {e}"))?;
                }
            }
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
            Ok(())
        }
    }

    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for LaunchAgent install".to_owned())?;
            let plist = Path::new(&home)
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{DEFAULT_LABEL}.plist"));
            if let Some(parent) = plist.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::create_dir_all(&self.log_dir).map_err(|e| e.to_string())?;
            let content = render_launch_agent_plist(
                DEFAULT_LABEL,
                exec_path,
                args,
                &self.log_dir.join("helper.out.log").to_string_lossy(),
                &self.log_dir.join("helper.err.log").to_string_lossy(),
            );
            fs::write(&plist, content).map_err(|e| e.to_string())?;
            let uid = current_uid_string();
            let target = format!("gui/{uid}");
            let out = Command::new("launchctl")
                .args(["bootstrap", &target])
                .arg(&plist)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "launchctl bootstrap failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let user_id = std::env::var("USERNAME").unwrap_or_default();
            let xml = render_windows_task_xml(exec_path, args, &user_id, HELPER_DESCRIPTION);
            let tmp =
                std::env::temp_dir().join(format!("cashpilot-task-{}.xml", std::process::id()));
            fs::write(&tmp, utf16le_with_bom(&xml)).map_err(|e| e.to_string())?;
            let out = Command::new("schtasks")
                .args(["/create", "/tn", WINDOWS_TASK_NAME, "/xml"])
                .arg(&tmp)
                .arg("/f")
                .output();
            let _ = fs::remove_file(&tmp);
            let out = out.map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "schtasks /create failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let home = std::env::var("HOME")
                .map_err(|_| "HOME not set for systemd user unit install".to_owned())?;
            let unit = Path::new(&home)
                .join(".config")
                .join("systemd")
                .join("user")
                .join(LINUX_UNIT_NAME);
            if let Some(parent) = unit.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let content = render_systemd_user_unit(exec_path, args, HELPER_DESCRIPTION);
            fs::write(&unit, content).map_err(|e| e.to_string())?;
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
            let out = Command::new("systemctl")
                .args(["--user", "enable", "--now", LINUX_UNIT_NAME])
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "systemctl --user enable --now failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn current_uid_string() -> String {
    unsafe { libc::getuid() }.to_string()
}

#[cfg(target_os = "windows")]
fn query_windows_task_running(task_name: &str) -> Result<bool, String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    let (folder, name) = match task_name.rfind('\\') {
        Some(i) => (
            format!("\\{}", task_name[..i].trim_matches('\\')),
            &task_name[i + 1..],
        ),
        None => ("\\".to_owned(), task_name),
    };
    let ps_lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $ProgressPreference = 'SilentlyContinue'\n\
         [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\n\
         $s = New-Object -ComObject Schedule.Service\n\
         $s.Connect()\n\
         try {{ $task = $s.GetFolder({folder}).GetTask({name}) }} catch {{\n\
           for ($e = $_.Exception; $e; $e = $e.InnerException) {{\n\
             if ($e.HResult -eq -2147024894 -or $e.HResult -eq -2147024893) {{ exit 0 }}\n\
           }}\n\
           throw\n\
         }}\n\
         [Console]::Out.Write([string]$task.State)\n\
         exit 0\n",
        folder = ps_lit(&folder),
        name = ps_lit(name),
    );
    let mut utf16_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = STANDARD.encode(utf16_bytes);
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()
        .map_err(|e| format!("failed to query Windows task state via PowerShell: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "PowerShell task state query failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let state = crate::takeover::parse_windows_task_state(&text)?;
    Ok(state.is_running())
}
