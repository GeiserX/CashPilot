//! Worker background loop manager (`app/worker_api.py:1221-1580`).
//!
//! Runs the heartbeat loop, the periodic LAN fence reconcile loop, and the
//! Docker observer / guard / wait-for-Docker loop with clean shutdown and
//! panic isolation so a failure or panic in one round never kills a loop.

use std::{
    io::Write,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use cashpilot_health::HeartbeatError;
use cashpilot_worker_runtime::MANAGED_LABEL;
use serde_json::json;

use crate::{
    guards::{self, is_proxied},
    heartbeat::{self, HEARTBEAT_INTERVAL, HeartbeatOutcome},
    state::WorkerState,
};

/// Interval between guard / Docker-observation passes (`lan_fence.GUARD_SECONDS`).
pub const GUARD_INTERVAL: Duration = Duration::from_secs(30);

/// Interval between periodic LAN fence checks (`lan_fence.RECHECK_SECONDS`).
pub const FENCE_RECHECK_INTERVAL: Duration =
    Duration::from_secs(cashpilot_lan_fence::RECHECK_SECONDS);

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
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl LoopHandles {
    /// Wait cleanly for all background loops to stop after `state.request_shutdown()`
    /// has been called. Bounds the wait so a wedged I/O call cannot hang exit forever.
    pub async fn shutdown(mut self, timeout: Duration) {
        let tasks = std::mem::take(&mut self.tasks);
        let wait_all = async {
            for handle in tasks {
                let _ = handle.await;
            }
        };
        let _ = tokio::time::timeout(timeout, wait_all).await;
    }
}

impl Drop for LoopHandles {
    fn drop(&mut self) {
        for handle in &self.tasks {
            handle.abort();
        }
    }
}

/// Spawn all honest background loops for this worker.
pub fn spawn_background_loops(state: Arc<WorkerState>, config: LoopConfig) -> LoopHandles {
    let mut tasks = Vec::new();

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

    // 3. Heartbeat loop (only when CASHPILOT_UI_URL is configured).
    if !state.ui_url.trim().is_empty() {
        let host = heartbeat::ui_host(&state.ui_url);
        let _ = writeln!(
            std::io::stderr(),
            "INFO: Heartbeat enabled -> {host} (every {}s)",
            config.heartbeat_interval.as_secs()
        );
        if state.heartbeat_key().is_none() {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: CASHPILOT_API_KEY not set — heartbeats sent without auth"
            );
        }
        tasks.push(tokio::spawn(run_heartbeat_loop(
            state,
            config.heartbeat_interval,
        )));
    } else {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: No CASHPILOT_UI_URL — running without UI connection"
        );
    }

    LoopHandles { tasks }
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

/// Run one heartbeat round inside an isolated task so a panic or error never kills the loop.
async fn run_heartbeat_round_isolated(state: Arc<WorkerState>) -> Option<HeartbeatOutcome> {
    let state_for_round = state.clone();
    let mut guard = AbortOnDrop(tokio::spawn(async move {
        heartbeat::send_heartbeat(&state_for_round).await
    }));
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

/// Heartbeat loop (`app/worker_api.py:_heartbeat_loop`): sends immediately, confirms new
/// enrolments at once without waiting for the next interval, survives errors/panics, and
/// stops cleanly on shutdown.
pub async fn run_heartbeat_loop(state: Arc<WorkerState>, interval: Duration) {
    let mut shutdown_rx = state.shutdown_rx();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let outcome = run_heartbeat_round_isolated(state.clone()).await;
        if outcome == Some(HeartbeatOutcome::Enrolled) && !*shutdown_rx.borrow() {
            // Confirm the newly issued key at once rather than waiting a full interval.
            let _ = run_heartbeat_round_isolated(state.clone()).await;
        }
        if sleep_or_shutdown(&mut shutdown_rx, interval).await {
            break;
        }
    }
}

