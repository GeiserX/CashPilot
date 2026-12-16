//! macOS host firewall helpers (`socketfilterfw` / Application Firewall).
//!
//! On macOS, CashPilot's server-commands API does not require an OS firewall rule by
//! default (`rule_needed()` is `false`, matching Go), because macOS's Application
//! Firewall is opt-in and binds cleanly on private interfaces. When explicitly queried
//! or managed via [`crate::OsFirewall`], this module inspects/updates `socketfilterfw`
//! without ever invoking a shell.

use cashpilot_desktop_app::{FirewallError, FirewallRuleSpec, FirewallRuleState};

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
