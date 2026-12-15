//! Async pairing enrolment engine trait (`PairingEnroller`) for B19e (L11 / F17).
//!
//! `save_settings` delegates follower enrolment (when both server address and
//! enrolment key are supplied) to `PairingEnroller`, never publishing an
//! unconfirmed follower pairing or discarding a live worker identity.

use crate::traits::BoxFuture;
use cashpilot_desktop_runtime::config::Pairing;
use std::fmt;
use tokio_util::sync::CancellationToken;

/// Request to enrol this desktop node with an upstream CashPilot fleet server.
/// Custom `Debug` redacts `key` so enrolment tokens are never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinRequest {
    pub url: String,
    pub key: String,
}

impl fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinRequest")
            .field("url", &self.url)
            .field("key", &"<hidden>")
            .finish()
    }
}

/// Outcome returned by [`PairingEnroller::enrol`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinResult {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
pub trait PairingEnroller: Send + Sync {
    fn enrol<'a>(
        &'a self,
        req: &'a JoinRequest,
        current: Option<&'a Pairing>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<JoinResult, PairingError>>;
}

/// Honest production stub wired until B19e supplies the real pairing enroller.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailablePairingEnroller;

impl PairingEnroller for UnavailablePairingEnroller {
    fn enrol<'a>(
        &'a self,
        _req: &'a JoinRequest,
        _current: Option<&'a Pairing>,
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
                        message: String::new(),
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
                st.calls.push(format!("enrol:{}", req.url));
                st.result.clone()
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakePairingEnroller;
