//! Durable on-disk marker files for proxied copies (`app/proxy_tunnel.py:148-845`).
//!
//! File names, line-per-entry sorted UTF-8 format, atomic `.tmp` + `fsync(file)` +
//! `rename` + `fsync(dir)`, and `_NO_FOLDER_FLUSH` / `_NotFlushed` semantics match 3.x
//! so a downgrade to a 3.x worker reads every marker identically.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde_json::json;

use crate::{
    i18n::t,
    proxy_tunnel::{ProxyError, ProxyTunnelState},
};

pub const HELD_MARKER: &str = ".proxied_held";
pub const TRIPPED_MARKER: &str = ".proxied_tripped";
pub const FAILED_MARKER: &str = ".proxied_failed";
pub const KEPT_MARKER: &str = ".proxied_kept";
pub const NEW_MARKER: &str = ".proxied_new";
pub const CONTAINER_MARKER: &str = ".proxied_containers";
pub const CREATED_MARKER: &str = ".proxied_created";
pub const MOVE_MARKER: &str = ".proxied_moves";
pub const PROMOTION_MARKER: &str = ".proxied_tunnel_promotions";

pub const WATCHDOG_CLEAR_SUFFIX: &str = "@clearing-watchdog-hold";

/// Marker write/read failure, distinguishing `_NotFlushed` (rename succeeded, dir fsync failed)
/// from other I/O errors.
#[derive(Debug)]
pub enum MarkerError {
    Io(io::Error),
    NotFlushed(String),
}

impl std::fmt::Display for MarkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::NotFlushed(msg) => write!(f, "{msg}"),
        }
    }
}

impl From<io::Error> for MarkerError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub fn marker_path(data_dir: &Path, filename: &str) -> PathBuf {
    data_dir.join(filename)
}

/// Read a newline-separated set of non-empty trimmed entries. Missing file -> empty set.
/// Non-UTF-8 or I/O error -> `Err`.
pub fn read_names(path: &Path) -> io::Result<BTreeSet<String>> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => return Err(err),
    };
    let text = String::from_utf8(raw).map_err(|exc| {
        let base = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("marker");
        io::Error::new(
            io::ErrorKind::InvalidData,
            t(
                "err.proxy_tunnel.not_text",
                json!({"path": base, "reason": exc.to_string()}),
            ),
        )
    })?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Flush the parent directory of `path` so its rename survives a power cut.
