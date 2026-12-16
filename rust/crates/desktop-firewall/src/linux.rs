//! Linux host firewall helpers (`nft` / `ufw` command builders and parsers).
//!
//! On Linux, CashPilot's server-commands API does not require an OS firewall rule by
//! default (`rule_needed()` is `false`, matching Go). When explicitly managed through
//! [`crate::OsFirewall`], this module builds deterministic `nft` statements tagged with
//! a rule comment so rules can be inspected and removed cleanly.

use cashpilot_desktop_app::{FirewallError, FirewallRuleSpec, FirewallRuleState};
#[cfg(target_os = "linux")]
use tokio_util::sync::CancellationToken;

/// Build an `nft` rule comment tag for `id`.
pub fn nft_comment(id: &str) -> String {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    format!("cashpilot:{clean}")
}

/// Build an `nft` rule specification for an inbound TCP allow rule on `spec.port`.
pub fn build_nft_rule_args(spec: &FirewallRuleSpec) -> Result<Vec<String>, FirewallError> {
    if spec.port == 0 {
        return Err(FirewallError::Failed(
            "Linux firewall rule requires a non-zero port".to_owned(),
        ));
    }
    let proto = if spec.protocol.is_empty() {
        "tcp".to_owned()
    } else {
        spec.protocol.to_ascii_lowercase()
    };
    let mut args = vec![
        "add".to_owned(),
        "rule".to_owned(),
        "inet".to_owned(),
        "cashpilot".to_owned(),
        "input".to_owned(),
    ];
    if !spec.remote_subnets.is_empty() {
        let v4: Vec<&str> = spec
            .remote_subnets
            .iter()
            .map(String::as_str)
            .filter(|s| !s.contains(':'))
            .collect();
        if !v4.is_empty() {
            args.push("ip".to_owned());
            args.push("saddr".to_owned());
            args.push(format!("{{ {} }}", v4.join(", ")));
        }
    }
    args.push(proto);
    args.push("dport".to_owned());
    args.push(spec.port.to_string());
    args.push("accept".to_owned());
    args.push("comment".to_owned());
    args.push(format!("\"{}\"", nft_comment(&spec.id)));
    Ok(args)
}

/// Parse `nft -a list chain inet cashpilot input` output for a tagged rule.
pub fn parse_nft_chain_output(output: &str, id: &str) -> FirewallRuleState {
    let needle = format!("comment \"{}\"", nft_comment(id));
    for line in output.lines() {
        if line.contains(&needle) {
            let action = if line.contains("drop") || line.contains("reject") {
                "Block"
            } else {
                "Allow"
            };
            return FirewallRuleState {
                found: true,
                program: String::new(),
                enabled: true,
                direction: "Inbound".to_owned(),
                action: action.to_owned(),
                profile: "nftables".to_owned(),
            };
        }
    }
    FirewallRuleState::default()
}

/// Extract nftables rule handles matching `id` from `nft -a list chain ...` output.
pub fn parse_nft_handles(output: &str, id: &str) -> Vec<String> {
    let needle = format!("comment \"{}\"", nft_comment(id));
    let mut handles = Vec::new();
    for line in output.lines() {
        if line.contains(&needle)
            && let Some((_, tail)) = line.rsplit_once("# handle ")
        {
            let h = tail.trim();
            if !h.is_empty() && h.chars().all(|c| c.is_ascii_digit()) {
                handles.push(h.to_owned());
            }
        }
    }
    handles
}

#[cfg(target_os = "linux")]
pub(crate) async fn read_rule_os(
    id: &str,
    cancel: CancellationToken,
) -> Result<FirewallRuleState, FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let child = Command::new("nft")
        .args(["-a", "list", "chain", "inet", "cashpilot", "input"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Unsupported(format!("nft unavailable: {e}")))?;
    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(FirewallError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("nft failed: {e}")))?
        }
    };
    if !output.status.success() {
        return Ok(FirewallRuleState::default());
    }
    Ok(parse_nft_chain_output(
        &String::from_utf8_lossy(&output.stdout),
        id,
    ))
}

#[cfg(target_os = "linux")]
pub(crate) async fn ensure_rule_os(
    spec: &FirewallRuleSpec,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    use tokio::process::Command;

    let args = build_nft_rule_args(spec)?;
    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let child = Command::new("nft")
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| FirewallError::Unsupported(format!("nft unavailable: {e}")))?;
    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(FirewallError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|e| FirewallError::Failed(format!("nft failed: {e}")))?
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.contains("Operation not permitted") {
            return Err(FirewallError::ElevationRequired(stderr));
        }
        return Err(FirewallError::Failed(stderr));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) async fn remove_rule_os(
    id: &str,
    cancel: CancellationToken,
) -> Result<(), FirewallError> {
    use tokio::process::Command;

    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    let list = Command::new("nft")
        .args(["-a", "list", "chain", "inet", "cashpilot", "input"])
        .output()
        .await
        .map_err(|e| FirewallError::Unsupported(format!("nft unavailable: {e}")))?;
    if !list.status.success() {
        return Ok(());
    }
    let handles = parse_nft_handles(&String::from_utf8_lossy(&list.stdout), id);
    for handle in handles {
        let out = Command::new("nft")
            .args([
                "delete",
                "rule",
                "inet",
                "cashpilot",
                "input",
                "handle",
                &handle,
            ])
            .output()
            .await
            .map_err(|e| FirewallError::Failed(format!("nft delete failed: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            if stderr.contains("Operation not permitted") {
                return Err(FirewallError::ElevationRequired(stderr));
            }
            return Err(FirewallError::Failed(stderr));
        }
    }
    Ok(())
}
