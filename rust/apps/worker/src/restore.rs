//! Worker state restore engine (`app/orchestrator.py:restore_state`, `_restore_locked`,
//! `_restore_refusal`, `_write_through_helper`, `_restore_cleanup`, `_start_restored`,
//! and `app/state_backup.py:restore_volumes`).

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use axum::http::StatusCode;
use bytes::Bytes;
use cashpilot_backup::{
    MAX_ARCHIVE_BYTES, ManifestEntry, manifest_differences, relative_archive, tree_manifest,
};
use cashpilot_worker_runtime::DockerError;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use crate::{
    deploy::{self, DeploySpec},
    guards::{
        self, LABEL_RESTORE, LABEL_SERVICE, RESTORE_HELPER_SUFFIX, docker_unreachable_text, label,
        name_of, norm_mount, status_of,
    },
    i18n::t,
    read_routes::container_name,
    secret_env,
    state::WorkerState,
    state_backup::MAX_BACKUP_BYTES,
};

/// The one directory the socket proxy lets the worker write into (`orchestrator.RESTORE_WRITE_DIR`).
pub const RESTORE_WRITE_DIR: &str = "/run/cashpilot-secret";
/// Subdirectory under [`RESTORE_WRITE_DIR`] where the helper mounts the target volume.
pub const RESTORE_ROOT: &str = "volume";
/// Directory where extra volumes are held by the primary helper container.
pub const RESTORE_HOLD_DIR: &str = "/run/cashpilot-restore-held";

const REPLACED_SUFFIX: &str = "-replaced";

/// Optional fault-injection point for verifying panic handling in restore tests.
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreFault {
    PanicBeforeWrite,
    PanicAfterWrite,
    PanicAfterMarksCleared,
    PanicAfterStart,
}

/// A restore that was refused or undone. `detail` is safe to show and names no secret.
/// When `left` is non-empty, restored data may still be on the box.
#[derive(Debug)]
pub struct RestoreError {
    pub status: StatusCode,
    pub detail: String,
    pub left: Vec<String>,
}

impl RestoreError {
    pub fn new(status: StatusCode, detail: String) -> Self {
        Self {
            status,
            detail,
            left: Vec::new(),
        }
    }

    pub fn with_left(status: StatusCode, detail: String, left: Vec<String>) -> Self {
        Self {
            status,
            detail,
            left,
        }
    }
}

fn secret_volume_of(container: &Value) -> Option<String> {
    let mounts = container.get("Mounts").and_then(Value::as_array)?;
    for m in mounts {
        if m.get("Type").and_then(Value::as_str) == Some("volume")
            && norm_mount(m.get("Destination").and_then(Value::as_str).unwrap_or(""))
                == guards::SECRET_DIR
            && let Some(name) = m.get("Name").and_then(Value::as_str)
            && name.starts_with(guards::SECRET_VOLUME_PREFIX)
        {
            return Some(name.to_owned());
        }
    }
    None
}

fn docker_answer_in_log() -> String {
    t("err.orchestrator.docker_answer_in_log", json!({}))
}

fn worker_log_says_why() -> String {
    t("err.orchestrator.worker_log_says_why", json!({}))
}

fn random_nonce() -> Result<String, RestoreError> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| {
        RestoreError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            t(
                "err.orchestrator.restore_failed_undone",
                json!({"note": ""}),
            ),
        )
    })?;
    Ok(hex::encode(bytes))
}

/// `state_backup.restore_volumes(docker_conf)`: critical target -> literal named volume,
/// or `None` when the service has no critical volumes or keeps any on a host path / `${VAR}`.
pub fn restore_volumes(docker_conf: &Value) -> Option<BTreeMap<String, String>> {
    let critical: Vec<String> = docker_conf
        .get("critical_volumes")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|e| e.get("target").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(norm_mount)
        .collect();
    if critical.is_empty() {
        return None;
    }
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    if let Some(vols) = docker_conf.get("volumes").and_then(Value::as_array) {
        for mapping in vols {
            if let Some(raw) = mapping.as_str() {
                let mut parts = raw.split(':');
                if let (Some(src), Some(dst)) = (parts.next(), parts.next()) {
                    sources.insert(norm_mount(dst), src.to_owned());
                }
            }
        }
    }
    let mut found = BTreeMap::new();
    for target in critical {
        let source = sources.get(&target).map(String::as_str).unwrap_or("");
        if !is_literal_volume_name(source) {
            return None;
        }
        found.insert(target, source.to_owned());
    }
    Some(found)
}

