//! Full container status collector for worker heartbeats (`app/orchestrator.py:get_status`).
//!
//! Collects both CashPilot-managed (labeled) containers and externally deployed
//! containers matched by catalog image, inspects each for full metadata
//! (`Created` ISO timestamp, `runtime`, `network`, `_stop_facts`, `_shape_entry`,
//! `_state_id_entry`, `_fatal_entry`, `_advertised_address`, `_held_entries`,
//! `identity_digest`), and fetches CPU/memory/network stats concurrently
//! (bounded concurrency 8). Unreadable metrics are `null`, never `0`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::http::Method;
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use chrono::DateTime;
use regex::RegexBuilder;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::{
    guards::{self, is_proxied, label, name_of},
    identity,
    state::{LABEL_CATEGORY, LABEL_DEPLOYED_BY, LABEL_INSTANCE, LABEL_SERVICE, WorkerState},
};

const STATS_CONCURRENCY: usize = 8;
const STATS_TIMEOUT: Duration = Duration::from_secs(10);
const LABEL_RESTORE: &str = "cashpilot.restore";
const LABEL_STATE_CREATED: &str = "cashpilot.state-created";
const FATAL_LOG_LINES: usize = 20;
const FATAL_LOG_CHARS: usize = 4096;
const FATAL_PROVEN_AFTER_S: f64 = 120.0;

#[derive(Debug, Clone, Default)]
pub(crate) struct ContainerStats {
    pub(crate) cpu_percent: Option<f64>,
    pub(crate) memory_mb: Option<f64>,
    pub(crate) net_rx_bytes: Option<u64>,
    pub(crate) net_tx_bytes: Option<u64>,
}

fn is_docker_read_failure(err: &DockerError) -> bool {
    matches!(
        err,
        DockerError::Connect(_)
            | DockerError::Timeout
            | DockerError::Protocol(_)
            | DockerError::InvalidEndpoint(_)
    )
}

