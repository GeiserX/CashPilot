//! Shared/routed/isolated tunnel lifecycle: `_ensure_tunnel`, `_in_place`, `_prove`,
//! `_promote_tunnel`, `_recover_tunnel_promotion`, `_keep_aside`, `_reclaim_retired`,
//! `_restore_retired`, `_finish_staged`, `_undo_staged`, and downgrade holds.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use cashpilot_tunnel_spec::{
    INNER_DNS, ISOLATED_SUFFIX, LABEL_PROXY, LABEL_SERVICE, SECRET_KEYS, SHARED_SLUG, TEST_SLUG,
    TUNNEL_PREFIX, hostname_for, redact, shared_label, shared_tunnel_name, ts_hostname,
};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::guards::{DOWNGRADE_LABEL, UPDATER_NAME, id_of, label, name_of, status_of};
use crate::i18n::t;
use crate::state::WorkerState;
use cashpilot_worker_runtime::DockerError;

use super::gate;
use super::markers::{self, PROMOTION_MARKER};
use super::move_engine::{self, StartApproval};
use super::sidecar::{
    self, LIVE_STATES, age_seconds, image_of, is_shared, is_tunnel_for, own_key, started_at,
};
use super::watchdog;
use super::{
    DOWNGRADE_START_SECONDS, ProxyError, RETIRED_SUFFIX, SIDECAR_STOP_SECONDS,
    STAGED_STALE_SECONDS, STAGED_SUFFIX,
};

/// Error returned by `in_place` when Docker refuses the container itself so the caller replaces it.
pub enum InPlaceError {
    Broken(String),
    Proxy(ProxyError),
}

/// Error returned by `finish_staged` when neither staged nor current tunnel can take the copies.
pub enum FinishStagedError {
    Unusable(String),
    Proxy(ProxyError),
}

/// Options for `ensure_tunnel`.
#[derive(Default)]
pub struct EnsureTunnelOpts<'a> {
    pub files: Option<BTreeMap<String, String>>,
    pub upgrade: bool,
    pub slug: Option<&'a str>,
    pub deadline: Option<Instant>,
    pub keep: Option<&'a str>,
    pub expected_container: Option<&'a str>,
    pub move_target: Option<&'a StartApproval>,
    pub isolated: Option<bool>,
    pub starting: Option<&'a str>,
    pub cap_copy: Option<&'a str>,
}

pub use super::sidecar::restarts_by_itself;

/// Whether `container` is an isolated tunnel made without its own resolver (`_lacks_inner_dns`).
pub fn lacks_inner_dns(container: &Value) -> bool {
    if !gate::is_isolated(Some(container)) {
        return false;
    }
    let dns: Vec<&str> = container
        .get("HostConfig")
        .and_then(|h| h.get("Dns"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    dns != vec![INNER_DNS]
}

/// Whether `container` is an older worker's tunnel that no copy may run in unchanged (`_replaced_before_use`).
pub fn replaced_before_use(container: &Value) -> bool {
    restarts_by_itself(container) || lacks_inner_dns(container)
}

/// Log reason why `container` must be replaced before use (`_why_replaced`).
pub fn why_replaced(container: &Value) -> &'static str {
    if restarts_by_itself(container) {
        "which an older worker made to restart by itself"
    } else {
        "which an older worker made without a resolver of its own"
    }
}

/// Whether two WireGuard `setconf` texts hold the same `PrivateKey` (`_same_wireguard_key`).
pub fn same_wireguard_key(old: &str, new: &str) -> bool {
    static WG_PRIVATE_KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?im)^\s*PrivateKey\s*=\s*(\S+)").unwrap());
    let a = WG_PRIVATE_KEY
        .captures(old)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str());
    let b = WG_PRIVATE_KEY
        .captures(new)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str());
    match (a, b) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Whether egress detection is explicitly disabled (`CASHPILOT_EGRESS_DETECT=off`).
pub fn egress_detection_off() -> bool {
    std::env::var("CASHPILOT_EGRESS_DETECT")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(false)
}

/// The old tunnel's backup name during replacement (`_replacement_backup_name`).
pub fn replacement_backup_name(final_name: &str, tunnel: &Value) -> String {
    format!("{final_name}-{}{RETIRED_SUFFIX}", id_of(tunnel))
}

/// Rename `tunnel` back to `name` if `name` is currently free (`_restore_tunnel_name`).
pub async fn restore_tunnel_name(state: &WorkerState, tunnel: Option<&Value>, name: &str) {
    let Some(t_c) = tunnel else { return };
    if let Ok(None) = sidecar::get_container(state, name).await {
        let _ = state.docker.rename_container(id_of(t_c), name).await;
    }
}

