//! Job 1: `collect` — full port of CashPilot 3.x `_run_collection`
//! (`app/main.py:2589-3030`) and its helpers:
//! - Mutual exclusion (`collection_lock`) and lock-skip escalation (`>= 2` skips).
//! - Overall run deadline (`collection_timeout_seconds`) and bounded concurrency (8).
//! - Login-clear coordination (`login_clear_lock` + generation counter) so cleared
//!   logins drop in-flight results and alerts.
//! - Account-scoped previous balances, `collector_account` / `payout_account` guards,
//!   and `keep_unverified_alerts` when an account changes mid-run.
//! - Worker per-node earnings reads (`GET /api/node-earnings`, 20 s timeout) with
//!   `worker_id` + `account_id` UUIDv4 validation, `node_identities` recording,
//!   `known_nodes`, `node_readers`, and `workers_settling`.
//! - Probable payout detection (`_detect_payout`), transient recovery withdrawal,
//!   and persistent pending payout bell entries (`_pending_payout_alerts`).
//! - Collector errors, unlinked-device notices (masked text + owner-only live bell
//!   devices/steps), warning notices (push on 2nd consecutive run, clear on recovery),
//!   and flatline detection (`_flatline_check`) translated in `_background_locale`.
//! - Strict credential redaction (`DeviceMasks::redact`) before logging, storing,
//!   showing in the bell, or pushing.
//! - Account-disabled classification, suppression of duplicate collector pushes,
//!   `_balance_read_at:{slug}` persistence, and `account_disabled_check` coordination.
//! - Mining pool hashrate tracking (`NetworkStatsState`) cleared on error or absence.
//! - Prometheus collection metrics (`cashpilot-metrics-api::live`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cashpilot_catalog::{Catalog, Overlay};
use cashpilot_collectors_live::{
    COLLECTOR_SLUGS, Context, ErrorKind, Output, State, account_setting, collect_one,
    has_credentials,
};
use cashpilot_metrics_api::live as metrics;
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::mask_device_id;
use cashpilot_payout_store::server as payout_store;
use cashpilot_payouts::{Cashout, Rates, balance_change, detect as detect_payout};
use cashpilot_pricing::is_points;
use cashpilot_reading_health::{QuietVerdict, query_flatline_readings, quiet_verdict};
use cashpilot_scheduler::Outcome;
use cashpilot_scheduler_runtime::Gather;
use cashpilot_store_server::{DeploymentRow, NewEarning, PayoutAccount, WorkerFullRow};
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use regex::Regex;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::LazyLock;
use tokio::sync::Semaphore;

use crate::ServerJobs;
use crate::fleet_state::{LiveBellEntry, RefusingCopy, UnlinkedDeviceInfo};
use crate::jobs::health_check::{self, WorkerStatus, collect_worker_statuses};
use crate::jobs::retry_device_links::{DEVICE_LINK_GIVE_UP_SECS, device_still_deployed};
use crate::jobs::stale_workers::is_android_info;
use crate::notify::{background_locale, device_masks, spawn_push_alert, translate};

/// Maximum number of collectors running concurrently (`app/main.py:169`).
pub const COLLECTION_CONCURRENCY: usize = 8;
/// Consecutive lock skips before raising a collection-level bell alert (`app/main.py:168`).
pub const COLLECTION_LOCK_SKIP_ERROR_THRESHOLD: u32 = 2;
/// Cooldown for flatline alerts: 10 years, cleared on recovery (`app/main.py:2040`).
pub const FLATLINE_COOLDOWN_HOURS: u32 = 24 * 365 * 10;
/// Timeout for worker `GET /api/node-earnings` (`app/main.py:14180`).
pub const NODE_EARNINGS_TIMEOUT: Duration = Duration::from_secs(20);
/// Default overall collection deadline cap in seconds (`app/main.py:3771`).
pub const DEFAULT_COLLECTION_TIMEOUT_CAP_SECS: f64 = 600.0;
/// Stale collection factor used by `/api/health` and `/api/collector-alerts` (`app/main.py:14373`).
pub const COLLECTION_STALE_FACTOR: f64 = 2.5;
/// Maximum error length rendered in `/api/collector-alerts` (`app/main.py:11705`).
pub const MAX_ALERT_ERROR_LEN: usize = 200;
/// Balance-read timestamp config key prefix (`app/main.py:836`).
const BALANCE_READ_KEY: &str = "_balance_read_at:";
/// Withdrawal recovery window in hours (`app/database.py:withdraw_recovered_payout`).
const RECOVERED_PAYOUT_WINDOW_HOURS: u32 = 24;

static UUID4_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
        .expect("valid uuid4 regex")
});

/// Overall deadline for one collection run, always strictly below the interval
/// (`app/main.py:3764-3771`).
pub fn collection_timeout_seconds(
    interval_minutes: u32,
    explicit_timeout_secs: Option<f64>,
) -> f64 {
    let interval_sec = (f64::from(interval_minutes) * 60.0).max(1.0);
    if let Some(t) = explicit_timeout_secs
        && t.is_finite()
        && t > 0.0
    {
        return t.min(interval_sec * 0.9);
    }
    DEFAULT_COLLECTION_TIMEOUT_CAP_SECS.min(interval_sec * 0.8)
}

/// Port of `app/credential_test.py:classify` (`ACCOUNT_DISABLED` check used by
/// `app/main.py:2746`).
pub fn is_account_disabled_error(safe_error: &str) -> bool {
    safe_error.to_ascii_lowercase().contains("account disabled")
}

/// Port of `app/main.py:_collector_failed_title` (`:2534-2548`).
pub fn collector_failed_title(locale: &str, platform: &str, category: Option<&str>) -> String {
    let key = match category {
        Some("auth") => "alert.title.collector_auth",
        Some("transient") => "alert.title.collector_transient",
        Some("shape") => "alert.title.collector_shape",
        _ => "alert.title.collector",
    };
    translate(locale, key, &[("name", json!(platform))])
}

