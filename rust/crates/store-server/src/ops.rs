//! Real operational store queries and mutations on [`ServerStore`] for B17b part3:
//! - Five-key runtime wiring (`_background_locale`, `_removed_deployment:*`, `_setup_token`,
//!   `drift_ignored`, `supporter_key`)
//! - Catalog-checked payout-account key writes (`set_config_for_payout_account`)
//! - Durable scheduler stamps (`collection_status`, `last_vacuum_at`, `update_check_*`)
//! - Readings, node readings, deployments, workers, alerts, pending device links,
//!   obligations, proxies, claims, activity rollups, image updates, and vacuum.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use subtle::ConstantTimeEq;

use crate::fernet::is_secret_config_key;
use crate::keys::{
    KEY_DRIFT_IGNORED, KEY_SETUP_TOKEN, PREFIX_REMOVED_DEPLOYMENT, drift_ignore_key,
};
use crate::store::{try_value_ref_to_owned, value_ref_to_string};
use crate::{ServerStore, StoreError};

/// Config key prefix for imported logins waiting for a deploy or Settings save
/// (`app/database.py:IMPORT_WAITING_PREFIX`).
pub const PREFIX_IMPORT_WAITING: &str = "_import_waiting:";

/// Retention window for IP-check cache answers (`app/ip_quality.py:KEEP_SECONDS = 30 * 86400`).
pub const IP_CHECK_KEEP_SECONDS: f64 = 30.0 * 86_400.0;

/// Read an optional SQLite integer column, saturating legacy `REAL` values into `i64`.
pub fn opt_i64_from_sql(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<i64>> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Integer(i) => Ok(Some(i)),
        rusqlite::types::ValueRef::Real(f) => {
            if !f.is_finite() {
                Ok(None)
            } else if f >= 9_223_372_036_854_775_808.0 {
                Ok(Some(i64::MAX))
            } else if f <= i64::MIN as f64 {
                Ok(Some(i64::MIN))
            } else {
                Ok(Some(f as i64))
            }
        }
        other => Err(rusqlite::Error::InvalidColumnType(
            idx,
            format!("{idx}"),
            other.data_type(),
        )),
    }
}

/// Total of the latest readings for active account series in one currency.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentBalance {
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    pub date: String,
    pub fx_rate_usd: Option<f64>,
}

/// Per-platform aggregated node-earnings totals (`app/database.py:get_node_totals`, issue #488).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeTotal {
    pub currency: String,
    pub lifetime: f64,
    pub settled_gross: f64,
    /// Net settled amount after the provider's fee share, or `None` when no settlement
    /// history has been read yet.
    pub settled: Option<f64>,
}

fn round6_even(value: f64) -> f64 {
    let rounded = format!("{value:.6}").parse().unwrap_or(value);
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Port of `app/database.py:get_node_totals`: sum `node_earnings` per `(platform, currency)`,
/// keeping the last `(platform, currency)` row per platform (matching SQLite's `GROUP BY` order
/// and Python's dict overwrite).
pub fn node_totals_from_conn(
    conn: &rusqlite::Connection,
) -> rusqlite::Result<BTreeMap<String, NodeTotal>> {
    let mut stmt = conn.prepare(
        "SELECT platform, currency, SUM(lifetime) AS lifetime, SUM(lifetime - balance) AS settled,
                SUM(CASE WHEN settled_net IS NOT NULL AND settled_fees IS NOT NULL THEN settled_net END) AS net,
                SUM(CASE WHEN settled_net IS NOT NULL AND settled_fees IS NOT NULL THEN settled_fees END) AS fees
         FROM node_earnings
         GROUP BY platform, currency
         ORDER BY platform, currency",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<f64>>(2)?,
            row.get::<_, Option<f64>>(3)?,
            row.get::<_, Option<f64>>(4)?,
            row.get::<_, Option<f64>>(5)?,
        ))
    })?;
    let mut totals = BTreeMap::new();
    for row in rows {
        let (platform, currency, lifetime, settled_raw, net, fees) = row?;
        let gross = settled_raw.unwrap_or(0.0).max(0.0);
        let net_val = net.unwrap_or(0.0);
        let fees_val = fees.unwrap_or(0.0);
        let history = net_val + fees_val;
        let fee_share = (history > 0.0).then_some(fees_val / history);
        totals.insert(
            platform,
            NodeTotal {
                currency,
                lifetime: round6_even(lifetime.unwrap_or(0.0)),
                settled_gross: round6_even(gross),
                settled: fee_share.map(|share| round6_even(gross * (1.0 - share))),
            },
        );
    }
    Ok(totals)
}

/// Snapshot of a payout-account config row (`app/database.py:PayoutAccount`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutAccount {
    pub key: String,
    pub value: String,
    pub updated_at: Option<String>,
}

/// Totals returned by [`ServerStore::record_node_figures`] (`app/database.py:record_node_figures`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeTotals {
    pub balance: f64,
    pub lifetime: f64,
    pub earned: f64,
}

/// A stored earnings reading row.
#[derive(Debug, Clone, PartialEq)]
pub struct EarningRow {
    pub id: i64,
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    pub date: String,
    pub fx_rate_usd: Option<f64>,
    pub source: String,
    pub account_id: String,
    pub earned: Option<f64>,
    pub payout_address: Option<String>,
    pub daily_low: Option<f64>,
}

/// Input for recording a collected reading into `earnings` (`app/database.py:upsert_earnings`).
#[derive(Debug, Clone, PartialEq)]
pub struct NewEarning<'a> {
    pub platform: &'a str,
    pub balance: f64,
    pub currency: &'a str,
    pub date: &'a str,
    pub fx_rate_usd: Option<f64>,
    pub source: &'a str,
    pub earned: Option<f64>,
    pub payout_address: Option<&'a str>,
    pub account_id: Option<&'a str>,
    pub collector: bool,
    pub account: Option<&'a PayoutAccount>,
}

/// A stored deployment row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentRow {
    pub slug: String,
    pub container_id: String,
    pub status: String,
    pub deployed_at: String,
}

/// A stored worker row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRow {
    pub id: i64,
    pub client_id: String,
    pub name: String,
    pub url: String,
    pub status: String,
    pub containers_json: String,
    pub system_info_json: String,
    pub last_heartbeat: Option<String>,
}

/// A pending device link registration row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDeviceLink {
    pub slug: String,
    pub device_id: String,
    pub name: String,
    pub attempts: i64,
    pub first_at: String,
    pub next_at: String,
    pub gave_up: bool,
}

/// An alert row persisted in `alerts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertRow {
    pub id: i64,
    pub kind: String,
    pub subject: String,
    pub message: String,
    pub category: Option<String>,
    pub push_pending: bool,
    pub created_at: String,
}

/// A drift warning candidate checked against `drift_ignored`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftWarning {
    pub slug: String,
    pub worker_id: i64,
    pub catalog_fingerprint: String,
}

/// Default alert cooldown window in hours (`app/database.py:ALERT_COOLDOWN_HOURS = 24`).
pub const ALERT_COOLDOWN_HOURS: i64 = 24;

/// A stored claim state row (`app/database.py`, `claim_state` table).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimStateRow {
    pub slug: String,
    pub auto_enabled: bool,
    pub paused: Option<String>,
    pub failures: i64,
    pub posts: i64,
    pub posts_window: Option<String>,
    pub next_attempt_at: Option<String>,
    pub hold_until: Option<String>,
    pub notify_pending: Option<String>,
    pub login_fp: Option<String>,
}

/// Update fields for `claim_state` after a `claims_tick` attempt.
#[derive(Debug, Clone, Default)]
pub struct ClaimStateUpdate<'a> {
    pub posts: i64,
    pub posts_window: &'a str,
    pub failures: i64,
    pub paused: Option<&'a str>,
    pub next_attempt_at: Option<&'a str>,
    pub notify_pending: Option<&'a str>,
}

/// A stored obligation row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObligationRow {
    pub slug: String,
    pub rule: String,
    pub anchor_at: Option<String>,
    pub done_for: Option<String>,
    pub snoozed_until: Option<String>,
    pub muted: bool,
}

/// A stored proxy row (metadata + state JSON; definition remains encrypted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRow {
    pub id: i64,
    pub state_json: String,
}

/// Full worker row for health/stale sweeps (`apps` + whether `api_key_enc` is set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerFullRow {
    pub id: i64,
    pub client_id: String,
    pub name: String,
    pub url: String,
    pub status: String,
    pub containers_json: String,
    pub apps_json: String,
    pub system_info_json: String,
    pub last_heartbeat: Option<String>,
    pub has_api_key: bool,
}

/// One row from `deployment_specs` (per-worker placement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentPlacement {
    pub slug: String,
    pub worker_id: i64,
    pub deployed_at: String,
}

/// One row from `proxied_copies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxiedCopyRow {
    pub proxy_id: i64,
    pub worker_id: i64,
    pub slug: String,
    pub stopped_by_cap: bool,
    pub removing_since: Option<String>,
    pub created_at: String,
}

/// Minimal proxy info for alerts (display name + state JSON, never credentials).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyInfoRow {
    pub id: i64,
    pub name: Option<String>,
    pub state_json: String,
}

/// One row from `usage_hourly` for traffic-stall evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageHourlyRow {
    pub worker_id: i64,
    pub container: String,
    pub hour: i64,
    pub slug: String,
    pub tx_bytes: Option<i64>,
    pub net_seconds: f64,
}

/// One row from `usage_hourly` for activity spike checks (`rx_bytes` and `tx_bytes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageHourlyBytesRow {
    pub container: String,
    pub hour: i64,
    pub rx_bytes: Option<i64>,
    pub tx_bytes: Option<i64>,
}

/// One hourly connection-opens row from `activity_samples` (`get_activity_opens_hourly`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityOpensHourlyRow {
    pub worker_id: i64,
    pub container: String,
    pub hour: i64,
    pub opens: Option<i64>,
}

/// Result of attempting first-owner registration gated by `_setup_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOwnerOutcome {
    Created { user_id: i64 },
    AlreadyInitialized,
    InvalidOrMissingToken,
}

impl ServerStore {
    // ── Config & Five-Key Runtime Wiring ──────────────────────────────────

