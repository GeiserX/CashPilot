//! Recovery of interrupted copy moves, `-replaced` asides, stale staged tunnels,
//! empty shared tunnels, and orphaned/failed gates.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;

use cashpilot_tunnel_spec::{
    LABEL_GATE, LABEL_GATE_OF, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL,
    earner_name, gate_name, redact, shared_tunnel_name,
};
use cashpilot_worker_runtime::DockerError;
use serde_json::{Value, json};

use crate::deploy::REPLACED_SUFFIX;
use crate::guards::{id_of, label, name_of, status_of, stop_timeout};
use crate::i18n::t;
use crate::state::WorkerState;

use super::gate;
use super::markers::{self, CONTAINER_MARKER, FAILED_MARKER, KEPT_MARKER, MOVE_MARKER};
use super::move_engine::{self, FinishMoveError};
use super::sidecar::{
    self, LIVE_STATES, age_seconds, going, is_earner, is_shared, is_tunnel, is_tunnel_for, own_key,
    started_at, tunnel_id_of,
};
use super::tunnel_mgr;
use super::watchdog;
use super::{MOVING_SUFFIX, ProxyError, SIDECAR_STOP_SECONDS, STAGED_SUFFIX, UNREAD_TRIP_PASSES};

/// Outcome of settling a single move record.
pub enum SettleMoveOutcome {
    Nothing,
    Done(String),
    StartDownTunnel { tunnel: Value, clone_id: String },
}

/// Whether `old_id` and `clone_id` are valid distinct 64-hex IDs and both absent in Docker.
async fn move_ids_are_absent(state: &WorkerState, old_id: &str, clone_id: &str) -> bool {
    let is_hex64 =
        |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if old_id == clone_id || !is_hex64(old_id) || !is_hex64(clone_id) {
        return false;
    }
    matches!(sidecar::get_container(state, old_id).await, Ok(None))
        && matches!(sidecar::get_container(state, clone_id).await, Ok(None))
}

/// Retire the original aside container of a committed move (`_retire_committed_move_original`).
pub async fn retire_committed_move_original(
    state: &WorkerState,
    name: &str,
    original: &Value,
) -> bool {
    let Ok((marker, old_id, clone_id, phase)) = markers::move_record(&state.data_dir, name) else {
        return false;
    };
    if phase != "committed" || id_of(original) != old_id {
        return false;
    }
    if let Err(err) = state.docker.remove_container(id_of(original), true).await
        && !matches!(err, DockerError::NotFound(_))
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not remove {} after committed move: {}",
            name_of(original),
            redact::redact(&err.to_string(), &[])
        );
        return false;
    }
    let _ = markers::record_pair(
        &state.proxied,
        &state.data_dir,
        MOVE_MARKER,
        name,
        &old_id,
        &clone_id,
        "original-removed",
        false,
    );
    if markers::saved_container(&state.proxied, &state.data_dir, name, &clone_id) {
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            &marker,
            false,
            false,
        );
        let key = format!(
            "{}@original-removed",
            markers::created_key(name, &old_id, &clone_id)
        );
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            &key,
            false,
            false,
        );
    }
    true
}

/// Finish interrupted copy moves whose IDs are recorded in `.proxied_moves` (`recover_moves`).
pub async fn recover_moves(
    state: &WorkerState,
    min_age: Option<f64>,
    conflicts: Option<&mut BTreeMap<String, String>>,
    listed: Option<&[Value]>,
) -> Vec<String> {
    recover_moves_collecting(state, min_age, conflicts, listed, None).await
}