fn is_literal_volume_name(source: &str) -> bool {
    let mut chars = source.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `orchestrator.restore_targets(slug)`: critical target -> named volume from catalog.
pub fn restore_targets(state: &WorkerState, slug: &str) -> Option<BTreeMap<String, String>> {
    guards::docker_conf(state, slug).and_then(restore_volumes)
}

/// Read `cashpilot.restore` nonce label from a Docker volume inspect payload.
pub fn volume_restore_nonce(vol: &Value) -> Option<&str> {
    vol.get("Labels")
        .and_then(Value::as_object)
        .and_then(|m| m.get(LABEL_RESTORE))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

async fn volume_exists(state: &WorkerState, volume: &str) -> bool {
    let res = state.docker.inspect_volume(volume).await;
    state.record_docker_result(&res);
    !matches!(res, Err(DockerError::NotFound(_)))
}

async fn container_present(state: &WorkerState, name: &str) -> Option<bool> {
    let res = state.docker.inspect_container(name).await;
    state.record_docker_result(&res);
    match res {
        Ok(_) => Some(true),
        Err(DockerError::NotFound(_)) => Some(false),
        Err(_) => None,
    }
}

async fn created_new(
    state: &WorkerState,
    volume: &str,
    nonce: Option<&str>,
) -> Result<Option<String>, InternalError> {
    let nonce = match nonce {
        Some(n) => n.to_owned(),
        None => random_nonce().map_err(InternalError::Restore)?,
    };
    let labels = json!({ LABEL_RESTORE: nonce });
    let res = state.docker.create_volume(volume, &labels).await;
    state.record_docker_result(&res);
    let created = res.map_err(InternalError::Docker)?;
    if volume_restore_nonce(&created) == Some(nonce.as_str()) {
        Ok(Some(nonce))
    } else {
        Ok(None)
    }
}

async fn create_restore_volume(
    state: &WorkerState,
    volume: &str,
    nonce: &str,
) -> Result<String, InternalError> {
    match created_new(state, volume, Some(nonce)).await? {
        Some(n) => Ok(n),
        None => Err(InternalError::Restore(RestoreError::new(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.volume_already_existed_hidden_worker",
                json!({"volume": volume}),
            ),
        ))),
    }
}

async fn require_made(
    state: &WorkerState,
    made: &BTreeMap<String, String>,
) -> Result<(), InternalError> {
    for (volume, nonce) in made {
        let res = state.docker.inspect_volume(volume).await;
        state.record_docker_result(&res);
        let found = res.map_err(InternalError::Docker)?;
        if volume_restore_nonce(&found) != Some(nonce.as_str()) {
            return Err(InternalError::Restore(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.another_client_replaced_volume_after",
                    json!({"volume": volume}),
                ),
            )));
        }
    }
    Ok(())
}

/// Create a never-started helper container mounting `volumes` (`orchestrator._create_restore_helper`).
pub async fn create_restore_helper(
    state: &WorkerState,
    image: &str,
    name: &str,
    volumes: &[String],
) -> Result<String, DockerError> {
    let mut mounts = Vec::with_capacity(volumes.len());
    if let Some(first) = volumes.first() {
        mounts.push(json!({
            "Type": "volume",
            "Source": first,
            "Target": format!("{RESTORE_WRITE_DIR}/{RESTORE_ROOT}"),
        }));
    }
    for (idx, vol) in volumes.iter().skip(1).enumerate() {
        mounts.push(json!({
            "Type": "volume",
            "Source": vol,
            "Target": format!("{RESTORE_HOLD_DIR}/{}", idx + 1),
        }));
    }
    let body = json!({
        "Image": image,
        "Cmd": ["true"],
        "Labels": { LABEL_RESTORE: "helper" },
        "HostConfig": {
            "NetworkMode": "none",
            "Mounts": mounts,
            "CapDrop": ["ALL"],
            "SecurityOpt": ["no-new-privileges:true"],
        },
    });
    let res = state.docker.create_container(name, &body).await;
    state.record_docker_result(&res);
    res
}

