//! Per-copy heartbeat traffic counters and cross-process send serialization (**F29**).
//!
//! Matches Go `heartbeat_traffic.go`:
//! - Maps live container readings (`ContainerInfo`) and proxied copies (`ProxiedCopy`)
//!   into the heartbeat payload shape (`HeartbeatContainer`, `HeartbeatProxied`).
//! - Shortens full 64-char hex Docker IDs to 12 chars while keeping non-hex (native) IDs intact.
//! - Serializes readings across the window and background helper via `<dataDir>/heartbeat.lock`
//!   so the server receives traffic counter readings in the order they were taken.
//! - If listing containers fails, keeps stored copies and sets `containers_listed = Some(false)`.
//! - If listing proxied copies fails, sets `proxied = None` so the server does not treat them as gone.

use crate::protocol::{HeartbeatContainer, HeartbeatPayload, HeartbeatProxied};
use cashpilot_desktop_app::ContainerInfo;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Snapshot of a proxied copy and its tunnel's traffic counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxiedCopyInfo {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub container_id: String,
    pub tunnel_status: String,
    pub tunnel_container_id: String,
    pub tunnel_started_at: String,
    pub exit_ip: String,
    pub exit_country: String,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
    pub proxy_id: i64,
}

/// Shorten a 64-character hex Docker container ID to its 12-character short ID.
/// Any non-64-hex ID (such as a native process identifier) is returned unchanged.
pub fn short_container_id(id: &str) -> String {
    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        id[..12].to_owned()
    } else {
        id.to_owned()
    }
}

/// Convert live [`ContainerInfo`] readings into [`HeartbeatContainer`] entries.
pub fn heartbeat_containers(infos: &[ContainerInfo]) -> Vec<HeartbeatContainer> {
    let mut out = Vec::with_capacity(infos.len());
    for c in infos {
        if c.slug.is_empty() {
            continue;
        }
        let (rx, tx) = match (c.net_rx_bytes, c.net_tx_bytes) {
            (Some(r), Some(t)) => (Some(r), Some(t)),
            _ => (None, None),
        };
        out.push(HeartbeatContainer {
            slug: c.slug.clone(),
            name: c.name.clone(),
            status: c.status.clone(),
            container_id: short_container_id(&c.container_id),
            instance: c.instance.max(1) as i32,
            cpu_percent: if c.cpu_known {
                Some(c.cpu_percent)
            } else {
                None
            },
            memory_mb: if c.memory_known {
                Some(c.memory_mb)
            } else {
                None
            },
            net_rx_bytes: rx,
            net_tx_bytes: tx,
        });
    }
    out
}

/// Convert live [`ProxiedCopyInfo`] readings into [`HeartbeatProxied`] entries.
pub fn heartbeat_proxied(copies: &[ProxiedCopyInfo]) -> Vec<HeartbeatProxied> {
    let mut out = Vec::with_capacity(copies.len());
    for c in copies {
        if c.slug.is_empty() {
            continue;
        }
        let (rx, tx) = match (c.net_rx_bytes, c.net_tx_bytes) {
            (Some(r), Some(t)) => (Some(r), Some(t)),
            _ => (None, None),
        };
        out.push(HeartbeatProxied {
            slug: c.slug.clone(),
            name: c.name.clone(),
            status: c.status.clone(),
            container_id: short_container_id(&c.container_id),
            tunnel_status: c.tunnel_status.clone(),
            tunnel_container_id: short_container_id(&c.tunnel_container_id),
            tunnel_started_at: c.tunnel_started_at.clone(),
            exit_ip: c.exit_ip.clone(),
            exit_country: c.exit_country.clone(),
            net_rx_bytes: rx,
            net_tx_bytes: tx,
        });
    }
    out
}

/// RAII guard holding the cross-process `heartbeat.lock` turn.
pub struct HeartbeatSendTurn {
    file: Option<File>,
}

impl HeartbeatSendTurn {
    pub fn acquired(&self) -> bool {
        self.file.is_some()
    }
}

impl Drop for HeartbeatSendTurn {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            let _ = f.unlock();
        }
    }
}

