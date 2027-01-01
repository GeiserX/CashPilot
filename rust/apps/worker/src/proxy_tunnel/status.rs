//! Heartbeat inventory (`status_with_inventory`), background recovery of down tunnels
//! and restarting tunnels (`_replace_restarting_tunnels`, `_start_down_tunnel`, `_recover`),
//! and startup/Docker-up resumption (`spawn_resume_proxied_work`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cashpilot_tunnel_spec::{
    LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL, earner_name, redact,
    shared_tunnel_name, tunnel_name, with_digest,
};
use serde_json::{Map, Value, json};

use crate::deploy::REPLACED_SUFFIX;
use crate::guards::{id_of, label, name_of, status_of, stop_timeout};
use crate::i18n::t;
use crate::state::WorkerState;

use super::gate;
use super::legacy;
use super::markers;
use super::move_engine::{self, StartApproval};
use super::recovery;
use super::sidecar::{
    self, LIVE_STATES, age_seconds, image_of, is_earner, is_shared, is_tunnel, is_tunnel_for,
    own_key, started_at, tunnel_id_of,
};
use super::tunnel_mgr::{self, EnsureTunnelOpts};
use super::watchdog;
use super::{
    MOVING_SUFFIX, ProxyError, REPLACE_PULL_SECONDS, RETIRED_SUFFIX, ReplacementFailure,
    SIDECAR_STOP_SECONDS, STAGED_STALE_SECONDS, STAGED_SUFFIX, STATUS_SWAP_WAIT,
};

/// Why recovery left a container alone: it is not the one this worker saved.
pub(super) fn recovery_skipped() -> (String, Option<Value>) {
    let key = "reason.tunnel.recovery_skipped_target_changed";
    (t(key, json!({})), Some(json!({"code": key, "params": {}})))
}

/// Why the last replacement of tunnel `tid` itself failed. The tunnel that another one waits for
/// carries that one's failure too, for the pause only (`_own_replacement_failure`).
pub(super) fn own_replacement_failure(
    state: &WorkerState,
    tid: &str,
) -> Option<(String, Option<Value>)> {
    let failed = state
        .proxied
        .replace_failed
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    failed
        .get(tid)
        .filter(|f| f.source_id == tid)
        .map(|f| (f.reason.clone(), f.reason_wire.clone()))
}

/// When a replacement of tunnel `tid` last failed.
fn failed_at(state: &WorkerState, tid: &str) -> Option<Instant> {
    let failed = state
        .proxied
        .replace_failed
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    failed.get(tid).map(|f| f.attempted_at)
}

fn on_cooldown(state: &WorkerState, tid: &str) -> bool {
    failed_at(state, tid).is_some_and(|at| at.elapsed() < Duration::from_secs(STAGED_STALE_SECONDS))
}

/// Whether the heartbeat can replace older tunnel `c` on its own: a copy in it should run, and it
/// has an exit or is down.
async fn drives_its_replacement(state: &WorkerState, c: &Value) -> bool {
    tunnel_mgr::replaced_before_use(c)
        && settled(state, c, true).await
        && (status_of(c) != "running" || sidecar::read_exit(state, c, true).await.is_some())
}

/// List and inspect every managed proxied container so no inspect-only field is read from list items.
async fn list_inspected_proxied(state: &WorkerState) -> Result<Vec<Value>, ProxyError> {
    let listed = state.docker.list_containers(true).await?;
    let mut out = Vec::new();
    for item in listed {
        if label(&item, LABEL_MANAGED) == Some("true") && label(&item, LABEL_PROXY).is_some() {
            match state.docker.inspect_container(id_of(&item)).await {
                Ok(inspected) => out.push(inspected),
                Err(cashpilot_worker_runtime::DockerError::NotFound(_)) => continue,
                Err(err) => return Err(ProxyError::Docker(err)),
            }
        }
    }
    Ok(out)
}

/// One entry per proxied copy on this worker (`status`).
pub async fn status(
    state: &Arc<WorkerState>,
    collect_stats: bool,
) -> Result<Vec<Value>, ProxyError> {
    Ok(status_with_inventory(state, collect_stats).await?.0)
}

/// One entry per proxied copy on this worker, plus whether the final inventory list succeeded (`status_with_inventory`).
pub async fn status_with_inventory(
    state: &Arc<WorkerState>,
    collect_stats: bool,
) -> Result<(Vec<Value>, bool), ProxyError> {
    replace_soon(state.clone());
    status_with_inventory_inner(state, Some(state.clone()), collect_stats).await
}

/// Same as `status_with_inventory` for callers holding `&WorkerState`.
pub async fn status_with_inventory_ref(
    state: &WorkerState,
    collect_stats: bool,
) -> Result<(Vec<Value>, bool), ProxyError> {
    status_with_inventory_inner(state, None, collect_stats).await
}

async fn status_with_inventory_inner(
    state: &WorkerState,
    bg_state: Option<Arc<WorkerState>>,
    collect_stats: bool,
) -> Result<(Vec<Value>, bool), ProxyError> {
    let swap_guard = tokio::time::timeout(STATUS_SWAP_WAIT, state.proxied.swap_lock.lock())
        .await
        .map_err(|_| {
            ProxyError::tunnel(t(
                "err.proxy_tunnel.change_proxy_s_tunnel_moving",
                json!({}),
            ))
        })?;
    let res = status_inner(state, bg_state.as_ref(), collect_stats).await;
    drop(swap_guard);
    match res {
        Ok((rows, listed, down_tunnels)) => {
            for (tunnel_c, pid, ename, clone_id) in down_tunnels {
                if state.is_shutting_down() {
                    break;
                }
                if let Some(ref arc) = bg_state {
                    let st = arc.clone();
                    state.track_background_round(tokio::spawn(async move {
                        start_down_tunnel(&st, &tunnel_c, pid, &ename, clone_id.as_deref()).await;
                    }));
                } else {
                    start_down_tunnel(state, &tunnel_c, pid, &ename, clone_id.as_deref()).await;
                }
            }
            Ok((rows, listed))
        }
        Err(err) => Err(err),
    }
}