pub fn sync_folder(state: &ProxyTunnelState, path: &Path) -> Result<(), MarkerError> {
    if let Some(msg) = state
        .folder_sync_error
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Err(MarkerError::NotFlushed(format!(
            "the data folder could not be flushed: {msg}"
        )));
    }
    #[cfg(unix)]
    {
        let folder_path = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let res = fs::File::open(folder_path).and_then(|dir| dir.sync_all());
        if let Err(err) = res {
            let code = err.raw_os_error().unwrap_or(0);
            // A list, not a pattern: ENOTSUP and EOPNOTSUPP are one number on Linux.
            let unsupported = [
                libc_errno::EINVAL,
                libc_errno::ENOTSUP,
                libc_errno::EOPNOTSUPP,
                libc_errno::EBADF,
            ]
            .contains(&code);
            if !unsupported {
                return Err(MarkerError::NotFlushed(format!(
                    "the data folder could not be flushed: {err}"
                )));
            }
            let key = folder_path.to_string_lossy().into_owned();
            let mut logged = state
                .no_folder_flush_logged
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if logged.insert(key.clone()) {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: The filesystem of {key} cannot flush a folder ({err}); markers are written without it"
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (state, path);
    }
    Ok(())
}

#[cfg(unix)]
mod libc_errno {
    // Standard POSIX / macOS / Linux errno values for unsupported directory fsync.
    pub const EINVAL: i32 = 22;
    pub const EBADF: i32 = 9;
    #[cfg(target_os = "macos")]
    pub const ENOTSUP: i32 = 45;
    #[cfg(target_os = "macos")]
    pub const EOPNOTSUPP: i32 = 102;
    #[cfg(not(target_os = "macos"))]
    pub const ENOTSUP: i32 = 95;
    #[cfg(not(target_os = "macos"))]
    pub const EOPNOTSUPP: i32 = 95;
}

/// Atomically replace `path` with sorted `names`, fsyncing file and parent directory.
pub fn write_names(
    state: &ProxyTunnelState,
    path: &Path,
    names: &BTreeSet<String>,
) -> Result<(), MarkerError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    {
        let mut fh = fs::File::create(&tmp)?;
        let mut body = String::new();
        for n in names {
            body.push_str(n);
            body.push('\n');
        }
        fh.write_all(body.as_bytes())?;
        fh.flush()?;
        fh.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    sync_folder(state, path)
}

/// Flush the folder of an existing marker when no content change was needed.
pub fn flush_unchanged(state: &ProxyTunnelState, path: &Path) -> Result<(), MarkerError> {
    if path.exists() {
        sync_folder(state, path)?;
    }
    Ok(())
}

/// Earners recorded as stopped (including pending watchdog clears and unrecorded in-memory trips).
pub fn held(state: &ProxyTunnelState, data_dir: &Path) -> io::Result<BTreeSet<String>> {
    let unrecorded = state
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let raw = read_names(&marker_path(data_dir, HELD_MARKER))?;
    let mut out: BTreeSet<String> = raw
        .into_iter()
        .map(|n| {
            n.strip_suffix(WATCHDOG_CLEAR_SUFFIX)
                .unwrap_or(&n)
                .to_owned()
        })
        .collect();
    out.extend(unrecorded);
    Ok(out)
}

pub fn watchdog_clears(data_dir: &Path) -> io::Result<BTreeSet<String>> {
    let raw = read_names(&marker_path(data_dir, HELD_MARKER))?;
    Ok(raw
        .into_iter()
        .filter_map(|n| n.strip_suffix(WATCHDOG_CLEAR_SUFFIX).map(str::to_owned))
        .collect())
}

pub fn tripped_copies(state: &ProxyTunnelState, data_dir: &Path) -> io::Result<BTreeSet<String>> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = read_names(&marker_path(data_dir, TRIPPED_MARKER))?;
    out.extend(watchdog_clears(data_dir)?);
    out.extend(
        state
            .trips_unrecorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    Ok(out)
}

fn clear_trip_record_locked(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    strict: bool,
) -> Result<(), MarkerError> {
    state
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(name);
    let path = marker_path(data_dir, TRIPPED_MARKER);
    match read_names(&path) {
        Ok(mut trips) => {
            if trips.remove(name)
                && let Err(err) = write_names(state, &path, &trips)
            {
                if strict {
                    return Err(err);
                }
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not clear the watchdog hold of {name}: {err}"
                );
            }
            Ok(())
        }
        Err(err) => {
            if strict {
                return Err(MarkerError::Io(err));
            }
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not clear the watchdog hold of {name}: {err}"
            );
            Ok(())
        }
    }
}

pub fn clear_trip_record(state: &ProxyTunnelState, data_dir: &Path, name: &str) {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let _ = clear_trip_record_locked(state, data_dir, name, false);
}

/// Record or clear a stop in `HELD_MARKER` (`proxy_tunnel._set_held`).
pub fn set_held(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    on: bool,
    strict: bool,
    rewrite: bool,
    strict_trip: bool,
) -> Result<(), ProxyError> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let held_path = marker_path(data_dir, HELD_MARKER);
    let tripped_path = marker_path(data_dir, TRIPPED_MARKER);
    let pending = format!("{name}{WATCHDOG_CLEAR_SUFFIX}");

    let res: Result<(), MarkerError> = (|| {
        let mut names = read_names(&held_path)?;
        let mut flush_trip: Option<MarkerError> = None;
        let clear_trip_first =
            !on && strict && names.contains(name) && (strict_trip || names.contains(&pending));
        if clear_trip_first {
            if read_names(&tripped_path)?.contains(name) {
                let mark_res = if names.contains(&pending) {
                    flush_unchanged(state, &held_path)
                } else {
                    let mut with_pending = names.clone();
                    with_pending.insert(pending.clone());
                    write_names(state, &held_path, &with_pending)
                };
                if let Err(err) = mark_res {
                    return Err(MarkerError::Io(io::Error::other(err.to_string())));
                }
                names.insert(pending.clone());
            }
            if let Err(err) = clear_trip_record_locked(state, data_dir, name, true) {
                match err {
                    MarkerError::NotFlushed(_) => flush_trip = Some(err),
                    MarkerError::Io(_) => return Err(err),
                }
            }
        }
        if names.contains(name) == on && !rewrite && (on || !names.contains(&pending)) {
            flush_unchanged(state, &held_path)?;
        } else {
            if on {
                names.insert(name.to_owned());
            } else {
                names.remove(name);
                names.remove(&pending);
            }
            write_names(state, &held_path, &names)?;
        }
        if !on && !clear_trip_first {
            let _ = clear_trip_record_locked(state, data_dir, name, false);
        }
        if let Some(err) = flush_trip {
            return Err(err);
        }
        Ok(())
    })();

    match res {
        Ok(()) => Ok(()),
        Err(err) => {
            if !on && matches!(err, MarkerError::NotFlushed(_)) {
                state
                    .trips_unrecorded
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(name);
            }
            if strict {
                let stopped = if on { "yes" } else { "no" };
                match err {
                    MarkerError::NotFlushed(msg) => Err(ProxyError::RecordNotFlushed {
                        message: t(
                            "err.proxy_tunnel.could_not_record_good",
                            json!({"name": name, "stopped": stopped, "exc": msg}),
                        ),
                    }),
                    MarkerError::Io(io_err) => Err(ProxyError::tunnel(t(
                        "err.proxy_tunnel.could_not_record_left",
                        json!({"name": name, "stopped": stopped, "exc": io_err.to_string()}),
                    ))),
                }
            } else {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not clear the stop of {name}: {err}"
                );
                Ok(())
            }
        }
    }
}

