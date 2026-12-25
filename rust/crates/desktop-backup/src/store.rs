//! The Desktop database rows this crate reads and writes, on the schema
//! `cashpilot-store-desktop` already creates. Port of Go `internal/store/state_backups.go`
//! and the `FleetDevices` / `GetDeployment` reads it needs.
//!
//! A write takes the transaction of [`crate::host::AppContext::write`], so none of them can
//! go around the store's writer lock.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::status::{Confirmation, parse_rfc3339, rfc3339};

/// Record the user's word that `slug`'s state is backed up (Go `ConfirmStateBackup`).
pub fn confirm_state_backup(
    tx: &Transaction<'_>,
    slug: &str,
    state_id: &str,
    method: &str,
    at: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO state_backups(slug, state_id, method, confirmed_at) VALUES(?1, ?2, ?3, ?4) \
         ON CONFLICT(slug) DO UPDATE SET state_id=excluded.state_id, method=excluded.method, \
         confirmed_at=excluded.confirmed_at",
        params![slug, state_id, method, rfc3339(at)],
    )?;
    Ok(())
}

/// Withdraw a confirmation (Go `ClearStateBackup`).
pub fn clear_state_backup(tx: &Transaction<'_>, slug: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM state_backups WHERE slug = ?1", params![slug])?;
    Ok(())
}

/// `slug`'s confirmation, or `None` (Go `StateBackup`). An unreadable time stays unset,
/// which judges as expired: unknown must never read as confirmed.
pub fn state_backup(conn: &Connection, slug: &str) -> rusqlite::Result<Option<Confirmation>> {
    conn.query_row(
        "SELECT slug, state_id, method, confirmed_at FROM state_backups WHERE slug = ?1",
        params![slug],
        |r| {
            let at: String = r.get(3)?;
            Ok(Confirmation {
                slug: r.get(0)?,
                state_id: r.get(1)?,
                method: r.get(2)?,
                confirmed_at: parse_rfc3339(&at),
            })
        },
    )
    .optional()
}

/// Record that this app saved the file with this SHA-256 (Go `RecordExportedBackup`).
pub fn record_exported_backup(
    tx: &Transaction<'_>,
    sha256: &str,
    slug: &str,
    at: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO exported_backups(sha256, slug, exported_at) VALUES(?1, ?2, ?3) \
         ON CONFLICT(sha256) DO NOTHING",
        params![sha256, slug, rfc3339(at)],
    )?;
    Ok(())
}

/// The service this app saved the file with this SHA-256 for (Go `ExportedBackup`).
pub fn exported_backup(conn: &Connection, sha256: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT slug FROM exported_backups WHERE sha256 = ?1",
        params![sha256],
        |r| r.get(0),
    )
    .optional()
}

/// Whether `slug` has a deployment row (Go `GetDeployment`'s `ok`).
pub fn is_deployed(conn: &Connection, slug: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM deployments WHERE slug = ?1",
        params![slug],
        |_| Ok(()),
    )
    .optional()
    .map(|r| r.is_some())
}

/// One fleet device's name and the services it reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetDevice {
    pub name: String,
    pub services: Vec<String>,
}

/// Every fleet device, strictly: a service list that does not read is an error, never
/// an empty list (Go `FleetDevices`, `readFleetDevices(true)`).
pub fn fleet_devices(conn: &Connection) -> Result<Vec<FleetDevice>, String> {
    let mut stmt = conn
        .prepare("SELECT name, services FROM fleet_devices ORDER BY kind, name")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (name, raw) = row.map_err(|e| e.to_string())?;
        let services: Option<Vec<String>> = serde_json::from_str(&raw)
            .map_err(|e| format!("fleet device {name}: its service list does not read ({e})"))?;
        out.push(FleetDevice {
            name,
            services: services.unwrap_or_default(),
        });
    }
    Ok(out)
}
