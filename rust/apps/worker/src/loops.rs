//! Worker background loop manager (`app/worker_api.py:1221-1580`).
//!
//! Runs the heartbeat loop, the periodic LAN fence reconcile loop, and the
//! Docker observer / guard / wait-for-Docker loop with clean shutdown and
//! panic isolation so a failure or panic in one round never kills a loop.

use std::{
    io::Write,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use cashpilot_health::HeartbeatError;
use cashpilot_worker_runtime::MANAGED_LABEL;
use serde_json::{Value, json};

use crate::{
    guards::{self, LABEL_ROLE, ROLE_TUNNEL},
    heartbeat::{self, HEARTBEAT_INTERVAL, HeartbeatOutcome},
    lifecycle,
    state::{LABEL_SERVICE, WorkerState},
};

/// Interval between guard / Docker-observation passes (`lan_fence.GUARD_SECONDS`).
pub const GUARD_INTERVAL: Duration = Duration::from_secs(30);
/// Cooldown between retries of the same failed-start container (`orchestrator.START_RETRY_SECONDS`).
pub const START_RETRY_SECONDS: Duration = Duration::from_secs(300);

/// How often a worker without any key looks for the one the server writes on its first start.
/// It is one local file read; heartbeats keep their normal interval.
pub const KEY_FILE_POLL: Duration = Duration::from_secs(2);
/// Pause before a worker that has not joined yet tries a server it could not reach again.
pub const JOIN_RETRY: Duration = Duration::from_secs(3);
/// How long it does so before it falls back to the normal interval. A time and not a number of
/// tries, because a server that accepts a connection and does not answer makes each try slow.
pub const JOIN_WINDOW: Duration = Duration::from_secs(60);

const LABEL_VERSION: &str = "cashpilot.version";

/// Interval between periodic LAN fence checks (`lan_fence.RECHECK_SECONDS`).
pub const FENCE_RECHECK_INTERVAL: Duration =
    Duration::from_secs(cashpilot_lan_fence::RECHECK_SECONDS);

/// How often a starting worker looks for a Docker that has not answered yet, and for how long.
/// After that it is a worker without Docker, which looks every guard interval.
const STARTUP_DOCKER_POLL: Duration = Duration::from_secs(2);
const STARTUP_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Configuration for the worker's background loops.
#[derive(Debug, Clone, Copy)]
pub struct LoopConfig {
    pub heartbeat_interval: Duration,
    pub guard_interval: Duration,
    pub fence_interval: Duration,
    pub initial_docker_available: bool,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: HEARTBEAT_INTERVAL,
            guard_interval: GUARD_INTERVAL,
            fence_interval: FENCE_RECHECK_INTERVAL,
            initial_docker_available: false,
        }
    }
}

/// Handles to all spawned worker background loops.
/// Dropping `LoopHandles` aborts any still-running tasks so cancelled servers
/// never leak background tasks or hold `Arc<WorkerState>` alive.
pub struct LoopHandles {
    state: Arc<WorkerState>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl LoopHandles {
    /// Wait cleanly for all background loops and tracked in-flight rounds to stop after
    /// `state.request_shutdown()` has been called. Any loop or round still running when
    /// `timeout` expires is aborted and awaited so no slow task is ever detached.
    pub async fn shutdown(mut self, timeout: Duration) {
        let mut tasks = std::mem::take(&mut self.tasks);
        let deadline = tokio::time::Instant::now() + timeout;
        for handle in &mut tasks {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, &mut *handle).await.is_err() {
                handle.abort();
                let _ = handle.await;
            }
        }
        self.state.drain_background_rounds(deadline).await;
    }
}

impl Drop for LoopHandles {
    fn drop(&mut self) {
        for handle in &self.tasks {
            handle.abort();
        }
        self.state.abort_background_rounds();
    }
}