/// Finish interrupted copy moves; when `down_tunnels` is `Some`, queue down-tunnel starts so
/// the heartbeat can run them in the background after releasing `swap_lock` (`pt.py:7605`).
pub async fn recover_moves_collecting(
    state: &WorkerState,
    min_age: Option<f64>,
    conflicts: Option<&mut BTreeMap<String, String>>,
    listed: Option<&[Value]>,
    mut down_tunnels: Option<&mut Vec<(Value, i64, String, Option<String>)>>,
) -> Vec<String> {
    let min_age = min_age.unwrap_or(state.proxied.staged_stale_seconds as f64);
    let owned_list;
    let containers: &[Value] = match listed {
        Some(slice) => slice,
        None => {
            let Ok(all) = state.docker.list_containers(true).await else {
                return Vec::new();
            };
            owned_list = all
                .into_iter()
                .filter(|c| {
                    label(c, LABEL_MANAGED) == Some("true") && label(c, LABEL_PROXY).is_some()
                })
                .collect::<Vec<_>>();
            &owned_list
        }
    };

    let recorded_moves: BTreeSet<String> =
        markers::read_names(&markers::marker_path(&state.data_dir, MOVE_MARKER))
            .unwrap_or_default()
            .into_iter()
            .filter(|m| {
                m.matches('@').count() == 2
                    || m.ends_with("@created")
                    || m.ends_with("@renamed")
                    || m.ends_with("@started-and-ready")
                    || m.ends_with("@committed")
                    || m.ends_with("@original-removed")
                    || m.ends_with("@tripped")
            })
            .filter_map(|m| m.split('@').next().map(str::to_owned))
            .collect();

    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for c in containers {
        if !is_earner(Some(c)) {
            continue;
        }
        let raw = name_of(c);
        if raw.ends_with(MOVING_SUFFIX)
            || raw.ends_with(STAGED_SUFFIX)
            || recorded_moves.contains(&raw)
        {
            let after_moving = raw.strip_suffix(MOVING_SUFFIX).unwrap_or(&raw);
            let canonical = after_moving
                .strip_suffix(STAGED_SUFFIX)
                .unwrap_or(after_moving)
                .to_owned();
            let pid = label(c, LABEL_PROXY).unwrap_or("").to_owned();
            names.insert(canonical, pid);
        }
    }
    for name in &recorded_moves {
        if !names.contains_key(name)
            && let Some(pid_part) = name.rsplit_once("-p").map(|(_, p)| p)
            && !pid_part.is_empty()
            && pid_part.bytes().all(|b| b.is_ascii_digit())
        {
            names.insert(name.clone(), pid_part.to_owned());
        }
    }

    let mut done = Vec::new();
    let mut conflicts_opt = conflicts;
    for (name, pid_str) in names {
        let Ok(pid) = pid_str.parse::<i64>() else {
            continue;
        };
        let lock = state.proxied.proxy_lock(pid);
        let Ok(guard) = lock.try_lock() else {
            continue;
        };
        let res = settle_move(state, &name, min_age).await;
        drop(guard);
        match res {
            Ok(SettleMoveOutcome::Nothing) => {}
            Ok(SettleMoveOutcome::Done(msg)) => {
                done.push(msg);
            }
            Ok(SettleMoveOutcome::StartDownTunnel { tunnel, clone_id }) => {
                if let Some(ref mut queue) = down_tunnels {
                    queue.push((tunnel, pid, name, Some(clone_id)));
                } else {
                    super::status::start_down_tunnel(state, &tunnel, pid, &name, Some(&clone_id))
                        .await;
                }
            }
            Err(ProxyError::RecoveryConflict { message }) => {
                let _ = writeln!(std::io::stderr(), "WARNING: {message}");
                if let Some(ref mut map) = conflicts_opt {
                    map.insert(name, message);
                }
            }
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not recover the move of {name}: {}",
                    redact::redact(&err.message(), &[])
                );
            }
        }
    }
    done
}

