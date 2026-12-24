//! Legacy per-copy tunnel migration into shared/routed tunnels (`migrate_legacy`,
//! `_migrate_proxy`, `_migrate_into`, `_retire_stopped_legacy`).

use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, Instant};

use cashpilot_tunnel_spec::{
    ISOLATED_SUFFIX, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, ROLE_TUNNEL,
    SECRET_KEYS, SHARED_SLUG, TEST_SLUG, earner_name, redact, shared_label, shared_tunnel_name,
    ts_hostname, tunnel_name, with_digest,
};
use serde_json::Value;

use crate::guards::{id_of, label, name_of, status_of};
use crate::state::WorkerState;

use super::markers;
use super::move_engine;
use super::ops::routed_here;
use super::sidecar::{
    self, LIVE_STATES, is_earner, is_ours, is_tunnel, is_tunnel_for, own_key, started_at,
    tunnel_id_of,
};
use super::tunnel_mgr::{self, EnsureTunnelOpts};
use super::{ProxyError, REPLACE_PULL_SECONDS, STAGED_SUFFIX};

/// Read every settings file except `settings` from `container` (`_read_all_files`).
pub async fn read_all_files(
    state: &WorkerState,
    container: &Value,
) -> Result<BTreeMap<String, String>, ProxyError> {
    let cid = id_of(container);
    let mut out = BTreeMap::new();
    for key in SECRET_KEYS {
        if key == "settings" {
            continue;
        }
        let val = sidecar::read_secret_file_or_raise(state, cid, key)
            .await?
            .unwrap_or_default();
        out.insert(key.to_owned(), val);
    }
    Ok(out)
}

/// Destination shared/routed tunnel name for a legacy tunnel (`_legacy_destination_name`).
pub fn legacy_destination_name(
    state: &WorkerState,
    tunnel: &Value,
    proxy_id: i64,
) -> Result<String, ProxyError> {
    let slug = label(tunnel, LABEL_SERVICE).unwrap_or("");
    let key = if !slug.is_empty() && routed_here(state, slug, proxy_id)? {
        Some(slug)
    } else {
        None
    };
    Ok(shared_tunnel_name(proxy_id, key))
}

/// Move legacy per-copy tunnels into shared/routed tunnels (`migrate_legacy`).
pub async fn migrate_legacy(state: &WorkerState) -> Vec<String> {
    let all = match state.docker.list_containers(true).await {
        Ok(list) => list,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list containers for legacy tunnel migration: {}",
                redact::redact(&err.to_string(), &[])
            );
            return Vec::new();
        }
    };
    let mut legacy: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    for item in all {
        if label(&item, LABEL_MANAGED) != Some("true")
            || label(&item, LABEL_ROLE) != Some(ROLE_TUNNEL)
        {
            continue;
        }
        let Some(pid) = label(&item, LABEL_PROXY).and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let slug = label(&item, LABEL_SERVICE).unwrap_or("");
        if name_of(&item).ends_with(STAGED_SUFFIX)
            || slug == SHARED_SLUG
            || slug == TEST_SLUG
            || !is_tunnel(Some(&item), None)
        {
            continue;
        }
        if let Ok(inspected) = state.docker.inspect_container(id_of(&item)).await {
            legacy.entry(pid).or_default().push(inspected);
        }
    }

    let mut moved = Vec::new();
    for (proxy_id, tunnels) in legacy {
        let lock = state.proxied.proxy_lock(proxy_id);
        let _guard = lock.lock().await;
        let deadline = Instant::now() + Duration::from_secs(REPLACE_PULL_SECONDS);
        match migrate_proxy(state, proxy_id, &tunnels, Some(deadline), None, false).await {
            Ok(m) => moved.extend(m),
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not move the copies of proxy {proxy_id} into one tunnel: {}",
                    redact::redact(&err.message(), &[])
                );
            }
        }
    }
    moved
}

/// Move the legacy pairs `tunnels` of `proxy_id` into shared or routed tunnels (`_migrate_proxy`).
pub async fn migrate_proxy(
    state: &WorkerState,
    proxy_id: i64,
    tunnels: &[Value],
    deadline: Option<Instant>,
    chosen: Option<&str>,
    cap: bool,
) -> Result<Vec<String>, ProxyError> {
    let mut groups: BTreeMap<Option<String>, Vec<Value>> = BTreeMap::new();
    for tunnel in tunnels {
        let slug = label(tunnel, LABEL_SERVICE).unwrap_or("");
        let key = if !slug.is_empty() && routed_here(state, slug, proxy_id)? {
            Some(slug.to_owned())
        } else {
            None
        };
        groups.entry(key).or_default().push(tunnel.clone());
    }
    let mut moved = Vec::new();
    for (key, group) in groups {
        let m = migrate_into(
            state,
            proxy_id,
            &group,
            key.as_deref(),
            deadline,
            chosen,
            cap,
        )
        .await?;
        moved.extend(m);
    }
    Ok(moved)
}