/// Spawn all active background loops for this worker.
pub fn spawn_background_loops(state: Arc<WorkerState>, config: LoopConfig) -> LoopHandles {
    let mut tasks = Vec::new();
    state.startup.begin();

    // 1. Guard / Docker-observer / wait-for-Docker loop.
    tasks.push(tokio::spawn(run_docker_guard_loop(
        state.clone(),
        config.guard_interval,
        config.initial_docker_available,
    )));

    // 2. Periodic LAN fence reconcile loop.
    tasks.push(tokio::spawn(run_fence_loop(
        state.clone(),
        config.fence_interval,
    )));

    // 3. Own-address check of the running proxy tunnels.
    tasks.push(tokio::spawn(run_own_address_loop(state.clone())));

    // 4. LAN miner reader loop (only when CASHPILOT_MINERS has targets or rejected entries).
    if state.has_miners_configured() {
        if !state.miner_errors_logged.swap(true, Ordering::AcqRel) {
            for error in &state.miner_errors {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: CASHPILOT_MINERS rejected an entry ({error})"
                );
            }
        }
        tasks.push(tokio::spawn(run_miner_loop(
            state.clone(),
            state.miner_interval,
        )));
    }

    // 5. Heartbeat loop (only when CASHPILOT_UI_URL is configured).
    if !state.ui_url.trim().is_empty() {
        let host = heartbeat::ui_host(&state.ui_url);
        let _ = writeln!(
            std::io::stderr(),
            "INFO: Heartbeat enabled -> {host} (every {}s)",
            config.heartbeat_interval.as_secs()
        );
        if let Some(path) = state.awaited_key_file() {
            let _ = writeln!(
                std::io::stderr(),
                "INFO: No key yet. Waiting for the server to write {} (looking every {}s). If the \
                 server runs on another machine, set CASHPILOT_ENROLL_TOKEN or CASHPILOT_API_KEY \
                 instead.",
                path.display(),
                KEY_FILE_POLL.as_secs()
            );
        } else if state.heartbeat_key().is_none() {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: CASHPILOT_API_KEY not set — heartbeats sent without auth"
            );
        }
        tasks.push(tokio::spawn(run_heartbeat_loop(
            state.clone(),
            config.heartbeat_interval,
            JOIN_WINDOW,
        )));
        tasks.push(tokio::spawn(run_activity_loop(state.clone())));
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: No CASHPILOT_UI_URL — running without UI connection"
        );
    }

    LoopHandles { state, tasks }
}

/// Sleep for `duration` or return `true` immediately when `shutdown_rx` fires.
async fn sleep_or_shutdown(
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    duration: Duration,
) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        biased;
        res = shutdown_rx.wait_for(|stop| *stop) => {
            res.map(|val| *val).unwrap_or(true)
        }
        () = tokio::time::sleep(duration) => false,
    }
}

/// Aborts an inner isolated task if the enclosing loop task is cancelled/aborted.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Run an arbitrary heartbeat round future inside an isolated task so a panic or error
/// never kills the loop, recording the failure in `HealthTracker` on panic.
pub async fn run_round_isolated<F, Fut>(
    state: Arc<WorkerState>,
    round: F,
) -> Option<HeartbeatOutcome>
where
    F: FnOnce(Arc<WorkerState>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = HeartbeatOutcome> + Send + 'static,
{
    let state_for_round = state.clone();
    let mut guard = AbortOnDrop(tokio::spawn(async move { round(state_for_round).await }));
    match (&mut guard.0).await {
        Ok(outcome) => Some(outcome),
        Err(join_err) => {
            if join_err.is_panic() {
                let mut h = state.health.lock().unwrap_or_else(|e| e.into_inner());
                h.ui_connected = false;
                h.consecutive_heartbeat_failures += 1;
                h.last_error = Some(HeartbeatError::Preparation);
                h.last_error_text = "internal error preparing the heartbeat".to_owned();
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Heartbeat cycle panicked — continuing"
                );
            }
            None
        }
    }
}

/// LAN miner reader loop (`app/worker_api.py:_miner_loop`): reads every configured miner
/// concurrently out of band from the heartbeat, isolates panics/errors, and stops cleanly on shutdown.
pub async fn run_miner_loop(state: Arc<WorkerState>, interval: Duration) {
    let mut shutdown_rx = state.shutdown_rx();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let state_inner = state.clone();
        let rx_inner = shutdown_rx.clone();
        let mut guard = AbortOnDrop(tokio::spawn(async move {
            let mut snapshot = state_inner
                .miner_reader
                .read_all(&state_inner.miner_targets, rx_inner)
                .await;
            if let Some(obj) = snapshot.as_object_mut() {
                obj.insert("errors".into(), json!(state_inner.miner_errors));
            }
            if !state_inner.is_shutting_down() {
                *state_inner
                    .miner_snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(snapshot);
            }
        }));
        if let Err(join_err) = (&mut guard.0).await
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: Miner read cycle panicked — continuing"
            );
        }
        if sleep_or_shutdown(&mut shutdown_rx, interval).await {
            break;
        }
    }
}

