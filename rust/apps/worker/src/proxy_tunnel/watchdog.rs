//! Watchdog trip detection, source-tunnel trip checks, and copy holds (`proxy_tunnel` watchdog).

use std::collections::HashSet;
use std::io::Write;

use cashpilot_tunnel_spec::{LABEL_SERVICE, redact};
use serde_json::{Value, json};

use crate::guards::{id_of, label, name_of, status_of, stop_timeout};
use crate::i18n::t;
use crate::state::WorkerState;
use cashpilot_worker_runtime::DockerError;

use super::gate;
use super::markers::{self, HELD_MARKER, TRIPPED_MARKER};
use super::sidecar::{self, LIVE_STATES};
use super::{ProxyError, SIDECAR_STOP_SECONDS, TRIP_EXIT};

/// Exit code from container inspect JSON (`State.ExitCode`).
pub fn exit_code_of(container: Option<&Value>) -> Option<i64> {
    container
        .and_then(|c| c.get("State"))
        .and_then(|s| s.get("ExitCode"))
        .and_then(Value::as_i64)
}

/// Whether `container` exited with `TRIP_EXIT` (86).
pub fn exited_tripped(container: Option<&Value>) -> bool {
    let status = container.map(status_of).unwrap_or("");
    matches!(status, "exited" | "dead") && exit_code_of(container) == Some(TRIP_EXIT)
}

/// Whether a sidecar ended by a kill/OOM/crash (anything other than 0, 1, or 86).
pub fn exited_killed(container: Option<&Value>) -> bool {
    let status = container.map(status_of).unwrap_or("");
    if !matches!(status, "exited" | "dead") {
        return false;
    }
    match exit_code_of(container) {
        None | Some(0) | Some(1) | Some(TRIP_EXIT) => false,
        Some(_) => true,
    }
}

/// Whether `cp-watch` stopped this tunnel or its isolated gate (exit 86).
pub async fn tripped(state: &WorkerState, tunnel: Option<&Value>) -> bool {
    let Some(tunnel) = tunnel else {
        return false;
    };
    if exited_tripped(Some(tunnel)) {
        return true;
    }
    if gate::is_isolated(Some(tunnel))
        && let Ok(g) = gate::gate_of(state, tunnel).await
    {
        return exited_tripped(g.as_ref());
    }
    false
}

/// Whether `cp-watch` wrote `/run/tripped` in a running container.
///
/// Returns `Some(true)` if present, `Some(false)` if absent or exited cleanly,
/// and `None` when unreadable (or paused/restarting/removing).
pub async fn trip_file(state: &WorkerState, container: Option<&Value>) -> Option<bool> {
    let Some(container) = container else {
        return Some(false);
    };
    let status = status_of(container);
    if matches!(status, "created" | "exited" | "dead") {
        return Some(false);
    }
    if status != "running" {
        return None;
    }
    let cid = id_of(container);
    let cmd = vec![
        "test".to_owned(),
        "-e".to_owned(),
        "/run/tripped".to_owned(),
    ];
    match state.docker.exec_run(cid, &cmd).await {
        Ok((Some(0), _)) => Some(true),
        Ok((Some(1), _)) => Some(false),
        Ok(_) => None,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the watchdog of {}: {}",
                name_of(container),
                redact::redact(&err.to_string(), &[])
            );
            None
        }
    }
}

