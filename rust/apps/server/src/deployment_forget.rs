//! Forget a deployment record that no box runs, exactly as 3.x does
//! (`app/main.py:8425-8510`, `app/database.py:3605-3629,3705-3770,8355-8410`).
//!
//! The checks prove absence from the workers' last heartbeats; the delete then
//! runs in one `BEGIN IMMEDIATE` transaction that first re-reads the records
//! and inventories the checks used, so nothing that changed in between is lost.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, OnceLock},
};

use tokio::sync::Notify;

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::placement::{self, Worker};
use cashpilot_store_server::ServerStore;

/// Why a forget is refused: an i18n key and its parameters, as 3.x raises them.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Conflict(&'static str, Value),
    /// 3.x reaches SQLite with an integer it cannot bind: a plain 500.
    Overflow,
    Internal,
}

#[derive(Debug)]
pub struct DeployLockGuard {
    key: DeployLockKey,
    exclusive: bool,
}

#[derive(Debug)]
pub enum DeployLockError {
    Busy,
    Poisoned,
}

type DeployLockKey = (Option<i64>, String);

#[derive(Default)]
struct LockTable {
    deploys: BTreeSet<DeployLockKey>,
    forgets: std::collections::BTreeMap<DeployLockKey, usize>,
}

type DeployLockSet = Arc<Mutex<LockTable>>;

static DEPLOY_LOCKS: OnceLock<DeployLockSet> = OnceLock::new();
static DEPLOY_LOCK_NOTIFY: OnceLock<Arc<Notify>> = OnceLock::new();

fn deploy_lock_notify() -> &'static Arc<Notify> {
    DEPLOY_LOCK_NOTIFY.get_or_init(|| Arc::new(Notify::new()))
}

fn deploy_locks() -> &'static DeployLockSet {
    DEPLOY_LOCKS.get_or_init(|| Arc::new(Mutex::new(LockTable::default())))
}

fn overlaps(held: &DeployLockKey, slug: &str, worker_id: Option<i64>) -> bool {
    held.1 == slug && (held.0.is_none() || worker_id.is_none() || held.0 == worker_id)
}

/// Acquire the shared per-service deploy/restore lock. None is a fleet/legacy lock.
///
/// Lock order: see `action_routes::ActionState::claim`.
pub fn acquire_deploy_lock(
    slug: &str,
    worker_id: Option<i64>,
) -> Result<DeployLockGuard, DeployLockError> {
    let mut locks = deploy_locks()
        .lock()
        .map_err(|_| DeployLockError::Poisoned)?;
    if locks
        .deploys
        .iter()
        .chain(locks.forgets.keys())
        .any(|held| overlaps(held, slug, worker_id))
    {
        return Err(DeployLockError::Busy);
    }
    let key = (worker_id, slug.to_owned());
    locks.deploys.insert(key.clone());
    Ok(DeployLockGuard {
        key,
        exclusive: true,
    })
}

/// Shared forget lock: blocked by an active deploy/restore on the same scope,
/// never blocking a concurrent forget (matches 3.x 200/200 on simultaneous forgets).
fn acquire_forget_lock(
    slug: &str,
    worker_id: Option<i64>,
) -> Result<DeployLockGuard, DeployLockError> {
    let mut locks = deploy_locks()
        .lock()
        .map_err(|_| DeployLockError::Poisoned)?;
    if locks
        .deploys
        .iter()
        .any(|held| overlaps(held, slug, worker_id))
    {
        return Err(DeployLockError::Busy);
    }
    let key = (worker_id, slug.to_owned());
    *locks.forgets.entry(key.clone()).or_insert(0) += 1;
    Ok(DeployLockGuard {
        key,
        exclusive: false,
    })
}

impl Drop for DeployLockGuard {
    fn drop(&mut self) {
        if let Ok(mut locks) = deploy_locks().lock() {
            if self.exclusive {
                locks.deploys.remove(&self.key);
            } else if let Some(count) = locks.forgets.get_mut(&self.key) {
                if *count <= 1 {
                    locks.forgets.remove(&self.key);
                } else {
                    *count -= 1;
                }
            }
        }
        deploy_lock_notify().notify_waiters();
    }
}