/// Activity sampling loop (`app/worker_api.py:_activity_loop`): sweeps leftover probes at
/// startup, samples on every 5-minute wall-clock boundary (or test override), isolates errors
/// and panics so heartbeat/guard/fence are never affected, and sweeps probes on shutdown.
pub async fn run_activity_loop(state: Arc<WorkerState>) {
    let mut shutdown_rx = state.shutdown_rx();
    if !*shutdown_rx.borrow() && state.docker.ping().await.is_ok() {
        let _ = crate::activity::sweep(&state.docker, &state.client_id).await;
    }
    loop {
        let wait = state.activity.interval_override.unwrap_or_else(|| {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            crate::activity::seconds_to_next_window(now_secs)
        });
        if sleep_or_shutdown(&mut shutdown_rx, wait).await {
            break;
        }
        let state_inner = state.clone();
        let mut guard = AbortOnDrop(tokio::spawn(async move {
            crate::activity::activity_cycle(&state_inner).await;
        }));
        let res = tokio::select! {
            biased;
            () = async { let _ = shutdown_rx.wait_for(|stop| *stop).await; } => {
                guard.0.abort();
                let _ = (&mut guard.0).await;
                break;
            }
            r = &mut guard.0 => r,
        };
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Activity round panicked — continuing"
            );
        }
    }
    // Never leave an activity probe behind at shutdown. The removal runs in its own tracked
    // task: a slow one goes on through the cleanup drain, which names it if time runs out.
    let cleanup = state.register_cleanup_task(crate::activity::PROBE_CLEANUP);
    let sweep = tokio::spawn(async move {
        let left = crate::activity::sweep(&state.docker, &state.client_id).await;
        if !left.is_empty() {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Activity probes left behind at shutdown: {}",
                left.join(", ")
            );
        }
        drop(cleanup);
    });
    let _ = tokio::time::timeout(Duration::from_secs(2), sweep).await;
}

/// Heartbeat loop (`app/worker_api.py:_heartbeat_loop`): sends immediately, confirms new
/// enrolments at once without waiting for the next interval, survives errors/panics, and
/// stops cleanly on shutdown.
///
/// A worker that has not joined yet does not wait a full interval for a server that is still
/// starting: it looks for the server's key every [`KEY_FILE_POLL`], and it retries a failed
/// connection every [`JOIN_RETRY`] until `join_window` has passed since the start, or since the
/// key arrived.
pub async fn run_heartbeat_loop(
    state: Arc<WorkerState>,
    interval: Duration,
    join_window: Duration,
) {
    let mut shutdown_rx = state.shutdown_rx();
    let mut join_until = Instant::now() + join_window;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        state.pick_up_shared_key();
        let outcome = run_round_isolated(state.clone(), |s| async move {
            heartbeat::send_heartbeat(&s).await
        })
        .await;
        if outcome == Some(HeartbeatOutcome::Enrolled) && !*shutdown_rx.borrow() {
            // Confirm the newly issued key at once rather than waiting a full interval.
            let _ = run_round_isolated(state.clone(), |s| async move {
                heartbeat::send_heartbeat(&s).await
            })
            .await;
        }
        if outcome == Some(HeartbeatOutcome::Failed)
            && JOIN_RETRY < interval
            && Instant::now() + JOIN_RETRY < join_until
            && retry_join_soon(&state)
        {
            if sleep_or_shutdown(&mut shutdown_rx, JOIN_RETRY).await {
                break;
            }
            continue;
        }
        match wait_for_next_heartbeat(&state, &mut shutdown_rx, interval).await {
            NextHeartbeat::Due => {}
            NextHeartbeat::KeyArrived => join_until = Instant::now() + join_window,
            NextHeartbeat::Stop => break,
        }
    }
}

