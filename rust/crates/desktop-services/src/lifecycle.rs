//! Service lifecycle operations, route gating, removal plans, drift ignore, and isolation
//! (S04, S05, S11–S20, S24, S25). Deploy callers keep copy-volume cleanup
//! diagnostics attached to later lifecycle errors.

use cashpilot_desktop_app::{DesktopApp, FenceStatus};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Environment variable that restricts this machine to proxied services only.
pub const PROXIED_ONLY_ENV: &str = "CASHPILOT_PROXIED_ONLY";

/// Result returned by `EnableIsolation` (S25).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolationResult {
    pub status: FenceStatus,
    #[serde(default)]
    pub moved: Vec<String>,
    #[serde(default)]
    pub failed: BTreeMap<String, String>,
}

/// Options for `deploy_service` / `deploy_service_leaving_route` (S04, S05).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DeployOptions {
    pub image: Option<String>,
    pub instances: Option<u32>,
    pub leave_route: bool,
    /// Deploy the tag the pinned image names (an image update, Go `FollowTag`).
    pub follow_tag: bool,
    pub expected_container: Option<String>,
    pub settle_seconds: u32,
    /// The build the update checked: a tag that moved since is refused (Go `ExpectImage`).
    pub expect_image: Option<String>,
    /// The owner's wallet choice for a service that keeps its seed in a file: `keep` (or
    /// empty), `import` or `generate` (Go `DeployOptions.Wallet.Mode`).
    pub wallet_mode: String,
    /// The pasted phrase for `import`. Never printed.
    pub wallet_phrase: String,
}

impl std::fmt::Debug for DeployOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeployOptions")
            .field("image", &self.image)
            .field("instances", &self.instances)
            .field("leave_route", &self.leave_route)
            .field("follow_tag", &self.follow_tag)
            .field("expected_container", &self.expected_container)
            .field("settle_seconds", &self.settle_seconds)
            .field("expect_image", &self.expect_image)
            .field("wallet_mode", &self.wallet_mode)
            .field(
                "wallet_phrase",
                &if self.wallet_phrase.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .finish()
    }
}

/// Error returned when a direct deploy/start is refused by the route gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RouteError {}

/// Report whether `CASHPILOT_PROXIED_ONLY` is enabled in the environment or config.
pub fn is_proxied_only(config_flag: Option<bool>) -> bool {
    if let Ok(raw) = std::env::var(PROXIED_ONLY_ENV) {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
        if matches!(lower.as_str(), "0" | "false" | "no" | "off") {
            return false;
        }
    }
    config_flag.unwrap_or(false)
}

/// Check whether `slug` may run directly from this machine's own IP.
/// Returns `Ok(Some(proxy_id))` when `leave_route` is true and a route exists to leave.
pub fn check_direct_allowed(
    app: &DesktopApp,
    slug: &str,
    service_name: &str,
    leave_route: bool,
    config_proxied_only: Option<bool>,
) -> Result<Option<i64>, RouteError> {
    if is_proxied_only(config_proxied_only) {
        return Err(RouteError {
            code: "proxied_only".to_owned(),
            message: format!(
                "This computer runs services only through a proxy ({PROXIED_ONLY_ENV} is set), so {service_name} was not started from its own IP."
            ),
        });
    }
    let route_id: Option<i64> = app
        .with_store(|store| {
            store
                .connection()
                .query_row("SELECT proxy_id FROM routes WHERE slug = ?1", [slug], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(|e| e.to_string())
        })
        .map_err(|e| RouteError {
            code: "route_unknown".to_owned(),
            message: format!(
                "Could not read whether {service_name} runs through a proxy ({e}), so it was not started from this computer's own IP."
            ),
        })?
        .map_err(|e| RouteError {
            code: "route_unknown".to_owned(),
            message: format!(
                "Could not read whether {service_name} runs through a proxy ({e}), so it was not started from this computer's own IP."
            ),
        })?;

    if let Some(proxy_id) = route_id {
        if !leave_route {
            return Err(RouteError {
                code: "route_locked".to_owned(),
                message: format!(
                    "{service_name} runs through a proxy on this computer. Confirm leaving its route to run it from this computer's own IP."
                ),
            });
        }
        return Ok(Some(proxy_id));
    }
    Ok(None)
}

/// Remove the saved proxy route for `slug` after leaving it.
pub fn clear_route(app: &DesktopApp, slug: &str) -> Result<(), String> {
    app.with_store_mut(|store| {
        store
            .connection()
            .execute("DELETE FROM routes WHERE slug = ?1", [slug])
            .map_err(|e| format!("delete route for {slug}: {e}"))?;
        Ok(())
    })?
}

/// Upsert a deployment row in SQLite `deployments`.
#[allow(clippy::too_many_arguments)]
pub fn upsert_deployment(
    app: &DesktopApp,
    slug: &str,
    container_id: &str,
    name: &str,
    image: &str,
    status: &str,
    runtime_kind: &str,
    custom_image: &str,
    instances: u32,
) -> Result<cashpilot_desktop_app::DeploymentRecord, String> {
    let now = Utc::now().to_rfc3339();
    app.with_store_mut(|store| {
        let conn = store.connection();
        conn.execute(
            "INSERT INTO deployments (slug, container_id, name, image, status, runtime, custom_image, instances, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
             ON CONFLICT(slug) DO UPDATE SET
               container_id = excluded.container_id,
               name = excluded.name,
               image = excluded.image,
               status = excluded.status,
               runtime = excluded.runtime,
               custom_image = excluded.custom_image,
               instances = excluded.instances,
               updated_at = excluded.updated_at",
            params![
                slug,
                container_id,
                name,
                image,
                status,
                runtime_kind,
                custom_image,
                instances as i64,
                now
            ],
        )
        .map_err(|e| format!("upsert deployment {slug}: {e}"))?;
        let _ = conn.execute("DELETE FROM removed_services WHERE slug = ?1", [slug]);
        read_deployment_conn(conn, slug)?
            .ok_or_else(|| format!("deployment {slug} missing after upsert"))
    })?
}

/// Update only the `status` column of a deployment row.
pub fn update_deployment_status(app: &DesktopApp, slug: &str, status: &str) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    app.with_store_mut(|store| {
        store
            .connection()
            .execute(
                "UPDATE deployments SET status = ?1, updated_at = ?2 WHERE slug = ?3",
                params![status, now, slug],
            )
            .map_err(|e| format!("update deployment status {slug}: {e}"))?;
        Ok(())
    })?
}