/// Clear held marker for a start; returns `Ok(Some(msg))` when `_RecordNotFlushed` occurred
/// so the start proceeds and reports `durable: false` with a warning.
pub fn clear_held_for_start(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    strict_trip: bool,
) -> Result<Option<String>, ProxyError> {
    match set_held(state, data_dir, name, false, true, false, strict_trip) {
        Ok(()) => Ok(None),
        Err(ProxyError::RecordNotFlushed { message }) => Ok(Some(message)),
        Err(other) => Err(other),
    }
}

/// Read saved `name -> container_id` records from `CONTAINER_MARKER`.
pub fn recorded_containers(data_dir: &Path) -> BTreeMap<String, String> {
    match read_names(&marker_path(data_dir, CONTAINER_MARKER)) {
        Ok(lines) => lines
            .into_iter()
            .filter_map(|line| {
                let (k, v) = line.split_once('@')?;
                Some((k.to_owned(), v.to_owned()))
            })
            .collect(),
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read the saved proxied container IDs: {err}"
            );
            BTreeMap::new()
        }
    }
}

pub fn record_container(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    container_id: Option<&str>,
) {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = marker_path(data_dir, CONTAINER_MARKER);
    let prefix = format!("{name}@");
    let res: Result<(), MarkerError> = (|| {
        let records = read_names(&path)?;
        let mut kept: BTreeSet<String> = records
            .iter()
            .filter(|e| !e.starts_with(&prefix))
            .cloned()
            .collect();
        if let Some(cid) = container_id {
            kept.insert(format!("{name}@{cid}"));
            write_names(state, &path, &kept)?;
        } else if kept != records {
            write_names(state, &path, &kept)?;
        }
        Ok(())
    })();
    if let Err(err) = res {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not save the container ID of {name}: {err}"
        );
    }
}

pub fn saved_container(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    container_id: &str,
) -> bool {
    record_container(state, data_dir, name, Some(container_id));
    recorded_containers(data_dir).get(name).map(String::as_str) == Some(container_id)
}

pub fn created_key(name: &str, previous: &str, container_id: &str) -> String {
    format!("{name}@{previous}@{container_id}")
}

pub fn new_key(name: &str, container_id: &str) -> String {
    format!("{name}@{container_id}")
}

/// Add or remove a single key in a marker file (`proxy_tunnel._set_id`).
pub fn set_id(
    state: &ProxyTunnelState,
    data_dir: &Path,
    filename: &str,
    key: &str,
    on: bool,
    strict: bool,
) -> Result<bool, ProxyError> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = marker_path(data_dir, filename);
    let res: Result<(), MarkerError> = (|| {
        let mut keys = read_names(&path)?;
        if keys.contains(key) == on {
            flush_unchanged(state, &path)?;
            return Ok(());
        }
        if on {
            keys.insert(key.to_owned());
        } else {
            keys.remove(key);
        }
        write_names(state, &path, &keys)
    })();
    match res {
        Ok(()) => Ok(true),
        Err(err) => {
            if strict {
                Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.could_not_record_deploy_disk",
                    json!({"exc": err.to_string()}),
                )))
            } else {
                let preview: String = key.chars().take(40).collect();
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not update {filename} for {preview}: {err}"
                );
                Ok(false)
            }
        }
    }
}

