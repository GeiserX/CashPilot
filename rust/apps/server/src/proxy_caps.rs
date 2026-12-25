//! Proxy traffic cap accounting, enforcement, alerts, and bell/push helpers.
//!
//! Port of `app/proxies.py:569-728` (`cap_bytes`, `threshold_bytes`, `_cap_delta`,
//! `account`, `cap_reason`, `cap_change`, `reset_state`, `reset_due`) and
//! `app/main.py:10813-11036` (`_account_proxy_traffic`, `_stop_capped_proxy`,
//! `_proxy_cap_message`, unstopped tracking, and in-flight stop/start guards).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{Method, StatusCode};
use cashpilot_notifications::{
    Alert, CONFIG_KEY, Channels, DeviceMasks, LocalTime, Payload, Preferences, RowAction,
};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::action_routes::routed::Proxy;
use crate::live_routes::load_catalog;
use crate::worker_proxy::{ApiError, load_worker, proxy_to_worker, tr};

pub const GB: f64 = 1_000_000_000.0;
pub const DEFAULT_THRESHOLD_PCT: i64 = 90;
/// How long a tunnel's counter baseline is kept after its last reading (31 days).
pub const BASELINE_KEEP_SECONDS: f64 = 31.0 * 86_400.0;

// ---------------------------------------------------------------------------
// In-process runtime state (shared across heartbeats, resets, edits, and bell)
// ---------------------------------------------------------------------------

type InflightKey = (String, i64, i64, String);
type UnstoppedMap = HashMap<(String, i64), BTreeMap<(i64, String), String>>;

fn store_key(store: &ServerStore) -> String {
    store
        .db_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn cap_stopping() -> &'static Mutex<HashSet<InflightKey>> {
    static SET: OnceLock<Mutex<HashSet<InflightKey>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn cap_starting() -> &'static Mutex<HashSet<InflightKey>> {
    static SET: OnceLock<Mutex<HashSet<InflightKey>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn cap_unstopped() -> &'static Mutex<UnstoppedMap> {
    static MAP: OnceLock<Mutex<UnstoppedMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// RAII guard for `_proxy_cap_stopping` entries (`app/main.py:10817`).
struct CapStopGuard(InflightKey);

impl Drop for CapStopGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = cap_stopping().lock() {
            set.remove(&self.0);
        }
    }
}

/// Copies whose cap stop waits for its worker right now. That stop starts the copy again
/// itself when the limit is lifted meanwhile, so a release must not wait for it.
fn cap_stop_sent() -> &'static Mutex<HashSet<InflightKey>> {
    static SET: OnceLock<Mutex<HashSet<InflightKey>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

struct CapStopSent(InflightKey);

impl CapStopSent {
    fn new(store: &ServerStore, proxy_id: i64, worker_id: i64, slug: &str) -> Self {
        let key = (store_key(store), proxy_id, worker_id, slug.to_owned());
        let mut set = cap_stop_sent().lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.clone());
        Self(key)
    }
}

impl Drop for CapStopSent {
    fn drop(&mut self) {
        let mut set = cap_stop_sent().lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.0);
    }
}

pub(crate) fn cap_stop_in_flight(
    store: &ServerStore,
    proxy_id: i64,
    worker_id: i64,
    slug: &str,
) -> bool {
    let key = (store_key(store), proxy_id, worker_id, slug.to_owned());
    let set = cap_stop_sent().lock().unwrap_or_else(|e| e.into_inner());
    set.contains(&key)
}

/// RAII guard for `_proxy_cap_starting` entries (`app/main.py:10820`).
pub(crate) struct CapStartGuard(InflightKey);

impl Drop for CapStartGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = cap_starting().lock() {
            set.remove(&self.0);
        }
    }
}

/// Claim an in-flight cap-release start for `(proxy_id, worker_id, slug)`.
/// Returns `None` if a reset or heartbeat retry is already starting this copy.
pub(crate) fn try_begin_cap_start(
    store: &ServerStore,
    proxy_id: i64,
    worker_id: i64,
    slug: &str,
) -> Option<CapStartGuard> {
    let key = (store_key(store), proxy_id, worker_id, slug.to_owned());
    let mut set = cap_starting().lock().unwrap_or_else(|e| e.into_inner());
    if set.insert(key.clone()) {
        Some(CapStartGuard(key))
    } else {
        None
    }
}

/// Drop any recorded unstopped copies for `proxy_id` (`app/main.py:_drop_proxy_cap_bell`).
pub fn clear_unstopped(store: &ServerStore, proxy_id: i64) {
    if let Ok(mut map) = cap_unstopped().lock() {
        map.remove(&(store_key(store), proxy_id));
    }
}

fn record_unstopped(store: &ServerStore, proxy_id: i64, worker_id: i64, slug: &str, detail: &str) {
    let clipped: String = detail.chars().take(200).collect();
    let mut map = cap_unstopped().lock().unwrap_or_else(|e| e.into_inner());
    map.entry((store_key(store), proxy_id))
        .or_default()
        .insert((worker_id, slug.to_owned()), clipped);
}

fn remove_unstopped(store: &ServerStore, proxy_id: i64, worker_id: i64, slug: &str) {
    let mut map = cap_unstopped().lock().unwrap_or_else(|e| e.into_inner());
    let k = (store_key(store), proxy_id);
    if let Some(entries) = map.get_mut(&k) {
        entries.remove(&(worker_id, slug.to_owned()));
        if entries.is_empty() {
            map.remove(&k);
        }
    }
}

