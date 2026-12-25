//! Job: `WindowedSignals` — evaluate windowed log signals (`window_hours > 0`)
//! and container health probes (`docker.health_probe`) for every running copy,
//! populate live `_windowed_hints`, and auto-restart CashPilot-managed copies
//! on `restart: true` hits with 6-hour cooldown and owner-stop protection.
//!
//! Port of `app/main.py:_check_windowed_signals` (`:3096-3535`),
//! `app/producer_state.py:186-239`, and `app/health_probe.py:88-186`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cashpilot_scheduler::Outcome;
use cashpilot_store_server::WorkerFullRow;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ServerJobs;
use crate::fleet_state::{
    AUTO_RESTART_COOLDOWN_SECS, CopyKey, PROBE_STALE_SECONDS, ProbeCheckMap, ProbeCopyState,
};
use crate::jobs::health_check::{WorkerStatus, collect_worker_statuses, entry_slug};

/// Key offset separating proxied copies from service copies (`main.py:3433`).
pub const PROXIED_COPY_KEY: i64 = 1000;
/// Read timeout declared in `health_probe.py:READ_TIMEOUT = 15`.
const PROBE_READ_TIMEOUT: i64 = 15;
/// Worker HTTP timeout for `/api/health-probes` (`main.py:3188`, 60 s).
const HEALTH_PROBES_TIMEOUT: Duration = Duration::from_secs(60);
/// Worker HTTP timeout for filtered log reads (`main.py:3341`, 120 s).
const WINDOWED_LOGS_TIMEOUT: Duration = Duration::from_secs(120);
/// Why a probe went unread when the worker's catalog differs (`main.py:3121`).
pub const PROBE_OTHER_VERSION: &str = "the worker runs another version of CashPilotClub";

pub type WorkerJsonFuture = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
/// Returns `Ok(())` on success, or `Err(status_code)` (e.g. `504` on gateway timeout).
pub type WorkerRestartFuture = Pin<Box<dyn Future<Output = Result<(), u16>> + Send>>;

/// Outcome of a cap-triggered proxied-copy start (`app/main.py:_start_proxied_copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxiedStartError {
    /// Worker refused with 409 `tunnel_tripped` while the tunnel watchdog holds the copy.
    TunnelTripped,
    /// Worker refused with 409 `deploy_target_changed` or `confirm_proxy_start_targets`.
    NeedsApproval,
    /// Any other HTTP/transport failure (worker unreachable, timeout, etc.).
    Other(u16),
}

pub type WorkerProxiedStartFuture =
    Pin<Box<dyn Future<Output = Result<(), ProxiedStartError>> + Send>>;

/// Server-to-worker HTTP bridge bound by `cashpilot-server` (or mocked in unit tests).
pub trait WorkerCaller: Send + Sync {
    fn get_json(
        &self,
        worker_id: i64,
        path: String,
        query: Vec<(String, String)>,
        timeout: Duration,
    ) -> WorkerJsonFuture;

    fn restart_copy(
        &self,
        worker_id: i64,
        slug: String,
        instance: i64,
        proxy_id: Option<i64>,
    ) -> WorkerRestartFuture;

    fn start_proxied_copy(
        &self,
        _worker_id: i64,
        _slug: String,
        _proxy_id: i64,
        _proxy_definition: Value,
    ) -> WorkerProxiedStartFuture {
        Box::pin(async { Err(ProxiedStartError::Other(501)) })
    }
}

/// Port of `app/producer_state.py:is_windowed`.
pub fn is_windowed(signal: &Value) -> bool {
    signal
        .get("window_hours")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .is_some_and(|h| h.is_finite() && h > 0.0)
}

/// Port of `app/producer_state.py:window_filter`.
pub fn window_filter(signal: &Value) -> String {
    let pattern = signal
        .get("pattern")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut parts = vec![format!("(?:{pattern})")];
    if let Some(unless) = signal
        .get("unless")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("(?:{unless})"));
    }
    format!("(?i){}", parts.join("|"))
}

/// Port of `app/producer_state.py:windowed_hit`.
pub fn windowed_hit(lines: &str, signal: &Value) -> bool {
    if lines.is_empty() {
        return false;
    }
    let Some(pat_str) = signal
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Ok(pattern) = Regex::new(&format!("(?i){pat_str}")) else {
        return false;
    };
    let needed = signal
        .get("min_matches")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .max(1) as usize;
    let matches = lines.lines().filter(|line| pattern.is_match(line)).count();
    if matches < needed {
        return false;
    }
    if let Some(unless) = signal
        .get("unless")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let Ok(compiled) = Regex::new(&format!("(?i){unless}")) else {
            return false;
        };
        if compiled.is_match(lines) {
            return false;
        }
    }
    true
}

