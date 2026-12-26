//! Moving proxied copies between tunnels (`_clone_into`, `_move_members`, `_remove_original`,
//! `_successor_ready`, `_check_move_targets`, and move-phase rollback/commit).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use cashpilot_tunnel_spec::{LABEL_SERVICE, redact};

const PROXIED_FORBIDDEN_CAPS: &[&str] = &[
    "NET_ADMIN",
    "NET_RAW",
    "SYS_ADMIN",
    "SYS_MODULE",
    "SYS_PTRACE",
];
const PROXIED_ISOLATED_CAPS: &[&str] = &["NET_ADMIN", "NET_RAW"];
const PROXIED_ISOLATED_DEVICES: &[&str] = &["/dev/net/tun"];
use serde_json::{Map, Value, json};

use crate::deploy::REPLACED_SUFFIX;
use crate::guards::{id_of, label, labels, name_of, status_of, stop_timeout};
use crate::i18n::t;
use crate::state::WorkerState;
use cashpilot_worker_runtime::DockerError;

use super::gate;
use super::markers::{
    self, CREATED_MARKER, HELD_MARKER, KEPT_MARKER, MOVE_MARKER, WATCHDOG_CLEAR_SUFFIX,
};
use super::sidecar::{self, LIVE_STATES, image_of, is_tunnel, started_at, tunnel_id_of};
use super::tunnel_mgr;
use super::watchdog;
use super::{ProxyError, SIDECAR_STOP_SECONDS};

/// Approval context passed from a Start / start-checked call when moving copies across tunnels.
#[derive(Debug, Clone)]
pub struct StartApproval {
    pub selected: String,
    pub expected: BTreeMap<String, String>,
    pub grouped: bool,
    pub unless_tripped: bool,
    pub clear_selected_hold: bool,
}

/// Internal outcome distinguishing a move commit failure that must stay recoverable
/// or a trip detected after the original was deleted.
#[derive(Debug)]
pub enum FinishMoveError {
    Proxy(ProxyError),
    CommitPending(ProxyError),
    CommittedTrip(ProxyError),
}

impl FinishMoveError {
    pub fn into_proxy_error(self) -> ProxyError {
        match self {
            Self::Proxy(e) | Self::CommitPending(e) | Self::CommittedTrip(e) => e,
        }
    }
}

/// Whether `member` is a `-replaced` aside container whose redeploy already committed.
pub fn is_aside_of(aside: &Value, canonical_name: &str) -> bool {
    name_of(aside) == format!("{canonical_name}{REPLACED_SUFFIX}")
}

/// Whether `holder` was created by a deploy over `previous` (`_created_by_deploy`).
pub fn created_by_deploy(
    state: &WorkerState,
    holder: &Value,
    previous: &str,
) -> std::io::Result<bool> {
    let key = markers::created_key(&name_of(holder), previous, id_of(holder));
    let created = markers::read_names(&markers::marker_path(&state.data_dir, CREATED_MARKER))?;
    Ok(created.contains(&key))
}

/// Whether `aside` (`-replaced`) is still the authoritative copy over `holder` (`_aside_is_copy`).
///
/// Exact 3.x rule: not going(aside), created_by_deploy(holder, aside.id), and either
/// aside.id is in KEPT_MARKER or holder is recorded failed.
pub fn aside_is_copy(state: &WorkerState, holder: &Value, aside: &Value) -> std::io::Result<bool> {
    if sidecar::going(Some(aside)) {
        return Ok(false);
    }
    if !created_by_deploy(state, holder, id_of(aside))? {
        return Ok(false);
    }
    let kept = markers::read_names(&markers::marker_path(&state.data_dir, KEPT_MARKER))?;
    if kept.contains(id_of(aside)) {
        return Ok(true);
    }
    markers::recorded_failed(&state.data_dir, &name_of(holder), id_of(holder))
}

/// Whether `aside_id` is the old earner of a committed redeploy of `canonical` -> `holder_id`.
///
/// Exact 3.x rule (`_committed_aside`): CREATED_MARKER has `(canonical, aside_id, holder_id)`,
/// `aside_id` is no longer in `KEPT_MARKER`, and `holder_id` is not recorded failed.
/// Any unreadable marker file means "not committed" (`false`).
pub fn committed_aside_ids(
    state: &WorkerState,
    canonical: &str,
    aside_id: &str,
    holder_id: &str,
) -> bool {
    let expected = markers::created_key(canonical, aside_id, holder_id);
    let Ok(created) = markers::read_names(&markers::marker_path(&state.data_dir, CREATED_MARKER))
    else {
        return false;
    };
    if !created.contains(&expected) {
        return false;
    }
    let Ok(kept) = markers::read_names(&markers::marker_path(&state.data_dir, KEPT_MARKER)) else {
        return false;
    };
    if kept.contains(aside_id) {
        return false;
    }
    let Ok(failed) = markers::recorded_failed(&state.data_dir, canonical, holder_id) else {
        return false;
    };
    !failed
}

/// Whether `aside` is the old earner of a committed redeploy of `member` (`_committed_aside`).
pub fn committed_aside(state: &WorkerState, member: &Value, aside: &Value) -> bool {
    committed_aside_ids(state, &name_of(member), id_of(aside), id_of(member))
}

/// Refuse to touch a name holder that an interrupted deploy cannot identify (`_require_resolved_deploy`).
pub fn require_resolved_deploy(
    state: &WorkerState,
    member: &Value,
    aside: Option<&Value>,
) -> Result<(), ProxyError> {
    let name = name_of(member);
    let previous = aside.map(id_of).unwrap_or("none");
    let conflict = || ProxyError::RecoveryConflict {
        message: t(
            "err.proxy_tunnel.recovery_skipped_deploy_record_cannot",
            json!({"name": name}),
        ),
    };
    let is_failed =
        markers::recorded_failed(&state.data_dir, &name, id_of(member)).map_err(|_| conflict())?;
    if aside.is_some() || is_failed {
        let created = created_by_deploy(state, member, previous).map_err(|_| conflict())?;
        if !created {
            return Err(conflict());
        }
    }
    Ok(())
}

/// A staged or aside container is never a target the owner can approve (`_require_settled_move`).
pub async fn require_settled_move(state: &WorkerState, name: &str) -> Result<(), ProxyError> {
    let s1 = name.strip_suffix(super::STAGED_SUFFIX).unwrap_or(name);
    let s2 = s1.strip_suffix(super::MOVING_SUFFIX).unwrap_or(s1);
    let canonical = s2.strip_suffix(REPLACED_SUFFIX).unwrap_or(s2);
    if canonical != name {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_container_still_holds",
                json!({"canonical": canonical, "name": name}),
            ),
        });
    }
    for suffix in [super::STAGED_SUFFIX, super::MOVING_SUFFIX] {
        let suffixed = format!("{name}{suffix}");
        if sidecar::get_container(state, &suffixed).await?.is_some() {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_container_still_holds_2",
                    json!({"name": name, "value": suffixed}),
                ),
            });
        }
    }
    Ok(())
}