/// Whether the heartbeat that just failed is worth an early retry: this worker holds a key to
/// join with, has not joined yet, and could not reach the server. That failure is tried again at
/// once, so it does not count as a missed interval for `/api/health`.
fn retry_join_soon(state: &WorkerState) -> bool {
    if state.own_worker_key().is_some() || state.heartbeat_key().is_none() {
        return false;
    }
    let mut health = state.health.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(health.last_error, Some(HeartbeatError::Connection)) {
        return false;
    }
    health.consecutive_heartbeat_failures = health.consecutive_heartbeat_failures.saturating_sub(1);
    true
}

enum NextHeartbeat {
    Due,
    KeyArrived,
    Stop,
}

/// Wait one interval, or less when the key this worker waits for arrives.
async fn wait_for_next_heartbeat(
    state: &WorkerState,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    interval: Duration,
) -> NextHeartbeat {
    let due = tokio::time::Instant::now() + interval;
    loop {
        let mut pause = due.saturating_duration_since(tokio::time::Instant::now());
        if pause.is_zero() {
            return NextHeartbeat::Due;
        }
        if state.awaited_key_file().is_some() {
            pause = pause.min(KEY_FILE_POLL);
        }
        tokio::select! {
            biased;
            stop = sleep_or_shutdown(shutdown_rx, pause) => if stop {
                return NextHeartbeat::Stop;
            },
            () = state.startup.report_due() => return NextHeartbeat::Due,
        }
        if state.pick_up_shared_key() {
            return NextHeartbeat::KeyArrived;
        }
    }
}

/// Verify that a `container:<target>` network mode points to one of this worker's real
/// tunnel sidecars (`app/route_gate.py:141-152`).
async fn is_verified_tunnel(state: &WorkerState, target: &str) -> bool {
    if target.is_empty() {
        return false;
    }
    let Ok(tunnel) = state.docker.inspect_container(target).await else {
        return false;
    };
    guards::label(&tunnel, MANAGED_LABEL) == Some("true")
        && guards::label(&tunnel, LABEL_ROLE) == Some(ROLE_TUNNEL)
        && guards::label(&tunnel, LABEL_VERSION).is_none()
}

/// On a `CASHPILOT_PROXIED_ONLY` worker, stop any managed earner running (or restarting)
/// outside a verified tunnel (`app/orchestrator.py:hold_direct_earners` + `route_gate.py:141-152`).
pub async fn hold_direct_earners(state: &WorkerState) -> Vec<String> {
    if !state.proxied_only {
        return Vec::new();
    }
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true")],
        "status": ["running", "restarting", "paused"],
    });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let Ok(containers) = res else {
        return Vec::new();
    };
    let mut stopped = Vec::new();
    for c in containers {
        if guards::is_tunnel_sidecar(&c) {
            continue;
        }
        let Some(slug) = guards::label(&c, LABEL_SERVICE).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mode = guards::network_mode(&c);
        if let Some(target) = mode.strip_prefix("container:")
            && is_verified_tunnel(state, target).await
        {
            continue;
        }
        let name = guards::name_of(&c);
        let id = guards::id_of(&c);
        if id.is_empty() {
            continue;
        }
        let timeout = guards::stop_timeout(state, slug);
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Stopping {name}: CASHPILOT_PROXIED_ONLY is set, so direct earners are held"
        );
        match state.docker.stop_container(id, Some(timeout)).await {
            Ok(()) => stopped.push(name),
            Err(err) => {
                let _ = writeln!(std::io::stderr(), "WARNING: Could not stop {name}: {err}");
            }
        }
    }
    stopped
}

/// Start again every earner Docker should run (restart policy `unless-stopped` or `always`)
/// but could not start (`State.Error` non-empty), going through the existing `lifecycle::start`
/// path so fence-gated, routed, and unfinished-restore guards are honoured. One retry per
/// container every `START_RETRY_SECONDS` (300 s) (`app/orchestrator.py:start_failed_starts`).
pub async fn start_failed_starts(state: &Arc<WorkerState>) -> Vec<String> {
    start_failed_starts_with_log(state, |line| {
        let _ = writeln!(std::io::stderr(), "{line}");
    })
    .await
}

