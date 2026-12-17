//! Linux host firewall helpers (`nft` / `ufw` command builders and parsers).
//!
//! On Linux, CashPilot's server-commands API does not require an OS firewall rule by
//! default (`rule_needed()` is `false`, matching Go). When explicitly managed through
//! [`crate::OsFirewall`], this module builds deterministic `nft` statements tagged with
//! a rule comment so rules can be inspected and removed cleanly.

use cashpilot_desktop_app::{FirewallError, FirewallRuleSpec, FirewallRuleState};

/// Build an `nft` rule comment tag for `id`.
pub fn nft_comment(id: &str) -> String {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    format!("cashpilot:{clean}")
}

/// Build the `nft` rule specifications for an inbound allow rule on `spec.port`: one
/// rule per address family. `nft` cannot match `ip saddr` and `ip6 saddr` in one rule,
/// so a spec with IPv4 and IPv6 subnets (the server-commands spec has both) gets an
/// `ip` rule and an `ip6` rule. A spec with no subnets gets one rule for every source.
///
/// Validates `protocol` (`tcp` or `udp` only) and every subnet in `remote_subnets`
/// as a strict CIDR before emitting `nft` tokens so untrusted input can never inject
/// `nft` syntax.
pub fn build_nft_rule_args(spec: &FirewallRuleSpec) -> Result<Vec<Vec<String>>, FirewallError> {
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
    if !matches!(proto.as_str(), "tcp" | "udp") {
        return Err(FirewallError::Failed(format!(
            "unsupported Linux firewall protocol {:?}",
            spec.protocol
        )));
    }
    let mut v4: Vec<String> = Vec::new();
    let mut v6: Vec<String> = Vec::new();
    for raw in &spec.remote_subnets {
        let norm = crate::windows::normalize_cidr_or_mask(raw).ok_or_else(|| {
            FirewallError::Failed(format!("invalid Linux firewall subnet {raw:?}"))
        })?;
        if norm.contains(':') {
            v6.push(norm);
        } else {
            v4.push(norm);
        }
    }
    let rule = |source: Option<(&str, &[String])>| {
        let mut args = vec![
            "add".to_owned(),
            "rule".to_owned(),
            "inet".to_owned(),
            "cashpilot".to_owned(),
            "input".to_owned(),
        ];
        if let Some((family, nets)) = source {
            args.push(family.to_owned());
            args.push("saddr".to_owned());
            args.push(format!("{{ {} }}", nets.join(", ")));
        }
        args.push(proto.clone());
        args.push("dport".to_owned());
        args.push(spec.port.to_string());
        args.push("accept".to_owned());
        args.push("comment".to_owned());
        args.push(format!("\"{}\"", nft_comment(&spec.id)));
        args
    };
    let mut rules = Vec::new();
    if !v4.is_empty() {
        rules.push(rule(Some(("ip", &v4))));
    }
    if !v6.is_empty() {
        rules.push(rule(Some(("ip6", &v6))));
    }
    if rules.is_empty() {
        rules.push(rule(None));
    }
    Ok(rules)
}

/// The verdict of one `nft list` rule line: the statement words before the rule's
/// `comment "..."` and `# handle` parts, so a comment that contains `drop` cannot turn
/// an `accept` rule into a block.
fn nft_verdict_is_block(line: &str) -> bool {
    let statement = line.split(" comment \"").next().unwrap_or(line);
    let statement = statement.split(" # handle ").next().unwrap_or(statement);
    statement
        .split_whitespace()
        .any(|word| word == "drop" || word == "reject")
}

/// Parse `nft -a list chain inet cashpilot input` output for a tagged rule.
pub fn parse_nft_chain_output(output: &str, id: &str) -> FirewallRuleState {
    let needle = format!("comment \"{}\"", nft_comment(id));
    for line in output.lines() {
        if line.contains(&needle) {
            let action = if nft_verdict_is_block(line) {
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
