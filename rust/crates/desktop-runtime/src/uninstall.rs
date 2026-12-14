//! `--uninstall-cleanup [--remove-earners] [--delete-data] [--data-dir <path>]`
//! (§7 #26, matrix rows 26 & 31).
//!
//! Mirrors Go `uninstall.go`:
//! - Always stops & removes the background helper and disarms the Windows RunOnce entry.
//! - Removes earner containers only with `--remove-earners`.
//! - Removes native earners with either `--remove-earners` or `--delete-data`.
//! - Deletes keychain secrets and the (custom or default) app data folder only with
//!   `--delete-data`, guarded by `safe_data_dir`.
//! - Never removes the Secure VM data folder.

use crate::helper::HelperManager;
use crate::keychain::{KeychainBackend, delete_all_keychain_secrets};
use crate::paths::safe_data_dir;
use std::fs;
use std::path::{Path, PathBuf};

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

/// Pluggable hooks for machine-touching uninstall actions so the whole sequence
/// is tested deterministically on every OS.
pub trait UninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String>;
    fn remove_containers(&self) -> Result<Vec<String>, String>;
    fn remove_native_earners(&self, app_dir: &Path) -> Result<Vec<String>, String>;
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
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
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
            .output();
        let Ok(list) = list else {
            return Ok(Vec::new());
        };
        if !list.status.success() {
            return Ok(Vec::new());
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
        let out = cmd.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        Ok(ids)
    }

    fn remove_native_earners(&self, app_dir: &Path) -> Result<Vec<String>, String> {
        let native_dir = app_dir.join("native");
        if !native_dir.exists() {
            return Ok(Vec::new());
        }
        let mut removed = Vec::new();
        for entry in fs::read_dir(&native_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
                removed.push(name);
            }
        }
        let state = native_dir.join("state.json");
        if state.exists() {
            let _ = fs::remove_file(&state);
        }
        Ok(removed)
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

    // 4. Remove native earners when either remove_earners or delete_data is set.
    if opts.remove_earners || opts.delete_data {
        match hooks.remove_native_earners(app_dir) {
            Ok(names) if !names.is_empty() => {
                report.lines.push(format!(
                    "Removed {} native earner(s): {}",
                    names.len(),
                    names.join(", ")
                ));
            }
            Ok(_) => {}
            Err(err) => report
                .failures
                .push(format!("failed to remove native earners: {err}")),
        }
    }

    // 5. Optionally delete keychain secrets and the resolved app folder.
    if opts.delete_data {
        match delete_all_keychain_secrets(keychain) {
            Ok(()) => report
                .lines
                .push("Removed saved keychain entries.".to_owned()),
            Err(err) => report
                .failures
                .push(format!("failed to remove keychain entries: {err}")),
        }
        let home = hooks.user_home();
        match safe_data_dir(app_dir, home.as_deref()) {
            Err(err) => report
                .failures
                .push(format!("refused to delete unsafe data folder: {err}")),
            Ok(()) => match hooks.remove_dir_all(app_dir) {
                Ok(()) => report
                    .lines
                    .push(format!("Deleted data folder: {}", app_dir.display())),
                Err(err) => report.failures.push(format!(
                    "failed to delete data folder {}: {err}",
                    app_dir.display()
                )),
            },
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