/// Same as [`start_failed_starts`], delivering each log line to `log` (used by tests to
/// verify refused-start log reasons deterministically without capturing process-wide stderr).
pub async fn start_failed_starts_with_log(
    state: &Arc<WorkerState>,
    mut log: impl FnMut(&str),
) -> Vec<String> {
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true")],
        "status": ["exited"],
    });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let Ok(containers) = res else {
        return Vec::new();
    };
    let mut started = Vec::new();
    for c in containers {
        let cid = guards::id_of(&c).to_owned();
        if cid.is_empty() {
            continue;
        }
        let Ok(inspected) = state.docker.inspect_container(&cid).await else {
            continue;
        };
        let error = inspected
            .pointer("/State/Error")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let status = inspected.pointer("/State/Status").and_then(Value::as_str);
        let policy = inspected
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(slug) = guards::label(&inspected, LABEL_SERVICE)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        if error.is_empty()
            || !matches!(status, None | Some("exited"))
            || !matches!(policy, "unless-stopped" | "always")
            || guards::is_proxied(&inspected)
        {
            continue;
        }
        let now = Instant::now();
        {
            let retries = state
                .start_retried_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = retries.get(&cid)
                && now.duration_since(*prev) < START_RETRY_SECONDS
            {
                continue;
            }
        }
        // Never wait on the per-slug route lock in the retry loop: if a deploy, stop, or
        // restart holds it, skip this round without consuming the retry cooldown.
        let route = guards::route_lock(state, &slug);
        let Ok(route_guard) = route.try_lock() else {
            continue;
        };
        // Revalidate container ID and failed-start state under the route lock so a concurrent
        // replacement or manual start cannot cause us to start a different container.
        let Ok(rechecked) = state.docker.inspect_container(&cid).await else {
            continue;
        };
        let recheck_error = rechecked
            .pointer("/State/Error")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let recheck_status = rechecked.pointer("/State/Status").and_then(Value::as_str);
        let recheck_policy = rechecked
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str)
            .unwrap_or("");
        if guards::id_of(&rechecked) != cid
            || recheck_error.is_empty()
            || !matches!(recheck_status, None | Some("exited"))
            || !matches!(recheck_policy, "unless-stopped" | "always")
            || guards::is_proxied(&rechecked)
        {
            continue;
        }
        let name = guards::name_of(&rechecked);
        // Re-check hold and owner stop right before starting: a concurrent guard pass
        // or owner action may have held or stopped this container while earlier starts ran.
        let held_reason = state
            .isolation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held_entry(&name)
            .map(|(text, _)| text);
        if let Some(why) = held_reason {
            log(&format!(
                "INFO: Left {name} stopped, which Docker could not start ({why})"
            ));
            continue;
        }
        if crate::lan_fence::user_stopped(&state.data_dir).contains(&name) {
            log(&format!(
                "INFO: Left {name} stopped, which Docker could not start (stopped by owner)"
            ));
            continue;
        }
        {
            let mut retries = state
                .start_retried_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            retries.insert(cid.clone(), Instant::now());
        }
        let instance = guards::instance_of(&rechecked);
        let deadline = tokio::time::Instant::now() + state.start_wait;
        let resp = lifecycle::start_under_route_lock(
            state,
            &slug,
            instance,
            Some(&cid),
            Some(deadline),
            &route_guard,
        )
        .await;
        if resp.status().is_success() {
            started.push(name.clone());
            let truncated: String = recheck_error.chars().take(300).collect();
            log(&format!(
                "WARNING: Started {name} again: Docker could not start it ({truncated})"
            ));
        } else {
            let status_code = resp.status();
            let reason = extract_response_reason(resp).await;
            log(&format!(
                "INFO: Left {name} stopped, which Docker could not start ({reason}; HTTP {status_code})"
            ));
        }
    }
    {
        let now = Instant::now();
        let mut retries = state
            .start_retried_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        retries.retain(|_, at| now.duration_since(*at) < START_RETRY_SECONDS);
    }
    started
}

async fn extract_response_reason(resp: axum::response::Response) -> String {
    let Ok(bytes) = axum::body::to_bytes(resp.into_body(), 16 * 1024).await else {
        return "unreadable response".to_owned();
    };
    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
        if let Some(detail) = val.get("detail") {
            if let Some(s) = detail.as_str()
                && !s.trim().is_empty()
            {
                return s.trim().chars().take(300).collect();
            }
            if let Some(msg) = detail
                .get("message")
                .or_else(|| detail.get("error"))
                .and_then(Value::as_str)
                && !msg.trim().is_empty()
            {
                return msg.trim().chars().take(300).collect();
            }
            return detail.to_string().chars().take(300).collect();
        }
        if let Some(err) = val.get("error").and_then(Value::as_str)
            && !err.trim().is_empty()
        {
            return err.trim().chars().take(300).collect();
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "no detail".to_owned()
    } else {
        trimmed.chars().take(300).collect()
    }
}