/// `orchestrator._restore_refusal`: why `slug` cannot be restored on this box now, or `None`.
async fn restore_refusal(
    state: &WorkerState,
    slug: &str,
    name: &str,
    volumes: &BTreeMap<String, String>,
) -> Result<Option<(StatusCode, String)>, DockerError> {
    let filters = json!({ "label": [format!("{LABEL_SERVICE}={slug}")] });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let labelled = res?;
    if let Some(first) = labelled.first() {
        return Ok(Some((
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_has_container",
                json!({"slug": slug, "container": name_of(first)}),
            ),
        )));
    }
    let candidates = [
        name.to_owned(),
        format!("{name}{REPLACED_SUFFIX}"),
        format!("{name}{RESTORE_HELPER_SUFFIX}"),
    ];
    for candidate in &candidates {
        let res = state.docker.inspect_container(candidate).await;
        state.record_docker_result(&res);
        let found = match res {
            Ok(c) => c,
            Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(err),
        };
        if candidate.ends_with(RESTORE_HELPER_SUFFIX)
            && label(&found, LABEL_RESTORE) == Some("helper")
        {
            let mounts = found
                .get("Mounts")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for m in mounts {
                if m.get("Type").and_then(Value::as_str) == Some("volume")
                    && let Some(held) = m.get("Name").and_then(Value::as_str)
                    && !held.is_empty()
                {
                    let vres = state.docker.inspect_volume(held).await;
                    state.record_docker_result(&vres);
                    if matches!(vres, Err(DockerError::NotFound(_))) {
                        continue;
                    }
                    return Ok(Some((
                        StatusCode::CONFLICT,
                        t(
                            "err.orchestrator.restore_unfinished_volume",
                            json!({"slug": slug, "volume": held}),
                        ),
                    )));
                }
            }
            match state.docker.remove_container(candidate, true).await {
                Ok(()) | Err(DockerError::NotFound(_)) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARN: Removed {candidate}, left by a restore that did not finish"
                    );
                    continue;
                }
                Err(exc) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARN: Could not remove {candidate}, left by a restore that did not finish: {exc}"
                    );
                    return Ok(Some((
                        StatusCode::CONFLICT,
                        t(
                            "err.orchestrator.restore_leftover_not_removed",
                            json!({"name": candidate, "log": docker_answer_in_log()}),
                        ),
                    )));
                }
            }
        }
        return Ok(Some((
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.restore_name_taken",
                json!({"name": candidate}),
            ),
        )));
    }
    let marks = match guards::restore_marks_set(state) {
        Ok(m) => m,
        Err(_) => {
            return Ok(Some((
                StatusCode::CONFLICT,
                t("err.orchestrator.restore_record_unreadable", json!({})),
            )));
        }
    };
    if marks.contains(slug) {
        let recorded = match guards::restore_mark_nonces(state, slug) {
            Ok(r) => r,
            Err(_) => {
                return Ok(Some((
                    StatusCode::CONFLICT,
                    t("err.orchestrator.restore_record_unreadable", json!({})),
                )));
            }
        };
        let mut all_candidates: BTreeSet<String> = volumes.values().cloned().collect();
        all_candidates.extend(recorded.into_keys());
        for v in all_candidates {
            if volume_exists(state, &v).await {
                return Ok(Some((
                    StatusCode::CONFLICT,
                    t(
                        "err.orchestrator.restore_unfinished_volume",
                        json!({"slug": slug, "volume": v}),
                    ),
                )));
            }
        }
    }
    for volume in volumes.values() {
        let res = state.docker.inspect_volume(volume).await;
        state.record_docker_result(&res);
        match res {
            Err(DockerError::NotFound(_)) => continue,
            Err(exc) => {
                let refusal = deploy::proxy_refusal(&exc);
                if refusal.is_none() {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARN: Could not check the volume {volume} for a restore: {exc}"
                    );
                }
                return Ok(Some((
                    StatusCode::CONFLICT,
                    t(
                        "err.orchestrator.restore_volume_unchecked",
                        json!({
                            "volume": volume,
                            "refusal": refusal.unwrap_or_else(docker_answer_in_log),
                        }),
                    ),
                )));
            }
            Ok(_) => {
                return Ok(Some((
                    StatusCode::CONFLICT,
                    t(
                        "err.orchestrator.restore_volume_exists",
                        json!({"volume": volume}),
                    ),
                )));
            }
        }
    }
    Ok(None)
}

#[derive(Clone)]
struct MadeContainer {
    id: String,
    name: String,
    image: String,
    secrets_volume: Option<String>,
}

enum InternalError {
    Restore(RestoreError),
    Deploy(deploy::CreateOnlyError),
    Docker(DockerError),
}