/// A copy whose redeploy is not settled is never moved, nor offered for approval (`_require_settled_deploy`).
pub async fn require_settled_deploy(state: &WorkerState, member: &Value) -> Result<(), ProxyError> {
    let name = name_of(member);
    let aside_name = format!("{name}{REPLACED_SUFFIX}");
    let aside = sidecar::get_container(state, &aside_name).await?;
    require_resolved_deploy(state, member, aside.as_ref())?;
    let failed = markers::recorded_failed(&state.data_dir, &name, id_of(member)).map_err(|_| {
        ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_previous_deploy_has",
                json!({"name": name}),
            ),
        }
    })?;
    if failed
        || (aside
            .as_ref()
            .is_some_and(|a| !committed_aside(state, member, a)))
    {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_previous_deploy_has",
                json!({"name": name}),
            ),
        });
    }
    Ok(())
}

/// Check that the current container matches `expected`, returning `ProxyError::DeployTargetChanged` if not.
pub fn require_deploy_target(expected: &str, current: Option<&Value>) -> Result<(), ProxyError> {
    let actual = current.map(id_of).unwrap_or("none");
    if actual != expected {
        return Err(ProxyError::DeployTargetChanged {
            actual: actual.to_owned(),
            message: t("worker.container_changed_reload_and_try_again", json!({})),
        });
    }
    Ok(())
}

/// Verify `member` matches its expected container ID and is settled (`_move_expected`).
pub async fn move_expected(
    state: &WorkerState,
    member: &Value,
    target: Option<&StartApproval>,
) -> Result<String, ProxyError> {
    let name = name_of(member);
    require_settled_move(state, &name).await?;
    let saved = if target.is_none_or(|t| !t.grouped) {
        markers::recorded_containers(&state.data_dir)
            .get(&name)
            .cloned()
            .unwrap_or_else(|| "none".to_owned())
    } else {
        "none".to_owned()
    };
    let expected = target
        .and_then(|t| t.expected.get(&name).cloned())
        .unwrap_or(saved);
    let current = sidecar::get_container(state, &name).await?;
    require_deploy_target(&expected, current.as_ref())?;
    require_deploy_target(&expected, Some(member))?;
    require_settled_deploy(state, member).await?;
    Ok(expected)
}

/// Validate all members to be moved, raising `StartTargetsChanged` if a multi-copy group
/// needs owner approval (`_check_move_targets`).
pub async fn check_move_targets(
    state: &WorkerState,
    members: &[Value],
    target: Option<&StartApproval>,
    chosen: Option<&str>,
) -> Result<(), ProxyError> {
    let mut filtered: Vec<Value> = members
        .iter()
        .filter(|m| !watchdog::is_committed_leftover_sync(state, m))
        .cloned()
        .collect();
    if target.is_none() {
        let stopped = markers::held(&state.proxied, &state.data_dir)?;
        filtered.retain(|m| {
            let n = name_of(m);
            !stopped.contains(&n) || chosen == Some(n.as_str())
        });
    }
    for member in &filtered {
        match move_expected(state, member, target).await {
            Ok(_) => {}
            Err(ProxyError::DeployTargetChanged { actual, message }) => {
                let Some(approval) = target else {
                    return Err(ProxyError::DeployTargetChanged { actual, message });
                };
                if filtered.is_empty() {
                    return Err(ProxyError::DeployTargetChanged { actual, message });
                }
                let mut affected: BTreeMap<String, Value> = filtered
                    .iter()
                    .map(|m| (name_of(m).to_owned(), m.clone()))
                    .collect();
                if !affected.contains_key(&approval.selected) {
                    let Some(sel) = sidecar::get_container(state, &approval.selected).await? else {
                        return Err(ProxyError::DeployTargetChanged { actual, message });
                    };
                    affected.insert(approval.selected.clone(), sel);
                }
                if affected.len() == 1 {
                    return Err(ProxyError::DeployTargetChanged { actual, message });
                }
                let mut targets = BTreeMap::new();
                for (mname, m) in affected {
                    require_settled_move(state, &mname).await?;
                    let current = sidecar::get_container(state, &mname).await?;
                    require_deploy_target(id_of(&m), current.as_ref())?;
                    require_settled_deploy(state, &m).await?;
                    let svc = label(&m, LABEL_SERVICE).unwrap_or("").to_owned();
                    targets.insert(svc, id_of(&m).to_owned());
                }
                return Err(ProxyError::StartTargetsChanged { targets });
            }
            Err(other) => return Err(other),
        }
    }
    Ok(())
}

/// Return names of any copies in `tunnel` or `other` that are currently mid-move (`_moving`).
pub async fn moving_copies(
    state: &WorkerState,
    tunnel: &Value,
    other: Option<&Value>,
) -> Result<BTreeSet<String>, ProxyError> {
    let mut half = BTreeSet::new();
    let move_records = markers::read_names(&markers::marker_path(&state.data_dir, MOVE_MARKER))
        .unwrap_or_default();
    let recorded_names: BTreeSet<String> = move_records
        .iter()
        .filter_map(|r| r.split('@').next().map(str::to_owned))
        .collect();
    for t_c in [Some(tunnel), other].into_iter().flatten() {
        for m in sidecar::members(state, t_c).await? {
            let n = name_of(&m);
            let s1 = n.strip_suffix(super::STAGED_SUFFIX).unwrap_or(&n);
            let canonical = s1.strip_suffix(super::MOVING_SUFFIX).unwrap_or(s1);
            if canonical != n || recorded_names.contains(canonical) {
                half.insert(canonical.to_owned());
            }
        }
    }
    Ok(half)
}

/// Refuse when any copy in `tunnel` (or `other`) is still half-moved (`_require_no_moves`).
pub async fn require_no_moves(
    state: &WorkerState,
    tunnel: &Value,
    other: Option<&Value>,
) -> Result<(), ProxyError> {
    let half = moving_copies(state, tunnel, other).await?;
    if !half.is_empty() {
        let joined: String = half.iter().cloned().collect::<Vec<_>>().join(", ");
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_still_being_moved",
                json!({"half": joined, "n": half.len()}),
            ),
        });
    }
    Ok(())
}