/// Remove a shared tunnel (and its secret volume) once no earner lives in it (`_drop_if_empty`).
pub async fn drop_if_empty(state: &WorkerState, tunnel: Option<&Value>) -> Vec<String> {
    let Some(t_c) = tunnel else {
        return Vec::new();
    };
    if !is_shared(Some(t_c), None) {
        return Vec::new();
    }
    match sidecar::members(state, t_c).await {
        Ok(m) if m.is_empty() => {
            if sidecar::remove_quietly(state, t_c, SIDECAR_STOP_SECONDS, true, true)
                .await
                .is_ok()
            {
                vec![name_of(t_c).to_owned()]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

/// Shared tunnels a replacement left with copies under a backup or staged name (`_unfinished_replacements`).
pub async fn unfinished_replacements(state: &WorkerState) -> Vec<String> {
    let Ok(listed) = state.docker.list_containers(true).await else {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not list the shared tunnels"
        );
        return vec![format!("{TUNNEL_PREFIX}p*")];
    };
    let mut names = BTreeSet::new();
    for item in listed {
        let Some(pid) = label(&item, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        if !is_shared(Some(&item), Some(pid)) {
            continue;
        }
        let Ok(inspected) = state.docker.inspect_container(id_of(&item)).await else {
            return vec![format!("{TUNNEL_PREFIX}p*")];
        };
        let key = own_key(Some(&inspected));
        let final_name = shared_tunnel_name(pid, key);
        let cname = name_of(&inspected);
        let is_backup_or_staged = cname == replacement_backup_name(&final_name, &inspected)
            || cname == format!("{final_name}{STAGED_SUFFIX}");
        if is_backup_or_staged {
            match sidecar::members(state, &inspected).await {
                Ok(m) if !m.is_empty() => {
                    names.insert(final_name);
                }
                Ok(_) => {}
                Err(_) => return vec![format!("{TUNNEL_PREFIX}p*")],
            }
        }
    }
    names.into_iter().collect()
}

/// Stop new copy moves and tunnel promotions unless one is half done (`hold_changes_for_downgrade`).
pub async fn hold_changes_for_downgrade(state: &WorkerState) -> std::io::Result<Vec<String>> {
    // Try acquiring every existing proxy lock without blocking.
    let locks: Vec<(i64, std::sync::Arc<tokio::sync::Mutex<()>>)> = {
        let map = state
            .proxied
            .deploy_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.iter().map(|(&pid, l)| (pid, l.clone())).collect()
    };
    let mut guards = Vec::new();
    let mut busy = Vec::new();
    for (pid, lock) in &locks {
        match lock.try_lock() {
            Ok(g) => guards.push(g),
            Err(_) => busy.push(shared_tunnel_name(*pid, None)),
        }
    }
    if !busy.is_empty() {
        return Ok(busy);
    }
    let unfinished = unfinished_replacements(state).await;
    if !unfinished.is_empty() {
        return Ok(unfinished);
    }
    let _deploy_locks_guard = state
        .proxied
        .deploy_locks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if _deploy_locks_guard.len() != locks.len() {
        let mut added = Vec::new();
        for (&pid, lock) in _deploy_locks_guard.iter() {
            if lock.try_lock().is_err() {
                added.push(shared_tunnel_name(pid, None));
            }
        }
        if !added.is_empty() {
            return Ok(added);
        }
    }
    let _held_guard = state
        .proxied
        .held_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let pending = markers::half_done_changes(&state.data_dir)?;
    if pending.is_empty() {
        *state
            .proxied
            .downgrade
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), false));
    }
    drop(_held_guard);
    drop(_deploy_locks_guard);
    drop(guards);
    Ok(pending)
}

/// Update the downgrade hold after the self-update helper starts or is refused (`downgrade_started`).
pub fn downgrade_started(state: &WorkerState, started: Option<bool>) {
    let _held_guard = state
        .proxied
        .held_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut dg = state
        .proxied
        .downgrade
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *dg = if started == Some(false) {
        None
    } else {
        Some((Instant::now(), started.unwrap_or(false)))
    };
}

fn downgrade_starting(state: &WorkerState, hold: Option<(Instant, bool)>) -> bool {
    let Some((since, started)) = hold else {
        return false;
    };
    if started {
        return false;
    }
    state
        .self_update_busy
        .load(std::sync::atomic::Ordering::Acquire)
        || since.elapsed() < Duration::from_secs(DOWNGRADE_START_SECONDS)
}

fn start_may_follow(updater: &Value) -> bool {
    if status_of(updater) != "created" {
        return false;
    }
    let Some(created) = updater.get("Created") else {
        return false;
    };
    if let Some(s) = created.as_str() {
        let Ok(ts) = chrono::DateTime::parse_from_rfc3339(s) else {
            return false;
        };
        let delta = chrono::Utc::now().signed_duration_since(ts.with_timezone(&chrono::Utc));
        return (delta.num_milliseconds() as f64 / 1000.0) < DOWNGRADE_START_SECONDS as f64;
    }
    if let Some(epoch) = created.as_i64() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        return ((now - epoch) as f64) < DOWNGRADE_START_SECONDS as f64;
    }
    false
}

/// Whether an update to an older worker that cannot read change records is running (`_downgrade_running`).
pub async fn downgrade_running(state: &WorkerState) -> Option<bool> {
    let hold = *state
        .proxied
        .downgrade
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if downgrade_starting(state, hold) {
        return Some(true);
    }
    let running = match state.docker.inspect_container(UPDATER_NAME).await {
        Ok(updater) => {
            label(&updater, DOWNGRADE_LABEL) == Some("true")
                && (status_of(&updater) == "running" || start_may_follow(&updater))
        }
        Err(DockerError::NotFound(_)) => false,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the self-update helper's state: {}",
                redact::redact(&err.to_string(), &[])
            );
            return if hold.is_some() { Some(true) } else { None };
        }
    };
    if !running {
        let mut dg = state
            .proxied
            .downgrade
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *dg == hold {
            *dg = None;
        }
    }
    Some(running)
}

/// Refuse starting a new move or promotion while a downgrade may be running (`_refuse_during_downgrade`).
pub async fn refuse_during_downgrade(state: &WorkerState, name: &str) -> Result<(), ProxyError> {
    match downgrade_running(state).await {
        Some(false) => Ok(()),
        None => Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.update_state_unread",
            json!({"name": name}),
        ))),
        Some(true) => Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.downgrade_running",
            json!({"name": name}),
        ))),
    }
}

/// Build or reuse secret files and collect all secrets to redact (`_tunnel_settings`).
pub async fn tunnel_settings(
    state: &WorkerState,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    label: &str,
    files: Option<BTreeMap<String, String>>,
) -> Result<(BTreeMap<String, String>, Vec<String>), ProxyError> {
    let proxy_secrets = proxy.map(redact::proxy_secret_values).unwrap_or_default();
    let built = match files {
        Some(f) => f,
        None => {
            let empty = Map::new();
            let p = proxy.unwrap_or(&empty);
            sidecar::build_secret_files(state, p, own_ip, label)
                .await
                .map_err(|err| err.redact_with(&proxy_secrets))?
        }
    };
    let mut secrets = proxy_secrets;
    secrets.extend(redact::file_secrets(&built));
    Ok((built, secrets))
}

/// Preserve `own_ip` from `current` when `files` carries none (`_carry_own_ip`).
pub async fn carry_own_ip(
    state: &WorkerState,
    current: &Value,
    mut files: BTreeMap<String, String>,
    replacing: bool,
    broken: bool,
) -> Result<BTreeMap<String, String>, ProxyError> {
    if files.get("own_ip").is_some_and(|s| !s.is_empty()) {
        return Ok(files);
    }
    match sidecar::read_secret_file_or_raise(state, id_of(current), "own_ip").await {
        Ok(Some(stored)) if !stored.is_empty() => {
            files.insert("own_ip".into(), stored);
            Ok(files)
        }
        Ok(_) => Ok(files),
        Err(err) => {
            let why = redact::redact(&err.to_string(), &[]);
            if replacing && !(broken && egress_detection_off()) {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.could_not_read_address_recorded",
                    json!({"name": name_of(current), "why": why}),
                )));
            }
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the address {} recorded for this box ({why}), and the worker cannot tell its own address now; {}",
                name_of(current),
                if replacing {
                    "its replacement starts with none to compare"
                } else {
                    "keeping the recorded one where it is"
                }
            );
            files.remove("own_ip");
            Ok(files)
        }
    }
}

/// Start a throwaway Test tunnel on `files` and wait for its exit; always removed (`_prove`).
pub async fn prove(
    state: &WorkerState,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    files: &BTreeMap<String, String>,
    deadline: Option<Instant>,
) -> Result<(), ProxyError> {
    let mut trial = files.clone();
    if trial.get("kind").map(String::as_str) == Some("tailscale") {
        trial.insert("hostname".into(), ts_hostname(TEST_SLUG));
    }
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let name = format!("{TUNNEL_PREFIX}test-{suffix}");
    let (sidecar_c, _) = sidecar::start_sidecar(
        state,
        &name,
        TEST_SLUG,
        None,
        proxy,
        own_ip,
        None,
        None,
        Some(trial),
        None,
        deadline,
        false,
    )
    .await?;
    sidecar::remove_quietly(state, &sidecar_c, SIDECAR_STOP_SECONDS, true, false).await?;
    Ok(())
}

