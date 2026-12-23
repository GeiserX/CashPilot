//! Shared in-memory runtime state for fleet and health jobs
//! (`StaleWorkers`, `HealthCheck`, `WindowedSignals`, `WarmCollectorAlerts`,
//! `LoadNotificationPreferences`).
//!
//! Mirrors the module-level state in `app/main.py` while keeping all
//! synchronization safe under Tokio and panic-resilient across jobs.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cashpilot_notifications::Preferences;
use chrono::{DateTime, Utc};

/// Single process-wide per-copy lock map shared by HTTP lifecycle/proxy routes and
/// `WindowedSignals` auto-restart (`app/main.py:_copy_locks` / `_proxy_copy_lock`).
pub fn shared_copy_lock(slug: &str, worker_id: i64, instance: i64) -> Arc<tokio::sync::Mutex<()>> {
    type LockMap = Mutex<BTreeMap<CopyKey, Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<LockMap> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry((slug.to_owned(), worker_id, instance))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Canonical per-(proxy, worker, service) lock sharing the same key space as
/// `WindowedSignals` proxied copies (`PROXIED_COPY_KEY + proxy_id`).
pub fn proxied_copy_lock(proxy_id: i64, worker_id: i64, slug: &str) -> Arc<tokio::sync::Mutex<()>> {
    shared_copy_lock(
        slug,
        worker_id,
        crate::jobs::windowed_signals::PROXIED_COPY_KEY + proxy_id,
    )
}

/// Consecutive online sweeps required before clearing an offline worker alert
/// (`app/main.py:3147`: `_SUSTAINED_RECOVERY_SWEEPS = 2`).
pub const SUSTAINED_RECOVERY_SWEEPS: i64 = 2;
/// Sentinel marking that the worker's offline alert has already been cleared.
pub const STREAK_CLEARED: i64 = -1;
/// Per-worker offline push cooldown (`app/main.py:_WORKER_OFFLINE_PUSH_COOLDOWN_S = 6 * 3600`).
pub const WORKER_OFFLINE_PUSH_COOLDOWN: Duration = Duration::from_secs(6 * 3600);
/// Minimum time between automatic restarts of one copy (`AUTO_RESTART_COOLDOWN_S = 6 * 3600`).
pub const AUTO_RESTART_COOLDOWN_SECS: f64 = 6.0 * 3600.0;
/// Maximum age of an unread health-probe check (`PROBE_STALE_SECONDS = 24 * 3600`).
pub const PROBE_STALE_SECONDS: f64 = 24.0 * 3600.0;

/// Key for per-copy windowed hints and auto-restart state: `(slug, worker_id, instance)`.
pub type CopyKey = (String, i64, i64);

/// Key for per-copy account-disabled log refusal evidence: `(worker_id, container_name)`.
pub type RefusingCopy = (Option<i64>, String);
/// Per-service map of refusing copies to `(last_refusal_time, renewing)`.
pub type LogRefusalMap = BTreeMap<RefusingCopy, (Option<DateTime<Utc>>, bool)>;
/// Per-check probe state: `check_index -> (hit, last_read_unix)`.
pub type ProbeCheckMap = BTreeMap<usize, (bool, f64)>;
/// Stored probe definition fingerprint + per-check state.
pub type ProbeCopyState = (String, ProbeCheckMap);

/// Missing-deployment bell scope for a single service.
#[derive(Debug, Clone, Default)]
pub struct MissingBellEntry {
    pub everywhere: Option<bool>,
    pub boxes: Vec<(i64, String)>,
}

/// Inner mutex-protected state for fleet and health jobs.
#[derive(Debug, Default)]
pub struct FleetInner {
    pub notification_prefs: Preferences,
    pub collection_has_run: bool,

    // StaleWorkers state
    pub worker_online_streak: BTreeMap<String, i64>,
    pub worker_last_offline_push: BTreeMap<String, Instant>,
    pub moved_worker_ids: BTreeMap<String, String>,

    // HealthCheck state
    pub blind_workers_logged: Option<(BTreeSet<String>, BTreeSet<String>)>,
    pub container_first_seen_down: BTreeMap<(i64, String), DateTime<Utc>>,
    pub deployment_first_missing: BTreeMap<(String, Option<i64>), DateTime<Utc>>,
    pub missing_bell: BTreeMap<String, MissingBellEntry>,
    pub proxied_first_seen: BTreeMap<String, DateTime<Utc>>,
    pub docker_first_seen: BTreeMap<String, DateTime<Utc>>,
    pub proxy_start_needs_approval: BTreeSet<(i64, i64, String)>,

    // Account-disabled state
    pub account_disabled: BTreeMap<String, String>,
    pub account_disabled_clear_failed: BTreeSet<String>,
    pub collector_says_disabled: BTreeMap<String, Option<DateTime<Utc>>>,
    pub disabled_by_logs: BTreeMap<String, LogRefusalMap>,
    pub restored_account_disabled: BTreeSet<String>,
    pub collected_ok_last_run: BTreeSet<String>,
    pub balance_reads: BTreeMap<String, DateTime<Utc>>,
    pub account_disabled_pushes: BTreeSet<i64>,
    pub account_disabled_push_sent: BTreeMap<i64, String>,

    // WindowedSignals state
    pub windowed_hints: BTreeMap<CopyKey, Vec<String>>,
    pub signal_hints: BTreeMap<CopyKey, Vec<String>>,
    pub probe_hints: BTreeMap<CopyKey, Vec<String>>,
    pub probe_state: BTreeMap<CopyKey, ProbeCopyState>,
    pub auto_restarted_at: BTreeMap<CopyKey, f64>,
    pub owner_stopped_at: BTreeMap<CopyKey, f64>,
}

/// Thread-safe handle to shared fleet/health state across `ServerJobs` and HTTP routes.
#[derive(Clone, Default)]
pub struct FleetHealthState {
    pub inner: Arc<Mutex<FleetInner>>,
    /// Serializes `_account_disabled_check` + `_container_down_check` (mirrors `_account_disabled_lock`).
    pub account_disabled_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes startup and scheduled `_check_windowed_signals` (mirrors `_windowed_lock`).
    pub windowed_lock: Arc<tokio::sync::Mutex<()>>,
    /// In-flight background alert push tasks (drained briefly on shutdown).
    push_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl std::fmt::Debug for FleetHealthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetHealthState").finish_non_exhaustive()
    }
}