fn service_name(catalog: &Catalog, slug: &str) -> String {
    catalog
        .get(slug)
        .and_then(|s| s.data().get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_owned()
}

fn declares_account_disabled(catalog: &Catalog, slug: &str) -> bool {
    catalog
        .get(slug)
        .and_then(|s| s.data().get("docker"))
        .and_then(|d| d.get("health_signals"))
        .and_then(Value::as_array)
        .is_some_and(|signals| {
            signals
                .iter()
                .any(|sig| sig.get("state").and_then(Value::as_str) == Some("account_disabled"))
        })
}

fn declares_node_read(catalog: &Catalog, slug: &str) -> bool {
    catalog
        .get(slug)
        .and_then(|s| s.data().get("collector"))
        .and_then(|c| c.get("node_read"))
        .is_some_and(Value::is_object)
}

fn device_link_id_env(catalog: &Catalog, slug: &str) -> Option<String> {
    catalog
        .get(slug)
        .and_then(|s| s.data().get("device_link"))
        .and_then(|d| d.get("id_env"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Percent-encode a device ID the same way Python's `urllib.parse.quote(value, safe="")` does.
fn quote_url_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(*byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Port of `app/catalog.py:device_link_step` (`:1476-1493`).
pub fn device_link_url(catalog: &Catalog, slug: &str, device_id: &str) -> String {
    let Some(link) = catalog
        .get(slug)
        .and_then(|s| s.data().get("device_link"))
        .and_then(Value::as_object)
    else {
        return String::new();
    };
    let raw_url = link.get("url").and_then(Value::as_str).unwrap_or("");
    let id_env = link.get("id_env").and_then(Value::as_str).unwrap_or("");
    static VAR_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\{(\w+)\}").expect("valid var regex"));
    VAR_RE
        .replace_all(raw_url, |caps: &regex::Captures<'_>| {
            let var = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if !id_env.is_empty() && var == id_env {
                quote_url_component(device_id.trim())
            } else {
                String::new()
            }
        })
        .into_owned()
}

/// Localized `device_link.steps` via the bundled catalog overlay (`app/main.py:2846-2851`).
pub fn device_link_steps(catalog: &Catalog, slug: &str, locale: &str) -> String {
    let Some(svc) = catalog.get(slug) else {
        return String::new();
    };
    let overlay = Overlay::from_bytes(
        locale,
        cashpilot_bundled_assets::catalog_overlay_yml(locale),
    );
    let data = overlay.localized(svc);
    data.get("device_link")
        .and_then(|d| d.get("steps"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn unlinked_devices(
    catalog: &Catalog,
    slug: &str,
    raw_unlinked: Option<&[String]>,
    retrying: &BTreeSet<String>,
) -> Vec<UnlinkedDeviceInfo> {
    let mut ids: BTreeSet<String> = raw_unlinked
        .unwrap_or_default()
        .iter()
        .filter(|id| !retrying.contains(*id))
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(ids.len());
    while let Some(id) = ids.pop_first() {
        let masked = mask_device_id(&id);
        let url = device_link_url(catalog, slug, &id);
        out.push(UnlinkedDeviceInfo { id, masked, url });
    }
    out
}

fn unlinked_devices_warning(
    catalog: &Catalog,
    locale: &str,
    slug: &str,
    devices: &[UnlinkedDeviceInfo],
) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    let name = service_name(catalog, slug);
    let masked = devices
        .iter()
        .map(|d| d.masked.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let body = translate(
        locale,
        "alert.device.unlinked",
        &[
            ("n", json!(devices.len())),
            ("name", json!(name)),
            ("masked", json!(masked)),
        ],
    );
    let tail = translate(locale, "alert.device.in_bell", &[]);
    Some(format!("{body} {tail}"))
}

fn catalog_cashout(
    catalog: &Catalog,
    slug: &str,
) -> Option<(Option<f64>, Option<f64>, String, bool)> {
    let cashout = catalog
        .get(slug)
        .and_then(|s| s.data().get("cashout"))
        .and_then(Value::as_object)?;
    let min_amount = cashout.get("min_amount").and_then(Value::as_f64);
    let min_after_first = cashout.get("min_after_first").and_then(Value::as_f64);
    let currency = cashout
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let min_exclusive = cashout
        .get("min_exclusive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some((min_amount, min_after_first, currency, min_exclusive))
}

fn quiet_days_by_platform(catalog: &Catalog) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for svc in catalog.services() {
        if let Some(days) = svc
            .data()
            .get("collector")
            .and_then(|c| c.get("quiet_days"))
            .and_then(Value::as_u64)
            .filter(|&d| d > 0)
        {
            out.insert(svc.slug().to_owned(), days as u32);
        }
    }
    out
}

/// Port of `app/main.py:_retrying_device_ids` (`:2426-2443`).
fn retrying_device_ids(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
) -> BTreeMap<String, BTreeSet<String>> {
    let Ok(rows) = jobs.store.list_pending_device_links() else {
        return BTreeMap::new();
    };
    let window_start = (now - ChronoDuration::seconds(DEVICE_LINK_GIVE_UP_SECS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows {
        if !row.gave_up && row.first_at.as_str() > window_start.as_str() {
            out.entry(row.slug).or_default().insert(row.device_id);
        }
    }
    out
}

/// Port of `app/main.py:_gave_up_device_ids` (`:2463-2479`).
fn gave_up_device_ids(jobs: &ServerJobs, slug: &str, now: DateTime<Utc>) -> BTreeSet<String> {
    let masks = device_masks(&jobs.catalog, None);
    let rows = match jobs.store.list_pending_device_links() {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!(
                "Could not read the {slug} devices the app gave up adding: {}",
                masks.redact(&err.to_string())
            );
            return BTreeSet::new();
        }
    };
    let window_start = (now - ChronoDuration::seconds(DEVICE_LINK_GIVE_UP_SECS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut out = BTreeSet::new();
    for row in rows {
        let expired = row.gave_up || row.first_at.as_str() <= window_start.as_str();
        if row.slug == slug && expired {
            match device_still_deployed(jobs, slug, &row.device_id) {
                Ok(true) => {
                    out.insert(row.device_id);
                }
                Ok(false) => {}
                Err(err) => {
                    eprintln!(
                        "Could not check whether gave-up {slug} device is still deployed: {}",
                        masks.redact(&err.to_string())
                    );
                }
            }
        }
    }
    out
}

fn record_node_identities_sync(
    jobs: &ServerJobs,
    slug: &str,
    worker_id: i64,
    nodes: &[(String, i64)],
) {
    for (value, copy) in nodes {
        if let Err(err) = jobs
            .store
            .record_node_identity(slug, worker_id, value, *copy)
        {
            eprintln!(
                "Could not record {slug} node identity for worker {worker_id} copy {copy}: {err}"
            );
        }
    }
}

/// Port of `app/main.py:_read_node_figures` (`:14160-14220`) and `_attach_node_readings` (`:14253-14278`).
async fn build_node_context(jobs: &ServerJobs, slug: &str, ctx: &mut Context) {
    if !declares_node_read(&jobs.catalog, slug) {
        return;
    }
    let workers_res = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || store.list_workers_full())
            .await
            .ok()
            .and_then(Result::ok)
    };
    let workers = match workers_res {
        Some(w) => w,
        None => {
            ctx.node_readings = Some(Vec::new());
            ctx.workers_settling = true;
            return;
        }
    };

    // Find online non-Android workers running `slug`.
    let mut targets: BTreeMap<i64, String> = BTreeMap::new();
    for w in &workers {
        if w.status != "online" {
            continue;
        }
        let info = cashpilot_store_server::parse_json_object_lossy(&w.system_info_json);
        if is_android_info(&info) {
            continue;
        }
        let containers: Vec<Value> = serde_json::from_str(&w.containers_json).unwrap_or_default();
        let runs_slug = containers.iter().any(|c| {
            c.get("slug").and_then(Value::as_str) == Some(slug)
                && c.get("status").and_then(Value::as_str) == Some("running")
        });
        if runs_slug {
            let name = if w.name.is_empty() {
                w.id.to_string()
            } else {
                w.name.clone()
            };
            targets.insert(w.id, name);
        }
    }

    let caller = jobs.worker_caller.get().cloned();
    let mut unreached: Vec<String> = Vec::new();
    let mut readings: Vec<Value> = Vec::new();

    if let Some(caller) = caller {
        let mut handles = AbortOnDrop(Vec::with_capacity(targets.len()));
        for (wid, wname) in targets {
            let caller = caller.clone();
            handles.0.push(tokio::spawn(async move {
                let res = caller
                    .get_json(
                        wid,
                        "/api/node-earnings".to_owned(),
                        Vec::new(),
                        NODE_EARNINGS_TIMEOUT,
                    )
                    .await;
                (wid, wname, res)
            }));
        }
        for i in 0..handles.0.len() {
            let Ok((wid, wname, res)) = (&mut handles.0[i]).await else {
                continue;
            };
            let Ok(payload) = res else {
                unreached.push(wname);
                continue;
            };
            let Some(rows) = payload.get("nodes").and_then(Value::as_array) else {
                continue;
            };
            let mut identities_to_record: Vec<(String, i64)> = Vec::new();
            for row in rows {
                let Some(obj) = row.as_object() else {
                    continue;
                };
                if obj.get("slug").and_then(Value::as_str) != Some(slug) {
                    continue;
                }
                if obj
                    .get("error")
                    .is_some_and(|e| !e.is_null() && e != &Value::Bool(false) && e != &json!(""))
                {
                    continue;
                }
                let node_id = obj
                    .get("node")
                    .and_then(|v| match v {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if !node_id.is_empty() {
                    if let Ok(mut g) = jobs.fleet.inner.lock() {
                        g.node_readers.insert(node_id.to_lowercase(), wname.clone());
                    }
                    let instance = obj.get("instance").and_then(Value::as_i64).unwrap_or(1);
                    identities_to_record.push((node_id.clone(), instance));
                }

                let json_f64 = |v: &Value| -> Option<f64> {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                };
                let balance = obj.get("balance").and_then(json_f64);
                let lifetime = obj.get("lifetime").and_then(json_f64);
                let (Some(balance), Some(lifetime)) = (balance, lifetime) else {
                    continue;
                };
                if !balance.is_finite()
                    || !lifetime.is_finite()
                    || balance < 0.0
                    || balance > lifetime
                {
                    continue;
                }
                if node_id.is_empty() {
                    continue;
                }
                let mut reading = json!({
                    "node": node_id,
                    "balance": balance,
                    "lifetime": lifetime,
                });
                if let Some(acc_val) = obj.get("account_id") {
                    let Some(acc_str) = acc_val.as_str() else {
                        continue;
                    };
                    if !UUID4_RE.is_match(acc_str) {
                        continue;
                    }
                    reading["account_id"] = json!(acc_str);
                    reading["worker_id"] = json!(wid);
                }
                if let (Some(net), Some(fees)) = (
                    obj.get("settled_net").and_then(json_f64),
                    obj.get("settled_fees").and_then(json_f64),
                ) && net.is_finite()
                    && fees.is_finite()
                    && net >= 0.0
                    && fees >= 0.0
                {
                    reading["settled_net"] = json!(net);
                    reading["settled_fees"] = json!(fees);
                }
                readings.push(reading);
            }
            if !identities_to_record.is_empty() {
                let jobs_c = jobs.clone();
                let slug_c = slug.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    record_node_identities_sync(&jobs_c, &slug_c, wid, &identities_to_record);
                })
                .await;
            }
        }
    } else if !targets.is_empty() {
        for (_, wname) in targets {
            unreached.push(wname);
        }
    }

    ctx.node_readings = Some(readings);
    ctx.unreached_workers = unreached;
    ctx.node_readers = jobs
        .fleet
        .inner
        .lock()
        .map(|g| g.node_readers.clone())
        .unwrap_or_default();

    let known_res = {
        let store = jobs.store.clone();
        let slug_c = slug.to_owned();
        tokio::task::spawn_blocking(move || -> rusqlite::Result<BTreeSet<String>> {
            store.with_connection(|conn| {
                let mut stmt =
                    conn.prepare("SELECT node FROM node_earnings WHERE platform = ?1")?;
                let rows = stmt.query_map([&slug_c], |r| r.get::<_, String>(0))?;
                let mut set = BTreeSet::new();
                for row in rows {
                    set.insert(row?.to_lowercase());
                }
                Ok(set)
            })
        })
        .await
        .ok()
        .and_then(Result::ok)
    };

    match known_res {
        Some(known) => {
            ctx.known_nodes = known;
            let (collected_since_start, started_at) = jobs
                .fleet
                .inner
                .lock()
                .map(|g| (g.collected_since_start, g.process_started_at.clone()))
                .unwrap_or((false, String::new()));
            ctx.workers_settling = !collected_since_start
                && workers.iter().any(|w| {
                    w.status == "online"
                        && w.last_heartbeat.as_deref().unwrap_or("") < started_at.as_str()
                });
        }
        None => {
            ctx.workers_settling = true;
        }
    }
}

fn record_collection_attempt_sync(jobs: &ServerJobs, succeeded: bool) -> Result<(), String> {
    let masks = device_masks(&jobs.catalog, None);
    jobs.store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.record_collection_attempt(succeeded)
        })
        .map_err(|e| format!("{e:?}"))
}

fn record_alert_sync(
    jobs: &ServerJobs,
    kind: &str,
    subject: &str,
    message: &str,
    category: Option<&str>,
    cooldown_hours: Option<u32>,
    now: DateTime<Utc>,
) -> Result<Option<i64>, String> {
    let masks = device_masks(&jobs.catalog, None);
    jobs.store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &masks)?;
            let mut alert = StoreAlert::new(kind, subject, message);
            alert.category = category;
            if let Some(hours) = cooldown_hours {
                alert.cooldown_hours = hours;
            }
            ns.record_alert(&alert, now)
        })
        .map_err(|e| masks.redact(&e.to_string()))
}

fn clear_alerts_sync(jobs: &ServerJobs, kind: &str, subject: &str) -> Result<(), String> {
    let masks = device_masks(&jobs.catalog, None);
    jobs.store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some(kind), Some(subject))
        })
        .map(|_| ())
        .map_err(|e| masks.redact(&e.to_string()))
}