    /// Port of `app/database.py:get_config()` (no key): read all config key/value pairs.
    /// Only secret keys are decrypted; a secret that fails to decrypt reads as `""` with an
    /// error log, so one unreadable credential never fails the other settings (3.x
    /// `_decrypt_checked`). Non-text cells are stringified like [`Self::get_config`] (N7).
    pub fn get_all_config(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let rows = self.list_config_prefix("")?;
        Ok(rows.into_iter().collect())
    }

    /// Write a service config key, passing `scoped_email = true` whenever `key` matches
    /// the catalog's `payout_account_key(slug)` (e.g. `repocket_email`), so `updated_at`
    /// is preserved on unchanged rewrites exactly as in 3.x. Plain config writes always
    /// refresh `updated_at`.
    pub fn set_config_for_service(
        &self,
        key: &str,
        value: &str,
        catalog_payout_account_key: Option<&str>,
    ) -> Result<(), StoreError> {
        let is_payout_account_key = catalog_payout_account_key.is_some_and(|pk| pk == key);
        self.set_config_with_scope(key, value, is_payout_account_key)
    }

    /// Read `_background_locale` at startup and resolve it against `supported_locales`,
    /// falling back to `"en"` when unset or unsupported.
    pub fn resolve_background_locale(
        &self,
        supported_locales: &[&str],
    ) -> Result<String, StoreError> {
        let stored = self.get_background_locale()?;
        if let Some(raw) = stored {
            let trimmed = raw.trim();
            if let Some(&matched) = supported_locales
                .iter()
                .find(|loc| loc.eq_ignore_ascii_case(trimmed))
            {
                return Ok(matched.to_owned());
            }
        }
        Ok("en".to_owned())
    }

    /// Check whether drift warning for `(slug, worker_id)` is muted for `catalog_fingerprint`
    /// in the 3.x `{"<slug>|<worker_id>": fingerprint}` shape.
    pub fn is_drift_ignored(
        &self,
        slug: &str,
        worker_id: i64,
        catalog_fingerprint: &str,
    ) -> Result<bool, StoreError> {
        let map = self.get_drift_ignored()?;
        let key = drift_ignore_key(slug, worker_id);
        Ok(map
            .get(&key)
            .is_some_and(|fp| !fp.is_empty() && fp == catalog_fingerprint))
    }