/// Restart running, non-held earners of a tunnel that restarted in place (`_restart_members`).
pub async fn restart_members(state: &WorkerState, tunnel: &Value) {
    let stopped = match markers::held(&state.proxied, &state.data_dir) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read which copies are stopped ({err}); restarting none"
            );
            return;
        }
    };
    let Ok(members) = sidecar::members(state, tunnel).await else {
        return;
    };
    for member in members {
        let mname = name_of(&member);
        if stopped.contains(&mname) || !LIVE_STATES.contains(&status_of(&member)) {
            continue;
        }
        let slug = label(&member, LABEL_SERVICE).unwrap_or("").to_owned();
        if let Err(err) = sidecar::start_in_ready_run(state, &member, tunnel, &slug, true).await {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not restart {mname} into its tunnel: {}",
                err.message()
            );
        }
    }
}

/// Bring `current` up on `files` without replacing the container (`_in_place`).
#[allow(clippy::too_many_arguments)]
pub async fn in_place(
    state: &WorkerState,
    current: &Value,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    files: BTreeMap<String, String>,
    mut secrets: Vec<String>,
    deadline: Option<Instant>,
    chosen: Option<&str>,
    cap_copy: Option<&str>,
) -> Result<(Value, Value), InPlaceError> {
    let cid = id_of(current).to_owned();
    let mut current = state
        .docker
        .inspect_container(&cid)
        .await
        .map_err(|e| InPlaceError::Proxy(ProxyError::Docker(e)))?;
    let running = status_of(&current) == "running";
    let retry_gate = if cap_copy.is_none() {
        match gate::gate_of(state, &current).await {
            Ok(Some(g)) if watchdog::exited_tripped(Some(&g)) => Some(id_of(&g).to_owned()),
            _ => None,
        }
    } else {
        None
    };

    let files = carry_own_ip(state, &current, files, false, false)
        .await
        .map_err(InPlaceError::Proxy)?;

    if let Some(old) = sidecar::read_secret_file(state, &cid, "auth_key").await {
        secrets.push(old);
    }
    if let Some(old) = sidecar::read_secret_file(state, &cid, "proxy_auth").await {
        secrets.extend(redact::auth_secrets(&old));
    }
    if let Some(old) = sidecar::read_secret_file(state, &cid, "wg_conf").await {
        secrets.extend(cashpilot_tunnel_spec::wireguard::secret_values(&old));
    }

    let cur_settings = sidecar::read_secret_file(state, &cid, "settings").await;
    let cur_own_ip = sidecar::read_secret_file(state, &cid, "own_ip").await;
    let same = cur_settings.as_deref() == files.get("settings").map(String::as_str)
        && (files.get("own_ip").is_none_or(String::is_empty)
            || cur_own_ip.as_deref() == files.get("own_ip").map(String::as_str));

    let previous: Option<BTreeMap<String, String>> = if running && same {
        let gate_ok = !gate::is_isolated(Some(&current))
            || gate::gate_running(state, &current).await.unwrap_or(false);
        if gate_ok {
            if let Ok(exit_info) = sidecar::ready_with_gate(state, &current).await {
                return Ok((current, exit_info));
            }
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: The tunnel {} runs but has no exit; restarting it",
                name_of(&current)
            );
        } else {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: The gate of {} is down; restarting the tunnel with a new gate",
                name_of(&current)
            );
        }
        None
    } else if running {
        let mut prev = BTreeMap::new();
        for key in SECRET_KEYS {
            match sidecar::read_secret_file_or_raise(state, &cid, key).await {
                Ok(v) => {
                    prev.insert((*key).to_owned(), v.unwrap_or_default());
                }
                Err(err) => {
                    return Err(InPlaceError::Proxy(ProxyError::tunnel(t(
                        "err.proxy_tunnel.could_not_read_tunnel_s",
                        json!({"exc": redact::redact(&err.to_string(), &secrets)}),
                    ))));
                }
            }
        }
        secrets.extend(redact::file_secrets(&prev));
        let old_wg = prev.get("wg_conf").map(String::as_str).unwrap_or("");
        let new_wg = files.get("wg_conf").map(String::as_str).unwrap_or("");
        if !same_wireguard_key(old_wg, new_wg) {
            prove(state, proxy, own_ip, &files, deadline)
                .await
                .map_err(|e| InPlaceError::Proxy(e.redact_with(&secrets)))?;
        }
        Some(prev)
    } else {
        None
    };

    if running {
        let _ = state
            .docker
            .stop_container(&cid, Some(SIDECAR_STOP_SECONDS))
            .await;
        current = state
            .docker
            .inspect_container(&cid)
            .await
            .map_err(|e| InPlaceError::Proxy(ProxyError::Docker(e)))?;
        if status_of(&current) == "running" {
            return Err(InPlaceError::Proxy(ProxyError::tunnel(t(
                "err.proxy_tunnel.docker_did_not_stop_settings",
                json!({"name": name_of(&current)}),
            ))));
        }
    }

    if watchdog::tripped(state, Some(&current))
        .await
        .map_err(|e| InPlaceError::Proxy(ProxyError::Docker(e)))?
    {
        watchdog::hold_others(state, &current, chosen)
            .await
            .map_err(InPlaceError::Proxy)?;
        if let Some(cap) = cap_copy {
            return Err(InPlaceError::Proxy(ProxyError::TunnelTripped {
                message: format!("{cap}: {}", t("fleet.copy.tripped", json!({}))),
            }));
        }
    }

    let mut start_failure: Option<ProxyError> = None;
    for attempt in 1..=2 {
        let before_start = started_at(&current).to_owned();
        let written: BTreeMap<String, String> = SECRET_KEYS
            .iter()
            .filter(|&&k| k != "own_ip" || files.contains_key("own_ip"))
            .map(|&k| (k.to_owned(), files.get(k).cloned().unwrap_or_default()))
            .collect();
        if let Err(err) = sidecar::put_secret_files(state, &cid, &written).await {
            let detail_msg = redact::redact(&err.to_string(), &secrets);
            let is_api_err = matches!(err, DockerError::Api { .. } | DockerError::NotFound(_));
            if attempt == 2 {
                if is_api_err {
                    return Err(InPlaceError::Broken(detail_msg));
                }
                // Docker gave no answer. The tunnel is already stopped, so the
                // rollback below puts the old settings back and starts it again.
                start_failure = Some(ProxyError::Docker(err));
                break;
            }
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not write settings for {}: {detail_msg}",
                name_of(&current)
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }

        if let Err(err) =
            gate::gate_up(state, &current, true, retry_gate.as_deref(), cap_copy).await
        {
            start_failure = Some(err);
            break;
        }

        match state.docker.start_container(&cid).await {
            Ok(()) => break,
            Err(err) => {
                let detail_msg = redact::redact(&err.to_string(), &secrets);
                let unanswered = matches!(
                    err,
                    DockerError::Timeout | DockerError::Connect(_) | DockerError::Protocol(_)
                );
                let is_api_err = matches!(err, DockerError::Api { .. } | DockerError::NotFound(_));
                if attempt == 1 {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Docker did not confirm starting {}: {detail_msg}",
                        name_of(&current)
                    );
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                let reloaded = match state.docker.inspect_container(&cid).await {
                    Ok(c) => {
                        if unanswered
                            && started_at(&c) == before_start
                            && status_of(&c) != "running"
                        {
                            state.docker.inspect_container(&cid).await
                        } else {
                            Ok(c)
                        }
                    }
                    Err(e) => Err(e),
                };
                match reloaded {
                    Err(_) => {
                        let known = cap_copy.or(chosen);
                        watchdog::hold_copies_and_stop_gate(state, &current, known).await;
                        let _ = state
                            .docker
                            .stop_container(&cid, Some(SIDECAR_STOP_SECONDS))
                            .await;
                        let cur_name = name_of(&current);
                        let who = known.unwrap_or(&cur_name);
                        start_failure = Some(ProxyError::TunnelTripped {
                            message: format!("{who}: {}", t("fleet.copy.tripped", json!({}))),
                        });
                        break;
                    }
                    Ok(c) => {
                        current = c;
                        let started = started_at(&current) != before_start;
                        let started_or_running = started || status_of(&current) == "running";
                        let unconfirmed = unanswered && !started_or_running;
                        let verdict = if started_or_running || cap_copy.is_some() {
                            watchdog::trip_seen(
                                state,
                                Some(&current),
                                false,
                                started_or_running,
                                None,
                            )
                            .await
                        } else {
                            Some(false)
                        };
                        if unconfirmed || verdict != Some(false) {
                            let known = cap_copy.or(chosen);
                            watchdog::hold_copies_and_stop_gate(state, &current, known).await;
                            if unconfirmed {
                                let _ = state
                                    .docker
                                    .stop_container(&cid, Some(SIDECAR_STOP_SECONDS))
                                    .await;
                            }
                            let cur_name = name_of(&current);
                            let who = known.unwrap_or(&cur_name);
                            start_failure = Some(ProxyError::TunnelTripped {
                                message: format!("{who}: {}", t("fleet.copy.tripped", json!({}))),
                            });
                            break;
                        }
                        if status_of(&current) == "running" {
                            break;
                        }
                        if attempt == 2 {
                            if !started && is_api_err {
                                return Err(InPlaceError::Broken(detail_msg));
                            }
                            start_failure = Some(ProxyError::tunnel(detail_msg));
                            break;
                        }
                    }
                }
            }
        }
    }

    let exit_res = match start_failure {
        Some(err) => Err(err),
        None => {
            if let Ok(reloaded) = state.docker.inspect_container(&cid).await {
                current = reloaded;
            }
            crate::lan_fence::tunnel_started(state).await;
            sidecar::ready_with_gate(state, &current).await
        }
    };

    let exit_info = match exit_res {
        Ok(info) => info,
        Err(err) => {
            let is_trip = matches!(err, ProxyError::TunnelTripped { .. });
            let mut rollback_ok = true;
            if let Some(ref prev) = previous {
                if let Err(undo) = state
                    .docker
                    .stop_container(&cid, Some(SIDECAR_STOP_SECONDS))
                    .await
                {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not stop {} while restoring old settings: {}",
                        name_of(&current),
                        redact::redact(&undo.to_string(), &secrets)
                    );
                    rollback_ok = false;
                }
                if rollback_ok && cap_copy.is_none() && !is_trip {
                    if let Ok(reloaded) = state.docker.inspect_container(&cid).await {
                        current = reloaded;
                    }
                    if let Err(undo) =
                        watchdog::hold_others_if_tripped(state, Some(&current), chosen).await
                    {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARNING: Could not hold tripped copies of {}: {}",
                            name_of(&current),
                            redact::redact(&undo.message(), &secrets)
                        );
                        rollback_ok = false;
                    }
                }
                if rollback_ok && let Err(undo) = sidecar::put_secret_files(state, &cid, prev).await
                {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Could not put the old settings back into {}: {}",
                        name_of(&current),
                        redact::redact(&undo.to_string(), &secrets)
                    );
                    rollback_ok = false;
                }
            }
            if is_trip {
                return Err(InPlaceError::Proxy(err));
            }
            if let Some(cap) = cap_copy {
                if let Ok(reloaded) = state.docker.inspect_container(&cid).await {
                    current = reloaded;
                }
                if watchdog::tripped(state, Some(&current))
                    .await
                    .map_err(|e| InPlaceError::Proxy(ProxyError::Docker(e)))?
                {
                    watchdog::hold_copies_and_stop_gate(state, &current, Some(cap)).await;
                    return Err(InPlaceError::Proxy(ProxyError::TunnelTripped {
                        message: format!("{cap}: {}", t("fleet.copy.tripped", json!({}))),
                    }));
                }
            }
            if previous.is_some() {
                // Only restart the tunnel when stopping it and restoring its old settings
                // both succeeded; otherwise leave it down (failing closed).
                if rollback_ok
                    && gate::gate_up(state, &current, true, retry_gate.as_deref(), cap_copy)
                        .await
                        .is_ok()
                    && state.docker.start_container(&cid).await.is_ok()
                {
                    if let Ok(reloaded) = state.docker.inspect_container(&cid).await {
                        current = reloaded;
                    }
                    crate::lan_fence::tunnel_started(state).await;
                    if sidecar::ready_with_gate(state, &current).await.is_ok() {
                        restart_members(state, &current).await;
                    }
                }
            } else if !running {
                let _ = state
                    .docker
                    .stop_container(&cid, Some(SIDECAR_STOP_SECONDS))
                    .await;
                let _ = gate::stop_gate(state, &current, false).await;
            } else {
                super::ops::stop_if_unwanted(state, &current).await;
            }
            return Err(InPlaceError::Proxy(err.redact_with(&secrets)));
        }
    };

    restart_members(state, &current).await;
    Ok((current, exit_info))
}

