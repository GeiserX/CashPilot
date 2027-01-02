//! K01 `GetCredentials`, K02 `SaveCredentials` (Go `app_credentials.go`) and
//! K03 `TestServiceCredentials` (Go `app_credential_check.go`) at `9aeb83bc`.
//! Saved values are decrypted and written through B19a's K06.

use crate::catalog::is_custom_slug;
use crate::{EarningsApp, fields, store};
use cashpilot_desktop_app::BoxFuture;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Go `CredentialView`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialView {
    pub values: BTreeMap<String, String>,
    pub saved_secrets: BTreeMap<String, bool>,
}

/// Go `collectors.Check*` outcome codes (`internal/collectors/check.go:24-34`).
pub const CHECK_OK: &str = "ok";
pub const CHECK_REJECTED: &str = "rejected";
pub const CHECK_MISSING: &str = "missing";
pub const CHECK_UNREACHABLE: &str = "unreachable";
pub const CHECK_PROVIDER_BUSY: &str = "providerBusy";
pub const CHECK_PROVIDER_DOWN: &str = "providerDown";
pub const CHECK_UNEXPECTED: &str = "unexpected";
pub const CHECK_COOLDOWN: &str = "cooldown";
pub const CHECK_UNSUPPORTED: &str = "unsupported";

/// Go `credentialCheckCooldown`: 20 seconds.
pub const CREDENTIAL_CHECK_COOLDOWN_MS: i64 = 20_000;

/// Go `credentialChecks` (`check.go:47-55`), sorted as `CheckSlugs` returns them.
pub const CHECK_SLUGS: &[&str] = &[
    "bitping",
    "grass",
    "honeygain",
    "idlepay",
    "proxyrack",
    "traffmonetizer",
    "vast-ai",
];

/// Go `collectors.CheckResult`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub retry_after: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

impl CheckResult {
    pub fn outcome(outcome: &str) -> Self {
        Self {
            outcome: outcome.to_owned(),
            retry_after: 0,
        }
    }
}

/// Go `credentialChecker`: the optional part of the collector registry that
/// tests a login once and keeps nothing.
pub trait CredentialChecker: Send + Sync {
    fn check_credentials<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, CheckResult>;
}

/// What to ask the provider with, or the answer without asking it.
type PreparedCheck = Result<(Arc<dyn CredentialChecker>, BTreeMap<String, String>), CheckResult>;

/// Go `isCheckable`.
pub fn is_checkable(slug: &str) -> bool {
    CHECK_SLUGS.contains(&slug)
}

/// Classify the last response to a login check.
/// A `shape` error (e.g. IdlePay verification challenge or overview 401/403)
/// maps to `CHECK_UNEXPECTED`, never `CHECK_REJECTED`.
pub fn classify_check(
    ok: bool,
    error_kind: &str,
    requests: u32,
    status: u16,
    transport: bool,
) -> &'static str {
    if ok {
        CHECK_OK
    } else if requests == 0 {
        CHECK_MISSING
    } else if transport {
        CHECK_UNREACHABLE
    } else if error_kind == "shape" {
        CHECK_UNEXPECTED
    } else if status == 429 {
        CHECK_PROVIDER_BUSY
    } else if status >= 500 {
        CHECK_PROVIDER_DOWN
    } else if matches!(status, 400 | 401 | 403 | 422) {
        CHECK_REJECTED
    } else {
        CHECK_UNEXPECTED
    }
}

impl EarningsApp {
    /// Go `credentialFields` (`app_credentials.go:46-62`): known fields and
    /// whether each is secret. The seed-file variable is left out.
    pub fn credential_fields(&self, slug: &str) -> BTreeMap<String, bool> {
        let mut out = BTreeMap::new();
        let Some(svc) = self.catalog.get(slug) else {
            return out;
        };
        if is_custom_slug(slug) {
            return out;
        }
        for field in svc.docker_env.iter().chain(svc.native_env.iter()) {
            let entry = out.entry(field.key.clone()).or_insert(false);
            *entry = *entry || field.secret;
        }
        for (key, secret) in fields::field_secrets(slug) {
            let entry = out.entry(key.to_owned()).or_insert(false);
            *entry = *entry || secret;
        }
        if let Some(seed) = svc.seed_key() {
            out.remove(seed);
        }
        out
    }