/// Wait for the shared per-service lock. Deploy and restore owners use this
/// async form because 3.x serializes concurrent owners with `asyncio.Lock`.
pub async fn acquire_deploy_lock_waiting(
    slug: &str,
    worker_id: Option<i64>,
) -> Result<DeployLockGuard, DeployLockError> {
    loop {
        // Tokio Notify::notified guarantees notify_waiters from creation, even before first poll.
        let notified = deploy_lock_notify().notified();
        match acquire_deploy_lock(slug, worker_id) {
            Ok(guard) => return Ok(guard),
            Err(DeployLockError::Busy) => notified.await,
            Err(error) => return Err(error),
        }
    }
}

/// The fleet-wide `deployments` columns the transaction compares.
type FleetRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn deployment(conn: &Connection, slug: &str) -> rusqlite::Result<Option<FleetRow>> {
    conn.query_row(
        "SELECT container_id, deployed_at, status, spec_encrypted FROM deployments WHERE slug = ?1",
        [slug],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
}

/// `(worker_id, deployed_at)` of each per-worker record, ordered by worker.
fn placements(conn: &Connection, slug: &str) -> rusqlite::Result<Vec<(i64, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT worker_id, deployed_at FROM deployment_specs WHERE slug = ?1 ORDER BY worker_id",
    )?;
    stmt.query_map([slug], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// `worker_id` may be beyond i64: 3.x only fails once SQLite binds it.
pub enum WorkerArg {
    All,
    One(i64),
    Overflow,
}

/// A record without per-worker placements can belong to any box, even
/// when the request specifies one. Use the same scope on both reads.
fn inventory_scope(placed: &[(i64, Option<String>)], worker_id: Option<i64>) -> Option<i64> {
    if placed.is_empty() { None } else { worker_id }
}

/// Run every 3.x check, then forget under the transaction. `Ok(())` is
/// `{"status": "forgotten"}`.
pub fn forget(
    store: &ServerStore,
    slug: &str,
    worker: &WorkerArg,
    now: DateTime<Utc>,
) -> Result<(), Refusal> {
    let worker_id = match worker {
        WorkerArg::All => None,
        WorkerArg::One(id) => Some(*id),
        // Never equal to a worker id; refused when SQLite binds it.
        WorkerArg::Overflow => Some(i64::MIN),
    };
    let overflow = matches!(worker, WorkerArg::Overflow);

    let (fleet, placed, workers) = store
        .with_connection(|conn| -> rusqlite::Result<_> {
            let fleet = deployment(conn, slug)?;
            let placed = placements(conn, slug)?;
            let workers = placement::list_workers(conn, inventory_scope(&placed, worker_id))?;
            Ok((fleet, placed, workers))
        })
        .map_err(|err| match err {
            rusqlite::Error::FromSqlConversionFailure(..) => {
                Refusal::Conflict("app.attn.no_missing_check", json!({}))
            }
            _ => Refusal::Internal,
        })?;

    let running = placement::runs_on(&workers, slug);
    let names = || {
        running
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if worker_id.is_none() && !running.is_empty() {
        return Err(Refusal::Conflict(
            "api.still_runs_remove_there_instead",
            json!({"slug": slug, "names": names()}),
        ));
    }
    if !overflow && worker_id.is_some_and(|w| running.iter().any(|r| r.worker_id == w)) {
        return Err(Refusal::Conflict(
            "api.still_runs_box_remove_there",
            json!({"slug": slug}),
        ));
    }

    let managed = fleet
        .as_ref()
        .is_some_and(|d| d.2.as_deref() != Some("external"));
    // Without placement rows any box could own the record, including an external one.
    let unplaced = placed.is_empty();
    if unplaced && !running.is_empty() {
        return Err(Refusal::Conflict(
            "api.still_runs_remove_there_instead",
            json!({"slug": slug, "names": names()}),
        ));
    }
    // 3.x checks all running placements before its deploy lock. Legacy records
    // use the fleet key, while a recorded worker uses its own per-worker key.
    let lock_worker = if managed && unplaced { None } else { worker_id };
    let _deploy_lock = acquire_forget_lock(slug, lock_worker)
        .map_err(|_| Refusal::Conflict("app.attn.no_missing_check", json!({})))?;
    let deployed_at = if managed && (worker_id.is_none() || unplaced) {
        placement::sqlite_time(fleet.as_ref().and_then(|d| d.1.as_deref()))
    } else {
        None
    };
    let cutoff = now - Duration::seconds(placement::STALE_WORKER_SECONDS);
    let grace = Duration::seconds(placement::MISSING_GRACE_SECONDS);
    let no_check = || Refusal::Conflict("app.attn.no_missing_check", json!({}));
    for w in &workers {
        let wid = w.id;
        let in_scope = worker_id.is_none() || unplaced || Some(wid) == worker_id;
        if in_scope && placement::routed_moves(w, None).iter().any(|s| s == slug) {
            return Err(no_check());
        }
        let target = match worker_id {
            None => placed.iter().any(|(p, _)| *p == wid),
            Some(id) => id == wid,
        };
        if !unplaced && !target {
            continue;
        }
        let info = &w.info;
        if placement::is_android(info) || placement::is_desktop(info) {
            continue;
        }
        let online = w.online();
        if online && placement::is_blind(info) {
            return Err(Refusal::Conflict(
                "api.cannot_read_docker_right_now",
                json!({"names": w.label(), "slug": slug}),
            ));
        }
        let seen = placement::inventory_time(w, online.then_some(cutoff));
        let placed_at = placement::sqlite_time(
            placed
                .iter()
                .find(|(p, _)| *p == wid)
                .and_then(|(_, at)| at.as_deref()),
        );
        let Some(seen) = seen else {
            return Err(no_check());
        };
        if [deployed_at, placed_at]
            .into_iter()
            .flatten()
            .any(|stamp| seen <= stamp || now - stamp < grace)
        {
            return Err(no_check());
        }
    }
    if worker_id.is_none() || unplaced {
        let (_, blind, partial) = placement::fleet_inventory(&workers);
        if !blind.is_empty() || !partial.is_empty() {
            return Err(no_check());
        }
    }
    let outcome = store
        .with_connection_mut(|conn| {
            forget_if_unchanged(
                store, conn, slug, worker_id, overflow, &fleet, &placed, &workers,
            )
        })
        .map_err(|_| Refusal::Internal)?;
    match outcome {
        Txn::Done => {}
        Txn::Conflict(key) => return Err(Refusal::Conflict(key, json!({}))),
        Txn::Overflow => return Err(Refusal::Overflow),
    }

    // Recompute the missing-deployment bell per remaining placement. A healthy
    // second box clears one missing placement, but a third missing box keeps the
    // service alert. Blind or partial inventories are indeterminate and never
    // clear an existing alert.
    if reconcile_missing_alert(store, slug, || {}).is_err() {
        eprintln!("Could not reconcile missing deployment alert for {slug} after forget commit");
    }
    Ok(())
}

fn reconcile_missing_alert(
    store: &ServerStore,
    slug: &str,
    on_assessed: impl FnOnce(),
) -> Result<(), Refusal> {
    store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let remaining = placements(&tx, slug)?;
            let fleet = deployment(&tx, slug)?;
            let missing = if fleet.is_none() && remaining.is_empty() {
                Some(false)
            } else {
                // The scoped forget has committed. Refresh the bell from the same
                // fleet-wide read as 3.x, even if an unrelated row is malformed.
                let workers = placement::list_workers_read(&tx)?;
                if !placement::fleet_inventory(&workers).0 {
                    None
                } else {
                    let reported = placement::runs_on(&workers, slug);
                    // assess_missing counts any reported container, including stopped
                    // ones. A spec whose worker no longer exists is not a candidate.
                    let mut has_missing = reported.is_empty()
                        && fleet
                            .as_ref()
                            .is_some_and(|row| row.2.as_deref() != Some("external"));
                    let mut indeterminate = false;
                    for (worker_id, _) in &remaining {
                        let Some(worker) = workers.iter().find(|worker| worker.id == *worker_id)
                        else {
                            continue;
                        };
                        if !worker.online() || !placement::can_see_docker(&worker.info) {
                            indeterminate = true;
                            break;
                        }
                        if !reported.iter().any(|row| row.worker_id == *worker_id) {
                            has_missing = true;
                        }
                    }
                    if indeterminate {
                        None
                    } else {
                        Some(has_missing)
                    }
                }
            };
            on_assessed();
            if missing == Some(false) {
                tx.execute(
                    "DELETE FROM alerts WHERE kind = 'missing' AND subject = ?1",
                    [slug],
                )?;
            }
            tx.commit()
        })
        .map_err(|_| Refusal::Internal)
}

enum Txn {
    Done,
    Conflict(&'static str),
    /// The first statement that binds an out-of-range `worker_id`.
    Overflow,
}

/// 3.x `database.forget_deployment_if_unchanged`.
#[allow(clippy::too_many_arguments)]
fn forget_if_unchanged(
    store: &ServerStore,
    conn: &mut Connection,
    slug: &str,
    worker_id: Option<i64>,
    overflow: bool,
    fleet: &Option<FleetRow>,
    placed: &[(i64, Option<String>)],
    workers: &[Worker],
) -> rusqlite::Result<Txn> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let record = deployment(&tx, slug)?;
    if &record != fleet {
        return Ok(Txn::Conflict("app.attn.no_missing_check"));
    }
    let specs: Vec<(i64, Option<String>, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT worker_id, deployed_at, spec_encrypted FROM deployment_specs WHERE slug = ?1 \
             ORDER BY worker_id",
        )?;
        stmt.query_map([slug], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let now_placed: Vec<(i64, Option<String>)> =
        specs.iter().map(|(w, at, _)| (*w, at.clone())).collect();
    if now_placed != placed {
        return Ok(Txn::Conflict("app.attn.no_missing_check"));
    }
    let scope = inventory_scope(placed, worker_id);
    if overflow && scope.is_some() {
        return Ok(Txn::Overflow);
    }
    let fleet_spec = decode_spec(store, record.as_ref().and_then(|r| r.3.as_deref()))?;
    let scoped_specs = specs
        .iter()
        .filter(|(wid, _, _)| scope.is_none_or(|id| id == *wid))
        .map(|(wid, _, blob)| Ok((*wid, decode_spec(store, blob.as_deref())?)))
        .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
    type Inv = (
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let expected: Vec<Inv> = {
        let mut rows: Vec<Inv> = workers
            .iter()
            .filter(|w| scope.is_none_or(|s| s == w.id))
            .map(|w| {
                (
                    w.id,
                    w.status.clone(),
                    w.last_heartbeat.clone(),
                    w.containers.clone(),
                    w.apps.clone(),
                    w.system_info.clone(),
                )
            })
            .collect();
        rows.sort_by_key(|r| r.0);
        rows
    };
    let current: Vec<Inv> = {
        let mut stmt = tx.prepare(
            "SELECT id, status, last_heartbeat, containers, apps, system_info FROM workers \
             WHERE ?1 IS NULL OR id = ?1 ORDER BY id",
        )?;
        stmt.query_map([scope], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    if current != expected {
        return Ok(Txn::Conflict("app.attn.no_missing_check"));
    }
    let copies: Vec<(Option<i64>, i64, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT proxy_id, worker_id, removing_since FROM proxied_copies \
             WHERE slug = ?1 AND (?2 IS NULL OR worker_id = ?2)",
        )?;
        stmt.query_map(params![slug, scope], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    for (proxy_id, copy_worker, removing_since) in copies {
        if removing_since.is_some() {
            return Ok(Txn::Conflict("api.worker_has_not_confirmed_yet"));
        }
        let spec = if specs.is_empty() {
            fleet_spec.as_ref()
        } else {
            scoped_specs.get(&copy_worker).and_then(Option::as_ref)
        };
        if proxy_id.is_some() && route_of(spec) == proxy_id {
            return Ok(Txn::Conflict("api.remove_copies_running_through_proxy"));
        }
    }
    if overflow {
        return Ok(Txn::Overflow);
    }
    forget_records(store, &tx, slug, worker_id)?;
    tx.commit()?;
    Ok(Txn::Done)
}

/// Only a legacy record without a blob lacks a spec. An unreadable blob
/// could still own a route or hold the only copy of a device identity.
fn decode_spec(store: &ServerStore, blob: Option<&str>) -> rusqlite::Result<Option<Value>> {
    let Some(blob) = blob.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let raw = store
        .fernet()
        .decrypt_value(blob)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let spec = serde_json::from_str::<Value>(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if !spec.is_object() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(Some(spec))
}

/// 3.x `proxies.route_of`: a positive integer proxy id, else none.
pub fn route_of(spec: Option<&Value>) -> Option<i64> {
    let id = spec?.get("route")?.as_object()?.get("proxy_id")?;
    id.as_i64().filter(|v| *v > 0 && !id.is_boolean())
}

/// 3.x `database._forget_deployment`.
pub(crate) fn forget_records(
    store: &ServerStore,
    conn: &Connection,
    slug: &str,
    worker_id: Option<i64>,
) -> rusqlite::Result<()> {
    retire_identities(store, conn, slug, worker_id)?;
    let mut gone = true;
    match worker_id {
        None => {
            conn.execute("DELETE FROM deployment_specs WHERE slug = ?1", [slug])?;
            conn.execute("DELETE FROM deployments WHERE slug = ?1", [slug])?;
        }
        Some(wid) => {
            let removed = conn.execute(
                "DELETE FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, wid],
            )?;
            if deployed_on_another_worker(conn, slug, wid, removed != 0)? {
                gone = false;
                if legacy_spec(store, conn, slug)?.is_some_and(|(owner, _)| owner == wid) {
                    conn.execute(
                        "UPDATE deployments SET container_id = '' WHERE slug = ?1",
                        [slug],
                    )?;
                }
            } else {
                conn.execute("DELETE FROM deployments WHERE slug = ?1", [slug])?;
            }
        }
    }
    if gone {
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value, updated_at) \
             VALUES (?1, datetime('now'), datetime('now'))",
            [format!("_removed_deployment:{slug}")],
        )?;
    }
    Ok(())
}

/// 3.x `database._deployed_on_another_worker`.
fn deployed_on_another_worker(
    conn: &Connection,
    slug: &str,
    wid: i64,
    removed_placement: bool,
) -> rusqlite::Result<bool> {
    let other_spec: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM deployment_specs WHERE slug = ?1 AND worker_id != ?2)",
        params![slug, wid],
        |r| r.get(0),
    )?;
    if other_spec {
        return Ok(true);
    }
    // The checked placement can go, but an unreadable report cannot prove
    // fleet-wide absence. Read the other boxes under the same write lock.
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM workers WHERE id != ?1",
        placement::WORKER_COLUMNS
    ))?;
    let mut rows = stmt.query([wid])?;
    while let Some(row) = rows.next()? {
        let Ok(worker) = Worker::from_row(row) else {
            return Ok(true);
        };
        // Unplaced records have already passed the full fleet checks.
        if removed_placement
            && (matches!(
                placement::inventory_state(&worker),
                placement::Inventory::Blind | placement::Inventory::Partial
            ) || worker.listed.iter().any(|item| {
                item.get("slug")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            }))
        {
            return Ok(true);
        }
        if placement::docker_lost(&worker.info)
            || worker
                .listed
                .iter()
                .any(|item| item.get("slug").and_then(Value::as_str) == Some(slug))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 3.x `database._runs_container`.
fn runs_container(containers: Option<&str>, slug: &str, recorded: &str) -> bool {
    placement::decode_list_lossy(containers).iter().any(|e| {
        e.get("slug").and_then(Value::as_str) == Some(slug)
            && e.get("container_id")
                .filter(|v| placement::truthy(Some(v)))
                .map(placement::py_str)
                .is_some_and(|short| short.chars().count() >= 12 && recorded.starts_with(&short))
    })
}

/// 3.x `database._legacy_deployment_spec`.
fn legacy_spec(
    store: &ServerStore,
    conn: &Connection,
    slug: &str,
) -> rusqlite::Result<Option<(i64, Value)>> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
            [slug],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((container_id, blob)) = row else {
        return Ok(None);
    };
    let recorded = container_id.unwrap_or_default();
    if recorded.is_empty() {
        return Ok(None);
    }
    let mut stmt = conn.prepare("SELECT id, containers FROM workers")?;
    let workers: Vec<(i64, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, containers) in workers {
        if runs_container(containers.as_deref(), slug, &recorded) {
            return Ok(decode_spec(store, blob.as_deref())?.map(|spec| (id, spec)));
        }
    }
    Ok(None)
}

/// 3.x `catalog.identity_keys`: non-secret `per_device`/`identifier` env keys.
fn identity_keys(slug: &str) -> Vec<String> {
    let Some(svc) = crate::live_routes::load_catalog().get(slug) else {
        return Vec::new();
    };
    let env: Vec<&serde_json::Map<String, Value>> = svc
        .data()
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .map(|vars| vars.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let secret: Vec<&Value> = env
        .iter()
        .filter(|v| placement::truthy(v.get("secret")))
        .filter_map(|v| v.get("key"))
        .collect();
    let mut keys: Vec<String> = Vec::new();
    for var in env {
        if var.get("key").is_some_and(|k| secret.contains(&k)) {
            continue;
        }
        let flagged = var.get("per_device") == Some(&Value::Bool(true))
            || var.get("identifier") == Some(&Value::Bool(true));
        if flagged {
            let key = var
                .get("key")
                .filter(|v| placement::truthy(Some(v)))
                .map(placement::py_str)
                .unwrap_or_default();
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// 3.x `database.spec_copy_number`.
fn spec_copy_number(spec: &Value) -> i64 {
    match spec.get("instance").filter(|v| placement::truthy(Some(v))) {
        None => 1,
        Some(Value::Number(n)) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i,
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 9.2e18 => {
                #[allow(clippy::cast_possible_truncation)]
                let i = f as i64;
                i
            }
            _ => 1,
        },
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::String(s)) => crate::pycompat::py_int_builtin(s)
            .and_then(|i| i.small)
            .unwrap_or(1),
        Some(_) => 1,
    }
    .max(1)
}

/// 3.x `database._identity_value`: str, stripped, 1..=256 characters.
fn identity_value(v: Option<&Value>) -> String {
    let text = match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => placement::py_str(v),
    };
    let text = text.trim().to_owned();
    let n = text.chars().count();
    if n > 0 && n <= 256 {
        text
    } else {
        String::new()
    }
}

/// 3.x `database._retire_identities`.
pub(crate) fn retire_identities(
    store: &ServerStore,
    conn: &Connection,
    slug: &str,
    worker_id: Option<i64>,
) -> rusqlite::Result<()> {
    let keys = identity_keys(slug);
    if !keys.is_empty() {
        for (wid, spec) in deploy_records(store, conn, slug, worker_id)? {
            // 3.x: `env = spec.get("env") or {}`; a non-dict is skipped.
            let Some(env) = spec.get("env").and_then(Value::as_object) else {
                continue;
            };
            let instance = spec_copy_number(&spec).to_string();
            for key in &keys {
                let value = identity_value(env.get(key));
                if value.is_empty() {
                    continue;
                }
                if find_identity(store, conn, slug, wid, &instance, key, &value, "active")?
                    || find_identity(store, conn, slug, wid, &instance, key, &value, "retired")?
                {
                    continue;
                }
                let Ok(enc) = store.fernet().encrypt_value(&value) else {
                    return Err(rusqlite::Error::InvalidQuery);
                };
                conn.execute(
                    "INSERT INTO device_identities \
                     (slug, worker_id, instance, kind, name, value_encrypted, source, status, retired_at) \
                     VALUES (?1, ?2, ?3, 'env', ?4, ?5, 'deploy', 'retired', datetime('now'))",
                    params![slug, wid, instance, key, enc],
                )?;
            }
        }
    }
    let mut sql = String::from(
        "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') \
         WHERE slug = ?1 AND status = 'active' AND kind != 'backup'",
    );
    if worker_id.is_some() {
        sql.push_str(" AND worker_id = ?2");
    }
    sql.push_str(" AND instance NOT LIKE 'p%' AND instance NOT LIKE 'u%'");
    match worker_id {
        Some(w) => conn.execute(&sql, params![slug, w])?,
        None => conn.execute(&sql, [slug])?,
    };
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn find_identity(
    store: &ServerStore,
    conn: &Connection,
    slug: &str,
    wid: i64,
    instance: &str,
    name: &str,
    value: &str,
    status: &str,
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT value_encrypted FROM device_identities WHERE slug = ?1 AND worker_id = ?2 \
         AND instance = ?3 AND kind = 'env' AND name = ?4 AND status = ?5 ORDER BY id DESC",
    )?;
    let blobs: Vec<Option<String>> = stmt
        .query_map(params![slug, wid, instance, name, status], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for blob in blobs {
        let raw = blob.ok_or(rusqlite::Error::InvalidQuery)?;
        if store
            .fernet()
            .decrypt_value(&raw)
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            == value
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 3.x `database._deploy_records`.
fn deploy_records(
    store: &ServerStore,
    conn: &Connection,
    slug: &str,
    worker_id: Option<i64>,
) -> rusqlite::Result<Vec<(i64, Value)>> {
    let mut sql = String::from(
        "SELECT worker_id, spec_encrypted FROM deployment_specs WHERE slug = ?1 \
         AND worker_id IN (SELECT id FROM workers)",
    );
    if worker_id.is_some() {
        sql.push_str(" AND worker_id = ?2");
    }
    let mut stmt = conn.prepare(&sql)?;
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, Option<String>)> {
        Ok((r.get(0)?, r.get(1)?))
    };
    let rows: Vec<(i64, Option<String>)> = match worker_id {
        Some(w) => stmt
            .query_map(params![slug, w], map)?
            .collect::<rusqlite::Result<_>>()?,
        None => stmt
            .query_map([slug], map)?
            .collect::<rusqlite::Result<_>>()?,
    };
    let mut records = Vec::new();
    for (wid, blob) in rows {
        if let Some(spec) = decode_spec(store, blob.as_deref())? {
            records.push((wid, spec));
        }
    }
    if let Some((owner, spec)) = legacy_spec(store, conn, slug)?
        && !records.iter().any(|(w, _)| *w == owner)
        && worker_id.is_none_or(|w| w == owner)
    {
        records.push((owner, spec));
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_store_server::OpenOptions;

    #[test]
    fn bare_reconcile_missing_alert_blocks_concurrent_writer_between_assess_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cashpilot.db");
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .with_connection_mut(|conn| -> rusqlite::Result<()> {
                conn.execute(
                    r#"INSERT INTO workers(id, client_id, name, url, status, containers, system_info, last_heartbeat)
                       VALUES(1, 'w1', 'Box', 'http://10.0.0.5:8080', 'online',
                       '[{"service":"honeygain","status":"running"}]',
                       '{"docker_available":true,"containers_reported":true}', '2026-12-22 00:00:00')"#,
                    [],
                )?;
                conn.execute(
                    "INSERT INTO deployments(slug, container_id, status, deployed_at) VALUES('honeygain', 'cid1', 'deployed', '2026-12-20 00:00:00')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted, deployed_at) VALUES('honeygain', 1, 'enc', '2026-12-20 00:00:00')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO alerts(kind, subject, message) VALUES('missing', 'honeygain', 'missing')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let other = Connection::open(&db_path).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        let mut concurrent_write_succeeded = false;
        reconcile_missing_alert(&store, "honeygain", || {
            if other
                .execute("UPDATE workers SET containers = '[]' WHERE id = 1", [])
                .is_ok()
            {
                concurrent_write_succeeded = true;
            }
        })
        .unwrap();
        assert!(
            !concurrent_write_succeeded,
            "a concurrent heartbeat write interleaved between missing-alert assessment and deletion"
        );
    }

    #[test]
    fn simultaneous_forgets_of_unrecorded_slug_both_succeed() {
        let _first =
            acquire_forget_lock("unrecorded-simultaneous", None).expect("first forget lock");
        let _second = acquire_forget_lock("unrecorded-simultaneous", None)
            .expect("second simultaneous forget must not 409 on another forget");
    }

    use cashpilot_store_server::ServerStore as Store;

    #[test]
    fn transaction_rereads_inventory_before_forget() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(dir.path(), OpenOptions::default()).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', '', 'running')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO workers (name, client_id, url, status, key_confirmed, containers, system_info, last_heartbeat) \
                 VALUES ('Box', 'cid-box', 'http://localhost', 'offline', 1, '[]', '{\"docker_available\":true}', '2026-01-01 00:00:00')",
                [],
            )
            .unwrap();
        });

        let (fleet, placed, workers) = store.with_connection(|conn| {
            (
                deployment(conn, "honeygain").unwrap(),
                placements(conn, "honeygain").unwrap(),
                placement::list_workers(conn, None).unwrap(),
            )
        });
        let outcome = store.with_connection_mut(|conn| {
            conn.execute(
                "UPDATE workers SET containers='[{\"slug\":\"honeygain\",\"status\":\"running\"}]'",
                [],
            )
            .unwrap();
            forget_if_unchanged(
                &store,
                conn,
                "honeygain",
                None,
                false,
                &fleet,
                &placed,
                &workers,
            )
        });
        assert!(matches!(
            outcome,
            Ok(Txn::Conflict("app.attn.no_missing_check"))
        ));
        assert_eq!(
            store.with_connection(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM deployments WHERE slug='honeygain'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
            }),
            1
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn release_between_busy_and_first_poll_wakes_deploy_waiter() {
        let slug = "release-before-poll";
        let owner = acquire_deploy_lock(slug, Some(1)).unwrap();
        let notified = deploy_lock_notify().notified();
        assert!(matches!(
            acquire_deploy_lock(slug, Some(1)),
            Err(DeployLockError::Busy)
        ));

        // Reproduce the exact gap in the loop without relying on task scheduling.
        let waiter = async {
            notified.await;
            acquire_deploy_lock_waiting(slug, Some(1)).await
        };
        drop(owner);
        let _next = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("release before first poll must wake the waiter")
            .unwrap();
    }

    #[test]
    fn forget_returns_ok_when_post_commit_alert_reconcile_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(
            dir.path().join("reconcile_fail.db"),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let now = Utc::now();
        let enc = store
            .fernet()
            .encrypt_value(r#"{"image":"x","env":{}}"#)
            .unwrap();
        store.with_connection(|c| {
            c.execute(
                r#"INSERT INTO workers(id,name,url,client_id,status,last_heartbeat,containers,system_info) VALUES(1,'Box','http://10.0.0.2:1','c1','online',?,'[]','{"docker_available":true,"containers_listed":true,"proxied":[],"proxied_listed":true,"routes_read":true}')"#,
                [now.to_rfc3339()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployments(slug,container_id,spec_encrypted,deployed_at,status) VALUES('honeygain','aaaaaaaaaaaa',?,datetime('now','-1 hour'),'running')",
                [&enc],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted,deployed_at) VALUES('honeygain',1,?,datetime('now','-1 hour'))",
                [&enc],
            )
            .unwrap();
            c.execute(
                "INSERT INTO alerts(kind,subject,message) VALUES('missing','honeygain','missing')",
                [],
            )
            .unwrap();
            c.execute(
                "CREATE TRIGGER fail_alert_delete BEFORE DELETE ON alerts                  BEGIN SELECT RAISE(ABORT, 'simulated alert refresh failure'); END",
                [],
            )
            .unwrap();
        });
        let res = forget(&store, "honeygain", &WorkerArg::One(1), now);
        assert!(
            res.is_ok(),
            "forget must still succeed (200) when post-commit alert reconcile fails: {res:?}"
        );
        let remaining: i64 = store.with_connection(|c| {
            c.query_row(
                "SELECT count(*) FROM deployments WHERE slug='honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(remaining, 0, "deployment delete must stay committed");
    }
}
