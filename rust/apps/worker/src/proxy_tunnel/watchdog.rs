//! Watchdog trip detection, source-tunnel trip checks, and copy holds (`proxy_tunnel` watchdog).

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::sync::MutexGuard;

use cashpilot_tunnel_spec::{LABEL_GATE, LABEL_GATE_OF, LABEL_SERVICE, redact};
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

pub use super::sidecar::exited_tripped;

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

/// Whether `cp-watch` stopped this tunnel or its isolated gate (exit 86) (`pt.py:1399`).
/// Returns `Err` when Docker cannot inspect an isolated gate, so callers decide whether
/// to retry (heartbeat sweep), try twice (move recovery), or fail closed (tunnel start).
pub async fn tripped(state: &WorkerState, tunnel: Option<&Value>) -> Result<bool, DockerError> {
    sidecar::tripped(state, tunnel).await
}

/// What `/run/tripped` in a tunnel or gate says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TripFile {
    /// `cp-watch` wrote it.
    Tripped,
    /// It is not there, or the container does not run.
    Clean,
    /// The Docker socket proxy did not let the worker look, and the same run goes on. Not a sign
    /// of a trip: a tunnel that tripped ends by itself with exit 86.
    Refused,
    /// Unreadable for any other reason, or paused, restarting or being removed.
    Unread,
}

/// Whether `cp-watch` wrote `/run/tripped` in a running container.
///
/// Returns `Some(true)` if present, `Some(false)` if absent, exited cleanly or refused by the
/// socket proxy, and `None` when unreadable (or paused/restarting/removing).
pub async fn trip_file(state: &WorkerState, container: Option<&Value>) -> Option<bool> {
    match read_trip_file(state, container).await {
        TripFile::Tripped => Some(true),
        TripFile::Clean | TripFile::Refused => Some(false),
        TripFile::Unread => None,
    }
}

async fn read_trip_file(state: &WorkerState, container: Option<&Value>) -> TripFile {
    let Some(container) = container else {
        return TripFile::Clean;
    };
    let status = status_of(container);
    if matches!(status, "created" | "exited" | "dead") {
        return TripFile::Clean;
    }
    if status != "running" {
        return TripFile::Unread;
    }
    let cid = id_of(container);
    let cmd: Vec<String> = cashpilot_socket_policy::TUNNEL_TRIPPED_COMMAND
        .iter()
        .map(|&arg| arg.to_owned())
        .collect();
    match state.docker.exec_run(cid, &cmd).await {
        Ok((Some(code @ (0 | 1)), _)) => {
            refused_trip_reads(state).remove(trip_read_key(container));
            if code == 0 {
                TripFile::Tripped
            } else {
                TripFile::Clean
            }
        }
        Ok(_) => TripFile::Unread,
        Err(err) if crate::read_routes::proxy_refusal(&err).is_some() => {
            log_refused_trip_read(state, container);
            // The socket proxy also refuses for a container that has just ended.
            match state.docker.inspect_container(cid).await {
                Ok(now) if exited_tripped(Some(&now)) => TripFile::Tripped,
                Ok(now) if status_of(&now) == "running" && same_run(container, &now) => {
                    TripFile::Refused
                }
                // Started again in between: nothing shows how the run before it ended.
                _ => TripFile::Unread,
            }
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the watchdog of {}: {}",
                name_of(container),
                redact::redact(&err.to_string(), &[])
            );
            TripFile::Unread
        }
    }
}

/// Whether `a` and `b` are the same container in the same run. Docker starts a tunnel of an
/// older worker again by itself, and its exit code is gone then.
fn same_run(a: &Value, b: &Value) -> bool {
    id_of(a) == id_of(b) && sidecar::started_at(a) == sidecar::started_at(b)
}

/// The tunnels whose last read the socket proxy refused.
fn refused_trip_reads(state: &WorkerState) -> MutexGuard<'_, BTreeSet<String>> {
    let refused = &state.proxied.trip_reads_refused;
    refused.lock().unwrap_or_else(|e| e.into_inner())
}

