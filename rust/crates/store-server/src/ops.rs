//! Real operational store queries and mutations on [`ServerStore`] for B17b part3:
//! - Five-key runtime wiring (`_background_locale`, `_removed_deployment:*`, `_setup_token`,
//!   `drift_ignored`, `supporter_key`)
//! - Catalog-checked payout-account key writes (`set_config_for_payout_account`)
//! - Durable scheduler stamps (`collection_status`, `last_vacuum_at`, `update_check_*`)
//! - Readings, node readings, deployments, workers, alerts, pending device links,
//!   obligations, proxies, claims, activity rollups, image updates, and vacuum.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use subtle::ConstantTimeEq;

use crate::keys::{
    KEY_DRIFT_IGNORED, KEY_SETUP_TOKEN, PREFIX_REMOVED_DEPLOYMENT, drift_ignore_key,
};
use crate::{ServerStore, StoreError};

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
    pub earned: Option<f64>,
    pub payout_address: Option<String>,
    pub daily_low: Option<f64>,
}

/// Input for recording a collected reading into `earnings`.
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

/// Result of attempting first-owner registration gated by `_setup_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOwnerOutcome {
    Created { user_id: i64 },
    AlreadyInitialized,
    InvalidOrMissingToken,
}

impl ServerStore {
    // ── Config & Five-Key Runtime Wiring ──────────────────────────────────

    /// Read all config key/value pairs, decrypting Fernet-encrypted values transparently.
    pub fn get_all_config(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let rows: Vec<(String, String)> = {
            let db = self.connection_lock();
            let mut stmt = db.prepare("SELECT key, value FROM config ORDER BY key")?;
            let iter = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in iter {
                out.push(row?);
            }
            out
        };
        let mut map = BTreeMap::new();
        for (k, v) in rows {
            let decoded = self.fernet().decrypt_value(&v)?;
            map.insert(k, decoded);
        }
        Ok(map)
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
            tx.execute(
                "INSERT OR IGNORE INTO deployments (slug, container_id, status, deployed_at)
                 VALUES (?1, '', 'external', datetime('now'))",
                [slug],
            )?;
            added.push(slug.to_owned());
        }
        tx.commit()?;
        Ok(added)
    }

    // ── Earnings & Readings ───────────────────────────────────────────────

    /// Record or update a daily reading in `earnings`, maintaining `daily_low` on same-day updates.
    pub fn save_earning(&self, item: &NewEarning<'_>) -> Result<i64, StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(i64, Option<f64>, Option<String>)> = tx
            .query_row(
                "SELECT id, daily_low, payout_address FROM earnings
                 WHERE platform = ?1 AND source = ?2 AND date = ?3
                 ORDER BY id DESC LIMIT 1",
                params![item.platform, item.source, item.date],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let row_id = if let Some((id, prev_low, prev_addr)) = existing {
            let next_low = Some(prev_low.map_or(item.balance, |low| low.min(item.balance)));
            let next_addr = match (prev_addr.as_deref(), item.payout_address) {
                (Some(old), Some(new)) if !old.is_empty() && old != new => Some(""),
                (_, Some(new)) => Some(new),
                (old, None) => old,
            };
            tx.execute(
                "UPDATE earnings
                 SET balance = ?1, currency = ?2, fx_rate_usd = COALESCE(?3, fx_rate_usd),
                     earned = ?4, payout_address = ?5, daily_low = ?6
                 WHERE id = ?7",
                params![
                    item.balance,
                    item.currency,
                    item.fx_rate_usd,
                    item.earned,
                    next_addr,
                    next_low,
                    id
                ],
            )?;
            id
        } else {
            tx.execute(
                "INSERT INTO earnings
                 (platform, balance, currency, date, fx_rate_usd, source, earned, payout_address, daily_low)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    item.platform,
                    item.balance,
                    item.currency,
                    item.date,
                    item.fx_rate_usd,
                    item.source,
                    item.earned,
                    item.payout_address,
                    item.balance,
                ],
            )?;
            tx.last_insert_rowid()
        };
        tx.commit()?;
        Ok(row_id)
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

    /// Most recent stored balance for `platform`, if any (`earnings` newest row).
    pub fn latest_balance(&self, platform: &str) -> Result<Option<f64>, StoreError> {
        let db = self.connection_lock();
        let val: Option<f64> = db
            .query_row(
                "SELECT balance FROM earnings WHERE platform = ?1 ORDER BY date DESC, id DESC LIMIT 1",
                [platform],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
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
    /// Store each node's latest figures in `node_earnings` and return `(total_balance, total_earned)`
    /// across EVERY node ever recorded for `platform`.
    pub fn record_node_figures(
        &self,
        platform: &str,
        nodes: &[serde_json::Value],
        currency: &str,
    ) -> Result<(f64, f64), StoreError> {
        let mut db = self.connection_lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for entry in nodes {
            let Some(node_id) = entry
                .get("node")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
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
            tx.execute(
                "INSERT INTO node_earnings
                 (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees, first_seen, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0.0, ?5, ?6, ?7, datetime('now'), datetime('now'))
                 ON CONFLICT(platform, node) DO UPDATE SET
                   balance = excluded.balance,
                   lifetime = MAX(node_earnings.lifetime, excluded.lifetime),
                   currency = excluded.currency,
                   settled_net = COALESCE(excluded.settled_net, node_earnings.settled_net),
                   settled_fees = COALESCE(excluded.settled_fees, node_earnings.settled_fees),
                   updated_at = datetime('now')",
                params![platform, node_id, balance, lifetime, currency, settled_net, settled_fees],
            )?;
        }
        let (total_balance, total_lifetime): (f64, f64) = tx.query_row(
            "SELECT COALESCE(SUM(balance), 0.0), COALESCE(SUM(lifetime), 0.0)
             FROM node_earnings WHERE platform = ?1",
            [platform],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        tx.commit()?;
        Ok((total_balance, total_lifetime))
    }

    /// Return rows in `earnings` that have a NULL `fx_rate_usd` and non-USD currency.
    pub fn list_unpriced_earnings(&self, limit: usize) -> Result<Vec<EarningRow>, StoreError> {
        let db = self.connection_lock();
        let mut stmt = db.prepare(
            "SELECT id, platform, balance, currency, date, fx_rate_usd, source, earned, payout_address, daily_low
             FROM earnings
             WHERE fx_rate_usd IS NULL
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
                earned: row.get(7)?,
                payout_address: row.get(8)?,
                daily_low: row.get(9)?,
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

    /// Port of `app/database.py:purge_activity_raw`:
    /// Delete raw destinations older than 24h (`now_unix - 86400`), delete every activity
    /// row belonging to removed workers, and fold the WAL back into the DB file.
    pub fn purge_activity_raw(&self, now_unix: i64) -> Result<usize, StoreError> {
        let cutoff = now_unix - 86_400;
        let db = self.connection_lock();
        let mut total = db.execute(
            "DELETE FROM activity_dest_raw WHERE window_end < ?1",
            [cutoff],
        )?;
        for table in ["activity_dest_raw", "activity_samples", "activity_hourly"] {
            let sql =
                format!("DELETE FROM {table} WHERE worker_id NOT IN (SELECT id FROM workers)");
            total += db.execute(&sql, [])?;
        }
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(total)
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
    /// converts once via `PRAGMA cache_size = -2000; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;`,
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
            db.execute_batch(
                "PRAGMA cache_size = -2000; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;",
            )?;
        }
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }
}