/// Stop `tunnel` if no other live earner (excluding `exclude_id`) still uses it (`pt.py:5869, 5884`).
/// Returns `Ok(true)` if the tunnel is stopped or still wanted by another copy, `Ok(false)` if
/// the stop was not confirmed.
async fn stop_if_unwanted_excluding(
    state: &WorkerState,
    tunnel: &Value,
    exclude_id: Option<&str>,
) -> Result<bool, ProxyError> {
    let members = sidecar::members(state, tunnel).await?;
    let other_live = members.iter().any(|m| {
        exclude_id.is_none_or(|ex| id_of(m) != ex)
            && matches!(status_of(m), "running" | "restarting" | "paused")
    });
    if other_live {
        return Ok(true);
    }
    let tid = id_of(tunnel);
    let _ = state
        .docker
        .stop_container(tid, Some(SIDECAR_STOP_SECONDS))
        .await;
    let _ = gate::stop_gate(state, tunnel, false).await;
    match state.docker.inspect_container(tid).await {
        Ok(re) => Ok(!LIVE_STATES.contains(&status_of(&re))),
        Err(DockerError::NotFound(_)) => Ok(true),
        Err(err) => Err(ProxyError::Docker(err)),
    }
}
pub async fn settle_move(
    state: &WorkerState,
    name: &str,
    min_age: f64,
) -> Result<SettleMoveOutcome, ProxyError> {
    let holder = sidecar::get_container(state, name).await?;
    let aside = sidecar::get_container(state, &format!("{name}{MOVING_SUFFIX}")).await?;
    let staged = sidecar::get_container(state, &format!("{name}{STAGED_SUFFIX}")).await?;

    if holder.as_ref().is_some_and(|c| age_seconds(c) < min_age)
        || staged.as_ref().is_some_and(|c| age_seconds(c) < min_age)
    {
        return Ok(SettleMoveOutcome::Nothing);
    }

    let (marker, old_id, clone_id, mut phase) = markers::move_record(&state.data_dir, name)?;
    if holder.is_none()
        && aside.is_none()
        && staged.is_none()
        && move_ids_are_absent(state, &old_id, &clone_id).await
    {
        let held_set = markers::held(&state.proxied, &state.data_dir)?;
        let tripped_set = markers::tripped_copies(&state.proxied, &state.data_dir)?;
        let containers_set =
            markers::read_names(&markers::marker_path(&state.data_dir, CONTAINER_MARKER))?;
        let prefix = format!("{name}@");
        if !held_set.contains(name)
            && !tripped_set.contains(name)
            && !containers_set.iter().any(|k| k.starts_with(&prefix))
            && markers::set_id(
                &state.proxied,
                &state.data_dir,
                MOVE_MARKER,
                &marker,
                false,
                false,
            )?
        {
            return Ok(SettleMoveOutcome::Done(format!(
                "cleared removed move {name}"
            )));
        }
        return Ok(SettleMoveOutcome::Nothing);
    }

    if markers::watchdog_clears(&state.data_dir)?.contains(name) {
        watchdog::hold_for_trip(state, name)?;
    }

    if aside.is_none() && staged.is_none() {
        if matches!(
            phase.as_str(),
            "started-and-ready" | "committed" | "original-removed"
        ) && holder.as_ref().is_some_and(|h| id_of(h) == clone_id)
            && clone_id != old_id
            && sidecar::get_container(state, &old_id).await?.is_none()
        {
            if !markers::saved_container(&state.proxied, &state.data_dir, name, &clone_id)
                || !markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    MOVE_MARKER,
                    &marker,
                    false,
                    false,
                )?
            {
                return Ok(SettleMoveOutcome::Nothing);
            }
            return Ok(SettleMoveOutcome::Done(format!("finished {name}")));
        }
        if matches!(
            phase.as_str(),
            "" | "created" | "renamed" | "started-and-ready" | "tripped"
        ) && move_engine::settle_undone_move(state, name, &old_id, &clone_id).await?
        {
            return Ok(SettleMoveOutcome::Done(format!("undid {name}")));
        }
        return Ok(SettleMoveOutcome::Nothing);
    }

    let valid_phase = matches!(
        phase.as_str(),
        "" | "created" | "renamed" | "started-and-ready" | "committed" | "tripped"
    );
    let expected_holder_id = if aside.is_some() { &clone_id } else { &old_id };
    if old_id.is_empty()
        || clone_id.is_empty()
        || old_id == clone_id
        || !valid_phase
        || (phase == "committed" && (staged.is_some() || holder.is_none() || aside.is_none()))
        || aside.as_ref().is_some_and(|a| id_of(a) != old_id)
        || staged.as_ref().is_some_and(|s| id_of(s) != clone_id)
        || holder
            .as_ref()
            .is_some_and(|h| id_of(h) != expected_holder_id)
    {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": name}),
            ),
        });
    }

    let ids = (name, old_id.as_str(), clone_id.as_str());
    let mut holder = holder;
    let mut staged = staged;
    let clone_ref = if holder.is_some() && aside.is_some() {
        holder.as_ref()
    } else {
        staged.as_ref()
    };

    if let Some(ref a) = aside
        && phase == "tripped"
    {
        watchdog::hold_owed(state, name, a, clone_ref, ids, &phase).await?;
    }

    let source_id = aside.as_ref().map(tunnel_id_of).unwrap_or("").to_owned();
    let recovery_source_id = if phase == "committed" {
        String::new()
    } else {
        source_id.clone()
    };

    let mut source_error: Option<DockerError> = None;
    let source = if !source_id.is_empty() {
        match sidecar::get_container(state, &source_id).await {
            Ok(c) => c,
            Err(err) => {
                if !recovery_source_id.is_empty() {
                    source_error = Some(err);
                }
                None
            }
        }
    } else {
        None
    };

    let destination_id = clone_ref.map(tunnel_id_of).unwrap_or("").to_owned();
    let destination = if !destination_id.is_empty() {
        sidecar::get_container(state, &destination_id).await?
    } else {
        None
    };

    let clone_started = aside.is_some() && clone_ref.is_some_and(move_engine::ever_started);
    let mut destination_tripped = clone_started && destination.is_none();
    if clone_started && let Some(ref dest) = destination {
        for attempt in 0..2 {
            match watchdog::tripped(state, Some(dest)).await {
                Ok(t) => {
                    destination_tripped = t;
                    break;
                }
                Err(err) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not read {destination_id} for a trip: {}",
                        redact::redact(&err.to_string(), &[])
                    );
                    destination_tripped = attempt == 1;
                }
            }
        }
    }

    if let Some(src_err) = source_error
        && !(aside.is_some() && (destination_tripped || phase == "tripped"))
    {
        if !clone_started
            || watchdog::trip_seen(state, destination.as_ref(), false, false, None).await
                != Some(true)
        {
            return Err(ProxyError::Docker(src_err));
        }
        destination_tripped = true;
    }

    if let Some(ref a) = aside
        && phase != "tripped"
        && (destination_tripped
            || (!recovery_source_id.is_empty()
                && watchdog::tripped(state, source.as_ref()).await?))
    {
        watchdog::hold_owed(state, name, a, clone_ref, ids, &phase).await?;
    }

    let wants_start = !markers::held(&state.proxied, &state.data_dir)?.contains(name);

    if phase == "committed"
        && let Some(ref a) = aside
        && !matches!(status_of(a), "exited" | "dead" | "removing")
    {
        let slug = label(a, LABEL_SERVICE).unwrap_or("");
        let _ = state
            .docker
            .stop_container(id_of(a), Some(stop_timeout(state, slug)))
            .await;
        let reloaded = state.docker.inspect_container(id_of(a)).await?;
        if !matches!(status_of(&reloaded), "exited" | "dead" | "removing") {
            return Ok(SettleMoveOutcome::Nothing);
        }
    }

    if phase == "committed"
        && let Some(ref src) = source
        && let Some(ref a) = aside
        && is_tunnel(Some(src), None)
        && label(src, LABEL_PROXY) == label(a, LABEL_PROXY)
    {
        let _ = stop_if_unwanted_excluding(state, src, Some(id_of(a))).await;
    }

    if let Some(ref a) = aside
        && !wants_start
        && (phase == "committed" || going(Some(a)))
    {
        if let Some(c) = clone_ref {
            let re = state.docker.inspect_container(id_of(c)).await?;
            if LIVE_STATES.contains(&status_of(&re)) || status_of(&re) == "paused" {
                let slug = label(&re, LABEL_SERVICE).unwrap_or("");
                let _ = state
                    .docker
                    .stop_container(id_of(&re), Some(stop_timeout(state, slug)))
                    .await;
            }
            let re2 = state.docker.inspect_container(id_of(c)).await?;
            if !matches!(status_of(&re2), "created" | "exited" | "dead" | "removing") {
                return Ok(SettleMoveOutcome::Nothing);
            }
        }
        if phase == "committed" {
            if let Some(ref dest) = destination
                && let Some(ref h) = holder
                && is_tunnel(Some(dest), None)
                && label(dest, LABEL_PROXY) == label(h, LABEL_PROXY)
            {
                let mut inspect_trip = clone_started && !destination_tripped;
                if inspect_trip
                    && watchdog::trip_seen(state, Some(dest), false, false, None).await
                        != Some(false)
                {
                    watchdog::hold_owed(state, name, a, clone_ref, ids, &phase).await?;
                    inspect_trip = false;
                }
                if !stop_if_unwanted_excluding(state, dest, None)
                    .await
                    .unwrap_or(false)
                {
                    return Ok(SettleMoveOutcome::Nothing);
                }
                if inspect_trip
                    && watchdog::trip_seen(state, Some(dest), false, true, None).await
                        != Some(false)
                {
                    watchdog::hold_owed(state, name, a, clone_ref, ids, &phase).await?;
                }
            }
            return if retire_committed_move_original(state, name, a).await {
                Ok(SettleMoveOutcome::Done(format!("removed {}", name_of(a))))
            } else {
                Ok(SettleMoveOutcome::Nothing)
            };
        }
        return Ok(SettleMoveOutcome::Nothing);
    }

    // If holder is missing and staged exists, rename staged into place when safe.
    if holder.is_none()
        && let Some(st) = staged.as_ref()
    {
        let can_rename_staged = aside.is_none()
            || (wants_start
                && (phase == "created" || source.is_none())
                && destination
                    .as_ref()
                    .is_some_and(|d| is_tunnel(Some(d), None))
                && sidecar::ready_run(state, id_of(destination.as_ref().unwrap()), true)
                    .await
                    .is_some());
        if can_rename_staged {
            state.docker.rename_container(id_of(st), name).await?;
            if aside.is_none() {
                markers::record_container(&state.proxied, &state.data_dir, name, Some(&clone_id));
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    MOVE_MARKER,
                    &marker,
                    false,
                    false,
                );
                return Ok(SettleMoveOutcome::Done(format!("finished {name}")));
            }
            holder = staged.take();
            markers::record_pair(
                &state.proxied,
                &state.data_dir,
                MOVE_MARKER,
                name,
                &old_id,
                &clone_id,
                "renamed",
                false,
            )?;
            phase = "renamed".to_owned();
        }
    }

    let mut can_finish = holder.is_some()
        && aside.is_some()
        && wants_start
        && holder.as_ref().is_some_and(|h| !going(Some(h)))
        && phase != "tripped";
    if can_finish
        && destination.is_none()
        && !destination_id.is_empty()
        && !clone_started
        && phase != "committed"
    {
        can_finish = false;
    }

    let mut destination_clean = false;
    if can_finish {
        let Some(ref dest) = destination else {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.not_started_not_tunnel_proved",
                    json!({"name": name}),
                ),
            });
        };
        if !is_tunnel(Some(dest), None) {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.not_started_not_tunnel_proved",
                    json!({"name": name}),
                ),
            });
        }
        let obsolete = tunnel_mgr::replaced_before_use(dest);
        if obsolete
            && phase == "committed"
            && label(dest, LABEL_PROXY) == label(holder.as_ref().unwrap(), LABEL_PROXY)
        {
            let a = aside.as_ref().unwrap();
            return if retire_committed_move_original(state, name, a).await {
                Ok(SettleMoveOutcome::Done(format!("removed {}", name_of(a))))
            } else {
                Ok(SettleMoveOutcome::Nothing)
            };
        }
        if obsolete && going(aside.as_ref()) {
            return Ok(SettleMoveOutcome::Nothing);
        }
        can_finish = !obsolete;
    }

    if can_finish {
        let dest = destination.as_ref().unwrap();
        let h = holder.as_ref().unwrap();
        let gate_down = status_of(dest) == "running"
            && gate::is_isolated(Some(dest))
            && !gate::gate_running(state, dest).await.unwrap_or(false);
        let down = gate_down || status_of(dest) == "exited";
        let failed_run = status_of(dest) == "exited"
            && watchdog::exit_code_of(Some(dest)) == Some(1)
            && age_seconds(h) >= state.proxied.staged_stale_seconds as f64;
        if down && !failed_run {
            if !move_engine::ever_started(h)
                || watchdog::trip_seen(state, Some(dest), false, false, None).await == Some(false)
            {
                return Ok(SettleMoveOutcome::StartDownTunnel {
                    tunnel: dest.clone(),
                    clone_id,
                });
            }
            if phase == "committed" {
                watchdog::hold_move_for_trip(state, name, aside.as_ref().unwrap(), Some(h), true)
                    .await?;
            }
            can_finish = false;
        }
        // `pt.py:5951-5989`: clock is the start of the destination's run (`StartedAt`),
        // not the age of the holder.
        if can_finish {
            let run = sidecar::started_at(dest).to_owned();
            let stale_unready = !down
                && sidecar::seconds_since(&run) >= state.proxied.staged_stale_seconds as f64
                && sidecar::ready_missing(state, dest).await;
            if failed_run || stale_unready {
                let saved_as_copy = markers::read_names(&markers::marker_path(
                    &state.data_dir,
                    markers::CONTAINER_MARKER,
                ))?
                .contains(&format!("{name}@{clone_id}"));
                let run_changed = !down && !sidecar::same_run(state, id_of(dest), &run).await;
                if matches!(phase.as_str(), "started-and-ready" | "committed")
                    || going(aside.as_ref())
                    || saved_as_copy
                    || run_changed
                {
                    return Ok(if down {
                        SettleMoveOutcome::StartDownTunnel {
                            tunnel: dest.clone(),
                            clone_id,
                        }
                    } else {
                        SettleMoveOutcome::Nothing
                    });
                }
                if !down {
                    if sidecar::read_exit(state, dest, true).await.is_some() {
                        return Ok(SettleMoveOutcome::Nothing);
                    }
                    let gate_c = if gate::is_isolated(Some(dest)) {
                        gate::gate_of(state, dest).await?
                    } else {
                        None
                    };
                    let mut seen = Vec::with_capacity(2);
                    for c in [Some(dest), gate_c.as_ref()] {
                        let s = match c {
                            Some(ct)
                                if status_of(ct) != "running"
                                    && watchdog::exited_killed(Some(ct)) =>
                            {
                                None
                            }
                            other => watchdog::trip_file(state, other).await,
                        };
                        seen.push(s);
                    }
                    let seen_true = seen.contains(&Some(true));
                    if seen_true {
                        watchdog::hold_trip_in(
                            state,
                            dest,
                            name,
                            aside.as_ref().unwrap(),
                            h,
                            true,
                        )
                        .await?;
                    }
                    let trip = watchdog::stop_and_read_trip(state, dest, &seen).await;
                    destination_clean = trip == Some(false);
                    if trip != Some(false) && !seen_true {
                        watchdog::hold_trip_in(
                            state,
                            dest,
                            name,
                            aside.as_ref().unwrap(),
                            h,
                            trip == Some(true),
                        )
                        .await?;
                    }
                }
                can_finish = false;
            }
        }
    }

    let mut verdict = if can_finish && move_engine::ever_started(holder.as_ref().unwrap()) {
        watchdog::trip_seen(state, destination.as_ref(), false, false, None).await
    } else {
        Some(false)
    };
    if verdict.is_none() && phase != "committed" {
        let passes = {
            let mut map = state
                .proxied
                .unread_trip_passes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(name.to_owned()).or_insert(0);
            *entry += 1;
            *entry
        };
        if passes < UNREAD_TRIP_PASSES {
            return Ok(SettleMoveOutcome::Nothing);
        }
        verdict = Some(true);
    }
    state
        .proxied
        .unread_trip_passes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(name);
    if verdict == Some(true) {
        if phase == "committed" {
            watchdog::hold_move_for_trip(
                state,
                name,
                aside.as_ref().unwrap(),
                holder.as_ref(),
                true,
            )
            .await?;
        }
        can_finish = false;
    }

    if can_finish {
        let dest = destination.as_ref().unwrap();
        let h_now = state
            .docker
            .inspect_container(id_of(holder.as_ref().unwrap()))
            .await?;
        if !matches!(phase.as_str(), "started-and-ready" | "committed")
            || status_of(&h_now) != "running"
            || move_engine::earner_action(&h_now, dest, true).is_some()
        {
            let slug = label(&h_now, LABEL_SERVICE).unwrap_or("");
            if let Err(err) =
                sidecar::started_or_raise(state, &h_now, dest, slug, status_of(&h_now) == "running")
                    .await
            {
                let msg_lower = err.message().to_ascii_lowercase();
                let missing = matches!(err, ProxyError::Docker(DockerError::NotFound(_)))
                    || msg_lower.contains("no such container")
                    || msg_lower.contains("no such volume")
                    || msg_lower.contains("no such image");
                if phase == "committed" || !missing {
                    return Err(err);
                }
                can_finish = false;
            }
        }
    }

    if can_finish {
        let a = aside.as_ref().unwrap();
        let h = holder.as_ref().unwrap();
        match async {
            move_engine::check_move_tunnel_trip(state, &recovery_source_id, name, false).await?;
            let carried = move_engine::carry_redeploy(state, name, &old_id, &clone_id).await?;
            let finished = move_engine::finish_copy_move(
                state,
                a,
                h,
                ids,
                &recovery_source_id,
                None,
                phase == "committed",
            )
            .await;
            Ok::<(Option<String>, Result<bool, FinishMoveError>), ProxyError>((carried, finished))
        }
        .await
        {
            Ok((_, Err(FinishMoveError::CommittedTrip(_)))) => {
                return Ok(SettleMoveOutcome::Nothing);
            }
            Ok((_, Err(FinishMoveError::Proxy(ProxyError::TunnelTripped { .. }))))
            | Err(ProxyError::TunnelTripped { .. }) => {
                watchdog::hold_move_for_trip(state, name, a, Some(h), true).await?;
                if phase == "committed" || going(Some(a)) {
                    return Ok(SettleMoveOutcome::Nothing);
                }
            }
            Ok((carried, Ok(finished))) => {
                if !finished {
                    return Ok(SettleMoveOutcome::Nothing);
                }
                if let Some(aside_id) = carried {
                    move_engine::forget_carried(state, name, &aside_id, &old_id).await;
                }
                return Ok(SettleMoveOutcome::Done(format!("removed {}", name_of(a))));
            }
            Ok((_, Err(other))) => return Err(other.into_proxy_error()),
            Err(err) => return Err(err),
        }
    }

    if phase == "committed" {
        return Ok(SettleMoveOutcome::Nothing);
    }

    let rejected = if staged.is_some() {
        staged.as_ref()
    } else if aside.is_some() {
        holder.as_ref()
    } else {
        None
    };

    if let Some(ref a) = aside
        && let Some(rej) = rejected
        && move_engine::ever_started(rej)
    {
        let stopped = move_engine::stop_quietly(state, rej).await;
        if !stopped
            || (!destination_clean
                && watchdog::trip_seen(state, destination.as_ref(), false, false, None).await
                    != Some(false))
        {
            watchdog::hold_owed(state, name, a, Some(rej), ids, &phase).await?;
            destination_clean = true;
        }
    }
    let _ = destination_clean;
    if let Some(ref a) = aside
        && !recovery_source_id.is_empty()
        && watchdog::trip_seen(state, source.as_ref(), false, false, None).await == Some(true)
    {
        watchdog::hold_owed(state, name, a, rejected, ids, &phase).await?;
    }

    if let Some(ref a) = aside {
        let re_a = state.docker.inspect_container(id_of(a)).await?;
        if matches!(status_of(&re_a), "removing" | "dead") {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                    json!({"name": name}),
                ),
            });
        }
    }
    if let Some(rej) = rejected {
        let _ = sidecar::remove_quietly(state, rej, 2, false, true).await;
    }
    if let Some(ref a) = aside {
        state.docker.rename_container(id_of(a), name).await?;
    }
    if !move_engine::settle_undone_move(state, name, &old_id, &clone_id).await? {
        return Ok(SettleMoveOutcome::Nothing);
    }
    Ok(SettleMoveOutcome::Done(if aside.is_some() {
        format!("restored {name}")
    } else {
        format!("removed {}", name_of(staged.as_ref().unwrap()))
    }))
}