/// Refuse before anything changes if a foreign container holds the `-retired` name (`_refuse_foreign_retired_name`).
pub async fn refuse_foreign_retired_name(
    state: &WorkerState,
    current: &Value,
    final_name: &str,
    keep: Option<&str>,
    proxy_id: i64,
    slug: Option<&str>,
) -> Result<(), ProxyError> {
    let Some(keep_name) = keep else {
        return Ok(());
    };
    let members = sidecar::members(state, current).await?;
    if members.is_empty() || members.iter().any(|m| name_of(m).as_str() != keep_name) {
        return Ok(());
    }
    let retired_name = format!("{final_name}{RETIRED_SUFFIX}");
    if let Some(in_way) = sidecar::get_container(state, &retired_name).await?
        && !is_tunnel_for(Some(&in_way), proxy_id, slug)
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.container_named_cashpilot_did_not_2",
            json!({"name": name_of(&in_way), "keep": keep_name}),
        )));
    }
    Ok(())
}

/// Whether `current` stays under `RETIRED_SUFFIX` with `keep` inside (`_keep_aside`).
pub async fn keep_aside(
    state: &WorkerState,
    current: &Value,
    new_tunnel: &Value,
    final_name: &str,
    keep: Option<&str>,
    proxy_id: i64,
    slug: Option<&str>,
) -> Result<bool, ProxyError> {
    let Some(keep_name) = keep else {
        return Ok(false);
    };
    let members = sidecar::members(state, current).await?;
    if members.is_empty() || members.iter().any(|m| name_of(m).as_str() != keep_name) {
        return Ok(false);
    }
    let retired_name = format!("{final_name}{RETIRED_SUFFIX}");
    if let Some(leftover) = sidecar::get_container(state, &retired_name).await? {
        if !is_tunnel_for(Some(&leftover), proxy_id, slug)
            || !sidecar::members(state, &leftover).await?.is_empty()
        {
            return Ok(false);
        }
        move_engine::remove_original(state, &leftover, new_tunnel, None, "", None, false)
            .await
            .map_err(|e| e.into_proxy_error())?;
    }
    Ok(true)
}