struct ClearFlag<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for ClearFlag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

async fn refresh_egress_ip(state: &WorkerState) {
    if let Ok(Some(ip)) =
        tokio::time::timeout(Duration::from_secs(10), heartbeat::detect_egress_ip(state)).await
    {
        crate::lan_fence::set_egress_ip(state, Some(&ip));
    }
}

/// Ends a reconcile round that stopped early (shutdown, abort) and wakes the callers that joined it.
struct ReconcileStateGuard<'a>(&'a crate::lan_fence::FenceRuntime);

impl Drop for ReconcileStateGuard<'_> {
    fn drop(&mut self) {
        self.0
            .reconcile_state
            .store(crate::lan_fence::RECONCILE_IDLE, Ordering::Release);
        self.0
            .reconcile_done
            .send_modify(|g| *g = g.wrapping_add(1));
    }
}

pub async fn run_fence_reconcile_isolated(state: Arc<WorkerState>) -> bool {
    if state.is_shutting_down() {
        return false;
    }
    let mut watch_rx = state.fence.reconcile_done.subscribe();
    let gen_before = *watch_rx.borrow_and_update();
    let transition = state.fence.reconcile_state.try_update(
        Ordering::AcqRel,
        Ordering::Acquire,
        |cur| match cur {
            crate::lan_fence::RECONCILE_IDLE => Some(crate::lan_fence::RECONCILE_RUNNING),
            crate::lan_fence::RECONCILE_RUNNING => Some(crate::lan_fence::RECONCILE_RUNNING_AGAIN),
            _ => None,
        },
    );
    match transition {
        Ok(crate::lan_fence::RECONCILE_IDLE) => {}
        Ok(crate::lan_fence::RECONCILE_RUNNING) | Err(_) | Ok(_) => {
            // A pass is already running and a follow-up pass is queued; wait within the
            // same 30s limit until the pass that covers this caller has finished.
            let target_gen = gen_before.wrapping_add(2);
            let wait = watch_rx.wait_for(|&g| {
                g.wrapping_sub(target_gen) < (u64::MAX / 2)
                    || (g != gen_before
                        && state.fence.reconcile_state.load(Ordering::Acquire)
                            == crate::lan_fence::RECONCILE_IDLE)
            });
            return match tokio::time::timeout(Duration::from_secs(30), wait).await {
                // A round that ended early for shutdown did not cover this caller.
                Ok(Ok(_)) => !state.is_shutting_down(),
                _ => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: LAN fence check did not finish: timed out after 30s"
                    );
                    false
                }
            };
        }
    }
    let state_for_round = state.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    // Detached task: a 30s wait timeout stops waiting without aborting helper cleanup,
    // while LoopHandles::shutdown tracks and drains it within the shutdown bound.
    let round_handle = tokio::spawn(async move {
        let state_guard = ReconcileStateGuard(&state_for_round.fence);
        let mut done_tx = Some(done_tx);
        loop {
            let state_inner = state_for_round.clone();
            let mut inner = AbortOnDrop(tokio::spawn(async move {
                crate::lan_fence::reconcile(&state_inner).await;
            }));
            let res = (&mut inner.0).await;
            if let Err(join_err) = res
                && join_err.is_panic()
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Fence reconcile panicked — continuing"
                );
            }
            if let Some(tx) = done_tx.take() {
                let _ = tx.send(());
            }
            if state_for_round.is_shutting_down() {
                break;
            }
            let next = state_for_round.fence.reconcile_state.try_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |cur| match cur {
                    crate::lan_fence::RECONCILE_RUNNING_AGAIN => {
                        Some(crate::lan_fence::RECONCILE_RUNNING)
                    }
                    _ => Some(crate::lan_fence::RECONCILE_IDLE),
                },
            );
            state_for_round
                .fence
                .reconcile_done
                .send_modify(|g| *g = g.wrapping_add(1));
            if !matches!(next, Ok(crate::lan_fence::RECONCILE_RUNNING_AGAIN)) {
                // Atomically moved to IDLE; disarm drop guard so a concurrent new caller is not clobbered.
                std::mem::forget(state_guard);
                break;
            }
        }
    });
    state.track_background_round(round_handle);
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: LAN fence check did not finish: timed out after 30s"
        );
        return false;
    }
    true
}