/// Refuse to move `member` into a tunnel when it holds forbidden caps, host devices, or GPU (`_refuse_unmovable`).
pub fn refuse_unmovable(
    state: &WorkerState,
    member: &Value,
    isolated: bool,
) -> Result<(), ProxyError> {
    let hc = member.get("HostConfig").and_then(Value::as_object);
    let name = name_of(member);
    let devices = hc
        .and_then(|h| h.get("Devices"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut held_kind = "";
    let mut caps_str = String::new();

    if !devices.is_empty()
        && !(isolated
            && devices.iter().all(|d| {
                d.get("PathOnHost")
                    .and_then(Value::as_str)
                    .is_some_and(|p| PROXIED_ISOLATED_DEVICES.contains(&p))
            }))
    {
        held_kind = "devices";
    } else if hc
        .and_then(|h| h.get("DeviceRequests"))
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty())
    {
        held_kind = "requests";
    } else if label(member, LABEL_SERVICE)
        .is_some_and(|slug| crate::gpu::grant(state, slug).is_some())
    {
        held_kind = "gpu";
    } else if let Some(cap_add) = hc.and_then(|h| h.get("CapAdd")).and_then(Value::as_array) {
        let mut risky: BTreeSet<String> = BTreeSet::new();
        for c in cap_add {
            if let Some(s) = c.as_str() {
                let norm = s.to_ascii_uppercase();
                let bare = norm.strip_prefix("CAP_").unwrap_or(&norm);
                let forbidden = PROXIED_FORBIDDEN_CAPS.contains(&bare)
                    && !(isolated && PROXIED_ISOLATED_CAPS.contains(&bare));
                if forbidden {
                    risky.insert(bare.to_owned());
                }
            }
        }
        if !risky.is_empty() {
            held_kind = "caps";
            caps_str = risky.into_iter().collect::<Vec<_>>().join(", ");
        }
    }

    if !held_kind.is_empty() {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.holds_which_proxied_copy_never",
            json!({"name": name, "held": held_kind, "caps": caps_str}),
        )));
    }
    Ok(())
}

/// What the heartbeat does to an earner: `"restart"`, `"start"`, `"stop"`, or `None` (`earner_action`).
pub fn earner_action(earner: &Value, sidecar: &Value, ready: bool) -> Option<&'static str> {
    if status_of(sidecar) != "running" {
        return None;
    }
    let st = status_of(earner);
    let earner_started = started_at(earner);
    let sidecar_started = started_at(sidecar);
    if !ready {
        let in_this_run = st == "running"
            && !earner_started.is_empty()
            && !sidecar_started.is_empty()
            && earner_started >= sidecar_started;
        return if in_this_run { Some("stop") } else { None };
    }
    if st == "running" {
        if earner_started.is_empty()
            || sidecar_started.is_empty()
            || sidecar_started > earner_started
        {
            return Some("restart");
        }
        return None;
    }
    if matches!(st, "exited" | "created") {
        return Some("start");
    }
    None
}

/// Whether `container` ever started (Docker sets `0001-01-01T00:00:00Z` before first start).
pub fn ever_started(container: &Value) -> bool {
    let s = started_at(container);
    !s.is_empty() && !s.starts_with("0001-")
}

/// Stop `container` quietly and return whether Docker confirmed it is down.
pub async fn stop_quietly(state: &WorkerState, container: &Value) -> bool {
    let cid = id_of(container);
    match state.docker.inspect_container(cid).await {
        Ok(inspected) => {
            if LIVE_STATES.contains(&status_of(&inspected)) {
                let slug = label(&inspected, LABEL_SERVICE).unwrap_or("").to_owned();
                let timeout = stop_timeout(state, &slug);
                if let Err(err) = state.docker.stop_container(cid, Some(timeout)).await {
                    if matches!(err, DockerError::NotFound(_)) {
                        return true;
                    }
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not stop {}: {}",
                        name_of(&inspected),
                        redact::redact(&err.to_string(), &[])
                    );
                }
                match state.docker.inspect_container(cid).await {
                    Ok(after) => matches!(status_of(&after), "created" | "exited" | "dead"),
                    Err(DockerError::NotFound(_)) => true,
                    Err(_) => false,
                }
            } else {
                matches!(status_of(&inspected), "created" | "exited" | "dead")
            }
        }
        Err(DockerError::NotFound(_)) => true,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not stop {}: {}",
                name_of(container),
                redact::redact(&err.to_string(), &[])
            );
            false
        }
    }
}

/// Whether `clone` ran behind a tunnel that tripped (or may have). `Some(false)` if never started.
pub async fn clone_ran_behind_a_trip(
    state: &WorkerState,
    tunnel: &Value,
    clone: &Value,
) -> Option<bool> {
    if let Ok(reloaded) = state.docker.inspect_container(id_of(clone)).await
        && !ever_started(&reloaded)
    {
        return Some(false);
    }
    if !stop_quietly(state, clone).await {
        return None;
    }
    watchdog::trip_seen(state, Some(tunnel), false, false, None).await
}

/// Whether `original` is still present and not removing/dead (`_restorable`).
pub async fn restorable(state: &WorkerState, original: &Value) -> bool {
    match state.docker.inspect_container(id_of(original)).await {
        Ok(c) => !matches!(status_of(&c), "removing" | "dead"),
        Err(_) => false,
    }
}

/// Link the old earner a committed redeploy left aside to `new_id` (`_carry_redeploy`).
pub async fn carry_redeploy(
    state: &WorkerState,
    name: &str,
    old_id: &str,
    new_id: &str,
) -> Result<Option<String>, ProxyError> {
    let aside_name = format!("{name}{REPLACED_SUFFIX}");
    let Some(leftover) = sidecar::get_container(state, &aside_name).await? else {
        return Ok(None);
    };
    if !is_aside_of(&leftover, name) {
        return Ok(None);
    }
    let old_key = markers::created_key(name, id_of(&leftover), old_id);
    let is_committed = markers::read_names(&markers::marker_path(&state.data_dir, CREATED_MARKER))
        .map(|set| set.contains(&old_key))
        .unwrap_or(false);
    if !is_committed {
        return Ok(None);
    }
    let new_key = markers::created_key(name, id_of(&leftover), new_id);
    markers::set_id(
        &state.proxied,
        &state.data_dir,
        CREATED_MARKER,
        &new_key,
        true,
        true,
    )?;
    Ok(Some(id_of(&leftover).to_owned()))
}

/// Drop the original's redeploy link once the original is gone (`_forget_carried`).
pub async fn forget_carried(state: &WorkerState, name: &str, aside_id: &str, old_id: &str) {
    match sidecar::get_container(state, old_id).await {
        Ok(None) => {
            markers::forget_created(&state.proxied, &state.data_dir, name, aside_id, old_id);
        }
        Ok(Some(_)) => {}
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not drop the old redeploy record of {name}: {}",
                redact::redact(&err.to_string(), &[])
            );
        }
    }
}

