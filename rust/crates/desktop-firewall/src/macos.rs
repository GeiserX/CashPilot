//! macOS host firewall helpers (`socketfilterfw` / Application Firewall).
//!
//! On macOS, CashPilot's server-commands API does not require an OS firewall rule by
//! default (`rule_needed()` is `false`, matching Go), because macOS's Application
//! Firewall is opt-in and binds cleanly on private interfaces. When explicitly queried
//! or managed via [`crate::OsFirewall`], this module inspects/updates `socketfilterfw`
//! without ever invoking a shell.

use cashpilot_desktop_app::{FirewallError, FirewallRuleSpec, FirewallRuleState};
#[cfg(target_os = "macos")]
use tokio_util::sync::CancellationToken;

/// Canonical path to Apple's Application Firewall CLI.
pub const SOCKETFILTERFW_PATH: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";

/// Build the `socketfilterfw` arguments to inspect an application entry.
pub fn list_apps_args() -> &'static [&'static str] {
    &["--listapps"]
}

/// Build the `socketfilterfw` arguments to allow `program`.
pub fn allow_app_args(program: &str) -> Vec<String> {
    vec![
        "--add".to_owned(),
        program.to_owned(),
        "--unblockapp".to_owned(),
        program.to_owned(),
    ]
}

/// Build the `socketfilterfw` arguments to remove `program`.
pub fn remove_app_args(program: &str) -> Vec<String> {
    vec!["--remove".to_owned(), program.to_owned()]
}

/// Parse `socketfilterfw --listapps` output for `target_program`.
pub fn parse_listapps_output(output: &str, target_program: &str) -> FirewallRuleState {
    let mut current_program: Option<String> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((_, rest)) = trimmed.split_once(" : ") {
            let candidate = rest.trim();
            if candidate == target_program {
                current_program = Some(candidate.to_owned());
                continue;
            } else {
                current_program = None;
            }
        }
        if let Some(ref prog) = current_program {
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("allow incoming connections") {
                return FirewallRuleState {
                    found: true,
                    program: prog.clone(),
                    enabled: true,
                    direction: "Inbound".to_owned(),
                    action: "Allow".to_owned(),
                    profile: "ApplicationFirewall".to_owned(),
                };
            }
            if lower.contains("block incoming connections") {
                return FirewallRuleState {
                    found: true,
                    program: prog.clone(),
                    enabled: true,
                    direction: "Inbound".to_owned(),
                    action: "Block".to_owned(),
                    profile: "ApplicationFirewall".to_owned(),
                };
            }
        }
    }
    FirewallRuleState::default()
}

/// Validate a macOS firewall rule spec before invoking `socketfilterfw`.
pub fn validate_spec(spec: &FirewallRuleSpec) -> Result<(), FirewallError> {
    if spec.program.trim().is_empty() {
        return Err(FirewallError::Failed(
            "macOS firewall rule requires a program path".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) async fn read_rule_os(
    program_or_id: &str,
    cancel: CancellationToken,
) -> Result<FirewallRuleState, FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let child = Command::new(SOCKETFILTERFW_PATH)
        .args(list_apps_args())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Failed(format!("failed to start socketfilterfw: {e}")))?;

    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(FirewallError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("socketfilterfw failed: {e}")))?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(FirewallError::Failed(format!(
            "socketfilterfw --listapps failed: {stderr}"
        )));
    }
    Ok(parse_listapps_output(
        &String::from_utf8_lossy(&output.stdout),
        program_or_id,
    ))
}

#[cfg(target_os = "macos")]
pub(crate) async fn ensure_rule_os(
    spec: &FirewallRuleSpec,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    use tokio::process::Command;

    validate_spec(spec)?;
    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let args = allow_app_args(&spec.program);
    let child = Command::new(SOCKETFILTERFW_PATH)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Failed(format!("failed to start socketfilterfw: {e}")))?;
    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(FirewallError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("socketfilterfw failed: {e}")))?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.to_ascii_lowercase().contains("root")
            || stderr.to_ascii_lowercase().contains("permission")
        {
            return Err(FirewallError::ElevationRequired(stderr));
        }
        return Err(FirewallError::Failed(stderr));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) async fn remove_rule_os(
    program_or_id: &str,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let args = remove_app_args(program_or_id);
    let child = Command::new(SOCKETFILTERFW_PATH)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Failed(format!("failed to start socketfilterfw: {e}")))?;
    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(FirewallError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("socketfilterfw failed: {e}")))?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.to_ascii_lowercase().contains("root")
            || stderr.to_ascii_lowercase().contains("permission")
        {
            return Err(FirewallError::ElevationRequired(stderr));
        }
        return Err(FirewallError::Failed(stderr));
    }
    Ok(())
}
