//! What a browser desktop is, as the worker, the server and the page all see it. No I/O, and
//! it compiles to WASM.
#![forbid(unsafe_code)]

mod extension;
mod id;
mod security;

pub use extension::{
    AuthState, ExtensionId, ExtensionState, InvalidExtensionId, Provider, ProviderTerms,
    TermsState, is_web_page,
};
pub use id::{DEFAULT_INSTANCE_ID, InstanceId, InstanceIdError, is_valid_instance_id};
pub use security::{CheckId, CheckOutcome, SecurityCheck, SecurityPosture, SecurityScorecard};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceStatus {
    #[default]
    Stopped,
    /// The image is being pulled, or the container was started and its display is not up yet.
    Starting,
    Running,
    /// The worker stopped it, because its fence or its tunnel cannot be trusted. It starts
    /// again by itself when that is back.
    Held,
    Error,
    /// A later worker's word. It says nothing about whether the browser runs.
    #[serde(other)]
    Unknown,
}

/// How a browser reaches the internet. There is no third way: without a proven fence or a
/// tunnel the worker does not start it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum Route {
    /// The worker's own line, behind the LAN fence.
    #[default]
    Fenced,
    /// One of the owner's proxies. The browser lives inside the tunnel's network.
    Proxy { proxy_id: i64 },
    /// Only in an answer: the worker did not say, or used a later version's word. A request
    /// with it is refused.
    #[serde(other)]
    Unknown,
}

impl Route {
    fn unknown() -> Self {
        Self::Unknown
    }
}

/// One browser desktop on one worker. The worker answers with this, and the server adds which
/// worker it came from.
///
/// The worker can be newer than the server. So a word that this version does not know becomes
/// the value that proves the least, and never costs the owner the whole list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopInstance {
    pub id: InstanceId,
    pub name: String,
    pub status: InstanceStatus,
    /// Why it is held or failed, in words for the owner. Never a secret.
    #[serde(default)]
    pub status_detail: Option<String>,
    /// The `{"code", "params"}` of `status_detail`, from a worker to its server. The server puts
    /// it into the language of the page and does not pass it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<serde_json::Value>,
    /// What the owner should look at while it keeps running, in words. Never a secret.
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default = "Route::unknown")]
    pub route: Route,
    /// Catalog services whose extension this browser must have, with what the probe saw.
    #[serde(default)]
    pub extensions: Vec<ExtensionState>,
    /// `None` when it is not running: a stopped browser shows no shield.
    #[serde(default)]
    pub security: Option<SecurityScorecard>,
    /// Chrome's version, from the image's label.
    #[serde(default)]
    pub chrome_version: Option<String>,
    /// The registry has a newer build of the image.
    #[serde(default)]
    pub update_available: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_without_warnings_has_none() {
        let json = serde_json::json!({"id": "default", "name": "Browser", "status": "running"});
        let instance: DesktopInstance = serde_json::from_value(json).unwrap();
        assert!(instance.warnings.is_empty());
        assert_eq!(instance.route, Route::Unknown);
    }

    /// Every field of an answer that holds one of a fixed set of words.
    #[test]
    fn a_later_workers_words_prove_nothing_and_lose_nothing() {
        let id = "flemjfpeajijmofcpgfgckfbmomdflck";
        let checks: Vec<_> = CheckId::ALL
            .into_iter()
            .map(|id| serde_json::json!({"id": id, "outcome": "pass", "detail": ""}))
            .collect();
        let good = serde_json::json!([{
            "id": "default", "name": "Browser", "status": "running",
            "route": {"via": "fenced"},
            "extensions": [{"slug": "a", "extension_id": id, "installed": true, "auth": "logged_in",
                "provider": {"terms": {"state": "allows_servers",
                    "source": "https://a.example/terms", "checked_on": "2027-01-01"}}}],
            "security": {"posture": "proven_safe", "checks": checks, "checked_at": 1},
        }, {"id": "two", "name": "Second", "status": "stopped"}]);
        let read = |json: serde_json::Value| -> Vec<DesktopInstance> {
            serde_json::from_value(json).unwrap()
        };
        let card = |all: &[DesktopInstance]| all[0].security.clone().unwrap();
        let known = read(good.clone());
        assert_eq!(known[0].status, InstanceStatus::Running);
        assert_eq!(known[0].route, Route::Fenced);
        assert_eq!(known[0].extensions[0].auth, AuthState::LoggedIn);
        assert!(known[0].extensions[0].provider.terms_allow_servers());
        assert_eq!(card(&known).posture, SecurityPosture::ProvenSafe);

        let with = |path: &str| {
            let mut json = good.clone();
            *json.pointer_mut(path).unwrap() = "a_later_word".into();
            let all = read(json);
            assert_eq!(all.len(), 2, "{path}");
            all
        };
        assert_eq!(with("/0/status")[0].status, InstanceStatus::Unknown);
        assert_eq!(with("/0/route/via")[0].route, Route::Unknown);
        let auth = with("/0/extensions/0/auth");
        assert_eq!(auth[0].extensions[0].auth, AuthState::Unknown);
        let terms = with("/0/extensions/0/provider/terms/state");
        assert!(!terms[0].extensions[0].provider.terms_allow_servers());
        let posture = card(&with("/0/security/posture"));
        assert_eq!(posture.posture, SecurityPosture::Unverified);
        // The network check is the first one.
        let outcome = card(&with("/0/security/checks/0/outcome"));
        assert_eq!(outcome.checks[0].outcome, CheckOutcome::Unverified);
        assert_eq!(outcome.posture, SecurityPosture::Unverified);
        let check = card(&with("/0/security/checks/5/id"));
        assert_eq!(check.checks[5].id, CheckId::Unknown);
        assert_eq!(check.posture, SecurityPosture::FencedUnverified);
    }
}