/// Give a member whose move failed its name back, running if it ran, in a ready run of its own tunnel.
pub async fn put_back(state: &WorkerState, member: &Value, name: &str, was_running: bool) {
    let mid = id_of(member);
    let Ok(reloaded) = state.docker.inspect_container(mid).await else {
        return;
    };
    if name_of(&reloaded) != name {
        let _ = state.docker.rename_container(mid, name).await;
    }
    if was_running && !LIVE_STATES.contains(&status_of(&reloaded)) {
        let tid = tunnel_id_of(&reloaded);
        if !tid.is_empty()
            && let Ok(Some(home)) = sidecar::get_container(state, tid).await
            && is_tunnel(Some(&home), None)
        {
            let slug = label(&reloaded, LABEL_SERVICE).unwrap_or("").to_owned();
            let _ = sidecar::start_in_ready_run(state, &reloaded, &home, &slug, false).await;
        }
    }
}

/// Remove the clone of a failed move, then give `member` its name back (`_undo_clone`).
pub async fn undo_clone(
    state: &WorkerState,
    clone: &Value,
    member: &Value,
    name: &str,
    was_running: bool,
) {
    let _ = sidecar::remove_quietly(state, clone, 2, false, true).await;
    put_back(state, member, name, was_running).await;
}

/// Close the record of a move that was undone and save the original as the copy again (`_settle_undone_move`).
pub async fn settle_undone_move(
    state: &WorkerState,
    name: &str,
    old_id: &str,
    clone_id: &str,
) -> Result<bool, ProxyError> {
    let holder = sidecar::get_container(state, name).await?;
    let holder_ok = holder.as_ref().is_some_and(|h| id_of(h) == old_id);
    if !holder_ok
        || old_id == clone_id
        || sidecar::get_container(state, clone_id).await?.is_some()
        || sidecar::get_container(state, &format!("{name}{}", super::MOVING_SUFFIX))
            .await?
            .is_some()
        || sidecar::get_container(state, &format!("{name}{}", super::STAGED_SUFFIX))
            .await?
            .is_some()
    {
        return Ok(false);
    }
    if !markers::saved_container(&state.proxied, &state.data_dir, name, old_id) {
        return Ok(false);
    }
    let cleared =
        markers::clear_move_records(&state.proxied, &state.data_dir, name, old_id, clone_id)?;
    Ok(cleared)
}

/// Undo a move whose clone ran behind a tunnel that tripped (or may have) (`_undo_after_a_trip`).
pub async fn undo_after_a_trip(
    state: &WorkerState,
    clone: &Value,
    member: &Value,
    name: &str,
    ids: (&str, &str, &str),
) -> ProxyError {
    let error = ProxyError::TunnelTripped {
        message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
    };
    if let Err(err) = watchdog::hold_for_trip(state, name) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not record the watchdog hold of {name}; recovery settles its move: {}",
            err.message()
        );
        let recorded = markers::record_pair(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            ids.0,
            ids.1,
            ids.2,
            "tripped",
            false,
        )
        .is_ok();
        if !stop_quietly(state, clone).await && recorded && restorable(state, member).await {
            let _ = sidecar::remove_quietly(state, clone, 2, false, false).await;
        }
        return error;
    }
    undo_clone(state, clone, member, name, false).await;
    if let Err(err) = settle_undone_move(state, name, ids.1, ids.2).await {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not close the record of the undone move of {name}: {}",
            redact::redact(&err.message(), &[])
        );
    }
    error
}

/// Check if `tunnel_id` tripped during a move (`_check_move_tunnel_trip`).
pub async fn check_move_tunnel_trip(
    state: &WorkerState,
    tunnel_id: &str,
    name: &str,
    check_running: bool,
) -> Result<(), ProxyError> {
    if tunnel_id.is_empty() {
        return Ok(());
    }
    let tunnel = sidecar::get_container(state, tunnel_id).await?;
    let mut trip = watchdog::tripped(state, tunnel.as_ref()).await?;
    if !trip && gate::is_isolated(tunnel.as_ref()) {
        let re = sidecar::get_container(state, tunnel_id).await?;
        trip = watchdog::exited_tripped(re.as_ref());
    }
    if !trip && check_running && is_tunnel(tunnel.as_ref(), None) {
        let t_c = tunnel.as_ref().unwrap();
        let g_c = if gate::is_isolated(Some(t_c)) {
            gate::gate_of(state, t_c).await?
        } else {
            None
        };
        trip = watchdog::exited_tripped(g_c.as_ref())
            || watchdog::trip_file(state, Some(t_c)).await != Some(false)
            || watchdog::trip_file(state, g_c.as_ref()).await != Some(false);
    }
    if trip {
        return Err(ProxyError::TunnelTripped {
            message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
        });
    }
    Ok(())
}

/// Check that `replacement` runs in a ready tunnel and record a move as `started-and-ready` (`_successor_ready`).
/// Returns whether `original` (when replacing a tunnel) still holds members.
#[allow(clippy::too_many_arguments)]
pub async fn successor_ready(
    state: &WorkerState,
    original: &Value,
    replacement: &Value,
    replacing_tunnel: bool,
    move_ids: Option<(&str, &str, &str)>,
    recovery_source_id: &str,
    committed: bool,
) -> Result<bool, ProxyError> {
    let tunnel = if replacing_tunnel {
        Some(replacement.clone())
    } else {
        let rep = state.docker.inspect_container(id_of(replacement)).await?;
        let tid = tunnel_id_of(&rep);
        if !tid.is_empty() {
            sidecar::get_container(state, tid).await?
        } else {
            None
        }
    };
    let run = match tunnel.as_ref() {
        Some(t_c) if is_tunnel(Some(t_c), None) && !tunnel_mgr::replaced_before_use(t_c) => {
            sidecar::ready_run(state, id_of(t_c), true).await
        }
        _ => None,
    };
    let Some(run_started) = run else {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_tunnel_not_ready",
            json!({"name": name_of(replacement)}),
        )));
    };
    let t_c = tunnel.as_ref().unwrap();
    if !gate::gate_serves(state, t_c, false).await {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_tunnel_not_ready",
            json!({"name": name_of(replacement)}),
        )));
    }
    if !replacing_tunnel {
        let rep = state.docker.inspect_container(id_of(replacement)).await?;
        if status_of(&rep) != "running" || earner_action(&rep, t_c, true).is_some() {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_started_tunnel_not_ready",
                json!({"name": name_of(replacement)}),
            )));
        }
    }
    let remaining = if replacing_tunnel {
        !sidecar::members(state, original).await?.is_empty()
    } else {
        false
    };
    if let Some((mname, old_id, clone_id)) = move_ids {
        if !committed {
            markers::record_pair(
                &state.proxied,
                &state.data_dir,
                MOVE_MARKER,
                mname,
                old_id,
                clone_id,
                "started-and-ready",
                false,
            )?;
        }
        markers::record_container(&state.proxied, &state.data_dir, mname, Some(clone_id));
        check_move_tunnel_trip(state, recovery_source_id, mname, false).await?;
    }
    if !sidecar::same_run(state, id_of(t_c), &run_started).await
        || !gate::gate_serves(state, t_c, false).await
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_tunnel_not_ready",
            json!({"name": name_of(replacement)}),
        )));
    }
    if !replacing_tunnel {
        let rep = state.docker.inspect_container(id_of(replacement)).await?;
        if status_of(&rep) != "running"
            || earner_action(&rep, t_c, true).is_some()
            || !gate::gate_serves(state, t_c, false).await
        {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_started_tunnel_not_ready",
                json!({"name": name_of(replacement)}),
            )));
        }
    }
    Ok(remaining)
}