/// Whether `tunnel` or its gate tripped (exit 86 or `/run/tripped`).
///
/// Returns `Some(true)` on trip, `Some(false)` only when every sign was read cleanly,
/// and `None` when a trip cannot be ruled out.
pub async fn trip_seen(
    state: &WorkerState,
    tunnel: Option<&Value>,
    source: bool,
    after_stop: bool,
    live_gate_id: Option<&str>,
) -> Option<bool> {
    let initial = tunnel?;
    let tid = id_of(initial);
    let reloaded = match state.docker.inspect_container(tid).await {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read {} for a trip: {}",
                name_of(initial),
                redact::redact(&err.to_string(), &[])
            );
            return None;
        }
    };
    if source && status_of(&reloaded) == "created" {
        return Some(false);
    }
    let source_was_running = source && LIVE_STATES.contains(&status_of(&reloaded));
    let isolated = gate::is_isolated(Some(&reloaded));
    let mut gate_c = if isolated {
        match gate::gate_of(state, &reloaded).await {
            Ok(g) => g,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not read {} for a trip: {}",
                    name_of(&reloaded),
                    redact::redact(&err.to_string(), &[])
                );
                return None;
            }
        }
    } else {
        None
    };

    let is_unknown = |t_c: &Value, g_c: Option<&Value>| -> bool {
        if (source || after_stop) && exited_killed(Some(t_c)) {
            return true;
        }
        if let Some(expected_gid) = live_gate_id
            && g_c.map(id_of) != Some(expected_gid)
        {
            return true;
        }
        if source
            && !source_was_running
            && g_c.is_none()
            && matches!(status_of(t_c), "exited" | "dead")
        {
            return false;
        }
        isolated && (g_c.is_none() || exited_killed(g_c))
    };

    if exited_tripped(Some(&reloaded)) || exited_tripped(gate_c.as_ref()) {
        return Some(true);
    }
    let f_tunnel = trip_file(state, Some(&reloaded)).await;
    let f_gate = trip_file(state, gate_c.as_ref()).await;
    if f_tunnel == Some(true) || f_gate == Some(true) {
        return Some(true);
    }
    if f_tunnel.is_some() && f_gate.is_some() && !is_unknown(&reloaded, gate_c.as_ref()) {
        return Some(false);
    }

    // Recheck after an exec failure as the container exits.
    let reloaded2 = match state.docker.inspect_container(tid).await {
        Ok(c) => c,
        Err(_) => return None,
    };
    if let Some(ref g) = gate_c {
        match state.docker.inspect_container(id_of(g)).await {
            Ok(g2) => gate_c = Some(g2),
            Err(_) => return None,
        }
    }
    if exited_tripped(Some(&reloaded2)) || exited_tripped(gate_c.as_ref()) {
        return Some(true);
    }
    let f2_tunnel = trip_file(state, Some(&reloaded2)).await;
    let f2_gate = trip_file(state, gate_c.as_ref()).await;
    if f2_tunnel == Some(true) || f2_gate == Some(true) {
        return Some(true);
    }
    if f2_tunnel.is_some() && f2_gate.is_some() && !is_unknown(&reloaded2, gate_c.as_ref()) {
        return Some(false);
    }
    None
}

/// Record a watchdog hold for `name` (both `.proxied_held` and `.proxied_tripped`).
pub fn hold_for_trip(state: &WorkerState, name: &str) -> Result<(), ProxyError> {
    let held_res = markers::set_held(
        &state.proxied,
        &state.data_dir,
        name,
        true,
        true,
        false,
        false,
    );
    let trip_res = markers::set_id(
        &state.proxied,
        &state.data_dir,
        TRIPPED_MARKER,
        name,
        true,
        true,
    );
    match (held_res, trip_res) {
        (Ok(()), Ok(_)) => {
            state
                .proxied
                .trips_unrecorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(name);
            Ok(())
        }
        (Err(err), _) => {
            state
                .proxied
                .trips_unrecorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.to_owned());
            Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_record_watchdog_hold",
                json!({"name": name, "exc": err.message()}),
            )))
        }
        (_, Err(err)) => {
            state
                .proxied
                .trips_unrecorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.to_owned());
            Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.could_not_record_watchdog_hold",
                json!({"name": name, "exc": err.to_string()}),
            )))
        }
    }
}

/// Hold every member for a trip, then stop every running one.
/// Every member is tried; the first error is returned after all attempts.
pub async fn hold_and_stop(state: &WorkerState, members: &[Value]) -> Result<(), ProxyError> {
    let mut first_err: Option<ProxyError> = None;
    for member in members {
        let mname = name_of(member);
        if let Err(err) = hold_for_trip(state, &mname) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not hold {mname} after its tunnel tripped: {}",
                redact::redact(&err.message(), &[])
            );
            if first_err.is_none() {
                first_err = Some(err);
            }
        }
    }
    for member in members {
        if LIVE_STATES.contains(&status_of(member)) {
            let mname = name_of(member);
            let slug = label(member, LABEL_SERVICE).unwrap_or("").to_owned();
            let timeout = stop_timeout(state, &slug);
            if let Err(err) = state
                .docker
                .stop_container(id_of(member), Some(timeout))
                .await
                && !matches!(err, DockerError::NotFound(_))
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not stop {mname} after its tunnel tripped: {}",
                    redact::redact(&err.to_string(), &[])
                );
                if first_err.is_none() {
                    first_err = Some(ProxyError::Docker(err));
                }
            }
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Hold and stop every copy in `tunnel` except `chosen` (all copies when `chosen` is `None`).
pub async fn hold_others(
    state: &WorkerState,
    tunnel: &Value,
    chosen: Option<&str>,
) -> Result<(), ProxyError> {
    let members = sidecar::members(state, tunnel).await?;
    let targets: Vec<Value> = members
        .into_iter()
        .filter(|m| chosen.is_none_or(|c| name_of(m).as_str() != c))
        .collect();
    hold_and_stop(state, &targets).await
}

