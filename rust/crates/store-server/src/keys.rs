//! Typed accessors for the five 3.x database keys that had no Rust reader in B16
//! (§1.7, §7 #44, matrix row 22):
//! - `supporter_key` (encrypted secret)
//! - `drift_ignored` (JSON list of service slugs)
//! - `_setup_token` (Umbrel first-run setup token, written only when 0 users exist)
//! - `_background_locale` (locale used for background notifications/tasks)
//! - `_removed_deployment:{slug}` (tombstones for removed deployments)

use subtle::ConstantTimeEq;

use crate::{ServerStore, StoreError};

pub const KEY_SUPPORTER_KEY: &str = "supporter_key";
pub const KEY_DRIFT_IGNORED: &str = "drift_ignored";
pub const KEY_SETUP_TOKEN: &str = "_setup_token";
pub const KEY_BACKGROUND_LOCALE: &str = "_background_locale";
pub const PREFIX_REMOVED_DEPLOYMENT: &str = "_removed_deployment:";

impl ServerStore {
    /// Read the stored paid supporter key (decrypted via Fernet).
    pub fn get_supporter_key(&self) -> Result<Option<String>, StoreError> {
        self.get_config(KEY_SUPPORTER_KEY)
            .map(|v| v.filter(|s| !s.trim().is_empty()))
    }

    /// Save the paid supporter key (automatically Fernet-encrypted at rest).
    pub fn set_supporter_key(&self, key: &str) -> Result<(), StoreError> {
        self.set_config(KEY_SUPPORTER_KEY, key.trim())
    }

    /// Remove the stored supporter key.
    pub fn clear_supporter_key(&self) -> Result<bool, StoreError> {
        self.delete_config(KEY_SUPPORTER_KEY)
    }

    /// Read the list of service slugs whose drift warnings are ignored.
    /// Malformed or missing JSON falls back to an empty list, matching Python 3.x.
    pub fn get_drift_ignored(&self) -> Result<Vec<String>, StoreError> {
        let Some(raw) = self.get_config(KEY_DRIFT_IGNORED)? else {
            return Ok(Vec::new());
        };
        Ok(serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default())
    }

    /// Persist the list of service slugs whose drift warnings are ignored.
    pub fn set_drift_ignored(&self, slugs: &[String]) -> Result<(), StoreError> {
        let json = serde_json::to_string(slugs).unwrap_or_else(|_| "[]".to_owned());
        self.set_config(KEY_DRIFT_IGNORED, &json)
    }

    /// Seed `_setup_token` from `CASHPILOT_UMBREL_SETUP_TOKEN` ONLY while no user exists
    /// (matching Umbrel's 3.x heredoc contract, §1.2 & §3.5).
    /// Returns `true` if the token was written, `false` if users already exist or token is empty.
    pub fn seed_setup_token_if_no_users(&self, token: &str) -> Result<bool, StoreError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let user_count: i64 = self.with_connection(|db| {
            db.query_row("SELECT count(*) FROM users", [], |row| row.get(0))
        })?;
        if user_count > 0 {
            return Ok(false);
        }
        self.set_config(KEY_SETUP_TOKEN, trimmed)?;
        Ok(true)
    }

    /// Whether a pending `_setup_token` is stored.
    pub fn has_setup_token(&self) -> Result<bool, StoreError> {
        Ok(self
            .get_config(KEY_SETUP_TOKEN)?
            .is_some_and(|v| !v.is_empty()))
    }

    /// Verify a candidate setup token in constant time and consume (delete) it on match.
    pub fn verify_and_consume_setup_token(&self, candidate: &str) -> Result<bool, StoreError> {
        let Some(stored) = self.get_config(KEY_SETUP_TOKEN)? else {
            return Ok(false);
        };
        if stored.is_empty() {
            return Ok(false);
        }
        let matches = stored.len() == candidate.len()
            && bool::from(stored.as_bytes().ct_eq(candidate.as_bytes()));
        if matches {
            self.delete_config(KEY_SETUP_TOKEN)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Read `_background_locale` used by background notification/task formatting.
    pub fn get_background_locale(&self) -> Result<Option<String>, StoreError> {
        self.get_config(KEY_BACKGROUND_LOCALE)
            .map(|v| v.filter(|s| !s.trim().is_empty()))
    }

    /// Save `_background_locale`.
    pub fn set_background_locale(&self, locale: &str) -> Result<(), StoreError> {
        self.set_config(KEY_BACKGROUND_LOCALE, locale.trim())
    }

    /// Record `_removed_deployment:{slug}` tombstone.
    pub fn mark_deployment_removed(
        &self,
        slug: &str,
        timestamp_iso: &str,
    ) -> Result<(), StoreError> {
        let key = format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}");
        self.set_config(&key, timestamp_iso)
    }

    /// Check whether `_removed_deployment:{slug}` is present.
    pub fn is_deployment_removed(&self, slug: &str) -> Result<bool, StoreError> {
        let key = format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}");
        Ok(self.get_config(&key)?.is_some())
    }

    /// Clear `_removed_deployment:{slug}` tombstone.
    pub fn clear_deployment_removed(&self, slug: &str) -> Result<bool, StoreError> {
        let key = format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}");
        self.delete_config(&key)
    }

    /// List all `(slug, timestamp)` entries stored under `_removed_deployment:*`.
    pub fn list_removed_deployments(&self) -> Result<Vec<(String, String)>, StoreError> {
        let rows = self.list_config_prefix(PREFIX_REMOVED_DEPLOYMENT)?;
        Ok(rows
            .into_iter()
            .filter_map(|(k, v)| {
                k.strip_prefix(PREFIX_REMOVED_DEPLOYMENT)
                    .map(|slug| (slug.to_owned(), v))
            })
            .collect())
    }
}