async fn write_through_helper(
    state: &WorkerState,
    service: &MadeContainer,
    writes: &[(String, Vec<u8>)],
    made_containers: &mut Vec<MadeContainer>,
    written: &mut Vec<String>,
    nonces: &BTreeMap<String, String>,
) -> Result<MadeContainer, InternalError> {
    let helper_name = format!("{}{RESTORE_HELPER_SUFFIX}", service.name);
    let vol_list: Vec<String> = writes.iter().map(|(v, _)| v.clone()).collect();
    let mark_id = create_restore_helper(state, &service.image, &helper_name, &vol_list)
        .await
        .map_err(InternalError::Docker)?;
    let mark = MadeContainer {
        id: mark_id,
        name: helper_name.clone(),
        image: service.image.clone(),
        secrets_volume: None,
    };
    made_containers.push(mark.clone());

    for (n, (volume, payload)) in writes.iter().enumerate() {
        written.push(volume.clone());
        let writer = if n == 0 {
            mark.clone()
        } else {
            let wname = format!("{helper_name}-{n}");
            let writer_id =
                create_restore_helper(state, &service.image, &wname, std::slice::from_ref(volume))
                    .await
                    .map_err(InternalError::Docker)?;
            let w = MadeContainer {
                id: writer_id,
                name: wname,
                image: service.image.clone(),
                secrets_volume: None,
            };
            made_containers.push(w.clone());
            w
        };

        let write_res: Result<(), InternalError> = async {
            let mut single = BTreeMap::new();
            if let Some(nc) = nonces.get(volume) {
                single.insert(volume.clone(), nc.clone());
            }
            require_made(state, &single).await?;
            let put = state
                .docker
                .put_archive(&writer.id, RESTORE_WRITE_DIR, Bytes::from(payload.clone()))
                .await;
            state.record_docker_result(&put);
            put.map_err(InternalError::Docker)?;
            Ok(())
        }
        .await;

        if n > 0 {
            let rm_res = state.docker.remove_container(&writer.id, true).await;
            match rm_res {
                Ok(()) | Err(DockerError::NotFound(_)) => {
                    made_containers.retain(|c| c.id != writer.id);
                }
                Err(err) => {
                    write_res?;
                    return Err(InternalError::Docker(err));
                }
            }
        }
        write_res?;
    }
    Ok(mark)
}

async fn restore_cleanup(
    state: &WorkerState,
    containers: &[MadeContainer],
    created_volumes: &BTreeMap<String, String>,
    written: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut left = Vec::new();
    for container in containers.iter().rev() {
        let mut secrets_volume = container.secrets_volume.clone();
        if container.image.is_empty()
            && let Ok(found) = state.docker.inspect_container(&container.id).await
        {
            // Never read after its creation: its secrets volume is not known yet.
            secrets_volume = secret_volume_of(&found);
        }
        let rm = state.docker.remove_container(&container.id, true).await;
        match rm {
            Ok(()) | Err(DockerError::NotFound(_)) => {
                secret_env::remove_volume(&state.docker, secrets_volume.as_deref()).await;
            }
            Err(exc) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Restore cleanup could not remove {}: {exc}",
                    container.name
                );
                left.push(container.name.clone());
            }
        }
    }
    let mut kept = Vec::new();
    let mut replaced = Vec::new();
    for (volume, nonce) in created_volumes {
        match state.docker.inspect_volume(volume).await {
            Ok(found) => {
                if volume_restore_nonce(&found) != Some(nonce.as_str()) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARN: Restore cleanup left the volume {volume} alone: another client replaced it"
                    );
                    if written.iter().any(|w| w == volume) {
                        replaced.push(volume.clone());
                    }
                    continue;
                }
                kept.push(volume.clone());
            }
            Err(DockerError::NotFound(_)) => continue,
            Err(exc) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Restore cleanup could not read the volume {volume}: {exc}"
                );
                kept.push(volume.clone());
            }
        }
    }
    if let Some(service) = containers.first() {
        let stayed: Vec<String> = written
            .iter()
            .filter(|v| kept.contains(v))
            .cloned()
            .collect();
        let helper = format!("{}{RESTORE_HELPER_SUFFIX}", service.name);
        if !stayed.is_empty()
            && !left.contains(&helper)
            && let Err(exc) = create_restore_helper(state, &service.image, &helper, &stayed).await
        {
            let _ = writeln!(
                std::io::stderr(),
                "ERROR: The half-written volume(s) {} stay, and their restore mark could not be put back: {exc}",
                stayed.join(", ")
            );
        }
    }
    (left, kept, replaced)
}