fn kept_unless_cleared_sync(
    jobs: &ServerJobs,
    kind: &str,
    platform: &str,
    read_generation: &BTreeMap<String, u64>,
) -> Result<bool, String> {
    if !jobs.fleet.login_cleared_since(read_generation, platform) {
        return Ok(true);
    }
    clear_alerts_sync(jobs, kind, platform)?;
    Ok(false)
}

/// Port of `app/main.py:_flatline_message` + `_flatline_check` (`:2022-2117`).
fn flatline_check_sync(
    jobs: &ServerJobs,
    collected_ok: &BTreeSet<String>,
    deployments: &[DeploymentRow],
    statuses: &[WorkerStatus],
    unlinked_ok: &BTreeSet<String>,
    locale: &str,
    now: DateTime<Utc>,
) -> Vec<LiveBellEntry> {
    let mut bell = Vec::new();
    if let Err(err) = flatline_check_inner(
        jobs,
        collected_ok,
        deployments,
        statuses,
        unlinked_ok,
        locale,
        now,
        &mut bell,
    ) {
        let masks = device_masks(&jobs.catalog, None);
        eprintln!("Flatline check failed: {}", masks.redact(&err));
        bell.push(LiveBellEntry::simple(
            "flatline",
            "flatline check",
            "The flatline check itself failed — earning anomalies are NOT being watched. See server logs.",
        ));
    }
    bell
}

#[allow(clippy::too_many_arguments)]
fn flatline_check_inner(
    jobs: &ServerJobs,
    collected_ok: &BTreeSet<String>,
    deployments: &[DeploymentRow],
    statuses: &[WorkerStatus],
    unlinked_ok: &BTreeSet<String>,
    locale: &str,
    now: DateTime<Utc>,
    bell: &mut Vec<LiveBellEntry>,
) -> Result<(), String> {
    let today = now.date_naive();
    let quiet_days = quiet_days_by_platform(&jobs.catalog);
    let first_deployed: BTreeMap<String, NaiveDate> = deployments
        .iter()
        .filter_map(|d| {
            let prefix = d.deployed_at.get(..10)?;
            let day = NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok()?;
            Some((d.slug.clone(), day))
        })
        .collect();

    let flat_services = jobs
        .store
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, QuietVerdict)>> {
            let by_platform = query_flatline_readings(conn, today)?;
            let mut out = Vec::new();
            for (platform, readings) in by_platform {
                let quiet = quiet_days.get(&platform).copied();
                let deployed_on = first_deployed.get(&platform).copied();
                if let Some(verdict) = quiet_verdict(&readings, today, quiet, deployed_on) {
                    out.push((platform, verdict));
                }
            }
            Ok(out)
        })
        .map_err(|e| e.to_string())?;

    let flat_now: BTreeSet<String> = flat_services.iter().map(|(p, _)| p.clone()).collect();
    let masks = device_masks(&jobs.catalog, None);
    let stored_subjects = jobs
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.alert_subjects("flatline")
        })
        .map_err(|e| e.to_string())?;
    for recovered in stored_subjects.difference(&flat_now) {
        clear_alerts_sync(jobs, "flatline", recovered)?;
    }

    let has_container: BTreeSet<&str> = deployments
        .iter()
        .filter(|d| d.status != "external")
        .map(|d| d.slug.as_str())
        .collect();
    let running: BTreeSet<&str> = statuses
        .iter()
        .filter(|s| s.status == "running")
        .map(|s| s.slug.as_str())
        .collect();

    for (platform, verdict) in flat_services {
        if !collected_ok.contains(&platform) {
            continue;
        }
        if unlinked_ok.contains(&platform) {
            continue;
        }
        if has_container.contains(platform.as_str()) && !running.contains(platform.as_str()) {
            continue;
        }
        let name = service_name(&jobs.catalog, &platform);
        let span = if verdict.days_flat > 0 {
            format!(
                " {}",
                translate(
                    locale,
                    "alert.flatline.span",
                    &[("days", json!(verdict.days_flat))]
                )
            )
        } else {
            String::new()
        };
        let message = if verdict.last_increase.is_none() {
            translate(
                locale,
                "alert.flatline.never_since",
                &[
                    ("name", json!(name)),
                    ("since", json!(verdict.since.to_string())),
                    ("span", json!(span)),
                ],
            )
        } else {
            let rhythm = match verdict.usual_gap_days {
                Some(gap) => translate(locale, "alert.flatline.rhythm", &[("gap", json!(gap))]),
                None => translate(locale, "alert.flatline.rhythm_rare", &[]),
            };
            let last = verdict
                .last_increase
                .map(|d| d.to_string())
                .unwrap_or_default();
            translate(
                locale,
                "alert.flatline.quiet",
                &[
                    ("name", json!(name)),
                    ("last", json!(last)),
                    ("span", json!(span)),
                    ("rhythm", json!(rhythm)),
                ],
            )
        };

        bell.push(LiveBellEntry::simple("flatline", &platform, &message));
        if let Some(alert_id) = record_alert_sync(
            jobs,
            "flatline",
            &platform,
            &message,
            None,
            Some(FLATLINE_COOLDOWN_HOURS),
            now,
        )? {
            let title = translate(locale, "alert.title.flatline", &[("name", json!(name))]);
            spawn_push_alert(
                jobs, "flatline", &platform, &title, &message, alert_id, None, now,
            );
        }
    }
    Ok(())
}