pub fn record_created(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    previous: &str,
    container_id: &str,
) -> Result<(), ProxyError> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = marker_path(data_dir, CREATED_MARKER);
    let prefix = format!("{name}@");
    let res: Result<(), MarkerError> = (|| {
        let mut records: BTreeSet<String> = read_names(&path)?
            .into_iter()
            .filter(|line| !line.starts_with(&prefix))
            .collect();
        records.insert(created_key(name, previous, container_id));
        write_names(state, &path, &records)
    })();
    res.map_err(|_| {
        ProxyError::tunnel(t(
            "err.proxy_tunnel.could_not_record_created_container",
            json!({"name": name}),
        ))
    })
}

pub fn forget_created(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    previous: &str,
    container_id: &str,
) {
    let _ = set_id(
        state,
        data_dir,
        CREATED_MARKER,
        &created_key(name, previous, container_id),
        false,
        false,
    );
}

pub fn recorded_failed(data_dir: &Path, name: &str, cid: &str) -> io::Result<bool> {
    let failed = read_names(&marker_path(data_dir, FAILED_MARKER))?;
    if failed.contains(cid) {
        return Ok(true);
    }
    let new = read_names(&marker_path(data_dir, NEW_MARKER))?;
    Ok(new.contains(name) || new.contains(&new_key(name, cid)))
}

pub fn bind_new(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    container_id: &str,
) -> Result<(), ProxyError> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let path = marker_path(data_dir, NEW_MARKER);
    let res: Result<(), MarkerError> = (|| {
        let mut keys = read_names(&path)?;
        keys.remove(name);
        keys.insert(new_key(name, container_id));
        write_names(state, &path, &keys)
    })();
    res.map_err(|err| {
        ProxyError::tunnel(t(
            "err.proxy_tunnel.could_not_record_deploy_disk",
            json!({"exc": err.to_string()}),
        ))
    })
}

/// Clear all markers for a removed copy (`proxy_tunnel._forget_removed_copy`).
pub fn forget_removed_copy(state: &ProxyTunnelState, data_dir: &Path, name: &str) {
    state
        .trips_unrecorded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(name);
    let _ = set_held(state, data_dir, name, false, false, false, false);
    record_container(state, data_dir, name, None);
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let move_path = marker_path(data_dir, MOVE_MARKER);
    let prefix = format!("{name}@");
    let res: Result<(), MarkerError> = (|| {
        let records = read_names(&move_path)?;
        let kept: BTreeSet<String> = records
            .iter()
            .filter(|r| !r.starts_with(&prefix))
            .cloned()
            .collect();
        if kept == records {
            return Ok(());
        }
        let held_set = read_names(&marker_path(data_dir, HELD_MARKER))?;
        let pending = format!("{name}{WATCHDOG_CLEAR_SUFFIX}");
        let tripped_set = read_names(&marker_path(data_dir, TRIPPED_MARKER))?;
        let containers = read_names(&marker_path(data_dir, CONTAINER_MARKER))?;
        if !held_set.contains(name)
            && !held_set.contains(&pending)
            && !tripped_set.contains(name)
            && !containers.iter().any(|k| k.starts_with(&prefix))
        {
            write_names(state, &move_path, &kept)?;
        }
        Ok(())
    })();
    if let Err(err) = res {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not clear the removed move of {name}: {err}"
        );
    }
}

/// Whether `name` has a pending promotion in `PROMOTION_MARKER`.
pub fn promotion_pending(data_dir: &Path, final_name: &str) -> bool {
    let prefix = format!("{final_name}@");
    match read_names(&marker_path(data_dir, PROMOTION_MARKER)) {
        Ok(records) => records.iter().any(|r| r.starts_with(&prefix)),
        Err(_) => true,
    }
}