/// Discard a replaced container only while its successor runs in a ready tunnel (`_remove_original`).
#[allow(clippy::too_many_arguments)]
pub async fn remove_original(
    state: &WorkerState,
    original: &Value,
    replacement: &Value,
    move_ids: Option<(&str, &str, &str)>,
    recovery_source_id: &str,
    clear_hold_name: Option<&str>,
    committed: bool,
) -> Result<bool, FinishMoveError> {
    remove_original_with_cap(
        state,
        original,
        replacement,
        move_ids,
        recovery_source_id,
        clear_hold_name,
        committed,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn remove_original_with_cap(
    state: &WorkerState,
    original: &Value,
    replacement: &Value,
    move_ids: Option<(&str, &str, &str)>,
    recovery_source_id: &str,
    clear_hold_name: Option<&str>,
    committed: bool,
    cap_tunnel_id: Option<&str>,
) -> Result<bool, FinishMoveError> {
    let replacing_tunnel = is_tunnel(Some(original), None);
    let remaining = match successor_ready(
        state,
        original,
        replacement,
        replacing_tunnel,
        move_ids,
        recovery_source_id,
        committed,
    )
    .await
    {
        Ok(rem) => rem,
        Err(ProxyError::Docker(err)) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not check {} before removing {}: {}",
                name_of(replacement),
                name_of(original),
                redact::redact(&err.to_string(), &[])
            );
            return Err(FinishMoveError::Proxy(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_started_tunnel_not_ready",
                json!({"name": name_of(replacement)}),
            ))));
        }
        Err(other) => return Err(FinishMoveError::Proxy(other)),
    };
    if remaining {
        super::ops::stop_if_unwanted(state, original).await;
        return Ok(false);
    }
    let Some((mname, old_id, clone_id)) = move_ids else {
        let stop_timeout = if replacing_tunnel {
            SIDECAR_STOP_SECONDS
        } else {
            2
        };
        let _ = state
            .docker
            .stop_container(id_of(original), Some(stop_timeout))
            .await;
        match successor_ready(
            state,
            original,
            replacement,
            replacing_tunnel,
            None,
            "",
            false,
        )
        .await
        {
            Ok(true) => return Ok(false),
            Ok(false) => {}
            Err(ProxyError::Docker(_)) => {
                return Err(FinishMoveError::Proxy(ProxyError::tunnel(t(
                    "err.proxy_tunnel.not_started_tunnel_not_ready",
                    json!({"name": name_of(replacement)}),
                ))));
            }
            Err(other) => return Err(FinishMoveError::Proxy(other)),
        }
        let _ =
            sidecar::remove_quietly(state, original, stop_timeout, replacing_tunnel, false).await;
        return Ok(true);
    };

    let pending_check = format!("{mname}{WATCHDOG_CLEAR_SUFFIX}");
    let commit_res: Result<(), ProxyError> = (|| {
        if !recovery_source_id.is_empty() {
            markers::set_id(
                &state.proxied,
                &state.data_dir,
                HELD_MARKER,
                &pending_check,
                true,
                true,
            )?;
        }
        if committed {
            markers::flush_move_commit(&state.proxied, &state.data_dir).map_err(|err| {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not flush the move of {mname}: {err}"
                );
                ProxyError::tunnel(t(
                    "err.proxy_tunnel.could_not_record_created_container",
                    json!({"name": mname}),
                ))
            })?;
        } else {
            markers::record_pair(
                &state.proxied,
                &state.data_dir,
                MOVE_MARKER,
                mname,
                old_id,
                clone_id,
                "committed",
                false,
            )?;
        }
        Ok(())
    })();
    if let Err(err) = commit_res {
        if !recovery_source_id.is_empty()
            && !committed
            && let Ok((_, _, _, phase)) = markers::move_record(&state.data_dir, mname)
            && phase == "started-and-ready"
        {
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                HELD_MARKER,
                &pending_check,
                false,
                false,
            );
        }
        return Err(FinishMoveError::CommitPending(err));
    }

    let pre_delete: Result<(), ProxyError> = async {
        match successor_ready(state, original, replacement, false, None, "", false).await {
            Ok(_) => {}
            Err(ProxyError::Docker(_)) => {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.not_started_tunnel_not_ready",
                    json!({"name": name_of(replacement)}),
                )));
            }
            Err(other) => return Err(other),
        }
        if let Some(hold_name) = clear_hold_name
            && recovery_source_id.is_empty()
        {
            if let Some(tid) = cap_tunnel_id {
                check_move_tunnel_trip(state, tid, hold_name, true)
                    .await
                    .map_err(|err| match err {
                        ProxyError::TunnelTripped { message } => {
                            ProxyError::TunnelTripped { message }
                        }
                        _ => ProxyError::TunnelTripped {
                            message: format!("{hold_name}: {}", t("fleet.copy.tripped", json!({}))),
                        },
                    })?;
            }
            markers::clear_held_for_start(&state.proxied, &state.data_dir, hold_name, true)?;
        }
        Ok(())
    }
    .await;

    if let Err(err) = pre_delete {
        if !committed {
            if markers::record_pair(
                &state.proxied,
                &state.data_dir,
                MOVE_MARKER,
                mname,
                old_id,
                clone_id,
                "started-and-ready",
                false,
            )
            .is_err()
            {
                return Err(FinishMoveError::CommitPending(err));
            }
            if !recovery_source_id.is_empty() {
                let dest_tid = tunnel_id_of(replacement);
                if let Err(trip_err) = check_move_tunnel_trip(state, dest_tid, mname, true).await {
                    return Err(FinishMoveError::Proxy(match trip_err {
                        ProxyError::TunnelTripped { message } => {
                            ProxyError::TunnelTripped { message }
                        }
                        _ => ProxyError::TunnelTripped {
                            message: format!("{mname}: {}", t("fleet.copy.tripped", json!({}))),
                        },
                    }));
                }
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    HELD_MARKER,
                    &pending_check,
                    false,
                    false,
                );
            }
        }
        return Err(FinishMoveError::Proxy(err));
    }

    let mut deletion_error: Option<DockerError> = None;
    if let Err(err) = state.docker.remove_container(id_of(original), true).await
        && !matches!(err, DockerError::NotFound(_))
    {
        let original_left = match sidecar::get_container(state, old_id).await {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(_) => true,
        };
        if original_left {
            deletion_error = Some(err);
        } else {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Docker removed {} without a successful reply: {}",
                name_of(original),
                redact::redact(&err.to_string(), &[])
            );
        }
    }

    if !recovery_source_id.is_empty() {
        let source_tripped =
            match check_move_tunnel_trip(state, recovery_source_id, mname, true).await {
                Ok(()) => false,
                Err(ProxyError::TunnelTripped { .. }) => true,
                Err(err) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not read the old tunnel after moving {mname}: {}",
                        redact::redact(&err.message(), &[])
                    );
                    true
                }
            };
        if source_tripped {
            if let Err(err) =
                watchdog::hold_move_for_trip(state, mname, original, Some(replacement), true).await
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not hold {mname} after its source tripped: {}",
                    redact::redact(&err.message(), &[])
                );
            }
            return Err(FinishMoveError::CommittedTrip(ProxyError::TunnelTripped {
                message: format!("{mname}: {}", t("fleet.copy.tripped", json!({}))),
            }));
        }
        let clear_res: Result<(), ProxyError> = if let Some(hold_name) = clear_hold_name {
            markers::clear_held_for_start(&state.proxied, &state.data_dir, hold_name, true)
                .map(|_| ())
        } else {
            markers::set_id(
                &state.proxied,
                &state.data_dir,
                HELD_MARKER,
                &pending_check,
                false,
                true,
            )
            .map(|_| ())
        };
        if let Err(err) = clear_res {
            return Err(FinishMoveError::CommitPending(err));
        }
    }

    if let Some(del_err) = deletion_error {
        return Err(FinishMoveError::Proxy(ProxyError::Docker(del_err)));
    }

    if let Err(err) = markers::record_pair(
        &state.proxied,
        &state.data_dir,
        MOVE_MARKER,
        mname,
        old_id,
        clone_id,
        "original-removed",
        false,
    ) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not record the removal of {}: {}",
            name_of(original),
            redact::redact(&err.message(), &[])
        );
    }
    Ok(true)
}