/// Whether an isolated copy's gate reports its WireGuard server went quiet (`pt.py:6445-6458`).
async fn gate_stale(state: &WorkerState, sidecar_c: Option<&Value>) -> bool {
    let Some(t_c) = sidecar_c else {
        return false;
    };
    if !gate::is_isolated(Some(t_c)) {
        return false;
    }
    let Ok(Some(g)) = gate::gate_of(state, t_c).await else {
        return false;
    };
    sidecar::read_exit(state, &g, false)
        .await
        .and_then(|info| info.get("stale").and_then(Value::as_bool))
        .unwrap_or(false)
}

async fn status_inner(
    state: &WorkerState,
    bg_state: Option<&Arc<WorkerState>>,
    collect_stats: bool,
) -> Result<(Vec<Value>, bool, Vec<recovery::DownTunnelStart>), ProxyError> {
    let mut found = list_inspected_proxied(state).await.map_err(|err| {
        ProxyError::tunnel(t(
            "err.proxy_tunnel.could_not_list_proxied_copies",
            json!({"exc": redact::redact(&err.message(), &[])}),
        ))
    })?;

    let mut down_tunnels: Vec<recovery::DownTunnelStart> = Vec::new();
    let mut conflicts: BTreeMap<String, String> = BTreeMap::new();
    let recovered = recovery::recover_moves_collecting(
        state,
        None,
        Some(&mut conflicts),
        Some(&found),
        Some(&mut down_tunnels),
    )
    .await;
    if !recovered.is_empty()
        && let Ok(refreshed) = list_inspected_proxied(state).await
    {
        found = refreshed;
    }

    let replaced_asides: Vec<Value> = found
        .iter()
        .filter(|c| name_of(c).ends_with(REPLACED_SUFFIX) && is_earner(Some(c)))
        .cloned()
        .collect();
    if !replaced_asides.is_empty() {
        for aside in &replaced_asides {
            let cname = name_of(aside);
            let canonical = cname.strip_suffix(REPLACED_SUFFIX).unwrap_or(&cname);
            if let Some(conflict) = recovery::settle_replaced_unless_busy(state, aside).await {
                conflicts.insert(canonical.to_owned(), conflict);
            }
        }
        if let Ok(refreshed) = list_inspected_proxied(state).await {
            found = refreshed;
        }
    }

    let mut stuck: HashMap<String, Value> = HashMap::new();
    let every_earner: Vec<&Value> = found
        .iter()
        .filter(|c| label(c, LABEL_ROLE) != Some(ROLE_TUNNEL))
        .collect();
    for container in &found {
        let cname = name_of(container);
        if cname.ends_with(STAGED_SUFFIX)
            && label(container, LABEL_ROLE) == Some(ROLE_TUNNEL)
            && age_seconds(container) >= state.proxied.staged_stale_seconds as f64
            && !markers::promotion_pending(
                &state.data_dir,
                cname.strip_suffix(STAGED_SUFFIX).unwrap_or(&cname),
            )
        {
            let cid = id_of(container);
            if every_earner.iter().any(|e| tunnel_id_of(e) == cid) {
                if let Some((reason, reason_wire)) =
                    recovery::finish_stale_staged(state, container).await
                {
                    let mut obj = Map::new();
                    obj.insert("tunnel".into(), json!(cname));
                    obj.insert("age_seconds".into(), json!(age_seconds(container) as i64));
                    obj.insert("reason".into(), json!(reason));
                    if let Some(wire) = reason_wire {
                        obj.insert("reason_wire".into(), wire);
                    }
                    stuck.insert(cid.to_owned(), Value::Object(obj));
                }
            } else {
                let _ = sidecar::remove_quietly(state, container, SIDECAR_STOP_SECONDS, true, true)
                    .await;
            }
        }
    }

    let listed = match list_inspected_proxied(state).await {
        Ok(refreshed) => {
            found = refreshed;
            true
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not refresh the proxied-copy inventory: {}",
                redact::redact(&err.message(), &[])
            );
            false
        }
    };

    let tunnel_owners: HashMap<String, Option<String>> = found
        .iter()
        .filter(|c| is_shared(Some(c), None))
        .map(|c| (id_of(c).to_owned(), own_key(Some(c)).map(str::to_owned)))
        .collect();

    let mut tunnels: HashMap<String, Value> = HashMap::new();
    let mut earners: Vec<Value> = Vec::new();
    let mut asides: HashMap<(String, String), Value> = HashMap::new();
    let mut halves: HashMap<(String, String), Value> = HashMap::new();

    for container in &found {
        let cname = name_of(container);
        if cname.ends_with(STAGED_SUFFIX) || cname.ends_with(MOVING_SUFFIX) {
            if is_earner(Some(container)) {
                let key = (
                    label(container, LABEL_SERVICE).unwrap_or("").to_owned(),
                    label(container, LABEL_PROXY).unwrap_or("").to_owned(),
                );
                if !halves.contains_key(&key) || cname.ends_with(MOVING_SUFFIX) {
                    halves.insert(key, container.clone());
                }
            }
            continue;
        }
        if label(container, LABEL_ROLE) == Some(ROLE_TUNNEL) {
            tunnels.insert(id_of(container).to_owned(), container.clone());
        } else if !cname.ends_with(REPLACED_SUFFIX) {
            earners.push(container.clone());
        } else if is_earner(Some(container)) {
            let key = (
                label(container, LABEL_SERVICE).unwrap_or("").to_owned(),
                label(container, LABEL_PROXY).unwrap_or("").to_owned(),
            );
            asides.insert(key, container.clone());
        }
    }

    let mut pairs: BTreeMap<(String, String), (Option<Value>, Option<Value>)> = BTreeMap::new();
    let mut used: HashSet<String> = HashSet::new();

    for earner in &earners {
        let slug = label(earner, LABEL_SERVICE).unwrap_or("").to_owned();
        let pid_str = label(earner, LABEL_PROXY).unwrap_or("").to_owned();
        let tid = tunnel_id_of(earner);
        let mut tun = tunnels.get(tid).cloned();
        if tun.is_none()
            && let Ok(pid) = pid_str.parse::<i64>()
        {
            let expected_legacy = tunnel_name(&slug, pid);
            tun = tunnels
                .values()
                .find(|t_c| name_of(t_c) == expected_legacy)
                .cloned();
        }
        if let Some(ref t_c) = tun {
            used.insert(id_of(t_c).to_owned());
        }
        pairs.insert((slug, pid_str), (Some(earner.clone()), tun));
    }

    let mut unproven: BTreeSet<(String, String)> = BTreeSet::new();
    for (key, aside) in &asides {
        let holder = pairs.get(key).and_then(|(e, _)| e.as_ref());
        let replaced = match holder {
            None => true,
            Some(h) if id_of(h) != id_of(aside) => {
                recovery::aside_is_copy(state, h, aside).unwrap_or(true)
            }
            Some(_) => false,
        };
        if replaced {
            let tun = tunnels.get(tunnel_id_of(aside)).cloned();
            if let Some(ref t_c) = tun {
                used.insert(id_of(t_c).to_owned());
            }
            pairs.insert(key.clone(), (Some(aside.clone()), tun));
            unproven.insert(key.clone());
        }
    }

    for (key, half) in &halves {
        let holder = pairs.get(key).and_then(|(e, _)| e.as_ref());
        let hname = name_of(half);
        let moving = hname.ends_with(MOVING_SUFFIX);
        if moving {
            let canonical = hname.strip_suffix(MOVING_SUFFIX).unwrap_or(&hname);
            let staged_name = format!("{canonical}{STAGED_SUFFIX}");
            let has_staged = found.iter().any(|c| name_of(c) == staged_name);
            if recovery::committed_move(state, canonical, holder, half, has_staged).as_deref()
                == Some("committed")
            {
                continue;
            }
        }
        if moving || holder.is_none() {
            let tun = tunnels.get(tunnel_id_of(half)).cloned();
            if let Some(ref t_c) = tun {
                used.insert(id_of(t_c).to_owned());
            }
            pairs.insert(key.clone(), (Some(half.clone()), tun));
            unproven.insert(key.clone());
        }
    }

    for tunnel in tunnels.values() {
        let tid = id_of(tunnel);
        if !used.contains(tid)
            && is_shared(Some(tunnel), None)
            && age_seconds(tunnel) >= state.proxied.staged_stale_seconds as f64
        {
            recovery::drop_empty_shared(state, tunnel).await;
            continue;
        }
        if !used.contains(tid) && !is_shared(Some(tunnel), None) {
            let key = (
                label(tunnel, LABEL_SERVICE).unwrap_or("").to_owned(),
                label(tunnel, LABEL_PROXY).unwrap_or("").to_owned(),
            );
            pairs.entry(key).or_insert((None, Some(tunnel.clone())));
        }
    }

    let mut trips: HashSet<String> = HashSet::new();
    let recorded_now = watchdog::record_unrecorded_trips(state);
    watchdog::drop_cleared_trips(state);
    let mut watchdog_held: BTreeSet<String> = state
        .proxied
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Ok(disk_trips) = markers::tripped_copies(&state.proxied, &state.data_dir) {
        watchdog_held.extend(disk_trips);
    }

    for (key, (earner, sidecar_c)) in &pairs {
        let Some(t_c) = sidecar_c else { continue };
        if unproven.contains(key) {
            continue;
        }
        let Ok(pid) = key.1.parse::<i64>() else {
            continue;
        };
        match watchdog::tripped(state, Some(t_c)).await {
            Ok(true) => {
                if let Ok(true) = watchdog::hold_tripped(state, t_c, earner.as_ref(), pid).await {
                    trips.insert(id_of(t_c).to_owned());
                }
            }
            Ok(false) => {
                if gate::is_isolated(Some(t_c))
                    && status_of(t_c) == "running"
                    && !gate::gate_running(state, t_c).await.unwrap_or(true)
                {
                    watchdog::stop_gateless(state, t_c, pid).await;
                }
            }
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not check the watchdog of {}: {}",
                    name_of(t_c),
                    redact::redact(&err.to_string(), &[])
                );
            }
        }
    }

    if !watchdog_held.is_empty() {
        let all_earners: Vec<Value> = found
            .iter()
            .filter(|c| is_earner(Some(c)))
            .cloned()
            .collect();
        watchdog::stop_watchdog_held(state, &all_earners, &watchdog_held).await;
    }

    if !recorded_now.is_empty() {
        let running: BTreeSet<String> = found
            .iter()
            .filter(|c| is_earner(Some(c)) && LIVE_STATES.contains(&status_of(c)))
            .map(watchdog::watchdog_name)
            .collect();
        let mut unrec = state
            .proxied
            .trips_unrecorded
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for name in recorded_now {
            if !running.contains(&name) {
                unrec.remove(&name);
            }
        }
    }

    recovery::sweep_gates(state).await;

    let stopped = markers::held(&state.proxied, &state.data_dir).ok();
    for (key, (earner, sidecar_c)) in &pairs {
        if let Some(ref stopped_set) = stopped
            && let Some(e) = earner
            && let Some(t_c) = sidecar_c
            && is_shared(Some(t_c), None)
            && !tunnel_mgr::replaced_before_use(t_c)
            && !unproven.contains(key)
            && status_of(t_c) == "exited"
            && let Ok(pid) = key.1.parse::<i64>()
        {
            let ename = name_of(e);
            let failed =
                markers::recorded_failed(&state.data_dir, &ename, id_of(e)).unwrap_or(true);
            if !conflicts.contains_key(&ename) && !stopped_set.contains(&ename) && !failed {
                down_tunnels.push((t_c.clone(), pid, ename, None));
            }
        }
    }

    let mut live_tunnels: HashMap<String, String> = HashMap::new();
    let mut exits: HashMap<String, Option<Value>> = HashMap::new();
    for (_, sidecar_c) in pairs.values() {
        if let Some(t_c) = sidecar_c {
            let tid = id_of(t_c).to_owned();
            live_tunnels
                .entry(tid.clone())
                .or_insert_with(|| status_of(t_c).to_owned());
            if let std::collections::hash_map::Entry::Vacant(e) = exits.entry(tid) {
                let info = sidecar::read_exit(state, t_c, true).await;
                e.insert(info);
            }
        }
    }
    // Byte counts of live sidecars (`proxy_tunnel.py:6859-6860`, `orchestrator.py:6710-6741`).
    let stats = if collect_stats && !live_tunnels.is_empty() {
        let targets: Vec<(String, String)> = live_tunnels.into_iter().collect();
        if let Some(arc) = bg_state {
            crate::status::collect_stats_bulk(arc, &targets).await
        } else {
            let mut out = HashMap::with_capacity(targets.len());
            for (id, st) in targets {
                let s = crate::status::collect_stats_one(state, &id, &st).await;
                out.insert(id, s);
            }
            out
        }
    } else {
        HashMap::new()
    };

    let recorded_map = markers::recorded_containers(&state.data_dir);
    let mut out: Vec<Value> = Vec::new();
    for ((slug, proxy_id_str), (earner, sidecar_c)) in &pairs {
        let Ok(pid) = proxy_id_str.parse::<i64>() else {
            continue;
        };
        let exit_info = sidecar_c
            .as_ref()
            .and_then(|t_c| exits.get(id_of(t_c)).and_then(Clone::clone));
        let is_aside = unproven.contains(&(slug.clone(), proxy_id_str.clone()));
        let failed = if !is_aside && let Some(e) = earner {
            markers::recorded_failed(&state.data_dir, &name_of(e), id_of(e)).unwrap_or(true)
        } else {
            false
        };
        let cname = if !is_aside && let Some(e) = earner {
            name_of(e)
        } else {
            earner_name(slug, pid)
        };
        let mut conflict = conflicts.get(&cname).cloned();
        if let Some(e) = earner
            && !is_aside
            && conflict.is_none()
            && failed
            && let Err(ProxyError::RecoveryConflict { message }) =
                move_engine::require_resolved_deploy(state, e, None)
        {
            let _ = writeln!(std::io::stderr(), "WARNING: {message}");
            conflict = Some(message);
        }

        if conflict.is_none()
            && !is_aside
            && let Some(e) = earner
            && let Some(t_c) = sidecar_c
            && (failed || move_engine::earner_action(e, t_c, exit_info.is_some()).is_some())
        {
            recover_earner_with_bg(state, bg_state, e, t_c, slug, pid, exit_info.is_some()).await;
        }

        let short_id = |c: Option<&Value>| -> String {
            c.map(|v| id_of(v).chars().take(12).collect())
                .unwrap_or_default()
        };
        let mut entry = Map::new();
        entry.insert("slug".into(), json!(slug));
        entry.insert("proxy_id".into(), json!(pid));
        entry.insert("name".into(), json!(cname));
        entry.insert(
            "status".into(),
            json!(earner.as_ref().map(status_of).unwrap_or("missing")),
        );
        entry.insert("container_id".into(), json!(short_id(earner.as_ref())));
        entry.insert(
            "image".into(),
            json!(earner.as_ref().map(image_of).unwrap_or("")),
        );
        entry.insert(
            "tunnel_status".into(),
            json!(sidecar_c.as_ref().map(status_of).unwrap_or("missing")),
        );
        entry.insert(
            "tunnel_container_id".into(),
            json!(short_id(sidecar_c.as_ref())),
        );
        entry.insert(
            "tunnel_started_at".into(),
            json!(sidecar_c.as_ref().map(started_at).unwrap_or("")),
        );
        entry.insert(
            "tunnel_shared".into(),
            json!(
                sidecar_c
                    .as_ref()
                    .is_some_and(|t_c| is_shared(Some(t_c), None))
            ),
        );
        entry.insert(
            "isolated".into(),
            json!(gate::is_isolated(sidecar_c.as_ref())),
        );
        let is_tripped = sidecar_c
            .as_ref()
            .is_some_and(|t_c| trips.contains(id_of(t_c)))
            || watchdog_held.contains(&cname);
        entry.insert("tripped".into(), json!(is_tripped));
        let (net_rx, net_tx) = sidecar_c
            .as_ref()
            .and_then(|t_c| stats.get(id_of(t_c)))
            .map(|s| (s.net_rx_bytes, s.net_tx_bytes))
            .unwrap_or((None, None));
        entry.insert("net_rx_bytes".into(), json!(net_rx));
        entry.insert("net_tx_bytes".into(), json!(net_tx));
        entry.insert(
            "exit_ip".into(),
            exit_info
                .as_ref()
                .and_then(|e| e.get("ip").cloned())
                .unwrap_or(Value::Null),
        );
        entry.insert(
            "exit_country".into(),
            exit_info
                .as_ref()
                .and_then(|e| e.get("country").cloned())
                .unwrap_or(Value::Null),
        );
        let stale = exit_info.is_some()
            && (exit_info
                .as_ref()
                .is_some_and(|e| e.get("stale").and_then(Value::as_bool).unwrap_or(false))
                || gate_stale(state, sidecar_c.as_ref()).await);
        entry.insert("exit_stale".into(), json!(stale));

        if is_aside
            && let Some(e) = earner
            && tunnel_owners
                .get(tunnel_id_of(e))
                .and_then(|o| o.as_deref())
                == Some(slug.as_str())
        {
            entry.insert("routed_move".into(), json!(true));
        }
        if let Some(ref conf) = conflict {
            entry.insert("recovery_skipped".into(), json!(conf));
        } else if let Some(t_c) = sidecar_c {
            let tid = id_of(t_c);
            let waits_for = state
                .proxied
                .replace_waiting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(tid)
                .cloned();
            let fail_info = own_replacement_failure(state, tid)
                .or_else(|| own_replacement_failure(state, waits_for.as_deref()?));
            if let Some((reason, reason_wire)) = fail_info {
                entry.insert("recovery_skipped".into(), json!(reason));
                if let Some(wire) = reason_wire {
                    entry.insert("recovery_skipped_wire".into(), wire);
                }
            }
        }

        let saved = earner.as_ref().and_then(|e| recorded_map.get(&name_of(e)));
        let mut identity_proven = !is_aside;
        if identity_proven
            && let Some(e) = earner
            && saved.map(String::as_str) != Some(id_of(e))
            && let Ok((_, _, clone_id, phase)) = markers::move_record(&state.data_dir, &name_of(e))
            && id_of(e) == clone_id
            && matches!(
                phase.as_str(),
                "started-and-ready" | "committed" | "original-removed"
            )
        {
            identity_proven = false;
        }
        if identity_proven && let Some(s) = saved {
            entry.insert("recorded_container".into(), json!(s));
        }
        if let Some(ref stopped_set) = stopped
            && earner.is_some()
        {
            entry.insert("held".into(), json!(stopped_set.contains(&cname)));
        }
        // Keyed hash of the device IDs this copy runs with (`proxy_tunnel.py:6954-6957`,
        // `orchestrator.py:6792-6823`).
        if let Some(e) = earner
            && identity_proven
            && !failed
            && conflict.is_none()
            && let Some(digest) =
                crate::identity::container_identity_digest(state, id_of(e), slug).await
        {
            entry.insert("identity_digest".into(), json!(digest));
        }
        if sidecar_c.is_none()
            && let Some(e) = earner
            && let Some(change) = stuck.get(tunnel_id_of(e))
        {
            entry.insert("tunnel_change".into(), change.clone());
        }
        out.push(Value::Object(entry));
    }

    Ok((out, listed, down_tunnels))
}