async fn start_restored(
    state: &WorkerState,
    slug: &str,
    gated: bool,
    container_id: &str,
    container_name: &str,
    started_ok: &AtomicBool,
) -> Result<bool, DockerError> {
    // Caller (`restore_locked`) already holds `gated_lock` when `gated` (`fence_gated && !joined`).
    if gated {
        crate::lan_fence::remember_identity(state, container_name, None);
        if let Err(err) = guards::mark_stopped(&state.data_dir, container_name, false) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not clear stopped mark for {container_name}: {err}"
            );
        }
        crate::lan_fence::mark_failed(state, container_name, false);
        // Once the failed mark is cleared, the verified container is ready for the guard:
        // a panic from here on must never re-mark it unfinished or claim it was undone.
        started_ok.store(true, Ordering::Release);
        #[cfg(feature = "fault-injection")]
        if state
            .restore_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            == Some(&RestoreFault::PanicAfterMarksCleared)
        {
            panic!("injected restore panic after marks cleared");
        }
        if let Err(exc) = crate::lan_fence::require_fence(state, slug).await {
            let _ = writeln!(
                std::io::stderr(),
                "INFO: Restored {slug} waits for the LAN fence: {exc}"
            );
            return Ok(false);
        }
    }
    let res = state.docker.start_container(container_id).await;
    state.record_docker_result(&res);
    res?;
    started_ok.store(true, Ordering::Release);
    Ok(true)
}

/// `orchestrator.restore_state(slug, archives, deploy)`:
/// Create `slug` from `spec` with `archives` in its critical volumes, verify read-back, and start.
pub async fn restore_state(
    state: Arc<WorkerState>,
    slug: String,
    archives: BTreeMap<String, Vec<u8>>,
    spec: DeploySpec,
) -> Result<Value, RestoreError> {
    restore_state_tracked(
        state,
        slug,
        archives,
        spec,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    )
    .await
}

/// Same as [`restore_state`], setting `docker_touched` right before the first durable mark /
/// Docker write and `started_ok` once the restored container has started, so the route handler
/// can distinguish a panic before any write (`restored: false`), a panic mid-write (`left` +
/// unfinished mark), and a panic after start (node running, no unfinished mark).
pub async fn restore_state_tracked(
    state: Arc<WorkerState>,
    slug: String,
    archives: BTreeMap<String, Vec<u8>>,
    spec: DeploySpec,
    docker_touched: Arc<AtomicBool>,
    started_ok: Arc<AtomicBool>,
) -> Result<Value, RestoreError> {
    let Some(targets) = restore_targets(&state, &slug) else {
        return Err(RestoreError::new(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.keeps_state_host_folder_keeps",
                json!({"slug": slug}),
            ),
        ));
    };
    let mut by_folder: BTreeMap<String, String> = BTreeMap::new();
    for target in targets.keys() {
        let folder = target
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_owned();
        by_folder.insert(folder, target.clone());
    }
    let arch_keys: BTreeSet<&str> = archives.keys().map(String::as_str).collect();
    let folder_keys: BTreeSet<&str> = by_folder.keys().map(String::as_str).collect();
    if by_folder.len() != targets.len() || arch_keys != folder_keys {
        let want = folder_keys.into_iter().collect::<Vec<_>>().join(", ");
        let have = if arch_keys.is_empty() {
            "nothing".to_owned()
        } else {
            arch_keys.into_iter().collect::<Vec<_>>().join(", ")
        };
        return Err(RestoreError::new(
            StatusCode::BAD_REQUEST,
            t(
                "err.orchestrator.backup_holds_but_keeps_not",
                json!({"have": have, "slug": slug, "want": want}),
            ),
        ));
    }

    let mut expected: BTreeMap<String, BTreeMap<String, ManifestEntry>> = BTreeMap::new();
    let mut payloads: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (folder, data) in &archives {
        let target = &by_folder[folder];
        let manifest = tree_manifest(data, MAX_ARCHIVE_BYTES)
            .map_err(|msg| RestoreError::new(StatusCode::BAD_REQUEST, msg))?;
        let rel = relative_archive(data, RESTORE_ROOT)
            .map_err(|msg| RestoreError::new(StatusCode::BAD_REQUEST, msg))?;
        expected.insert(target.clone(), manifest);
        payloads.insert(target.clone(), rel);
    }

    let joined = spec
        .network_mode
        .as_deref()
        .is_some_and(|m| m.starts_with("container:"));
    let gated = guards::fence_gated(&state, &slug) && !joined;
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    if let Err(exc) = ping
        && matches!(exc, DockerError::Connect(_) | DockerError::Timeout)
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARN: Restore of {slug}: Docker cannot be reached: {exc}"
        );
        return Err(RestoreError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            t(
                "err.orchestrator.nothing_restored_2",
                json!({"docker_unreachable_text": docker_unreachable_text(&state)}),
            ),
        ));
    }

    let name = container_name(&slug, 1);
    let Ok(_restore_guard) = state.restore_lock.try_lock() else {
        return Err(RestoreError::new(
            StatusCode::CONFLICT,
            t(
                "err.orchestrator.nothing_restored_another_restore_running",
                json!({}),
            ),
        ));
    };
    let _slug_claim = guards::claim_restore(&state, &slug)
        .map_err(|msg| RestoreError::new(StatusCode::CONFLICT, msg))?;

    let route_mutex = guards::route_lock(&state, &slug);
    let _route_guard = route_mutex.lock().await;
    if let Err(resp) = guards::route_check(
        &state,
        &slug,
        spec.network_mode.as_deref().unwrap_or(""),
        false,
    )
    .await
    {
        let value = extract_response_message(resp).await;
        return Err(RestoreError::new(
            StatusCode::FORBIDDEN,
            t("err.orchestrator.nothing_restored", json!({"value": value})),
        ));
    }

    let _gated_guard = if gated {
        Some(state.gated_lock.lock().await)
    } else {
        None
    };

    restore_locked(
        &state,
        &slug,
        &name,
        gated,
        &targets,
        &expected,
        &payloads,
        spec,
        &docker_touched,
        &started_ok,
    )
    .await
}