/// Build a map from Docker image reference / repository to catalog service slug
/// (`orchestrator._build_image_slug_map`).
pub fn build_image_slug_map(state: &WorkerState) -> HashMap<String, String> {
    let mut mapping = HashMap::new();
    for svc in state.catalog.services() {
        let slug = svc.slug();
        let Some(image) = svc
            .data()
            .get("docker")
            .and_then(|d| d.get("image"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        mapping.insert(image.to_owned(), slug.to_owned());
        mapping
            .entry(image_repository(image).to_owned())
            .or_insert_with(|| slug.to_owned());
        if let Some((repo, _)) = image.split_once('@') {
            mapping.insert(repo.to_owned(), slug.to_owned());
        } else if !image.contains(':') {
            mapping.insert(format!("{image}:latest"), slug.to_owned());
        }
    }
    mapping
}

fn image_repository(image_name: &str) -> &str {
    let without_digest = image_name.split('@').next().unwrap_or(image_name);
    match without_digest.rfind(':') {
        Some(colon) if Some(colon) > without_digest.rfind('/') => &without_digest[..colon],
        _ => without_digest,
    }
}

/// Resolve an image reference the way 3.x `orchestrator._image_ref` does:
/// returns an empty string when `created_from` has no `@sha256:` and the image
/// carries neither `RepoTags` nor `RepoDigests`.
fn image_ref(inspected: &Value, image_info: Option<&Value>) -> String {
    let created_from = inspected
        .pointer("/Config/Image")
        .and_then(Value::as_str)
        .unwrap_or("");
    if created_from.contains("@sha256:") {
        return created_from.to_owned();
    }
    if let Some(img) = image_info {
        let tags: Vec<&str> = img
            .get("RepoTags")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !created_from.is_empty() && tags.contains(&created_from) {
            return created_from.to_owned();
        }
        if let Some(first) = tags.first() {
            return (*first).to_owned();
        }
        if let Some(first_digest) = img
            .get("RepoDigests")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
        {
            return first_digest.to_owned();
        }
    }
    String::new()
}

fn short_image_id(inspected: &Value) -> String {
    let img_id = inspected.get("Image").and_then(Value::as_str).unwrap_or("");
    if let Some(hex) = img_id.strip_prefix("sha256:") {
        let short: String = hex.chars().take(12).collect();
        format!("sha256:{short}")
    } else {
        img_id.chars().take(12).collect()
    }
}

fn managed_image_ref(inspected: &Value, image_info: Option<&Value>) -> String {
    let resolved = image_ref(inspected, image_info);
    if !resolved.is_empty() {
        return resolved;
    }
    if image_info.is_none()
        && let Some(created_from) = inspected
            .pointer("/Config/Image")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return created_from.to_owned();
    }
    short_image_id(inspected)
}

fn parse_stats_json(stats: &Value) -> ContainerStats {
    let cpu_total = stats
        .pointer("/cpu_stats/cpu_usage/total_usage")
        .and_then(Value::as_u64);
    let precpu_total = stats
        .pointer("/precpu_stats/cpu_usage/total_usage")
        .and_then(Value::as_u64);
    let sys_cpu = stats
        .pointer("/cpu_stats/system_cpu_usage")
        .and_then(Value::as_u64);
    let presys_cpu = stats
        .pointer("/precpu_stats/system_cpu_usage")
        .and_then(Value::as_u64);

    let cpu_percent = match (cpu_total, precpu_total, sys_cpu, presys_cpu) {
        (Some(ct), Some(pt), Some(sc), Some(ps)) => {
            let cpu_delta = ct.saturating_sub(pt) as f64;
            let sys_delta = sc.saturating_sub(ps) as f64;
            let num_cpus = stats
                .pointer("/cpu_stats/online_cpus")
                .and_then(Value::as_u64)
                .or_else(|| {
                    stats
                        .pointer("/cpu_stats/cpu_usage/percpu_usage")
                        .and_then(Value::as_array)
                        .map(|a| a.len() as u64)
                })
                .unwrap_or(1) as f64;
            let cpu = if sys_delta > 0.0 {
                (((cpu_delta / sys_delta) * num_cpus * 100.0) * 100.0).round() / 100.0
            } else {
                0.0
            };
            Some(cpu)
        }
        _ => None,
    };
    let memory_mb = stats
        .pointer("/memory_stats/usage")
        .and_then(Value::as_u64)
        .map(|u| ((u as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0);

    let (net_rx_bytes, net_tx_bytes) = match stats.get("networks").and_then(Value::as_object) {
        Some(nets) if !nets.is_empty() => {
            let mut rx = 0u64;
            let mut tx = 0u64;
            for iface in nets.values() {
                if let Some(obj) = iface.as_object() {
                    rx =
                        rx.saturating_add(obj.get("rx_bytes").and_then(Value::as_u64).unwrap_or(0));
                    tx =
                        tx.saturating_add(obj.get("tx_bytes").and_then(Value::as_u64).unwrap_or(0));
                }
            }
            (Some(rx), Some(tx))
        }
        _ => (None, None),
    };

    ContainerStats {
        cpu_percent,
        memory_mb,
        net_rx_bytes,
        net_tx_bytes,
    }
}

pub(crate) async fn collect_stats_one(
    state: &WorkerState,
    id: &str,
    status: &str,
) -> ContainerStats {
    if !matches!(status, "running" | "paused") {
        return ContainerStats::default();
    }
    let path = format!("/containers/{id}/stats?stream=false");
    let Ok(resp) = state
        .docker
        .request_with_timeout(Method::GET, &path, None, STATS_TIMEOUT)
        .await
    else {
        return ContainerStats::default();
    };
    if resp.status != 200 {
        return ContainerStats::default();
    }
    let Ok(val) = resp.json() else {
        return ContainerStats::default();
    };
    parse_stats_json(&val)
}

pub(crate) async fn collect_stats_bulk(
    state: &Arc<WorkerState>,
    targets: &[(String, String)],
) -> HashMap<String, ContainerStats> {
    if targets.is_empty() {
        return HashMap::new();
    }
    let sem = Arc::new(Semaphore::new(STATS_CONCURRENCY));
    let mut handles = Vec::with_capacity(targets.len());
    for (id, status) in targets {
        let permit = sem.clone().acquire_owned().await;
        let state_bg = state.clone();
        let id_bg = id.clone();
        let status_bg = status.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit;
            let stats = collect_stats_one(&state_bg, &id_bg, &status_bg).await;
            (id_bg, stats)
        }));
    }
    let mut out = HashMap::with_capacity(targets.len());
    for handle in handles {
        if let Ok((id, stats)) = handle.await {
            out.insert(id, stats);
        }
    }
    out
}