/// Free `final_name` without stopping `current` and rename `staged` into `final_name` (`_promote_tunnel`).
pub async fn promote_tunnel(
    state: &WorkerState,
    staged: &Value,
    current: Option<&Value>,
    final_name: &str,
) -> Result<(), ProxyError> {
    let staged_name = format!("{final_name}{STAGED_SUFFIX}");
    let record = if let Some(cur) = current
        && name_of(staged) == staged_name
    {
        refuse_during_downgrade(state, final_name).await?;
        markers::record_pair(
            &state.proxied,
            &state.data_dir,
            PROMOTION_MARKER,
            final_name,
            id_of(cur),
            id_of(staged),
            "",
            true,
        )?;
        Some(markers::created_key(final_name, id_of(cur), id_of(staged)))
    } else {
        None
    };

    let res: Result<(), ProxyError> = async {
        if let Some(cur) = current {
            let backup = replacement_backup_name(final_name, cur);
            state.docker.rename_container(id_of(cur), &backup).await?;
        }
        state
            .docker
            .rename_container(id_of(staged), final_name)
            .await?;
        Ok(())
    }
    .await;

    if let Err(err) = res {
        restore_tunnel_name(state, current, final_name).await;
        if let Some(ref rec) = record
            && let Some(cur) = current
            && let Ok(Some(holder)) = sidecar::get_container(state, final_name).await
            && id_of(&holder) == id_of(cur)
        {
            let _ = markers::set_id(
                &state.proxied,
                &state.data_dir,
                PROMOTION_MARKER,
                rec,
                false,
                false,
            );
        }
        return Err(err);
    }

    if let Some(rec) = record {
        let _ = markers::set_id(
            &state.proxied,
            &state.data_dir,
            PROMOTION_MARKER,
            &rec,
            false,
            false,
        );
    }
    Ok(())
}

/// Whether a promoted successor lost its exit (`_promoted_lost_exit`).
async fn promoted_lost_exit(state: &WorkerState, successor: &Value) -> Result<bool, DockerError> {
    let reloaded = state.docker.inspect_container(id_of(successor)).await?;
    if status_of(&reloaded) != "running" {
        return Ok(true);
    }
    let cmd = vec!["cat".to_owned(), "/run/ready".to_owned()];
    let (code, _) = state.docker.exec_run(id_of(&reloaded), &cmd).await?;
    if code == Some(1) {
        return Ok(true);
    }
    Ok(gate::is_isolated(Some(&reloaded)) && !gate::gate_running(state, &reloaded).await?)
}

/// Give `final_name` back to the original and restore `staged` name (`_undo_promotion`).
async fn undo_promotion(
    state: &WorkerState,
    successor: &Value,
    old_id: &str,
    proxy_id: i64,
    slug: Option<&str>,
    final_name: &str,
) -> Result<(), ProxyError> {
    let Some(original) = sidecar::get_container(state, old_id).await? else {
        return Ok(());
    };
    if !is_tunnel_for(Some(&original), proxy_id, slug)
        || name_of(&original) != replacement_backup_name(final_name, &original)
    {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": final_name}),
            ),
        });
    }
    let staged_name = format!("{final_name}{STAGED_SUFFIX}");
    if sidecar::get_container(state, &staged_name).await?.is_some() {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": final_name}),
            ),
        });
    }
    state
        .docker
        .rename_container(id_of(successor), &staged_name)
        .await?;
    if let Err(err) = state.docker.rename_container(old_id, final_name).await {
        restore_tunnel_name(state, Some(successor), final_name).await;
        return Err(ProxyError::Docker(err));
    }
    let _ = writeln!(
        std::io::stderr(),
        "WARNING: {final_name}: the replacement tunnel lost its exit before its promotion was recorded; restored"
    );
    Ok(())
}

/// Recover a half-finished tunnel promotion from `PROMOTION_MARKER` (`_recover_tunnel_promotion`).
pub async fn recover_tunnel_promotion(
    state: &WorkerState,
    proxy_id: i64,
    slug: Option<&str>,
    final_name: &str,
) -> Result<bool, ProxyError> {
    let prefix = format!("{final_name}@");
    let records: Vec<String> =
        markers::read_names(&markers::marker_path(&state.data_dir, PROMOTION_MARKER))
            .map_err(|err| ProxyError::tunnel(err.to_string()))?
            .into_iter()
            .filter(|r| r.starts_with(&prefix))
            .collect();
    if records.is_empty() {
        return Ok(false);
    }
    let fields: Vec<&str> = if records.len() == 1 {
        records[0].split('@').collect()
    } else {
        Vec::new()
    };
    if fields.len() != 3 || fields[1].is_empty() || fields[2].is_empty() || fields[1] == fields[2] {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": final_name}),
            ),
        });
    }
    let old_id = fields[1];
    let staged_id = fields[2];

    let _swap_guard = state.proxied.swap_lock.lock().await;
    let current = sidecar::get_container(state, final_name).await?;
    if let Some(ref cur) = current
        && ((id_of(cur) != old_id && id_of(cur) != staged_id)
            || !is_tunnel_for(Some(cur), proxy_id, slug))
    {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": final_name}),
            ),
        });
    }
    let staged = if current.as_ref().is_none_or(|c| id_of(c) == old_id) {
        sidecar::get_container(state, staged_id).await?
    } else {
        None
    };

    let staged_name = format!("{final_name}{STAGED_SUFFIX}");
    if let Some(ref cur) = current
        && id_of(cur) == staged_id
        && sidecar::members(state, cur).await?.is_empty()
        && promoted_lost_exit(state, cur).await?
    {
        undo_promotion(state, cur, old_id, proxy_id, slug, final_name).await?;
    } else if let Some(ref st) = staged
        && is_tunnel_for(Some(st), proxy_id, slug)
        && name_of(st) == staged_name
        && sidecar::ready_run(state, id_of(st), true).await.is_some()
    {
        if let Some(ref cur) = current {
            promote_tunnel(state, st, Some(cur), final_name).await?;
        } else {
            state.docker.rename_container(id_of(st), final_name).await?;
        }
    } else if current.is_none() {
        let original = sidecar::get_container(state, old_id).await?;
        if let Some(ref orig) = original
            && is_tunnel_for(Some(orig), proxy_id, slug)
            && name_of(orig) == replacement_backup_name(final_name, orig)
        {
            state.docker.rename_container(old_id, final_name).await?;
        } else if staged.is_some() || original.is_some() {
            return Err(ProxyError::RecoveryConflict {
                message: t(
                    "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                    json!({"name": final_name}),
                ),
            });
        }
    }

    markers::set_id(
        &state.proxied,
        &state.data_dir,
        PROMOTION_MARKER,
        &records[0],
        false,
        true,
    )?;
    Ok(true)
}