    fn stored_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        self.app.get_credentials(slug).map_err(|e| e.to_string())
    }

    /// K01: Go `GetCredentials` (`app_credentials.go:21-41`).
    pub fn get_credentials(&self, slug: &str) -> Result<CredentialView, String> {
        self.app.ready()?;
        let stored = self.stored_credentials(slug)?;
        let mut view = CredentialView::default();
        for (key, private) in self.credential_fields(slug) {
            let value = stored.get(&key);
            if private {
                if value.is_some_and(|v| !v.trim().is_empty()) {
                    view.saved_secrets.insert(key, true);
                }
            } else if let Some(value) = value {
                view.values.insert(key, value.clone());
            }
        }
        Ok(view)
    }

    /// Go `withSavedSecrets` (`app_credentials.go:89-112`).
    pub fn with_saved_secrets(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
        deploy: bool,
    ) -> Result<BTreeMap<String, String>, String> {
        let stored = self.stored_credentials(slug)?;
        if deploy && values.is_empty() {
            return Ok(stored);
        }
        let mut merged = values.clone();
        let fields = self.credential_fields(slug);
        for (key, private) in &fields {
            if *private && merged.get(key).is_none_or(|v| v.trim().is_empty()) {
                merged.remove(key);
            }
        }
        for (key, value) in stored {
            let listed = fields.get(&key);
            let keep = listed.is_none_or(|private| *private);
            if keep && merged.get(&key).is_none_or(|v| v.trim().is_empty()) {
                merged.insert(key, value);
            }
        }
        Ok(merged)
    }

    /// Go `saveCredentials` + `services.CredentialsToSave`
    /// (`app_credentials.go:117-120`, `services/wallet.go:44-54`,
    /// `runtime/seedfile.go:149-164`): a typed seed is stripped and the stored
    /// legacy seed is carried over inside the write transaction.
    ///
    /// A service that the catalog does not know is refused: nobody could say which of its
    /// values is a wallet seed, so a typed seed would be stored.
    ///
    /// The caller holds [`cashpilot_desktop_app::DesktopApp::lock_explicit_credential_saves`].
    pub fn save_credentials_locked(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if is_custom_slug(slug) {
            return Err(self.t("go.services.unknownService", &[("slug", slug)]));
        }
        let Some(service) = self.catalog.get(slug) else {
            return Err(self.t("go.services.unknownService", &[("slug", slug)]));
        };
        let (to_save, keep) = match service.seed_key().map(str::to_owned) {
            Some(key) => {
                let mut stripped = values.clone();
                stripped.remove(&key);
                (stripped, key)
            }
            None => (values.clone(), String::new()),
        };
        self.app
            .save_credentials_keeping(slug, &to_save, &keep)
            .map_err(|e| e.to_string())
    }

    /// Go `ClearRemovedMark` (`services/manager.go:1184-1188`): a failure is
    /// recorded as a `remove_mark_error` event, never returned.
    pub fn clear_removed_mark(&self, slug: &str) {
        let _ = self.app.with_store_mut(|store| {
            let cleared = store.write(|tx| store::clear_removed(tx, slug).map_err(Into::into));
            if let Err(err) = cleared {
                let detail = err.to_string();
                let _ = store.write(|tx| {
                    store::record_event(tx, slug, "remove_mark_error", &detail).map_err(Into::into)
                });
            }
        });
    }

    /// K02: Go `SaveCredentials` (`app_credentials.go:64-79`).
    pub fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.app.ready()?;
        // The lock a deploy's form save also takes (Go `credentialsMu`).
        let mut saves = self.app.lock_explicit_credential_saves()?;
        let creds = self.with_saved_secrets(slug, values, false)?;
        self.save_credentials_locked(slug, &creds)?;
        *saves.entry(slug.to_owned()).or_insert(0) += 1;
        drop(saves);
        self.clear_removed_mark(slug);
        Ok(())
    }

    /// Go `deployCredentialsLock.explicitSaves`: how many explicit saves the
    /// service has had, so a deploy saves its form only if none came after it.
    pub fn explicit_saves(&self, slug: &str) -> u64 {
        self.app
            .lock_explicit_credential_saves()
            .map(|m| m.get(slug).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Go `credentialChecks.claim` (`app_credential_check.go:38-52`).
    fn claim_check(&self, slug: &str) -> Result<(), i64> {
        let now = self.clock.now_ms();
        let mut last = self
            .credential_checks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(&prev) = last.get(slug) {
            let wait = CREDENTIAL_CHECK_COOLDOWN_MS - (now - prev);
            if wait > 0 && prev <= now {
                // math.Ceil(wait.Seconds())
                return Err((wait + 999) / 1000);
            }
        }
        last.insert(slug.to_owned(), now);
        Ok(())
    }

    /// Everything of a login check before the provider is asked: what to ask it with, or the
    /// answer when it is not asked.
    fn prepare_check(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<PreparedCheck, String> {
        self.app.ready()?;
        let Some(checker) = self.checker.clone() else {
            return Ok(Err(CheckResult::outcome(CHECK_UNSUPPORTED)));
        };
        if !is_checkable(slug) || self.discontinued(slug) {
            return Ok(Err(CheckResult::outcome(CHECK_UNSUPPORTED)));
        }
        let creds = self.with_saved_secrets(slug, values, false)?;
        if let Err(wait) = self.claim_check(slug) {
            return Ok(Err(CheckResult {
                outcome: CHECK_COOLDOWN.to_owned(),
                retry_after: wait,
            }));
        }
        Ok(Ok((checker, creds)))
    }

    /// K03: Go `TestServiceCredentials` (`app_credential_check.go:57-80`).
    pub async fn test_service_credentials(
        self: &Arc<Self>,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<CheckResult, String> {
        // The saved login is on the disk, and another task may hold the database.
        let (this, name, values) = (Arc::clone(self), slug.to_owned(), values.clone());
        let prepared = tokio::task::spawn_blocking(move || this.prepare_check(&name, &values))
            .await
            .map_err(|e| e.to_string())??;
        let (checker, creds) = match prepared {
            Ok(ready) => ready,
            Err(answer) => return Ok(answer),
        };
        Ok(self
            .app
            .cancellation_token()
            .run_until_cancelled(checker.check_credentials(slug, &creds))
            .await
            .unwrap_or_else(|| CheckResult::outcome(CHECK_UNREACHABLE)))
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::sync::Mutex;

    /// Records each check and answers with a fixed outcome.
    #[derive(Default)]
    pub struct FakeCredentialChecker {
        pub answer: Mutex<CheckResult>,
        pub calls: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    }

    impl CredentialChecker for FakeCredentialChecker {
        fn check_credentials<'a>(
            &'a self,
            slug: &'a str,
            creds: &'a BTreeMap<String, String>,
        ) -> BoxFuture<'a, CheckResult> {
            Box::pin(async move {
                if let Ok(mut calls) = self.calls.lock() {
                    calls.push((slug.to_owned(), creds.clone()));
                }
                self.answer.lock().map(|a| a.clone()).unwrap_or_default()
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeCredentialChecker;
