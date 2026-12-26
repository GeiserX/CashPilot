//! Shared in-memory runtime state for fleet and health jobs
//! (`StaleWorkers`, `HealthCheck`, `WindowedSignals`, `WarmCollectorAlerts`,
//! `LoadNotificationPreferences`).
//!
//! Mirrors the module-level state in `app/main.py` while keeping all
//! synchronization safe under Tokio and panic-resilient across jobs.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cashpilot_catalog::Catalog;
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

/// One unlinked device exposed in the owner's live bell (`app/main.py:2492-2509`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlinkedDeviceInfo {
    pub id: String,
    pub masked: String,
    pub url: String,
}

/// Live in-process bell entry (`app/main.py:_collector_alerts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBellEntry {
    pub kind: String,
    pub platform: String,
    pub error: String,
    pub category: Option<String>,
    pub focus_target: Option<String>,
    pub devices: Vec<UnlinkedDeviceInfo>,
    pub device_steps: Option<String>,
    pub name: Option<String>,
    pub support_url: Option<String>,
    pub everywhere: Option<bool>,
    pub boxes: Vec<(i64, String)>,
}

impl LiveBellEntry {
    pub fn simple(
        kind: impl Into<String>,
        platform: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            platform: platform.into(),
            error: error.into(),
            category: None,
            focus_target: None,
            devices: Vec::new(),
            device_steps: None,
            name: None,
            support_url: None,
            everywhere: None,
            boxes: Vec::new(),
        }
    }
}

/// Inner mutex-protected state for fleet and health jobs.
#[derive(Debug)]
pub struct FleetInner {
    pub notification_prefs: Preferences,
    pub collection_has_run: bool,
    pub collected_since_start: bool,
    pub process_started_at: String,
    pub last_collection_started: Instant,
    pub last_collection_finished: Instant,
    pub collector_alerts: Vec<LiveBellEntry>,
    pub node_readers: BTreeMap<String, String>,
    pub login_clears: BTreeMap<String, u64>,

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

impl Default for FleetInner {
    fn default() -> Self {
        Self {
            notification_prefs: Preferences::default(),
            collection_has_run: false,
            collected_since_start: false,
            process_started_at: Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            last_collection_started: Instant::now(),
            last_collection_finished: Instant::now(),
            collector_alerts: Vec::new(),
            node_readers: BTreeMap::new(),
            login_clears: BTreeMap::new(),
            worker_online_streak: BTreeMap::new(),
            worker_last_offline_push: BTreeMap::new(),
            moved_worker_ids: BTreeMap::new(),
            blind_workers_logged: None,
            container_first_seen_down: BTreeMap::new(),
            deployment_first_missing: BTreeMap::new(),
            missing_bell: BTreeMap::new(),
            proxied_first_seen: BTreeMap::new(),
            docker_first_seen: BTreeMap::new(),
            proxy_start_needs_approval: BTreeSet::new(),
            account_disabled: BTreeMap::new(),
            account_disabled_clear_failed: BTreeSet::new(),
            collector_says_disabled: BTreeMap::new(),
            disabled_by_logs: BTreeMap::new(),
            restored_account_disabled: BTreeSet::new(),
            collected_ok_last_run: BTreeSet::new(),
            balance_reads: BTreeMap::new(),
            account_disabled_pushes: BTreeSet::new(),
            account_disabled_push_sent: BTreeMap::new(),
            windowed_hints: BTreeMap::new(),
            signal_hints: BTreeMap::new(),
            probe_hints: BTreeMap::new(),
            probe_state: BTreeMap::new(),
            auto_restarted_at: BTreeMap::new(),
            owner_stopped_at: BTreeMap::new(),
        }
    }
}

/// Thread-safe handle to shared fleet/health state across `ServerJobs` and HTTP routes.
#[derive(Clone, Default)]
pub struct FleetHealthState {
    pub inner: Arc<Mutex<FleetInner>>,
    /// Serializes login-clear transactions with collection config reads (mirrors `_login_clear_lock`).
    pub login_clear_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes `_account_disabled_check` + `_container_down_check` (mirrors `_account_disabled_lock`).
    pub account_disabled_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes startup and scheduled `_check_windowed_signals` (mirrors `_windowed_lock`).
    pub windowed_lock: Arc<tokio::sync::Mutex<()>>,
    /// Monotonic collection run counter used to discard late writes from timed-out runs.
    current_collection_run: Arc<AtomicU64>,
    /// Number of configured collectors in the active or most recent collection run.
    last_collection_configured: Arc<AtomicUsize>,
    /// Set once shutdown begins so cancelled runs are not counted as timeouts.
    shutting_down: Arc<AtomicBool>,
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

    pub fn begin_collection_run(&self) -> u64 {
        if let Ok(mut g) = self.inner.lock() {
            g.last_collection_started = Instant::now();
        }
        self.current_collection_run
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1)
    }