pub use super::move_engine::aside_is_copy;

/// Whether a `-moving` half has a committed move record (`_committed_move`, `pt.py:649-666`).
pub fn committed_move(
    state: &WorkerState,
    name: &str,
    holder: Option<&Value>,
    aside: &Value,
    has_staged: bool,
) -> Option<String> {
    let h = holder?;
    if has_staged || !matches!(status_of(aside), "exited" | "dead" | "removing") {
        return None;
    }
    let (_, old_id, clone_id, phase) = markers::move_record(&state.data_dir, name).ok()?;
    if old_id != clone_id
        && id_of(aside) == old_id
        && id_of(h) == clone_id
        && (phase == "committed" || (phase == "started-and-ready" && going(Some(aside))))
    {
        Some(phase)
    } else {
        None
    }
}

/// Whether `aside` is `name`'s own earner by its labels (`_is_aside_of`).
pub fn is_aside_of(aside: Option<&Value>, name: &str) -> bool {
    let Some(c) = aside else {
        return false;
    };
    if !is_earner(Some(c)) {
        return false;
    }
    let Some(pid_str) = label(c, LABEL_PROXY) else {
        return false;
    };
    let Ok(pid) = pid_str.parse::<i64>() else {
        return false;
    };
    let slug = label(c, LABEL_SERVICE).unwrap_or("");
    name == earner_name(slug, pid)
}