/// One key for a tunnel and its gate: the gate carries the tag of its tunnel.
fn trip_read_key(container: &Value) -> &str {
    label(container, LABEL_GATE)
        .or_else(|| label(container, LABEL_GATE_OF))
        .unwrap_or(id_of(container))
}

/// Say once per tunnel that the socket proxy is older than this worker.
fn log_refused_trip_read(state: &WorkerState, container: &Value) {
    if refused_trip_reads(state).insert(trip_read_key(container).to_owned()) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The Docker socket proxy refused to read the watchdog of {}, so only the \
             exit status of the tunnel shows a trip. Give the socket proxy the same version as \
             this worker",
            name_of(container)
        );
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
    let f_tunnel = read_trip_file(state, Some(&reloaded)).await;
    let f_gate = read_trip_file(state, gate_c.as_ref()).await;
    if f_tunnel == TripFile::Tripped || f_gate == TripFile::Tripped {
        return Some(true);
    }
    // A refusal says nothing about a run that ended before this look, or between the two looks.
    // Docker never starts a gate again by itself.
    let other_run =
        |read: TripFile, now: &Value| read == TripFile::Refused && !same_run(initial, now);
    if f_tunnel != TripFile::Unread
        && f_gate != TripFile::Unread
        && !other_run(f_tunnel, &reloaded)
        && !is_unknown(&reloaded, gate_c.as_ref())
    {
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
    // A read that failed as its container stopped: exit 0/1 come without /run/tripped,
    // but a kill (e.g. exit 137) can come after that file was written (`pt.py:5637`).
    if (f_tunnel != TripFile::Clean && exited_killed(Some(&reloaded2)))
        || (f_gate != TripFile::Clean && exited_killed(gate_c.as_ref()))
    {
        return None;
    }
    let f2_tunnel = read_trip_file(state, Some(&reloaded2)).await;
    let f2_gate = read_trip_file(state, gate_c.as_ref()).await;
    if f2_tunnel == TripFile::Tripped || f2_gate == TripFile::Tripped {
        return Some(true);
    }
    if f2_tunnel != TripFile::Unread
        && f2_gate != TripFile::Unread
        && !other_run(f2_tunnel, &reloaded2)
        && !is_unknown(&reloaded2, gate_c.as_ref())
    {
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
    let clearing = format!("{name}{}", markers::WATCHDOG_CLEAR_SUFFIX);
    let _ = markers::set_id(
        &state.proxied,
        &state.data_dir,
        markers::HELD_MARKER,
        &clearing,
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
    if !tripped(state, Some(t_c)).await? {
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
        match read_trip_file(state, Some(sidecar_c)).await {
            TripFile::Tripped => found = true,
            TripFile::Clean => {
                clean.insert(id_of(sidecar_c).to_owned());
            }
            // Not in `clean`: a kill after it still counts as a trip.
            TripFile::Refused => {}
            TripFile::Unread => unread = true,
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
    // `source` is from before the move, so this also holds the copies that moved after a new run
    // began.
    let restarted = [source, &reloaded]
        .iter()
        .any(|was| status_of(was) == "running" && !same_run(was, &reloaded2));
    if restarted
        && !clean.contains(sid)
        && refused_trip_reads(state).contains(trip_read_key(&reloaded))
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: {sname} started again and never showed how it stopped; holding its copies"
        );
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

/// Whether `member` is what a finished move or redeploy left behind: its copy runs elsewhere.
async fn is_finished_leftover(
    state: &WorkerState,
    member: &Value,
    copy: &str,
) -> Result<bool, DockerError> {
    let raw = name_of(member);
    if raw.ends_with(super::MOVING_SUFFIX) {
        let holder = sidecar::get_container(state, copy).await?;
        let moved = super::recovery::committed_move(state, copy, holder.as_ref(), member, false);
        return Ok(moved.as_deref() == Some("committed"));
    }
    Ok(is_committed_leftover_sync(state, member))
}

/// The copies a trip of the tunnel of `members` holds: all but those that run elsewhere now.
/// `Err` when Docker cannot tell.
pub async fn copies_in(state: &WorkerState, members: &[Value]) -> Result<Vec<String>, DockerError> {
    let mut copies = Vec::new();
    for member in members {
        let copy = watchdog_name(member);
        if !is_finished_leftover(state, member, &copy).await? {
            copies.push(copy);
        }
    }
    Ok(copies)
}

/// Trip a tunnel that still runs. Under the proxy lock, hold its `copies` first, so the
/// holds outlive a worker restart, then stop the tunnel, its gate and its `members`.
pub async fn trip_running_tunnel(
    state: &WorkerState,
    tunnel: &Value,
    members: &[Value],
    copies: &[String],
) {
    for copy in copies {
        if let Err(err) = hold_for_trip(state, copy) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not hold {copy} after its tunnel tripped: {}",
                redact::redact(&err.message(), &[])
            );
        }
    }
    super::move_engine::stop_quietly(state, tunnel).await;
    if gate::is_isolated(Some(tunnel)) {
        retry_watchdog_gate_stop(state, tunnel, None).await;
    }
    for member in members {
        super::move_engine::stop_quietly(state, member).await;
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
    created.iter().any(|k| {
        k.strip_prefix(&prefix).is_some_and(|holder_id| {
            super::move_engine::committed_aside_ids(state, canonical, mid, holder_id)
        })
    })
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

/// Canonical copy name for a container (stripping `-next`, `-moving`, `-replaced`) (`_watchdog_name`).
pub fn watchdog_name(container: &Value) -> String {
    let raw = name_of(container);
    let s = raw.strip_suffix(super::STAGED_SUFFIX).unwrap_or(&raw);
    let s = s.strip_suffix(super::MOVING_SUFFIX).unwrap_or(s);
    let s = s.strip_suffix(crate::deploy::REPLACED_SUFFIX).unwrap_or(s);
    s.to_owned()
}

/// Flush any in-memory unrecorded trips to disk (`_record_unrecorded_trips`).
/// Returns the names that succeeded in writing to disk.
pub fn record_unrecorded_trips(state: &WorkerState) -> std::collections::BTreeSet<String> {
    let _held_guard = state
        .proxied
        .held_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let pending: Vec<String> = state
        .proxied
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    let mut recorded = std::collections::BTreeSet::new();
    let held_path = markers::marker_path(&state.data_dir, markers::HELD_MARKER);
    let trip_path = markers::marker_path(&state.data_dir, TRIPPED_MARKER);
    for name in pending {
        let mut held_set = match markers::read_names(&held_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        held_set.remove(&format!("{name}{}", markers::WATCHDOG_CLEAR_SUFFIX));
        held_set.insert(name.clone());
        if markers::write_names(&state.proxied, &held_path, &held_set).is_err() {
            continue;
        }
        let mut trip_set = match markers::read_names(&trip_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        trip_set.remove(&format!("{name}{}", markers::WATCHDOG_CLEAR_SUFFIX));
        trip_set.insert(name.clone());
        if markers::write_names(&state.proxied, &trip_path, &trip_set).is_ok() {
            recorded.insert(name);
        }
    }
    recorded
}

/// Drop trip entries for copies whose `.proxied_held` was already cleared (`_drop_cleared_trips`).
pub fn drop_cleared_trips(state: &WorkerState) {
    let _guard = state
        .proxied
        .held_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(held_set) =
        markers::read_names(&markers::marker_path(&state.data_dir, markers::HELD_MARKER))
    else {
        return;
    };
    let Ok(mut tripped_set) =
        markers::read_names(&markers::marker_path(&state.data_dir, TRIPPED_MARKER))
    else {
        return;
    };
    let unrecorded = state
        .proxied
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let before = tripped_set.len();
    tripped_set.retain(|entry| {
        let base = entry
            .strip_suffix(markers::WATCHDOG_CLEAR_SUFFIX)
            .unwrap_or(entry);
        held_set.contains(base) || unrecorded.contains(base)
    });
    if tripped_set.len() != before {
        let _ = markers::write_names(
            &state.proxied,
            &markers::marker_path(&state.data_dir, TRIPPED_MARKER),
            &tripped_set,
        );
    }
}

/// Stop `tunnel` and its gate and report whether either tripped (`_stop_and_read_trip`).
pub async fn stop_and_read_trip(
    state: &WorkerState,
    tunnel: &Value,
    seen: &[Option<bool>],
) -> Option<bool> {
    let tripped_before = seen.contains(&Some(true));
    let tid = id_of(tunnel);
    let isolated = gate::is_isolated(Some(tunnel));
    let gate_before = if isolated {
        match gate::gate_of(state, tunnel).await {
            Ok(g) => g,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not stop or read {}: {}",
                    name_of(tunnel),
                    redact::redact(&err.to_string(), &[])
                );
                return if tripped_before { Some(true) } else { None };
            }
        }
    } else {
        None
    };
    let _ = state
        .docker
        .stop_container(tid, Some(SIDECAR_STOP_SECONDS))
        .await;
    let Ok(reloaded) = state.docker.inspect_container(tid).await else {
        return if tripped_before { Some(true) } else { None };
    };
    let _ = gate::stop_gate(state, &reloaded, false).await;
    let gate_after = if let Some(ref g) = gate_before {
        state.docker.inspect_container(id_of(g)).await.ok()
    } else {
        None
    };
    let t_tripped = match tripped(state, Some(&reloaded)).await {
        Ok(v) => v,
        Err(_) => return if tripped_before { Some(true) } else { None },
    };
    if tripped_before || t_tripped || exited_tripped(gate_after.as_ref()) {
        return Some(true);
    }
    let settled = ["exited", "created", "dead"];
    let tunnel_stopped = settled.contains(&status_of(&reloaded));
    let gate_stopped = match gate_after.as_ref() {
        Some(g) => settled.contains(&status_of(g)),
        None => !isolated,
    };
    // Behind a socket proxy that refused the read, a kill may have come after a trip.
    let killed = exited_killed(Some(&reloaded)) || exited_killed(gate_after.as_ref());
    let refused = refused_trip_reads(state).contains(trip_read_key(tunnel));
    let unknown = seen.contains(&None) || (killed && refused);
    if tunnel_stopped && gate_stopped && !unknown {
        Some(false)
    } else {
        None
    }
}

/// Hold `name` (if clone ever started) and optionally every other copy in `tunnel` (`_hold_trip_in`).
pub async fn hold_trip_in(
    state: &WorkerState,
    tunnel: &Value,
    name: &str,
    original: &Value,
    clone: &Value,
    others: bool,
) -> Result<(), ProxyError> {
    let mut first_err: Option<ProxyError> = None;
    if super::move_engine::ever_started(clone)
        && let Err(err) = hold_move_for_trip(state, name, original, Some(clone), true).await
    {
        first_err = Some(err);
    }
    if others
        && let Err(err) = hold_others(state, tunnel, Some(name)).await
        && first_err.is_none()
    {
        first_err = Some(err);
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Recovery's hold for a trip: records `phase="tripped"` in `MOVE_MARKER` if disk hold fails (`_hold_owed`).
pub async fn hold_owed(
    state: &WorkerState,
    name: &str,
    original: &Value,
    clone: Option<&Value>,
    ids: (&str, &str, &str),
    phase: &str,
) -> Result<(), ProxyError> {
    match hold_move_for_trip(state, name, original, clone, phase == "committed").await {
        Ok(()) => Ok(()),
        Err(err) => {
            if phase != "committed" {
                let _ = markers::record_pair(
                    &state.proxied,
                    &state.data_dir,
                    markers::MOVE_MARKER,
                    ids.0,
                    ids.1,
                    ids.2,
                    "tripped",
                    false,
                );
            }
            Err(err)
        }
    }
}

/// Hold the copy of a tripped tunnel stopped and stop both (`_hold_tripped`).
/// Returns `false` if under the proxy lock the tunnel is no longer tripped.
pub async fn hold_tripped(
    state: &WorkerState,
    tunnel: &Value,
    earner: Option<&Value>,
    proxy_id: i64,
) -> Result<bool, ProxyError> {
    let lock = state.proxied.proxy_lock(proxy_id);
    let Ok(_guard) = lock.try_lock() else {
        return Ok(true);
    };
    let tid = id_of(tunnel);
    let reloaded = state.docker.inspect_container(tid).await?;
    if !tripped(state, Some(&reloaded)).await? {
        return Ok(false);
    }
    let live_earner = if let Some(e) = earner {
        match state.docker.inspect_container(id_of(e)).await {
            Ok(ec) if super::sidecar::tunnel_id_of(&ec) == tid => Some(ec),
            _ => None,
        }
    } else {
        None
    };
    if let Some(ec) = live_earner {
        let ename = name_of(&ec);
        let slug = label(&ec, LABEL_SERVICE).unwrap_or("");
        let timeout = stop_timeout(state, slug);
        if let Err(err) = hold_for_trip(state, &ename) {
            if let Ok(re) = state.docker.inspect_container(id_of(&ec)).await
                && LIVE_STATES.contains(&status_of(&re))
            {
                let _ = state.docker.stop_container(id_of(&ec), Some(timeout)).await;
            }
            return Err(err);
        }
        if let Ok(re) = state.docker.inspect_container(id_of(&ec)).await
            && LIVE_STATES.contains(&status_of(&re))
        {
            let _ = state.docker.stop_container(id_of(&ec), Some(timeout)).await;
        }
    }
    if let Ok(re_t) = state.docker.inspect_container(tid).await
        && LIVE_STATES.contains(&status_of(&re_t))
    {
        let _ = state
            .docker
            .stop_container(tid, Some(SIDECAR_STOP_SECONDS))
            .await;
    }
    let _ = gate::stop_gate(state, &reloaded, false).await;
    Ok(true)
}

/// Stop every container of a copy held by a watchdog trip that still runs (`_stop_watchdog_held`).
pub async fn stop_watchdog_held(
    state: &WorkerState,
    earners: &[Value],
    watchdog_held: &std::collections::BTreeSet<String>,
) {
    let mut by_proxy: std::collections::BTreeMap<i64, Vec<Value>> =
        std::collections::BTreeMap::new();
    for earner in earners {
        if LIVE_STATES.contains(&status_of(earner))
            && watchdog_held.contains(&watchdog_name(earner))
            && let Some(pid) = label(earner, cashpilot_tunnel_spec::LABEL_PROXY)
                .and_then(|s| s.parse::<i64>().ok())
        {
            by_proxy.entry(pid).or_default().push(earner.clone());
        }
    }
    for (proxy_id, running) in by_proxy {
        let lock = state.proxied.proxy_lock(proxy_id);
        let Ok(_guard) = lock.try_lock() else {
            continue;
        };
        for earner in running {
            let canonical = watchdog_name(&earner);
            let eid = id_of(&earner);
            let inspected = match state.docker.inspect_container(eid).await {
                Ok(c) => {
                    if !LIVE_STATES.contains(&status_of(&c)) {
                        continue;
                    }
                    c
                }
                Err(DockerError::NotFound(_)) => continue,
                Err(_) => earner.clone(),
            };
            let is_tripped = markers::tripped_copies(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&canonical))
                .unwrap_or(true);
            if !is_tripped {
                continue;
            }
            let in_unrecorded = state
                .proxied
                .trips_unrecorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&canonical);
            let in_held = markers::held(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&canonical))
                .unwrap_or(true);
            if !in_unrecorded && !in_held {
                continue;
            }
            let slug = label(&inspected, LABEL_SERVICE).unwrap_or("");
            let timeout = stop_timeout(state, slug);
            let _ = state.docker.stop_container(eid, Some(timeout)).await;
        }
    }
}

/// Stop an isolated tunnel whose gate is down so the next start brings both up (`_stop_gateless`).
pub async fn stop_gateless(state: &WorkerState, tunnel: &Value, proxy_id: i64) {
    let lock = state.proxied.proxy_lock(proxy_id);
    let Ok(_guard) = lock.try_lock() else {
        return;
    };
    let tid = id_of(tunnel);
    let Ok(reloaded) = state.docker.inspect_container(tid).await else {
        return;
    };
    if status_of(&reloaded) == "running"
        && !gate::gate_running(state, &reloaded).await.unwrap_or(true)
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The gate of {} is down; stopping it so both start again together",
            name_of(&reloaded)
        );
        let _ = state
            .docker
            .stop_container(tid, Some(SIDECAR_STOP_SECONDS))
            .await;
    }
}