/// Move legacy pairs `tunnels` into one destination tunnel (`_migrate_into`).
pub async fn migrate_into(
    state: &WorkerState,
    proxy_id: i64,
    tunnels: &[Value],
    key: Option<&str>,
    deadline: Option<Instant>,
    chosen: Option<&str>,
    cap: bool,
) -> Result<Vec<String>, ProxyError> {
    for tunnel in tunnels {
        for member in sidecar::members(state, tunnel).await? {
            move_engine::move_expected(state, &member, None).await?;
        }
    }
    let final_name = shared_tunnel_name(proxy_id, key);
    let current = sidecar::get_container(state, &final_name).await?;
    let mut sources: Vec<Value> = Vec::new();
    for t_c in tunnels {
        if status_of(t_c) == "running" && sidecar::read_exit(state, t_c, true).await.is_some() {
            sources.push(t_c.clone());
        }
    }

    let mut ready: Option<(Value, Value)> = None;
    if let Some(ref cur) = current
        && is_tunnel_for(Some(cur), proxy_id, key)
    {
        let exit_cur = if status_of(cur) == "running" {
            sidecar::read_exit(state, cur, true).await
        } else {
            None
        };
        let proven = exit_cur.is_some();
        if tunnel_mgr::replaced_before_use(cur) && (proven || sources.is_empty()) {
            if !super::status::settled(state, cur, false).await {
                return Ok(Vec::new());
            }
            ready =
                Some(super::status::replace_restarting(state, cur, deadline, None, None).await?);
        } else if !tunnel_mgr::replaced_before_use(cur)
            && let Some(exit_info) = exit_cur
        {
            ready = Some((cur.clone(), exit_info));
        }
    }

    if ready.is_none() {
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        sources.sort_by(|a, b| started_at(b).cmp(started_at(a)));
        let mut files = read_all_files(state, &sources[0]).await?;
        if files.get("kind").map(String::as_str) == Some("tailscale") {
            files.insert("hostname".into(), ts_hostname(&shared_label(proxy_id, key)));
        }
        files = with_digest(&files);
        let own_ip = files.get("own_ip").filter(|s| !s.is_empty()).cloned();
        ready = Some(
            tunnel_mgr::ensure_tunnel(
                state,
                proxy_id,
                None,
                own_ip.as_deref(),
                EnsureTunnelOpts {
                    files: Some(files),
                    upgrade: false,
                    slug: key,
                    deadline,
                    keep: None,
                    expected_container: None,
                    move_target: None,
                    isolated: None,
                    starting: None,
                    cap_copy: None,
                },
            )
            .await?,
        );
    }

    let (shared, _) = ready.unwrap();
    let mut moved = Vec::new();
    for tunnel in tunnels {
        let Ok(reloaded) = state.docker.inspect_container(id_of(tunnel)).await else {
            continue;
        };
        let was_up = LIVE_STATES.contains(&status_of(&reloaded));
        let failed = reloaded
            .get("State")
            .and_then(|s| s.get("Error"))
            .and_then(Value::as_str)
            .is_some_and(|e| !e.is_empty());
        if !was_up && !failed {
            retire_stopped_legacy(state, &reloaded, proxy_id).await;
            continue;
        }
        let _swap_guard = state.proxied.swap_lock.lock().await;
        let mut copies = Vec::new();
        let res = move_engine::move_checked(
            state,
            &reloaded,
            &shared,
            &mut copies,
            if cap { None } else { chosen },
            None,
            chosen,
            if cap { chosen } else { None },
            None,
        )
        .await;
        moved.extend(copies);
        res?;
        move_engine::remove_original(state, &reloaded, &shared, None, "", None, false)
            .await
            .map_err(|e| e.into_proxy_error())?;
    }
    Ok(moved)
}

/// Retry retiring a stopped legacy tunnel whose copy already moved (`_retire_stopped_legacy`).
pub async fn retire_stopped_legacy(state: &WorkerState, original: &Value, proxy_id: i64) -> bool {
    let slug = label(original, LABEL_SERVICE).unwrap_or("");
    if slug.is_empty()
        || status_of(original) != "exited"
        || name_of(original) != tunnel_name(slug, proxy_id)
    {
        return false;
    }
    let cname = earner_name(slug, proxy_id);
    let Ok(Some(clone)) = sidecar::get_container(state, &cname).await else {
        return false;
    };
    let tid = tunnel_id_of(&clone);
    if !is_earner(Some(&clone))
        || !is_ours(Some(&clone), slug, proxy_id)
        || tid.is_empty()
        || tid == id_of(original)
        || markers::recorded_containers(&state.data_dir)
            .get(&cname)
            .map(String::as_str)
            != Some(id_of(&clone))
        || markers::recorded_failed(&state.data_dir, &cname, id_of(&clone)).unwrap_or(true)
    {
        return false;
    }
    if move_engine::require_settled_move(state, &cname)
        .await
        .is_err()
    {
        return false;
    }
    let Ok(Some(successor)) = sidecar::get_container(state, tid).await else {
        return false;
    };
    let key = own_key(Some(&successor));
    let iso_key = format!("{slug}{ISOLATED_SUFFIX}");
    let valid_key = key.is_none() || key == Some(slug) || key == Some(iso_key.as_str());
    if !is_tunnel_for(Some(&successor), proxy_id, key)
        || !valid_key
        || name_of(&successor) != shared_tunnel_name(proxy_id, key)
        || sidecar::ready_run(state, id_of(&successor), true)
            .await
            .is_none()
        || !sidecar::members(state, original)
            .await
            .map(|m| m.is_empty())
            .unwrap_or(false)
    {
        return false;
    }
    move_engine::remove_original(state, original, &successor, None, "", None, false)
        .await
        .unwrap_or(false)
}