/// Port of `app/health_probe.py:spec_errors`.
pub fn probe_spec_valid(spec: &Value) -> bool {
    let Some(obj) = spec.as_object() else {
        return false;
    };
    let Some(cmd) = obj.get("command").and_then(Value::as_array) else {
        return false;
    };
    if cmd.len() <= 2 || !cmd.iter().all(Value::is_string) {
        return false;
    }
    let c0 = cmd[0].as_str().unwrap_or_default();
    let c1 = cmd[1].as_str().unwrap_or_default();
    if c0 != "timeout" || !c1.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(secs) = c1.parse::<i64>() else {
        return false;
    };
    if secs <= 0 || secs >= PROBE_READ_TIMEOUT {
        return false;
    }
    let Some(checks) = obj.get("checks").and_then(Value::as_array) else {
        return false;
    };
    if checks.is_empty() {
        return false;
    }
    for check in checks {
        let Some(cobj) = check.as_object() else {
            return false;
        };
        for field in ["pattern", "items", "answered"] {
            match cobj.get(field) {
                None | Some(Value::Null) if field != "pattern" => continue,
                Some(Value::String(s)) if !s.is_empty() && Regex::new(s).is_ok() => {}
                _ => return false,
            }
        }
        if !cobj
            .get("means")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return false;
        }
        if let Some(mm) = cobj.get("min_matches")
            && !mm.as_i64().is_some_and(|n| n >= 1)
        {
            return false;
        }
    }
    true
}

/// Python's float `repr` matching `worker-api/src/observations.rs:PythonFloats`:
/// shortest round-trip digits, fixed notation for `-4 < point <= 16`, otherwise
/// exponent with sign and at least two digits (`1e-05`, `1e+16`).
fn write_python_f64(out: &mut String, value: f64) {
    use std::fmt::Write;
    let shortest = format!("{value:e}");
    let (mantissa, exponent) = shortest.split_once('e').expect("LowerExp has an exponent");
    let (sign, mantissa) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |rest| ("-", rest));
    let digits = mantissa.replace('.', "");
    let point = exponent.parse::<i32>().expect("LowerExp exponent") + 1;
    if point <= -4 || point > 16 {
        let (first, rest) = digits.split_at(1);
        let exponent = point - 1;
        let mark = if exponent < 0 { '-' } else { '+' };
        if rest.is_empty() {
            let _ = write!(out, "{sign}{first}e{mark}{:02}", exponent.abs());
        } else {
            let _ = write!(out, "{sign}{first}.{rest}e{mark}{:02}", exponent.abs());
        }
    } else if point <= 0 {
        let _ = write!(out, "{sign}0.");
        for _ in 0..point.unsigned_abs() {
            out.push('0');
        }
        out.push_str(&digits);
    } else if (point as usize) < digits.len() {
        let (whole, fraction) = digits.split_at(point as usize);
        let _ = write!(out, "{sign}{whole}.{fraction}");
    } else {
        let _ = write!(out, "{sign}{digits}");
        for _ in 0..(point as usize - digits.len()) {
            out.push('0');
        }
        out.push_str(".0");
    }
}

fn write_python_json_str(out: &mut String, s: &str) {
    use std::fmt::Write;
    let quoted = serde_json::to_string(s).unwrap_or_default();
    for unit in quoted.encode_utf16() {
        if unit < 127 {
            out.push(unit as u8 as char);
        } else {
            let _ = write!(out, "\\u{unit:04x}");
        }
    }
}

fn write_python_canonical_json(out: &mut String, val: &Value) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                use std::fmt::Write;
                let _ = write!(out, "{i}");
            } else if let Some(u) = n.as_u64() {
                use std::fmt::Write;
                let _ = write!(out, "{u}");
            } else if let Some(f) = n.as_f64() {
                write_python_f64(out, f);
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => write_python_json_str(out, s),
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_python_canonical_json(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            out.push('{');
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_python_json_str(out, k);
                out.push(':');
                write_python_canonical_json(out, v);
            }
            out.push('}');
        }
    }
}