/// Start, restart, stop, or remove a failed first-deploy earner (`_recover` / `_start_when_ready`).
pub async fn recover_earner(
    state: &WorkerState,
    earner: &Value,
    sidecar_c: &Value,
    slug: &str,
    proxy_id: i64,
    ready: bool,
) {
    recover_earner_with_bg(state, None, earner, sidecar_c, slug, proxy_id, ready).await;
}

async fn recover_earner_with_bg(
    state: &WorkerState,
    bg_state: Option<&Arc<WorkerState>>,
    earner: &Value,
    sidecar_c: &Value,
    slug: &str,
    proxy_id: i64,
    ready: bool,
) {
    let lock = state.proxied.proxy_lock(proxy_id);
    let Ok(guard) = lock.try_lock_owned() else {
        return;
    };
    let listed_name = name_of(earner);
    if markers::held(&state.proxied, &state.data_dir)
        .map(|s| s.contains(&listed_name))
        .unwrap_or(true)
    {
        return;
    }
    let Ok(earner) = state.docker.inspect_container(id_of(earner)).await else {
        return;
    };
    if name_of(&earner) != listed_name {
        return;
    }
    let aside =
        match sidecar::get_container(state, &format!("{listed_name}{REPLACED_SUFFIX}")).await {
            Ok(c) => c,
            Err(_) => return,
        };
    if let Err(err) = move_engine::require_resolved_deploy(state, &earner, aside.as_ref()) {
        let _ = writeln!(std::io::stderr(), "WARNING: {}", err.message());
        return;
    }
    let failed = match aside.as_ref() {
        Some(a) => move_engine::aside_is_copy(state, &earner, a),
        None => markers::recorded_failed(&state.data_dir, &listed_name, id_of(&earner)),
    };
    let failed = match failed {
        Ok(v) => v,
        Err(exc) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read which replacements failed ({exc}); not starting {listed_name}"
            );
            return;
        }
    };
    if failed && aside.is_some() {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Not starting {listed_name}: a failed deploy left it, and the copy it replaced is aside"
        );
        return;
    }
    if failed {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Not starting {listed_name}: a failed deploy left it; removing it"
        );
        if sidecar::remove_quietly(state, &earner, 2, false, false)
            .await
            .is_ok()
        {
            let eid = id_of(&earner);
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                markers::FAILED_MARKER,
                eid,
                false,
                false,
            );
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                markers::NEW_MARKER,
                &listed_name,
                false,
                false,
            );
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                markers::NEW_MARKER,
                &markers::new_key(&listed_name, eid),
                false,
                false,
            );
            markers::forget_created(&state.proxied, &state.data_dir, &listed_name, "none", eid);
        }
        return;
    }
    if tunnel_mgr::replaced_before_use(sidecar_c) {
        return;
    }
    let Ok(mut sidecar_now) = state.docker.inspect_container(id_of(sidecar_c)).await else {
        return;
    };
    let ready_now = if ready {
        sidecar::read_exit(state, &sidecar_now, true)
            .await
            .is_some()
    } else {
        false
    };
    match move_engine::earner_action(&earner, &sidecar_now, ready_now) {
        Some("stop") => {
            let Ok(reloaded) = state.docker.inspect_container(id_of(&sidecar_now)).await else {
                return;
            };
            sidecar_now = reloaded;
            let run = started_at(&sidecar_now).to_owned();
            let missing = sidecar::ready_missing(state, &sidecar_now).await;
            let Ok(reloaded2) = state.docker.inspect_container(id_of(&sidecar_now)).await else {
                return;
            };
            if !missing
                || started_at(&reloaded2) != run
                || move_engine::earner_action(&earner, &reloaded2, false) != Some("stop")
            {
                return;
            }
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: {listed_name} runs in a run of its tunnel that has not proved an exit; stopping it"
            );
            let _ = state
                .docker
                .stop_container(id_of(&earner), Some(stop_timeout(state, slug)))
                .await;
        }
        Some(action @ ("start" | "restart")) => {
            let restart = action == "restart";
            if let Ok(sidecar::StartOutcome::Unanswered(settlement)) =
                sidecar::start_in_ready_run_with_wait(
                    state,
                    &earner,
                    &sidecar_now,
                    slug,
                    restart,
                    bg_state.is_none(),
                )
                .await
            {
                if let Some(arc) = bg_state {
                    let st = Arc::clone(arc);
                    arc.track_background_round(tokio::spawn(async move {
                        let _keep_proxy_lock = guard;
                        let _ = settlement.settle(&st).await;
                    }));
                } else {
                    let _ = settlement.settle(state).await;
                }
            }
        }
        _ => {}
    }
}