    /// Remove a muted drift entry for `(slug, worker_id)` inside a single transaction.
    pub fn unignore_drift(&self, slug: &str, worker_id: i64) -> Result<bool, StoreError> {
        let target = drift_ignore_key(slug, worker_id);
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
        let existed = map.remove(&target).is_some();
        if existed {
            let json = serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_owned());
            let changed = tx.execute(
                "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![KEY_DRIFT_IGNORED, json],
            )?;
            if changed == 0 {
                return Err(StoreError::ConfigWriteSkipped);
            }
        }
        tx.commit()?;
        Ok(existed)
    }

    /// Filter a list of drift warnings, removing any entry muted in `drift_ignored`
    /// for its current `catalog_fingerprint`.
    pub fn filter_active_drift_warnings(
        &self,
        warnings: Vec<DriftWarning>,
    ) -> Result<Vec<DriftWarning>, StoreError> {
        let ignored = self.get_drift_ignored()?;
        Ok(warnings
            .into_iter()
            .filter(|w| {
                let key = drift_ignore_key(&w.slug, w.worker_id);
                ignored.get(&key).map(String::as_str) != Some(w.catalog_fingerprint.as_str())
            })
            .collect())
    }

    /// Port of `app/database.py:get_deployment_spec(slug, worker_id=...)`
    /// (`_worker_deployment_spec`, `app/database.py:3325-3351`): this worker's record, or
    /// `None` when absent or unreadable. With no per-worker row, the fleet-wide
    /// `deployments` row counts only when this worker's last heartbeat shows the container
    /// it recorded (`_runs_container`).
    pub fn get_deployment_spec(
        &self,
        slug: &str,
        worker_id: i64,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let db = self.connection_lock();
        let own: Option<Option<String>> = db
            .query_row(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, worker_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(blob) = own {
            drop(db);
            return Ok(self.decode_spec(blob.as_deref().unwrap_or("")));
        }
        let legacy: Option<(Option<String>, Option<String>)> = db
            .query_row(
                "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
                [slug],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((container_id, legacy_blob)) = legacy else {
            return Ok(None);
        };
        let recorded_id = container_id.unwrap_or_default();
        if recorded_id.is_empty() {
            return Ok(None);
        }
        let containers: Option<Option<String>> = db
            .query_row(
                "SELECT containers FROM workers WHERE id = ?1",
                [worker_id],
                |row| row.get(0),
            )
            .optional()?;
        drop(db);
        if runs_container(containers.flatten().as_deref(), slug, &recorded_id) {
            return Ok(self.decode_spec(legacy_blob.as_deref().unwrap_or("")));
        }
        Ok(None)
    }

    /// `app/database.py:_decode_spec`: the decrypted JSON object, or `None`.
    pub fn decode_spec(&self, blob: &str) -> Option<serde_json::Value> {
        if blob.is_empty() {
            return None;
        }
        let plain = self.decrypt_lossy(blob);
        if plain.is_empty() {
            return None;
        }
        serde_json::from_str::<serde_json::Value>(&plain)
            .ok()
            .filter(serde_json::Value::is_object)
    }

    /// Port of `app/database.py:get_custom_images(slug)`.
    /// Returns `{worker_id: custom_image}` for workers whose recorded spec overrides the image,
    /// the stored string as it is (3.x keeps any non-empty `str`).
    pub fn get_custom_images(&self, slug: &str) -> Result<BTreeMap<i64, String>, StoreError> {
        let db = self.connection_lock();
        let mut stmt =
            db.prepare("SELECT worker_id, spec_encrypted FROM deployment_specs WHERE slug = ?1")?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map([slug], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        drop(db);
        let mut out = BTreeMap::new();
        for (worker_id, blob) in rows {
            if let Some(spec) = self.decode_spec(blob.as_deref().unwrap_or(""))
                && let Some(img) = spec
                    .get("custom_image")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                out.insert(worker_id, img.to_owned());
            }
        }
        Ok(out)
    }

    /// Atomically verify `_setup_token`, consume it, and create the first `owner` user
    /// when `users` is empty. Fails closed if users already exist or the token does not match.
    pub fn register_first_owner_with_setup_token(
        &self,
        username: &str,
        password_hash: &str,
        candidate_token: &str,
    ) -> Result<RegisterOwnerOutcome, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user_count: i64 = tx.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?;
        if user_count > 0 {
            return Ok(RegisterOwnerOutcome::AlreadyInitialized);
        }
        let raw: Option<String> = tx
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [KEY_SETUP_TOKEN],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(RegisterOwnerOutcome::InvalidOrMissingToken);
        };
        let Ok(stored) = self.fernet().decrypt_value(&raw) else {
            return Ok(RegisterOwnerOutcome::InvalidOrMissingToken);
        };
        if stored.is_empty()
            || stored.len() != candidate_token.len()
            || !bool::from(stored.as_bytes().ct_eq(candidate_token.as_bytes()))
        {
            return Ok(RegisterOwnerOutcome::InvalidOrMissingToken);
        }
        let deleted = tx.execute("DELETE FROM config WHERE key = ?1", [KEY_SETUP_TOKEN])?;
        if deleted != 1 {
            return Err(StoreError::ConfigWriteSkipped);
        }
        tx.execute(
            "INSERT INTO users (username, password, role) VALUES (?1, ?2, 'owner')",
            params![username, password_hash],
        )?;
        let user_id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(RegisterOwnerOutcome::Created { user_id })
    }

    /// Count total users in the `users` table.
    pub fn user_count(&self) -> Result<i64, StoreError> {
        let db = self.connection_lock();
        Ok(db.query_row("SELECT count(*) FROM users", [], |row| row.get(0))?)
    }

    // ── Deployments & `_removed_deployment:*` Tombstone Reconciliation ────

    /// List all rows from `deployments`.
    pub fn list_deployments(&self) -> Result<Vec<DeploymentRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, container_id, status, deployed_at FROM deployments ORDER BY slug",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DeploymentRow {
                slug: row.get(0)?,
                container_id: row.get(1)?,
                status: row.get(2)?,
                deployed_at: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Save (upsert) a deployment row and clear any `_removed_deployment:{slug}` tombstone
    /// when the owner explicitly deploys the service again.
    pub fn save_deployment(
        &self,
        slug: &str,
        container_id: &str,
        status: &str,
    ) -> Result<(), StoreError> {
        let tombstone_key = format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}");
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO deployments (slug, container_id, status, deployed_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT(slug) DO UPDATE SET
               container_id = excluded.container_id,
               status = excluded.status,
               deployed_at = excluded.deployed_at",
            params![slug, container_id, status],
        )?;
        tx.execute("DELETE FROM config WHERE key = ?1", [tombstone_key])?;
        tx.commit()?;
        Ok(())
    }

    /// Remove a deployment row and write its `_removed_deployment:{slug}` tombstone so
    /// subsequent worker heartbeats do not silently re-register it.
    pub fn remove_deployment(&self, slug: &str, removed_at_iso: &str) -> Result<bool, StoreError> {
        let tombstone_key = format!("{PREFIX_REMOVED_DEPLOYMENT}{slug}");
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deleted = tx.execute("DELETE FROM deployments WHERE slug = ?1", [slug])?;
        let changed = tx.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![tombstone_key, removed_at_iso],
        )?;
        if changed == 0 {
            return Err(StoreError::ConfigWriteSkipped);
        }
        tx.commit()?;
        Ok(deleted > 0)
    }

    /// Reconcile slugs reported by a worker heartbeat against `deployments`, skipping any
    /// slug that has a `_removed_deployment:{slug}` tombstone. Returns the newly added slugs.
    pub fn sync_discovered_deployments(
        &self,
        reported_slugs: &[&str],
    ) -> Result<Vec<String>, StoreError> {
        let removed: BTreeSet<String> = self
            .list_removed_deployments()?
            .into_iter()
            .map(|(slug, _)| slug)
            .collect();
        let existing: BTreeSet<String> = self
            .list_deployments()?
            .into_iter()
            .map(|d| d.slug)
            .collect();
        let mut added = Vec::new();
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for &slug in reported_slugs {
            if removed.contains(slug) || existing.contains(slug) {
                continue;
            }
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO deployments (slug, container_id, status, deployed_at)
                 VALUES (?1, '', 'external', datetime('now'))",
                [slug],
            )?;
            if inserted > 0 {
                added.push(slug.to_owned());
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// Port of `app/database.py:import_waiting_slugs`:
    /// Services whose earnings login came from an import and waits for a deploy or a save in Settings.
    pub fn import_waiting_slugs(&self) -> Result<BTreeSet<String>, StoreError> {
        let db = self.connection_lock();
        let pattern = format!("{PREFIX_IMPORT_WAITING}%");
        let mut stmt = db.prepare("SELECT key FROM config WHERE key LIKE ?1")?;
        let rows = stmt.query_map([pattern], |row| row.get::<_, String>(0))?;
        let mut out = BTreeSet::new();
        for row in rows {
            let key = row?;
            if let Some(slug) = key.strip_prefix(PREFIX_IMPORT_WAITING) {
                out.insert(slug.to_owned());
            }
        }
        Ok(out)
    }

    // ── Earnings & Readings ───────────────────────────────────────────────

    /// Port of `app/database.py:payout_account`:
    /// Read the raw `(value, updated_at)` snapshot for a payout-account config key.
    pub fn payout_account(&self, key: &str) -> Result<Option<PayoutAccount>, StoreError> {
        let db = self.connection_lock();
        db.query_row(
            "SELECT value, updated_at FROM config WHERE key = ?1",
            [key],
            |row| {
                Ok(PayoutAccount {
                    key: key.to_owned(),
                    value: row.get(0)?,
                    updated_at: row.get(1)?,
                })
            },
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Port of `app/database.py:collector_account`:
    /// Resolve a random id for the current configuration, never derived from its value.
    /// Returns `Ok(None)` if the stored config value for `setting` no longer matches `expected`.
    pub fn collector_account(
        &self,
        platform: &str,
        setting: &str,
        expected: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Keep the stored SQLite value (BLOB stays BLOB) for the SQL guard below, and compare
        // a separate string form, as 3.x binds the raw `row["value"]` back unchanged.
        let (stored, stored_text): (SqlValue, String) = tx
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [setting],
                |row| {
                    let val = row.get_ref(0)?;
                    Ok((
                        try_value_ref_to_owned(val).unwrap_or(SqlValue::Null),
                        value_ref_to_string(val),
                    ))
                },
            )
            .optional()?
            .unwrap_or_else(|| (SqlValue::Text(String::new()), String::new()));
        let plain = if is_secret_config_key(setting) {
            self.decrypt_lossy(&stored_text)
        } else {
            stored_text
        };
        if plain != expected {
            return Ok(None);
        }
        let candidate_id = generate_uuid_v4();
        tx.execute(
            "INSERT INTO collector_accounts(platform, account_id, setting)
             SELECT ?1, ?2, ?3 WHERE COALESCE((SELECT value FROM config WHERE key = ?4), '') = ?5
             ON CONFLICT(platform) DO NOTHING",
            params![platform, candidate_id, setting, setting, stored],
        )?;
        let account_id: Option<String> = tx
            .query_row(
                "SELECT account_id FROM collector_accounts WHERE platform = ?1 AND setting = ?2",
                params![platform, setting],
                |row| row.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(account_id)
    }

    /// Port of `app/database.py:upsert_earnings`:
    /// Insert or update an earnings reading for `(platform, source, account_id, date)`.
    /// Returns `Ok(false)` when an account-scoped or collector-scoped guard failed because
    /// the account changed before the write; `Ok(true)` otherwise (including same-day no-ops).
    pub fn save_earning(&self, item: &NewEarning<'_>) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let acc_key = item.account.map(|a| a.key.as_str());
        let acc_val = item.account.map(|a| a.value.as_str());
        let acc_updated = item.account.and_then(|a| a.updated_at.as_deref());
        let collector_flag = i32::from(item.collector);
        let account_id_col = item.account_id.unwrap_or("");

        let changed = tx.execute(
            "INSERT INTO earnings
                (platform, balance, currency, date, fx_rate_usd, source, account_id, earned, payout_address, daily_low, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                CASE WHEN ?11 IS NULL THEN datetime('now') ELSE strftime('%Y-%m-%d %H:%M:%f', 'now') END
             WHERE (?12 IS NULL OR EXISTS (
                    SELECT 1 FROM config WHERE key = ?13 AND value = ?14 AND updated_at IS ?15
                )) AND (NOT ?16 OR EXISTS (
                    SELECT 1 FROM collector_accounts WHERE platform = ?17 AND account_id = ?18
                ))
             ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
                balance = excluded.balance,
                currency = excluded.currency,
                earned = excluded.earned,
                payout_address = CASE
                    WHEN earnings.payout_address IS excluded.payout_address
                     AND earnings.currency IS excluded.currency THEN earnings.payout_address
                    ELSE '' END,
                daily_low = CASE
                    WHEN earnings.daily_low IS NULL THEN NULL
                    WHEN excluded.balance < earnings.balance THEN NULL
                    ELSE MIN(earnings.daily_low, excluded.balance) END,
                fx_rate_usd = CASE
                    WHEN earnings.currency IS excluded.currency
                    THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd)
                    ELSE excluded.fx_rate_usd END,
                created_at = excluded.created_at
             WHERE earnings.balance != excluded.balance
                OR earnings.fx_rate_usd IS NULL
                OR earnings.earned IS NOT excluded.earned
                OR (earnings.payout_address IS NOT excluded.payout_address AND earnings.payout_address IS NOT '')
                OR earnings.currency IS NOT excluded.currency
                OR (?19 IS NOT NULL AND earnings.created_at <= (
                    SELECT updated_at FROM config WHERE key = ?20
                ))",
            params![
                item.platform,
                item.balance,
                item.currency,
                item.date,
                item.fx_rate_usd,
                item.source,
                account_id_col,
                item.earned,
                item.payout_address,
                item.balance,
                acc_key,
                acc_key,
                acc_key,
                acc_val,
                acc_updated,
                collector_flag,
                item.platform,
                item.account_id,
                acc_key,
                acc_key,
            ],
        )?;

        let mut accepted = true;
        if changed == 0 && (item.account.is_some() || item.collector) {
            let guard_ok: i64 = tx.query_row(
                "SELECT (?1 IS NULL OR EXISTS (
                    SELECT 1 FROM config WHERE key = ?2 AND value = ?3 AND updated_at IS ?4
                )) AND (NOT ?5 OR EXISTS (
                    SELECT 1 FROM collector_accounts WHERE platform = ?6 AND account_id = ?7
                ))",
                params![
                    acc_key,
                    acc_key,
                    acc_val,
                    acc_updated,
                    collector_flag,
                    item.platform,
                    item.account_id,
                ],
                |row| row.get(0),
            )?;
            accepted = guard_ok != 0;
        }
        tx.commit()?;
        Ok(accepted)
    }

    /// Return currencies from `currencies` that have at least one unpriced (`fx_rate_usd IS NULL`)
    /// `earnings` or `payouts` row within the last `history_days - 1` days
    /// (`app/database.py:currencies_missing_rates`).
    pub fn currencies_missing_rates(
        &self,
        currencies: &[&str],
        history_days: i64,
    ) -> Result<Vec<String>, StoreError> {
        let wanted: BTreeSet<String> = currencies
            .iter()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let wanted_vec: Vec<String> = wanted.into_iter().collect();
        let marks = vec!["?"; wanted_vec.len()].join(", ");
        let window = format!("-{} days", (history_days - 1).max(0));
        let sql = format!(
            "SELECT UPPER(currency) FROM earnings
             WHERE fx_rate_usd IS NULL AND UPPER(currency) IN ({marks}) AND date >= date('now', ?)
             UNION
             SELECT UPPER(currency) FROM payouts
             WHERE fx_rate_usd IS NULL AND UPPER(currency) IN ({marks}) AND substr(detected_at, 1, 10) >= date('now', ?)"
        );
        let mut bind_vals: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(wanted_vec.len() * 2 + 2);
        for c in &wanted_vec {
            bind_vals.push(c);
        }
        bind_vals.push(&window);
        for c in &wanted_vec {
            bind_vals.push(c);
        }
        bind_vals.push(&window);

        let db = self.connection_lock();
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map(bind_vals.as_slice(), |row| row.get::<_, String>(0))?;
        let mut out = BTreeSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out.into_iter().collect())
    }

    /// Give each unpriced `currency` reading and payout the USD price of its own UTC day
    /// (`app/database.py:fill_missing_rates`). Rows whose day is absent from `prices` remain NULL.
    /// Zero, negative, and non-finite prices are rejected. Never overwrites a non-NULL rate.
    pub fn fill_missing_rates(
        &self,
        currency: &str,
        prices: &BTreeMap<String, f64>,
    ) -> Result<usize, StoreError> {
        let code = currency.trim().to_ascii_uppercase();
        let valid: Vec<(&str, f64)> = prices
            .iter()
            .filter(|(_, p)| p.is_finite() && **p > 0.0)
            .map(|(day, p)| (day.as_str(), *p))
            .collect();
        if valid.is_empty() {
            return Ok(0);
        }
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut updated = 0usize;
        for (day, rate) in &valid {
            updated += tx.execute(
                "UPDATE earnings SET fx_rate_usd = ?1
                 WHERE fx_rate_usd IS NULL AND UPPER(currency) = ?2 AND date = ?3",
                params![rate, code, day],
            )?;
            updated += tx.execute(
                "UPDATE payouts SET fx_rate_usd = ?1
                 WHERE fx_rate_usd IS NULL AND UPPER(currency) = ?2 AND substr(detected_at, 1, 10) = ?3",
                params![rate, code, day],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    /// 3.x _LATEST_BALANCES. The dashboard and single-platform lookup must
    /// use the same legacy cutover, retirement, and current account rules.
    pub fn current_balances(
        &self,
        platform: Option<&str>,
        day: Option<&str>,
    ) -> Result<Vec<CurrentBalance>, StoreError> {
        Ok(Self::current_balances_on(
            &self.connection_lock(),
            platform,
            day,
        )?)
    }

    /// Read holdings inside a caller's snapshot when related rows must agree with them.
    pub fn current_balances_on(
        db: &rusqlite::Connection,
        platform: Option<&str>,
        day: Option<&str>,
    ) -> rusqlite::Result<Vec<CurrentBalance>> {
        let mut stmt = db.prepare(
                "SELECT platform, SUM(balance) AS balance, currency, MAX(date) AS date,
                        CASE WHEN COUNT(fx_rate_usd) = COUNT(*) AND MIN(fx_rate_usd) > 0 THEN
                          COALESCE(SUM(balance * fx_rate_usd) / NULLIF(SUM(balance), 0), MAX(fx_rate_usd))
                        END AS fx_rate_usd
                 FROM (
                     WITH rules AS (
                         SELECT stream, effective, canonical FROM account_rules
                     ), intervals AS (
                         SELECT *,
                                LAG(canonical) OVER changes AS prior,
                                LEAD(effective) OVER changes AS until
                         FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective)
                     ), splits AS (
                         SELECT prior, json_group_array(DISTINCT effective) AS split_dates
                         FROM intervals WHERE prior IS NOT NULL GROUP BY prior
                     ), registered AS (
                         SELECT e.*, a.id AS stream, r.canonical AS mapped, r.effective AS boundary, s.split_dates,
                                COALESCE(r.canonical, CASE WHEN e.account_id = '' THEN 'legacy' ELSE a.id END) AS series,
                                COALESCE(r.prior, CASE WHEN e.account_id = '' THEN 'legacy' ELSE a.id END) AS prior_series
                         FROM earnings e
                         JOIN source_accounts a USING(platform, source, account_id)
                         LEFT JOIN intervals r
                           ON r.stream = a.id AND r.effective <= date(COALESCE(?2,'now')) AND (r.until IS NULL OR r.until > date(COALESCE(?2,'now')))
                         LEFT JOIN splits s ON s.prior = r.canonical
                         LEFT JOIN (
                             SELECT platform, source, MAX(date) AS latest_tagged
                             FROM earnings WHERE account_id <> ''
                             GROUP BY platform, source
                         ) t ON t.platform = e.platform AND t.source = e.source
                         WHERE a.retired = 0
                           AND (e.account_id <> '' OR t.latest_tagged IS NULL OR e.date > t.latest_tagged)
                     ), ranked AS (
                         SELECT *, ROW_NUMBER() OVER (
                             PARTITION BY platform, series
                             ORDER BY date DESC,
                                      CASE WHEN series = 'legacy' THEN id END DESC,
                                      (source = 'server') DESC,
                                      (earned IS NOT NULL) DESC,
                                      source, account_id, id DESC
                         ) AS rn
                         FROM registered
                     )
                     SELECT * FROM ranked WHERE rn = 1
                 )
                 WHERE ?1 IS NULL OR platform = ?1
                 GROUP BY platform, currency
                 ORDER BY platform, currency",
            )?;
        let rows = stmt.query_map(params![platform, day], |row| {
            Ok(CurrentBalance {
                platform: row.get(0)?,
                balance: row.get(1)?,
                currency: row.get(2)?,
                date: row.get(3)?,
                fx_rate_usd: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// Port of `app/database.py:get_latest_balance`:
    /// Return the most recent recorded balance for `platform`, scoped by `account_id` and
    /// `account_key` when provided, and filtered by `currency` (case-insensitive) when provided.
    ///
    /// When both `account_key` and `account_id` are `None`, matches 3.x `_LATEST_BALANCES`:
    /// sums the latest active balance per account stream grouped by `(platform, currency)`,
    /// and returns `Some(balance)` only when there is exactly one matching currency row.
    pub fn get_latest_balance(
        &self,
        platform: &str,
        currency: Option<&str>,
        account_key: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<Option<f64>, StoreError> {
        if account_key.is_none() && account_id.is_none() {
            let rows = self.current_balances(Some(platform), None)?;
            let matches: Vec<f64> = rows
                .into_iter()
                .filter(|row| {
                    currency.is_none_or(|wanted| row.currency.eq_ignore_ascii_case(wanted))
                })
                .map(|row| row.balance)
                .collect();
            return Ok((matches.len() == 1).then(|| matches[0]));
        }
        let db = self.connection_lock();
        let row: Option<(f64, String)> = db
            .query_row(
                "SELECT balance, currency FROM earnings WHERE platform = ?1
                 AND source = 'server' AND (?2 IS NULL OR account_id = ?3)
                 AND (?4 IS NULL OR (
                     source = 'server' AND created_at > (
                         SELECT COALESCE(updated_at, '') FROM config WHERE key = ?5 AND value <> ''
                     )
                 ))
                 ORDER BY date DESC, (source = 'server') DESC, id DESC LIMIT 1",
                params![platform, account_id, account_id, account_key, account_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((balance, row_cur)) = row else {
            return Ok(None);
        };
        if let Some(wanted) = currency
            && !row_cur.eq_ignore_ascii_case(wanted)
        {
            return Ok(None);
        }
        Ok(Some(balance))
    }

    /// Most recent stored balance for `platform`, if any (unscoped convenience wrapper).
    pub fn latest_balance(&self, platform: &str) -> Result<Option<f64>, StoreError> {
        self.get_latest_balance(platform, None, None, None)
    }

    /// Deployed device IDs reported by workers for `slug` (used to populate `Context.device_ids`).
    pub fn deployed_device_ids(&self, slug: &str) -> Result<BTreeSet<String>, StoreError> {
        let workers = self.list_workers()?;
        let mut ids = BTreeSet::new();
        for worker in workers {
            let Ok(serde_json::Value::Array(containers)) =
                serde_json::from_str::<serde_json::Value>(&worker.containers_json)
            else {
                continue;
            };
            for c in containers {
                if c.get("slug").and_then(|v| v.as_str()) != Some(slug) {
                    continue;
                }
                if let Some(dev_id) = c
                    .get("device_id")
                    .or_else(|| c.get("uuid"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ids.insert(dev_id.to_owned());
                }
            }
        }
        Ok(ids)
    }

    /// Read stored per-node readings from `node_earnings` for `platform`
    /// (used to populate `Context.node_readings`, e.g. Mysterium).
    pub fn list_node_readings(&self, platform: &str) -> Result<Vec<serde_json::Value>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT node, balance, lifetime, settled_net, settled_fees
             FROM node_earnings WHERE platform = ?1 ORDER BY node",
        )?;
        let rows = stmt.query_map([platform], |row| {
            let node: String = row.get(0)?;
            let balance: f64 = row.get(1)?;
            let lifetime: f64 = row.get(2)?;
            let settled_net: Option<f64> = row.get(3)?;
            let settled_fees: Option<f64> = row.get(4)?;
            let mut obj = serde_json::Map::new();
            obj.insert("node".into(), serde_json::json!(node));
            obj.insert("balance".into(), serde_json::json!(balance));
            obj.insert("lifetime".into(), serde_json::json!(lifetime));
            if let Some(sn) = settled_net {
                obj.insert("settled_net".into(), serde_json::json!(sn));
            }
            if let Some(sf) = settled_fees {
                obj.insert("settled_fees".into(), serde_json::json!(sf));
            }
            Ok(serde_json::Value::Object(obj))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:record_node_figures`:
    /// Store each node's latest figures in `node_earnings` (recording `baseline = lifetime`
    /// on first sight and `node_sources` when `account_id` + `worker_id` are present) and
    /// return `{ balance, lifetime, earned }` across EVERY node ever recorded for
    /// `(platform, currency)`, rounded to 6 decimal places.
    pub fn record_node_figures(
        &self,
        platform: &str,
        nodes: &[serde_json::Value],
        currency: &str,
    ) -> Result<NodeTotals, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for entry in nodes {
            let Some(node_id) = entry.get("node").and_then(|v| match v {
                serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            }) else {
                continue;
            };
            let balance = entry.get("balance").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let lifetime = entry
                .get("lifetime")
                .and_then(|v| v.as_f64())
                .unwrap_or(balance);
            let settled_net = entry.get("settled_net").and_then(|v| v.as_f64());
            let settled_fees = entry.get("settled_fees").and_then(|v| v.as_f64());
            if !balance.is_finite() || !lifetime.is_finite() {
                continue;
            }
            if let Some(account_id) = entry
                .get("account_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                && let Some(worker_val) = entry.get("worker_id").filter(|v| !v.is_null())
            {
                let worker_id_sql = match worker_val {
                    serde_json::Value::Number(n) => n
                        .as_i64()
                        .map(rusqlite::types::Value::Integer)
                        .unwrap_or_else(|| rusqlite::types::Value::Text(n.to_string())),
                    serde_json::Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                    other => rusqlite::types::Value::Text(other.to_string()),
                };
                tx.execute(
                    "INSERT OR IGNORE INTO node_sources(platform, worker_id, account_id, node)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![platform, worker_id_sql, account_id, node_id],
                )?;
            }
            tx.execute(
                "INSERT INTO node_earnings
                 (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(platform, node) DO UPDATE SET
                   balance = excluded.balance,
                   lifetime = MAX(node_earnings.lifetime, excluded.lifetime),
                   currency = excluded.currency,
                   settled_net = COALESCE(excluded.settled_net, node_earnings.settled_net),
                   settled_fees = COALESCE(excluded.settled_fees, node_earnings.settled_fees),
                   updated_at = datetime('now')",
                params![
                    platform,
                    node_id,
                    balance,
                    lifetime,
                    lifetime,
                    currency,
                    settled_net,
                    settled_fees
                ],
            )?;
        }
        let (total_balance, total_lifetime, total_earned): (Option<f64>, Option<f64>, Option<f64>) =
            tx.query_row(
                "SELECT SUM(balance), SUM(lifetime), SUM(lifetime - baseline)
             FROM node_earnings WHERE platform = ?1 AND currency = ?2",
                params![platform, currency],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
        tx.commit()?;
        Ok(NodeTotals {
            balance: round6(total_balance.unwrap_or(0.0)),
            lifetime: round6(total_lifetime.unwrap_or(0.0)),
            earned: round6(total_earned.unwrap_or(0.0)),
        })
    }

    /// Return rows in `earnings` that have a NULL `fx_rate_usd` and non-USD currency.
    pub fn list_unpriced_earnings(&self, limit: usize) -> Result<Vec<EarningRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT id, platform, balance, currency, date, fx_rate_usd, source, account_id, earned, payout_address, daily_low
             FROM earnings
             WHERE fx_rate_usd IS NULL AND UPPER(currency) != 'USD'
             ORDER BY date DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |row| {
            Ok(EarningRow {
                id: row.get(0)?,
                platform: row.get(1)?,
                balance: row.get(2)?,
                currency: row.get(3)?,
                date: row.get(4)?,
                fx_rate_usd: row.get(5)?,
                source: row.get(6)?,
                account_id: row.get(7)?,
                earned: row.get(8)?,
                payout_address: row.get(9)?,
                daily_low: row.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Backfill `fx_rate_usd` on a single `earnings` row where it is currently NULL.
    pub fn backfill_earning_fx_rate(&self, id: i64, fx_rate_usd: f64) -> Result<bool, StoreError> {
        let db = self.connection_lock();
        let changed = db.execute(
            "UPDATE earnings SET fx_rate_usd = ?1 WHERE id = ?2 AND fx_rate_usd IS NULL",
            params![fx_rate_usd, id],
        )?;
        Ok(changed > 0)
    }

    // ── Workers & Stale Worker Sweep ──────────────────────────────────────

    /// List all workers ordered by id.
    pub fn list_workers(&self) -> Result<Vec<WorkerRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT id, client_id, name, url, status, containers, system_info, last_heartbeat
             FROM workers ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(WorkerRow {
                id: row.get(0)?,
                client_id: row.get(1)?,
                name: row.get(2)?,
                url: row.get(3)?,
                status: row.get(4)?,
                containers_json: row.get(5)?,
                system_info_json: row.get(6)?,
                last_heartbeat: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Mark online workers whose `last_heartbeat` is older than `cutoff_iso` as `offline`.
    /// Returns the `(id, client_id, name)` of workers transitioned to offline.
    pub fn mark_stale_workers_offline(
        &self,
        cutoff_iso: &str,
    ) -> Result<Vec<(i64, String, String)>, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stale: Vec<(i64, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, client_id, name FROM workers
                 WHERE status = 'online'
                   AND last_heartbeat IS NOT NULL
                   AND last_heartbeat < ?1",
            )?;
            let rows = stmt.query_map([cutoff_iso], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        for &(id, _, _) in &stale {
            tx.execute("UPDATE workers SET status = 'offline' WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(stale)
    }

    /// List all workers with `apps` and `api_key_enc` presence (never returning the encrypted key).
    pub fn list_workers_full(&self) -> Result<Vec<WorkerFullRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT id, client_id, name, url, status, containers, apps, system_info, last_heartbeat,
                    (api_key_enc IS NOT NULL AND api_key_enc != '') AS has_api_key
             FROM workers ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            let has_key: i64 = row.get(9)?;
            Ok(WorkerFullRow {
                id: row.get(0)?,
                client_id: row.get(1)?,
                name: row.get(2)?,
                url: row.get(3)?,
                status: row.get(4)?,
                containers_json: row.get(5)?,
                apps_json: row.get(6)?,
                system_info_json: row.get(7)?,
                last_heartbeat: row.get(8)?,
                has_api_key: has_key != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Look up a worker's current `client_id` by row id (used to follow phone identity moves).
    pub fn get_worker_client_id(&self, worker_id: i64) -> Result<Option<String>, StoreError> {
        let db = self.connection_lock();
        let cid: Option<String> = db
            .query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                [worker_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(cid)
    }

    /// Port of `app/database.py:mark_worker_offline_if_unchanged`:
    /// Mark a single worker offline only if it is still `online` and its `last_heartbeat`
    /// matches `expected_heartbeat`. Returns `true` if the row was updated.
    pub fn mark_worker_offline_if_unchanged(
        &self,
        worker_id: i64,
        expected_heartbeat: &str,
    ) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE workers SET status = 'offline'
             WHERE id = ?1 AND last_heartbeat = ?2 AND status = 'online'",
            params![worker_id, expected_heartbeat],
        )?;
        tx.commit()?;
        Ok(updated == 1)
    }

    /// Port of `app/database.py:delete_worker` (`_delete_worker_rows`) in one `BEGIN IMMEDIATE`
    /// transaction: retire active identities, unbind enrollment tokens, clear upgrade mode,
    /// remove the worker, its `proxied_copies`, and its Activity rows under `secure_delete = ON`.
    pub fn delete_worker_tx(&self, worker_id: i64) -> Result<bool, StoreError> {
        self.delete_worker_inner(worker_id, None, &BTreeMap::new())
    }

    /// Manual worker deletion that also preserves pre-ledger device identifiers from
    /// `deployment_specs` and legacy `deployments` rows before removing the worker.
    pub fn delete_worker_with_identities_tx(
        &self,
        worker_id: i64,
        identity_keys: &BTreeMap<String, Vec<String>>,
    ) -> Result<bool, StoreError> {
        self.delete_worker_inner(worker_id, None, identity_keys)
    }

    /// Conditional stale-worker purge: deletes only when the worker is STILL `offline`,
    /// still has no `api_key_enc`, and still has the exact `last_heartbeat` read by the sweep.
    /// Prevents deleting a worker that enrolled or heartbeated while the sweep was running.
    pub fn delete_stale_unenrolled_worker_tx(
        &self,
        worker_id: i64,
        expected_heartbeat: &str,
    ) -> Result<bool, StoreError> {
        self.delete_worker_inner(worker_id, Some(expected_heartbeat), &BTreeMap::new())
    }

    /// Conditional stale-worker purge that also retires pre-ledger device identifiers from
    /// `deployment_specs` (`app/database.py:_retire_identities`) before removing the worker.
    pub fn delete_stale_unenrolled_worker_with_identities_tx(
        &self,
        worker_id: i64,
        expected_heartbeat: &str,
        identity_keys: &BTreeMap<String, Vec<String>>,
    ) -> Result<bool, StoreError> {
        self.delete_worker_inner(worker_id, Some(expected_heartbeat), identity_keys)
    }

    fn delete_worker_inner(
        &self,
        worker_id: i64,
        stale_heartbeat: Option<&str>,
        identity_keys: &BTreeMap<String, Vec<String>>,
    ) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let prev_secure: i64 = db
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))
            .unwrap_or(0);
        db.execute_batch("PRAGMA secure_delete = ON;")?;
        let outcome = (|| -> Result<bool, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let worker_row: Option<(String, String)> = if let Some(expected_hb) = stale_heartbeat {
                tx.query_row(
                    "SELECT client_id, COALESCE(containers, '[]') FROM workers
                     WHERE id = ?1
                       AND status = 'offline'
                       AND (api_key_enc IS NULL OR api_key_enc = '')
                       AND last_heartbeat = ?2",
                    params![worker_id, expected_hb],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
            } else {
                tx.query_row(
                    "SELECT client_id, COALESCE(containers, '[]') FROM workers WHERE id = ?1",
                    [worker_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
            };
            let client_id = worker_row.as_ref().map(|(cid, _)| cid.clone());
            let worker_containers = worker_row
                .as_ref()
                .map(|(_, c)| c.as_str())
                .unwrap_or("[]")
                .to_owned();
            let deleted = if let Some(expected_hb) = stale_heartbeat {
                tx.execute(
                    "DELETE FROM workers
                     WHERE id = ?1
                       AND status = 'offline'
                       AND (api_key_enc IS NULL OR api_key_enc = '')
                       AND last_heartbeat = ?2",
                    params![worker_id, expected_hb],
                )?
            } else {
                tx.execute("DELETE FROM workers WHERE id = ?1", [worker_id])?
            };
            if deleted == 0 {
                tx.commit()?;
                return Ok(false);
            }
            if !identity_keys.is_empty() {
                let mut spec_stmt = tx.prepare(
                    "SELECT slug, spec_encrypted FROM deployment_specs WHERE worker_id = ?1",
                )?;
                let mut spec_rows: Vec<(String, String)> = spec_stmt
                    .query_map([worker_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(spec_stmt);
                // Also include legacy fleet-wide `deployments` rows whose recorded container_id
                // ran on this worker and is not already covered by `deployment_specs`.
                let covered_slugs: std::collections::BTreeSet<String> =
                    spec_rows.iter().map(|(s, _)| s.clone()).collect();
                if let Ok(serde_json::Value::Array(c_entries)) =
                    serde_json::from_str::<serde_json::Value>(&worker_containers)
                {
                    let mut dep_stmt =
                        tx.prepare("SELECT slug, container_id, spec_encrypted FROM deployments")?;
                    let legacy_rows: Vec<(String, String, String)> = dep_stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    drop(dep_stmt);
                    for (slug, cid, enc) in legacy_rows {
                        if covered_slugs.contains(&slug) || cid.is_empty() || enc.is_empty() {
                            continue;
                        }
                        let on_worker = c_entries.iter().any(|e| {
                            e["slug"].as_str() == Some(slug.as_str())
                                && e["container_id"]
                                    .as_str()
                                    .or_else(|| e["id"].as_str())
                                    .is_some_and(|wcid| wcid.len() >= 12 && cid.starts_with(wcid))
                        });
                        if on_worker {
                            spec_rows.push((slug, enc));
                        }
                    }
                }
                for (slug, enc) in spec_rows {
                    let Some(keys) = identity_keys.get(&slug) else {
                        continue;
                    };
                    if keys.is_empty() {
                        continue;
                    }
                    let plain = match self.fernet().decrypt_value(&enc) {
                        Ok(p) => p,
                        Err(err) => {
                            eprintln!(
                                "delete_worker: could not decrypt spec for {slug} worker={worker_id}: {err}"
                            );
                            continue;
                        }
                    };
                    let spec = match serde_json::from_str::<serde_json::Value>(&plain) {
                        Ok(s) => s,
                        Err(err) => {
                            eprintln!(
                                "delete_worker: invalid spec JSON for {slug} worker={worker_id}: {err}"
                            );
                            continue;
                        }
                    };
                    let Some(env) = spec.get("env").and_then(serde_json::Value::as_object) else {
                        continue;
                    };
                    let instance = spec
                        .get("instance")
                        .and_then(|v| {
                            v.as_i64()
                                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                        })
                        .filter(|&n| n >= 1)
                        .unwrap_or(1)
                        .to_string();
                    for key in keys {
                        let raw_val = match env.get(key) {
                            Some(serde_json::Value::String(s)) => s.trim().to_owned(),
                            Some(serde_json::Value::Number(n)) => n.to_string(),
                            Some(serde_json::Value::Bool(b)) => {
                                if *b { "True" } else { "False" }.to_owned()
                            }
                            _ => continue,
                        };
                        if raw_val.is_empty() || raw_val.chars().count() > 256 {
                            continue;
                        }
                        let val = raw_val.as_str();
                        let mut existing_stmt = tx.prepare(
                            "SELECT value_encrypted FROM device_identities
                             WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3
                               AND kind = 'env' AND name = ?4 AND status IN ('active', 'retired')",
                        )?;
                        let already = existing_stmt
                            .query_map(params![slug, worker_id, instance, key], |r| {
                                r.get::<_, String>(0)
                            })?
                            .filter_map(Result::ok)
                            .any(|ct| self.fernet().decrypt_value(&ct).is_ok_and(|p| p == val));
                        drop(existing_stmt);
                        if !already {
                            let ct = self
                                .fernet()
                                .encrypt_value(val)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            tx.execute(
                                "INSERT INTO device_identities
                                 (slug, worker_id, instance, kind, name, value_encrypted, source, status, retired_at)
                                 VALUES (?1, ?2, ?3, 'env', ?4, ?5, 'deploy', 'retired', datetime('now'))",
                                params![slug, worker_id, instance, key, ct],
                            )?;
                        }
                    }
                }
            }
            tx.execute(
                "UPDATE device_identities SET status = 'retired', retired_at = datetime('now')
                 WHERE worker_id = ?1 AND status = 'active'",
                [worker_id],
            )?;
            if let Some(cid) = client_id.as_deref() {
                tx.execute(
                    "UPDATE enrollment_tokens SET client_id = NULL WHERE client_id = ?1",
                    [cid],
                )?;
                tx.execute(
                    "DELETE FROM config WHERE key = 'worker_' || ?1 || '_upgrade_mode'",
                    [cid],
                )?;
            }
            tx.execute(
                "DELETE FROM proxied_copies WHERE worker_id = ?1",
                [worker_id],
            )?;
            // The last two also go by cascade, but only on a connection with foreign keys on.
            for table in [
                "activity_dest_raw",
                "activity_samples",
                "activity_hourly",
                "worker_identities",
                "desktop_instances",
            ] {
                let exists: i64 = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if exists == 1 {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE worker_id = ?1"),
                        [worker_id],
                    )?;
                }
            }
            tx.commit()?;
            Ok(true)
        })();
        if outcome.as_ref().is_ok_and(|&deleted| deleted) {
            let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }
        let _ = db.execute_batch(&format!("PRAGMA secure_delete = {prev_secure};"));
        outcome
    }

    /// Port of `app/database.py:record_health_events`: insert all events for a health-check
    /// cycle in a single `BEGIN IMMEDIATE` transaction.
    pub fn record_health_events(
        &self,
        events: &[(String, String, String)],
    ) -> Result<usize, StoreError> {
        if events.is_empty() {
            return Ok(0);
        }
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt =
            tx.prepare("INSERT INTO health_events (slug, event, detail) VALUES (?1, ?2, ?3)")?;
        let mut count = 0usize;
        for (slug, event, detail) in events {
            count += stmt.execute(params![slug, event, detail])?;
        }
        drop(stmt);
        tx.commit()?;
        Ok(count)
    }

    /// Port of `app/database.py:record_health_event`.
    pub fn record_health_event(
        &self,
        slug: &str,
        event: &str,
        detail: &str,
        worker_id: Option<i64>,
        instance: Option<i64>,
    ) -> Result<(), StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO health_events (slug, event, detail, worker_id, instance)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![slug, event, detail, worker_id, instance],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Port of `app/database.py:get_last_lifecycle_event`.
    pub fn get_last_lifecycle_event(
        &self,
        slug: &str,
        worker_id: Option<i64>,
        instance: i64,
    ) -> Result<Option<(String, String)>, StoreError> {
        let db = self.connection_lock();
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT event, created_at FROM health_events
                 WHERE slug = ?1 AND event IN ('start', 'stop', 'restart', 'remove')
                   AND (worker_id = ?2 OR worker_id IS NULL)
                   AND (instance = ?3 OR instance IS NULL)
                 ORDER BY id DESC LIMIT 1",
                params![slug, worker_id, instance],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Port of `app/database.py:list_deployment_placements`.
    pub fn list_deployment_placements(&self) -> Result<Vec<DeploymentPlacement>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, worker_id, deployed_at FROM deployment_specs ORDER BY slug, worker_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DeploymentPlacement {
                slug: row.get(0)?,
                worker_id: row.get(1)?,
                deployed_at: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:list_proxied_copies`.
    pub fn list_proxied_copies(&self) -> Result<Vec<ProxiedCopyRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT proxy_id, worker_id, slug, stopped_by_cap, removing_since, created_at
             FROM proxied_copies ORDER BY proxy_id, worker_id, slug",
        )?;
        let rows = stmt.query_map([], |row| {
            let stopped: i64 = row.get(3)?;
            Ok(ProxiedCopyRow {
                proxy_id: row.get(0)?,
                worker_id: row.get(1)?,
                slug: row.get(2)?,
                stopped_by_cap: stopped != 0,
                removing_since: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// List proxy display names and state JSON without exposing proxy URLs or credentials.
    pub fn list_proxy_infos(&self) -> Result<Vec<ProxyInfoRow>, StoreError> {
        let rows: Vec<(i64, String, String)> = {
            let db = self.connection_lock();
            let mut stmt =
                db.prepare("SELECT id, definition_encrypted, state FROM proxies ORDER BY id")?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            let mut out = Vec::new();
            for row in mapped {
                out.push(row?);
            }
            out
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, enc, state_json) in rows {
            let name = self
                .decode_spec(&enc)
                .and_then(|v| {
                    v.get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|s| !s.is_empty());
            out.push(ProxyInfoRow {
                id,
                name,
                state_json,
            });
        }
        Ok(out)
    }

    /// Port of `app/database.py:get_usage_hourly(since_hour)`.
    pub fn get_usage_hourly_since(
        &self,
        since_hour: i64,
    ) -> Result<Vec<UsageHourlyRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT worker_id, container, hour, slug, tx_bytes, net_seconds
             FROM usage_hourly WHERE hour >= ?1",
        )?;
        let rows = stmt.query_map([since_hour], |row| {
            Ok(UsageHourlyRow {
                worker_id: row.get(0)?,
                container: row.get(1)?,
                hour: row.get(2)?,
                slug: row.get(3)?,
                tx_bytes: opt_i64_from_sql(row, 4)?,
                net_seconds: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:get_usage_hourly(since_hour, worker_id)` for activity spike detection.
    pub fn get_usage_hourly_bytes_for_worker(
        &self,
        since_hour: i64,
        worker_id: i64,
    ) -> Result<Vec<UsageHourlyBytesRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT container, hour, rx_bytes, tx_bytes
             FROM usage_hourly WHERE hour >= ?1 AND worker_id = ?2",
        )?;
        let rows = stmt.query_map(params![since_hour, worker_id], |row| {
            Ok(UsageHourlyBytesRow {
                container: row.get(0)?,
                hour: row.get(1)?,
                rx_bytes: opt_i64_from_sql(row, 2)?,
                tx_bytes: opt_i64_from_sql(row, 3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:get_activity_opens_hourly(since_hour)`.
    pub fn get_activity_opens_hourly(
        &self,
        since_hour: i64,
    ) -> Result<Vec<ActivityOpensHourlyRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT worker_id, container, (window_end - 1) / 3600 * 3600 AS hour,
                    CASE WHEN COUNT(opens) * 2 >= COUNT(*) THEN SUM(opens) END AS opens
             FROM activity_samples WHERE window_end > ?1
             GROUP BY worker_id, container, hour ORDER BY worker_id, container, hour",
        )?;
        let rows = stmt.query_map([since_hour], |row| {
            Ok(ActivityOpensHourlyRow {
                worker_id: row.get(0)?,
                container: row.get(1)?,
                hour: row.get(2)?,
                opens: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:delete_pending_device_link`.
    pub fn delete_pending_device_link(
        &self,
        slug: &str,
        device_id: &str,
    ) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deleted = tx.execute(
            "DELETE FROM pending_device_links WHERE slug = ?1 AND device_id = ?2",
            params![slug, device_id],
        )?;
        tx.commit()?;
        Ok(deleted > 0)
    }

    /// Port of `app/database.py:update_pending_device_link`.
    pub fn update_pending_device_link(
        &self,
        slug: &str,
        device_id: &str,
        attempts: i64,
        next_at: &str,
        gave_up: bool,
    ) -> Result<bool, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE pending_device_links
             SET attempts = ?1, next_at = ?2, gave_up = ?3
             WHERE slug = ?4 AND device_id = ?5",
            params![attempts, next_at, i64::from(gave_up), slug, device_id],
        )?;
        tx.commit()?;
        Ok(updated > 0)
    }

    /// Port of `app/database.py:get_deployed_env_values(slug, key)`:
    /// Read decrypted `env[key]` from every `deployment_specs` row of `slug` on existing workers.
    pub fn get_deployed_env_values(
        &self,
        slug: &str,
        env_key: &str,
    ) -> Result<BTreeSet<String>, StoreError> {
        let blobs: Vec<String> = {
            let db = self.connection_lock();
            let mut stmt = db.prepare(
                "SELECT spec_encrypted FROM deployment_specs
                 WHERE slug = ?1 AND worker_id IN (SELECT id FROM workers)",
            )?;
            let rows = stmt.query_map([slug], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        let mut values = BTreeSet::new();
        for blob in blobs {
            let Some(parsed) = self.decode_spec(&blob) else {
                continue;
            };
            if let Some(env) = parsed.get("env").and_then(serde_json::Value::as_object)
                && let Some(val) = env.get(env_key)
            {
                let text = match val {
                    serde_json::Value::String(s) => s.trim().to_owned(),
                    serde_json::Value::Null => String::new(),
                    other => other.to_string(),
                };
                if !text.is_empty() {
                    values.insert(text);
                }
            }
        }
        Ok(values)
    }

    /// Whether any row exists in `earnings`.
    pub fn has_any_earnings(&self) -> Result<bool, StoreError> {
        let db = self.connection_lock();
        let exists: bool =
            db.query_row("SELECT EXISTS(SELECT 1 FROM earnings)", [], |r| r.get(0))?;
        Ok(exists)
    }

    /// Owner's configured timezone from `user_preferences` (first owner with a non-empty timezone).
    pub fn owner_timezone(&self) -> Result<Option<String>, StoreError> {
        let db = self.connection_lock();
        let tz: Option<String> = db
            .query_row(
                "SELECT p.timezone FROM user_preferences p
                 JOIN users u ON u.id = p.user_id
                 WHERE u.role = 'owner' AND p.timezone IS NOT NULL AND p.timezone != ''
                 ORDER BY u.id ASC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(tz)
    }

    // ── Alerts, Pending Device Links, Obligations, Proxies, Claims ────────

    /// Port of `app/database.py:record_alert`:
    /// Persist an alert with per-`(kind, subject)` cooldown deduplication (`ALERT_COOLDOWN_HOURS = 24`).
    /// Returns `Ok(Some(id))` when a new alert row was inserted or an existing row still has
    /// `push_pending = 1`, and `Ok(None)` when suppressed by cooldown.
    ///
    /// While in cooldown, refreshes `category` and `message` on the existing row without
    /// inserting a duplicate, keeping the `alerts` table bounded.
    pub fn record_alert(
        &self,
        kind: &str,
        subject: &str,
        message: &str,
        category: Option<&str>,
        cooldown_hours: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let allowed = match kind {
            "account_disabled" => matches!(category, Some("collector" | "log")),
            _ => matches!(category, Some("auth" | "transient" | "shape")),
        };
        let clean_category = if allowed { category } else { None };
        let hours = cooldown_hours.unwrap_or(ALERT_COOLDOWN_HOURS);
        let window = format!("-{hours} hours");
        let push_pending = i32::from(matches!(kind, "account_disabled" | "claim"));

        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, push_pending FROM alerts
                 WHERE kind = ?1 AND subject = ?2 AND created_at > datetime('now', ?3)
                 ORDER BY id DESC LIMIT 1",
                params![kind, subject, window],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((id, pending)) = existing {
            tx.execute(
                "UPDATE alerts
                 SET category = ?1, message = ?2,
                     created_at = CASE
                         WHEN kind = 'account_disabled' AND category IS NOT ?1 AND ?1 = 'collector'
                         THEN strftime('%Y-%m-%d %H:%M:%f', 'now')
                         ELSE created_at END
                 WHERE id = ?3",
                params![clean_category, message, id],
            )?;
            tx.commit()?;
            return Ok(if pending != 0 { Some(id) } else { None });
        }
        tx.execute(
            "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, CASE WHEN ?1 = 'account_disabled'
                 THEN strftime('%Y-%m-%d %H:%M:%f', 'now') ELSE datetime('now') END)",
            params![kind, subject, message, clean_category, push_pending],
        )?;
        let row_id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some(row_id))
    }

    /// Port of `app/database.py:clear_alerts`:
    /// Drop stored alerts (all, one `kind`, or one `subject` within a `kind`) on recovery.
    pub fn clear_alerts(
        &self,
        kind: Option<&str>,
        subject: Option<&str>,
    ) -> Result<usize, StoreError> {
        let db = self.connection_lock();
        let deleted = match (kind, subject) {
            (Some(k), Some(s)) => db.execute(
                "DELETE FROM alerts WHERE kind = ?1 AND subject = ?2",
                params![k, s],
            )?,
            (Some(k), None) => db.execute("DELETE FROM alerts WHERE kind = ?1", [k])?,
            (None, Some(s)) => db.execute("DELETE FROM alerts WHERE subject = ?1", [s])?,
            (None, None) => db.execute("DELETE FROM alerts", [])?,
        };
        Ok(deleted)
    }

    /// List alerts of a given `kind` (newest first).
    pub fn list_alerts_by_kind(
        &self,
        kind: &str,
        limit: usize,
    ) -> Result<Vec<AlertRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT id, kind, subject, message, category, push_pending, created_at
             FROM alerts WHERE kind = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![kind, limit as i64], |row| {
            let pending: i64 = row.get(5)?;
            Ok(AlertRow {
                id: row.get(0)?,
                kind: row.get(1)?,
                subject: row.get(2)?,
                message: row.get(3)?,
                category: row.get(4)?,
                push_pending: pending != 0,
                created_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// List due pending device links (`gave_up = 0 AND next_at <= now_iso`).
    pub fn list_due_device_links(
        &self,
        now_iso: &str,
    ) -> Result<Vec<PendingDeviceLink>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, device_id, name, attempts, first_at, next_at, gave_up
             FROM pending_device_links
             WHERE gave_up = 0 AND next_at <= ?1
             ORDER BY next_at, slug, device_id",
        )?;
        let rows = stmt.query_map([now_iso], |row| {
            let gave_up: i64 = row.get(6)?;
            Ok(PendingDeviceLink {
                slug: row.get(0)?,
                device_id: row.get(1)?,
                name: row.get(2)?,
                attempts: row.get(3)?,
                first_at: row.get(4)?,
                next_at: row.get(5)?,
                gave_up: gave_up != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// List all pending device links regardless of due time (`app/database.py:list_pending_device_links`).
    pub fn list_pending_device_links(&self) -> Result<Vec<PendingDeviceLink>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, device_id, name, attempts, first_at, next_at, gave_up
             FROM pending_device_links
             ORDER BY next_at, slug, device_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let gave_up: i64 = row.get(6)?;
            Ok(PendingDeviceLink {
                slug: row.get(0)?,
                device_id: row.get(1)?,
                name: row.get(2)?,
                attempts: row.get(3)?,
                first_at: row.get(4)?,
                next_at: row.get(5)?,
                gave_up: gave_up != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Port of `app/database.py:record_node_identity` (`:8587-8645`).
    pub fn record_node_identity(
        &self,
        slug: &str,
        worker_id: i64,
        value: &str,
        copy: i64,
    ) -> Result<bool, StoreError> {
        const MAX_COPY: i64 = 32;
        const KEEP_RETIRED: i64 = 4;
        let trimmed = value.trim();
        let bytes = trimmed.as_bytes();
        let valid_identity = !bytes.is_empty()
            && bytes.len() <= 128
            && bytes[0].is_ascii_alphanumeric()
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
        if !valid_identity || !(1..=MAX_COPY).contains(&copy) {
            return Ok(false);
        }
        let copy_str = copy.to_string();
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, value_encrypted FROM device_identities
                 WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3 AND kind = 'node'
                 ORDER BY id DESC",
            )?;
            let mapped = stmt.query_map(params![slug, worker_id, &copy_str], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            mapped.flatten().collect()
        };
        let matched_id = existing.iter().find_map(|(id, enc)| {
            let plain = self.decrypt_lossy(enc);
            plain.eq_ignore_ascii_case(trimmed).then_some(*id)
        });
        tx.execute(
            "UPDATE device_identities
             SET status = 'retired', retired_at = datetime('now')
             WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3 AND kind = 'node'
               AND status = 'active' AND id != ?4",
            params![slug, worker_id, &copy_str, matched_id.unwrap_or(-1)],
        )?;
        if let Some(id) = matched_id {
            tx.execute(
                "UPDATE device_identities
                 SET status = 'active', retired_at = NULL, last_seen = datetime('now')
                 WHERE id = ?1",
                params![id],
            )?;
        } else {
            let encrypted = self.fernet().encrypt_value(trimmed).map_err(|e| {
                StoreError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
            })?;
            tx.execute(
                "INSERT INTO device_identities
                 (slug, worker_id, instance, kind, name, source, value_encrypted, status, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, 'node', 'node identity', 'node', ?4, 'active', datetime('now'), datetime('now'))",
                params![slug, worker_id, &copy_str, encrypted],
            )?;
        }
        tx.execute(
            "DELETE FROM device_identities
             WHERE id IN (
                 SELECT id FROM device_identities
                 WHERE slug = ?1 AND worker_id = ?2 AND kind = 'node' AND status = 'retired'
                 ORDER BY retired_at DESC, id DESC LIMIT -1 OFFSET ?3
             )",
            params![slug, worker_id, KEEP_RETIRED],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Port of `app/database.py:purge_activity_raw`:
    /// Delete raw destinations older than 24h (`now_unix - 86400`), delete every activity
    /// row belonging to removed workers, using `PRAGMA secure_delete = ON` (as 3.x
    /// `_activity_connect` does), and fold the WAL back into the DB file.
    pub fn purge_activity_raw(&self, now_unix: i64) -> Result<usize, StoreError> {
        let cutoff = now_unix - 86_400;
        let mut db = self.connection_lock();
        let prev_secure: i64 = db
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))
            .unwrap_or(0);
        db.execute_batch("PRAGMA secure_delete = ON;")?;
        let outcome = (|| -> Result<usize, StoreError> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut total = tx.execute(
                "DELETE FROM activity_dest_raw WHERE window_end < ?1",
                [cutoff],
            )?;
            for table in ["activity_dest_raw", "activity_samples", "activity_hourly"] {
                let sql =
                    format!("DELETE FROM {table} WHERE worker_id NOT IN (SELECT id FROM workers)");
                total += tx.execute(&sql, [])?;
            }
            tx.commit()?;
            let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            Ok(total)
        })();
        let _ = db.execute_batch(&format!("PRAGMA secure_delete = {prev_secure};"));
        outcome
    }

    /// Collect all currently active public fleet egress IPs (`app/routers/ip_checks.py:known_egresses`).
    pub fn known_egress_ips(&self) -> Result<Vec<String>, StoreError> {
        let mut seen = BTreeSet::new();
        for worker in self.list_workers()? {
            let serde_json::Value::Object(info) =
                crate::parse_json_object_lossy(&worker.system_info_json)
            else {
                continue;
            };
            let is_phone = info.get("device_type").and_then(|v| v.as_str()) == Some("android")
                || info
                    .get("os")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"));
            if is_phone {
                continue;
            }
            if let Some(ip) = info
                .get("egress_ip")
                .and_then(|v| v.as_str())
                .and_then(public_ip)
            {
                seen.insert(ip);
            }
        }
        let proxy_rows: Vec<(String, String)> = {
            let db = self.connection_lock();
            let mut stmt =
                db.prepare("SELECT definition_encrypted, state FROM proxies ORDER BY id")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        for (def_enc, state_json) in proxy_rows {
            let rotating = self
                .fernet()
                .decrypt_value(&def_enc)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|v| v.get("rotating").and_then(|r| r.as_bool()))
                .unwrap_or(false);
            let Ok(state) = serde_json::from_str::<serde_json::Value>(&state_json) else {
                continue;
            };
            let field = if rotating {
                "last_test_exit_ip"
            } else {
                "last_exit_ip"
            };
            if let Some(ip) = state
                .get(field)
                .and_then(|v| v.as_str())
                .and_then(public_ip)
            {
                seen.insert(ip);
            }
        }
        Ok(seen.into_iter().collect())
    }

    /// Port of `app/ip_quality.py:purge` (the purge half of `ip_checks_hourly`):
    /// Stamps currently active fleet egresses as seen, then deletes cached answers and `seen`
    /// rows older than 30 days (`IP_CHECK_KEEP_SECONDS`) from `ipq-cache.sqlite` using
    /// `PRAGMA secure_delete = ON`.
    pub fn purge_ip_checks_cache(&self, now_unix: f64) -> Result<usize, StoreError> {
        let Some(cache_path) = self
            .db_path()
            .and_then(|p| p.parent())
            .map(|dir| dir.join("ipq-cache.sqlite"))
        else {
            return Ok(0);
        };
        if !cache_path.is_file() {
            return Ok(0);
        }
        let live = self.known_egress_ips()?;
        let mut conn = Connection::open(&cache_path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        conn.execute_batch(
            "PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS answers (
                 ip TEXT NOT NULL, source TEXT NOT NULL, data TEXT, at REAL NOT NULL,
                 ok INTEGER NOT NULL, fails INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL,
                 PRIMARY KEY (ip, source)
             );
             CREATE TABLE IF NOT EXISTS seen (ip TEXT PRIMARY KEY, at REAL NOT NULL);
             CREATE TABLE IF NOT EXISTS budget (
                 source TEXT PRIMARY KEY, day TEXT NOT NULL, used INTEGER NOT NULL,
                 paused_until REAL NOT NULL DEFAULT 0
             );",
        )?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for ip in &live {
            tx.execute(
                "INSERT OR REPLACE INTO seen(ip, at) VALUES (?1, ?2)",
                params![ip, now_unix],
            )?;
        }
        let cut = now_unix - IP_CHECK_KEEP_SECONDS;
        let deleted = tx.execute(
            "DELETE FROM answers
             WHERE ip IN (SELECT ip FROM seen WHERE at < ?1)
                OR (ip NOT IN (SELECT ip FROM seen) AND at < ?2)",
            params![cut, cut],
        )?;
        tx.execute("DELETE FROM seen WHERE at < ?1", [cut])?;
        tx.commit()?;
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(deleted)
    }

    /// List non-muted obligation rows.
    pub fn list_active_obligations(&self) -> Result<Vec<ObligationRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, rule, anchor_at, done_for, snoozed_until, muted
             FROM obligation_state WHERE muted = 0 ORDER BY slug, rule",
        )?;
        let rows = stmt.query_map([], |row| {
            let muted: i64 = row.get(5)?;
            Ok(ObligationRow {
                slug: row.get(0)?,
                rule: row.get(1)?,
                anchor_at: row.get(2)?,
                done_for: row.get(3)?,
                snoozed_until: row.get(4)?,
                muted: muted != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// List all proxies with their measured state JSON.
    pub fn list_proxies(&self) -> Result<Vec<ProxyRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare("SELECT id, state FROM proxies ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            Ok(ProxyRow {
                id: row.get(0)?,
                state_json: row.get(1)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// List auto-claim enabled services from `claim_state`.
    pub fn list_enabled_claims(&self) -> Result<Vec<ClaimStateRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT slug, auto_enabled, paused, failures, posts, posts_window,
                    next_attempt_at, hold_until, notify_pending, login_fp
             FROM claim_state WHERE auto_enabled = 1 ORDER BY slug",
        )?;
        let rows = stmt.query_map([], |row| {
            let auto: i64 = row.get(1)?;
            Ok(ClaimStateRow {
                slug: row.get(0)?,
                auto_enabled: auto != 0,
                paused: row.get(2)?,
                failures: row.get(3)?,
                posts: row.get(4)?,
                posts_window: row.get(5)?,
                next_attempt_at: row.get(6)?,
                hold_until: row.get(7)?,
                notify_pending: row.get(8)?,
                login_fp: row.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Most recent `claim_log.at` where `result IN ('claimed', 'skipped')` for `slug`
    /// (and matching `login_fp` when present).
    pub fn last_claim_satisfied(
        &self,
        slug: &str,
        login_fp: Option<&str>,
    ) -> Result<Option<String>, StoreError> {
        let db = self.connection_lock();
        let val: Option<String> = db
            .query_row(
                "SELECT MAX(at) FROM claim_log
                 WHERE slug = ?1 AND result IN ('claimed', 'skipped')
                   AND (?2 IS NULL OR login_fp = ?2)",
                params![slug, login_fp],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok(val)
    }

    /// Persist `claim_state` updates after a `claims_tick` evaluation.
    pub fn update_claim_state(
        &self,
        slug: &str,
        update: &ClaimStateUpdate<'_>,
    ) -> Result<(), StoreError> {
        let db = self.connection_lock();
        db.execute(
            "UPDATE claim_state
             SET posts = ?1,
                 posts_window = ?2,
                 failures = ?3,
                 paused = ?4,
                 next_attempt_at = ?5,
                 notify_pending = COALESCE(?6, notify_pending),
                 updated_at = datetime('now')
             WHERE slug = ?7",
            params![
                update.posts,
                update.posts_window,
                update.failures,
                update.paused,
                update.next_attempt_at,
                update.notify_pending,
                slug,
            ],
        )?;
        Ok(())
    }

    /// Append one row to `claim_log`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_claim_log(
        &self,
        slug: &str,
        at_iso: &str,
        trigger: &str,
        result: &str,
        amount: Option<f64>,
        currency: Option<&str>,
        detail: &str,
        login_fp: Option<&str>,
    ) -> Result<i64, StoreError> {
        let db = self.connection_lock();
        db.execute(
            "INSERT INTO claim_log (slug, at, trigger, result, amount, currency, detail, login_fp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                slug, at_iso, trigger, result, amount, currency, detail, login_fp
            ],
        )?;
        Ok(db.last_insert_rowid())
    }

    // ── Durable Scheduler Stamps & Vacuum ─────────────────────────────────

    /// Read `collection_status.succeeded` (`id = 1`), returning `None` if never recorded.
    pub fn get_collection_succeeded(&self) -> Result<Option<bool>, StoreError> {
        let db = self.connection_lock();
        let val: Option<i64> = db
            .query_row(
                "SELECT succeeded FROM collection_status WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val.map(|v| v != 0))
    }

    /// Persist `collection_status.succeeded` (`id = 1`).
    pub fn set_collection_succeeded(&self, succeeded: bool) -> Result<(), StoreError> {
        let db = self.connection_lock();
        db.execute(
            "INSERT INTO collection_status (id, succeeded) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET succeeded = excluded.succeeded",
            [i32::from(succeeded)],
        )?;
        Ok(())
    }

    /// Port of `app/database.py:vacuum_database`:
    /// Uses `PRAGMA incremental_vacuum` when `auto_vacuum = INCREMENTAL (2)`, otherwise
    /// converts once via `PRAGMA cache_size = -2000; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;`
    /// (restoring the previous `cache_size` afterwards on the shared connection),
    /// then runs `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub fn vacuum(&self) -> Result<(), StoreError> {
        let db = self.connection_lock();
        let mode: i64 = db
            .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
            .unwrap_or(0);
        if mode == 2 {
            let mut stmt = db.prepare("PRAGMA incremental_vacuum")?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
        } else {
            let prev_cache: i64 = db
                .query_row("PRAGMA cache_size", [], |row| row.get(0))
                .unwrap_or(-2000);
            let res = db.execute_batch(
                "PRAGMA cache_size = -2000; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;",
            );
            let _ = db.execute_batch(&format!("PRAGMA cache_size = {prev_cache};"));
            res?;
        }
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }
}

fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS CSPRNG for collector account UUID");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

fn round6(value: f64) -> f64 {
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Port of `app/egress.py:public_ip`: unwrap IPv4-mapped/compatible IPv6 and keep only
/// globally routable public egress addresses.
pub fn public_ip(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let addr: IpAddr = text.parse().ok()?;
    let unwrapped = match addr {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else if let Some(v4) = v6.to_ipv4()
                && !v6.is_loopback()
                && !v6.is_unspecified()
            {
                IpAddr::V4(v4)
            } else {
                IpAddr::V6(v6)
            }
        }
    };
    let is_public = match unwrapped {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    };
    is_public.then(|| unwrapped.to_string())
}

fn is_public_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    !(v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        // Shared CGNAT 100.64.0.0/10
        || (a == 100 && (64..=127).contains(&b))
        // IETF protocol assignments 192.0.0.0/24
        || (a == 192 && b == 0 && c == 0)
        // Benchmarking 198.18.0.0/15
        || (a == 198 && (b == 18 || b == 19))
        // Reserved 240.0.0.0/4
        || a >= 240
        // "This network" 0.0.0.0/8
        || a == 0)
}

fn is_public_v6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    !(v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        // Unique local fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
        // Documentation 2001:db8::/32
        || (segs[0] == 0x2001 && segs[1] == 0x0db8))
}

/// `app/database.py:_runs_container`: whether a worker's `containers` column shows it running
/// `recorded_id` as `slug`, matched by a short id of at least 12 characters.
fn runs_container(containers_json: Option<&str>, slug: &str, recorded_id: &str) -> bool {
    if recorded_id.is_empty() {
        return false;
    }
    let raw = containers_json.filter(|s| !s.is_empty()).unwrap_or("[]");
    let Ok(serde_json::Value::Array(entries)) = serde_json::from_str::<serde_json::Value>(raw)
    else {
        return false;
    };
    entries.iter().any(|entry| {
        let Some(obj) = entry.as_object() else {
            return false;
        };
        if obj.get("slug").and_then(serde_json::Value::as_str) != Some(slug) {
            return false;
        }
        // `str(entry.get("container_id") or "")`: a number reads as its digits.
        let short_id = match obj.get("container_id") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
            _ => String::new(),
        };
        short_id.chars().count() >= 12 && recorded_id.starts_with(&short_id)
    })
}
