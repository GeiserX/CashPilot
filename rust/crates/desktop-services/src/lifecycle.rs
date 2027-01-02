//! Service lifecycle operations, route gating, removal plans, drift ignore, and isolation
//! (S04, S05, S11–S20, S24, S25). Deploy callers keep copy-volume cleanup
//! diagnostics attached to later lifecycle errors.

use cashpilot_desktop_app::{DeploymentRecord, DesktopApp, DirectStart, FenceStatus, RouteError};
use chrono::Utc;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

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

/// What the user answered to the questions about a removal (S17).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalRequest {
    pub delete_data: bool,
    /// The separate yes for data that cannot be made again.
    pub allow_critical: bool,
    /// The fingerprint of the plan that the questions named. Empty: no plan could be read, and
    /// then the data stays.
    pub confirmed: String,
    /// The volumes to look for after the removal. `None`: there was no plan.
    pub check_volumes: Option<Vec<String>>,
}

/// Options for `ServiceManager::deploy` (S04, S05).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DeployOptions {
    /// A restored MystNodes volume confirmed by the user. Never an image override.
    pub restored_volume: Option<String>,
    pub image: Option<String>,
    pub instances: Option<u32>,
    /// The proxy whose route the user confirmed to leave.
    pub leave_route: Option<i64>,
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
    /// How many times the user had saved logins of this service when they asked for the deploy
    /// (`lock_explicit_credential_saves`). `None`: when the deploy has its lock.
    pub saves_seen: Option<u64>,
    /// Cancelled when the user ends the deploy. It changes nothing in Docker after that.
    pub ended: Option<CancellationToken>,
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
            .field("saves_seen", &self.saves_seen)
            .field("ended", &self.ended)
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

/// The early answer, before a deploy or start touches anything. The start itself asks again.
/// `leave_route` is the proxy whose route the user confirmed to leave. Another route is
/// refused, so that the user is asked again. Returns the proxy whose route is left, when one is
/// recorded.
pub fn check_direct_allowed(
    app: &DesktopApp,
    slug: &str,
    leave_route: Option<i64>,
) -> Result<Option<i64>, RouteError> {
    app.direct_start_allowed(slug, leave_route)?;
    match leave_route {
        Some(_) => app.route_of(slug),
        None => Ok(None),
    }
}

/// Save one change, whole or not at all, and wait while another process saves its own. `op` can
/// run more than once, so it only changes the database. `what` begins the text of an error.
pub(crate) fn write<T>(
    app: &DesktopApp,
    what: &str,
    mut op: impl FnMut(&Transaction<'_>) -> rusqlite::Result<T>,
) -> Result<T, String> {
    app.with_store_mut(|store| {
        store
            .write(|tx| op(tx).map_err(cashpilot_store_desktop::Error::Sqlite))
            .map_err(|e| format!("{what}: {e}"))
    })?
}

/// Remove the saved route of `slug` through `proxy` after leaving it, and no other. `false`
/// when there was none any more; an error while the service has a route.
pub fn clear_route(app: &DesktopApp, slug: &str, proxy: i64) -> Result<bool, String> {
    let gone = write(app, &format!("delete route for {slug}"), |tx| {
        tx.execute(
            "DELETE FROM routes WHERE slug = ?1 AND proxy_id = ?2",
            params![slug, proxy],
        )
    })?;
    match app.route_of(slug).map_err(|e| e.message)? {
        Some(other) => Err(format!("it has a route through proxy {other} now")),
        None => Ok(gone > 0),
    }
}

/// Upsert a deployment row in SQLite `deployments`. What it used stays known only while the same
/// container or process runs on.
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
    let row = LiveRow {
        slug: slug.to_owned(),
        container_id: container_id.to_owned(),
        name: name.to_owned(),
        image: image.to_owned(),
        status: status.to_owned(),
        runtime: runtime_kind.to_owned(),
        custom_image: custom_image.to_owned(),
        instances,
    };
    let before = get_deployment(app, slug);
    let same = |d: DeploymentRecord| d.container_id == container_id && status == "running";
    if !before.ok().flatten().is_some_and(same) {
        app.note_usage(slug, None, None);
    }
    write(app, &format!("upsert deployment {slug}"), |tx| {
        row.save(tx)?;
        read_deployment_conn(tx, slug)
    })?
    .ok_or_else(|| format!("deployment {slug} missing after upsert"))
}

/// Update only the `status` column of a deployment row. It was started or stopped, so what it
/// used before is not known any more.
pub fn update_deployment_status(app: &DesktopApp, slug: &str, status: &str) -> Result<(), String> {
    app.note_usage(slug, None, None);
    write(app, &format!("update deployment status {slug}"), |tx| {
        set_status(tx, slug, status)
    })
}

/// The row of a service that has a container.
pub(crate) struct LiveRow {
    pub slug: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    pub runtime: String,
    pub custom_image: String,
    pub instances: u32,
}

