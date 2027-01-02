//! Fleet identity keys, self-signed X.509 certificates, and the 8443 TLS 1.3 listener.
//!
//! Interop-compatible with CashPilot 3.x `app/fleet_tls.py` (docs/fleet-transport.md, step 2a):
//! RFC 8410 PKCS#8 v1 `.identity_key`, P-256 `.tls_key`, `[leaf, identity]` `.tls_chain.pem`,
//! SHA-1 SKI/AKI, and bidirectional pinned-chain verification.
#![forbid(unsafe_code)]

pub mod cert;
pub mod connections;
pub mod identity;
pub mod listener;
pub mod pinned;

use std::{fmt, net::SocketAddr, sync::Arc};

use serde::{Deserialize, Serialize};

pub const IDENTITY_KEY_FILE: &str = ".identity_key";
pub const TLS_KEY_FILE: &str = ".tls_key";
pub const TLS_CHAIN_FILE: &str = ".tls_chain.pem";
pub const LOCK_FILE: &str = ".fleet_tls.lock";
/// A paired worker's copy of its server's endpoint id (docs/fleet-transport.md section 7.5).
pub const UI_PIN_FILE: &str = ".ui_pin";
pub const DEFAULT_FLEET_PORT: u16 = 8443;
pub const SHORT_ID_LEN: usize = 10;

/// The only routes the 8443 fleet listener forwards (exact raw path, POST only).
pub const FLEET_ROUTES: &[&str] = &[
    "/api/workers/heartbeat",
    "/api/workers/earnings-import",
    "/api/workers/retire",
];

/// Who sent a request to the fleet port. A request without this extension came in over the
/// dashboard port.
#[derive(Clone)]
pub struct FleetPeer {
    /// The identity the TLS handshake proved, or `None` when the client sent no certificate.
    pub endpoint_id: Option<String>,
    pub addr: SocketAddr,
    pub connection: Arc<connections::Registered>,
}

/// Format a 32-byte raw Ed25519 public key as 64 lowercase hex characters.
pub fn endpoint_id(raw_public_key: &[u8; 32]) -> String {
    hex::encode(raw_public_key)
}

/// The first 10 hex characters of an endpoint id (display only, never for comparison).
pub fn short_id(eid: &str) -> &str {
    let end = eid.len().min(SHORT_ID_LEN);
    &eid[..end]
}

/// Parse a 64-hex-character `CASHPILOT_UI_KEY` endpoint id into 32 raw bytes.
pub fn parse_endpoint_id(value: &str) -> Result<[u8; 32], ParseEndpointIdError> {
    let text = value.trim().to_ascii_lowercase();
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(ParseEndpointIdError);
    }
    let bytes = hex::decode(text).map_err(|_| ParseEndpointIdError)?;
    bytes.try_into().map_err(|_| ParseEndpointIdError)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseEndpointIdError;

impl fmt::Display for ParseEndpointIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CASHPILOT_UI_KEY must be the 64 hex characters of an endpoint id")
    }
}

impl std::error::Error for ParseEndpointIdError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusState {
    Running,
    Off,
    BrokenKey,
    Unreadable,
    LooseKey,
    Unwritable,
    ListenerFailed,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct Status {
    pub state: StatusState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Status {
    pub fn off() -> Self {
        Self {
            state: StatusState::Off,
            port: None,
            endpoint_id: None,
            path: None,
            error: None,
        }
    }

    pub fn running(port: u16, endpoint_id: String) -> Self {
        Self {
            state: StatusState::Running,
            port: Some(port),
            endpoint_id: Some(endpoint_id),
            path: None,
            error: None,
        }
    }
}