    pub fn current_collection_elapsed_secs(&self) -> f64 {
        self.inner
            .lock()
            .map(|g| g.last_collection_started.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn is_current_collection_run(&self, run_id: u64) -> bool {
        self.current_collection_run.load(Ordering::SeqCst) == run_id
    }

    pub fn set_last_collection_configured(&self, configured: usize) {
        self.last_collection_configured
            .store(configured, Ordering::SeqCst);
    }

    pub fn last_collection_configured(&self) -> usize {
        self.last_collection_configured.load(Ordering::SeqCst)
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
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

    /// When the owner last stopped this copy, while no later report has come in.
    pub fn owner_stopped_at(&self, slug: &str, worker_id: i64, instance: i64) -> Option<f64> {
        let g = self.inner.lock().ok()?;
        g.owner_stopped_at
            .get(&(slug.to_owned(), worker_id, instance))
            .copied()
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

    /// Increment the login-clear generation for `slug` (called under `login_clear_lock`
    /// before deleting config keys, mirroring `app/main.py:15478`).
    pub fn bump_login_clear(&self, slug: &str) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.login_clears.entry(slug.to_owned()).or_insert(0);
        *entry += 1;
        *entry
    }

    /// Snapshot the current login-clear generations for all slugs.
    pub fn login_clear_generation(&self) -> BTreeMap<String, u64> {
        self.inner
            .lock()
            .map(|g| g.login_clears.clone())
            .unwrap_or_default()
    }

    /// True if `slug`'s login was cleared after `generation` was captured.
    pub fn login_cleared_since(&self, generation: &BTreeMap<String, u64>, slug: &str) -> bool {
        let current = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.login_clears.get(slug).copied())
            .unwrap_or(0);
        let before = generation.get(slug).copied().unwrap_or(0);
        current != before
    }

    /// Remove `collector` and `notice` entries for `slug` from the live bell
    /// (`app/main.py:15507-15509`).
    pub fn prune_cleared_bell_alerts(&self, slug: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.collector_alerts.retain(|a| {
                !(a.platform == slug && matches!(a.kind.as_str(), "collector" | "notice"))
            });
        }
    }

    /// Record a collection-level bell alert while keeping per-platform entries
    /// (`app/main.py:2550-2560`).
    pub fn set_collection_bell_alert(&self, message: impl Into<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.collector_alerts.retain(|a| a.platform != "collection");
            g.collector_alerts
                .push(LiveBellEntry::simple("collector", "collection", message));
        }
    }

    /// Snapshot the live in-process bell list (`collector`, `notice`, and `collection` entries).
    pub fn collector_alerts_snapshot(&self) -> Vec<LiveBellEntry> {
        self.inner
            .lock()
            .map(|g| g.collector_alerts.clone())
            .unwrap_or_default()
    }

    /// Snapshot live missing-deployment scope metadata (`slug -> MissingBellEntry`).
    pub fn missing_bell_snapshot(&self) -> BTreeMap<String, MissingBellEntry> {
        self.inner
            .lock()
            .map(|g| g.missing_bell.clone())
            .unwrap_or_default()
    }

    /// Replace the live `collector`/`notice` bell list, suppressing `collector` entries
    /// for services whose account is currently disabled (`app/main.py:1045-1070`).
    pub fn set_collector_alerts_with_disabled(
        &self,
        alerts: Vec<LiveBellEntry>,
        _catalog: &Catalog,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let disabled = g.account_disabled.clone();
        g.collector_alerts = alerts
            .into_iter()
            .filter(|a| {
                matches!(a.kind.as_str(), "collector" | "notice" | "flatline" | "")
                    && !(disabled.contains_key(&a.platform)
                        && matches!(a.kind.as_str(), "collector" | ""))
            })
            .collect();
    }

    /// Atomically filter out collector/notice entries for logins cleared since `read_gen`
    /// and update the live bell list under the same mutex as `bump_login_clear`.
    pub fn set_collector_alerts_unless_cleared(
        &self,
        read_gen: &BTreeMap<String, u64>,
        alerts: Vec<LiveBellEntry>,
        _catalog: &Catalog,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let disabled = g.account_disabled.clone();
        g.collector_alerts = alerts
            .into_iter()
            .filter(|a| {
                if !matches!(a.kind.as_str(), "collector" | "notice" | "flatline" | "") {
                    return false;
                }
                if matches!(a.kind.as_str(), "collector" | "notice" | "") {
                    let prev = read_gen.get(&a.platform).copied().unwrap_or(0);
                    let cur = g.login_clears.get(&a.platform).copied().unwrap_or(0);
                    if cur != prev {
                        return false;
                    }
                }
                !(disabled.contains_key(&a.platform) && matches!(a.kind.as_str(), "collector" | ""))
            })
            .collect();
    }

    /// Mark that a collection run has finished (success or failure) (`app/main.py:3020-3026`).
    pub fn mark_collection_finished(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.collection_has_run = true;
            g.last_collection_finished = Instant::now();
        }
    }

    /// Seconds since the last collection run finished.
    pub fn last_collection_age_secs(&self) -> u64 {
        self.inner
            .lock()
            .map(|g| g.last_collection_finished.elapsed().as_secs())
            .unwrap_or(0)
    }

    /// Whether at least one collection run has finished (or been restored from DB).
    pub fn collection_has_run(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.collection_has_run)
            .unwrap_or(false)
    }
}
