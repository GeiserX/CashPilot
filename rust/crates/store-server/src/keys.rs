//! Typed accessors for the five 3.x database keys that had no Rust reader in B16
//! (§1.7, §7 #44, matrix row 22):
//! - `supporter_key` (encrypted secret)
//! - `drift_ignored` (JSON object `{"<slug>|<worker_id>": "<catalog_fingerprint>"}`, `app/main.py:4549-4576`)
//! - `_setup_token` (Umbrel first-run setup token, written only when 0 users exist)
//! - `_background_locale` (locale used for background notifications/tasks)
//! - `_removed_deployment:{slug}` (tombstones for removed deployments)

use std::collections::BTreeMap;

use base64::Engine as _;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use subtle::ConstantTimeEq;

use crate::{ServerStore, StoreError};

pub const KEY_SUPPORTER_KEY: &str = "supporter_key";
pub const KEY_DRIFT_IGNORED: &str = "drift_ignored";
pub const KEY_SETUP_TOKEN: &str = "_setup_token";
pub const KEY_BACKGROUND_LOCALE: &str = "_background_locale";
pub const PREFIX_REMOVED_DEPLOYMENT: &str = "_removed_deployment:";

/// Exact log marker from `app/setup_token.py:LOG_MARKER`.
pub const SETUP_TOKEN_LOG_MARKER: &str = "Setup token to create the owner account";

/// Generate the exact equivalent of Python `secrets.token_urlsafe(24)`
/// (24 cryptographically random bytes encoded as base64url without padding = 32 chars).
pub fn generate_setup_token() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).expect("OS CSPRNG for setup token");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Format the announcement line matching `app/setup_token.py:announce`.
pub fn format_setup_token_announcement(token: &str) -> String {
    format!(
        "{SETUP_TOKEN_LOG_MARKER}: {token}  (first run: no account exists yet. Enter it on the welcome page or at /register. It is shown only here and never put in a URL, so it stays out of proxy logs and browser history.)"
    )
}