/// Acquire `<data_dir>/heartbeat.lock` up to `wait` so the window and helper serialize sends.
pub fn acquire_heartbeat_turn(lock_path: &Path, wait: Duration) -> HeartbeatSendTurn {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
    else {
        return HeartbeatSendTurn { file: None };
    };
    let deadline = Instant::now() + wait;
    loop {
        if file.try_lock().is_ok() {
            return HeartbeatSendTurn { file: Some(file) };
        }
        if Instant::now() >= deadline {
            return HeartbeatSendTurn { file: None };
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// [`acquire_heartbeat_turn`] for a caller on a Tokio runtime: the retries wait on the
/// async timer, so a heartbeat that holds the turn while it awaits its reply on the same
/// thread can still finish and let go. A cancel stops the wait and returns no turn.
pub async fn acquire_heartbeat_turn_async(
    lock_path: &Path,
    wait: Duration,
    cancel: &tokio_util::sync::CancellationToken,
) -> HeartbeatSendTurn {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
    else {
        return HeartbeatSendTurn { file: None };
    };
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if cancel.is_cancelled() {
            return HeartbeatSendTurn { file: None };
        }
        if file.try_lock().is_ok() {
            return HeartbeatSendTurn { file: Some(file) };
        }
        if tokio::time::Instant::now() >= deadline {
            return HeartbeatSendTurn { file: None };
        }
        tokio::select! {
            _ = cancel.cancelled() => return HeartbeatSendTurn { file: None },
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
}

/// A live reading taken only once the heartbeat turn is held (the `list` and `proxied`
/// functions Go `withLiveUnits` takes).
pub struct LiveReading<T>(Arc<dyn Fn() -> Result<Vec<T>, String> + Send + Sync>);

impl<T> LiveReading<T> {
    pub fn new(read: impl Fn() -> Result<Vec<T>, String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    pub fn read(&self) -> Result<Vec<T>, String> {
        (self.0)()
    }
}

impl<T> Clone for LiveReading<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> std::fmt::Debug for LiveReading<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveReading")
    }
}

/// Populate `payload` with live container and proxied traffic counters while holding the turn.
///
/// The counters are read only after the turn is taken (Go `withLiveUnits`,
/// heartbeat_traffic.go:50-70). Read before it, a reading could be older than the one
/// the other process already sent, and the server would see the counters go backwards.
pub fn apply_live_units(
    lock_path: &Path,
    wait: Duration,
    payload: &mut HeartbeatPayload,
    list: impl FnOnce() -> Result<Vec<ContainerInfo>, String>,
    proxied: impl FnOnce() -> Result<Vec<ProxiedCopyInfo>, String>,
) -> HeartbeatSendTurn {
    // Nothing read yet for this turn: a payload used before keeps no old readings.
    payload.system_info.containers_listed = Some(false);
    payload.system_info.proxied = None;
    let turn = acquire_heartbeat_turn(lock_path, wait);
    if !turn.acquired() {
        return turn;
    }
    fill_live_units(payload, list, proxied);
    turn
}

/// [`apply_live_units`] with the turn taken by [`acquire_heartbeat_turn_async`].
pub async fn apply_live_units_async(
    lock_path: &Path,
    wait: Duration,
    cancel: &tokio_util::sync::CancellationToken,
    payload: &mut HeartbeatPayload,
    list: impl FnOnce() -> Result<Vec<ContainerInfo>, String>,
    proxied: impl FnOnce() -> Result<Vec<ProxiedCopyInfo>, String>,
) -> HeartbeatSendTurn {
    payload.system_info.containers_listed = Some(false);
    payload.system_info.proxied = None;
    let turn = acquire_heartbeat_turn_async(lock_path, wait, cancel).await;
    if !turn.acquired() {
        return turn;
    }
    fill_live_units(payload, list, proxied);
    turn
}

fn fill_live_units(
    payload: &mut HeartbeatPayload,
    list: impl FnOnce() -> Result<Vec<ContainerInfo>, String>,
    proxied: impl FnOnce() -> Result<Vec<ProxiedCopyInfo>, String>,
) {
    if let Ok(infos) = list() {
        payload.containers = heartbeat_containers(&infos);
        payload.system_info.containers_listed = Some(true);
    }
    if let Ok(copies) = proxied() {
        payload.system_info.proxied = Some(heartbeat_proxied(&copies));
    } else {
        payload.system_info.proxied = None;
    }
}