/// Settle an old earner left under `-replaced` (`_settle_replaced`).
pub async fn settle_replaced(
    state: &WorkerState,
    aside: &Value,
) -> Result<Option<String>, ProxyError> {
    settle_replaced_with_expected(state, aside, None).await
}

/// Settle an old earner left under `-replaced` with an optional `expected` target check.
pub async fn settle_replaced_with_expected(
    state: &WorkerState,
    aside: &Value,
    expected: Option<&str>,
) -> Result<Option<String>, ProxyError> {
    let aside_name = name_of(aside);
    let Some(canonical) = aside_name.strip_suffix(REPLACED_SUFFIX) else {
        return Ok(None);
    };
    if !is_aside_of(Some(aside), canonical) {
        return Ok(None);
    }
    for suffix in [STAGED_SUFFIX, MOVING_SUFFIX] {
        let half = format!("{canonical}{suffix}");
        if sidecar::get_container(state, &half).await?.is_some() {
            return Ok(None);
        }
    }
    let holder = sidecar::get_container(state, canonical).await?;
    if let Some(exp) = expected {
        let actual_id = holder
            .as_ref()
            .map(id_of)
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        if actual_id != exp {
            return Err(ProxyError::DeployTargetChanged {
                actual: actual_id.to_owned(),
                message: "The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.".to_owned(),
            });
        }
    }
    let Some(holder_c) = holder else {
        // Name is free: restore the aside container back to canonical name.
        state
            .docker
            .rename_container(id_of(aside), canonical)
            .await?;
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            KEPT_MARKER,
            id_of(aside),
            false,
            false,
        );
        return Ok(Some(format!("restored {canonical}")));
    };
    if id_of(&holder_c) == id_of(aside) {
        return Ok(None);
    }
    move_engine::require_resolved_deploy(state, &holder_c, Some(aside))?;
    let failed = match aside_is_copy(state, &holder_c, aside) {
        Ok(v) => v,
        Err(exc) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read which replacements failed ({exc}); {aside_name} is left aside"
            );
            return Ok(None);
        }
    };
    if failed {
        // Uncommitted / failed replacement: remove failed holder first; if Docker refuses,
        // both stay as they are so the aside is never lost.
        sidecar::remove_quietly(state, &holder_c, 2, false, false).await?;
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            FAILED_MARKER,
            id_of(&holder_c),
            false,
            false,
        );
        state
            .docker
            .rename_container(id_of(aside), canonical)
            .await?;
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            KEPT_MARKER,
            id_of(aside),
            false,
            false,
        );
        markers::forget_created(
            &state.proxied,
            &state.data_dir,
            canonical,
            id_of(aside),
            id_of(&holder_c),
        );
        return Ok(Some(format!("restored {canonical}")));
    }
    // Replacement committed: retire the aside once holder runs in a ready tunnel.
    if !move_engine::committed_aside(state, &holder_c, aside) {
        return Ok(None);
    }
    if status_of(&holder_c) == "running" {
        let tid = tunnel_id_of(&holder_c);
        if !tid.is_empty()
            && sidecar::ready_run(state, tid, true).await.is_some()
            && move_engine::remove_original(state, aside, &holder_c, None, "", None, false)
                .await
                .is_ok()
        {
            sidecar::remove_anonymous_volumes(state, aside).await;
            markers::forget_created(
                &state.proxied,
                &state.data_dir,
                canonical,
                id_of(aside),
                id_of(&holder_c),
            );
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                KEPT_MARKER,
                id_of(aside),
                false,
                false,
            );
            return Ok(Some(format!("removed {aside_name}")));
        }
    }
    Ok(None)
}