/// Format the 3.x `drift_ignored` map key: `"<slug>|<worker_id>"` (`app/main.py:4575`).
pub fn drift_ignore_key(slug: &str, worker_id: i64) -> String {
    format!("{slug}|{worker_id}")
}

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

    /// Read the muted drift warnings map `{"<slug>|<worker_id>": "<catalog_fingerprint>"}`
    /// (`app/main.py:4549-4556`). Non-object or malformed JSON falls back to an empty map.
    pub fn get_drift_ignored(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let Some(raw) = self.get_config(KEY_DRIFT_IGNORED)? else {
            return Ok(BTreeMap::new());
        };
        let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(&raw)
        else {
            return Ok(BTreeMap::new());
        };
        let mut out = BTreeMap::new();
        for (k, v) in obj {
            let val = match v {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            };
            out.insert(k, val);
        }
        Ok(out)
    }

    /// Persist the muted drift warnings map as a sorted-key compact JSON object
    /// (`{"k":"v"}` via `serde_json::to_string`; semantically identical to Python's
    /// spaced `json.dumps(ignored, sort_keys=True)` at `app/main.py:4576` and readable by 3.x).
    pub fn set_drift_ignored(&self, map: &BTreeMap<String, String>) -> Result<(), StoreError> {
        let json = serde_json::to_string(map).unwrap_or_else(|_| "{}".to_owned());
        self.set_config(KEY_DRIFT_IGNORED, &json)
    }

    /// Mute drift warning for `(slug, worker_id)` tied to `catalog_fingerprint`.
    /// Runs the read, merge, and write inside a single `BEGIN IMMEDIATE` transaction so
    /// concurrent updates never clobber one another (F6 / audit-23 P2).
    pub fn ignore_drift(
        &self,
        slug: &str,
        worker_id: i64,
        catalog_fingerprint: &str,
    ) -> Result<(), StoreError> {
        self.ignore_drift_key(&drift_ignore_key(slug, worker_id), catalog_fingerprint)
    }

    /// [`Self::ignore_drift`] under a ready `"<slug>|<worker_id>"` key, for a worker id
    /// past `i64`: 3.x writes Python's unbounded `int` there (`app/main.py:4661`).
    pub fn ignore_drift_key(&self, key: &str, catalog_fingerprint: &str) -> Result<(), StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [KEY_DRIFT_IGNORED],
                |row| row.get(0),
            )
            .optional()?;
        let mut map = BTreeMap::new();
        if let Some(raw) = raw
            && let Ok(serde_json::Value::Object(obj)) =
                serde_json::from_str::<serde_json::Value>(&raw)
        {
            for (k, v) in obj {
                let val = match v {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                map.insert(k, val);
            }
        }
        map.insert(key.to_owned(), catalog_fingerprint.to_owned());
        let json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_owned());
        let changed = tx.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![KEY_DRIFT_IGNORED, json],
        )?;
        if changed == 0 {
            return Err(StoreError::ConfigWriteSkipped);
        }
        tx.commit()?;
        Ok(())
    }

    /// Seed `_setup_token` from `CASHPILOT_UMBREL_SETUP_TOKEN` ONLY while no user exists
    /// (matching Umbrel's 3.x heredoc contract, §1.2 & §3.5).
    /// Does not trim the token where 3.x does not; runs the user-count check and encrypted
    /// upsert in one `BEGIN IMMEDIATE` transaction.
    pub fn seed_setup_token_if_no_users(&self, token: &str) -> Result<bool, StoreError> {
        if token.is_empty() {
            return Ok(false);
        }
        if self.is_ephemeral_key() {
            return Err(StoreError::EphemeralKeyRefused);
        }
        let encrypted = self.fernet().encrypt_value(token)?;
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user_count: i64 = tx.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?;
        if user_count > 0 {
            return Ok(false);
        }
        let changed = tx.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![KEY_SETUP_TOKEN, encrypted],
        )?;
        if changed == 0 {
            return Err(StoreError::ConfigWriteSkipped);
        }
        tx.commit()?;
        Ok(true)
    }

    /// Seed `_setup_token` from resolved `ServerSettings` (honouring `CASHPILOT_UMBREL_SETUP_TOKEN_FILE`).
    pub fn seed_setup_token_from_settings(
        &self,
        settings: &cashpilot_config::ServerSettings,
    ) -> Result<bool, StoreError> {
        let Some(secret) = settings.umbrel_setup_token.as_ref() else {
            return Ok(false);
        };
        self.seed_setup_token_if_no_users(secret.expose())
    }

    /// Port of `app/main.py:3876-3882` + Umbrel seed:
    /// While no users exist:
    /// - if `settings.umbrel_setup_token` is set (and non-empty), persist it (no trim) and return it;
    /// - else if `_setup_token` is already persisted and non-empty, return it;
    /// - else generate `generate_setup_token()` (`secrets.token_urlsafe(24)`), persist it, and return it.
    ///
    /// When at least one user exists, returns `Ok(None)`.
    pub fn ensure_setup_token_if_no_users(
        &self,
        settings: &cashpilot_config::ServerSettings,
    ) -> Result<Option<String>, StoreError> {
        let umbrel = settings
            .umbrel_setup_token
            .as_ref()
            .map(|s| s.expose())
            .filter(|s| !s.is_empty());
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user_count: i64 = tx.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?;
        if user_count > 0 {
            return Ok(None);
        }
        if let Some(raw_umbrel) = umbrel {
            if self.is_ephemeral_key() {
                return Err(StoreError::EphemeralKeyRefused);
            }
            let encrypted = self.fernet().encrypt_value(raw_umbrel)?;
            tx.execute(
                "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![KEY_SETUP_TOKEN, encrypted],
            )?;
            tx.commit()?;
            return Ok(Some(raw_umbrel.to_owned()));
        }
        let existing: Option<String> = tx
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [KEY_SETUP_TOKEN],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(raw) = existing
            && let Ok(decrypted) = self.fernet().decrypt_value(&raw)
            && !decrypted.is_empty()
        {
            return Ok(Some(decrypted));
        }
        if self.is_ephemeral_key() {
            return Err(StoreError::EphemeralKeyRefused);
        }
        let generated = generate_setup_token();
        let encrypted = self.fernet().encrypt_value(&generated)?;
        tx.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![KEY_SETUP_TOKEN, encrypted],
        )?;
        tx.commit()?;
        Ok(Some(generated))
    }

    /// Resolve `CASHPILOT_UMBREL_SETUP_TOKEN` through the config schema (including `_FILE`)
    /// and seed `_setup_token` only while no user exists.
    pub fn seed_setup_token_from_env(
        &self,
        env: &cashpilot_config::Env,
    ) -> Result<bool, StoreError> {
        let loaded = cashpilot_config::ServerSettings::read(env);
        let Some(settings) = loaded.settings else {
            return Ok(false);
        };
        self.seed_setup_token_from_settings(&settings)
    }

    /// Whether a pending `_setup_token` is stored.
    pub fn has_setup_token(&self) -> Result<bool, StoreError> {
        Ok(self
            .get_config(KEY_SETUP_TOKEN)?
            .is_some_and(|v| !v.is_empty()))
    }

    /// Verify a candidate setup token in constant time and consume (delete) it atomically
    /// inside a single `BEGIN IMMEDIATE` transaction, requiring `deleted == 1`.
    pub fn verify_and_consume_setup_token(&self, candidate: &str) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [KEY_SETUP_TOKEN],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(false);
        };
        let Ok(stored) = self.fernet().decrypt_value(&raw) else {
            return Ok(false);
        };
        if stored.is_empty() {
            return Ok(false);
        }
        let matches = stored.len() == candidate.len()
            && bool::from(stored.as_bytes().ct_eq(candidate.as_bytes()));
        if !matches {
            return Ok(false);
        }
        let deleted = tx.execute("DELETE FROM config WHERE key = ?1", [KEY_SETUP_TOKEN])?;
        if deleted != 1 {
            return Err(StoreError::ConfigWriteSkipped);
        }
        tx.commit()?;
        Ok(true)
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