/// Port of `app/health_probe.py:fingerprint` (SHA-256 of canonical compact ASCII JSON
/// with Python float formatting, first 16 hex), matching `worker-api/src/observations.rs`.
pub fn probe_fingerprint(spec: &Value) -> String {
    let mut encoded = String::new();
    write_python_canonical_json(&mut encoded, spec);
    let digest = Sha256::digest(encoded.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex.truncate(16);
    hex
}

fn private_ipv4(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let addr: IpAddr = host.parse().ok()?;
    let IpAddr::V4(v4) = addr else {
        return None;
    };
    let [a, b, _, _] = v4.octets();
    let in_docker_pool = a == 172 && (16..=31).contains(&b);
    if !v4.is_private() || v4.is_loopback() || in_docker_pool {
        return None;
    }
    Some(host.to_owned())
}

async fn render_signal_means(
    jobs: &ServerJobs,
    signal: &Value,
    slug: &str,
    worker: Option<&WorkerFullRow>,
) -> String {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    if let Some(svc) = jobs.catalog.get(slug)
        && let Some(vars) = svc
            .data()
            .get("docker")
            .and_then(|d| d.get("env"))
            .and_then(Value::as_array)
    {
        for var in vars {
            if let Some(key) = var.get("key").and_then(Value::as_str) {
                let default = match var.get("default") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                env.insert(key.to_owned(), default);
            }
        }
    }

    let recorded = if let Some(w) = worker {
        let store = jobs.store.clone();
        let slug_owned = slug.to_owned();
        let wid = w.id;
        tokio::task::spawn_blocking(move || store.get_deployment_spec(&slug_owned, wid).ok())
            .await
            .ok()
            .flatten()
            .flatten()
    } else {
        None
    };
    let mut recorded_env: BTreeMap<String, String> = BTreeMap::new();
    if let Some(rec) = &recorded
        && let Some(map) = rec.get("env").and_then(Value::as_object)
    {
        for (k, v) in map {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if !s.is_empty() {
                recorded_env.insert(k.clone(), s.clone());
                env.insert(k.clone(), s);
            }
        }
    }

    let host_addr = worker
        .and_then(|w| private_ipv4(&w.url))
        .unwrap_or_else(|| "this machine's LAN address".to_owned());
    let worker_name = worker
        .map(|w| w.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("this machine")
        .to_owned();
    env.insert("HOST_ADDRESS".to_owned(), host_addr);
    env.insert("WORKER_NAME".to_owned(), worker_name);

    let raw_means = signal
        .get("means")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut text: String = raw_means.split_whitespace().collect::<Vec<_>>().join(" ");

    let var_re = Regex::new(r"\$\{(\w+)\}").expect("valid regex");
    let used: BTreeSet<String> = var_re
        .captures_iter(&text)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_owned()))
        .filter(|k| k != "HOST_ADDRESS" && k != "WORKER_NAME")
        .collect();
    if recorded.is_some() && used.iter().any(|k| !recorded_env.contains_key(k)) {
        text = format!(
            "This copy was deployed before CashPilotClub set these values, so it does not use them yet: \
             redeploy it from the dashboard first. {text}"
        );
    }

    var_re
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let key = &caps[1];
            env.get(key).cloned().unwrap_or_else(|| caps[0].to_owned())
        })
        .into_owned()
}