/// Commit the checked start and close the move record if the original went (`_finish_copy_move`).
#[allow(clippy::too_many_arguments)]
pub async fn finish_copy_move(
    state: &WorkerState,
    original: &Value,
    clone: &Value,
    ids: (&str, &str, &str),
    recovery_source_id: &str,
    clear_hold_name: Option<&str>,
    committed: bool,
    cap_tunnel_id: Option<&str>,
) -> Result<bool, FinishMoveError> {
    match remove_original_with_cap(
        state,
        original,
        clone,
        Some(ids),
        recovery_source_id,
        clear_hold_name,
        committed,
        cap_tunnel_id,
    )
    .await
    {
        Ok(_) => {}
        Err(FinishMoveError::Proxy(ProxyError::Docker(err))) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not remove {} after it moved: {}",
                name_of(original),
                redact::redact(&err.to_string(), &[])
            );
            return Ok(false);
        }
        Err(other) => return Err(other),
    }
    let (mname, old_id, clone_id) = ids;
    if markers::recorded_containers(&state.data_dir)
        .get(mname)
        .map(String::as_str)
        == Some(clone_id)
    {
        let key = format!(
            "{}@original-removed",
            markers::created_key(mname, old_id, clone_id)
        );
        if let Err(err) = markers::set_id(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            &key,
            false,
            false,
        ) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not close the move record of {mname}: {err}"
            );
        }
    }
    Ok(true)
}