impl FleetHealthState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notification_prefs(&self) -> Preferences {
        self.inner
            .lock()
            .map(|g| g.notification_prefs.clone())
            .unwrap_or_default()
    }

    pub fn set_notification_prefs(&self, prefs: Preferences) {
        if let Ok(mut g) = self.inner.lock() {
            g.notification_prefs = prefs;
        }
    }

    pub fn copy_lock(&self, key: &CopyKey) -> Arc<tokio::sync::Mutex<()>> {
        shared_copy_lock(&key.0, key.1, key.2)
    }

    /// Record that a proxied copy's unchecked Start was refused pending owner approval
    /// (`app/main.py:10990`).
    pub fn record_proxy_start_needs_approval(&self, proxy_id: i64, worker_id: i64, slug: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.proxy_start_needs_approval
                .insert((proxy_id, worker_id, slug.to_owned()));
        }
    }

    /// Clear the pending-approval mark once a proxied copy starts cleanly (`app/main.py:10992`).
    pub fn clear_proxy_start_needs_approval(&self, proxy_id: i64, worker_id: i64, slug: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.proxy_start_needs_approval
                .remove(&(proxy_id, worker_id, slug.to_owned()));
        }
    }

    /// Track a background alert push task, pruning already-finished handles.
    pub fn track_push_task(&self, handle: tokio::task::JoinHandle<()>) {
        if let Ok(mut list) = self.push_tasks.lock() {
            list.retain(|h| !h.is_finished());
            list.push(handle);
        }
    }

    /// Wait up to `timeout` for in-flight background alert pushes to complete.
    pub async fn drain_pushes(&self, timeout: Duration) {
        let handles: Vec<_> = {
            let mut list = self.push_tasks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *list)
        };
        if handles.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(timeout, async move {
            for h in handles {
                let _ = h.await;
            }
        })
        .await;
    }

    /// Record the set of slugs collected cleanly in the last collection run (`app/main.py:2933`).
    pub fn record_collected_ok(&self, slugs: impl IntoIterator<Item = String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.collected_ok_last_run = slugs.into_iter().collect();
            g.collection_has_run = true;
        }
    }

    /// Record the latest balance-read timestamp for a service (`app/main.py:2935`).
    pub fn record_balance_read(&self, slug: &str, at: DateTime<Utc>) {
        if let Ok(mut g) = self.inner.lock() {
            g.balance_reads
                .entry(slug.to_owned())
                .and_modify(|cur| {
                    if at > *cur {
                        *cur = at;
                    }
                })
                .or_insert(at);
        }
    }

    /// Record that a collector reported a service's account as disabled (`app/main.py:861`).
    pub fn set_collector_says_disabled(&self, slug: &str, at: Option<DateTime<Utc>>) {
        if let Ok(mut g) = self.inner.lock() {
            g.collector_says_disabled.insert(slug.to_owned(), at);
        }
    }

    /// Clear a collector's account-disabled report once collection succeeds again.
    pub fn clear_collector_says_disabled(&self, slug: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.collector_says_disabled.remove(slug);
        }
    }

    /// Rename per-worker counters when a phone changes its `client_id` (`app/main.py:16071`).
    pub fn rename_worker_client_id(&self, old_cid: &str, new_cid: &str) {
        if old_cid == new_cid {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            if let Some(streak) = g.worker_online_streak.remove(old_cid) {
                g.worker_online_streak.insert(new_cid.to_owned(), streak);
            }
            if let Some(ts) = g.worker_last_offline_push.remove(old_cid) {
                g.worker_last_offline_push
                    .entry(new_cid.to_owned())
                    .and_modify(|cur| {
                        if ts > *cur {
                            *cur = ts;
                        }
                    })
                    .or_insert(ts);
            }
            if let Some(ts) = g.docker_first_seen.remove(old_cid) {
                g.docker_first_seen
                    .entry(new_cid.to_owned())
                    .and_modify(|cur| {
                        if ts < *cur {
                            *cur = ts;
                        }
                    })
                    .or_insert(ts);
            }
            g.moved_worker_ids
                .insert(old_cid.to_owned(), new_cid.to_owned());
        }
    }

    /// Record an owner Stop on a copy so an in-flight windowed sweep does not restart it.
    pub fn record_owner_stop(&self, slug: &str, worker_id: i64, instance: i64, now_unix: f64) {
        if let Ok(mut g) = self.inner.lock() {
            g.owner_stopped_at
                .insert((slug.to_owned(), worker_id, instance), now_unix);
        }
    }

    /// Snapshot of windowed hints for `(slug, worker_id, instance)` (used by `GET /api/services/deployed`).
    pub fn windowed_hints_for(&self, slug: &str, worker_id: i64, instance: i64) -> Vec<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| {
                g.windowed_hints
                    .get(&(slug.to_owned(), worker_id, instance))
                    .cloned()
            })
            .unwrap_or_default()
    }

    /// Snapshot of all current windowed hints.
    pub fn windowed_hints_snapshot(&self) -> BTreeMap<CopyKey, Vec<String>> {
        self.inner
            .lock()
            .map(|g| g.windowed_hints.clone())
            .unwrap_or_default()
    }

    pub fn release_worker_push_floor(&self, subject: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.worker_last_offline_push.remove(subject);
            if let Some(moved) = g.moved_worker_ids.get(subject).cloned() {
                g.worker_last_offline_push.remove(&moved);
            }
        }
    }

    pub fn begin_account_disabled_push(&self, alert_id: i64) -> bool {
        self.inner
            .lock()
            .map(|mut g| g.account_disabled_pushes.insert(alert_id))
            .unwrap_or(false)
    }

    pub fn end_account_disabled_push(&self, alert_id: i64) {
        if let Ok(mut g) = self.inner.lock() {
            g.account_disabled_pushes.remove(&alert_id);
        }
    }

    pub fn is_account_disabled_push_sent(&self, alert_id: i64) -> bool {
        self.inner
            .lock()
            .map(|g| g.account_disabled_push_sent.contains_key(&alert_id))
            .unwrap_or(false)
    }

    pub fn mark_account_disabled_push_sent(&self, alert_id: i64, subject: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.account_disabled_push_sent
                .insert(alert_id, subject.to_owned());
        }
    }

    pub fn clear_account_disabled_push_sent(&self, alert_id: i64) {
        if let Ok(mut g) = self.inner.lock() {
            g.account_disabled_push_sent.remove(&alert_id);
        }
    }
}