/// Before a tripped `tunnel` runs again for `chosen`, hold and stop every other copy in it.
pub async fn hold_others_if_tripped(
    state: &WorkerState,
    tunnel: Option<&Value>,
    chosen: Option<&str>,
) -> Result<(), ProxyError> {
    let Some(t_c) = tunnel else {
        return Ok(());
    };
    if !tripped(state, Some(t_c)).await {
        return Ok(());
    }
    hold_others(state, t_c, chosen).await
}

/// Check the last watchdog state of `source`, a tunnel copies just moved out of.
/// Fails closed (`true`) on any unread or unstopped container.
pub async fn source_tripped(
    state: &WorkerState,
    source: &Value,
    live_gate_id: Option<&str>,
) -> bool {
    let sid = id_of(source);
    let sname = name_of(source);
    let Ok(reloaded) = state.docker.inspect_container(sid).await else {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not stop or read {sname} after the move"
        );
        return true;
    };
    let isolated = gate::is_isolated(Some(&reloaded));
    let gate_c = if isolated {
        match gate::gate_of(state, &reloaded).await {
            Ok(g) => g,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not stop or read {sname} after the move: {}",
                    redact::redact(&err.to_string(), &[])
                );
                return true;
            }
        }
    } else {
        None
    };
    if let Some(expected_gid) = live_gate_id
        && gate_c.as_ref().map(id_of) != Some(expected_gid)
    {
        return true;
    }
    let ran = LIVE_STATES.contains(&status_of(&reloaded));
    let mut found = false;
    let mut unread = false;
    let mut clean: HashSet<String> = HashSet::new();
    for sidecar_c in [Some(&reloaded), gate_c.as_ref()].into_iter().flatten() {
        if status_of(sidecar_c) != "running" {
            continue;
        }
        match trip_file(state, Some(sidecar_c)).await {
            Some(true) => found = true,
            Some(false) => {
                clean.insert(id_of(sidecar_c).to_owned());
            }
            None => unread = true,
        }
    }
    let Ok(stopped) = markers::held(&state.proxied, &state.data_dir) else {
        return true;
    };
    let Ok(source_members) = sidecar::members(state, &reloaded).await else {
        return true;
    };
    let any_active = source_members
        .iter()
        .any(|m| !stopped.contains(&name_of(m)) && !is_committed_leftover_sync(state, m));

    let reloaded2: Value;
    let last_gate: Option<Value>;
    if !any_active {
        if LIVE_STATES.contains(&status_of(&reloaded)) {
            let _ = state
                .docker
                .stop_container(sid, Some(SIDECAR_STOP_SECONDS))
                .await;
        }
        let _ = gate::stop_gate(state, &reloaded, false).await;
        reloaded2 = match state.docker.inspect_container(sid).await {
            Ok(c) => c,
            Err(_) => return true,
        };
        last_gate = if isolated {
            match gate::gate_of(state, &reloaded2).await {
                Ok(g) => g,
                Err(_) => return true,
            }
        } else {
            None
        };
        let settled = ["exited", "created", "dead"];
        if !settled.contains(&status_of(&reloaded2))
            || last_gate
                .as_ref()
                .is_some_and(|g| !settled.contains(&status_of(g)))
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: {sname} did not stop after its copies moved; holding them as for a trip"
            );
            return true;
        }
    } else {
        reloaded2 = match state.docker.inspect_container(sid).await {
            Ok(c) => c,
            Err(_) => return true,
        };
        last_gate = if isolated {
            match gate::gate_of(state, &reloaded2).await {
                Ok(g) => g,
                Err(_) => return true,
            }
        } else {
            None
        };
        if unread {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read {sname} for a trip after its copies moved; holding them"
            );
            return true;
        }
    }
    if found
        || exited_tripped(gate_c.as_ref())
        || exited_tripped(Some(&reloaded2))
        || exited_tripped(last_gate.as_ref())
    {
        return true;
    }
    for c in [gate_c.as_ref(), Some(&reloaded2), last_gate.as_ref()]
        .into_iter()
        .flatten()
    {
        if exited_killed(Some(c)) && !clean.contains(id_of(c)) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: {sname} or its gate was killed and never showed how it stopped; holding its copies"
            );
            return true;
        }
    }
    if isolated
        && ((gate_c.is_none() && ran)
            || (gate_c.as_ref().is_some_and(|g| {
                !matches!(status_of(g), "" | "exited" | "created" | "dead")
                    && last_gate.as_ref().map(id_of) != Some(id_of(g))
            })))
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The gate of {sname} went before it was seen stopped; holding its copies"
        );
        return true;
    }
    if isolated {
        if let Ok(final_src) = state.docker.inspect_container(sid).await {
            return exited_tripped(Some(&final_src))
                || (exited_killed(Some(&final_src)) && !clean.contains(id_of(&final_src)));
        }
        return true;
    }
    false
}