/// Build the Docker create body to clone `member` into `tunnel`'s namespace.
fn build_clone_create_body(member: &Value, tunnel_id: &str, isolated: bool) -> Value {
    let cfg = member.get("Config").and_then(Value::as_object);
    let hc = member.get("HostConfig").and_then(Value::as_object);
    let mut env: Vec<String> = cfg
        .and_then(|c| c.get("Env"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|entry| !entry.to_ascii_uppercase().starts_with("NVIDIA_"))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    env.push("NVIDIA_VISIBLE_DEVICES=void".to_owned());
    env.push("NVIDIA_DRIVER_CAPABILITIES=".to_owned());

    let mut binds: Vec<String> = Vec::new();
    if let Some(mounts) = member.get("Mounts").and_then(Value::as_array) {
        for m in mounts {
            let dest = m.get("Destination").and_then(Value::as_str).unwrap_or("");
            if dest.is_empty() {
                continue;
            }
            let mtype = m.get("Type").and_then(Value::as_str).unwrap_or("");
            let rw = if m.get("RW").and_then(Value::as_bool).unwrap_or(true) {
                "rw"
            } else {
                "ro"
            };
            if mtype == "volume" {
                if let Some(vname) = m
                    .get("Name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    binds.push(format!("{vname}:{dest}:{rw}"));
                }
            } else if mtype == "bind"
                && let Some(src) = m
                    .get("Source")
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with('/'))
            {
                binds.push(format!("{src}:{dest}:{rw}"));
            }
        }
    }

    let mut host_config = Map::new();
    host_config.insert(
        "NetworkMode".into(),
        json!(format!("container:{tunnel_id}")),
    );
    host_config.insert("CapDrop".into(), json!(["ALL"]));
    if let Some(cap_add) = hc.and_then(|h| h.get("CapAdd")).filter(|v| !v.is_null()) {
        host_config.insert("CapAdd".into(), cap_add.clone());
    }
    host_config.insert("SecurityOpt".into(), json!(["no-new-privileges:true"]));
    host_config.insert("Privileged".into(), json!(false));
    host_config.insert("RestartPolicy".into(), json!({"Name": "no"}));
    if !binds.is_empty() {
        host_config.insert("Binds".into(), json!(binds));
    }
    if isolated
        && let Some(devs) = hc.and_then(|h| h.get("Devices")).and_then(Value::as_array)
        && !devs.is_empty()
    {
        host_config.insert("Devices".into(), Value::Array(devs.clone()));
    }
    for key in [
        "Runtime",
        "Init",
        "PidsLimit",
        "Memory",
        "MemoryReservation",
        "OomScoreAdj",
        "CpuShares",
        "LogConfig",
    ] {
        if let Some(val) = hc.and_then(|h| h.get(key))
            && !val.is_null()
            && val != &json!(0)
            && val != &json!("")
        {
            host_config.insert(key.into(), val.clone());
        }
    }

    let mut body = Map::new();
    let img = cfg
        .and_then(|c| c.get("Image"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| image_of(member).to_owned());
    body.insert("Image".into(), json!(img));
    body.insert("Env".into(), json!(env));
    let labels = cfg
        .and_then(|c| c.get("Labels"))
        .cloned()
        .unwrap_or_else(|| json!(labels(member)));
    body.insert("Labels".into(), labels);
    for key in [
        "Entrypoint",
        "Cmd",
        "User",
        "WorkingDir",
        "StopSignal",
        "StopTimeout",
    ] {
        if let Some(val) = cfg.and_then(|c| c.get(key))
            && !val.is_null()
            && val != &json!("")
        {
            body.insert(key.into(), val.clone());
        }
    }
    body.insert("HostConfig".into(), Value::Object(host_config));
    Value::Object(body)
}

/// Recreate `member` inside `tunnel`'s namespace from what Docker recorded (`_clone_into`).
#[allow(clippy::too_many_arguments)]
pub async fn clone_into(
    state: &WorkerState,
    member: &Value,
    tunnel: &Value,
    target: Option<&StartApproval>,
    cap_start: bool,
    source: Option<&Value>,
    chosen: Option<&str>,
    live_gate_id: Option<&str>,
) -> Result<Option<Value>, ProxyError> {
    let member = state.docker.inspect_container(id_of(member)).await?;
    let name = name_of(&member).to_owned();
    let old_id = id_of(&member).to_owned();
    let expected = move_expected(state, &member, target).await?;
    let service = label(&member, LABEL_SERVICE).unwrap_or("").to_owned();
    let was_running = LIVE_STATES.contains(&status_of(&member));
    let holding = markers::held(&state.proxied, &state.data_dir)
        .map(|s| s.contains(&name))
        .unwrap_or(true);
    let watchdog_held = holding && watchdog::held_by_watchdog(state, &name);
    let isolated = gate::is_isolated(Some(tunnel));
    refuse_unmovable(state, &member, isolated)?;

    let staged = format!("{name}{}", super::STAGED_SUFFIX);
    let aside = format!("{name}{}", super::MOVING_SUFFIX);
    let create_body = build_clone_create_body(&member, id_of(tunnel), isolated);

    tunnel_mgr::refuse_during_downgrade(state, &name).await?;
    let clone_id = state.docker.create_container(&staged, &create_body).await?;

    let clone = match async {
        markers::record_pair(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            &name,
            &old_id,
            &clone_id,
            "created",
            true,
        )?;
        let clone_c = state.docker.inspect_container(&clone_id).await?;
        let cur = sidecar::get_container(state, &name).await?;
        require_deploy_target(&expected, cur.as_ref())?;
        Ok::<Value, ProxyError>(clone_c)
    }
    .await
    {
        Ok(c) => c,
        Err(err) => {
            let _ = state.docker.remove_container(&clone_id, true).await;
            return Err(err);
        }
    };

    if let Err(err) = async {
        let _ = state
            .docker
            .stop_container(&old_id, Some(stop_timeout(state, &service)))
            .await;
        let reloaded = state.docker.inspect_container(&old_id).await?;
        if !matches!(status_of(&reloaded), "created" | "exited" | "dead") {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.did_not_stop_not_moved",
                json!({"name": name}),
            )));
        }
        state.docker.rename_container(&old_id, &aside).await?;
        Ok::<(), ProxyError>(())
    }
    .await
    {
        undo_clone(state, &clone, &member, &name, was_running).await;
        return Err(err);
    }

    let mut carried: Option<String> = None;
    let mut held_during_move = false;
    let mut source_trip = false;
    let start_res: Result<(), ProxyError> = async {
        state.docker.rename_container(&clone_id, &name).await?;
        markers::record_pair(
            &state.proxied,
            &state.data_dir,
            MOVE_MARKER,
            &name,
            &old_id,
            &clone_id,
            "renamed",
            false,
        )?;
        if let Some(src) = source
            && (chosen != Some(name.as_str()) || cap_start)
        {
            held_during_move = true;
            source_trip = watchdog::trip_seen(state, Some(src), true, false, live_gate_id).await
                != Some(false);
            if source_trip {
                if cap_start {
                    return Err(ProxyError::TunnelTripped {
                        message: format!("{name}: {}", t("fleet.copy.tripped", json!({}))),
                    });
                }
                watchdog::hold_for_trip(state, &name)?;
            }
            held_during_move = source_trip
                || (!cap_start
                    && markers::held(&state.proxied, &state.data_dir)
                        .map(|s| s.contains(&name))
                        .unwrap_or(true));
        }
        if !held_during_move {
            let clone_renamed = state.docker.inspect_container(&clone_id).await?;
            sidecar::started_or_raise(state, &clone_renamed, tunnel, &service, false).await?;
            carried = carry_redeploy(state, &name, &old_id, &clone_id).await?;
        }
        Ok(())
    }
    .await;

    if let Err(err) = start_res {
        if let Some(ref aside_id) = carried {
            let key = markers::created_key(&name, aside_id, &clone_id);
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                CREATED_MARKER,
                &key,
                false,
                false,
            );
        }
        if source_trip || clone_ran_behind_a_trip(state, tunnel, &clone).await != Some(false) {
            return Err(undo_after_a_trip(
                state,
                &clone,
                &member,
                &name,
                (&name, &old_id, &clone_id),
            )
            .await);
        }
        undo_clone(
            state,
            &clone,
            &member,
            &name,
            was_running && !held_during_move,
        )
        .await;
        if let Err(settle) = settle_undone_move(state, &name, &old_id, &clone_id).await {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not close the record of the undone move of {name}: {}",
                redact::redact(&settle.message(), &[])
            );
        }
        return Err(err);
    }

    if held_during_move {
        undo_clone(state, &clone, &member, &name, false).await;
        if let Err(err) = settle_undone_move(state, &name, &old_id, &clone_id).await {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not close the record of the undone move of {name}: {}",
                redact::redact(&err.message(), &[])
            );
        }
        return Ok(None);
    }

    let check_source = cap_start || target.is_some_and(|t| t.selected == name && t.unless_tripped);
    let recovery_source_id = if check_source {
        tunnel_id_of(&member).to_owned()
    } else {
        String::new()
    };
    let clear_hold_name = if holding { Some(name.as_str()) } else { None };

    let clone_live = state
        .docker
        .inspect_container(&clone_id)
        .await
        .unwrap_or(clone);

    match finish_copy_move(
        state,
        &member,
        &clone_live,
        (&name, &old_id, &clone_id),
        &recovery_source_id,
        clear_hold_name,
        false,
        None,
    )
    .await
    {
        Ok(finished) => {
            if finished && let Some(aside_id) = carried {
                forget_carried(state, &name, &aside_id, &old_id).await;
            }
            Ok(Some(clone_live))
        }
        Err(FinishMoveError::CommittedTrip(err)) => Err(err),
        Err(FinishMoveError::CommitPending(err)) => {
            if holding {
                watchdog::restore_start_hold(state, &name, watchdog_held);
                let _ = state
                    .docker
                    .stop_container(&clone_id, Some(stop_timeout(state, &service)))
                    .await;
            }
            Err(err)
        }
        Err(FinishMoveError::Proxy(err)) => {
            let source_tripped = matches!(err, ProxyError::TunnelTripped { .. });
            if source_tripped {
                let _ =
                    watchdog::hold_move_for_trip(state, &name, &member, Some(&clone_live), true)
                        .await;
            } else if holding {
                watchdog::restore_start_hold(state, &name, watchdog_held);
            }
            if let Some(aside_id) = carried {
                let key = markers::created_key(&name, &aside_id, &clone_id);
                let _ = markers::set_id(
                    &state.proxied,
                    &state.data_dir,
                    CREATED_MARKER,
                    &key,
                    false,
                    false,
                );
            }
            if clone_ran_behind_a_trip(state, tunnel, &clone_live).await != Some(false) {
                return Err(undo_after_a_trip(
                    state,
                    &clone_live,
                    &member,
                    &name,
                    (&name, &old_id, &clone_id),
                )
                .await);
            }
            undo_clone(
                state,
                &clone_live,
                &member,
                &name,
                was_running && !source_tripped,
            )
            .await;
            if let Err(settle) = settle_undone_move(state, &name, &old_id, &clone_id).await {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not close the record of the undone move of {name}: {}",
                    redact::redact(&settle.message(), &[])
                );
            }
            Err(err)
        }
    }
}