/// On a `CASHPILOT_PROXIED_ONLY` worker, stop any direct (non-proxied) managed earner
/// running from this box's own IP (`app/orchestrator.py:hold_direct_earners`).
pub async fn hold_direct_earners(state: &WorkerState) -> Vec<String> {
    if !state.proxied_only {
        return Vec::new();
    }
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true")],
        "status": ["running"],
    });
    let res = state
        .docker
        .list_containers_with_filters(false, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let Ok(containers) = res else {
        return Vec::new();
    };
    let mut stopped = Vec::new();
    for c in containers {
        if is_proxied(&c) {
            continue;
        }
        let name = guards::name_of(&c);
        let id = guards::id_of(&c);
        if id.is_empty() {
            continue;
        }
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Stopping {name}: CASHPILOT_PROXIED_ONLY is set, so direct earners are held"
        );
        match state.docker.stop_container(id, Some(10)).await {
            Ok(()) => stopped.push(name),
            Err(err) => {
                let _ = writeln!(std::io::stderr(), "WARNING: Could not stop {name}: {err}");
            }
        }
    }
    stopped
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

async fn run_fence_reconcile_isolated(state: Arc<WorkerState>) {
    if state
        .fence
        .reconcile_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Fence reconcile still running — skipping overlapping pass"
        );
        return;
    }
    let state_for_round = state.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    // Detached task: a 30s wait timeout stops waiting without aborting helper cleanup.
    tokio::spawn(async move {
        let _flag = ClearFlag(&state_for_round.fence.reconcile_running);
        let state_inner = state_for_round.clone();
        let res = tokio::spawn(async move {
            crate::lan_fence::reconcile(&state_inner).await;
        })
        .await;
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: Fence reconcile panicked — continuing"
            );
        }
        let _ = done_tx.send(());
    });
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Fence reconcile exceeded 30s — continuing in background"
        );
    }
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

async fn run_guard_pass_isolated(state: Arc<WorkerState>) {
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
    // Detached task: a 30s wait timeout stops waiting without aborting helper/stop cleanup.
    tokio::spawn(async move {
        let _flag = ClearFlag(&state_for_round.fence.guard_running);
        let state_inner = state_for_round.clone();
        let res = tokio::spawn(async move {
            state_inner.observe_docker().await;
            crate::lan_fence::guard(&state_inner).await;
            let _ = hold_direct_earners(&state_inner).await;
        })
        .await;
        if let Err(join_err) = res
            && join_err.is_panic()
        {
            let _ = writeln!(std::io::stderr(), "ERROR: Guard pass panicked — continuing");
        }
        let _ = done_tx.send(());
    });
    if tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .is_err()
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Guard pass exceeded 30s — continuing in background"
        );
    }
}

/// Wait-for-Docker + guard / Docker-observer loop (`_wait_for_docker_loop` + `_guard_loop`).
///
/// Always observes Docker immediately on entry so `/api/health` tracks outages even when
/// no external request calls Docker. If Docker starts unreachable (monitor-only), polls
/// until Docker answers, logs recovery, runs `reconcile`, `guard`, and `hold_direct_earners`,
/// and then continues as the periodic guard/observer loop.
pub async fn run_docker_guard_loop(
    state: Arc<WorkerState>,
    interval: Duration,
    initial_docker_available: bool,
) {
    let mut shutdown_rx = state.shutdown_rx();
    let mut docker_ready = initial_docker_available;

    if docker_ready {
        refresh_egress_ip(&state).await;
        run_fence_reconcile_isolated(state.clone()).await;
        run_guard_pass_isolated(state.clone()).await;
        crate::proxy_tunnel::status::spawn_resume_proxied_work(state.clone());
    } else {
        // Immediate observation records an initial Docker outage for `/api/health`.
        let state_bg = state.clone();
        let mut guard = AbortOnDrop(tokio::spawn(async move {
            state_bg.observe_docker().await;
        }));
        let _ = (&mut guard.0).await;
    }

    loop {
        if sleep_or_shutdown(&mut shutdown_rx, interval).await {
            break;
        }
        if !docker_ready {
            let state_bg = state.clone();
            let mut guard = AbortOnDrop(tokio::spawn(async move {
                let ping = state_bg.docker.ping().await;
                state_bg.record_docker_result(&ping);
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
                refresh_egress_ip(&state).await;
                run_fence_reconcile_isolated(state.clone()).await;
                run_guard_pass_isolated(state.clone()).await;
                crate::proxy_tunnel::status::spawn_resume_proxied_work(state.clone());
            }
        } else {
            run_guard_pass_isolated(state.clone()).await;
        }
    }
}