impl LiveRow {
    fn save(&self, tx: &Transaction<'_>) -> rusqlite::Result<()> {
        tx.execute(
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
                self.slug,
                self.container_id,
                self.name,
                self.image,
                self.status,
                self.runtime,
                self.custom_image,
                self.instances as i64,
                Utc::now().to_rfc3339()
            ],
        )?;
        tx.execute("DELETE FROM removed_services WHERE slug = ?1", [&self.slug])?;
        Ok(())
    }
}

/// Save what Docker listed: the services in `missing` have no container, and those in `live` have
/// these. One change, all or nothing, and before `until`. An error: every row stays as it was.
pub(crate) fn save_listed(
    app: &DesktopApp,
    until: tokio::time::Instant,
    missing: &[String],
    live: &[LiveRow],
) -> Result<(), String> {
    if missing.is_empty() && live.is_empty() {
        return Ok(());
    }
    app.with_store_mut(|store| {
        // Another change of this process can have been waited for until here.
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err("save the listed services: no time was left".to_owned());
        }
        let save = |tx: &Transaction<'_>| {
            for slug in missing {
                set_status(tx, slug, "missing")?;
            }
            live.iter().try_for_each(|row| row.save(tx))
        };
        store
            .write_within(left, |tx| {
                save(tx).map_err(cashpilot_store_desktop::Error::Sqlite)
            })
            .map_err(|e| format!("save the listed services: {e}"))
    })?
}

fn set_status(tx: &Transaction<'_>, slug: &str, status: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE deployments SET status = ?1, updated_at = ?2 WHERE slug = ?3",
        params![status, Utc::now().to_rfc3339(), slug],
    )
    .map(drop)
}

/// Delete a deployment row and record a tombstone in `removed_services`.
pub fn delete_deployment_record(app: &DesktopApp, slug: &str) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    app.note_usage(slug, None, None);
    write(app, &format!("delete deployment {slug}"), |tx| {
        tx.execute("DELETE FROM deployments WHERE slug = ?1", [slug])?;
        // Its copies through a proxy went first (Go `DeleteProxiedCopiesOf`).
        tx.execute("DELETE FROM proxied_copies WHERE slug = ?1", [slug])?;
        tx.execute(
            "INSERT OR REPLACE INTO removed_services (slug, removed_at) VALUES (?1, ?2)",
            params![slug, now],
        )?;
        Ok(())
    })
}

/// Read a single deployment row by slug.
pub fn get_deployment(
    app: &DesktopApp,
    slug: &str,
) -> Result<Option<cashpilot_desktop_app::DeploymentRecord>, String> {
    app.with_store(|store| read_deployment_conn(store.connection(), slug))?
        .map_err(|e| format!("read deployment {slug}: {e}"))
}

/// List all deployments ordered by slug.
pub fn list_deployments(
    app: &DesktopApp,
) -> Result<Vec<cashpilot_desktop_app::DeploymentRecord>, String> {
    app.with_store(|store| {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT slug, container_id, name, image, status, runtime,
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

/// Record the public address of the wallet of `slug` with its row (Go `SetWalletAddress`).
pub fn set_wallet_address(app: &DesktopApp, slug: &str, address: &str) -> Result<(), String> {
    write(app, &format!("save the wallet address of {slug}"), |tx| {
        tx.execute(
            "UPDATE deployments SET wallet_address = ?1 WHERE slug = ?2",
            params![address, slug],
        )
    })
    .map(drop)
}

/// Record an audit event in `runtime_events`.
pub fn record_runtime_event(app: &DesktopApp, slug: &str, event: &str, detail: &str) {
    if app.only_closing(detail) {
        return;
    }
    let detail = app.without_hidden(detail);
    let now = Utc::now().to_rfc3339();
    let saved = write(app, &format!("save {event} of {slug}"), |tx| {
        tx.execute(
            "INSERT INTO runtime_events (slug, event, detail, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![slug, event, detail, now],
        )
    });
    // The step itself is done, so this only goes into the log.
    if let Err(e) = saved
        && let Ok(Some(log)) = app.log_writer()
    {
        log.log_line(&format!("history: {e}"));
    }
}

fn read_deployment_conn(
    conn: &rusqlite::Connection,
    slug: &str,
) -> rusqlite::Result<Option<cashpilot_desktop_app::DeploymentRecord>> {
    conn.query_row(
        "SELECT slug, container_id, name, image, status, runtime,
                custom_image, instances, wallet_address, created_at, updated_at
         FROM deployments WHERE slug = ?1",
        [slug],
        map_deployment_row,
    )
    .optional()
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
        custom_image: row.get(6)?,
        instances: row.get::<_, i64>(7)?.max(1) as i32,
        wallet_address: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        ..Default::default()
    })
}