/// Settle a `-replaced` aside under its proxy lock if not busy (`_settle_replaced_unless_busy`).
pub async fn settle_replaced_unless_busy(state: &WorkerState, aside: &Value) -> Option<String> {
    let pid = label(aside, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok())?;
    let lock = state.proxied.proxy_lock(pid);
    let Ok(_guard) = lock.try_lock() else {
        return None;
    };
    let Ok(reloaded) = state.docker.inspect_container(id_of(aside)).await else {
        return None;
    };
    match settle_replaced(state, &reloaded).await {
        Ok(_) => None,
        Err(ProxyError::RecoveryConflict { message }) => {
            let _ = writeln!(std::io::stderr(), "WARNING: {message}");
            Some(message)
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not settle {}: {}",
                name_of(&reloaded),
                redact::redact(&err.message(), &[])
            );
            None
        }
    }
}

/// Finish a stale staged shared tunnel that still holds copies (`_finish_stale_staged`).
///
/// Caller must already hold `state.proxied.swap_lock` (e.g. `status::status_with_inventory_ref`).
pub async fn finish_stale_staged(
    state: &WorkerState,
    staged: &Value,
) -> Option<(String, Option<Value>)> {
    let pid = label(staged, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok())?;
    if !is_shared(Some(staged), Some(pid)) {
        return None;
    }
    let lock = state.proxied.proxy_lock(pid);
    let Ok(_guard) = lock.try_lock() else {
        return Some((
            t("reason.tunnel.busy", json!({})),
            Some(json!({"code": "reason.tunnel.busy", "params": {}})),
        ));
    };
    let key = own_key(Some(staged));
    let final_name = shared_tunnel_name(pid, key);
    let current = match sidecar::get_container(state, &final_name).await {
        Ok(c) => c,
        Err(err) => return Some((redact::redact(&err.to_string(), &[]), None)),
    };
    if let Some(ref cur) = current
        && !is_tunnel_for(Some(cur), pid, key)
    {
        return Some((
            t("reason.tunnel.name_taken", json!({"name": final_name})),
            Some(json!({"code": "reason.tunnel.name_taken", "params": {"name": final_name}})),
        ));
    }
    if let Ok(half) = move_engine::moving_copies(state, staged, current.as_ref()).await
        && !half.is_empty()
    {
        let count = half.len();
        let names = half.into_iter().collect::<Vec<_>>().join(", ");
        return Some((
            t(
                "reason.tunnel.half_moved",
                json!({"names": names, "count": count}),
            ),
            Some(json!({
                "code": "reason.tunnel.half_moved",
                "params": {"names": names, "count": count}
            })),
        ));
    }
    if tunnel_mgr::replaced_before_use(staged) {
        let failed = state
            .proxied
            .replace_failed
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(f) = failed
            .get(id_of(staged))
            .or_else(|| current.as_ref().and_then(|c| failed.get(id_of(c))))
        {
            return Some((f.reason.clone(), f.reason_wire.clone()));
        }
        return Some(("Waiting to replace an older tunnel.".to_owned(), None));
    }
    let res = tunnel_mgr::finish_staged(
        state,
        staged,
        current.as_ref(),
        &final_name,
        None,
        None,
        None,
    )
    .await;
    match res {
        Ok(_) => None,
        Err(tunnel_mgr::FinishStagedError::Unusable(msg)) => Some((msg, None)),
        Err(tunnel_mgr::FinishStagedError::Proxy(ProxyError::DeployTargetChanged { .. })) => {
            Some((
                t("reason.tunnel.recovery_skipped_target_changed", json!({})),
                Some(json!({
                    "code": "reason.tunnel.recovery_skipped_target_changed",
                    "params": {}
                })),
            ))
        }
        Err(tunnel_mgr::FinishStagedError::Proxy(err)) => {
            let txt = redact::redact(&err.message(), &[]);
            Some((txt.chars().take(300).collect(), None))
        }
    }
}

