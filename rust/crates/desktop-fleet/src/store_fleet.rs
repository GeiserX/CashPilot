//! SQLite fleet storage operations over `cashpilot-store-desktop`'s schema.
//!
//! Matches Go `internal/store/store.go` (fleet devices, heartbeats, key state,
//! effective offline grace) and `internal/store/fleet_commands.go` (encrypted
//! per-worker command keys, fleet reports, `MarkFleetCopy`).

use crate::db::in_transaction;
use crate::miners::MinerSnapshot;
use cashpilot_desktop_app::{decrypt_field, encrypt_field};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_desktop_runtime::keychain::Secret;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub use cashpilot_desktop_runtime::fleet_times::{
    FLEET_OFFLINE_AFTER_MOBILE_SECS, FLEET_OFFLINE_AFTER_SECS, FLEET_REAP_AFTER_SECS,
    fleet_offline_after_secs,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetDevice {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub endpoint: String,
    pub os: String,
    pub arch: String,
    pub status: String,
    pub services: Vec<String>,
    pub last_seen: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub egress_ip: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetContainer {
    pub slug: String,
    pub status: String,
    pub instance: i32,
    pub managed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetReport {
    #[serde(default)]
    pub client_id: String,
    // Go stores a nil slice as null, for example when MarkFleetCopy writes the first report.
    #[serde(default, deserialize_with = "crate::hub::null_to_default")]
    pub containers: Vec<FleetContainer>,
    #[serde(default, deserialize_with = "crate::hub::null_to_default")]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gpu_grants: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miners: Option<MinerSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDeviceLinkRow {
    pub slug: String,
    pub device_id: String,
    pub attempts: i64,
    pub first_at: i64,
    pub next_at: i64,
    pub gave_up: bool,
}

/// SHA-256 hex digest of a fleet or per-worker key (matches Go `store.HashFleetKey`).
pub fn hash_fleet_key(key: &str) -> String {
    let sum = Sha256::digest(key.as_bytes());
    hex::encode(sum)
}

/// Compute effective status reflecting the offline grace window (matches Go `store.EffectiveFleetStatus`).
pub fn effective_fleet_status(
    status: &str,
    last_seen: &str,
    offline_after_secs: i64,
    now: DateTime<Utc>,
) -> String {
    if status != "online" {
        return status.to_owned();
    }
    let Ok(ts) = DateTime::parse_from_rfc3339(last_seen) else {
        return status.to_owned();
    };
    if now.signed_duration_since(ts.with_timezone(&Utc)) > Duration::seconds(offline_after_secs) {
        "offline".to_owned()
    } else {
        "online".to_owned()
    }
}

/// Whether a device was silent for longer than [`FLEET_REAP_AFTER_SECS`]. An older version
/// deletes such a device. Its row stays here because its key is only there, so what must
/// follow the live fleet asks this. A device that never reported is not silent.
pub fn long_silent(last_seen: &str, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(last_seen).is_ok_and(|seen| {
        now.signed_duration_since(seen.with_timezone(&Utc))
            > Duration::seconds(FLEET_REAP_AFTER_SECS)
    })
}

/// Read a `fleet_devices.services` value as Go's `json.Unmarshal` into a `[]string`
/// does. Go stores `null` for a device that reported no services (`heartbeatServices`
/// returns nil, fleet_server.go:536-554, and `UpsertFleetHeartbeat` marshals it,
/// internal/store/store.go:1109), and unmarshalling `null` gives an empty list. Any
/// other value that is not a list of strings is an error, as in Go.
fn decode_services(raw: &str) -> Result<Vec<String>, serde_json::Error> {
    Ok(serde_json::from_str::<Option<Vec<String>>>(raw)?.unwrap_or_default())
}

/// List all remote fleet devices ordered by `id ASC`.
pub fn list_fleet_devices(conn: &Connection) -> Result<Vec<FleetDevice>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, kind, endpoint, os, arch, status, services, last_seen, egress_ip \
             FROM fleet_devices ORDER BY id ASC",
        )
        .map_err(|e| format!("prepare list_fleet_devices: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            let services_raw: String = row.get(7)?;
            let services = decode_services(&services_raw).unwrap_or_default();
            Ok(FleetDevice {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                endpoint: row.get(3)?,
                os: row.get(4)?,
                arch: row.get(5)?,
                status: row.get(6)?,
                services,
                last_seen: row.get(8)?,
                egress_ip: row.get(9)?,
            })
        })
        .map_err(|e| format!("query list_fleet_devices: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("scan fleet_device: {e}"))?);
    }
    Ok(out)
}

/// Upsert a manually added fleet device by `(kind, name)` (or by `id` if `id > 0`).
pub fn upsert_fleet_device(
    conn: &Connection,
    mut device: FleetDevice,
) -> Result<FleetDevice, String> {
    let services_raw =
        serde_json::to_string(&device.services).map_err(|e| format!("encode services: {e}"))?;
    if device.id > 0 {
        conn.execute(
            "UPDATE fleet_devices \
             SET name = ?1, kind = ?2, endpoint = ?3, os = ?4, arch = ?5, status = ?6, \
                 services = ?7, last_seen = ?8, updated_at = datetime('now') \
             WHERE id = ?9",
            params![
                device.name,
                device.kind,
                device.endpoint,
                device.os,
                device.arch,
                device.status,
                services_raw,
                device.last_seen,
                device.id
            ],
        )
        .map_err(|e| format!("update fleet_device: {e}"))?;
        return Ok(device);
    }
    let id: i64 = conn
        .query_row(
            "INSERT INTO fleet_devices(name, kind, endpoint, os, arch, status, services, last_seen, created_at, updated_at) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, datetime('now'), datetime('now')) \
             ON CONFLICT(kind, name) DO UPDATE SET \
                 endpoint = excluded.endpoint, \
                 os = excluded.os, \
                 arch = excluded.arch, \
                 status = excluded.status, \
                 services = excluded.services, \
                 last_seen = excluded.last_seen, \
                 updated_at = datetime('now') \
             RETURNING id",
            params![
                device.name,
                device.kind,
                device.endpoint,
                device.os,
                device.arch,
                device.status,
                services_raw,
                device.last_seen,
            ],
            |row| row.get(0),
        )
        .map_err(|e| format!("upsert fleet_device: {e}"))?;
    device.id = id;
    Ok(device)
}

/// Upsert a fleet device from a live heartbeat, preserving existing `egress_ip` when empty.
pub fn upsert_fleet_heartbeat(
    conn: &Connection,
    mut device: FleetDevice,
) -> Result<FleetDevice, String> {
    let services_raw =
        serde_json::to_string(&device.services).map_err(|e| format!("encode services: {e}"))?;
    let id: i64 = conn
        .query_row(
            "INSERT INTO fleet_devices(name, kind, endpoint, os, arch, status, services, last_seen, egress_ip, created_at, updated_at) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, datetime('now'), datetime('now')) \
             ON CONFLICT(kind, name) DO UPDATE SET \
                 endpoint = excluded.endpoint, \
                 os = excluded.os, \
                 arch = excluded.arch, \
                 status = excluded.status, \
                 services = excluded.services, \
                 last_seen = excluded.last_seen, \
                 egress_ip = CASE WHEN excluded.egress_ip != '' THEN excluded.egress_ip ELSE fleet_devices.egress_ip END, \
                 updated_at = datetime('now') \
             RETURNING id",
            params![
                device.name,
                device.kind,
                device.endpoint,
                device.os,
                device.arch,
                device.status,
                services_raw,
                device.last_seen,
                device.egress_ip,
            ],
            |row| row.get(0),
        )
        .map_err(|e| format!("upsert fleet_heartbeat: {e}"))?;
    device.id = id;
    Ok(device)
}

/// Delete a remote fleet device by `id`.
pub fn delete_fleet_device(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM fleet_devices WHERE id = ?1", params![id])
        .map_err(|e| format!("delete fleet_device: {e}"))?;
    Ok(())
}

/// Flip non-offline fleet devices past their offline cutoff to `'offline'` and
/// delete `'offline'` devices past `reap_after_secs` that have no key, inside the
/// caller's write transaction (e.g. `Store::write`).
///
/// A device with a key stays, however long it is silent. Its key is stored only in this
/// row, so without the row the device would be refused when it comes back. Only
/// [`delete_fleet_device`] removes it.
///
/// `last_seen` is compared in fixed-width UTC via `strftime('%Y-%m-%dT%H:%M:%f', ...)`,
/// so non-timestamp placeholders such as `"not connected yet"` yield `NULL` and are
/// never swept.
pub fn sweep_stale_fleet_devices(
    tx: &Connection,
    offline_after_secs: i64,
    mobile_offline_after_secs: i64,
    reap_after_secs: i64,
    now: DateTime<Utc>,
) -> Result<(u64, u64), String> {
    let offline_cutoff = (now - Duration::seconds(offline_after_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mobile_cutoff = (now - Duration::seconds(mobile_offline_after_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let reap_cutoff = (now - Duration::seconds(reap_after_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let offlined = tx
        .execute(
            "UPDATE fleet_devices SET status = 'offline', updated_at = datetime('now') \
             WHERE status != 'offline' \
               AND ((kind = 'mobile' AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?1)) \
                 OR (kind != 'mobile' AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?2)))",
            params![mobile_cutoff, offline_cutoff],
        )
        .map_err(|e| format!("sweep_stale_fleet_devices offline: {e}"))? as u64;

    let reaped = tx
        .execute(
            "DELETE FROM fleet_devices \
             WHERE status = 'offline' \
               AND api_key_hash = '' AND key_confirmed = 0 \
               AND strftime('%Y-%m-%dT%H:%M:%f', last_seen) < strftime('%Y-%m-%dT%H:%M:%f', ?1)",
            params![reap_cutoff],
        )
        .map_err(|e| format!("sweep_stale_fleet_devices reap: {e}"))? as u64;

    Ok((offlined, reaped))
}

/// Read `(api_key_hash, key_confirmed)` for `(kind, name)`.
pub fn fleet_device_key_state(
    conn: &Connection,
    kind: &str,
    name: &str,
) -> Result<(String, bool), String> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT api_key_hash, key_confirmed FROM fleet_devices WHERE kind = ?1 AND name = ?2",
            params![kind, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("query fleet_device_key_state: {e}"))?;
    Ok(row
        .map(|(h, c)| (h, c != 0))
        .unwrap_or_else(|| (String::new(), false)))
}

/// Store a freshly issued per-worker key (hash + AES-256-GCM encrypted copy, unconfirmed).
pub fn set_fleet_device_issued_key(
    conn: &Connection,
    master_key: &[u8; 32],
    kind: &str,
    name: &str,
    key: &str,
) -> Result<(), String> {
    let mk = MasterKey::from_bytes(master_key).map_err(|e| format!("invalid master key: {e}"))?;
    let sealed = encrypt_field(&mk, EncryptedColumn::FleetDevicesApiKeyEnc, key.as_bytes())
        .map_err(|e| format!("encrypt issued worker key: {e}"))?;
    let n = conn
        .execute(
            "UPDATE fleet_devices \
             SET api_key_hash = ?1, api_key_enc = ?2, key_confirmed = 0, updated_at = datetime('now') \
             WHERE kind = ?3 AND name = ?4",
            params![hash_fleet_key(key), sealed, kind, name],
        )
        .map_err(|e| format!("set_fleet_device_issued_key: {e}"))?;
    if n == 0 {
        return Err(format!(
            "set worker key: no fleet_devices row for ({kind:?}, {name:?})"
        ));
    }
    Ok(())
}

/// Mark a device's per-worker key as confirmed so the shared bootstrap key is refused.
pub fn confirm_fleet_device_key(conn: &Connection, kind: &str, name: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE fleet_devices SET key_confirmed = 1, updated_at = datetime('now') \
         WHERE kind = ?1 AND name = ?2",
        params![kind, name],
    )
    .map_err(|e| format!("confirm_fleet_device_key: {e}"))?;
    Ok(())
}

/// What this computer has to sign a command to a worker with.
#[derive(Debug, Clone)]
pub enum CommandKey {
    /// The worker's own key, which one of its heartbeats confirmed.
    Own(Secret),
    /// No heartbeat came with the worker's own key yet.
    Joining,
    /// It is confirmed, and this computer never kept it.
    Missing,
    /// It is confirmed and kept, and cannot be read.
    Unreadable,
}

/// The key for a command to worker `id`.
///
/// Go also sends the shared fleet key, to a worker whose own key is not confirmed. This does not:
/// a worker takes the shared key for enrollment only.
pub fn fleet_command_key(
    conn: &Connection,
    master_key: &[u8; 32],
    id: i64,
) -> Result<CommandKey, String> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT api_key_hash, api_key_enc, key_confirmed FROM fleet_devices WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("query fleet_command_key: {e}"))?;
    let Some((hash, sealed, confirmed)) = row else {
        return Err(format!("no fleet device {id}"));
    };
    if confirmed == 0 {
        return Ok(CommandKey::Joining);
    }
    if sealed.is_empty() || hash.is_empty() {
        return Ok(CommandKey::Missing);
    }
    let mk = MasterKey::from_bytes(master_key).map_err(|e| format!("invalid master key: {e}"))?;
    let raw = decrypt_field(&mk, EncryptedColumn::FleetDevicesApiKeyEnc, &sealed).ok();
    let raw = raw.and_then(|raw| String::from_utf8(raw).ok());
    Ok(match raw {
        Some(raw) if hash_fleet_key(&raw) == hash => CommandKey::Own(Secret::new(raw)),
        _ => CommandKey::Unreadable,
    })
}

/// Store the parsed `FleetReport` JSON for `(kind, name)`.
pub fn set_fleet_report(
    conn: &Connection,
    kind: &str,
    name: &str,
    report: &FleetReport,
) -> Result<(), String> {
    let raw = serde_json::to_string(report).map_err(|e| format!("encode fleet report: {e}"))?;
    conn.execute(
        "UPDATE fleet_devices SET report = ?1 WHERE kind = ?2 AND name = ?3",
        params![raw, kind, name],
    )
    .map_err(|e| format!("set_fleet_report: {e}"))?;
    Ok(())
}

/// Load every device's latest [`FleetReport`], keyed by device `id`.
pub fn fleet_reports(conn: &Connection) -> Result<BTreeMap<i64, FleetReport>, String> {
    let mut stmt = conn
        .prepare("SELECT id, report FROM fleet_devices WHERE report != ''")
        .map_err(|e| format!("prepare fleet_reports: {e}"))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("query fleet_reports: {e}"))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (id, raw) = row.map_err(|e| format!("scan fleet_report: {e}"))?;
        if let Ok(report) = serde_json::from_str::<FleetReport>(&raw) {
            out.insert(id, report);
        }
    }
    Ok(out)
}

/// Update one copy's status in a worker's stored [`FleetReport`] immediately after a command
/// (Go `Store.MarkFleetCopy`, internal/store/fleet_commands.go:162-226).
///
/// Passing `status == ""` removes the copy (and when `instance == 1`, removes every copy of `slug`).
/// A status for a copy the report does not list yet (a first deploy) adds it, and adds
/// `slug` to the device's services, so a copy the worker acknowledged counts before its
/// next heartbeat.
pub fn mark_fleet_copy(
    conn: &Connection,
    id: i64,
    slug: &str,
    instance: i32,
    status: &str,
) -> Result<(), String> {
    in_transaction(conn, |tx| {
        let instance = instance.max(1);
        let (raw, raw_services): (String, String) = tx
            .query_row(
                "SELECT report, services FROM fleet_devices WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| format!("mark_fleet_copy select: {e}"))?;
        let mut report: FleetReport = if raw.is_empty() {
            FleetReport::default()
        } else {
            match serde_json::from_str(&raw) {
                Ok(r) => r,
                Err(_) => return Ok(()),
            }
        };
        let mut kept = Vec::with_capacity(report.containers.len() + 1);
        let mut found = false;
        for mut c in report.containers {
            let n = c.instance.max(1);
            if c.slug == slug && status.is_empty() && (instance == 1 || n == instance) {
                continue;
            }
            if c.slug == slug && n == instance && !status.is_empty() {
                c.status = status.to_owned();
                found = true;
            }
            kept.push(c);
        }
        if !status.is_empty() && !found {
            kept.push(FleetContainer {
                slug: slug.to_owned(),
                status: status.to_owned(),
                instance,
                managed: true,
            });
        }
        report.containers = kept;
        let updated =
            serde_json::to_string(&report).map_err(|e| format!("encode updated report: {e}"))?;
        let mut new_services = None;
        if !status.is_empty() {
            let mut services: Vec<String> = if raw_services.is_empty() {
                Vec::new()
            } else {
                decode_services(&raw_services)
                    .map_err(|e| format!("mark_fleet_copy services: {e}"))?
            };
            if !services.iter().any(|s| s == slug) {
                services.push(slug.to_owned());
                new_services = Some(
                    serde_json::to_string(&services)
                        .map_err(|e| format!("encode services: {e}"))?,
                );
            }
        }
        match new_services {
            Some(services) => tx.execute(
                "UPDATE fleet_devices SET report = ?1, services = ?2 WHERE id = ?3",
                params![updated, services, id],
            ),
            None => tx.execute(
                "UPDATE fleet_devices SET report = ?1 WHERE id = ?2",
                params![updated, id],
            ),
        }
        .map_err(|e| format!("mark_fleet_copy update: {e}"))?;
        Ok(())
    })
}

/// Go `Store.DropFleetService` (internal/store/fleet_commands.go:128-160): take `slug`
/// off device `id`'s services at once, as removing its last copy there did.
pub fn drop_fleet_service(conn: &Connection, id: i64, slug: &str) -> Result<(), String> {
    in_transaction(conn, |tx| {
        let raw: String = tx
            .query_row(
                "SELECT services FROM fleet_devices WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| format!("drop_fleet_service select: {e}"))?;
        let services: Vec<String> = if raw.is_empty() {
            Vec::new()
        } else {
            decode_services(&raw).map_err(|e| format!("drop_fleet_service services: {e}"))?
        };
        let kept: Vec<&String> = services.iter().filter(|have| *have != slug).collect();
        let updated = serde_json::to_string(&kept).map_err(|e| format!("encode services: {e}"))?;
        tx.execute(
            "UPDATE fleet_devices SET services = ?1 WHERE id = ?2",
            params![updated, id],
        )
        .map_err(|e| format!("drop_fleet_service update: {e}"))?;
        Ok(())
    })
}

/// Go `Store.MarkRemoved` (internal/store/removed.go:54-57): record that the user removed
/// `slug`, so a balance left on its account no longer brings its account links back.
pub fn mark_removed(conn: &Connection, slug: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO removed_services(slug, removed_at) VALUES(?1, datetime('now'))",
        params![slug],
    )
    .map_err(|e| format!("mark removed: {e}"))?;
    Ok(())
}

/// Go `copiesLeft` (lead_workers.go:626-649): whether `slug` still has a copy, a local
/// deployment or a confirmed worker or phone whose services list it, online or not.
///
/// A device is confirmed when it is online or was seen with a valid RFC 3339 time (Go
/// `fleetInventoryConfirmed`, :613-624); a manual offline listing is not. Both reads
/// are strict, as Go's `Deployments` and `FleetDevices` are: a row that does not read
/// is an error, never "no copy".
pub fn copies_left(conn: &Connection, slug: &str) -> Result<bool, String> {
    if list_deployment_slugs(conn)?.iter().any(|s| s == slug) {
        return Ok(true);
    }
    let mut stmt = conn
        .prepare("SELECT name, status, services, last_seen FROM fleet_devices ORDER BY kind, name")
        .map_err(|e| format!("prepare copies_left: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| format!("query copies_left: {e}"))?;
    for r in rows {
        let (name, status, raw, last_seen) = r.map_err(|e| format!("scan fleet_device: {e}"))?;
        let services = decode_services(&raw)
            .map_err(|e| format!("fleet device {name}: its service list does not read ({e})"))?;
        let confirmed = status == "online" || DateTime::parse_from_rfc3339(&last_seen).is_ok();
        if confirmed && services.iter().any(|s| s == slug) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// List local deployment slugs from `deployments`.
pub fn list_deployment_slugs(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT slug FROM deployments ORDER BY slug ASC")
        .map_err(|e| format!("prepare list_deployment_slugs: {e}"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| format!("query list_deployment_slugs: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("scan deployment slug: {e}"))?);
    }
    Ok(out)
}

/// Check whether `slug` has a row in `deployments`.
pub fn has_deployment(conn: &Connection, slug: &str) -> Result<bool, String> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM deployments WHERE slug = ?1",
            params![slug],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("has_deployment: {e}"))?;
    Ok(found.is_some())
}

/// Go `Store.ClearRemoved` (`internal/store/removed.go`): `DELETE FROM removed_services
/// WHERE slug = ?`, called by `Manager.ClearRemovedMark` (`services/manager.go:1185-1191`)
/// after a deploy so a redeployed service is no longer shown as removed.
pub fn clear_removed(conn: &Connection, slug: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM removed_services WHERE slug = ?1",
        params![slug],
    )
    .map_err(|e| format!("clear removed mark: {e}"))?;
    Ok(())
}

/// List all rows in `pending_device_links`.
pub fn list_pending_device_links(conn: &Connection) -> Result<Vec<PendingDeviceLinkRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT slug, device_id, attempts, first_at, next_at, gave_up \
             FROM pending_device_links ORDER BY slug ASC, device_id ASC",
        )
        .map_err(|e| format!("prepare pending_device_links: {e}"))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(PendingDeviceLinkRow {
                slug: r.get(0)?,
                device_id: r.get(1)?,
                attempts: r.get(2)?,
                first_at: r.get(3)?,
                next_at: r.get(4)?,
                gave_up: r.get::<_, i64>(5)? != 0,
            })
        })
        .map_err(|e| format!("query pending_device_links: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("scan pending_device_link: {e}"))?);
    }
    Ok(out)
}

pub fn upsert_pending_device_link(
    conn: &Connection,
    row: &PendingDeviceLinkRow,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(slug, device_id) DO UPDATE SET \
             attempts = excluded.attempts, \
             first_at = excluded.first_at, \
             next_at = excluded.next_at, \
             gave_up = excluded.gave_up",
        params![
            row.slug,
            row.device_id,
            row.attempts,
            row.first_at,
            row.next_at,
            i64::from(row.gave_up),
        ],
    )
    .map_err(|e| format!("upsert pending_device_link: {e}"))?;
    Ok(())
}

pub fn update_pending_device_link(
    conn: &Connection,
    slug: &str,
    device_id: &str,
    attempts: i64,
    next_at: i64,
    gave_up: bool,
) -> Result<(), String> {
    conn.execute(
        "UPDATE pending_device_links \
         SET attempts = ?1, next_at = ?2, gave_up = ?3 \
         WHERE slug = ?4 AND device_id = ?5",
        params![attempts, next_at, i64::from(gave_up), slug, device_id],
    )
    .map_err(|e| format!("update pending_device_link: {e}"))?;
    Ok(())
}

pub fn delete_pending_device_link(
    conn: &Connection,
    slug: &str,
    device_id: &str,
) -> Result<(), String> {
    conn.execute(
        "DELETE FROM pending_device_links WHERE slug = ?1 AND device_id = ?2",
        params![slug, device_id],
    )
    .map_err(|e| format!("delete pending_device_link: {e}"))?;
    Ok(())
}

/// Delete `row` only while it is still the attempt that was read: a redeploy may have
/// reset the same `(slug, device_id)` meanwhile ([`upsert_pending_device_link`]).
/// `Ok(false)` when the row changed or is gone.
pub fn delete_pending_device_link_attempt(
    conn: &Connection,
    row: &PendingDeviceLinkRow,
) -> Result<bool, String> {
    let n = conn
        .execute(
            "DELETE FROM pending_device_links WHERE slug = ?1 AND device_id = ?2 \
             AND attempts = ?3 AND first_at = ?4 AND next_at = ?5 AND gave_up = ?6",
            params![
                row.slug,
                row.device_id,
                row.attempts,
                row.first_at,
                row.next_at,
                i64::from(row.gave_up),
            ],
        )
        .map_err(|e| format!("delete pending_device_link: {e}"))?;
    Ok(n > 0)
}

/// [`update_pending_device_link`], applied only while `row` is still the attempt that
/// was read. `Ok(false)` when the row changed or is gone.
pub fn update_pending_device_link_attempt(
    conn: &Connection,
    row: &PendingDeviceLinkRow,
    attempts: i64,
    next_at: i64,
    gave_up: bool,
) -> Result<bool, String> {
    let n = conn
        .execute(
            "UPDATE pending_device_links SET attempts = ?1, next_at = ?2, gave_up = ?3 \
             WHERE slug = ?4 AND device_id = ?5 \
             AND attempts = ?6 AND first_at = ?7 AND next_at = ?8 AND gave_up = ?9",
            params![
                attempts,
                next_at,
                i64::from(gave_up),
                row.slug,
                row.device_id,
                row.attempts,
                row.first_at,
                row.next_at,
                i64::from(row.gave_up),
            ],
        )
        .map_err(|e| format!("update pending_device_link: {e}"))?;
    Ok(n > 0)
}

pub fn record_runtime_event(
    conn: &Connection,
    slug: &str,
    event: &str,
    detail: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO runtime_events(slug, event, detail, created_at) \
         VALUES(?1, ?2, ?3, datetime('now'))",
        params![slug, event, detail],
    )
    .map_err(|e| format!("record_runtime_event: {e}"))?;
    Ok(())
}