/// Start a down shared tunnel whose copy should run (`_start_down_tunnel`).
pub async fn start_down_tunnel(
    state: &WorkerState,
    tunnel: &Value,
    proxy_id: i64,
    name: &str,
    move_clone_id: Option<&str>,
) {
    let lock = state.proxied.proxy_lock(proxy_id);
    let Ok(guard) = lock.try_lock_owned() else {
        return;
    };
    if markers::held(&state.proxied, &state.data_dir)
        .map(|s| s.contains(name))
        .unwrap_or(true)
    {
        return;
    }
    let tid = id_of(tunnel).to_owned();
    let Ok(reloaded) = state.docker.inspect_container(&tid).await else {
        return;
    };
    if tunnel_mgr::replaced_before_use(&reloaded) {
        return;
    }
    let final_name = shared_tunnel_name(proxy_id, own_key(Some(&reloaded)));
    if move_clone_id.is_none()
        && name_of(&reloaded) == tunnel_mgr::replacement_backup_name(&final_name, &reloaded)
    {
        return;
    }
    let mut clone_c: Option<Value> = None;
    if let Some(cid) = move_clone_id {
        let Ok(Some(cl)) = sidecar::get_container(state, name).await else {
            return;
        };
        if !is_shared(Some(&reloaded), Some(proxy_id))
            || id_of(&cl) != cid
            || tunnel_id_of(&cl) != tid
        {
            return;
        }
        clone_c = Some(cl);
    }
    let restart_inner = clone_c.is_some()
        && status_of(&reloaded) == "running"
        && gate::is_isolated(Some(&reloaded))
        && !gate::gate_running(state, &reloaded).await.unwrap_or(true);
    if (status_of(&reloaded) != "exited" && !restart_inner)
        || watchdog::tripped(state, Some(&reloaded))
            .await
            .unwrap_or(true)
    {
        return;
    }

    if restart_inner && let Some(ref cl) = clone_c {
        if let Ok(re_cl) = state.docker.inspect_container(id_of(cl)).await
            && LIVE_STATES.contains(&status_of(&re_cl))
        {
            let slug = label(&re_cl, LABEL_SERVICE).unwrap_or("");
            let _ = state
                .docker
                .stop_container(id_of(&re_cl), Some(stop_timeout(state, slug)))
                .await;
        }
        let _ = state
            .docker
            .stop_container(&tid, Some(SIDECAR_STOP_SECONDS))
            .await;
        let Ok(re_t) = state.docker.inspect_container(&tid).await else {
            return;
        };
        if status_of(&re_t) != "exited"
            || watchdog::tripped(state, Some(&re_t)).await.unwrap_or(true)
        {
            return;
        }
    }
    let mut started = false;
    if sidecar::refresh_proxy_ip(state, &reloaded).await.is_ok()
        && gate::gate_up(state, &reloaded, true, None, None)
            .await
            .is_ok()
        && state.docker.start_container(&tid).await.is_ok()
    {
        started = true;
    } else if let Ok(re_t) = state.docker.inspect_container(&tid).await
        && !LIVE_STATES.contains(&status_of(&re_t))
    {
        let _ = gate::stop_gate(state, &re_t, false).await;
    }
    drop(guard);
    if started {
        crate::lan_fence::tunnel_started(state).await;
    }
}