/// Snapshot of `(worker_id, slug)` pairs currently unstopped for `proxy_id`, sorted.
pub fn unstopped_copies(store: &ServerStore, proxy_id: i64) -> Vec<(i64, String)> {
    cap_unstopped()
        .lock()
        .ok()
        .and_then(|map| {
            map.get(&(store_key(store), proxy_id))
                .map(|m| m.keys().cloned().collect())
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Pure accounting logic (`app/proxies.py:569-728`)
// ---------------------------------------------------------------------------

/// `app/proxies.py:cap_bytes`
pub fn cap_bytes(definition: &Value) -> Option<i64> {
    let cap = definition.get("cap_gb").and_then(Value::as_f64)?;
    if !cap.is_finite() || cap == 0.0 {
        return None;
    }
    Some((cap * GB) as i64)
}

/// `app/proxies.py:threshold_bytes`
pub fn threshold_bytes(definition: &Value) -> Option<i64> {
    let cap = cap_bytes(definition)?;
    let pct = definition
        .get("cap_threshold_pct")
        .and_then(Value::as_i64)
        .filter(|&p| p != 0)
        .unwrap_or(DEFAULT_THRESHOLD_PCT);
    Some(((cap as i128 * pct as i128) / 100) as i64)
}

/// `app/proxies.py:_cap_delta`
pub fn cap_delta(previous: Option<i64>, prev_started: &str, current: i64, started_at: &str) -> i64 {
    match previous {
        None => current,
        Some(prev) => {
            let restarted =
                !started_at.is_empty() && !prev_started.is_empty() && started_at != prev_started;
            if restarted || current < prev {
                current
            } else {
                current - prev
            }
        }
    }
}

/// Python `{value:g}` formatting for GB figures (`app/proxies.py:663`).
fn format_gb_general(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let e = exponent.parse::<i32>().unwrap_or(0);
    if !(-4..6).contains(&e) {
        return format!(
            "{}e{e:+03}",
            mantissa.trim_end_matches('0').trim_end_matches('.')
        );
    }
    let s = format!("{value:.prec$}", prec = (5 - e) as usize);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        s
    }
}

/// `app/proxies.py:cap_reason`
pub fn cap_reason(definition: &Value, when: NaiveDate) -> String {
    let cap = cap_bytes(definition).unwrap_or(0);
    let pct = definition
        .get("cap_threshold_pct")
        .and_then(Value::as_i64)
        .filter(|&p| p != 0)
        .unwrap_or(DEFAULT_THRESHOLD_PCT);
    let name = definition
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("This proxy");
    let tail = match definition
        .get("reset_day")
        .and_then(Value::as_i64)
        .filter(|&d| d != 0)
    {
        Some(reset) => format!("; it resets on day {reset} of the month"),
        None => "; reset it by hand to start the copies again".to_owned(),
    };
    format!(
        "{name} reached {pct}% of its {} GB cap on {}{tail}",
        format_gb_general(cap as f64 / GB),
        when.format("%Y-%m-%d")
    )
}

/// `app/proxies.py:reset_state`
pub fn reset_state(state: &Value, today: NaiveDate) -> Value {
    let mut obj = state.as_object().cloned().unwrap_or_default();
    obj.insert("used_bytes".to_owned(), json!(0));
    obj.insert("period_start".to_owned(), json!(today.to_string()));
    obj.remove("capped_at");
    obj.remove("cap_reason");
    Value::Object(obj)
}

/// `app/proxies.py:cap_change`
pub fn cap_change(old: &Value, new: &Value, state: &Value, today: NaiveDate) -> (Value, bool) {
    let was_capped = is_capped(state);
    if cap_bytes(new).is_some() && cap_bytes(old).is_none() {
        return (reset_state(state, today), was_capped);
    }
    if !was_capped {
        return (
            Value::Object(state.as_object().cloned().unwrap_or_default()),
            false,
        );
    }
    let limit = threshold_bytes(new);
    let used = state.get("used_bytes").and_then(Value::as_i64).unwrap_or(0);
    if limit.is_none_or(|lim| used < lim) {
        let mut out = state.as_object().cloned().unwrap_or_default();
        out.remove("capped_at");
        out.remove("cap_reason");
        return (Value::Object(out), true);
    }
    let changed = ["cap_gb", "cap_threshold_pct", "reset_day", "name"]
        .iter()
        .any(|k| old.get(*k) != new.get(*k));
    if changed {
        let mut out = state.as_object().cloned().unwrap_or_default();
        out.insert("cap_reason".to_owned(), json!(cap_reason(new, today)));
        return (Value::Object(out), false);
    }
    (
        Value::Object(state.as_object().cloned().unwrap_or_default()),
        false,
    )
}

fn is_capped(state: &Value) -> bool {
    crate::s6a_support::truthy(state.get("capped_at"))
}

fn is_capped_map(map: &Map<String, Value>) -> bool {
    crate::s6a_support::truthy(map.get("capped_at"))
}

fn utc_from_unix(now: f64) -> DateTime<Utc> {
    let secs = now.floor() as i64;
    let nanos = ((now - now.floor()) * 1e9).clamp(0.0, 999_999_999.0) as u32;
    DateTime::from_timestamp(secs, nanos).unwrap_or_else(Utc::now)
}

fn iso_utc_secs(now: f64) -> String {
    utc_from_unix(now).to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    // Multicast (ff00::/8) and 3.x egress._TRANSLATION_PREFIXES:
    // 64:ff9b::/96, 64:ff9b:1::/48, 2002::/16, fec0::/10.
    if v6.is_multicast()
        || segs[0] == 0x2002
        || (segs[0] & 0xffc0) == 0xfec0
        || (segs[0] == 0x0064
            && segs[1] == 0xff9b
            && ((segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0) || segs[2] == 1))
    {
        return false;
    }
    // Python 3.15 ipaddress._IPv6Constants._private_networks_exceptions (all inside 2001::/23):
    // 2001:1::1/128, 2001:1::2/128, 2001:3::/32, 2001:4:112::/48, 2001:20::/28, 2001:30::/28.
    let is_exception = segs[0] == 0x2001
        && ((segs[1] == 1
            && segs[2] == 0
            && segs[3] == 0
            && segs[4] == 0
            && segs[5] == 0
            && segs[6] == 0
            && matches!(segs[7], 1 | 2))
            || segs[1] == 3
            || (segs[1] == 4 && segs[2] == 0x0112)
            || (segs[1] & 0xfff0) == 0x0020
            || (segs[1] & 0xfff0) == 0x0030);
    if is_exception {
        return true;
    }
    // Python 3.15 ipaddress._IPv6Constants._private_networks:
    // ::1/128, ::/128, ::ffff:0.0.0.0/96, 64:ff9b:1::/48, 100::/64,
    // 2001::/23, 2001:db8::/32, 2002::/16, 3fff::/20, fc00::/7, fe80::/10.
    let is_private = v6.is_loopback()
        || v6.is_unspecified()
        || v6.to_ipv4_mapped().is_some()
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
        || (segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0)
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80;
    !is_private
}

/// Public exit IP matching `app/egress.py:public_ip`.
fn public_exit_ip(value: Option<&Value>) -> Option<String> {
    if let Some(v4) = crate::fleet_bridge::public_ipv4(value) {
        return Some(v4);
    }
    let text = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let IpAddr::V6(v6) = text.parse::<IpAddr>().ok()? else {
        return None;
    };
    if v6.to_ipv4_mapped().is_some() {
        return None;
    }
    let bits = u128::from(v6);
    if bits >> 32 == 0 && bits > 1 {
        return None;
    }
    is_public_ipv6(v6).then(|| v6.to_string())
}

fn json_int_nonneg(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if v.is_boolean() {
        return None;
    }
    v.as_i64().filter(|&n| n >= 0)
}

/// Fold one heartbeat's tunnel counters into a proxy's state (`app/proxies.py:account`).
///
/// Returns `(new_state, crossed)` where `crossed` is true only on the heartbeat that
/// transitions the proxy from uncapped to capped.
pub fn account(
    state: &Value,
    definition: &Value,
    worker_id: i64,
    entries: &[Value],
    now: f64,
) -> (Value, bool) {
    let mut out = state.as_object().cloned().unwrap_or_default();
    let mut counters = out
        .get("counters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut used = out.get("used_bytes").and_then(Value::as_i64).unwrap_or(0);

    for entry in entries {
        let tid = entry
            .get("tunnel_container_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(rx) = json_int_nonneg(entry.get("net_rx_bytes")) else {
            continue;
        };
        let Some(tx) = json_int_nonneg(entry.get("net_tx_bytes")) else {
            continue;
        };
        if tid.is_empty() {
            continue;
        }
        let started = entry
            .get("tunnel_started_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        let key = format!("{worker_id}:{tid}");
        let prev = counters.get(&key).and_then(Value::as_array);
        let prev_rx = prev
            .and_then(|a| a.first())
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));
        let prev_tx = prev
            .and_then(|a| a.get(1))
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));
        let prev_started = prev
            .and_then(|a| a.get(3))
            .and_then(Value::as_str)
            .unwrap_or("");

        used = used.saturating_add(cap_delta(prev_rx, prev_started, rx, started));
        used = used.saturating_add(cap_delta(prev_tx, prev_started, tx, started));
        counters.insert(key, json!([rx, tx, now, started]));

        if let Some(exit_ip) = public_exit_ip(entry.get("exit_ip")) {
            out.insert("last_exit_ip".to_owned(), json!(exit_ip));
            let country = entry
                .get("exit_country")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| json!(s))
                .unwrap_or(Value::Null);
            out.insert("last_country".to_owned(), country);
            out.insert("last_checked_at".to_owned(), json!(iso_utc_secs(now)));
        }
    }

    counters.retain(|_, v| {
        v.as_array()
            .and_then(|a| a.get(2))
            .and_then(Value::as_f64)
            .is_some_and(|ts| now - ts < BASELINE_KEEP_SECONDS)
    });
    out.insert("counters".to_owned(), Value::Object(counters));
    out.insert("used_bytes".to_owned(), json!(used));

    let crossed =
        threshold_bytes(definition).is_some_and(|limit| !is_capped_map(&out) && used >= limit);
    if crossed {
        let dt = utc_from_unix(now);
        out.insert(
            "capped_at".to_owned(),
            json!(dt.to_rfc3339_opts(SecondsFormat::Secs, false)),
        );
        out.insert(
            "cap_reason".to_owned(),
            json!(cap_reason(definition, dt.date_naive())),
        );
    }

    (Value::Object(out), crossed)
}

