//! What a browser desktop is, as the worker, the server and the page all see it. No I/O, and
//! it compiles to WASM.
#![forbid(unsafe_code)]

mod extension;
mod id;
mod security;

pub use extension::{
    AuthState, ExtensionId, ExtensionState, InvalidExtensionId, Provider, ProviderTerms, TermsState,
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
}

/// One browser desktop on one worker. The worker answers with this, and the server adds which
/// worker it came from.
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
    #[serde(default)]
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
    }
}