/// Whether a copy in `tunnel` (which is ready) needs starting or restarting (`_must_start`).
pub async fn must_start(state: &WorkerState, tunnel: &Value) -> Result<bool, ProxyError> {
    let stopped = markers::held(&state.proxied, &state.data_dir)?;
    let members = sidecar::members(state, tunnel).await?;
    Ok(members.iter().any(|m| {
        !stopped.contains(&name_of(m))
            && matches!(
                move_engine::earner_action(m, tunnel, true),
                Some("start" | "restart")
            )
    }))
}

/// Whether every copy in `tunnel` is settled and (when required) at least one wants to run (`_settled`).
pub async fn settled(state: &WorkerState, tunnel: &Value, require_wanted: bool) -> bool {
    let Ok(members) = sidecar::members(state, tunnel).await else {
        return false;
    };
    if (require_wanted && members.is_empty())
        || move_engine::moving_copies(state, tunnel, None)
            .await
            .map(|s| !s.is_empty())
            .unwrap_or(true)
    {
        return false;
    }
    let Ok(stopped) = markers::held(&state.proxied, &state.data_dir) else {
        return false;
    };
    let active: Vec<Value> = members
        .into_iter()
        .filter(|m| !watchdog::is_committed_leftover_sync(state, m))
        .collect();
    for m in &active {
        let mname = name_of(m);
        if mname.ends_with(STAGED_SUFFIX)
            || mname.ends_with(MOVING_SUFFIX)
            || mname.ends_with(REPLACED_SUFFIX)
            || markers::recorded_failed(&state.data_dir, &mname, id_of(m)).unwrap_or(true)
        {
            return false;
        }
    }
    !require_wanted || active.iter().any(|m| !stopped.contains(&name_of(m)))
}

