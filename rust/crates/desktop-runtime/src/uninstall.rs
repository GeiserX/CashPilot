//! `--uninstall-cleanup [--remove-earners] [--delete-data] [--data-dir <path>]`
//! (§7 #26, M6, Minor 1, Minor 2, matrix rows 26 & 31).
//!
//! Mirrors Go `uninstall.go`:
//! - Always stops & removes the background helper and disarms the Windows RunOnce entry.
//! - Removes earner containers only with `--remove-earners` (reporting unreachable Docker as
//!   an error with the manual cleanup command, M6).
//! - Verifies `entry_is_ours` (exe path + process creation time) before signalling any
//!   native earner PID, removes its Windows Firewall rule using Go's exact display name
//!   `CashPilot: block {slug} from private networks ({sha8})`, notes any expected rule that
//!   `netsh` reports as missing, and THEN deletes the native folders (M6).
//! - Validates `safe_data_dir_for_delete` BEFORE deleting keychain secrets or the folder (Minor 1 & 2).
//! - Never removes the Secure VM data folder.

use crate::crypto::{NativeRegistryEntry, load_native_registry};
use crate::helper::HelperManager;
use crate::keychain::{KeychainBackend, delete_all_keychain_secrets};
use crate::paths::safe_data_dir_for_delete;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const MANUAL_DOCKER_REMOVE_CMD: &str =
    "docker rm -f $(docker ps -aq --filter label=cashpilot.runtime=existing-docker)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOptions {
    pub remove_earners: bool,
    pub delete_data: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub exit_code: u8,
    pub lines: Vec<String>,
    pub failures: Vec<String>,
}

/// Live OS identity of a PID used by `entry_is_ours` (Go `internal/runtime/native.go:713-723`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub exe_path: String,
    pub create_time_ms: i64,
}

/// Outcome of removing an expected Windows Firewall rule for a native earner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallRemoval {
    Removed(String),
    NotFound(String),
}

/// Compute Go's exact Windows Firewall rule display name (`internal/runtime/firewall.go:34-37`):
/// `CashPilot: block {slug} from private networks ({sha8})`
/// where `sha8` is the first 4 bytes (8 lowercase hex chars) of `SHA-256(lowercase(clean(program)))`.
pub fn firewall_rule_name(slug: &str, program: &str) -> String {
    let cleaned = clean_program_path(program).to_ascii_lowercase();
    let digest = Sha256::digest(cleaned.as_bytes());
    let sha8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    format!("CashPilot: block {slug} from private networks ({sha8})")
}

/// Lexical path cleaning matching Go's `filepath.Clean` on both Windows and Unix paths.
fn clean_program_path(raw: &str) -> String {
    let is_win = raw.contains('\\')
        || (raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':');
    let sep = if is_win { '\\' } else { '/' };
    let mut prefix = String::new();
    let rest = if is_win
        && raw.len() >= 2
        && raw.as_bytes()[0].is_ascii_alphabetic()
        && raw.as_bytes()[1] == b':'
    {
        prefix.push_str(&raw[..2]);
        let after = &raw[2..];
        if after.starts_with(['\\', '/']) {
            prefix.push('\\');
            after.trim_start_matches(['\\', '/'])
        } else {
            after
        }
    } else if !is_win && raw.starts_with('/') {
        prefix.push('/');
        raw.trim_start_matches('/')
    } else {
        raw
    };

    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    if parts.is_empty() {
        if prefix.is_empty() {
            ".".to_owned()
        } else {
            prefix
        }
    } else {
        let mut out = prefix;
        out.push_str(&parts.join(&sep.to_string()));
        out
    }
}

/// Pluggable hooks for machine-touching uninstall actions so the whole sequence
/// is tested deterministically on every OS.
pub trait UninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String>;
    fn remove_containers(&self) -> Result<Vec<String>, String>;
    fn process_identity(&self, pid: i32) -> Option<ProcessIdentity>;
    fn process_alive(&self, pid: i32) -> bool;
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String>;
    fn remove_native_firewall(&self, slug: &str, bin_path: &str)
    -> Result<FirewallRemoval, String>;
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn secure_vm_dir(&self) -> Option<PathBuf> {
        None
    }
    fn user_home(&self) -> Option<PathBuf> {
        user_home_dir()
    }
}

/// Read the user's home directory, preferring `USERPROFILE` on Windows (Minor 2).
pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

/// Go's `entryIsOurs` check (`internal/runtime/native.go:713-723`):
/// - If `pid <= 0`, returns `false`.
/// - If neither `exePath` nor `createTime` was recorded (legacy registry), falls back to liveness.
/// - Otherwise requires BOTH live `exe_path == entry.exe_path` AND `create_time_ms == entry.create_time`
///   so a recycled PID belonging to an unrelated process is never signalled.
pub fn entry_is_ours(entry: &NativeRegistryEntry, hooks: &dyn UninstallHooks) -> bool {
    if entry.pid <= 0 {
        return false;
    }
    if entry.exe_path.is_empty() && entry.create_time == 0 {
        return hooks.process_alive(entry.pid);
    }
    match hooks.process_identity(entry.pid) {
        Some(live) => live.exe_path == entry.exe_path && live.create_time_ms == entry.create_time,
        None => false,
    }
}