fn log_startup_isolation(state: &WorkerState, elapsed: Duration) {
    let iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
    let mode = iso.mode.as_deref().unwrap_or("unknown");
    let fence_state = iso
        .fence
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("n/a");
    let fence_err = iso.fence.get("error").and_then(Value::as_str).unwrap_or("");
    let err_suffix = if fence_err.is_empty() {
        String::new()
    } else {
        format!(": {fence_err}")
    };
    let _ = writeln!(
        std::io::stderr(),
        "INFO: Isolation: mode {mode}, fence {fence_state}{err_suffix} ({:.1} s after start)",
        elapsed.as_secs_f64()
    );
}

/// Periodic LAN fence reconcile loop (`app/worker_api.py:_fence_loop`).
pub async fn run_fence_loop(state: Arc<WorkerState>, interval: Duration) {
    let mut shutdown_rx = state.shutdown_rx();
    loop {
        if sleep_or_shutdown(&mut shutdown_rx, interval).await {
            break;
        }
        run_fence_reconcile_isolated(state.clone()).await;
    }
}

/// Compare the exits of the running proxy tunnels with this box's current public address
/// every `proxied.own_ip_check_interval`. A round never overlaps the next one, and a panic
/// in one round does not end the loop.
pub async fn run_own_address_loop(state: Arc<WorkerState>) {
    let mut shutdown_rx = state.shutdown_rx();
    let interval = state.proxied.own_ip_check_interval;
    while !sleep_or_shutdown(&mut shutdown_rx, interval).await {
        let round = state.clone();
        let mut guard = AbortOnDrop(tokio::spawn(async move {
            crate::proxy_tunnel::own_address::check_round(&round).await;
        }));
        if let Err(join_err) = (&mut guard.0).await
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: Own-address check panicked — continuing"
            );
        }
    }
}

async fn run_guard_pass_isolated(state: Arc<WorkerState>) {
    if state.is_shutting_down() {
        return;
    }
    if state
        .fence
        .guard_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Guard pass still running — skipping overlapping pass"
        );
        return;
    }
    let state_for_round = state.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    // Detached task: a 30s wait timeout stops waiting without aborting helper/stop cleanup,
    // while LoopHandles::shutdown tracks and drains it within the shutdown bound.
    let round_handle = tokio::spawn(async move {
        let _flag = ClearFlag(&state_for_round.fence.guard_running);
        let state_inner = state_for_round.clone();
        let mut inner = AbortOnDrop(tokio::spawn(async move {
            crate::lan_fence::guard(&state_inner).await;
            crate::desktops::guard(&state_inner).await;
            state_inner.observe_docker().await;
        }));
        let res = (&mut inner.0).await;
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(std::io::stderr(), "ERROR: Guard pass panicked — continuing");
        }
        let _ = done_tx.send(());
    });
    state.track_background_round(round_handle);
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Fence guard pass did not finish: timed out after 30s"
        );
    }
}

async fn run_hold_direct_earners_isolated(state: Arc<WorkerState>) {
    if state.is_shutting_down() {
        return;
    }
    if state
        .fence
        .hold_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let state_for_round = state.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let round_handle = tokio::spawn(async move {
        let _flag = ClearFlag(&state_for_round.fence.hold_running);
        let state_inner = state_for_round.clone();
        let mut inner = AbortOnDrop(tokio::spawn(async move {
            let _ = hold_direct_earners(&state_inner).await;
        }));
        let res = (&mut inner.0).await;
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: Direct-earner hold pass panicked — continuing"
            );
        }
        let _ = done_tx.send(());
    });
    state.track_background_round(round_handle);
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not check for earners outside a tunnel: timed out after 30s"
        );
    }
}