/// Delete a deployment row and record a tombstone in `removed_services`.
pub fn delete_deployment_record(app: &DesktopApp, slug: &str) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    app.with_store_mut(|store| {
        let conn = store.connection();
        conn.execute("DELETE FROM deployments WHERE slug = ?1", [slug])
            .map_err(|e| format!("delete deployment {slug}: {e}"))?;
        conn.execute(
            "INSERT OR REPLACE INTO removed_services (slug, removed_at) VALUES (?1, ?2)",
            params![slug, now],
        )
        .map_err(|e| format!("insert removed_services {slug}: {e}"))?;
        Ok(())
    })?
}

/// Read a single deployment row by slug.
pub fn get_deployment(
    app: &DesktopApp,
    slug: &str,
) -> Result<Option<cashpilot_desktop_app::DeploymentRecord>, String> {
    app.with_store(|store| read_deployment_conn(store.connection(), slug))?
}

/// List all deployments ordered by slug.
pub fn list_deployments(
    app: &DesktopApp,
) -> Result<Vec<cashpilot_desktop_app::DeploymentRecord>, String> {
    app.with_store(|store| {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT slug, container_id, name, image, status, runtime, cpu_percent, memory_mb,
                        custom_image, instances, wallet_address, created_at, updated_at
                 FROM deployments ORDER BY slug",
            )
            .map_err(|e| format!("prepare list deployments: {e}"))?;
        let rows = stmt
            .query_map([], map_deployment_row)
            .map_err(|e| format!("query deployments: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read deployment row: {e}"))
    })?
}

/// Record an audit event in `runtime_events`.
pub fn record_runtime_event(app: &DesktopApp, slug: &str, event: &str, detail: &str) {
    let now = Utc::now().to_rfc3339();
    let _ = app.with_store_mut(|store| {
        let _ = store.connection().execute(
            "INSERT INTO runtime_events (slug, event, detail, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![slug, event, detail, now],
        );
    });
}

fn read_deployment_conn(
    conn: &rusqlite::Connection,
    slug: &str,
) -> Result<Option<cashpilot_desktop_app::DeploymentRecord>, String> {
    conn.query_row(
        "SELECT slug, container_id, name, image, status, runtime, cpu_percent, memory_mb,
                custom_image, instances, wallet_address, created_at, updated_at
         FROM deployments WHERE slug = ?1",
        [slug],
        map_deployment_row,
    )
    .optional()
    .map_err(|e| format!("read deployment {slug}: {e}"))
}

fn map_deployment_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<cashpilot_desktop_app::DeploymentRecord> {
    Ok(cashpilot_desktop_app::DeploymentRecord {
        slug: row.get(0)?,
        container_id: row.get(1)?,
        name: row.get(2)?,
        image: row.get(3)?,
        status: row.get(4)?,
        runtime: row.get(5)?,
        cpu_percent: row.get(6)?,
        memory_mb: row.get(7)?,
        custom_image: row.get(8)?,
        instances: row.get::<_, i64>(9)?.max(1) as i32,
        wallet_address: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}