/// Replace an older worker's shared tunnel with one using `RestartPolicy=no` and `INNER_DNS` (`_replace_restarting`).
///
/// When `tunnel` does not hold `final_name` (e.g. a `.old` backup tunnel), moves its copies into
/// the current `final_name` tunnel instead of overwriting the current tunnel with the backup's
/// old settings (`proxy_tunnel.py:7205-7307`).
pub async fn replace_restarting(
    state: &WorkerState,
    tunnel: &Value,
    deadline: Option<Instant>,
    move_target: Option<&StartApproval>,
    chosen: Option<&str>,
) -> Result<(Value, Value), ProxyError> {
    let pid = label(tunnel, LABEL_PROXY)
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| ProxyError::tunnel("Tunnel has no proxy_id label"))?;
    let key = own_key(Some(tunnel));
    let final_name = shared_tunnel_name(pid, key);
    let mut tunnel = tunnel.clone();
    let staged = name_of(&tunnel) == format!("{final_name}{STAGED_SUFFIX}");
    let mut target = sidecar::get_container(state, &final_name).await?;

    if name_of(&tunnel) != final_name
        && !staged
        && match target {
            None => true,
            Some(ref t_c) => {
                tunnel_mgr::replaced_before_use(t_c)
                    && sidecar::members(state, t_c).await?.is_empty()
            }
        }
    {
        tunnel_mgr::reclaim_retired(state, pid, key, &final_name, Some(&tunnel)).await?;
        tunnel = state.docker.inspect_container(id_of(&tunnel)).await?;
        target = if name_of(&tunnel) != final_name {
            sidecar::get_container(state, &final_name).await?
        } else {
            None
        };
    }

    if name_of(&tunnel) != final_name
        && !(staged && target.as_ref().is_none_or(tunnel_mgr::replaced_before_use))
    {
        let Some(mut target_c) = target else {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.replaced_once_runs_worker_s",
                json!({"name": name_of(&tunnel), "final": final_name}),
            )));
        };
        if !is_tunnel_for(Some(&target_c), pid, key) || tunnel_mgr::replaced_before_use(&target_c) {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.replaced_once_runs_worker_s",
                json!({"name": name_of(&tunnel), "final": final_name}),
            )));
        }
        move_engine::require_no_moves(state, &tunnel, Some(&target_c)).await?;
        let target_isolated = gate::is_isolated(Some(&target_c));
        for member in sidecar::members(state, &tunnel).await? {
            if !watchdog::is_committed_leftover_sync(state, &member) {
                move_engine::refuse_unmovable(state, &member, target_isolated)?;
            }
        }
        tunnel = state.docker.inspect_container(id_of(&tunnel)).await?;
        watchdog::hold_others_if_tripped(state, Some(&tunnel), chosen).await?;
        target_c = state.docker.inspect_container(id_of(&target_c)).await?;
        let retry_inner = watchdog::exited_tripped(Some(&target_c));
        let retry_gate = gate::gate_of(state, &target_c)
            .await
            .ok()
            .flatten()
            .filter(|g| watchdog::exited_tripped(Some(g)))
            .map(|g| id_of(&g).to_owned());
        let retry_trip = retry_inner || retry_gate.is_some();
        if retry_trip && (chosen.is_none() || !sidecar::members(state, &target_c).await?.is_empty())
        {
            watchdog::hold_others(state, &target_c, None).await?;
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.replaced_once_ready",
                json!({"name": name_of(&tunnel), "final": final_name}),
            )));
        }
        let gate_down = status_of(&target_c) == "running"
            && target_isolated
            && !gate::gate_running(state, &target_c).await.unwrap_or(false)
            && sidecar::members(state, &target_c).await?.is_empty();
        if (retry_trip || gate_down) && sidecar::is_live(&target_c) {
            let _ = state
                .docker
                .stop_container(id_of(&target_c), Some(SIDECAR_STOP_SECONDS))
                .await;
            target_c = state.docker.inspect_container(id_of(&target_c)).await?;
            if sidecar::is_live(&target_c) {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.replaced_once_ready",
                    json!({"name": name_of(&tunnel), "final": final_name}),
                )));
            }
        }
        if status_of(&target_c) != "running" {
            sidecar::refresh_proxy_ip(state, &target_c).await?;
            if (!retry_inner && watchdog::exited_tripped(Some(&target_c)))
                || (!retry_trip
                    && sidecar::tripped(state, Some(&target_c))
                        .await
                        .unwrap_or(true))
            {
                watchdog::hold_others(state, &target_c, None).await?;
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.replaced_once_ready",
                    json!({"name": name_of(&tunnel), "final": final_name}),
                )));
            }
            gate::gate_up(state, &target_c, true, retry_gate.as_deref(), None).await?;
            if let Err(err) = state.docker.start_container(id_of(&target_c)).await {
                if let Ok(reloaded) = state.docker.inspect_container(id_of(&target_c)).await
                    && !sidecar::is_live(&reloaded)
                {
                    let _ = gate::stop_gate(state, &reloaded, false).await;
                }
                return Err(ProxyError::Docker(err));
            }
            target_c = state.docker.inspect_container(id_of(&target_c)).await?;
            crate::lan_fence::tunnel_started(state).await;
            if let Err(err) =
                sidecar::wait_ready(state, id_of(&target_c), state.proxied.ready_timeout).await
            {
                super::ops::stop_if_unwanted(state, &target_c).await;
                return Err(err);
            }
        }
        let Some(exit_info) = sidecar::read_exit(state, &target_c, true).await else {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.replaced_once_ready",
                json!({"name": name_of(&tunnel), "final": final_name}),
            )));
        };
        {
            let _swap = state.proxied.swap_lock.lock().await;
            tunnel = state.docker.inspect_container(id_of(&tunnel)).await?;
            watchdog::hold_others_if_tripped(state, Some(&tunnel), chosen).await?;
            let mut moved = Vec::new();
            move_engine::move_checked(
                state,
                &tunnel,
                &target_c,
                &mut moved,
                chosen,
                move_target,
                chosen,
                None,
                None,
            )
            .await?;
            move_engine::remove_original(state, &tunnel, &target_c, None, "", None, false)
                .await
                .map_err(|e| e.into_proxy_error())?;
        }
        return Ok((target_c, exit_info));
    }

    let mut files = legacy::read_all_files(state, &tunnel).await?;
    if let Some(host) = files.get("proxy_host").filter(|s| !s.is_empty()).cloned() {
        let ip = sidecar::resolve_proxy_ip(state, &host).await?;
        files.insert("proxy_ip".to_owned(), ip);
    }
    files = with_digest(&files);
    let own_ip = files.get("own_ip").filter(|s| !s.is_empty()).cloned();
    tunnel_mgr::ensure_tunnel(
        state,
        pid,
        None,
        own_ip.as_deref(),
        EnsureTunnelOpts {
            files: Some(files),
            upgrade: true,
            slug: key,
            deadline,
            keep: None,
            expected_container: None,
            move_target,
            isolated: Some(gate::is_isolated(Some(&tunnel))),
            starting: chosen,
            cap_copy: None,
        },
    )
    .await
}