async fn run_failed_starts_isolated(state: Arc<WorkerState>) {
    if state.is_shutting_down() {
        return;
    }
    if state
        .fence
        .failed_starts_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Failed-start retries still running — skipping overlapping pass"
        );
        return;
    }
    let state_for_round = state.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    // Detached task with its own flag so slow container starts never block the fence guard,
    // while LoopHandles::shutdown tracks and drains it within the shutdown bound.
    let round_handle = tokio::spawn(async move {
        let _flag = ClearFlag(&state_for_round.fence.failed_starts_running);
        let state_inner = state_for_round.clone();
        let mut inner = AbortOnDrop(tokio::spawn(async move {
            let _ = start_failed_starts(&state_inner).await;
        }));
        let res = (&mut inner.0).await;
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: Failed-start retry pass panicked — continuing"
            );
        }
        let _ = done_tx.send(());
    });
    state.track_background_round(round_handle);
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Failed-start retries exceeded 30s — continuing in background"
        );
    }
}

/// Wait-for-Docker + guard / Docker-observer loop (`_wait_for_docker_loop` + `_guard_loop`).
///
/// Always observes Docker immediately on entry so `/api/health` tracks outages even when
/// no external request calls Docker. If Docker starts unreachable (monitor-only), polls
/// until Docker answers, logs recovery, runs `hold_direct_earners`, `reconcile`, `guard`,
/// and `start_failed_starts`, and then continues as the periodic guard/observer loop.
pub async fn run_docker_guard_loop(
    state: Arc<WorkerState>,
    interval: Duration,
    initial_docker_available: bool,
) {
    let mut shutdown_rx = state.shutdown_rx();
    let mut docker_ready = initial_docker_available;
    let startup_ends = Instant::now() + STARTUP_WINDOW;

    if !docker_ready {
        let state_bg = state.clone();
        let mut guard = AbortOnDrop(tokio::spawn(async move {
            let ping = state_bg.docker.ping().await;
            state_bg.record_ping_result(&ping);
            ping.is_ok()
        }));
        docker_ready = (&mut guard.0).await.unwrap_or(false);
    }

    if docker_ready {
        let earner_mode = crate::secret_env::resolve_for_state(&state).await;
        crate::secret_env::log_resolved_mode(&state, earner_mode);
        run_hold_direct_earners_isolated(state.clone()).await;
        refresh_egress_ip(&state).await;
        let started = Instant::now();
        if run_fence_reconcile_isolated(state.clone()).await {
            log_startup_isolation(&state, started.elapsed());
        }
        state.startup.end();
        run_guard_pass_isolated(state.clone()).await;
        run_hold_direct_earners_isolated(state.clone()).await;
        run_failed_starts_isolated(state.clone()).await;
        crate::proxy_tunnel::status::spawn_resume_proxied_work(state.clone());
    } else if state.proxied_only {
        run_hold_direct_earners_isolated(state.clone()).await;
    }

    loop {
        let pause = if docker_ready {
            interval
        } else if Instant::now() < startup_ends {
            interval.min(STARTUP_DOCKER_POLL)
        } else {
            state.startup.end();
            interval
        };
        if sleep_or_shutdown(&mut shutdown_rx, pause).await {
            break;
        }
        if !docker_ready {
            let state_bg = state.clone();
            let mut guard = AbortOnDrop(tokio::spawn(async move {
                let ping = state_bg.docker.ping().await;
                state_bg.record_ping_result(&ping);
                ping.is_ok()
            }));
            let came_back = (&mut guard.0).await.unwrap_or(false);
            if came_back {
                docker_ready = true;
                let access = if state.docker_proxied {
                    "through the socket proxy"
                } else {
                    "direct socket"
                };
                let _ = writeln!(
                    std::io::stderr(),
                    "INFO: Docker: direct ({access}, came back after start)"
                );
                let earner_mode = crate::secret_env::resolve_for_state(&state).await;
                crate::secret_env::log_resolved_mode(&state, earner_mode);
                run_hold_direct_earners_isolated(state.clone()).await;
                refresh_egress_ip(&state).await;
                let started = Instant::now();
                if run_fence_reconcile_isolated(state.clone()).await {
                    log_startup_isolation(&state, started.elapsed());
                }
                state.startup.end();
                run_guard_pass_isolated(state.clone()).await;
                run_hold_direct_earners_isolated(state.clone()).await;
                run_failed_starts_isolated(state.clone()).await;
                crate::proxy_tunnel::status::spawn_resume_proxied_work(state.clone());
            }
        } else {
            run_guard_pass_isolated(state.clone()).await;
            run_hold_direct_earners_isolated(state.clone()).await;
            run_failed_starts_isolated(state.clone()).await;
        }
    }
}
