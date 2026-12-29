//! Async pairing enrolment engine trait (`PairingEnroller`) for B19e (L11 / F17).
//!
//! `save_settings` delegates follower enrolment (when both server address and
//! enrolment key are supplied) to `PairingEnroller`, never publishing an
//! unconfirmed follower pairing or discarding a live worker identity.

use crate::traits::BoxFuture;
use cashpilot_desktop_runtime::config::Pairing;
use serde::{Deserialize, Serialize};
use std::fmt;
use tokio_util::sync::CancellationToken;

/// Request to enrol this desktop node with an upstream CashPilot fleet server
/// (mirrors Go `JoinRequest`, `mode.go:157-161`).
/// Custom `Debug` redacts `block` and `key` so enrolment tokens are never printed.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct JoinRequest {
    /// Pasted "Add a box" block, if supplied instead of separate `url` + `key`.
    pub block: String,
    pub url: String,
    pub key: String,
}

impl JoinRequest {
    pub fn new(url: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            block: String::new(),
            url: url.into(),
            key: key.into(),
        }
    }

    pub fn from_block(block: impl Into<String>) -> Self {
        Self {
            block: block.into(),
            url: String::new(),
            key: String::new(),
        }
    }
}

impl fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinRequest")
            .field("block", &"<hidden>")
            .field("url", &self.url)
            .field("key", &"<hidden>")
            .finish()
    }
}

/// Outcome returned by [`PairingEnroller::enrol`] (mirrors Go `JoinResult`, `mode.go:165-183`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct JoinResult {
    pub ok: bool,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub server_host: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub worker_id: i64,
    #[serde(default)]
    pub hub_was_on: bool,
    #[serde(default)]
    pub hub_devices: Vec<String>,
    #[serde(default)]
    pub server_commands_on: bool,
    /// The pairing revision this enrolment committed: its commit receipt. A success
    /// counts only when the committed pairing on disk carries exactly this revision, so
    /// a concurrent enrolment for the same server is never taken as this one's.
    /// Rust-only: Go's `JoinResult` has no such key, so it never reaches JSON.
    #[serde(skip)]
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PairingError {
    Unavailable(String),
    Cancelled,
    Failed(String),
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "pairing enrolment unavailable: {msg}"),
            Self::Cancelled => f.write_str("pairing enrolment cancelled"),
            Self::Failed(msg) => write!(f, "pairing enrolment failed: {msg}"),
        }
    }
}

impl std::error::Error for PairingError {}

/// Async, cancellable engine trait for upstream fleet enrolment (B19e).
///
/// `worker` mirrors Go `enrolPairing`'s fourth argument (`mode.go:209`): an existing
/// worker key presented during upgrade carry-over in place of the shared enrolment key.
pub trait PairingEnroller: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn enrol<'a>(
        &'a self,
        req: &'a JoinRequest,
        current: Option<&'a Pairing>,
        worker: Option<&'a str>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinResult, PairingError>>;
}

/// Honest production stub wired until B19e supplies the real pairing enroller.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailablePairingEnroller;

impl PairingEnroller for UnavailablePairingEnroller {
    fn stand_in(&self) -> bool {
        true
    }

    fn enrol<'a>(
        &'a self,
        _req: &'a JoinRequest,
        _current: Option<&'a Pairing>,
        _worker: Option<&'a str>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinResult, PairingError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(PairingError::Cancelled);
            }
            Err(PairingError::Unavailable(
                "pairing enrolment is not available in this build".to_owned(),
            ))
        })
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::sync::Mutex;

    struct FakePairingState {
        result: Result<JoinResult, PairingError>,
        calls: Vec<String>,
    }

    /// In-memory fake implementation of [`PairingEnroller`].
    pub struct FakePairingEnroller {
        inner: Mutex<FakePairingState>,
    }

    impl Default for FakePairingEnroller {
        fn default() -> Self {
            Self::unavailable()
        }
    }

    impl FakePairingEnroller {
        pub fn unavailable() -> Self {
            Self {
                inner: Mutex::new(FakePairingState {
                    result: Err(PairingError::Unavailable(
                        "pairing enrolment is not available".to_owned(),
                    )),
                    calls: Vec::new(),
                }),
            }
        }

        pub fn succeeding() -> Self {
            Self {
                inner: Mutex::new(FakePairingState {
                    result: Ok(JoinResult {
                        ok: true,
                        ..JoinResult::default()
                    }),
                    calls: Vec::new(),
                }),
            }
        }

        pub fn set_result(&self, result: Result<JoinResult, PairingError>) {
            if let Ok(mut st) = self.inner.lock() {
                st.result = result;
            }
        }

        pub fn calls(&self) -> Vec<String> {
            self.inner
                .lock()
                .map(|st| st.calls.clone())
                .unwrap_or_default()
        }
    }

    impl PairingEnroller for FakePairingEnroller {
        fn enrol<'a>(
            &'a self,
            req: &'a JoinRequest,
            _current: Option<&'a Pairing>,
            worker: Option<&'a str>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<JoinResult, PairingError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(PairingError::Cancelled);
                }
                let mut st = self
                    .inner
                    .lock()
                    .map_err(|_| PairingError::Failed("pairing fake mutex poisoned".to_owned()))?;
                let tag = if worker.is_some_and(|w| !w.is_empty()) {
                    format!("enrol:{}:with-worker", req.url)
                } else {
                    format!("enrol:{}", req.url)
                };
                st.calls.push(tag);
                st.result.clone()
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakePairingEnroller;

#[cfg(test)]
mod tests {
    use super::{JoinRequest, JoinResult};

    /// The names are those of the form in the page (`JoinRequest` in `wails.d.ts`). A field that
    /// the page leaves out is empty.
    #[test]
    fn a_join_request_has_the_names_of_the_page() {
        let read = |json| serde_json::from_value::<JoinRequest>(json).unwrap();
        let all = read(serde_json::json!({ "block": "a", "url": "b", "key": "c" }));
        assert_eq!([all.block, all.url, all.key], ["a", "b", "c"]);
        let one = read(serde_json::json!({ "block": "a" }));
        assert_eq!([one.block, one.url, one.key], ["a", "", ""]);
    }

    /// The commit receipt stays in Rust: the JSON shape is Go's `JoinResult`
    /// (mode.go:165-183), which has no revision.
    #[test]
    fn join_result_json_has_no_revision() {
        let result = JoinResult {
            ok: true,
            revision: "0011223344556677".to_owned(),
            ..JoinResult::default()
        };
        let json = serde_json::to_value(&result).unwrap();
        assert!(json.get("revision").is_none(), "{json}");
        assert!(json.get("ok").is_some(), "{json}");
    }
}