/// Record a `name@previous@container_id[@phase]` pair atomically, replacing any prior entry for `name`.
///
/// For the first record of a promotion or move (`check_downgrade == true`), refuses under `held_lock`
/// if a downgrade hold is active.
#[allow(clippy::too_many_arguments)]
pub fn record_pair(
    state: &ProxyTunnelState,
    data_dir: &Path,
    filename: &str,
    name: &str,
    previous: &str,
    container_id: &str,
    phase: &str,
    check_downgrade: bool,
) -> Result<(), ProxyError> {
    let path = marker_path(data_dir, filename);
    let prefix = format!("{name}@");
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    let existing = read_names(&path).map_err(|_| {
        ProxyError::tunnel(t(
            "err.proxy_tunnel.could_not_record_created_container",
            json!({"name": name}),
        ))
    })?;
    let is_first = check_downgrade && !existing.iter().any(|line| line.starts_with(&prefix));
    if is_first
        && state
            .downgrade
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    {
        return Err(ProxyError::tunnel(t(
            "err.proxy_tunnel.downgrade_running",
            json!({"name": name}),
        )));
    }
    let mut records: BTreeSet<String> = existing
        .into_iter()
        .filter(|line| !line.starts_with(&prefix))
        .collect();
    let key = created_key(name, previous, container_id);
    let entry = if phase.is_empty() {
        key
    } else {
        format!("{key}@{phase}")
    };
    records.insert(entry);
    write_names(state, &path, &records).map_err(|_| {
        ProxyError::tunnel(t(
            "err.proxy_tunnel.could_not_record_created_container",
            json!({"name": name}),
        ))
    })?;
    Ok(())
}

/// Read the single move record for `name` as `(full_key, old_id, clone_id, phase)`.
pub fn move_record(
    data_dir: &Path,
    name: &str,
) -> Result<(String, String, String, String), ProxyError> {
    let prefix = format!("{name}@");
    let names = read_names(&marker_path(data_dir, MOVE_MARKER)).map_err(|_| {
        ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": name}),
            ),
        }
    })?;
    let matching: Vec<String> = names
        .into_iter()
        .filter(|k| k.starts_with(&prefix))
        .collect();
    if matching.len() != 1 {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": name}),
            ),
        });
    }
    let full = matching.into_iter().next().unwrap();
    let fields: Vec<&str> = full.split('@').collect();
    if fields.len() != 3 && fields.len() != 4 {
        return Err(ProxyError::RecoveryConflict {
            message: t(
                "err.proxy_tunnel.recovery_skipped_move_record_cannot",
                json!({"name": name}),
            ),
        });
    }
    let old_id = fields[1].to_owned();
    let clone_id = fields[2].to_owned();
    let phase = fields.get(3).copied().unwrap_or("").to_owned();
    Ok((full, old_id, clone_id, phase))
}

/// Flush the unchanged `.proxied_moves` file to disk (`_flush_move_commit`).
pub fn flush_move_commit(state: &ProxyTunnelState, data_dir: &Path) -> Result<(), MarkerError> {
    let _guard = state.held_lock.lock().unwrap_or_else(|e| e.into_inner());
    flush_unchanged(state, &marker_path(data_dir, MOVE_MARKER))
}

/// Copies and tunnels whose move or promotion is recorded as half done (`half_done_changes`).
pub fn half_done_changes(data_dir: &Path) -> io::Result<Vec<String>> {
    let mut pending = BTreeSet::new();
    for file in [MOVE_MARKER, PROMOTION_MARKER] {
        for record in read_names(&marker_path(data_dir, file))? {
            if let Some(name) = record.split('@').next()
                && !name.is_empty()
            {
                pending.insert(name.to_owned());
            }
        }
    }
    for name in watchdog_clears(data_dir)? {
        pending.insert(name);
    }
    Ok(pending.into_iter().collect())
}

/// Remove every move record matching `name@old_id@clone_id[@...]` and return whether all cleared.
pub fn clear_move_records(
    state: &ProxyTunnelState,
    data_dir: &Path,
    name: &str,
    old_id: &str,
    clone_id: &str,
) -> io::Result<bool> {
    let path = marker_path(data_dir, MOVE_MARKER);
    let prefix = format!("{name}@{old_id}@{clone_id}");
    let entries = read_names(&path)?;
    let mut all_ok = true;
    for key in entries {
        let mut parts = key.split('@');
        if parts.next() == Some(name)
            && parts.next() == Some(old_id)
            && parts.next() == Some(clone_id)
            && key.starts_with(&prefix)
            && !matches!(
                set_id(state, data_dir, MOVE_MARKER, &key, false, false),
                Ok(true)
            )
        {
            all_ok = false;
        }
    }
    Ok(all_ok)
}
