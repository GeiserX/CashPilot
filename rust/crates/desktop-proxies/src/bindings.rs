//! Remaining app bindings owned by B19c. Rules follow the Go binding files listed
//! beside each function and keep approvals, consent, and wallet phrases ephemeral.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminStep {
    pub needed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "ruleName")]
    pub rule_name: Option<String>,
    #[serde(default, rename = "replaceRule")]
    pub replace_rule: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "removeRuleName")]
    pub remove_rule_name: Option<String>,
}

/// Read-only preview from Go `app_admin_step.go:12`.
pub fn deploy_admin_step(
    needs_firewall: bool,
    rule_name: impl Into<String>,
    program: impl Into<String>,
    networks: Vec<String>,
    replace_rule: bool,
) -> AdminStep {
    if !needs_firewall {
        return AdminStep::default();
    }
    AdminStep {
        needed: true,
        kind: Some("firewall_rule".into()),
        rule_name: Some(rule_name.into()),
        replace_rule,
        program: Some(program.into()),
        networks,
        ..Default::default()
    }
}
/// Approval is scoped to this call, matching `app_admin_step.go:20`.
pub fn validate_admin_approval(step: &AdminStep, approval: &AdminStep) -> Result<(), String> {
    if !step.needed {
        return Ok(());
    }
    if !approval.needed
        || approval.kind != step.kind
        || approval.rule_name != step.rule_name
        || approval.program != step.program
        || approval.networks != step.networks
        || approval.replace_rule != step.replace_rule
    {
        return Err("administrator approval does not match this deployment".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConsent {
    #[serde(rename = "textVersion")]
    pub text_version: String,
    #[serde(rename = "acceptedAt")]
    pub accepted_at: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsentService {
    pub slug: String,
    pub manual_only: bool,
    pub category: String,
    pub collector_type: String,
    pub platforms: Vec<String>,
}
const MAX_CONSENT_VERSION: usize = 64;
pub fn off_computer(platforms: &[String]) -> bool {
    !platforms.is_empty()
        && platforms.iter().all(|p| {
            matches!(
                p.trim().to_ascii_lowercase().as_str(),
                "android" | "ios" | "hardware"
            )
        })
}
pub fn check_consent_version(v: &str) -> Result<(), String> {
    if v.trim().is_empty() {
        return Err("the disclosure version is missing".into());
    }
    if v.len() > MAX_CONSENT_VERSION {
        return Err(format!(
            "the disclosure version is longer than {MAX_CONSENT_VERSION} characters"
        ));
    }
    if v.chars().any(char::is_control) {
        return Err("the disclosure version holds a control character".into());
    }
    Ok(())
}
/// Implements Go `session_consent_binding.go:28-49`, including the fail-closed
/// manual-only, mining, and platform gates.
pub fn accept_session_risk(
    consents: &mut BTreeMap<String, SessionConsent>,
    service: &ConsentService,
    version: &str,
    accepted_at: &str,
) -> Result<BTreeMap<String, SessionConsent>, String> {
    if !service.manual_only {
        return Err("session consent is only for manual services".into());
    }
    if service.category == "mining" && service.collector_type == "manual" {
        return Err("manual mining services require container isolation".into());
    }
    if off_computer(&service.platforms) {
        return Err("this service does not run on this computer".into());
    }
    check_consent_version(version)?;
    consents.insert(
        service.slug.clone(),
        SessionConsent {
            text_version: version.into(),
            accepted_at: accepted_at.into(),
        },
    );
    Ok(consents.clone())
}
pub fn revoke_session_risk(
    consents: &mut BTreeMap<String, SessionConsent>,
    slug: &str,
) -> BTreeMap<String, SessionConsent> {
    consents.remove(slug);
    consents.clone()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletChoice {
    pub mode: String,
    pub phrase: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletOutcome {
    pub created: bool,
    pub migrated: bool,
    pub address: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phrase: String,
}
#[derive(Default)]
pub struct WalletVault {
    seeds: BTreeMap<String, (String, String)>,
    reveals: BTreeMap<String, Vec<Instant>>,
}
impl WalletVault {
    pub fn put(&mut self, slug: &str, name: &str, phrase: &str) {
        self.seeds.insert(slug.into(), (name.into(), phrase.into()));
    }
    pub fn reveal(&mut self, slug: &str, typed_name: &str, now: Instant) -> Result<String, String> {
        let attempts = self.reveals.entry(slug.into()).or_default();
        attempts.retain(|t| now.duration_since(*t) < Duration::from_secs(600));
        if attempts.len() >= 3 {
            return Err("too many wallet reveal attempts".into());
        }
        attempts.push(now);
        let Some((name, phrase)) = self.seeds.get(slug) else {
            return Err("wallet seed is unavailable".into());
        };
        if !name.eq_ignore_ascii_case(typed_name.trim())
            && !slug.eq_ignore_ascii_case(typed_name.trim())
        {
            return Err("the typed service name does not match".into());
        }
        Ok(phrase.clone())
    }
}
/// The phrase is returned to the caller and never stored in an event or a result log.
pub fn wallet_deploy_outcome(
    choice: WalletChoice,
    created: bool,
    migrated: bool,
    address: String,
) -> WalletOutcome {
    WalletOutcome {
        created,
        migrated,
        address,
        phrase: if created {
            choice.phrase
        } else {
            String::new()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consent_gates_and_revoke() {
        let mut c = BTreeMap::new();
        let s = ConsentService {
            slug: "manual".into(),
            manual_only: true,
            ..Default::default()
        };
        accept_session_risk(&mut c, &s, "2026-11-24", "now").unwrap();
        assert!(revoke_session_risk(&mut c, "manual").is_empty());
    }
    #[test]
    fn admin_approval_is_exact() {
        let s = deploy_admin_step(true, "rule", "bin", vec!["lan".into()], false);
        assert!(validate_admin_approval(&s, &s).is_ok());
        let mut bad = s.clone();
        bad.replace_rule = true;
        assert!(validate_admin_approval(&s, &bad).is_err());
    }
    #[test]
    fn wallet_reveal_three_attempts() {
        let mut v = WalletVault::default();
        v.put("demo", "Demo", "one two");
        let now = Instant::now();
        assert_eq!(v.reveal("demo", "demo", now).unwrap(), "one two");
        assert!(v.reveal("demo", "wrong", now).is_err());
        assert!(v.reveal("demo", "wrong", now).is_err());
        assert!(v.reveal("demo", "demo", now).is_err());
    }
}