async fn extract_response_message(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
        if let Some(msg) = val.pointer("/detail/message").and_then(Value::as_str) {
            return msg.to_owned();
        }
        if let Some(msg) = val.get("detail").and_then(Value::as_str) {
            return msg.to_owned();
        }
    }
    "route refused".to_owned()
}

#[allow(clippy::too_many_arguments)]
async fn restore_locked(
    state: &Arc<WorkerState>,
    slug: &str,
    name: &str,
    gated: bool,
    targets: &BTreeMap<String, String>,
    expected: &BTreeMap<String, BTreeMap<String, ManifestEntry>>,
    payloads: &BTreeMap<String, Vec<u8>>,
    spec: DeploySpec,
    docker_touched: &AtomicBool,
    started_ok: &AtomicBool,
) -> Result<Value, RestoreError> {
    #[cfg(feature = "fault-injection")]
    if state
        .restore_fault
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        == Some(&RestoreFault::PanicBeforeWrite)
    {
        panic!("injected restore panic before write");
    }
    match restore_refusal(state, slug, name, targets).await {
        Ok(Some((status, why))) => {
            return Err(RestoreError::new(
                status,
                t("err.orchestrator.nothing_restored", json!({"value": why})),
            ));
        }
        Ok(None) => {}
        Err(exc) => {
            if matches!(exc, DockerError::Connect(_) | DockerError::Timeout) {
                return Err(RestoreError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    t(
                        "err.orchestrator.nothing_restored_2",
                        json!({"docker_unreachable_text": docker_unreachable_text(state)}),
                    ),
                ));
            }
            let refusal = deploy::proxy_refusal(&exc);
            if refusal.is_none() {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARN: Restore of {slug}: Docker refused to list the box: {exc}"
                );
            }
            return Err(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.nothing_restored_docker_refused_show",
                    json!({"refusal": refusal.unwrap_or_else(docker_answer_in_log)}),
                ),
            ));
        }
    }

    let before: BTreeSet<String> = spec
        .volumes
        .keys()
        .filter(|src| is_literal_volume_name(src))
        .cloned()
        .collect();
    let mut made: BTreeMap<String, String> = BTreeMap::new();
    let mut containers: Vec<MadeContainer> = Vec::new();
    let mut written: Vec<String> = Vec::new();

    let failed_before = if gated {
        match crate::lan_fence::deploy_failed(state) {
            Ok(set) => set.contains(name),
            Err(exc) => {
                return Err(RestoreError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    t(
                        "err.orchestrator.nothing_restored_3",
                        json!({"exc": exc.to_string()}),
                    ),
                ));
            }
        }
    } else {
        false
    };

    let mut nonces: BTreeMap<String, String> = BTreeMap::new();
    for v in targets.values() {
        nonces.insert(v.clone(), random_nonce()?);
    }
    let nonce_entries: Vec<String> = nonces.iter().map(|(v, n)| format!("{v}:{n}")).collect();

    let outcome: Result<(Value, usize, bool), InternalError> = async {
        docker_touched.store(true, Ordering::Release);
        if !guards::mark_restore_unfinished(state, slug, true, &nonce_entries) {
            return Err(InternalError::Restore(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.worker_could_not_record_restore",
                    json!({"slug": slug}),
                ),
            )));
        }
        if gated {
            crate::lan_fence::mark_failed(state, name, true);
            let on_disk = std::fs::read_to_string(state.data_dir.join(".fence_gated_failed"))
                .map(|txt| txt.lines().any(|l| l.trim() == name))
                .unwrap_or(false);
            if !on_disk {
                return Err(InternalError::Restore(RestoreError::new(
                    StatusCode::CONFLICT,
                    t(
                        "err.orchestrator.worker_could_not_record_not",
                        json!({"name": name}),
                    ),
                )));
            }
        }

        for volume in targets.values() {
            let n = create_restore_volume(state, volume, &nonces[volume]).await?;
            made.insert(volume.clone(), n);
        }
        let extra_volumes: Vec<String> = before
            .iter()
            .filter(|v| !made.contains_key(v.as_str()))
            .cloned()
            .collect();
        for volume in &extra_volumes {
            if !volume_exists(state, volume).await
                && let Some(n) = created_new(state, volume, None).await?
            {
                made.insert(volume.clone(), n);
            }
        }

        let deadline = Instant::now() + state.deploy_deadline;
        let cid = deploy::deploy_raw_create_only(state, slug, spec, deadline)
            .await
            .map_err(InternalError::Deploy)?;
        // On record before the next call can fail, so an undo always removes it.
        containers.push(MadeContainer {
            id: cid.clone(),
            name: name.to_owned(),
            image: String::new(),
            secrets_volume: None,
        });
        let container_res = state.docker.inspect_container(&cid).await;
        state.record_docker_result(&container_res);
        let container = container_res.map_err(InternalError::Docker)?;
        let service_mc = MadeContainer {
            id: guards::id_of(&container).to_owned(),
            name: name.to_owned(),
            image: container
                .get("Image")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            secrets_volume: secret_volume_of(&container),
        };
        containers[0] = service_mc.clone();

        let cur_status = status_of(&container);
        if cur_status != "created" {
            return Err(InternalError::Restore(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.not_newly_created_not_written",
                    json!({"name": name, "status": cur_status}),
                ),
            )));
        }

        require_made(state, &made).await?;

        let writes: Vec<(String, Vec<u8>)> = payloads
            .iter()
            .map(|(target, payload)| (targets[target].clone(), payload.clone()))
            .collect();
        let mark = write_through_helper(
            state,
            &service_mc,
            &writes,
            &mut containers,
            &mut written,
            &made,
        )
        .await?;
        #[cfg(feature = "fault-injection")]
        if state
            .restore_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            == Some(&RestoreFault::PanicAfterWrite)
        {
            panic!("injected restore panic after write");
        }

        let mut files = 0usize;
        for target in targets.keys() {
            let read_res = state
                .docker
                .get_archive(&service_mc.id, target, MAX_BACKUP_BYTES)
                .await;
            state.record_docker_result(&read_res);
            let raw = match read_res {
                Ok(b) => b,
                Err(DockerError::ResponseTooLarge { .. }) => {
                    return Err(InternalError::Restore(RestoreError::new(
                        StatusCode::CONFLICT,
                        t(
                            "err.orchestrator.reads_back_larger_than_backup",
                            json!({"target": target}),
                        ),
                    )));
                }
                Err(err) => return Err(InternalError::Docker(err)),
            };
            let found = tree_manifest(&raw, MAX_ARCHIVE_BYTES).map_err(|msg| {
                InternalError::Restore(RestoreError::new(StatusCode::CONFLICT, msg))
            })?;
            let diff = manifest_differences(&expected[target], &found);
            if !diff.is_empty() {
                let mut shown = diff.iter().take(5).cloned().collect::<Vec<_>>().join("; ");
                if diff.len() > 5 {
                    shown.push_str(&format!("; and {} more", diff.len() - 5));
                }
                return Err(InternalError::Restore(RestoreError::new(
                    StatusCode::CONFLICT,
                    t(
                        "err.orchestrator.does_not_read_back_backup",
                        json!({"target": target, "shown": shown}),
                    ),
                )));
            }
            files += found.values().filter(|e| e.kind == "file").count();
        }

        let reloaded_res = state.docker.inspect_container(&service_mc.id).await;
        state.record_docker_result(&reloaded_res);
        let reloaded = reloaded_res.map_err(InternalError::Docker)?;
        if status_of(&reloaded) != "created" {
            return Err(InternalError::Restore(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.started_before_restore_finished_undone",
                    json!({"name": name}),
                ),
            )));
        }

        if !guards::mark_restore_unfinished(state, slug, false, &[]) {
            return Err(InternalError::Restore(RestoreError::new(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.worker_could_not_record_restore_2",
                    json!({"slug": slug}),
                ),
            )));
        }
        match state.docker.remove_container(&mark.id, true).await {
            Ok(()) | Err(DockerError::NotFound(_)) => {}
            Err(err) => return Err(InternalError::Docker(err)),
        }
        containers.retain(|c| c.id != mark.id);

        let started = start_restored(state, slug, gated, &service_mc.id, name, started_ok)
            .await
            .map_err(InternalError::Docker)?;
        #[cfg(feature = "fault-injection")]
        if state
            .restore_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            == Some(&RestoreFault::PanicAfterStart)
        {
            panic!("injected restore panic after start");
        }
        Ok((reloaded, files, started))
    }
    .await;

    match outcome {
        Ok((container, files, started)) => {
            let sorted_targets: Vec<String> = targets.keys().cloned().collect();
            let sid = crate::state_backup::state_id(state, &container, &sorted_targets).await;
            let _ = writeln!(
                std::io::stderr(),
                "INFO: Restored {slug} from a backup: {files} files in {}",
                sorted_targets.join(", ")
            );
            Ok(json!({
                "container_id": guards::id_of(&container),
                "targets": sorted_targets,
                "files": files,
                "started": started,
                "state_id": sid,
            }))
        }
        Err(err) => {
            let (mut left, kept, replaced) =
                restore_cleanup(state, &containers, &made, &written).await;
            let present = container_present(state, name).await;
            let taken = present != Some(false);
            let mut recorded = nonces.clone();
            for v in &kept {
                if let Some(n) = made.get(v) {
                    recorded.insert(v.clone(), n.clone());
                }
            }
            let recorded_entries: Vec<String> =
                recorded.iter().map(|(v, n)| format!("{v}:{n}")).collect();
            let keep_mark = !left.is_empty() || !kept.is_empty() || !replaced.is_empty() || taken;
            guards::mark_restore_unfinished(state, slug, keep_mark, &recorded_entries);

            let held = taken && !left.iter().any(|l| l == name);
            if gated {
                let half_written = !replaced.is_empty() || written.iter().any(|v| kept.contains(v));
                crate::lan_fence::mark_failed(state, name, failed_before || half_written || taken);
            }

            let mut note = String::new();
            if !left.is_empty() {
                note.push(' ');
                note.push_str(&t(
                    "err.orchestrator.restore_note.left",
                    json!({"names": left.join(", "), "n": left.len()}),
                ));
            }
            if !kept.is_empty() {
                note.push(' ');
                note.push_str(&t(
                    "err.orchestrator.restore_note.kept",
                    json!({"names": kept.join(", "), "n": kept.len(), "slug": slug}),
                ));
                for v in &kept {
                    if written.contains(v) {
                        left.push(v.clone());
                    }
                }
            }
            if !replaced.is_empty() {
                note.push(' ');
                note.push_str(&t(
                    "err.orchestrator.restore_note.replaced",
                    json!({"names": replaced.join(", "), "n": replaced.len(), "slug": slug}),
                ));
                left.extend(replaced.iter().cloned());
            }
            if held && present == Some(true) {
                note.push(' ');
                note.push_str(&t(
                    "err.orchestrator.restore_note.present",
                    json!({"name": name, "slug": slug}),
                ));
                left.push(name.to_owned());
            } else if held {
                note.push(' ');
                note.push_str(&t(
                    "err.orchestrator.restore_note.unread",
                    json!({"name": name, "slug": slug}),
                ));
                left.push(name.to_owned());
            }

            match err {
                InternalError::Restore(re) => Err(RestoreError::with_left(
                    re.status,
                    t(
                        "err.orchestrator.containers_made_were_removed",
                        json!({"detail": re.detail, "note": note}),
                    ),
                    left,
                )),
                InternalError::Deploy(de) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARN: Restore of {slug}: {name} could not be created: {}",
                        de.message
                    );
                    Err(RestoreError::with_left(
                        de.status,
                        t(
                            "err.orchestrator.docker_could_not_create_worker",
                            json!({
                                "name": name,
                                "refusal": de.proxy_refusal.unwrap_or_else(worker_log_says_why),
                                "note": note,
                            }),
                        ),
                        left,
                    ))
                }
                InternalError::Docker(exc) => {
                    let is_api = matches!(exc, DockerError::Api { .. } | DockerError::NotFound(_));
                    if !is_api {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARN: Restore of {slug}: lost Docker answer: {exc}"
                        );
                        return Err(RestoreError::with_left(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            t(
                                "err.orchestrator.restore_failed_undone",
                                json!({"note": note}),
                            ),
                            left,
                        ));
                    }
                    let refusal = deploy::proxy_refusal(&exc);
                    if refusal.is_none() {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARN: Restore of {slug}: Docker refused it: {exc}"
                        );
                    }
                    Err(RestoreError::with_left(
                        StatusCode::CONFLICT,
                        t(
                            "err.orchestrator.docker_refused_restore_undone",
                            json!({
                                "refusal": refusal.unwrap_or_else(docker_answer_in_log),
                                "note": note,
                            }),
                        ),
                        left,
                    ))
                }
            }
        }
    }
}