/// Remove an empty shared tunnel under its proxy lock (`_drop_empty_shared`).
pub async fn drop_empty_shared(state: &WorkerState, tunnel: &Value) {
    let Some(pid) = label(tunnel, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok()) else {
        return;
    };
    let lock = state.proxied.proxy_lock(pid);
    let Ok(_guard) = lock.try_lock() else {
        return;
    };
    let tname = name_of(tunnel);
    let Ok(Some(current)) = sidecar::get_container(state, &tname).await else {
        return;
    };
    if !sidecar::members(state, &current)
        .await
        .map(|m| m.is_empty())
        .unwrap_or(false)
    {
        return;
    }
    let key = own_key(Some(&current));
    let final_name = shared_tunnel_name(pid, key);
    if name_of(&current) == tunnel_mgr::replacement_backup_name(&final_name, &current) {
        let replacement = sidecar::get_container(state, &final_name)
            .await
            .ok()
            .flatten();
        if replacement.is_none() && !markers::promotion_pending(&state.data_dir, &final_name) {
            let _ =
                sidecar::remove_quietly(state, &current, SIDECAR_STOP_SECONDS, true, true).await;
            return;
        }
        let Some(rep) = replacement else {
            return;
        };
        if !is_tunnel_for(Some(&rep), pid, key) {
            return;
        }
        if move_engine::remove_original(state, &current, &rep, None, "", None, false)
            .await
            .is_err()
        {
            super::ops::stop_if_unwanted(state, &current).await;
        }
    } else {
        if name_of(&current) == final_name {
            if markers::promotion_pending(&state.data_dir, &final_name) {
                return;
            }
            if let Ok(all) = state.docker.list_containers(true).await {
                for item in all {
                    if label(&item, LABEL_MANAGED) == Some("true")
                        && label(&item, LABEL_ROLE) == Some(ROLE_TUNNEL)
                        && label(&item, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok())
                            == Some(pid)
                        && is_tunnel_for(Some(&item), pid, key)
                        && name_of(&item) == tunnel_mgr::replacement_backup_name(&final_name, &item)
                        && sidecar::members(state, &item)
                            .await
                            .is_ok_and(|m| !m.is_empty())
                    {
                        return;
                    }
                }
            }
        }
        let _ = tunnel_mgr::drop_if_empty(state, Some(&current)).await;
    }
}