/// Reclaim a tunnel left under `RETIRED_SUFFIX` with a copy still inside (`_reclaim_retired`).
pub async fn reclaim_retired(
    state: &WorkerState,
    proxy_id: i64,
    slug: Option<&str>,
    final_name: &str,
    retired_hint: Option<&Value>,
) -> Result<(), ProxyError> {
    let retired = match retired_hint {
        Some(r) if name_of(r) == replacement_backup_name(final_name, r) => Some(r.clone()),
        _ => sidecar::get_container(state, &format!("{final_name}{RETIRED_SUFFIX}")).await?,
    };
    let Some(retired) = retired else {
        return Ok(());
    };
    if !is_tunnel_for(Some(&retired), proxy_id, slug)
        || sidecar::members(state, &retired).await?.is_empty()
    {
        return Ok(());
    }
    let current = sidecar::get_container(state, final_name).await?;
    if let Some(ref cur) = current
        && (!is_tunnel_for(Some(cur), proxy_id, slug)
            || !sidecar::members(state, cur).await?.is_empty())
    {
        return Ok(());
    }
    {
        let _swap_guard = state.proxied.swap_lock.lock().await;
        promote_tunnel(state, &retired, current.as_ref(), final_name).await?;
        if let Some(ref cur) = current {
            let _ = move_engine::remove_original(state, cur, &retired, None, "", None, false).await;
        }
    }
    Ok(())
}

/// After a failed deploy, restore the retired tunnel back to `final_name` and drop empty `tunnel` (`_restore_retired`).
pub async fn restore_retired(state: &WorkerState, retired: &Value, tunnel: &Value) {
    let rname = name_of(retired);
    let final_name = rname.strip_suffix(RETIRED_SUFFIX).unwrap_or(&rname);
    let _swap_guard = state.proxied.swap_lock.lock().await;
    drop_if_empty(state, Some(tunnel)).await;
    if final_name != rname
        && matches!(sidecar::get_container(state, final_name).await, Ok(None))
        && let Err(err) = state
            .docker
            .rename_container(id_of(retired), final_name)
            .await
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not give {final_name} its name back after a failed deploy: {}",
            redact::redact(&err.to_string(), &[])
        );
    }
}

/// Undo a tunnel change whose staged tunnel never proved its exit while `current` runs (`_undo_staged`).
pub async fn undo_staged(
    state: &WorkerState,
    staged: &Value,
    current: &Value,
    why: &str,
) -> Result<Value, ProxyError> {
    let mut moved = Vec::new();
    if let Err(err) = move_engine::move_checked(
        state, staged, current, &mut moved, None, None, None, None, None,
    )
    .await
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.copies_could_not_move_back",
            json!({
                "why": why,
                "name": name_of(current),
                "exc": redact::redact(&err.message(), &[])
            }),
        )));
    }
    if move_engine::remove_original(state, staged, current, None, "", None, false)
        .await
        .map_err(|e| e.into_proxy_error())?
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: {why}; its copies moved back into {}",
            name_of(current)
        );
    }
    Ok(current.clone())
}

/// Finish a tunnel change a worker died in (`_finish_staged`). Caller holds `swap_lock`.
#[allow(clippy::too_many_arguments)]
pub async fn finish_staged(
    state: &WorkerState,
    staged: &Value,
    current: Option<&Value>,
    final_name: &str,
    target: Option<&StartApproval>,
    chosen: Option<&str>,
    keep: Option<&str>,
) -> Result<Value, FinishStagedError> {
    move_engine::require_no_moves(state, staged, current)
        .await
        .map_err(FinishStagedError::Proxy)?;
    let members = match current {
        Some(cur) => sidecar::members(state, cur)
            .await
            .map_err(|e| FinishStagedError::Proxy(ProxyError::Docker(e)))?,
        None => Vec::new(),
    };
    move_engine::check_move_targets(state, &members, target, chosen)
        .await
        .map_err(FinishStagedError::Proxy)?;

    if watchdog::tripped(state, Some(staged))
        .await
        .map_err(|e| FinishStagedError::Proxy(ProxyError::Docker(e)))?
    {
        if let Some(cur) = current
            && !replaced_before_use(cur)
        {
            watchdog::hold_others(state, staged, None)
                .await
                .map_err(FinishStagedError::Proxy)?;
            return undo_staged(
                state,
                staged,
                cur,
                &format!("The new tunnel of {final_name} tripped its watchdog"),
            )
            .await
            .map_err(FinishStagedError::Proxy);
        }
        watchdog::hold_others(state, staged, keep)
            .await
            .map_err(FinishStagedError::Proxy)?;
    }

    if replaced_before_use(staged) {
        return Err(FinishStagedError::Proxy(ProxyError::tunnel(t(
            "err.proxy_tunnel.replaced_once_runs_worker_s",
            json!({"name": name_of(staged), "final": final_name}),
        ))));
    }

    let was_running = status_of(staged) == "running";
    let before_start = started_at(staged).to_owned();
    let mut attempted_start = false;
    let ready_res: Result<(), ProxyError> = async {
        if !was_running {
            gate::gate_up(state, staged, false, None, None).await?;
            attempted_start = true;
            state.docker.start_container(id_of(staged)).await?;
            crate::lan_fence::tunnel_started(state).await;
        }
        sidecar::ready_with_gate(state, staged).await?;
        Ok(())
    }
    .await;

    if ready_res.is_err() {
        let mut staged_trip = false;
        if gate::is_isolated(Some(staged)) && (was_running || attempted_start) {
            match state.docker.inspect_container(id_of(staged)).await {
                Ok(re) => {
                    let started = was_running
                        || LIVE_STATES.contains(&status_of(&re))
                        || started_at(&re) != before_start;
                    if started {
                        staged_trip = watchdog::trip_seen(state, Some(&re), false, true, None)
                            .await
                            != Some(false);
                    }
                }
                Err(_) => staged_trip = true,
            }
        }
        let _ = state
            .docker
            .stop_container(id_of(staged), Some(SIDECAR_STOP_SECONDS))
            .await;
        if let Ok(re) = state.docker.inspect_container(id_of(staged)).await {
            if gate::is_isolated(Some(&re))
                && (was_running || (attempted_start && started_at(&re) != before_start))
            {
                staged_trip |= watchdog::exited_killed(Some(&re));
            }
            if !LIVE_STATES.contains(&status_of(&re)) {
                let _ = gate::stop_gate(state, &re, false).await;
            }
        }
        let why = if was_running {
            "runs but has no exit"
        } else {
            "could not start"
        };
        let tripped_staged = if staged_trip {
            true
        } else {
            watchdog::tripped(state, Some(staged))
                .await
                .map_err(|err| FinishStagedError::Proxy(ProxyError::Docker(err)))?
        };
        if tripped_staged {
            let _ = watchdog::hold_others(state, staged, None).await;
        }
        if current.is_none() || current.is_some_and(replaced_before_use) {
            return Err(FinishStagedError::Unusable(t(
                "err.proxy_tunnel.staged_tunnel_unusable",
                json!({"final": final_name}),
            )));
        }
        return undo_staged(
            state,
            staged,
            current.unwrap(),
            &format!("The new tunnel of {final_name} {why}"),
        )
        .await
        .map_err(FinishStagedError::Proxy);
    }

    let Some(ready_run) = sidecar::ready_run(state, id_of(staged), true).await else {
        return Err(FinishStagedError::Proxy(ProxyError::tunnel(t(
            "err.proxy_tunnel.not_started_tunnel_not_ready",
            json!({"name": name_of(staged)}),
        ))));
    };
    promote_tunnel(state, staged, current, final_name)
        .await
        .map_err(FinishStagedError::Proxy)?;

    if let Some(cur) = current {
        if !sidecar::same_run(state, id_of(staged), &ready_run).await {
            return Err(FinishStagedError::Proxy(ProxyError::tunnel(t(
                "err.proxy_tunnel.not_started_tunnel_not_ready",
                json!({"name": name_of(staged)}),
            ))));
        }
        let mut live_gate_id: Option<String> = None;
        let trip = match async {
            let g_before = gate::gate_of(state, cur).await?;
            let mut t_flag = watchdog::exited_tripped(g_before.as_ref())
                || watchdog::exited_killed(g_before.as_ref());
            if let Some(ref g) = g_before
                && !matches!(status_of(g), "created" | "exited" | "dead")
            {
                live_gate_id = Some(id_of(g).to_owned());
            }
            state
                .docker
                .stop_container(id_of(cur), Some(SIDECAR_STOP_SECONDS))
                .await?;
            let cur_after = state.docker.inspect_container(id_of(cur)).await?;
            let g_after = gate::gate_of(state, &cur_after).await?;
            t_flag = t_flag
                || watchdog::exited_tripped(Some(&cur_after))
                || watchdog::exited_tripped(g_after.as_ref())
                || watchdog::exited_killed(Some(&cur_after))
                || watchdog::exited_killed(g_after.as_ref())
                || (live_gate_id.is_some()
                    && g_after.as_ref().map(id_of) != live_gate_id.as_deref());
            if let Some(ref g) = g_after
                && matches!(status_of(g), "created" | "exited" | "dead")
                && !t_flag
            {
                live_gate_id = None;
            }
            Ok::<bool, DockerError>(t_flag)
        }
        .await
        {
            Ok(flag) => flag,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not stop or read {}: {}",
                    name_of(cur),
                    redact::redact(&err.to_string(), &[])
                );
                true
            }
        };
        if trip {
            watchdog::hold_others(state, cur, keep)
                .await
                .map_err(FinishStagedError::Proxy)?;
        }
        let mut moved = Vec::new();
        move_engine::move_checked(
            state,
            cur,
            staged,
            &mut moved,
            chosen,
            target,
            chosen,
            None,
            live_gate_id.as_deref(),
        )
        .await
        .map_err(FinishStagedError::Proxy)?;
        move_engine::remove_original(state, cur, staged, None, "", None, false)
            .await
            .map_err(|e| FinishStagedError::Proxy(e.into_proxy_error()))?;
    }

    Ok(state
        .docker
        .inspect_container(id_of(staged))
        .await
        .unwrap_or_else(|_| staged.clone()))
}

