//! Persisted UUID v4 `client_id` and `new_client_id` merge state (§4 row 4, matrix row 32).
//!
//! Stored at `<appDir>/data/.client_id` (0600) so it survives a rollback to
//! Desktop 2.3.0 (which rewrites `config.json` and drops unknown fields).
//!
//! Merge semantics:
//! - On an upgraded install (or when a legacy hostname `client_id` was used by 2.x),
//!   Desktop persists a UUID v4 and records `legacy_hostname` with `merged = false`.
//! - Every heartbeat sends `client_id = legacy_hostname` and `new_client_id = uuid`
//!   until the server confirms the merge (200 OK). If the first merge heartbeat is
//!   lost, the next heartbeat retries the exact same `(legacy_hostname, uuid)` pair.
//! - Once confirmed, `confirm_merge()` persists `merged = true`, and subsequent
//!   heartbeats send `client_id = uuid` with `new_client_id = ""`.

use crate::crypto::write_private_atomic;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const CLIENT_ID_FILE: &str = ".client_id";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientIdentity {
    /// Persisted UUID v4 for Desktop 3.0+.
    pub id: String,
    /// Legacy hostname `client_id` used by Desktop 2.x (if upgraded from 2.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_hostname: Option<String>,
    /// True once the upstream server has confirmed the `new_client_id` merge
    /// (or on a fresh 3.0 install that never reported under a hostname).
    #[serde(default)]
    pub merged: bool,
}

/// The `(client_id, new_client_id)` pair to put on the next heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatIdentity {
    pub client_id: String,
    pub new_client_id: Option<String>,
}

impl ClientIdentity {
    pub fn file_path(app_dir: &Path) -> PathBuf {
        app_dir.join("data").join(CLIENT_ID_FILE)
    }

    /// Load existing `.client_id` or initialize a new persisted UUID v4.
    ///
    /// When `legacy_hostname` is `Some(host)` (an upgraded 2.x install), the new
    /// record starts with `merged = false` so heartbeats send `(host, uuid)` until
    /// confirmed. On a fresh 3.0 install (`legacy_hostname = None`), `merged = true`.
    /// Idempotent: if `.client_id` already exists, it is returned unchanged.
    pub fn load_or_init(app_dir: &Path, legacy_hostname: Option<&str>) -> Result<Self, String> {
        let path = Self::file_path(app_dir);
        if path.exists() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read data/.client_id: {e}"))?;
            let parsed: Self = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse data/.client_id: {e}"))?;
            if Uuid::parse_str(&parsed.id).is_err() {
                return Err(format!("invalid UUID in data/.client_id: {}", parsed.id));
            }
            return Ok(parsed);
        }

        let legacy = legacy_hostname
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let identity = Self {
            id: Uuid::new_v4().to_string(),
            merged: legacy.is_none(),
            legacy_hostname: legacy,
        };
        identity.save(app_dir)?;
        Ok(identity)
    }

    /// Return the identity fields to send on the next heartbeat.
    pub fn heartbeat_identity(&self) -> HeartbeatIdentity {
        if !self.merged
            && let Some(ref legacy) = self.legacy_hostname
        {
            return HeartbeatIdentity {
                client_id: legacy.clone(),
                new_client_id: Some(self.id.clone()),
            };
        }
        HeartbeatIdentity {
            client_id: self.id.clone(),
            new_client_id: None,
        }
    }

    /// Mark the merge as confirmed by the server and persist `.client_id`.
    /// Call this ONLY after the server acknowledges a heartbeat carrying `new_client_id`.
    pub fn confirm_merge(&mut self, app_dir: &Path) -> Result<(), String> {
        if self.merged {
            return Ok(());
        }
        self.merged = true;
        self.save(app_dir)
    }

    fn save(&self, app_dir: &Path) -> Result<(), String> {
        let path = Self::file_path(app_dir);
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("failed to serialize .client_id: {e}"))?;
        write_private_atomic(&path, &bytes)
            .map_err(|e| format!("failed to write data/.client_id: {e}"))
    }
}

/// Detect this computer's hostname matching Go `internal/runtime/runtime.go:1577-1582`
/// (falling back to `"desktop"`).
pub fn device_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h.trim().to_owned();
    }
    if let Ok(h) = std::env::var("COMPUTERNAME")
        && !h.trim().is_empty()
    {
        return h.trim().to_owned();
    }
    "desktop".to_owned()
}