struct AbortOnDrop<T>(Vec<tokio::task::JoinHandle<T>>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

struct AbortNamedOnDrop<T>(Vec<(String, tokio::task::JoinHandle<T>)>);

impl<T> Drop for AbortNamedOnDrop<T> {
    fn drop(&mut self) {
        for (_, h) in &self.0 {
            h.abort();
        }
    }
}

struct CollectedItem {
    slug: String,
    output: Output,
    observed_at: DateTime<Utc>,
    observed_on: String,
}

async fn collect_handles(
    mut handles: AbortNamedOnDrop<CollectedItem>,
) -> Option<Vec<CollectedItem>> {
    let mut collected = Vec::with_capacity(handles.0.len());
    for i in 0..handles.0.len() {
        let slug = handles.0[i].0.clone();
        match (&mut handles.0[i].1).await {
            Ok(item) => collected.push(item),
            Err(join_err) if join_err.is_panic() => {
                eprintln!("Collector {slug} panicked");
                let observed_at = Utc::now();
                let observed_on = observed_at.format("%Y-%m-%d").to_string();
                collected.push(CollectedItem {
                    slug,
                    output: Output::unclassified("collector panicked"),
                    observed_at,
                    observed_on,
                });
            }
            Err(_) => return None,
        }
    }
    Some(collected)
}

enum CollectInnerResult {
    Completed {
        configured: usize,
        platforms_ok: usize,
        success: bool,
    },
    Superseded,
}

/// Run the full CashPilot 3.x earnings collection job (`app/main.py:_run_collection`).
/// Mutual exclusion, lock skips, and the overall run deadline are enforced by
/// `cashpilot-scheduler-runtime` when invoked through `Jobs::collect`.
pub async fn run_collect(jobs: &ServerJobs, gather: Option<Gather>) -> Outcome {
    let run_id = jobs.fleet.begin_collection_run();
    jobs.fleet.set_last_collection_configured(0);

    // When invoked directly outside the scheduler runtime (tests), persist the
    // initial attempt stamp here. Under the scheduler, `Stamps::save(Attempt)` does it.
    let direct_call = gather.is_none();
    if direct_call {
        let jobs_c = jobs.clone();
        let started =
            tokio::task::spawn_blocking(move || record_collection_attempt_sync(&jobs_c, false))
                .await
                .ok()
                .and_then(Result::ok);
        if started.is_none() {
            jobs.fleet
                .set_collection_bell_alert("Collection could not start — see server logs");
            return Outcome::Failed;
        }
    }

    let start_instant = Instant::now();
    let run_result = run_collect_inner(jobs, gather, run_id).await;

    let (outcome, success, platforms_ok, configured) = match run_result {
        Ok(CollectInnerResult::Completed {
            configured,
            platforms_ok,
            success,
        }) => (
            Outcome::Collection {
                configured,
                platforms_ok,
            },
            success,
            platforms_ok,
            configured,
        ),
        Ok(CollectInnerResult::Superseded) => return Outcome::Cancelled,
        Err((configured, cause)) => {
            let masks = device_masks(&jobs.catalog, None);
            eprintln!("Collection run failed: {}", masks.redact(&cause));
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::Collect);
            jobs.fleet
                .set_collection_bell_alert("Collection run failed — see server logs");
            (Outcome::Failed, false, 0, configured)
        }
    };

    if !jobs.fleet.is_current_collection_run(run_id) {
        return Outcome::Cancelled;
    }

    let end_ts = Utc::now().timestamp() as f64;
    let duration = start_instant.elapsed().as_secs_f64();
    metrics::observe("collection_duration_seconds", &[], duration, end_ts);
    metrics::inc(
        "collection_runs_total",
        &[if success { "success" } else { "error" }],
        1.0,
        end_ts,
    );
    if success {
        metrics::set("collection_last_success_timestamp", end_ts);
    }
    metrics::set("collection_platforms_scraped", platforms_ok as f64);
    metrics::set("collection_collectors_configured", configured as f64);
    jobs.fleet.mark_collection_finished();
    let jobs_c = jobs.clone();
    let _ = tokio::task::spawn_blocking(move || log_unpriced_readings(&jobs_c)).await;

    if direct_call && success {
        let jobs_c = jobs.clone();
        let _ = tokio::task::spawn_blocking(move || record_collection_attempt_sync(&jobs_c, true))
            .await;
    }

    outcome
}

/// Say which services have readings of the last 30 days without a USD rate, because the totals
/// leave them out. Logged when the set of services changes, not at every collection
/// (`app/database.py:_report_unpriced`). Points are not money, so they are not a gap.
fn log_unpriced_readings(jobs: &ServerJobs) {
    let unpriced = jobs.store.with_connection(|db| {
        // As in the earnings report, every source and account counts on its own. Only accounts
        // that the user linked share one reading a day, and there the server's comes first.
        let mut rows = db.prepare(
            "WITH intervals AS (
               SELECT *, LEAD(effective) OVER (PARTITION BY stream ORDER BY effective) AS until
               FROM account_rules
             ), ranked AS (
               SELECT e.platform, e.currency, e.fx_rate_usd, ROW_NUMBER() OVER (
                 PARTITION BY e.platform, COALESCE(r.canonical, a.id), e.date
                 ORDER BY (e.source='server') DESC, (e.earned IS NOT NULL) DESC,
                          e.source, e.account_id) AS rn
               FROM earnings e JOIN source_accounts a USING(platform, source, account_id)
               LEFT JOIN intervals r ON r.stream = a.id AND r.effective <= e.date
                 AND (r.until IS NULL OR r.until > e.date)
               WHERE e.date >= date('now', '-30 days')
             )
             SELECT DISTINCT platform, currency FROM ranked
             WHERE rn = 1 AND UPPER(currency) != 'USD' AND COALESCE(fx_rate_usd, 0) <= 0",
        )?;
        rows.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
    });
    let Ok(unpriced) = unpriced else {
        return;
    };
    let now: BTreeSet<String> = unpriced
        .into_iter()
        .filter(|(_, currency)| !is_points(currency))
        .map(|(platform, _)| platform)
        .collect();
    let mut before = jobs
        .logged_unpriced
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *before == now {
        return;
    }
    if now.is_empty() {
        eprintln!("Every earnings reading of the last 30 days has a USD rate again.");
    } else {
        let names: Vec<&str> = now.iter().map(String::as_str).collect();
        eprintln!(
            "WARNING: Earnings readings from {} have no usable USD rate and are left out of the \
             totals, which are therefore too low.",
            names.join(", ")
        );
    }
    *before = now;
}