/// Ensure the proxy's shared/routed/isolated tunnel is running on the given settings and ready (`_ensure_tunnel`).
pub async fn ensure_tunnel(
    state: &WorkerState,
    proxy_id: i64,
    proxy: Option<&Map<String, Value>>,
    own_ip: Option<&str>,
    opts: EnsureTunnelOpts<'_>,
) -> Result<(Value, Value), ProxyError> {
    let label = shared_label(proxy_id, opts.slug);
    let (mut files, secrets) = tunnel_settings(state, proxy, own_ip, &label, opts.files).await?;
    let image = super::resolve_tunnel_image(state)?;
    let final_name = shared_tunnel_name(proxy_id, opts.slug);
    let staged_name = format!("{final_name}{STAGED_SUFFIX}");

    recover_tunnel_promotion(state, proxy_id, opts.slug, &final_name).await?;
    reclaim_retired(state, proxy_id, opts.slug, &final_name, None).await?;

    let mut current = sidecar::get_container(state, &final_name).await?;
    if let Some(ref cur) = current
        && !is_tunnel_for(Some(cur), proxy_id, opts.slug)
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.container_named_cashpilot_did_not",
            json!({"final": final_name}),
        )));
    }

    let isolated = opts.isolated.unwrap_or_else(|| {
        if let Some(ref cur) = current {
            gate::is_isolated(Some(cur))
        } else {
            opts.slug.is_some_and(|s| s.ends_with(ISOLATED_SUFFIX))
        }
    });

    let mut leftover = sidecar::get_container(state, &staged_name).await?;
    if let Some(ref cur) = current {
        move_engine::require_no_moves(state, cur, leftover.as_ref()).await?;
    }

    let mut staged_original: Option<Value> = None;
    if let Some(ref lo) = leftover
        && is_tunnel_for(Some(lo), proxy_id, opts.slug)
        && age_seconds(lo) >= STAGED_STALE_SECONDS as f64
        && !sidecar::members(state, lo).await?.is_empty()
    {
        if opts.expected_container.is_some() {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.wait_worker_recover_previous_tunnel",
                json!({}),
            )));
        }
        if replaced_before_use(lo) {
            move_engine::require_no_moves(state, lo, current.as_ref()).await?;
            let lo_members = sidecar::members(state, lo).await?;
            move_engine::check_move_targets(state, &lo_members, opts.move_target, opts.starting)
                .await?;
            staged_original = Some(lo.clone());
        } else {
            let finish_res = {
                let _swap_guard = state.proxied.swap_lock.lock().await;
                finish_staged(
                    state,
                    lo,
                    current.as_ref(),
                    &final_name,
                    opts.move_target,
                    opts.starting,
                    opts.starting,
                )
                .await
            };
            match finish_res {
                Ok(new_cur) => {
                    current = Some(new_cur);
                    leftover = sidecar::get_container(state, &staged_name).await?;
                    if let Some(ref lo2) = leftover
                        && !sidecar::members(state, lo2).await?.is_empty()
                    {
                        staged_original = Some(lo2.clone());
                    }
                }
                Err(FinishStagedError::Unusable(_)) => {
                    let lo_members = sidecar::members(state, lo).await?;
                    move_engine::check_move_targets(
                        state,
                        &lo_members,
                        opts.move_target,
                        opts.starting,
                    )
                    .await?;
                    staged_original = Some(lo.clone());
                }
                Err(FinishStagedError::Proxy(err)) => return Err(err),
            }
        }
    }

    let tripped_before = watchdog::tripped(state, current.as_ref()).await?;
    if let Some(cap) = opts.cap_copy
        && tripped_before
    {
        if let Some(ref cur) = current {
            watchdog::hold_others(state, cur, None).await?;
        }
        return Err(ProxyError::TunnelTripped {
            message: format!("{cap}: {}", t("fleet.copy.tripped", json!({}))),
        });
    }
    watchdog::hold_others_if_tripped(state, current.as_ref(), opts.starting).await?;

    let mut broken = false;
    if let Some(ref cur) = current
        && staged_original
            .as_ref()
            .is_none_or(|s| !replaced_before_use(s))
        && !replaced_before_use(cur)
        && (image_of(cur) == image || !opts.upgrade)
        && gate::is_isolated(Some(cur)) == isolated
    {
        match in_place(
            state,
            cur,
            proxy,
            own_ip,
            files.clone(),
            secrets.clone(),
            opts.deadline,
            opts.starting,
            opts.cap_copy,
        )
        .await
        {
            Ok(pair) => return Ok(pair),
            Err(InPlaceError::Broken(why)) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: The tunnel of proxy {proxy_id} cannot start in place ({why}); replacing it"
                );
                broken = true;
            }
            Err(InPlaceError::Proxy(err)) => return Err(err),
        }
    } else if let Some(ref cur) = current {
        refuse_foreign_retired_name(state, cur, &final_name, opts.keep, proxy_id, opts.slug)
            .await?;
    }

    if let Some(ref cur) = current {
        let members = sidecar::members(state, cur).await?;
        if opts.keep.is_none()
            || members
                .iter()
                .any(|m| Some(name_of(m).as_str()) != opts.keep)
        {
            for member in &members {
                if !watchdog::is_committed_leftover_sync(state, member) {
                    move_engine::refuse_unmovable(state, member, isolated)?;
                }
            }
            if opts.expected_container.is_none() {
                move_engine::check_move_targets(state, &members, opts.move_target, opts.starting)
                    .await?;
            }
        }
        files = carry_own_ip(state, cur, files, true, broken).await?;
    }
    if let Some(ref st_orig) = staged_original {
        files = carry_own_ip(state, st_orig, files, true, false).await?;
    }

    if let Some(ref st_orig) = staged_original {
        let backup = replacement_backup_name(&final_name, st_orig);
        state
            .docker
            .rename_container(id_of(st_orig), &backup)
            .await?;
    } else if let Some(lo) = sidecar::get_container(state, &staged_name).await? {
        if !is_tunnel_for(Some(&lo), proxy_id, opts.slug) {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.container_named_cashpilot_did_not",
                json!({"final": staged_name}),
            )));
        }
        let age = age_seconds(&lo);
        if age < STAGED_STALE_SECONDS as f64 {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.another_change_proxy_s_tunnel",
                json!({"leftover": age as i64}),
            )));
        }
        let _ = sidecar::remove_quietly(state, &lo, SIDECAR_STOP_SECONDS, true, true).await;
    }

    let (new_tunnel, exit_info) = match sidecar::start_sidecar(
        state,
        &staged_name,
        SHARED_SLUG,
        Some(proxy_id),
        proxy,
        own_ip,
        Some(&hostname_for(&final_name)),
        Some(&label),
        Some(files),
        opts.slug,
        opts.deadline,
        isolated,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            restore_tunnel_name(state, staged_original.as_ref(), &staged_name).await;
            return Err(err.redact_with(&secrets));
        }
    };

    let mut retired = false;
    let swap_res: Result<(), ProxyError> = {
        let _swap_guard = state.proxied.swap_lock.lock().await;
        async {
            if let Some(ref cur) = current {
                let cur_now = state
                    .docker
                    .inspect_container(id_of(cur))
                    .await
                    .unwrap_or_else(|_| cur.clone());
                if !tripped_before && watchdog::tripped(state, Some(&cur_now)).await? {
                    watchdog::hold_others(state, &cur_now, opts.starting).await?;
                }
                let members = sidecar::members(state, &cur_now).await?;
                if let Some(exp) = opts.expected_container
                    && members.iter().any(|m| id_of(m) != exp)
                {
                    return Err(ProxyError::tunnel(t(
                        "err.proxy_tunnel.deploy_cannot_replace_other_containers",
                        json!({}),
                    )));
                }
                if keep_aside(
                    state,
                    &cur_now,
                    &new_tunnel,
                    &final_name,
                    opts.keep,
                    proxy_id,
                    opts.slug,
                )
                .await?
                {
                    retired = true;
                    let retired_name = format!("{final_name}{RETIRED_SUFFIX}");
                    state
                        .docker
                        .rename_container(id_of(&cur_now), &retired_name)
                        .await?;
                    state
                        .docker
                        .rename_container(id_of(&new_tunnel), &final_name)
                        .await?;
                } else {
                    if opts.expected_container.is_some() && !members.is_empty() {
                        return Err(ProxyError::tunnel(t(
                            "err.proxy_tunnel.could_not_keep_approved_container",
                            json!({}),
                        )));
                    }
                    retired = true;
                    promote_tunnel(state, &new_tunnel, Some(&cur_now), &final_name).await?;
                    let mut from_current = Vec::new();
                    move_engine::move_checked(
                        state,
                        &cur_now,
                        &new_tunnel,
                        &mut from_current,
                        opts.starting,
                        opts.move_target,
                        opts.starting,
                        None,
                        None,
                    )
                    .await?;
                    move_engine::remove_original(
                        state,
                        &cur_now,
                        &new_tunnel,
                        None,
                        "",
                        None,
                        false,
                    )
                    .await
                    .map_err(|e| e.into_proxy_error())?;
                }
            } else {
                state
                    .docker
                    .rename_container(id_of(&new_tunnel), &final_name)
                    .await?;
            }

            if let Some(ref st_orig) = staged_original {
                watchdog::hold_others_if_tripped(state, Some(st_orig), opts.starting).await?;
                let mut from_staged = Vec::new();
                move_engine::move_checked(
                    state,
                    st_orig,
                    &new_tunnel,
                    &mut from_staged,
                    opts.starting,
                    opts.move_target,
                    opts.starting,
                    None,
                    None,
                )
                .await?;
                move_engine::remove_original(state, st_orig, &new_tunnel, None, "", None, false)
                    .await
                    .map_err(|e| e.into_proxy_error())?;
            }
            Ok(())
        }
        .await
    };

    if let Err(err) = swap_res {
        let new_now = state
            .docker
            .inspect_container(id_of(&new_tunnel))
            .await
            .unwrap_or_else(|_| new_tunnel.clone());
        let promo_pending = name_of(&new_now) == staged_name
            && markers::promotion_pending(&state.data_dir, &final_name);
        let new_empty = sidecar::members(state, &new_now)
            .await
            .map(|m| m.is_empty())
            .unwrap_or(false);
        if !promo_pending && new_empty {
            let _ =
                sidecar::remove_quietly(state, &new_now, SIDECAR_STOP_SECONDS, true, true).await;
        }
        if retired {
            restore_tunnel_name(state, current.as_ref(), &final_name).await;
        }
        restore_tunnel_name(state, staged_original.as_ref(), &staged_name).await;
        return Err(err.redact_with(&secrets));
    }

    let final_tunnel = state
        .docker
        .inspect_container(id_of(&new_tunnel))
        .await
        .unwrap_or(new_tunnel);
    Ok((final_tunnel, exit_info))
}