/// Move copies that should run from `old` to `new` (`_move_members`).
#[allow(clippy::too_many_arguments)]
pub async fn move_members(
    state: &WorkerState,
    old: &Value,
    new_tunnel: &Value,
    target: Option<&StartApproval>,
    chosen: Option<&str>,
    moved: &mut Vec<String>,
    tried: &mut Vec<String>,
    cap_copy: Option<&str>,
    live_gate_id: Option<&str>,
) -> Result<(), ProxyError> {
    let stopped = markers::held(&state.proxied, &state.data_dir)?;
    let members: Vec<Value> = sidecar::members(state, old)
        .await?
        .into_iter()
        .filter(|m| {
            let n = name_of(m);
            (!stopped.contains(&n) || chosen == Some(n.as_str()))
                && !watchdog::is_committed_leftover_sync(state, m)
        })
        .collect();
    check_move_targets(state, &members, target, chosen).await?;
    for member in members {
        let old_now = state
            .docker
            .inspect_container(id_of(old))
            .await
            .unwrap_or_else(|_| old.clone());
        watchdog::hold_others_if_tripped(state, Some(&old_now), chosen).await?;
        let mname = name_of(&member).to_owned();
        if chosen != Some(mname.as_str())
            && markers::held(&state.proxied, &state.data_dir)
                .map(|s| s.contains(&mname))
                .unwrap_or(true)
        {
            continue;
        }
        tried.push(mname.clone());
        let cloned = clone_into(
            state,
            &member,
            new_tunnel,
            target,
            cap_copy == Some(mname.as_str()),
            Some(&old_now),
            chosen,
            live_gate_id,
        )
        .await?;
        if cloned.is_some() {
            moved.push(mname);
        }
    }
    Ok(())
}

/// Move `source`'s copies to `new_tunnel`, holding moved copies if `source` tripped (`_move_checked`).
#[allow(clippy::too_many_arguments)]
pub async fn move_checked(
    state: &WorkerState,
    source: &Value,
    new_tunnel: &Value,
    moved: &mut Vec<String>,
    exempt: Option<&str>,
    target: Option<&StartApproval>,
    chosen: Option<&str>,
    cap_copy: Option<&str>,
    live_gate_id: Option<&str>,
) -> Result<bool, ProxyError> {
    let mut tried = Vec::new();
    if let Err(err) = move_members(
        state,
        source,
        new_tunnel,
        target,
        chosen,
        moved,
        &mut tried,
        cap_copy,
        live_gate_id,
    )
    .await
    {
        if let Err(hold_err) =
            watchdog::hold_moved_if_tripped(state, source, new_tunnel, &tried, exempt, live_gate_id)
                .await
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not hold the copies moved from {}: {}",
                name_of(source),
                redact::redact(&hold_err.message(), &[])
            );
        }
        return Err(err);
    }
    watchdog::hold_moved_if_tripped(state, source, new_tunnel, moved, exempt, live_gate_id).await
}

/// The tunnel of `proxy_id` whose namespace `earner` joined, or `None` (`_source_tunnel`).
pub async fn source_tunnel(
    state: &WorkerState,
    earner: &Value,
    proxy_id: i64,
) -> Result<Option<Value>, DockerError> {
    let tid = tunnel_id_of(earner);
    if tid.is_empty() {
        return Ok(None);
    }
    let src = sidecar::get_container(state, tid).await?;
    if is_tunnel(src.as_ref(), Some(proxy_id)) {
        Ok(src)
    } else {
        Ok(None)
    }
}

/// Move the single copy `member` out of `source` into `new_tunnel` (`_move_copy_checked`).
pub async fn move_copy_checked(
    state: &WorkerState,
    member: &Value,
    source: Option<&Value>,
    new_tunnel: &Value,
    target: Option<&StartApproval>,
    exempt: Option<&str>,
) -> Result<(), ProxyError> {
    let mname = name_of(member).to_owned();
    let cap_start = target.is_some_and(|t| t.unless_tripped);
    if let Err(err) = clone_into(
        state, member, new_tunnel, target, cap_start, source, exempt, None,
    )
    .await
    {
        if let Some(src) = source
            && let Err(hold_err) = watchdog::hold_moved_if_tripped(
                state,
                src,
                new_tunnel,
                std::slice::from_ref(&mname),
                exempt,
                None,
            )
            .await
        {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not hold {mname} after its move: {}",
                redact::redact(&hold_err.message(), &[])
            );
        }
        return Err(err);
    }
    if let Some(src) = source
        && watchdog::hold_moved_if_tripped(
            state,
            src,
            new_tunnel,
            std::slice::from_ref(&mname),
            exempt,
            None,
        )
        .await?
        && exempt != Some(mname.as_str())
    {
        return Err(ProxyError::TunnelTripped {
            message: format!("{mname}: {}", t("fleet.copy.tripped", json!({}))),
        });
    }
    Ok(())
}