async fn run_collect_inner(
    jobs: &ServerJobs,
    gather: Option<Gather>,
    run_id: u64,
) -> Result<CollectInnerResult, (usize, String)> {
    // 1. Read deployments, config, and login-clear generation under `login_clear_lock`.
    let (deployments, config, read_generation) = {
        let _clear_guard = jobs.fleet.login_clear_lock.lock().await;
        let store = jobs.store.clone();
        let (deployments, config) = tokio::task::spawn_blocking(move || {
            let deployments = store.list_deployments()?;
            let config = store.get_all_config()?;
            Ok::<_, cashpilot_store_server::StoreError>((deployments, config))
        })
        .await
        .map_err(|e| (0usize, format!("setup task failed: {e}")))?
        .map_err(|e| (0usize, format!("could not read collection config: {e}")))?;
        let generation = jobs.fleet.login_clear_generation();
        (deployments, config, generation)
    };

    let slugs: Vec<String> = deployments
        .iter()
        .map(|dep| dep.slug.clone())
        .filter(|slug| {
            COLLECTOR_SLUGS.contains(&slug.as_str())
                && !jobs.catalog.is_discontinued(slug)
                && has_credentials(slug, &config)
        })
        .collect();
    let configured = slugs.len();
    jobs.fleet.set_last_collection_configured(configured);

    // 2. Pre-collection setup: streams, payout_accounts, device_ids, previous_balance.
    let now_start = Utc::now();
    let (streams, payout_accounts, device_checked, mut contexts) = {
        let jobs_c = jobs.clone();
        let slugs_c = slugs.clone();
        let config_c = config.clone();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&jobs_c.catalog, None);
            let mut streams: BTreeMap<String, Option<String>> = BTreeMap::new();
            let mut payout_accounts: BTreeMap<String, PayoutAccount> = BTreeMap::new();
            let mut device_checked: BTreeSet<String> = BTreeSet::new();
            let mut contexts: BTreeMap<String, Context> = BTreeMap::new();

            for slug in &slugs_c {
                let optional = jobs_c.account_setting_optional(slug);
                if let Some(setting) = account_setting(slug, &config_c, optional) {
                    let expected = config_c.get(&setting).map(String::as_str).unwrap_or("");
                    let stream = jobs_c
                        .store
                        .collector_account(slug, &setting, expected)
                        .map_err(|e| {
                            let msg = format!(
                                "could not resolve collector account for {slug}: {}",
                                masks.redact(&e.to_string())
                            );
                            (configured, msg)
                        })?;
                    streams.insert(slug.clone(), stream);
                }
                if let Some(key) = jobs_c.payout_account_key(slug) {
                    match jobs_c.store.payout_account(&key) {
                        Ok(Some(acc))
                            if config_c.get(&key).map(String::as_str)
                                == Some(acc.value.as_str()) =>
                        {
                            payout_accounts.insert(slug.clone(), acc);
                        }
                        Ok(_) => {}
                        Err(err) => {
                            eprintln!(
                                "could not read payout account for {slug}: {}",
                                masks.redact(&err.to_string())
                            );
                        }
                    }
                }

                let stream_id = streams.get(slug).and_then(|s| s.as_deref());
                let previous_balance =
                    match jobs_c.store.get_latest_balance(slug, None, None, stream_id) {
                        Ok(v) => v,
                        Err(err) => {
                            eprintln!(
                                "Could not read latest balance for {slug}: {}",
                                masks.redact(&err.to_string())
                            );
                            None
                        }
                    };

                let mut device_ids = BTreeSet::new();
                if let Some(id_env) = device_link_id_env(&jobs_c.catalog, slug) {
                    match jobs_c.store.get_deployed_env_values(slug, &id_env) {
                        Ok(deployed_ids) => {
                            device_ids.extend(deployed_ids);
                            device_ids.extend(gave_up_device_ids(&jobs_c, slug, now_start));
                            if !device_ids.is_empty() {
                                device_checked.insert(slug.clone());
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "Could not read the deployed {slug} device ids: {}",
                                masks.redact(&err.to_string())
                            );
                        }
                    }
                }

                contexts.insert(
                    slug.clone(),
                    Context {
                        device_ids,
                        node_readings: None,
                        previous_balance,
                        ..Context::default()
                    },
                );
            }
            Ok::<_, (usize, String)>((streams, payout_accounts, device_checked, contexts))
        })
        .await
        .map_err(|e| (configured, format!("pre-collection setup task failed: {e}")))??
    };

    // Attach worker node readings for services with `collector.node_read`.
    for slug in &slugs {
        if let Some(ctx) = contexts.get_mut(slug) {
            build_node_context(jobs, slug, ctx).await;
        }
    }

    // 3. Bounded concurrent execution (semaphore of 8, `app/main.py:169, 1948-1978`).
    let sem = Arc::new(Semaphore::new(COLLECTION_CONCURRENCY));
    let mut handles = AbortNamedOnDrop(Vec::with_capacity(slugs.len()));
    for slug in &slugs {
        let sem = sem.clone();
        let slug_key = slug.clone();
        let slug = slug.clone();
        let config_c = config.clone();
        let ctx = contexts.remove(&slug).unwrap_or_default();
        let client = jobs.client.clone();
        let overrides = jobs.overrides.clone();
        let handle = tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let now_unix = Some(Utc::now().timestamp());
            let output = collect_one(&slug, &config_c, ctx, now_unix, &client, &overrides).await;
            let observed_at = Utc::now();
            let observed_on = observed_at.format("%Y-%m-%d").to_string();
            CollectedItem {
                slug,
                output,
                observed_at,
                observed_on,
            }
        });
        handles.0.push((slug_key, handle));
    }

    let Some(collected) = collect_handles(handles).await else {
        return Ok(CollectInnerResult::Superseded);
    };

    if !jobs.fleet.is_current_collection_run(run_id) {
        return Ok(CollectInnerResult::Superseded);
    }

    if let Ok(mut g) = jobs.fleet.inner.lock() {
        g.collected_since_start = true;
    }
    if let Some(g) = gather {
        let _ = g.finished().await;
    }

    if !jobs.fleet.is_current_collection_run(run_id) {
        return Ok(CollectInnerResult::Superseded);
    }

    // 4. Process results and persist per-account state inside spawn_blocking.
    let jobs_c = jobs.clone();
    let slugs_set: BTreeSet<String> = slugs.into_iter().collect();
    let read_gen_post = read_generation.clone();
    let step4 = tokio::task::spawn_blocking(move || {
        if !jobs_c.fleet.is_current_collection_run(run_id) {
            return Ok::<_, (usize, String)>(None);
        }
        let now_post = Utc::now();
        let locale = background_locale(&jobs_c);
        let masks = device_masks(&jobs_c.catalog, None);
        let retrying = retrying_device_ids(&jobs_c, now_post);

        let prev_bell = jobs_c.fleet.collector_alerts_snapshot();
        let previously_noticing: BTreeSet<String> = prev_bell
            .iter()
            .filter(|a| a.kind == "notice")
            .map(|a| a.platform.clone())
            .collect();
        let currently_disabled: BTreeSet<String> = jobs_c
            .fleet
            .inner
            .lock()
            .map(|g| g.account_disabled.keys().cloned().collect())
            .unwrap_or_default();

        let mut rates_map = jobs_c
            .health
            .lock()
            .map(|h| h.exchange_rates_usd.clone())
            .unwrap_or_default();
        let live_snap = jobs_c.rates.snapshot();
        for (k, v) in &live_snap.crypto_usd {
            rates_map.entry(k.to_ascii_uppercase()).or_insert(*v);
        }
        let fiat_pairs: Vec<(&str, f64)> = live_snap
            .fiat
            .iter()
            .map(|(k, v)| (k.as_str(), *v))
            .collect();
        let crypto_pairs: Vec<(&str, f64)> =
            rates_map.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        let rates_view = Rates {
            fiat_per_usd: &fiat_pairs,
            usd_per_token: &crypto_pairs,
        };

        let mut alerts: Vec<LiveBellEntry> = Vec::new();
        let mut platforms_ok = 0usize;
        let mut balance_reads: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
        let mut disabled_now: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
        let mut unlinked_ok: BTreeSet<String> = BTreeSet::new();

        let keep_unverified_alerts = |platform: &str, out_alerts: &mut Vec<LiveBellEntry>| {
            for a in &prev_bell {
                if a.platform == platform && matches!(a.kind.as_str(), "collector" | "notice") {
                    out_alerts.push(a.clone());
                }
            }
        };

        for item in collected {
            if !jobs_c.fleet.is_current_collection_run(run_id) {
                return Ok(None);
            }
            let slug = item.slug;
            let out = item.output;
            let observed_at = item.observed_at;
            let observed_on = item.observed_on;

            if jobs_c.fleet.login_cleared_since(&read_generation, &slug) {
                continue;
            }

            let stream = streams.get(&slug).and_then(|s| s.as_deref());
            if streams.contains_key(&slug) && stream.is_none() {
                keep_unverified_alerts(&slug, &mut alerts);
                continue;
            }
            if let Some(stream_id) = stream {
                let still_active = jobs_c.store.with_connection(|conn| {
                    conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM collector_accounts WHERE platform = ?1 AND account_id = ?2)",
                        params![&slug, stream_id],
                        |r| r.get::<_, bool>(0),
                    )
                });
                match still_active {
                    Ok(true) => {}
                    Ok(false) => {
                        keep_unverified_alerts(&slug, &mut alerts);
                        continue;
                    }
                    Err(err) => {
                        eprintln!(
                            "could not re-check collector account for {slug}: {}",
                            masks.redact(&err.to_string())
                        );
                        keep_unverified_alerts(&slug, &mut alerts);
                        continue;
                    }
                }
            }

            let account = payout_accounts.get(&slug);
            let payout_key = jobs_c.payout_account_key(&slug);
            if let Some(ref account_key) = payout_key {
                let Some(start) = account else {
                    keep_unverified_alerts(&slug, &mut alerts);
                    continue;
                };
                let current = match jobs_c.store.payout_account(account_key) {
                    Ok(c) => c,
                    Err(err) => {
                        let msg = format!(
                            "could not re-read payout account for {slug}: {}",
                            masks.redact(&err.to_string())
                        );
                        return Err((configured, msg));
                    }
                };
                if current.as_ref() != Some(start) {
                    keep_unverified_alerts(&slug, &mut alerts);
                    continue;
                }
            }

            match out.state {
                State::Error | State::Unknown => {
                    let safe_error = masks.redact(&out.error);
                    eprintln!("Collector {slug} failed: {safe_error}");
                    jobs_c.network_stats.clear_pool_hashrate(&slug);

                    let category = out.error_kind.map(|k| match k {
                        ErrorKind::Auth => "auth",
                        ErrorKind::Transient => "transient",
                        ErrorKind::Shape => "shape",
                        ErrorKind::Unread => "unread",
                    });
                    let says_disabled = is_account_disabled_error(&safe_error);
                    if says_disabled {
                        disabled_now
                            .entry(slug.clone())
                            .and_modify(|cur| {
                                if observed_at > *cur {
                                    *cur = observed_at;
                                }
                            })
                            .or_insert(observed_at);
                    }

                    let mut entry = LiveBellEntry::simple("collector", &slug, &safe_error);
                    entry.category = category.map(str::to_owned);
                    alerts.push(entry);
                    metrics::inc(
                        "collection_errors_total",
                        &[&slug],
                        1.0,
                        observed_at.timestamp() as f64,
                    );

                    if !says_disabled && !currently_disabled.contains(&slug) {
                        let alert_id = match record_alert_sync(
                            &jobs_c,
                            "collector",
                            &slug,
                            &safe_error,
                            category,
                            None,
                            observed_at,
                        ) {
                            Ok(id) => id,
                            Err(err) => {
                                let msg =
                                    format!("Failed to record collector alert for {slug}: {err}");
                                return Err((configured, msg));
                            }
                        };
                        if let Some(alert_id) = alert_id {
                            let kept = match kept_unless_cleared_sync(
                                &jobs_c,
                                "collector",
                                &slug,
                                &read_generation,
                            ) {
                                Ok(kept) => kept,
                                Err(err) => {
                                    let msg = format!(
                                        "Failed to clear collector alert for {slug}: {err}"
                                    );
                                    return Err((configured, msg));
                                }
                            };
                            if kept {
                                let title = collector_failed_title(&locale, &slug, category);
                                spawn_push_alert(
                                    &jobs_c,
                                    "collector",
                                    &slug,
                                    &title,
                                    &safe_error,
                                    alert_id,
                                    Some(category == Some("auth")),
                                    observed_at,
                                );
                            }
                        }
                    }
                }
                State::Reading => {
                    let currency = out.currency.as_deref().unwrap_or("USD");
                    let fx_rate_usd = if currency.eq_ignore_ascii_case("USD") {
                        Some(1.0)
                    } else {
                        jobs_c
                            .rates
                            .to_usd(1.0, currency)
                            .or_else(|| rates_map.get(&currency.to_ascii_uppercase()).copied())
                    };

                    let has_nodes = out.nodes.is_some();
                    let (balance, earned, previous) = if let Some(ref nodes) = out.nodes {
                        match jobs_c.store.record_node_figures(&slug, nodes, currency) {
                            Ok(totals) => (totals.balance, Some(totals.earned), None),
                            Err(err) => {
                                let msg = format!(
                                    "Could not record node figures for {slug}: {}",
                                    masks.redact(&err.to_string())
                                );
                                return Err((configured, msg));
                            }
                        }
                    } else {
                        let prev = match jobs_c.store.get_latest_balance(
                            &slug,
                            Some(currency),
                            payout_key.as_deref(),
                            stream,
                        ) {
                            Ok(v) => v,
                            Err(err) => {
                                eprintln!(
                                    "Could not check previous balance for {slug}: {}",
                                    masks.redact(&err.to_string())
                                );
                                None
                            }
                        };
                        let Some(bal) = out.balance else {
                            continue;
                        };
                        (bal, None, prev)
                    };

                    let accepted = match jobs_c.store.save_earning(&NewEarning {
                        platform: &slug,
                        balance,
                        currency,
                        date: &observed_on,
                        fx_rate_usd,
                        source: "server",
                        earned,
                        payout_address: out.payout_address.as_deref(),
                        account_id: stream,
                        collector: stream.is_some(),
                        account,
                    }) {
                        Ok(v) => v,
                        Err(err) => {
                            let msg = format!(
                                "Could not save earning for {slug}: {}",
                                masks.redact(&err.to_string())
                            );
                            return Err((configured, msg));
                        }
                    };
                    if !accepted {
                        keep_unverified_alerts(&slug, &mut alerts);
                        continue;
                    }

                    // Payout detection (`app/main.py:1827-1907, 2824-2827`).
                    // Any error inside payout detection is logged and skipped so collection continues.
                    if !has_nodes && let Some(prev) = previous {
                        let store_acc = account.map(|a| payout_store::Account {
                            key: &a.key,
                            value: &a.value,
                            updated_at: a.updated_at.as_deref(),
                        });
                        let payout_res = (|| -> Result<Option<LiveBellEntry>, String> {
                            let regained = balance_change(prev, balance);
                            let withdrawn = jobs_c
                                .store
                                .with_connection_mut(|conn| {
                                    payout_store::withdraw_recovered(
                                        conn,
                                        &slug,
                                        regained,
                                        RECOVERED_PAYOUT_WINDOW_HOURS,
                                        Some(currency),
                                        store_acc,
                                        observed_at,
                                    )
                                })
                                .map_err(|e| e.to_string())?;
                            if withdrawn {
                                return Ok(None);
                            }
                            let cashout_owned = catalog_cashout(&jobs_c.catalog, &slug);
                            let policy = cashout_owned.as_ref().map(
                                |(min_amount, min_after_first, c_cur, min_exclusive)| Cashout {
                                    min_amount: *min_amount,
                                    min_after_first: *min_after_first,
                                    currency: c_cur.as_str(),
                                    min_exclusive: *min_exclusive,
                                    currency_aliases: &[],
                                    prefer_payout_currency: false,
                                },
                            );
                            let Some(probable) = detect_payout(
                                Some(prev),
                                balance,
                                policy,
                                currency,
                                out.payout_threshold,
                                rates_view,
                            ) else {
                                return Ok(None);
                            };
                            let recorded = jobs_c
                                .store
                                .with_connection(|conn| {
                                    payout_store::record_probable(
                                        conn,
                                        &slug,
                                        &probable,
                                        currency,
                                        fx_rate_usd,
                                        store_acc,
                                        observed_at,
                                    )
                                })
                                .map_err(|e| e.to_string())?;
                            if recorded.is_none() {
                                return Ok(None);
                            }
                            let reason = translate(
                                &locale,
                                "alert.payout.reason",
                                &[
                                    ("amount", json!(probable.amount_text)),
                                    ("threshold", json!(probable.threshold_text)),
                                ],
                            );
                            let alert_id = record_alert_sync(
                                &jobs_c,
                                "payout",
                                &slug,
                                &reason,
                                None,
                                None,
                                observed_at,
                            )?;
                            if let Some(alert_id) = alert_id {
                                let title = translate(
                                    &locale,
                                    "alert.title.payout",
                                    &[("name", json!(slug))],
                                );
                                spawn_push_alert(
                                    &jobs_c,
                                    "payout",
                                    &slug,
                                    &title,
                                    &reason,
                                    alert_id,
                                    None,
                                    observed_at,
                                );
                            }
                            Ok(Some(LiveBellEntry::simple("payout", &slug, reason)))
                        })();
                        match payout_res {
                            Ok(Some(entry)) => alerts.push(entry),
                            Ok(None) => {}
                            Err(err) => {
                                eprintln!(
                                    "Payout detection failed for {slug}: {}",
                                    masks.redact(&err)
                                );
                            }
                        }
                    }

                    // Warning & unlinked-device notices (`app/main.py:2831-2889`).
                    let empty_set = BTreeSet::new();
                    let platform_retrying = retrying.get(&slug).unwrap_or(&empty_set);
                    let devices = unlinked_devices(
                        &jobs_c.catalog,
                        &slug,
                        out.unlinked_devices.as_deref(),
                        platform_retrying,
                    );
                    let unlinked_warn =
                        unlinked_devices_warning(&jobs_c.catalog, &locale, &slug, &devices);
                    let base_warn = out.warning_message.clone().or_else(|| {
                        out.warning
                            .then(|| format!("Warning reported by {slug} collector"))
                    });
                    let combined_warn = match (base_warn, unlinked_warn) {
                        (Some(a), Some(b)) => Some(format!("{a} {b}")),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };

                    if let Some(raw_warn) = combined_warn {
                        let safe_warning = masks.redact(&raw_warn);
                        eprintln!("Collector {slug} notice: {safe_warning}");
                        let mut notice = LiveBellEntry::simple("notice", &slug, &safe_warning);
                        if !devices.is_empty() {
                            notice.devices = devices;
                            notice.device_steps =
                                Some(device_link_steps(&jobs_c.catalog, &slug, &locale));
                        }
                        alerts.push(notice);

                        if previously_noticing.contains(&slug) {
                            let alert_id = match record_alert_sync(
                                &jobs_c,
                                "notice",
                                &slug,
                                &safe_warning,
                                None,
                                None,
                                observed_at,
                            ) {
                                Ok(id) => id,
                                Err(err) => {
                                    let msg =
                                        format!("Failed to record notice alert for {slug}: {err}");
                                    return Err((configured, msg));
                                }
                            };
                            if let Some(alert_id) = alert_id {
                                let kept = match kept_unless_cleared_sync(
                                    &jobs_c,
                                    "notice",
                                    &slug,
                                    &read_generation,
                                ) {
                                    Ok(kept) => kept,
                                    Err(err) => {
                                        let msg = format!(
                                            "Failed to clear notice alert for {slug}: {err}"
                                        );
                                        return Err((configured, msg));
                                    }
                                };
                                if kept {
                                    let title = translate(
                                        &locale,
                                        "alert.title.notice",
                                        &[("name", json!(slug))],
                                    );
                                    spawn_push_alert(
                                        &jobs_c,
                                        "notice",
                                        &slug,
                                        &title,
                                        &safe_warning,
                                        alert_id,
                                        None,
                                        observed_at,
                                    );
                                }
                            }
                        }
                    } else if previously_noticing.contains(&slug)
                        && device_checked.contains(&slug)
                        && out.unlinked_devices.is_none()
                    {
                        for a in &prev_bell {
                            if a.kind == "notice" && a.platform == slug {
                                alerts.push(a.clone());
                            }
                        }
                    } else if previously_noticing.contains(&slug)
                        && let Err(err) = clear_alerts_sync(&jobs_c, "notice", &slug)
                    {
                        let msg = format!("Failed to clear notice alert for {slug}: {err}");
                        return Err((configured, msg));
                    }

                    if let Some(hr) = out.hashrate {
                        jobs_c.network_stats.record_pool_hashrate(
                            &slug,
                            hr,
                            observed_at.to_rfc3339(),
                        );
                    } else {
                        jobs_c.network_stats.clear_pool_hashrate(&slug);
                    }

                    platforms_ok += 1;
                    balance_reads.insert(slug.clone(), observed_at);
                    if out
                        .unlinked_devices
                        .as_ref()
                        .is_some_and(|list| !list.is_empty())
                    {
                        unlinked_ok.insert(slug.clone());
                    }
                    if let Err(err) = clear_alerts_sync(&jobs_c, "collector", &slug) {
                        let msg = format!("Failed to clear collector alert for {slug}: {err}");
                        return Err((configured, msg));
                    }
                }
            }
        }

        let all_succeeded = configured == 0 || platforms_ok > 0;
        Ok::<_, (usize, String)>(Some((
            platforms_ok,
            balance_reads,
            disabled_now,
            unlinked_ok,
            alerts,
            all_succeeded,
        )))
    })
    .await
    .map_err(|e| (configured, format!("result persistence task failed: {e}")))??;
    let Some((platforms_ok, balance_reads, disabled_now, unlinked_ok, mut alerts, all_succeeded)) =
        step4
    else {
        return Ok(CollectInnerResult::Superseded);
    };

    // 5. Account-disabled reconciliation under `account_disabled_lock` (`app/main.py:2926-2950`).
    let fleet_statuses = {
        let _disabled_guard = jobs.fleet.account_disabled_lock.lock().await;
        let jobs_c = jobs.clone();
        let deployments_c = deployments.clone();
        let read_gen_disabled = read_gen_post.clone();
        tokio::task::spawn_blocking(move || {
            if !jobs_c.fleet.is_current_collection_run(run_id) {
                return (Vec::new(), BTreeSet::new());
            }
            let now = Utc::now();
            let workers: Vec<WorkerFullRow> = jobs_c.store.list_workers_full().unwrap_or_default();
            let fleet = collect_worker_statuses(&workers);

            for (slug, read_at) in &balance_reads {
                if declares_account_disabled(&jobs_c.catalog, slug) {
                    jobs_c.fleet.record_balance_read(slug, *read_at);
                    let _ = jobs_c
                        .store
                        .set_config(&format!("{BALANCE_READ_KEY}{slug}"), &read_at.to_rfc3339());
                }
            }

            let collected_ok: BTreeSet<String> = balance_reads.keys().cloned().collect();
            jobs_c
                .fleet
                .record_collected_ok(collected_ok.iter().cloned());

            let deployed: BTreeSet<String> = deployments_c.iter().map(|d| d.slug.clone()).collect();
            {
                let mut g = jobs_c.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
                let cleared_since = |clears: &BTreeMap<String, u64>, slug: &str| {
                    clears.get(slug).copied().unwrap_or(0)
                        != read_gen_disabled.get(slug).copied().unwrap_or(0)
                };
                for (slug, at) in disabled_now {
                    if cleared_since(&g.login_clears, &slug) {
                        continue;
                    }
                    g.collector_says_disabled
                        .entry(slug)
                        .and_modify(|cur| {
                            if cur.is_none_or(|prev| at > prev) {
                                *cur = Some(at);
                            }
                        })
                        .or_insert(Some(at));
                }
                let clears_snap = g.login_clears.clone();
                g.collector_says_disabled.retain(|slug, at| {
                    deployed.contains(slug)
                        && !cleared_since(&clears_snap, slug)
                        && match balance_reads.get(slug) {
                            None => true,
                            Some(read_at) => at.is_some_and(|t| t >= *read_at),
                        }
                });
                g.disabled_by_logs.retain(|slug, _| deployed.contains(slug));
                g.restored_account_disabled
                    .retain(|slug| deployed.contains(slug));
                let disabled_keys: BTreeSet<String> =
                    g.collector_says_disabled.keys().cloned().collect();
                g.restored_account_disabled
                    .retain(|slug| !collected_ok.contains(slug) && !disabled_keys.contains(slug));
                let without_collector: Vec<String> = g
                    .restored_account_disabled
                    .iter()
                    .filter(|slug| !slugs_set.contains(*slug))
                    .cloned()
                    .collect();
                let unknown_copy: RefusingCopy = (None, String::new());
                for slug in without_collector {
                    g.disabled_by_logs
                        .entry(slug.clone())
                        .or_default()
                        .insert(unknown_copy.clone(), (None, false));
                    g.restored_account_disabled.remove(&slug);
                }
            }

            health_check::account_disabled_check(&jobs_c, &fleet, now);
            (fleet, collected_ok)
        })
        .await
        .map_err(|e| {
            (
                configured,
                format!("account-disabled reconciliation task failed: {e}"),
            )
        })?
    };

    // 6. Flatline check and live collector/notice bell update (`app/main.py:2951-2976`).
    // Health kinds (container, proxied, stall, docker, worker, retention, account_disabled,
    // payout, missing, flatline, activity) are read fresh from the database by
    // `GET /api/collector-alerts` on each request, so the live list carries only
    // `collector` and `notice` entries (including owner-only unlinked device details).
    let (fleet, collected_ok) = fleet_statuses;
    let jobs_c = jobs.clone();
    tokio::task::spawn_blocking(move || {
        if !jobs_c.fleet.is_current_collection_run(run_id) {
            return;
        }
        let now = Utc::now();
        let locale = background_locale(&jobs_c);
        let flatline_entries = flatline_check_sync(
            &jobs_c,
            &collected_ok,
            &deployments,
            &fleet,
            &unlinked_ok,
            &locale,
            now,
        );

        if !jobs_c.fleet.is_current_collection_run(run_id) {
            return;
        }
        // Atomically strip collector/notice entries for any login cleared during this run
        // and publish the live collector, notice, and flatline entries (`app/main.py:2971-2975`).
        alerts.retain(|a| matches!(a.kind.as_str(), "collector" | "notice"));
        alerts.extend(flatline_entries);
        jobs_c
            .fleet
            .set_collector_alerts_unless_cleared(&read_gen_post, alerts, &jobs_c.catalog);
    })
    .await
    .map_err(|e| {
        (
            configured,
            format!("flatline and bell update task failed: {e}"),
        )
    })?;

    if !jobs.fleet.is_current_collection_run(run_id) {
        return Ok(CollectInnerResult::Superseded);
    }

    Ok(CollectInnerResult::Completed {
        configured,
        platforms_ok,
        success: all_succeeded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_catalog() -> Catalog {
        Catalog::load_entries(
            cashpilot_bundled_assets::service_entries()
                .map(|(p, b)| (std::path::PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        )
        .expect("bundled catalog")
    }

    #[test]
    fn device_link_url_matches_all_catalog_services() {
        let catalog = bundled_catalog();
        let sample = "dev-id/with space&x=1";
        let encoded = "dev-id%2Fwith%20space%26x%3D1";
        let mut checked = 0usize;
        for svc in catalog.services() {
            let Some(dl) = svc.data().get("device_link") else {
                continue;
            };
            let template = dl.get("url").and_then(|v| v.as_str()).unwrap_or_default();
            let var = dl
                .get("id_env")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let got = device_link_url(&catalog, svc.slug(), sample);
            if template.is_empty() {
                assert_eq!(got, "");
            } else if var.is_empty() {
                assert_eq!(got, template, "service {}", svc.slug());
            } else {
                let expected = template.replace(&format!("${{{var}}}"), encoded);
                assert_eq!(got, expected, "service {}", svc.slug());
                assert!(
                    !got.contains("${"),
                    "service {} left placeholder in {got}",
                    svc.slug()
                );
            }
            checked += 1;
        }
        assert!(
            checked > 0,
            "expected at least one catalog service with device_link"
        );
    }

    #[test]
    fn device_link_steps_use_localized_overlay() {
        let catalog = bundled_catalog();
        let en = device_link_steps(&catalog, "earnapp", "en");
        let es = device_link_steps(&catalog, "earnapp", "es");
        assert!(!en.is_empty());
        assert!(!es.is_empty());
        assert_ne!(en, es, "Spanish steps should come from the es overlay");
    }

    #[tokio::test]
    async fn collect_handles_turns_panicked_collector_into_error_item() {
        let mut handles = AbortNamedOnDrop(Vec::new());
        handles.0.push((
            "earnapp".to_owned(),
            tokio::spawn(async move {
                panic!("simulated collector panic");
            }),
        ));
        handles.0.push((
            "traffmonetizer".to_owned(),
            tokio::spawn(async move {
                let now = Utc::now();
                CollectedItem {
                    slug: "traffmonetizer".to_owned(),
                    output: Output::reading(12.5),
                    observed_at: now,
                    observed_on: now.format("%Y-%m-%d").to_string(),
                }
            }),
        ));
        let items = collect_handles(handles).await.expect("must not supersede");
        assert_eq!(items.len(), 2);
        let panicked = items.iter().find(|i| i.slug == "earnapp").unwrap();
        assert_eq!(panicked.output.state, State::Error);
        assert_eq!(panicked.output.error, "collector panicked");
        let ok = items.iter().find(|i| i.slug == "traffmonetizer").unwrap();
        assert_eq!(ok.output.state, State::Reading);
    }

    #[tokio::test]
    async fn a_failed_node_history_read_holds_the_unseen_node_notice_back() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            cashpilot_store_server::ServerStore::open(dir.path(), Default::default()).unwrap();
        let env = cashpilot_config::Env::from_pairs([(
            "CASHPILOT_DATA_DIR",
            dir.path().to_str().unwrap(),
        )]);
        let settings = cashpilot_config::ServerSettings::read(&env)
            .into_result()
            .unwrap();
        let jobs = ServerJobs::new(
            store.clone(),
            settings,
            cashpilot_collectors_live::HttpClient::default(),
            cashpilot_collectors_live::EndpointOverrides::new(),
        );

        let mut ctx = Context::default();
        build_node_context(&jobs, "mysterium", &mut ctx).await;
        assert!(!ctx.workers_settling);

        store
            .with_connection(|c| c.execute_batch("DROP TABLE node_earnings"))
            .unwrap();
        build_node_context(&jobs, "mysterium", &mut ctx).await;
        assert!(ctx.workers_settling);
    }
}