fn stop_facts(inspected: &Value, status: &str, entry: &mut Map<String, Value>) {
    if !matches!(status, "exited" | "dead") {
        return;
    }
    if let Some(finished) = inspected
        .pointer("/State/FinishedAt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.starts_with("0001-"))
    {
        entry.insert("finished_at".into(), json!(finished));
    }
    if let Some(code) = inspected.pointer("/State/ExitCode").and_then(Value::as_i64) {
        entry.insert("exit_code".into(), json!(code));
    }
    if let Some(policy_obj) = inspected
        .pointer("/HostConfig/RestartPolicy")
        .and_then(Value::as_object)
    {
        let name = policy_obj
            .get("Name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("no");
        entry.insert("restart_policy".into(), json!(name));
    }
}

fn shape_entry(
    inspected: &Value,
    deployed_by: &str,
    drift_warnings_enabled: bool,
    service: Option<&Value>,
) -> Option<Value> {
    if !drift_warnings_enabled || !matches!(deployed_by, "worker" | "direct") {
        return None;
    }
    let config = inspected.get("Config").and_then(Value::as_object);
    let host = inspected.get("HostConfig").and_then(Value::as_object);

    let image = config
        .and_then(|c| c.get("Image"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let cap_add: Vec<String> = host
        .and_then(|h| h.get("CapAdd"))
        .and_then(Value::as_array)
        .map(|arr| {
            let set: BTreeSet<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|c| {
                    let upper = c.to_ascii_uppercase();
                    upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
                })
                .collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();
    let privileged = host
        .and_then(|h| h.get("Privileged"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let network_mode = host
        .and_then(|h| h.get("NetworkMode"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let devices: Vec<String> = host
        .and_then(|h| h.get("Devices"))
        .and_then(Value::as_array)
        .map(|arr| {
            let set: BTreeSet<String> = arr
                .iter()
                .filter_map(|d| d.get("PathInContainer").and_then(Value::as_str))
                .map(|p| p.trim_end_matches('/').to_owned())
                .filter(|p| !p.is_empty())
                .collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();
    let ports: Vec<String> = host
        .and_then(|h| h.get("PortBindings"))
        .and_then(Value::as_object)
        .map(|m| {
            let set: BTreeSet<String> = m.keys().cloned().collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();
    let mounts: Vec<String> = inspected
        .get("Mounts")
        .and_then(Value::as_array)
        .map(|arr| {
            let set: BTreeSet<String> = arr
                .iter()
                .filter_map(|m| m.get("Destination").and_then(Value::as_str))
                .map(|p| p.trim_end_matches('/').to_owned())
                .filter(|p| !p.is_empty())
                .collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();
    let mut env_key_set: BTreeSet<String> = config
        .and_then(|c| c.get("Env"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|item| item.split('=').next().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut entrypoint: Option<Vec<String>> = config
        .and_then(|c| c.get("Entrypoint"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        });
    let secrets_file = crate::secret_env::is_shimmed(inspected);
    if secrets_file {
        let (logical_ep, in_file) = crate::secret_env::logical_view(inspected);
        entrypoint = logical_ep;
        env_key_set.extend(in_file);
    }
    let secrets_in_config = crate::secret_env::in_config(inspected, service);
    let env_keys: Vec<String> = env_key_set.into_iter().collect();
    let restart_policy = host
        .and_then(|h| h.get("RestartPolicy"))
        .and_then(|rp| rp.get("Name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("no");
    let gpu: Vec<String> = host
        .and_then(|h| h.get("DeviceRequests"))
        .and_then(Value::as_array)
        .map(|arr| {
            let set: BTreeSet<String> = arr
                .iter()
                .filter_map(|r| r.get("Driver").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            set.into_iter().collect()
        })
        .unwrap_or_default();

    Some(json!({
        "image": image,
        "cap_add": cap_add,
        "privileged": privileged,
        "network_mode": network_mode,
        "devices": devices,
        "ports": ports,
        "mounts": mounts,
        "env_keys": env_keys,
        "entrypoint": entrypoint,
        "secrets_file": secrets_file,
        "secrets_in_config": secrets_in_config,
        "restart_policy": restart_policy,
        "gpu": gpu,
    }))
}

async fn state_id_entry(state: &WorkerState, inspected: &Value, slug: &str) -> Option<String> {
    let svc = guards::service_data(state, slug)?;
    let critical = svc
        .get("docker")
        .and_then(|d| d.get("critical_volumes"))
        .and_then(Value::as_array)?;
    let mut targets: Vec<String> = critical
        .iter()
        .filter_map(|v| {
            v.as_str()
                .or_else(|| v.get("target").and_then(Value::as_str))
                .map(|s| s.trim_end_matches('/').to_owned())
        })
        .filter(|s| !s.is_empty())
        .collect();
    if targets.is_empty() {
        return None;
    }
    targets.sort();
    targets.dedup();

    let mut mounts_by_dest: HashMap<String, &Value> = HashMap::new();
    if let Some(mounts) = inspected.get("Mounts").and_then(Value::as_array) {
        for m in mounts {
            if let Some(dest) = m.get("Destination").and_then(Value::as_str) {
                mounts_by_dest.insert(dest.trim_end_matches('/').to_owned(), m);
            }
        }
    }

    let cid = inspected.get("Id").and_then(Value::as_str).unwrap_or("");
    let mut parts = Vec::with_capacity(targets.len());
    for target in targets {
        let Some(mount) = mounts_by_dest.get(&target) else {
            parts.push(format!("{target}|container|{cid}"));
            continue;
        };
        let kind = mount.get("Type").and_then(Value::as_str).unwrap_or("");
        if kind == "volume" {
            let name = mount.get("Name").and_then(Value::as_str).unwrap_or("");
            let vol = state.docker.inspect_volume(name).await.ok()?;
            let created = vol
                .pointer(&format!("/Labels/{LABEL_STATE_CREATED}"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| vol.get("CreatedAt").and_then(Value::as_str))
                .unwrap_or("");
            parts.push(format!("{target}|volume|{name}|{created}"));
        } else {
            let source = mount.get("Source").and_then(Value::as_str).unwrap_or("");
            parts.push(format!("{target}|{kind}|{source}"));
        }
    }
    let digest = hex::encode(Sha256::digest(parts.join("\n").as_bytes()));
    Some(digest[..16].to_owned())
}

fn advertised_address(state: &WorkerState, inspected: &Value, slug: &str) -> Option<String> {
    let svc = guards::service_data(state, slug)?;
    let docker_conf = svc.get("docker")?;
    let var = docker_conf
        .get("advertised_address_env")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    if let Some(declared_env) = docker_conf.get("env").and_then(Value::as_array) {
        for item in declared_env {
            if item.get("key").and_then(Value::as_str) == Some(var)
                && item.get("secret").and_then(Value::as_bool) == Some(true)
            {
                return None;
            }
        }
    }
    let prefix = format!("{var}=");
    let env_list = inspected.pointer("/Config/Env")?.as_array()?;
    for entry in env_list {
        if let Some(s) = entry.as_str()
            && let Some(val) = s.strip_prefix(&prefix)
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn docker_epoch(value: Option<&str>) -> Option<f64> {
    let s = value?;
    if s.len() < 19 || s.starts_with("0001-") {
        return None;
    }
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1e9))
}

async fn fatal_entry(
    state: &WorkerState,
    inspected: &Value,
    slug: &str,
    status: &str,
) -> Option<(String, String)> {
    if !matches!(status, "running" | "restarting" | "exited" | "dead") {
        return None;
    }
    let svc = guards::service_data(state, slug)?;
    let signals = svc
        .get("docker")
        .and_then(|d| d.get("health_signals"))
        .and_then(Value::as_array)?;
    let patterns: Vec<&str> = signals
        .iter()
        .filter(|s| s.get("state").and_then(Value::as_str) == Some("account_disabled"))
        .filter_map(|s| s.get("pattern").and_then(Value::as_str))
        .filter(|p| !p.is_empty())
        .collect();
    if patterns.is_empty() {
        return None;
    }
    let started = docker_epoch(
        inspected
            .pointer("/State/StartedAt")
            .and_then(Value::as_str),
    );
    let finished_str = inspected
        .pointer("/State/FinishedAt")
        .and_then(Value::as_str)?;
    docker_epoch(Some(finished_str))?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let mut query = format!("stdout=1&stderr=1&tail={FATAL_LOG_LINES}");
    if status == "running" {
        let s = started?;
        if now_secs - s >= FATAL_PROVEN_AFTER_S {
            return None;
        }
        query.push_str(&format!("&until={}", s as i64));
    } else if let Some(s) = started {
        query.push_str(&format!("&since={}", s as i64));
    }
    let cid = inspected.get("Id").and_then(Value::as_str).unwrap_or("");
    if cid.is_empty() {
        return None;
    }
    let resp = state
        .docker
        .request_with_timeout(
            Method::GET,
            &format!("/containers/{cid}/logs?{query}"),
            None,
            Duration::from_secs(5),
        )
        .await
        .ok()?;
    if resp.status != 200 {
        return None;
    }
    let text = String::from_utf8_lossy(&resp.body);
    let tail: String = text
        .chars()
        .rev()
        .take(FATAL_LOG_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    for pat in patterns {
        if let Ok(re) = RegexBuilder::new(pat).case_insensitive(true).build()
            && re.is_match(&tail)
        {
            return Some(("account_disabled".to_owned(), finished_str.to_owned()));
        }
    }
    None
}

fn held_entries(state: &WorkerState, container_name: &str, entry: &mut Map<String, Value>) {
    let iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((why, wired)) = iso.held_entry(container_name) {
        entry.insert("held".into(), json!(why));
        if let Some(reason) = wired {
            entry.insert("held_reason".into(), reason);
        }
    }
}

enum CachedImage {
    Found(Value),
    Failed,
}

async fn fetch_cached_image<'a>(
    state: &WorkerState,
    cache: &'a mut HashMap<String, CachedImage>,
    image_id: &str,
) -> Result<Option<&'a Value>, DockerError> {
    if !cache.contains_key(image_id) {
        match state.docker.inspect_image(image_id).await {
            Ok(val) => {
                cache.insert(image_id.to_owned(), CachedImage::Found(val));
            }
            Err(err) if is_docker_read_failure(&err) => {
                return Err(err);
            }
            Err(_) => {
                cache.insert(image_id.to_owned(), CachedImage::Failed);
            }
        }
    }
    Ok(match cache.get(image_id) {
        Some(CachedImage::Found(v)) => Some(v),
        _ => None,
    })
}

/// Maximum age of the in-memory status cache (`orchestrator.get_status_cached`, 600 s).
pub const STATUS_CACHE_MAX_AGE: Duration = Duration::from_secs(600);

/// Return cached container status when fresh and non-empty, otherwise fall back to
/// `collect_status_light` (full managed + external listing without stats, matching
/// `orchestrator.get_status_cached`).
pub async fn get_status_cached(state: &Arc<WorkerState>) -> Vec<Value> {
    {
        let cache = state.status_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, rows)) = cache.as_ref()
            && !rows.is_empty()
            && at.elapsed() < STATUS_CACHE_MAX_AGE
        {
            return rows.clone();
        }
    }
    collect_status_light(state).await
}

/// Fast full status (managed + external containers, no `/stats` calls), matching
/// `orchestrator.get_status_light`. Uses the `Status` outage scope.
pub async fn collect_status_light(state: &Arc<WorkerState>) -> Vec<Value> {
    collect_status_inner(state, false).await.0
}

/// Collect full 3.x-equivalent container status for the heartbeat (`orchestrator.get_status`).
/// Returns `(containers, containers_listed)`.
pub async fn collect_heartbeat_containers(state: &Arc<WorkerState>) -> (Vec<Value>, bool) {
    collect_status_inner(state, true).await
}

async fn collect_status_inner(state: &Arc<WorkerState>, include_stats: bool) -> (Vec<Value>, bool) {
    let filters = json!({ "label": [format!("{MANAGED_LABEL}=true")] });
    let labeled_res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    let raw_labeled = match labeled_res {
        Ok(list) => list,
        Err(err) => {
            state.record_listing_result::<()>(&Err(err));
            return (Vec::new(), false);
        }
    };

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut labeled_ids: Vec<String> = Vec::new();
    for c in raw_labeled {
        let id = guards::id_of(&c).to_owned();
        if id.is_empty() {
            continue;
        }
        if is_proxied(&c) || crate::desktops::is_browser(&c) {
            seen_ids.insert(id);
            continue;
        }
        seen_ids.insert(id.clone());
        labeled_ids.push(id);
    }

    let mut listed = true;
    let mut image_cache: HashMap<String, CachedImage> = HashMap::new();

    // Inspect each labeled container to get Created ISO date, HostConfig.Runtime, State, Mounts, Config.Env.
    let mut inspected_labeled: Vec<(Value, String)> = Vec::new();
    for id in labeled_ids {
        match state.docker.inspect_container(&id).await {
            Ok(inspected) => {
                let slug = label(&inspected, LABEL_SERVICE)
                    .unwrap_or("unknown")
                    .to_owned();
                inspected_labeled.push((inspected, slug));
            }
            Err(DockerError::NotFound(_)) => {}
            Err(err) => {
                if is_docker_read_failure(&err) {
                    state.record_listing_result::<()>(&Err(err));
                    return (Vec::new(), false);
                }
                listed = false;
            }
        }
    }

    // Collect stats concurrently for labeled containers when requested.
    let labeled_stats = if include_stats {
        let stats_targets: Vec<(String, String)> = inspected_labeled
            .iter()
            .map(|(insp, _)| {
                let id = insp
                    .get("Id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let st = insp
                    .pointer("/State/Status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                (id, st)
            })
            .collect();
        collect_stats_bulk(state, &stats_targets).await
    } else {
        HashMap::new()
    };

    let mut results = Vec::new();
    for (inspected, slug) in inspected_labeled {
        let full_id = inspected.get("Id").and_then(Value::as_str).unwrap_or("");
        let short_id: String = full_id.chars().take(12).collect();
        let name = name_of(&inspected);
        let status = inspected
            .pointer("/State/Status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let img_id = inspected.get("Image").and_then(Value::as_str).unwrap_or("");
        let img_info = if !img_id.is_empty() {
            match fetch_cached_image(state, &mut image_cache, img_id).await {
                Ok(info) => info,
                Err(err) => {
                    state.record_listing_result::<()>(&Err(err));
                    return (Vec::new(), false);
                }
            }
        } else {
            None
        };
        let image = managed_image_ref(&inspected, img_info);
        let stats = labeled_stats.get(full_id).cloned().unwrap_or_default();
        let created = inspected
            .get("Created")
            .and_then(Value::as_str)
            .unwrap_or("");
        let deployed_by = label(&inspected, LABEL_DEPLOYED_BY).unwrap_or("unknown");
        let category = label(&inspected, LABEL_CATEGORY).unwrap_or("");
        let instance: i64 = label(&inspected, LABEL_INSTANCE)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(1)
            .max(1);
        let runtime = inspected
            .pointer("/HostConfig/Runtime")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let network = inspected
            .pointer("/HostConfig/NetworkMode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        let mut entry = Map::new();
        entry.insert("slug".into(), json!(slug));
        entry.insert("name".into(), json!(name));
        entry.insert("status".into(), json!(status));
        entry.insert("image".into(), json!(image));
        if include_stats {
            entry.insert("cpu_percent".into(), json!(stats.cpu_percent));
            entry.insert("memory_mb".into(), json!(stats.memory_mb));
            entry.insert("net_rx_bytes".into(), json!(stats.net_rx_bytes));
            entry.insert("net_tx_bytes".into(), json!(stats.net_tx_bytes));
        } else {
            entry.insert("cpu_percent".into(), json!(0.0));
            entry.insert("memory_mb".into(), json!(0.0));
        }
        entry.insert("created".into(), json!(created));
        entry.insert("container_id".into(), json!(short_id));
        entry.insert("deployed_by".into(), json!(deployed_by));
        entry.insert("category".into(), json!(category));
        entry.insert("instance".into(), json!(instance));
        entry.insert("runtime".into(), json!(runtime));
        entry.insert("network".into(), json!(network));
        if let Some(shape) = shape_entry(
            &inspected,
            deployed_by,
            state.drift_warnings_enabled,
            guards::service_data(state, &slug),
        ) {
            entry.insert("shape".into(), shape);
        }
        stop_facts(&inspected, status, &mut entry);
        if let Some(digest) = identity::container_identity_digest(state, full_id, &slug).await {
            entry.insert("identity_digest".into(), json!(digest));
        }
        if let Some(sid) = state_id_entry(state, &inspected, &slug).await {
            entry.insert("state_id".into(), json!(sid));
        }
        if let Some((fatal, fatal_at)) = fatal_entry(state, &inspected, &slug, status).await {
            entry.insert("fatal".into(), json!(fatal));
            entry.insert("fatal_at".into(), json!(fatal_at));
        }
        held_entries(state, &name, &mut entry);
        if let Some(adv) = advertised_address(state, &inspected, &slug) {
            entry.insert("advertised_address".into(), json!(adv));
        }
        results.push(Value::Object(entry));
    }

    // External image-matched containers (`orchestrator.py:6946-7018`).
    let image_map = build_image_slug_map(state);
    if !image_map.is_empty() {
        let all_res = state.docker.list_containers(true).await;
        let Ok(all_containers) = all_res else {
            if let Err(err) = all_res {
                state.record_listing_result::<()>(&Err(err));
            }
            return (Vec::new(), false);
        };
        let repos: HashSet<String> = image_map
            .keys()
            .map(|k| image_repository(k).to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect();

        let mut matched: Vec<(Value, String, String)> = Vec::new();
        for c in all_containers {
            let id = guards::id_of(&c).to_owned();
            if id.is_empty() || seen_ids.contains(&id) {
                continue;
            }
            if label(&c, LABEL_RESTORE) == Some("helper") {
                continue;
            }
            // Fast filter by image name or cached RepoTags/RepoDigests before inspecting.
            let list_img = c.get("Image").and_then(Value::as_str).unwrap_or("");
            let list_img_id = c.get("ImageID").and_then(Value::as_str).unwrap_or("");
            let maybe_catalog = if !list_img_id.is_empty() {
                let fetched = match fetch_cached_image(state, &mut image_cache, list_img_id).await {
                    Ok(info) => info,
                    Err(err) => {
                        state.record_listing_result::<()>(&Err(err));
                        return (Vec::new(), false);
                    }
                };
                match fetched {
                    Some(img) => {
                        let mut names = String::new();
                        for key in ["RepoTags", "RepoDigests"] {
                            if let Some(arr) = img.get(key).and_then(Value::as_array) {
                                for n in arr.iter().filter_map(Value::as_str) {
                                    names.push(' ');
                                    names.push_str(&n.to_ascii_lowercase());
                                }
                            }
                        }
                        if names.trim().is_empty() {
                            true
                        } else {
                            repos.iter().any(|r| names.contains(r.as_str()))
                        }
                    }
                    None => true,
                }
            } else {
                let lower = list_img.to_ascii_lowercase();
                lower.is_empty() || repos.iter().any(|r| lower.contains(r.as_str()))
            };
            if !maybe_catalog {
                continue;
            }

            let inspected = match state.docker.inspect_container(&id).await {
                Ok(v) => v,
                Err(DockerError::NotFound(_)) => continue,
                Err(err) => {
                    if is_docker_read_failure(&err) {
                        state.record_listing_result::<()>(&Err(err));
                        return (Vec::new(), false);
                    }
                    listed = false;
                    continue;
                }
            };
            if label(&inspected, LABEL_RESTORE) == Some("helper") {
                continue;
            }
            let img_id = inspected.get("Image").and_then(Value::as_str).unwrap_or("");
            let mut img_failed = false;
            let img_info = if !img_id.is_empty() {
                match fetch_cached_image(state, &mut image_cache, img_id).await {
                    Ok(Some(info)) => Some(info),
                    Ok(None) => {
                        img_failed = true;
                        None
                    }
                    Err(err) => {
                        state.record_listing_result::<()>(&Err(err));
                        return (Vec::new(), false);
                    }
                }
            } else {
                None
            };
            let image_name = image_ref(&inspected, img_info);
            let slug = if image_name.is_empty() {
                None
            } else {
                image_map
                    .get(&image_name)
                    .or_else(|| image_map.get(image_repository(&image_name)))
                    .cloned()
            };
            if let Some(slug) = slug {
                seen_ids.insert(id);
                matched.push((inspected, slug, image_name));
            } else if img_failed {
                listed = false;
            }
        }

        let ext_stats = if include_stats {
            let ext_stats_targets: Vec<(String, String)> = matched
                .iter()
                .map(|(insp, _, _)| {
                    let id = insp
                        .get("Id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let st = insp
                        .pointer("/State/Status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned();
                    (id, st)
                })
                .collect();
            collect_stats_bulk(state, &ext_stats_targets).await
        } else {
            HashMap::new()
        };

        for (inspected, slug, image_name) in matched {
            let full_id = inspected.get("Id").and_then(Value::as_str).unwrap_or("");
            let short_id: String = full_id.chars().take(12).collect();
            let name = name_of(&inspected);
            let status = inspected
                .pointer("/State/Status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let stats = ext_stats.get(full_id).cloned().unwrap_or_default();
            let created = inspected
                .get("Created")
                .and_then(Value::as_str)
                .unwrap_or("");
            let runtime = inspected
                .pointer("/HostConfig/Runtime")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let network = inspected
                .pointer("/HostConfig/NetworkMode")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            let mut entry = Map::new();
            entry.insert("slug".into(), json!(slug));
            entry.insert("name".into(), json!(name));
            entry.insert("status".into(), json!(status));
            entry.insert("image".into(), json!(image_name));
            if include_stats {
                entry.insert("cpu_percent".into(), json!(stats.cpu_percent));
                entry.insert("memory_mb".into(), json!(stats.memory_mb));
                entry.insert("net_rx_bytes".into(), json!(stats.net_rx_bytes));
                entry.insert("net_tx_bytes".into(), json!(stats.net_tx_bytes));
            } else {
                entry.insert("cpu_percent".into(), json!(0.0));
                entry.insert("memory_mb".into(), json!(0.0));
            }
            entry.insert("created".into(), json!(created));
            entry.insert("container_id".into(), json!(short_id));
            entry.insert("deployed_by".into(), json!("external"));
            entry.insert("runtime".into(), json!(runtime));
            entry.insert("network".into(), json!(network));
            entry.insert("category".into(), json!(""));
            if let Some(sid) = state_id_entry(state, &inspected, &slug).await {
                entry.insert("state_id".into(), json!(sid));
            }
            if let Some((fatal, fatal_at)) = fatal_entry(state, &inspected, &slug, status).await {
                entry.insert("fatal".into(), json!(fatal));
                entry.insert("fatal_at".into(), json!(fatal_at));
            }
            if let Some(adv) = advertised_address(state, &inspected, &slug) {
                entry.insert("advertised_address".into(), json!(adv));
            }
            results.push(Value::Object(entry));
        }
    }

    if include_stats {
        *state.status_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((std::time::Instant::now(), results.clone()));
    }
    state.record_listing_result(&Ok(()));
    (results, listed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Docker keeps the time of the last stop on a running container, and writes year 1 for
    /// one that never stopped. Neither says since when a container is down.
    #[test]
    fn only_a_stopped_container_says_when_it_stopped() {
        let facts = |status: &str, finished: &str| {
            let inspected = json!({
                "State": {"FinishedAt": finished, "ExitCode": 3},
                "HostConfig": {"RestartPolicy": {"Name": ""}},
            });
            let mut entry = Map::new();
            stop_facts(&inspected, status, &mut entry);
            Value::Object(entry)
        };
        let at = "2026-06-15T09:00:00.123456789Z";
        for status in ["running", "restarting", "paused", "created"] {
            assert_eq!(facts(status, at), json!({}), "{status}");
        }
        for status in ["exited", "dead"] {
            assert_eq!(
                facts(status, at),
                json!({"finished_at": at, "exit_code": 3, "restart_policy": "no"})
            );
            let never = facts(status, "0001-01-01T00:00:00Z");
            assert_eq!(never, json!({"exit_code": 3, "restart_policy": "no"}));
        }
    }

    #[test]
    fn parse_stats_reads_memory_when_cpu_counters_are_missing() {
        let stats = json!({
            "cpu_stats": { "cpu_usage": { "total_usage": 1000 } },
            "memory_stats": { "usage": 104_857_600u64 }
        });
        let parsed = parse_stats_json(&stats);
        assert_eq!(parsed.cpu_percent, None);
        assert_eq!(parsed.memory_mb, Some(100.0));
    }

    #[test]
    fn parse_stats_reads_cpu_when_memory_is_missing() {
        let stats = json!({
            "cpu_stats": {
                "cpu_usage": { "total_usage": 200 },
                "system_cpu_usage": 1000,
                "online_cpus": 2
            },
            "precpu_stats": {
                "cpu_usage": { "total_usage": 100 },
                "system_cpu_usage": 500
            }
        });
        let parsed = parse_stats_json(&stats);
        assert_eq!(parsed.cpu_percent, Some(40.0));
        assert_eq!(parsed.memory_mb, None);
    }

    #[tokio::test]
    async fn crash_loop_uses_the_previous_run_until_the_new_run_is_proven() {
        use axum::{Router, extract::Query, routing::get};
        use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/containers/earner/logs",
            get(move |Query(q): Query<HashMap<String, String>>| {
                send.send(q).unwrap();
                async { "error: user is disabled\n" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let docker = DockerClient::new(
            DockerEndpoint::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = WorkerState::new(
            crate::WorkerAuthConfig {
                worker_key: None,
                fleet_key: None,
                key_pending: false,
                worker_name: String::new(),
                worker_url: String::new(),
            },
            docker,
        );
        let started = chrono::Utc::now() - chrono::Duration::seconds(1);
        let finished = (started - chrono::Duration::seconds(1)).to_rfc3339();
        let mut row =
            json!({"Id":"earner","State":{"StartedAt":started.to_rfc3339(),"FinishedAt":finished}});
        for (status, limit, absent) in [
            ("running", "until", "since"),
            ("restarting", "since", "until"),
            ("exited", "since", "until"),
        ] {
            let refusal = fatal_entry(&state, &row, "iproyal", status).await;
            assert_eq!(refusal, Some(("account_disabled".into(), finished.clone())));
            let q = received.try_recv().unwrap();
            assert_eq!(q["tail"], "20");
            assert_eq!(q[limit], started.timestamp().to_string());
            assert!(!q.contains_key(absent));
        }
        row["State"]["StartedAt"] = json!((started - chrono::Duration::minutes(3)).to_rfc3339());
        assert!(
            fatal_entry(&state, &row, "iproyal", "running")
                .await
                .is_none()
        );
        row["State"]["StartedAt"] = json!(started.to_rfc3339());
        row["State"]["FinishedAt"] = json!("0001-01-01T00:00:00Z");
        assert!(
            fatal_entry(&state, &row, "iproyal", "running")
                .await
                .is_none()
        );
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn a_container_is_named_by_the_pin_it_was_created_from_not_by_a_stale_digest() {
        let pin = "ghcr.io/proxybaseorg/peer-cli@sha256:1111";
        let stale = "ghcr.io/proxybaseorg/peer-cli@sha256:0000";
        let named = |from: &str, tags: Value, digests: Value| {
            image_ref(
                &json!({"Config": {"Image": from}}),
                Some(&json!({"RepoTags": tags, "RepoDigests": digests})),
            )
        };
        // Docker sorts the digests, so the first one can be the old one.
        assert_eq!(named(pin, json!([]), json!([stale, pin])), pin);
        assert_eq!(named("", json!([]), json!([pin])), pin);
        assert_eq!(named("a/b:latest", json!(["a/b:1"]), json!([pin])), "a/b:1");
        assert_eq!(named("sha256:ca262f32663d", json!([]), json!([])), "");
    }
}