/// Default live hooks for `--uninstall-cleanup`.
pub struct LiveUninstallHooks;

impl UninstallHooks for LiveUninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let out = std::process::Command::new("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce",
                    "/v",
                    "!CashPilotResumeSetup",
                    "/f",
                ])
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("unable to find") && !stderr.contains("not found") {
                    return Err(stderr.trim().to_owned());
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(())
        }
    }

    fn remove_containers(&self) -> Result<Vec<String>, String> {
        let list = std::process::Command::new("docker")
            .args([
                "ps",
                "-aq",
                "--filter",
                "label=cashpilot.runtime=existing-docker",
            ])
            .output()
            .map_err(|e| {
                format!(
                    "Docker is unreachable ({e}); remove containers manually with: {MANUAL_DOCKER_REMOVE_CMD}"
                )
            })?;
        if !list.status.success() {
            let stderr = String::from_utf8_lossy(&list.stderr).trim().to_owned();
            return Err(format!(
                "Docker is unreachable ({stderr}); remove containers manually with: {MANUAL_DOCKER_REMOVE_CMD}"
            ));
        }
        let ids: Vec<String> = String::from_utf8_lossy(&list.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut cmd = std::process::Command::new("docker");
        cmd.args(["rm", "-f"]);
        for id in &ids {
            cmd.arg(id);
        }
        let out = cmd.output().map_err(|e| {
            format!(
                "failed to remove Docker containers ({e}); run manually: {MANUAL_DOCKER_REMOVE_CMD}"
            )
        })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(format!(
                "failed to remove Docker containers ({stderr}); run manually: {MANUAL_DOCKER_REMOVE_CMD}"
            ));
        }
        Ok(ids)
    }

    fn process_identity(&self, _pid: i32) -> Option<ProcessIdentity> {
        // Conservative default when live OS process-creation-time probing is unavailable:
        // returning None ensures `entry_is_ours` skips the PID rather than killing a stranger.
        None
    }

    fn process_alive(&self, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            unsafe { libc::kill(pid, 0) == 0 }
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    fn stop_native_process(&self, _slug: &str, pid: i32) -> Result<(), String> {
        if pid <= 0 {
            return Ok(());
        }
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!("failed to stop pid {pid}: {err}"));
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let out = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .output()
                .map_err(|e| format!("failed to run taskkill for pid {pid}: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("not found") {
                    return Err(format!("taskkill pid {pid} failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(())
        }
    }

    fn remove_native_firewall(
        &self,
        slug: &str,
        bin_path: &str,
    ) -> Result<FirewallRemoval, String> {
        let rule_name = firewall_rule_name(slug, bin_path);
        #[cfg(windows)]
        {
            let out = std::process::Command::new("netsh")
                .args([
                    "advfirewall",
                    "firewall",
                    "delete",
                    "rule",
                    &format!("name={rule_name}"),
                ])
                .output()
                .map_err(|e| format!("failed to remove firewall rule {rule_name}: {e}"))?;
            if !out.status.success() {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
                .to_ascii_lowercase();
                if combined.contains("no rules match") {
                    return Ok(FirewallRemoval::NotFound(rule_name));
                }
                return Err(format!(
                    "failed to remove firewall rule {rule_name}: {}",
                    combined.trim()
                ));
            }
            Ok(FirewallRemoval::Removed(rule_name))
        }
        #[cfg(not(windows))]
        {
            Ok(FirewallRemoval::Removed(rule_name))
        }
    }
}

/// Outcome of `remove_native_earners_with_hooks`.
pub struct NativeRemovalSummary {
    pub removed: Vec<String>,
    pub notes: Vec<String>,
}

/// Stop every native earner listed in `<appDir>/native/state.json` whose PID passes
/// `entry_is_ours`, remove its firewall rule if any (recording any missing rule in
/// `notes`), and THEN remove its folder and `state.json` (M6).
pub fn remove_native_earners_with_hooks(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
) -> Result<NativeRemovalSummary, String> {
    let native_dir = app_dir.join("native");
    if !native_dir.exists() {
        return Ok(NativeRemovalSummary {
            removed: Vec::new(),
            notes: Vec::new(),
        });
    }
    let mut removed = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();

    if let Some(reg) = load_native_registry(app_dir)? {
        for (slug, entry) in &reg.entries {
            if entry.pid > 0 {
                if entry_is_ours(entry, hooks) {
                    if let Err(e) = hooks.stop_native_process(slug, entry.pid) {
                        errors.push(format!("{slug} (stop): {e}"));
                        continue;
                    }
                } else {
                    notes.push(format!(
                        "Skipped PID {} for native earner {slug} (process identity did not match).",
                        entry.pid
                    ));
                }
            }
            if !entry.firewall_block.is_empty() {
                match hooks.remove_native_firewall(slug, &entry.bin_path) {
                    Ok(FirewallRemoval::Removed(_)) => {}
                    Ok(FirewallRemoval::NotFound(rule)) => {
                        notes.push(format!(
                            "Expected firewall rule was not found (no rules matched): {rule}"
                        ));
                    }
                    Err(e) => {
                        errors.push(format!("{slug} (firewall): {e}"));
                        continue;
                    }
                }
            }
            let slug_dir = native_dir.join(slug);
            if slug_dir.exists()
                && let Err(e) = hooks.remove_dir_all(&slug_dir)
            {
                errors.push(format!("{slug} (delete): {e}"));
                continue;
            }
            removed.push(slug.clone());
        }
    }

    if errors.is_empty() {
        let state_path = native_dir.join("state.json");
        if state_path.exists() {
            let _ = fs::remove_file(&state_path);
        }
        Ok(NativeRemovalSummary { removed, notes })
    } else {
        Err(errors.join("; "))
    }
}

/// Execute the `--uninstall-cleanup` sequence. Every step runs even if an earlier
/// step failed; exit code is 1 if any step failed, 0 otherwise.
pub fn run_uninstall(
    app_dir: &Path,
    opts: &UninstallOptions,
    helper: &dyn HelperManager,
    keychain: &dyn KeychainBackend,
    hooks: &dyn UninstallHooks,
) -> UninstallReport {
    let mut report = UninstallReport::default();

    // 1. Stop and uninstall background helper.
    let _ = helper.stop();
    match helper.status() {
        Err(err) => report
            .failures
            .push(format!("helper status check failed: {err}")),
        Ok(st) if !st.installed => {
            report
                .lines
                .push("No background helper was registered.".to_owned());
        }
        Ok(st) => match helper.uninstall() {
            Ok(()) => report
                .lines
                .push(format!("Removed background helper ({}).", st.label)),
            Err(err) => report.failures.push(format!(
                "failed to remove background helper ({}): {err}",
                st.label
            )),
        },
    }

    // 2. Disarm RunOnce value.
    match hooks.disarm_run_once() {
        Ok(()) => report
            .lines
            .push("Removed setup resume entry (!CashPilotResumeSetup).".to_owned()),
        Err(err) => report
            .failures
            .push(format!("failed to remove RunOnce entry: {err}")),
    }

    // 3. Optionally remove Docker earners.
    if opts.remove_earners {
        match hooks.remove_containers() {
            Ok(names) if names.is_empty() => {
                report
                    .lines
                    .push("No CashPilot earner containers found.".to_owned());
            }
            Ok(names) => {
                report.lines.push(format!(
                    "Removed {} earner container(s): {}",
                    names.len(),
                    names.join(", ")
                ));
            }
            Err(err) => report
                .failures
                .push(format!("failed to remove earner containers: {err}")),
        }
    } else {
        report
            .lines
            .push("Kept earner containers (--remove-earners not set).".to_owned());
    }

    // 4. Stop verified native earners, remove their firewall rules, then remove their folders (M6).
    if opts.remove_earners || opts.delete_data {
        match remove_native_earners_with_hooks(app_dir, hooks) {
            Ok(summary) => {
                report.lines.extend(summary.notes);
                if !summary.removed.is_empty() {
                    report.lines.push(format!(
                        "Removed {} native earner(s): {}",
                        summary.removed.len(),
                        summary.removed.join(", ")
                    ));
                }
            }
            Err(err) => report
                .failures
                .push(format!("failed to remove native earners: {err}")),
        }
    }

    // 5. Optionally delete keychain secrets and the resolved app folder.
    //    Minor 1 & 2: validate `safe_data_dir_for_delete` BEFORE deleting keychain secrets!
    if opts.delete_data {
        let home = hooks.user_home();
        match safe_data_dir_for_delete(app_dir, home.as_deref()) {
            Err(err) => report
                .failures
                .push(format!("refused to delete unsafe data folder: {err}")),
            Ok(()) => {
                match delete_all_keychain_secrets(keychain) {
                    Ok(()) => report
                        .lines
                        .push("Removed saved keychain entries.".to_owned()),
                    Err(err) => report
                        .failures
                        .push(format!("failed to remove keychain entries: {err}")),
                }
                match hooks.remove_dir_all(app_dir) {
                    Ok(()) => report
                        .lines
                        .push(format!("Deleted data folder: {}", app_dir.display())),
                    Err(err) => report.failures.push(format!(
                        "failed to delete data folder {}: {err}",
                        app_dir.display()
                    )),
                }
            }
        }
    } else {
        report
            .lines
            .push(format!("Kept data folder: {}", app_dir.display()));
    }

    // 6. Never delete the Secure VM folder; note if present.
    if let Some(vm_dir) = hooks.secure_vm_dir()
        && vm_dir.exists()
    {
        report.lines.push(format!(
            "Kept Secure VM data folder (never removed by uninstall): {}",
            vm_dir.display()
        ));
    }

    report.exit_code = if report.failures.is_empty() { 0 } else { 1 };
    report
}