/// Whether the copy itself runs, whatever its tunnel does.
pub(crate) fn earner_running(entry: &Value) -> bool {
    matches!(
        entry.get("status").and_then(Value::as_str),
        Some("running" | "restarting")
    )
}

fn entry_running(entry: &Value) -> bool {
    earner_running(entry)
        || matches!(
            entry.get("tunnel_status").and_then(Value::as_str),
            Some("running" | "restarting")
        )
}

// ---------------------------------------------------------------------------
// Localized cap messages (`app/main.py:_proxy_cap_message`)
// ---------------------------------------------------------------------------

fn owner_locale(store: &ServerStore) -> &'static str {
    let raw = store.get_background_locale().ok().flatten();
    raw.as_deref()
        .and_then(|code| cashpilot_i18n::supported(code.trim()))
        .unwrap_or("en")
}

/// Format the bell / alert / push body for a capped proxy in `locale`, using an
/// already-borrowed SQLite connection (safe to call inside `store.with_connection`).
pub fn format_cap_message_conn(
    store: &ServerStore,
    conn: &rusqlite::Connection,
    proxy_id: i64,
    cap_reason: Option<&str>,
    locale: &str,
) -> String {
    let reason = cap_reason
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| tr(locale, "alert.proxy_cap.reason", Value::Null));
    let unstopped = unstopped_copies(store, proxy_id);
    if unstopped.is_empty() {
        return tr(
            locale,
            "alert.proxy_cap.stopped",
            json!({ "reason": reason }),
        );
    }
    let names: HashMap<i64, String> = conn
        .prepare("SELECT id, name FROM workers")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect()
        })
        .unwrap_or_default();
    let still = unstopped
        .into_iter()
        .map(|(wid, slug)| {
            let worker = names
                .get(&wid)
                .filter(|n| !n.is_empty())
                .cloned()
                .unwrap_or_else(|| tr(locale, "alert.proxy_cap.worker", json!({ "id": wid })));
            tr(
                locale,
                "alert.proxy_cap.on",
                json!({ "slug": slug, "worker": worker }),
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    tr(
        locale,
        "alert.proxy_cap.unstopped",
        json!({ "reason": reason, "still": still }),
    )
}

/// Format the bell / alert / push body for a capped proxy in `locale`.
pub fn format_cap_message(
    store: &ServerStore,
    proxy_id: i64,
    cap_reason: Option<&str>,
    locale: &str,
) -> String {
    store.with_connection(|conn| format_cap_message_conn(store, conn, proxy_id, cap_reason, locale))
}

// ---------------------------------------------------------------------------
// Heartbeat accounting & cap enforcement (`app/main.py:_account_proxy_traffic`)
// ---------------------------------------------------------------------------

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Account one heartbeat's proxied tunnel traffic and enforce caps in the background.
///
/// Updates `proxies.state` synchronously inside a single `BEGIN IMMEDIATE` transaction
/// (without taking the proxy lock, which a waiting routed deploy may hold), and spawns
/// background stop tasks for any running copies of capped proxies so slow or offline
/// workers never block heartbeats.
pub(crate) async fn account_heartbeat(
    store: Arc<ServerStore>,
    fleet_key: Option<cashpilot_config::secrets::Secret>,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    worker_id: i64,
    proxied: &[Value],
) {
    if proxied.is_empty() {
        return;
    }
    let mut by_proxy: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    for entry in proxied {
        if entry.is_object()
            && let Some(pid) = entry.get("proxy_id").and_then(Value::as_i64)
        {
            by_proxy.entry(pid).or_default().push(entry.clone());
        }
    }
    if by_proxy.is_empty() {
        return;
    }

    // Only traffic of copies recorded on this worker counts (`app/main.py:10845-10848`).
    let recorded: HashSet<(i64, String)> = match store.with_connection(|c| {
        let mut stmt =
            c.prepare("SELECT proxy_id, slug FROM proxied_copies WHERE worker_id = ?1")?;
        let rows = stmt.query_map([worker_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()
    }) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("Could not read recorded proxied copies for worker {worker_id}: {err}");
            return;
        }
    };

    let now = now_unix_f64();

    for (proxy_id, items) in by_proxy {
        let counted: Vec<Value> = items
            .iter()
            .filter(|e| recorded.contains(&(proxy_id, crate::s6a_support::container_slug(e))))
            .cloned()
            .collect();

        // Single BEGIN IMMEDIATE transaction serializes with edits, resets, and other
        // heartbeats without waiting behind a routed deploy holding the proxy lock.
        let accounted: Option<(Value, Value, bool)> = {
            let res = store.with_connection_mut(|c| -> rusqlite::Result<Option<(Value, Value, bool)>> {
                let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let row: Option<(String, String)> = tx
                    .query_row(
                        "SELECT definition_encrypted, COALESCE(state, '{}') FROM proxies WHERE id = ?1",
                        [proxy_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((def_enc, state_raw)) = row else {
                    tx.commit()?;
                    return Ok(None);
                };
                let Ok(def_plain) = store.fernet().decrypt_value(&def_enc) else {
                    tx.commit()?;
                    return Ok(None);
                };
                let Ok(definition) = serde_json::from_str::<Value>(&def_plain) else {
                    tx.commit()?;
                    return Ok(None);
                };
                if !definition.is_object() {
                    tx.commit()?;
                    return Ok(None);
                }
                let state = serde_json::from_str::<Value>(&state_raw)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                let (new_state, crossed) = account(&state, &definition, worker_id, &counted, now);
                tx.execute(
                    "UPDATE proxies SET state = ?1 WHERE id = ?2",
                    params![new_state.to_string(), proxy_id],
                )?;
                tx.commit()?;
                Ok(Some((definition, new_state, crossed)))
            });
            match res {
                Ok(v) => v,
                Err(err) => {
                    eprintln!(
                        "Could not count proxy traffic for proxy {proxy_id} on worker {worker_id}: {err}"
                    );
                    None
                }
            }
        };

        let Some((definition, new_state, crossed)) = accounted else {
            continue;
        };

        if !is_capped(&new_state) {
            clear_unstopped(&store, proxy_id);
            continue;
        }
        if crossed {
            clear_unstopped(&store, proxy_id);
        }

        let mut targets: BTreeSet<(i64, String)> = items
            .iter()
            .filter(|e| entry_running(e))
            .map(|e| (worker_id, crate::s6a_support::container_slug(e)))
            .filter(|(_, slug)| !slug.is_empty())
            .collect();

        if crossed {
            match store.with_connection(|c| {
                let mut stmt = c.prepare(
                    "SELECT worker_id, slug FROM proxied_copies WHERE proxy_id = ?1 ORDER BY worker_id, slug",
                )?;
                let rows = stmt.query_map([proxy_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            }) {
                Ok(all_copies) => {
                    for (wid, slug) in all_copies {
                        if !slug.is_empty() {
                            targets.insert((wid, slug));
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Could not list recorded copies for capped proxy {proxy_id}: {err}");
                }
            }
        }

        let sk = store_key(&store);
        let guarded: Vec<(i64, String, CapStopGuard)> = {
            let mut set = cap_stopping().lock().unwrap_or_else(|e| e.into_inner());
            targets
                .into_iter()
                .filter_map(|(wid, slug)| {
                    let key = (sk.clone(), proxy_id, wid, slug.clone());
                    if set.insert(key.clone()) {
                        Some((wid, slug, CapStopGuard(key)))
                    } else {
                        None
                    }
                })
                .collect()
        };

        if !guarded.is_empty() || crossed {
            let store_c = store.clone();
            let fleet_key_c = fleet_key.clone();
            let fleet_c = fleet.clone();
            tokio::spawn(async move {
                stop_capped_proxy(
                    store_c,
                    fleet_key_c,
                    fleet_c,
                    proxy_id,
                    definition,
                    new_state,
                    guarded,
                )
                .await;
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Stop enforcement & alert/push (`app/main.py:_stop_capped_proxy`)
// ---------------------------------------------------------------------------

fn is_gone_404(err: &ApiError, slug: &str, pid: i64, owner_lang: &str) -> bool {
    if err.status != StatusCode::NOT_FOUND {
        return false;
    }
    let detail = err
        .detail
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| err.detail.to_string());
    for lang in ["en", owner_lang] {
        let no_copy = tr(
            lang,
            "err.proxy_tunnel.no_proxied_copy_through_proxy",
            json!({ "slug": slug, "proxy_id": pid }),
        );
        let no_worker = tr(lang, "api.worker_not_found", Value::Null);
        if (!no_copy.is_empty() && detail.contains(&no_copy))
            || (!no_worker.is_empty() && detail.contains(&no_worker))
        {
            return true;
        }
    }
    false
}

fn error_detail_text(err: &ApiError) -> String {
    err.detail
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| err.detail.to_string())
}

async fn restart_copy_after_lift(
    store: &ServerStore,
    fleet_key: Option<&cashpilot_config::secrets::Secret>,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
    fresh: &Proxy,
    wid: i64,
    slug: &str,
) -> Result<(), ApiError> {
    let features = load_worker(store, wid)
        .map(|w| w.features())
        .unwrap_or_default();
    if fresh.definition["kind"] == "wireguard" && !features.iter().any(|s| s == "proxy_wireguard") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr("en", "api.worker_too_old_wireguard", Value::Null),
        ));
    }
    let body = json!({
        "proxy": fresh.spec(),
        "expected_container": Value::Null,
        "unless_tripped": true,
    });
    let path = format!("/api/proxied/{slug}/{}/start", fresh.id);
    let res = match proxy_to_worker(
        store,
        fleet_key,
        wid,
        Method::POST,
        &format!("{path}-checked"),
        None,
        Some(&body),
        None,
        "en",
        Duration::from_secs(90),
    )
    .await
    {
        Err(e)
            if e.status == StatusCode::METHOD_NOT_ALLOWED
                || (e.status == StatusCode::NOT_FOUND
                    && e.detail == crate::worker_proxy::worker_failure_text(404)) =>
        {
            proxy_to_worker(
                store,
                fleet_key,
                wid,
                Method::POST,
                &path,
                None,
                Some(&json!({ "proxy": body["proxy"] })),
                None,
                "en",
                Duration::from_secs(90),
            )
            .await
            .map_err(|e| fresh.mask(e))
        }
        other => other.map_err(|e| fresh.mask(e)),
    };
    match res {
        Ok(_) => {
            if let Some(f) = fleet {
                f.clear_proxy_start_needs_approval(fresh.id, wid, slug);
            }
            Ok(())
        }
        Err(e) => {
            if e.status == StatusCode::CONFLICT
                && matches!(
                    e.error_code(),
                    Some("deploy_target_changed" | "confirm_proxy_start_targets")
                )
                && let Some(f) = fleet
            {
                f.record_proxy_start_needs_approval(fresh.id, wid, slug);
            }
            Err(e)
        }
    }
}

fn set_cap_mark(
    store: &ServerStore,
    pid: i64,
    wid: i64,
    slug: &str,
    stopped: bool,
) -> rusqlite::Result<()> {
    store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET stopped_by_cap = ?4
             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
            params![pid, wid, slug, stopped],
        )
        .map(|_| ())
    })
}

/// Whether a copy counts as stopped by the cap before its worker is asked to stop it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapMark {
    /// Set by this stop.
    New,
    /// Left by an earlier stop.
    Earlier,
    None,
}

/// Before a cap stop: mark a copy its worker last reported running as stopped by the cap, so
/// a lost answer or a restart of the server cannot leave it stopped with no reason on record.
/// The caller takes a `New` mark back when this stop did not stop the copy. A copy the owner
/// stopped after that report is not marked.
fn mark_before_stop(
    store: &ServerStore,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
    pid: i64,
    wid: i64,
    slug: &str,
) -> rusqlite::Result<CapMark> {
    store.with_connection_mut(|c| {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<f64>, bool)> = tx
            .query_row(
                "SELECT COALESCE(w.system_info, '{}'),
                        CAST(strftime('%s', w.last_heartbeat) AS REAL), pc.stopped_by_cap
                 FROM proxied_copies pc JOIN workers w ON w.id = pc.worker_id
                 WHERE pc.proxy_id = ?1 AND pc.worker_id = ?2 AND pc.slug = ?3",
                params![pid, wid, slug],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((info, reported_at, marked)) = row else {
            return Ok(CapMark::None);
        };
        if marked {
            return Ok(CapMark::Earlier);
        }
        let info = crate::placement::decode_info_lossy(Some(&info));
        let reported_running = info["proxied"].as_array().is_some_and(|entries| {
            entries.iter().any(|e| {
                e["proxy_id"].as_i64() == Some(pid)
                    && crate::s6a_support::container_slug(e) == slug
                    && earner_running(e)
            })
        });
        // An owner Stop is recorded under the copy's own key, or 1 for a routed service.
        let owner_stopped = fleet.is_some_and(|f| {
            [
                1,
                cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY + pid,
            ]
            .into_iter()
            .filter_map(|instance| f.owner_stopped_at(slug, wid, instance))
            .any(|at| reported_at.is_none_or(|reported| at >= reported))
        });
        if !reported_running || owner_stopped {
            return Ok(CapMark::None);
        }
        tx.execute(
            "UPDATE proxied_copies SET stopped_by_cap = 1
             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
            params![pid, wid, slug],
        )?;
        tx.commit()?;
        Ok(CapMark::New)
    })
}

/// After a cap stop that stopped the copy, or may have: keep it marked while the limit holds,
/// or start it again when the limit was lifted meanwhile. Returns whether it was lifted.
async fn settle_stopped_copy(
    store: &ServerStore,
    fleet_key: Option<&cashpilot_config::secrets::Secret>,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
    pid: i64,
    wid: i64,
    slug: &str,
) -> bool {
    // Re-check `capped_at` and `removing_since` and mark `stopped_by_cap = 1`
    // atomically inside one `BEGIN IMMEDIATE` transaction (preserving lock order #2 -> #5).
    let fresh_if_lifted: Option<Proxy> =
        match store.with_connection_mut(|c| -> rusqlite::Result<Option<Proxy>> {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT definition_encrypted, COALESCE(state, '{}') FROM proxies WHERE id = ?1",
                    [pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((def_enc, state_raw)) = row else {
                tx.commit()?;
                return Ok(None);
            };
            let fresh_state = serde_json::from_str::<Value>(&state_raw)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            if is_capped(&fresh_state) {
                tx.execute(
                    "UPDATE proxied_copies SET stopped_by_cap = 1
                                 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                    params![pid, wid, slug],
                )?;
                tx.commit()?;
                return Ok(None);
            }
            let removing: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM proxied_copies
                             WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3
                               AND removing_since IS NOT NULL)",
                params![pid, wid, slug],
                |r| r.get(0),
            )?;
            if removing {
                // Keep stopped_by_cap = 1 so if the worker refuses the removal
                // and clears removing_since, the next heartbeat restarts it.
                // While removing_since is set, every restart path skips it.
                tx.execute(
                    "UPDATE proxied_copies SET stopped_by_cap = 1
                                 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                    params![pid, wid, slug],
                )?;
                tx.commit()?;
                return Ok(None);
            }
            tx.commit()?;
            let fresh_def = store
                .fernet()
                .decrypt_value(&def_enc)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .filter(Value::is_object);
            Ok(fresh_def.map(|d| Proxy {
                id: pid,
                definition: d,
                state: fresh_state,
            }))
        }) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("Could not update cap state for {slug} on proxy {pid}: {err}");
                None
            }
        };

    let lifted = fresh_if_lifted.is_some();
    if let Some(fresh) = fresh_if_lifted {
        match restart_copy_after_lift(store, fleet_key, fleet, &fresh, wid, slug).await {
            Ok(()) => {
                // It runs again, whichever stop left the mark.
                if let Err(err) = set_cap_mark(store, pid, wid, slug, false) {
                    eprintln!("Could not clear the cap mark of {slug} on proxy {pid}: {err}");
                }
            }
            Err(e)
                if e.status == StatusCode::CONFLICT && e.error_code() == Some("tunnel_tripped") =>
            {
                if let Err(err) = set_cap_mark(store, pid, wid, slug, false) {
                    eprintln!(
                        "Could not clear cap mark after tunnel trip for {slug} on proxy {pid}: {err}"
                    );
                }
                eprintln!(
                    "Left {slug} through proxy {pid} stopped after the cap: its tunnel watchdog stopped it, so it waits for Start"
                );
            }
            Err(e) => {
                if let Err(err) = set_cap_mark(store, pid, wid, slug, true) {
                    eprintln!(
                        "Could not keep cap mark after failed restart for {slug} on proxy {pid}: {err}"
                    );
                }
                eprintln!(
                    "Could not start {slug} again through proxy {pid}: {}",
                    error_detail_text(&e)
                );
            }
        }
    }
    lifted
}

async fn stop_capped_proxy(
    store: Arc<ServerStore>,
    fleet_key: Option<cashpilot_config::secrets::Secret>,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    pid: i64,
    definition: Value,
    state: Value,
    guarded: Vec<(i64, String, CapStopGuard)>,
) {
    let lang = owner_locale(&store);
    let proxy_masker = Proxy {
        id: pid,
        definition: definition.clone(),
        state: state.clone(),
    };

    // Keep all stop guards alive until every target in this batch finishes, matching 3.x finally.
    let mut guards = Vec::with_capacity(guarded.len());
    let mut targets = Vec::with_capacity(guarded.len());
    for (wid, slug, guard) in guarded {
        targets.push((wid, slug));
        guards.push(guard);
    }

    for (wid, slug) in targets {
        if crate::worker_proxy::validate_slug(&slug, lang).is_err() {
            continue;
        }
        // Per-copy lock (#5): never acquire proxy lock (#2) inside this scope.
        let _copy_lock = crate::action_routes::routed::copy_lock(pid, wid, &slug).await;
        let sent = CapStopSent::new(&store, pid, wid, &slug);
        let mark = match mark_before_stop(&store, fleet.as_ref(), pid, wid, &slug) {
            Ok(mark) => mark,
            Err(err) => {
                // Not stopped without its reason on record; the next report tries again.
                record_unstopped(&store, pid, wid, &slug, "Internal Server Error");
                eprintln!("Could not save the cap stop of {slug} on proxy {pid}: {err}");
                continue;
            }
        };
        let unmark = || {
            if mark == CapMark::New
                && let Err(err) = set_cap_mark(&store, pid, wid, &slug, false)
            {
                eprintln!("Could not clear the cap mark of {slug} on proxy {pid}: {err}");
            }
        };
        let stop_path = format!("/api/proxied/{slug}/{pid}/stop");
        let result = proxy_to_worker(
            &store,
            fleet_key.as_ref(),
            wid,
            Method::POST,
            &stop_path,
            None,
            None,
            None,
            lang,
            Duration::from_secs(60),
        )
        .await;
        // From here a release waits for the copy lock instead of leaving the copy to us, so a
        // limit lifted before this line is seen below and one lifted after it by the release.
        drop(sent);
        match result {
            Ok(answer) => {
                remove_unstopped(&store, pid, wid, &slug);
                if answer.get("durable") == Some(&Value::Bool(false)) {
                    let warn = answer.get("warning").and_then(Value::as_str).unwrap_or("");
                    eprintln!("Stopped {slug} at proxy {pid}'s cap: {warn}");
                }
                // An older worker does not say `was_running`; treat absent as running.
                // A copy marked earlier is down because of the limit, so it goes on below.
                if answer.get("was_running") == Some(&Value::Bool(false))
                    && mark != CapMark::Earlier
                {
                    unmark();
                    continue;
                }
                settle_stopped_copy(&store, fleet_key.as_ref(), fleet.as_ref(), pid, wid, &slug)
                    .await;
            }
            Err(raw_err) => {
                // Check for 404 gone BEFORE masking secrets, so a login word like "proxy"
                // cannot rewrite the gone text and falsely mark the copy as unstopped.
                if is_gone_404(&raw_err, &slug, pid, lang) {
                    unmark();
                    remove_unstopped(&store, pid, wid, &slug);
                    continue;
                }
                // Never sent or refused: nothing was stopped. Without an answer, or after an
                // error halfway, the copy may be down because of the cap, so its mark stays.
                let maybe_stopped = raw_err.outcome_unknown || raw_err.worker_failed();
                if !maybe_stopped {
                    unmark();
                }
                let err = proxy_masker.mask(raw_err);
                let detail = error_detail_text(&err);
                record_unstopped(&store, pid, wid, &slug, &detail);
                eprintln!("Could not stop {slug} at proxy {pid}'s cap: {detail}");
                if (mark == CapMark::Earlier || (maybe_stopped && mark == CapMark::New))
                    && settle_stopped_copy(
                        &store,
                        fleet_key.as_ref(),
                        fleet.as_ref(),
                        pid,
                        wid,
                        &slug,
                    )
                    .await
                {
                    remove_unstopped(&store, pid, wid, &slug);
                }
            }
        }
    }

    drop(guards);

    let message = format_cap_message(
        &store,
        pid,
        state.get("cap_reason").and_then(Value::as_str),
        lang,
    );
    let subject = pid.to_string();
    match store.record_alert("proxy_cap", &subject, &message, None, None) {
        Ok(Some(alert_id)) => {
            let name = definition
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| tr(lang, "alert.proxy_cap.proxy", json!({ "id": pid })));
            let title = tr(lang, "alert.title.proxy_cap", json!({ "name": name }));
            let store_c = store.clone();
            tokio::spawn(async move {
                push_cap_alert(&store_c, &subject, alert_id, &title, &message).await;
            });
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("Could not record proxy_cap alert for proxy {pid}: {err}");
        }
    }
}