/// A trip of `source`, before or during a move, holds and stops the copies that moved to `new`
/// (except `exempt`). Returns whether `source` tripped.
pub async fn hold_moved_if_tripped(
    state: &WorkerState,
    source: &Value,
    new_tunnel: &Value,
    moved: &[String],
    exempt: Option<&str>,
    live_gate_id: Option<&str>,
) -> Result<bool, ProxyError> {
    let trip = source_tripped(state, source, live_gate_id).await;
    if trip {
        let new_members = sidecar::members(state, new_tunnel).await?;
        let targets: Vec<Value> = new_members
            .into_iter()
            .filter(|m| {
                let n = name_of(m);
                moved.iter().any(|x| x.as_str() == n.as_str())
                    && exempt.is_none_or(|e| e != n.as_str())
            })
            .collect();
        hold_and_stop(state, &targets).await?;
    }
    Ok(trip)
}

/// Hold `name` for a watchdog trip and stop both `clone` and `original`.
pub async fn hold_move_for_trip(
    state: &WorkerState,
    name: &str,
    original: &Value,
    clone: Option<&Value>,
    strict_stop: bool,
) -> Result<(), ProxyError> {
    let mut first_err: Option<ProxyError> = None;
    if let Err(err) = hold_for_trip(state, name) {
        first_err = Some(err);
    }
    let slug = label(original, LABEL_SERVICE).unwrap_or("").to_owned();
    let timeout = stop_timeout(state, &slug);
    for (is_clone, half) in [(true, clone), (false, Some(original))] {
        let Some(h) = half else { continue };
        let hid = id_of(h);
        match state.docker.inspect_container(hid).await {
            Ok(inspected) => {
                if !LIVE_STATES.contains(&status_of(&inspected)) {
                    continue;
                }
            }
            Err(DockerError::NotFound(_)) => continue,
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(ProxyError::Docker(err));
                } else {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not read {} after a watchdog trip: {}",
                        name_of(h),
                        redact::redact(&err.to_string(), &[])
                    );
                }
            }
        }
        if let Err(err) = state.docker.stop_container(hid, Some(timeout)).await
            && !matches!(err, DockerError::NotFound(_))
        {
            if first_err.is_none() && (strict_stop || !is_clone) {
                first_err = Some(ProxyError::Docker(err));
            } else {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not stop {} after a watchdog trip: {}",
                    name_of(h),
                    redact::redact(&err.to_string(), &[])
                );
            }
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Hold copies of `tunnel` after an ambiguous/tripped start and stop its isolated gate.
pub async fn hold_copies_and_stop_gate(
    state: &WorkerState,
    tunnel: &Value,
    known_copy: Option<&str>,
) {
    match sidecar::members(state, tunnel).await {
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list copies of {} after a watchdog trip: {}",
                name_of(tunnel),
                redact::redact(&err.to_string(), &[])
            );
            if let Some(name) = known_copy {
                let _ = hold_for_trip(state, name);
            }
        }
        Ok(members) => {
            if let Err(err) = hold_and_stop(state, &members).await {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not hold every copy of {} after a watchdog trip: {}",
                    name_of(tunnel),
                    redact::redact(&err.message(), &[])
                );
            }
        }
    }
    if gate::is_isolated(Some(tunnel)) {
        let pending = state
            .proxied
            .pending_gate_stops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id_of(tunnel))
            .cloned()
            .flatten();
        retry_watchdog_gate_stop(state, tunnel, pending.as_deref()).await;
    }
}