/// Spawn `replace_restarting_tunnels` in the background if not already running (`_replace_soon`).
pub fn replace_soon(state: Arc<WorkerState>) {
    if state.is_shutting_down() {
        return;
    }
    let lock = state.proxied.replacing.clone();
    if let Ok(guard) = lock.try_lock_owned() {
        let st = state.clone();
        state.track_background_round(tokio::spawn(async move {
            let _g = guard;
            replace_restarting_tunnels(&st).await;
        }));
    }
}

/// Replace one older/restarting/backup tunnel per pass (`_replace_restarting_tunnels`).
///
/// A tunnel without a failed try goes first, the oldest first. The others follow, the one tried
/// longest ago first, so that no tunnel that keeps failing takes the turn of another. Legacy
/// copies that wait for one shared tunnel share its pause and take turns.
pub async fn replace_restarting_tunnels(state: &WorkerState) {
    let Ok(all) = state.docker.list_containers(true).await else {
        return;
    };
    let mut listed_ids: HashSet<String> = HashSet::new();
    let mut found = Vec::new();
    for item in all {
        if label(&item, LABEL_MANAGED) == Some("true")
            && label(&item, LABEL_ROLE) == Some(ROLE_TUNNEL)
            && label(&item, LABEL_PROXY).is_some()
        {
            listed_ids.insert(id_of(&item).to_owned());
            if let Ok(inspected) = state.docker.inspect_container(id_of(&item)).await {
                found.push(inspected);
            }
        }
    }
    recovery::retry_failed_gates(state, &found, &listed_ids).await;
    {
        let mut failed = state
            .proxied
            .replace_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        failed.retain(|tid, _| listed_ids.contains(tid));
    }
    {
        let mut waiting = state
            .proxied
            .replace_waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        waiting.retain(|tid, w| listed_ids.contains(tid) && listed_ids.contains(w));
    }

    let by_name: HashMap<String, Value> = found.iter().map(|t| (name_of(t), t.clone())).collect();

    let mut ordered: Vec<_> = found
        .into_iter()
        .map(|tunnel| {
            let own = failed_at(state, id_of(&tunnel));
            let pid = label(&tunnel, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok());
            let destination = pid
                .filter(|_| {
                    !is_shared(Some(&tunnel), None) && tunnel_mgr::replaced_before_use(&tunnel)
                })
                .and_then(|pid| legacy::legacy_destination_name(state, &tunnel, pid).ok())
                .and_then(|name| by_name.get(&name))
                .filter(|d| is_tunnel(Some(d), pid) && tunnel_mgr::replaced_before_use(d))
                .and_then(|d| failed_at(state, id_of(d)));
            let age = age_seconds(&tunnel) as i64;
            ((own.max(destination), own, Reverse(age)), tunnel)
        })
        .collect();
    ordered.sort_by_key(|(key, _)| *key);

    for (_, tunnel) in ordered {
        let Some(pid) = label(&tunnel, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        if !is_tunnel(Some(&tunnel), Some(pid)) {
            continue;
        }
        let shared = is_shared(Some(&tunnel), Some(pid));
        let key = if shared { own_key(Some(&tunnel)) } else { None };
        let final_name = shared_tunnel_name(pid, key);
        let tname = name_of(&tunnel);
        let backup = shared && tname == tunnel_mgr::replacement_backup_name(&final_name, &tunnel);
        let staged = tname == format!("{final_name}{STAGED_SUFFIX}");
        let promoting = shared
            && tname == final_name
            && by_name.contains_key(&format!("{final_name}{STAGED_SUFFIX}"))
            && markers::promotion_pending(&state.data_dir, &final_name);
        let stopping_legacy = !shared && status_of(&tunnel) == "exited";
        if !(tunnel_mgr::replaced_before_use(&tunnel) || backup || promoting || stopping_legacy) {
            continue;
        }
        if shared
            && tname != final_name
            && tname != format!("{final_name}{RETIRED_SUFFIX}")
            && !staged
            && !backup
        {
            continue;
        }
        if staged && age_seconds(&tunnel) < STAGED_STALE_SECONDS as f64 {
            continue;
        }
        let tid = id_of(&tunnel).to_owned();
        if on_cooldown(state, &tid) {
            continue;
        }

        let lock = state.proxied.proxy_lock(pid);
        let Ok(_guard) = lock.try_lock() else {
            continue;
        };
        let Ok(reloaded) = state.docker.inspect_container(&tid).await else {
            continue;
        };
        if stopping_legacy && legacy::retire_stopped_legacy(state, &reloaded, pid).await {
            return;
        }
        if !(tunnel_mgr::replaced_before_use(&reloaded) || backup || promoting) {
            continue;
        }
        if !settled(state, &reloaded, true).await {
            if backup || promoting {
                let _ = tunnel_mgr::recover_tunnel_promotion(state, pid, key, &final_name).await;
            }
            continue;
        }
        // An older tunnel and its staged replacement are one change. The older one owns the try
        // while it can replace itself.
        if staged
            && let Ok(Some(current)) = sidecar::get_container(state, &final_name).await
            && drives_its_replacement(state, &current).await
        {
            continue;
        }
        let ready = status_of(&reloaded) == "running"
            && sidecar::read_exit(state, &reloaded, true).await.is_some();
        if status_of(&reloaded) == "running" && !ready && !(backup || staged || promoting) {
            continue;
        }
        let mut retry_id = tid.clone();
        if !shared {
            if !(ready && must_start(state, &reloaded).await.unwrap_or(false)) {
                continue;
            }
            // The shared tunnel that this copy moves into needs its own replacement first. It owns
            // the try while it can replace itself. With only held copies in it, this copy drives
            // the same try, and both wait out its pause.
            let Ok(name) = legacy::legacy_destination_name(state, &reloaded, pid) else {
                continue;
            };
            let Ok(destination) = sidecar::get_container(state, &name).await else {
                continue;
            };
            if let Some(d) = destination
                && is_tunnel(Some(&d), Some(pid))
                && tunnel_mgr::replaced_before_use(&d)
            {
                if drives_its_replacement(state, &d).await {
                    continue;
                }
                retry_id = id_of(&d).to_owned();
                state
                    .proxied
                    .replace_waiting
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(tid.clone(), retry_id.clone());
                if on_cooldown(state, &retry_id) {
                    continue;
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(REPLACE_PULL_SECONDS);
        let res = if shared {
            replace_restarting(state, &reloaded, Some(deadline), None, None)
                .await
                .map(|_| ())
        } else {
            match legacy::migrate_proxy(
                state,
                pid,
                std::slice::from_ref(&reloaded),
                Some(deadline),
                None,
                false,
            )
            .await
            {
                Ok(m) if !m.is_empty() => Ok(()),
                Ok(_) => Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.copy_could_not_move_into",
                    json!({}),
                ))),
                Err(err) => Err(err),
            }
        };
        match res {
            Ok(()) => {
                let mut failed = state
                    .proxied
                    .replace_failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                failed.remove(&retry_id);
                failed.remove(&tid);
                state
                    .proxied
                    .replace_waiting
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&tid);
            }
            Err(err) => {
                let (reason, reason_wire) = match err {
                    ProxyError::DeployTargetChanged { .. } => recovery_skipped(),
                    err => {
                        let text = redact::redact(&err.message(), &[]);
                        (text.trim().chars().take(300).collect(), None)
                    }
                };
                let f = ReplacementFailure {
                    attempted_at: Instant::now(),
                    source_id: tid.clone(),
                    reason,
                    reason_wire,
                };
                let mut failed = state
                    .proxied
                    .replace_failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                failed.insert(retry_id, f.clone());
                failed.insert(tid, f);
            }
        }
        return;
    }
}

/// Resume interrupted proxied work on worker start and when Docker comes up (`worker_api.py:1385-1404`).
pub fn spawn_resume_proxied_work(state: Arc<WorkerState>) {
    if state.is_shutting_down() {
        return;
    }
    let st = state.clone();
    state.track_background_round(tokio::spawn(async move {
        let _ = recovery::recover_moves(&st, Some(0.0), None, None).await;
        let min_age = st.proxied.started_at.elapsed().as_secs_f64();
        let _ = super::ops::sweep_test_tunnels(&st, min_age).await;
        replace_restarting_tunnels(&st).await;
    }));
}