// ---------------------------------------------------------------------------
// Out-of-band push delivery (`app/main.py:_push_alert`)
// ---------------------------------------------------------------------------

async fn push_cap_alert(
    store: &ServerStore,
    subject: &str,
    alert_id: i64,
    title: &str,
    message: &str,
) {
    let read = |key: &str| std::env::var(key).unwrap_or_default().trim().to_owned();
    let ntfy = read("CASHPILOT_NTFY_URL");
    let webhook = read("CASHPILOT_WEBHOOK_URL");
    let token = read("CASHPILOT_TELEGRAM_BOT_TOKEN");
    let chat = read("CASHPILOT_TELEGRAM_CHAT_ID");
    let channels = Channels {
        ntfy: !ntfy.is_empty(),
        webhook: !webhook.is_empty(),
        telegram: !token.is_empty() && !chat.is_empty(),
    };
    let prefs = match store.get_config(CONFIG_KEY) {
        Ok(raw) => Preferences::load(raw.as_deref()),
        Err(_) => {
            let _ = store
                .with_connection(|c| c.execute("DELETE FROM alerts WHERE id = ?1", [alert_id]));
            return;
        }
    };
    let local = crate::net_earnings_routes::obligations_now(store, Utc::now()).and_then(|now| {
        LocalTime::new(
            now.weekday().to_monday_zero_offset() as u8,
            now.hour() as u8,
            now.minute() as u8,
        )
    });
    let masks = DeviceMasks::from_catalog(load_catalog().services().iter().map(|s| s.data()), None);
    let alert = Alert {
        kind: "proxy_cap",
        subject,
        title,
        message,
    };
    let plan = prefs.plan(alert, local, None, channels, &masks);
    let delivered = if plan.payloads().is_empty() {
        0
    } else {
        let Ok(builder) = crate::worker_proxy::outbound_client_builder() else {
            eprintln!("Proxy cap alert HTTP client could not be configured for proxy {subject}");
            if plan.row_action(0) == RowAction::Release {
                let _ = store
                    .with_connection(|c| c.execute("DELETE FROM alerts WHERE id = ?1", [alert_id]));
            }
            return;
        };
        let Ok(client) = builder
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
        else {
            eprintln!("Proxy cap alert HTTP client could not be built for proxy {subject}");
            if plan.row_action(0) == RowAction::Release {
                let _ = store
                    .with_connection(|c| c.execute("DELETE FROM alerts WHERE id = ?1", [alert_id]));
            }
            return;
        };
        let mut count = 0usize;
        for payload in plan.payloads() {
            let (target, req) = match payload {
                Payload::Ntfy { title, body } => (
                    "ntfy",
                    client
                        .post(&ntfy)
                        .header(
                            "Title",
                            cashpilot_server_jobs::notify::encode_ntfy_title(title),
                        )
                        .body(body.clone()),
                ),
                Payload::Webhook(body) => ("webhook", client.post(&webhook).json(body)),
                Payload::Telegram(body) => {
                    let mut data = body.clone();
                    data["chat_id"] = json!(chat);
                    (
                        "telegram",
                        client
                            .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
                            .json(&data),
                    )
                }
            };
            if let Ok(resp) = req.send().await
                && resp.status().is_success()
                && resp.bytes().await.is_ok()
            {
                count += 1;
            } else {
                eprintln!("Proxy cap alert delivery to {target} failed for proxy {subject}");
            }
        }
        count
    };

    if plan.row_action(delivered) == RowAction::Release {
        let _ =
            store.with_connection(|c| c.execute("DELETE FROM alerts WHERE id = ?1", [alert_id]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_copy_reported_running_and_not_stopped_by_the_owner_is_marked_before_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let info = json!({"proxied": [
            {"proxy_id": 5, "slug": "earnfm", "status": "running", "tunnel_status": "running"},
            {"proxy_id": 5, "slug": "pawns", "status": "exited", "tunnel_status": "running"},
        ]});
        store
            .with_connection(|c| -> rusqlite::Result<()> {
                c.execute(
                    "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info)
                     VALUES (3, 'box', 'http://192.0.2.1:1', 'cid', 'online', '2026-01-02 03:04:05', ?1)",
                    [info.to_string()],
                )?;
                c.execute(
                    "INSERT INTO proxies (id, definition_encrypted, state) VALUES (5, 'x', '{}')",
                    [],
                )?;
                for slug in ["earnfm", "pawns"] {
                    c.execute(
                        "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged)
                         VALUES (5, 3, ?1, '[]')",
                        [slug],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        let reported = 1_767_323_045.0; // 2026-01-02 03:04:05 UTC
        let fleet = cashpilot_server_jobs::FleetHealthState::default();
        let copy = cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY + 5;
        let mark = |slug: &str| mark_before_stop(&store, Some(&fleet), 5, 3, slug).unwrap();

        assert_eq!(mark("pawns"), CapMark::None, "its own status is exited");
        fleet.record_owner_stop("earnfm", 3, copy, reported + 1.0);
        assert_eq!(
            mark("earnfm"),
            CapMark::None,
            "the owner stopped it after the report"
        );
        fleet.record_owner_stop("earnfm", 3, copy, reported - 1.0);
        assert_eq!(
            mark("earnfm"),
            CapMark::New,
            "the report is newer than the owner's stop"
        );
        assert_eq!(mark("earnfm"), CapMark::Earlier);
    }
}