/// Under the proxy lock, stop only the gate of the failed run and retain its evidence.
pub async fn retry_watchdog_gate_stop(state: &WorkerState, tunnel: &Value, gate_id: Option<&str>) {
    let tid = id_of(tunnel);
    match gate::gate_of(state, tunnel).await {
        Ok(Some(g)) if gate_id.is_none() || gate_id == Some(id_of(&g)) => {
            let gid = id_of(&g).to_owned();
            {
                let mut failed = state
                    .proxied
                    .failed_gates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if failed.get(tid).map(String::as_str) == Some(gid.as_str()) {
                    failed.remove(tid);
                }
            }
            if LIVE_STATES.contains(&status_of(&g)) || status_of(&g) == "paused" {
                let _ = state
                    .docker
                    .stop_container(&gid, Some(SIDECAR_STOP_SECONDS))
                    .await;
                match state.docker.inspect_container(&gid).await {
                    Ok(reloaded)
                        if !matches!(status_of(&reloaded), "created" | "exited" | "dead") =>
                    {
                        state
                            .proxied
                            .pending_gate_stops
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(tid.to_owned(), Some(gid));
                        return;
                    }
                    Err(err) => {
                        state
                            .proxied
                            .pending_gate_stops
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(tid.to_owned(), Some(gid));
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARNING: Could not stop the gate of {} after a watchdog trip: {}",
                            name_of(tunnel),
                            redact::redact(&err.to_string(), &[])
                        );
                        return;
                    }
                    Ok(_) => {}
                }
            }
            state
                .proxied
                .pending_gate_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(tid);
        }
        Ok(_) => {
            state
                .proxied
                .pending_gate_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(tid);
        }
        Err(err) => {
            state
                .proxied
                .pending_gate_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(tid.to_owned(), gate_id.map(str::to_owned));
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not stop the gate of {} after a watchdog trip: {}",
                name_of(tunnel),
                redact::redact(&err.to_string(), &[])
            );
        }
    }
}

/// Quick helper: whether `member` is a `-replaced` aside container whose redeploy already committed.
pub fn is_committed_leftover_sync(state: &WorkerState, member: &Value) -> bool {
    let mname = name_of(member);
    let Some(canonical) = mname.strip_suffix(crate::deploy::REPLACED_SUFFIX) else {
        return false;
    };
    let mid = id_of(member);
    let Ok(created) = markers::read_names(&markers::marker_path(
        &state.data_dir,
        markers::CREATED_MARKER,
    )) else {
        return false;
    };
    let prefix = format!("{canonical}@{mid}@");
    created.iter().any(|k| k.starts_with(&prefix))
}

/// Whether `name` is currently held by the watchdog (fails closed on read error).
pub fn held_by_watchdog(state: &WorkerState, name: &str) -> bool {
    match markers::tripped_copies(&state.proxied, &state.data_dir) {
        Ok(set) => set.contains(name),
        Err(_) => true,
    }
}

/// Restore a copy's hold when a Start move fails after attempting to clear it.
pub fn restore_start_hold(state: &WorkerState, name: &str, watchdog: bool) {
    if watchdog {
        if let Err(err) = hold_for_trip(state, name) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not restore the watchdog hold of {name}: {}",
                err.message()
            );
        }
    } else {
        let _ = markers::set_held(
            &state.proxied,
            &state.data_dir,
            name,
            true,
            false,
            false,
            false,
        );
    }
}

/// Whether `name` is recorded in `.proxied_held` (fails closed on read error).
pub fn is_held_fail_closed(state: &WorkerState, name: &str) -> bool {
    match markers::held(&state.proxied, &state.data_dir) {
        Ok(set) => set.contains(name),
        Err(_) => true,
    }
}

/// Ensure `.proxied_held` has `entry` set or cleared strictly.
pub fn set_held_marker_entry(
    state: &WorkerState,
    entry: &str,
    present: bool,
    strict: bool,
) -> Result<(), ProxyError> {
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        HELD_MARKER,
        entry,
        present,
        strict,
    )
    .map(|_| ())
}