/// Port of `app/main.py:_probe_step` (`:3197-3242`).
fn probe_step(
    spec: &Value,
    mine: &[&Value],
    last: &ProbeCheckMap,
    now: f64,
) -> (ProbeCheckMap, Vec<usize>, Option<String>) {
    let checks = spec
        .get("checks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut row = mine
        .iter()
        .copied()
        .find(|r| r.get("hits").is_some_and(Value::is_array));
    let mut reason: Option<String> = None;
    if let Some(r) = row
        && r.get("definition").and_then(Value::as_str) != Some(probe_fingerprint(spec).as_str())
    {
        reason = Some(PROBE_OTHER_VERSION.to_owned());
        row = None;
    }

    let parse_indexes = |val: Option<&Value>| -> BTreeSet<usize> {
        val.and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_u64)
                    .filter_map(|n| usize::try_from(n).ok())
                    .filter(|&i| i < checks.len())
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut read: BTreeMap<usize, bool> = BTreeMap::new();
    if let Some(r) = row {
        let unread = parse_indexes(r.get("unread"));
        let hits = parse_indexes(r.get("hits"));
        for i in 0..checks.len() {
            if !unread.contains(&i) {
                read.insert(i, hits.contains(&i));
            }
        }
        if !unread.is_empty() {
            reason = Some("the node did not answer every read".to_owned());
        }
    } else if reason.is_none() {
        reason = mine
            .iter()
            .filter_map(|r| {
                r.get("error")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .next();
    }

    let mut state: BTreeMap<usize, (bool, f64)> = BTreeMap::new();
    for i in 0..checks.len() {
        if let Some(&hit) = read.get(&i) {
            state.insert(i, (hit, now));
        } else if let Some(&prev) = last.get(&i) {
            state.insert(i, prev);
        } else if reason.is_some() {
            state.insert(i, (false, now));
        }
    }

    let held: Vec<usize> = state
        .iter()
        .filter(|(_, (hit, since))| *hit && now - *since < PROBE_STALE_SECONDS)
        .map(|(&i, _)| i)
        .collect();
    let stale_min = state
        .iter()
        .filter(|(i, (_, since))| !read.contains_key(i) && now - *since >= PROBE_STALE_SECONDS)
        .map(|(_, (_, since))| *since)
        .reduce(f64::min);

    match (reason, stale_min) {
        (Some(r), Some(since)) => {
            let hours = ((now - since) / 3600.0).floor().max(0.0) as u64;
            (state, held, Some(format!("{r}, for {hours} hours")))
        }
        _ => (state, held, None),
    }
}

fn kept_probe(
    jobs: &ServerJobs,
    key: &CopyKey,
    spec: Option<&Value>,
    now: f64,
) -> (Option<ProbeCopyState>, Vec<String>) {
    let Some(spec) = spec else {
        return (None, Vec::new());
    };
    let fp = probe_fingerprint(spec);
    let g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
    let Some((def, state)) = g.probe_state.get(key) else {
        return (None, Vec::new());
    };
    if def != &fp || state.is_empty() {
        return (None, Vec::new());
    }
    if state
        .values()
        .any(|(hit, since)| *hit && now - *since >= PROBE_STALE_SECONDS)
    {
        return (Some((def.clone(), state.clone())), Vec::new());
    }
    (
        Some((def.clone(), state.clone())),
        g.probe_hints.get(key).cloned().unwrap_or_default(),
    )
}

fn worker_inventory_at(worker: Option<&WorkerFullRow>, listed_at: f64) -> f64 {
    worker
        .and_then(|w| crate::startup::parse_timestamp(w.last_heartbeat.as_deref()))
        .map(|dt| (dt.timestamp_millis() as f64 / 1000.0).min(listed_at))
        .unwrap_or(listed_at)
}

async fn auto_restart(
    jobs: &ServerJobs,
    key: &CopyKey,
    inventory_at: f64,
    proxy_id: Option<i64>,
    now: f64,
) {
    let Some(caller) = jobs.worker_caller.get() else {
        return;
    };
    let (slug, wid, instance) = key;
    let copy_lock = jobs.fleet.copy_lock(key);
    let _guard = copy_lock.lock().await;
    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&stopped_at) = g.owner_stopped_at.get(key)
            && stopped_at >= inventory_at
        {
            return;
        }
        if let Some(&last) = g.auto_restarted_at.get(key)
            && now - last < AUTO_RESTART_COOLDOWN_SECS
        {
            return;
        }
        g.auto_restarted_at.insert(key.clone(), now);
    }

    let result = caller
        .restart_copy(*wid, slug.clone(), *instance, proxy_id)
        .await;
    match result {
        Ok(()) => {
            eprintln!("Auto-restarted {slug} on worker {wid} copy {instance}");
            let label = jobs
                .catalog
                .get(slug)
                .map(|s| s.slug().to_owned())
                .unwrap_or_else(|| "unknown".to_owned());
            cashpilot_metrics_api::live::inc(
                "container_lifecycle_total",
                &["restart", &label],
                1.0,
                now,
            );
            if *instance < PROXIED_COPY_KEY {
                let store = jobs.store.clone();
                let slug = slug.clone();
                let wid = *wid;
                let instance = *instance;
                let _ = tokio::task::spawn_blocking(move || {
                    store.record_health_event(&slug, "restart", "", Some(wid), Some(instance))
                })
                .await;
            }
        }
        Err(504) if *instance < PROXIED_COPY_KEY => {
            eprintln!(
                "Auto-restart timed out (504) for {slug} on worker {wid} copy {instance}; recording restart event"
            );
            let store = jobs.store.clone();
            let slug = slug.clone();
            let wid = *wid;
            let instance = *instance;
            let _ = tokio::task::spawn_blocking(move || {
                store.record_health_event(&slug, "restart", "", Some(wid), Some(instance))
            })
            .await;
        }
        Err(status) => {
            if status == 409 {
                // The worker restarted nothing, so the next stall must not wait for the cooldown.
                let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.auto_restarted_at.remove(key);
            }
            eprintln!(
                "Auto-restart failed (HTTP {status}) for {slug} on worker {wid} copy {instance}"
            );
        }
    }
}

fn proxied_running_copies(workers: &[WorkerFullRow]) -> Vec<(WorkerStatus, Option<i64>, i64)> {
    let mut out = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let info: Value = serde_json::from_str(&w.system_info_json).unwrap_or(Value::Null);
        if info.get("routes_read") == Some(&Value::Bool(false)) {
            continue;
        }
        let Some(entries) = info.get("proxied").and_then(Value::as_array) else {
            continue;
        };
        for e in entries.iter().filter_map(Value::as_object) {
            if e.get("routed") == Some(&Value::Bool(true))
                || e.get("held") == Some(&Value::Bool(true))
            {
                continue;
            }
            let Some(pid) = e.get("proxy_id").and_then(Value::as_i64) else {
                continue;
            };
            let slug = entry_slug(e);
            if slug.is_empty() {
                continue;
            }
            let status = e
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let ws = WorkerStatus {
                slug: slug.clone(),
                name: slug,
                status,
                deployed_by: "cashpilot".to_owned(),
                instance: Some(PROXIED_COPY_KEY + pid),
                finished_at: None,
                exit_code: None,
                restart_policy: None,
                fatal: None,
                fatal_at: None,
                held: None,
                held_reason: None,
                route_held: false,
                route_proxy_id: Some(pid),
                node: w.name.clone(),
                worker_id: w.id,
                is_android: false,
            };
            out.push((ws, Some(pid), PROXIED_COPY_KEY + pid));
        }
    }
    out
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

pub async fn run_windowed_signals(jobs: &ServerJobs) -> Outcome {
    run_windowed_signals_inner(jobs, None).await
}

/// Deterministic entry point for tests.
pub async fn run_windowed_signals_at(jobs: &ServerJobs, now: f64) -> Outcome {
    run_windowed_signals_inner(jobs, Some(now)).await
}

async fn run_windowed_signals_inner(jobs: &ServerJobs, fixed_now: Option<f64>) -> Outcome {
    let clock = || fixed_now.unwrap_or_else(now_unix_f64);
    if jobs.worker_caller.get().is_none() {
        eprintln!("WindowedSignals skipped: worker_caller is not bound");
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::WindowedSignals);
        return Outcome::Failed;
    }
    let _guard = jobs.fleet.windowed_lock.lock().await;
    let listed_at = clock();
    let store_for_list = jobs.store.clone();
    let Ok(Ok(workers)) =
        tokio::task::spawn_blocking(move || store_for_list.list_workers_full()).await
    else {
        return Outcome::Failed;
    };
    let worker_map: BTreeMap<i64, &WorkerFullRow> = workers.iter().map(|w| (w.id, w)).collect();
    let direct_statuses = collect_worker_statuses(&workers);

    let mut copies: Vec<(WorkerStatus, Option<i64>, i64)> = direct_statuses
        .into_iter()
        .map(|s| {
            let pid = s.route_proxy_id;
            let inst = s.instance.unwrap_or(1);
            (s, pid, inst)
        })
        .collect();
    copies.extend(proxied_running_copies(&workers));

    let mut hints: BTreeMap<CopyKey, Vec<String>> = BTreeMap::new();
    let mut signal_hints: BTreeMap<CopyKey, Vec<String>> = BTreeMap::new();
    let mut probe_hints: BTreeMap<CopyKey, Vec<String>> = BTreeMap::new();
    let mut probe_state: BTreeMap<CopyKey, ProbeCopyState> = BTreeMap::new();
    let mut probe_cache: BTreeMap<i64, Option<Vec<Value>>> = BTreeMap::new();

    for (c, proxy_id, instance) in copies {
        if c.slug.is_empty() || !c.status.eq_ignore_ascii_case("running") {
            continue;
        }
        let Some(service) = jobs.catalog.get(&c.slug) else {
            continue;
        };
        let mut signals: Vec<Value> = service
            .data()
            .get("docker")
            .and_then(|d| d.get("health_signals"))
            .or_else(|| service.data().get("health_signals"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|s| s.is_object() && is_windowed(s))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut spec: Option<&Value> = service
            .data()
            .get("docker")
            .and_then(|d| d.get("health_probe"))
            .filter(|p| probe_spec_valid(p));

        if instance >= PROXIED_COPY_KEY {
            signals.retain(|s| s.get("restart") == Some(&Value::Bool(true)));
            spec = None;
        }
        if signals.is_empty() && spec.is_none() {
            continue;
        }

        let key: CopyKey = (c.slug.clone(), c.worker_id, instance);
        let worker_row = worker_map.get(&c.worker_id).copied();

        // 1. Windowed log signals
        let mut logged: Vec<String> = Vec::new();
        let mut restart_due = false;
        let mut log_failed = false;
        if !signals.is_empty() {
            if let Some(caller) = jobs.worker_caller.get() {
                for signal in &signals {
                    let window_hours = signal
                        .get("window_hours")
                        .and_then(Value::as_f64)
                        .unwrap_or(1.0);
                    let mut query = vec![
                        ("lines".to_owned(), "1000".to_owned()),
                        ("match".to_owned(), window_filter(signal)),
                        ("since_hours".to_owned(), window_hours.to_string()),
                    ];
                    let path = if let Some(pid) = proxy_id {
                        format!("/api/proxied/{}/{pid}/logs", c.slug)
                    } else {
                        if instance > 1 {
                            query.push(("instance".to_owned(), instance.to_string()));
                        }
                        format!("/api/containers/{}/logs", c.slug)
                    };
                    match caller
                        .get_json(c.worker_id, path, query, WINDOWED_LOGS_TIMEOUT)
                        .await
                    {
                        Ok(resp) => {
                            if resp.get("filtered") != Some(&Value::Bool(true)) {
                                continue;
                            }
                            let logs = resp.get("logs").and_then(Value::as_str).unwrap_or_default();
                            if windowed_hit(logs, signal) {
                                logged.push(
                                    render_signal_means(jobs, signal, &c.slug, worker_row).await,
                                );
                                if signal.get("restart") == Some(&Value::Bool(true)) {
                                    restart_due = true;
                                }
                            }
                        }
                        Err(_) => {
                            log_failed = true;
                            break;
                        }
                    }
                }
            } else {
                log_failed = true;
            }
        }
        if log_failed {
            logged = jobs
                .fleet
                .inner
                .lock()
                .ok()
                .and_then(|g| g.signal_hints.get(&key).cloned())
                .unwrap_or_default();
        }
        if !logged.is_empty() {
            signal_hints.insert(key.clone(), logged.clone());
        }

        // Managed set matches `app/constants.py:72`: only `worker` and `direct`
        // (plus proxied/routed copies). Never `cashpilot`, `dashboard`, or `desktop`.
        let cashpilot_managed = proxy_id.is_some()
            || matches!(c.deployed_by.as_str(), "worker" | "direct")
            || c.route_proxy_id.is_some();
        if restart_due && cashpilot_managed {
            let inventory_at = worker_inventory_at(worker_row, listed_at);
            auto_restart(jobs, &key, inventory_at, proxy_id, clock()).await;
        }

        // 2. Container health probe
        let mut probed: Vec<String> = Vec::new();
        if let Some(probe_spec) = spec {
            let definition = probe_fingerprint(probe_spec);
            let kept_state = {
                let g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
                match g.probe_state.get(&key) {
                    Some((def, st)) if def == &definition => st.clone(),
                    _ => BTreeMap::new(),
                }
            };

            let rows_opt = if let Some(cached) = probe_cache.get(&c.worker_id) {
                cached.clone()
            } else {
                let fetched = match jobs.worker_caller.get() {
                    Some(caller) => caller
                        .get_json(
                            c.worker_id,
                            "/api/health-probes".to_owned(),
                            Vec::new(),
                            HEALTH_PROBES_TIMEOUT,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.get("probes").and_then(Value::as_array).cloned()),
                    None => None,
                };
                probe_cache.insert(c.worker_id, fetched.clone());
                fetched
            };

            if let Some(rows) = rows_opt {
                let mine: Vec<&Value> = rows
                    .iter()
                    .filter(|r| {
                        r.get("slug").and_then(Value::as_str) == Some(c.slug.as_str())
                            && r.get("instance").and_then(Value::as_i64) == Some(instance)
                    })
                    .collect();
                let (state, held, unreadable) = probe_step(probe_spec, &mine, &kept_state, clock());
                let checks = probe_spec
                    .get("checks")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for i in held {
                    if let Some(chk) = checks.get(i) {
                        probed.push(render_signal_means(jobs, chk, &c.slug, worker_row).await);
                    }
                }
                if let Some(reason) = unreadable {
                    let worker_name = worker_row
                        .map(|w| w.name.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("this machine");
                    let advice = if reason.contains("socket proxy") {
                        String::new()
                    } else if reason.starts_with(PROBE_OTHER_VERSION) {
                        format!(
                            " Update CashPilotClub on {worker_name} and here to the same version."
                        )
                    } else {
                        " Check that the node runs normally and look at its logs.".to_owned()
                    };
                    probed.push(format!(
                        "CashPilotClub has not been able to read this node's own API on {worker_name} \
                         ({reason}), so part of what it checks on the node is unchecked.{advice}"
                    ));
                }
                if !state.is_empty() {
                    probe_state.insert(key.clone(), (definition, state));
                }
            } else {
                let (kp, kh) = kept_probe(jobs, &key, Some(probe_spec), clock());
                if let Some(kp) = kp {
                    probe_state.insert(key.clone(), kp);
                }
                probed = kh;
            }
            if !probed.is_empty() {
                probe_hints.insert(key.clone(), probed.clone());
            }
        }

        if !logged.is_empty() || !probed.is_empty() {
            let mut combined = logged;
            combined.extend(probed);
            hints.insert(key, combined);
        }
    }

    if let Ok(mut g) = jobs.fleet.inner.lock() {
        g.windowed_hints = hints;
        g.signal_hints = signal_hints;
        g.probe_hints = probe_hints;
        g.probe_state = probe_state;
        let end_now = clock();
        g.auto_restarted_at
            .retain(|_, at| end_now - *at < AUTO_RESTART_COOLDOWN_SECS);
        g.owner_stopped_at.retain(|(_, wid, _), at| {
            worker_map
                .get(wid)
                .is_some_and(|w| *at >= worker_inventory_at(Some(w), listed_at))
        });
    }

    Outcome::Success
}

#[cfg(test)]
mod metric_tests {
    use super::*;
    use crate::{WorkerCaller, WorkerJsonFuture, WorkerRestartFuture};
    use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
    use cashpilot_config::{Env, ServerSettings};
    use cashpilot_store_server::{OpenOptions, ServerStore};
    use std::sync::Arc;

    struct OkRestartCaller;
    impl WorkerCaller for OkRestartCaller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: std::time::Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async { Err("unused".to_owned()) })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn auto_restart_increments_container_lifecycle_metric() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let settings = ServerSettings::read(&Env::from_pairs([(
            "CASHPILOT_DATA_DIR",
            dir.path().to_str().unwrap(),
        )]))
        .settings
        .unwrap();
        let jobs = ServerJobs::new(
            store,
            settings,
            HttpClient::default(),
            EndpointOverrides::new(),
        );
        let _ = jobs.worker_caller.set(Arc::new(OkRestartCaller));

        let before = cashpilot_metrics_api::live::exposition(&serde_json::json!({}))
            .lines()
            .find_map(|l| {
                l.strip_prefix(
                    "cashpilot_container_lifecycle_total{action=\"restart\",service=\"honeygain\"}",
                )
                .and_then(|v| v.trim().parse::<f64>().ok())
            })
            .unwrap_or(0.0);

        let key = ("honeygain".to_owned(), 1, 1);
        auto_restart(&jobs, &key, 100.0, None, 200.0).await;

        let after = cashpilot_metrics_api::live::exposition(&serde_json::json!({}))
            .lines()
            .find_map(|l| {
                l.strip_prefix(
                    "cashpilot_container_lifecycle_total{action=\"restart\",service=\"honeygain\"}",
                )
                .and_then(|v| v.trim().parse::<f64>().ok())
            })
            .unwrap_or(0.0);
        assert!(
            after >= before + 1.0,
            "auto_restart must increment container_lifecycle_total{{action=\"restart\",service=\"honeygain\"}}: before={before} after={after}"
        );
    }
}