/// Retry stopping/retiring failed or pending watchdog gates (`_retry_failed_gates`).
pub async fn retry_failed_gates(
    state: &WorkerState,
    tunnels: &[Value],
    found_ids: &HashSet<String>,
) {
    let failed_ids: Vec<(String, String)> = {
        let map = state
            .proxied
            .failed_gates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    for (tid, gid) in failed_ids {
        let tunnel_gone = !found_ids.contains(&tid)
            && matches!(sidecar::get_container(state, &tid).await, Ok(None));
        if tunnel_gone || gate::retire_failed_gate(state, &gid).await.unwrap_or(false) {
            let mut map = state
                .proxied
                .failed_gates
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if map.get(&tid).map(String::as_str) == Some(gid.as_str()) {
                map.remove(&tid);
            }
        }
    }

    let pending: Vec<(String, Option<String>)> = {
        let mut map = state
            .proxied
            .pending_gate_stops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|tid, _| found_ids.contains(tid));
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    for (tid, gid) in pending {
        if let Some(t_c) = tunnels.iter().find(|t| id_of(t) == tid)
            && let Some(pid) = label(t_c, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok())
        {
            let lock = state.proxied.proxy_lock(pid);
            if let Ok(_guard) = lock.try_lock() {
                watchdog::retry_watchdog_gate_stop(state, t_c, gid.as_deref()).await;
            }
        }
    }
}

/// Remove orphaned gate containers and networks whose owning tunnel no longer exists (`_sweep_gates`).
pub async fn sweep_gates(state: &WorkerState) {
    let Ok(all) = state.docker.list_containers(true).await else {
        return;
    };
    let live_tags: HashSet<String> = all
        .iter()
        .filter_map(|c| {
            label(c, LABEL_GATE)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect();
    let stale_secs = state.proxied.staged_stale_seconds as f64;
    let mut gated_tags: HashSet<String> = HashSet::new();
    for c in &all {
        if let Some(tag) = label(c, LABEL_GATE_OF).filter(|s| !s.is_empty()) {
            gated_tags.insert(tag.to_owned());
            if !live_tags.contains(tag) {
                let inspected = sidecar::get_container(state, id_of(c)).await.ok().flatten();
                let target = inspected.as_ref().unwrap_or(c);
                if age_seconds(target) >= stale_secs {
                    gate::drop_gate(state, tag).await;
                }
            }
        }
    }
    if let Ok(networks) = state.docker.list_networks().await {
        for net in networks {
            let tag = net
                .pointer("/Labels")
                .and_then(|l| l.get(LABEL_GATE_OF))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let net_name = net.get("Name").and_then(Value::as_str).unwrap_or("");
            let net_id = net.get("Id").and_then(Value::as_str).unwrap_or(net_name);
            if let Some(tag) = tag
                && !live_tags.contains(tag)
                && !gated_tags.contains(tag)
                && net_name == gate_name(tag)
                && age_seconds(&net) >= stale_secs
            {
                let _ = state.docker.remove_network(net_id).await;
            }
        }
    }
    let _ = started_at;
}
