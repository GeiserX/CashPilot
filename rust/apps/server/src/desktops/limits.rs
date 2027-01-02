//! The rules of the providers that ask for one device per household or for a home connection, and
//! the copy of each worker's browsers that they are checked against.
//!
//! A household is one public IPv4 address, the one each worker's machine reports, or one IPv6 /64
//! network for machines that report only IPv6. When two addresses are not known or cannot be
//! compared, the two workers count as one household. A browser behind a proxy belongs to the
//! household of its machine.
//!
//! A change is first written here as `pending`, in the same transaction as the check, and then
//! sent to the worker. Until the worker's answer is known, both the old and the new state count.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cashpilot_desktop_instances::{DesktopInstance, InstanceId, InstanceStatus, Provider, Route};
use cashpilot_desktop_instances_api::{
    HOUSEHOLD_ADDRESS_UNKNOWN, HOUSEHOLD_ADDRESSES_UNKNOWN, HOUSEHOLD_BROWSER, HOUSEHOLD_CONTAINER,
    HOUSEHOLD_REFUSED, HOUSEHOLD_SAME_ADDRESS, HOUSEHOLD_SILENT, MAX_BROWSERS, MAX_NAME,
    PROXY_REFUSED, RuntimeError, browser_name,
};
use cashpilot_store_server::ServerStore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::say;
use crate::ip_checks::public_exit_ip;
use crate::s6a_support::{container_slug, proxied_entries};

/// The provider of a service whose extension may run in a browser, from the server's catalog.
pub(super) type Rules = fn(&str) -> Option<Provider>;

/// Counts the writes to the copy. A list from a worker that was asked for before the last write
/// may be older than it, and is not stored.
#[derive(Default)]
pub struct Writes(AtomicU64);

impl Writes {
    pub(super) fn now(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    fn one_more(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    token: String,
    /// Unix seconds. After this the worker cannot still be working on it, and its next list
    /// says what became of it.
    until: i64,
    /// The old and the new ones.
    extensions: Vec<String>,
    proxy_id: Option<i64>,
}

/// A change that the worker has not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reserved {
    pub worker_id: i64,
    pub id: InstanceId,
    token: String,
}

pub(super) enum Change<'a> {
    Create {
        id: Option<&'a InstanceId>,
        name: &'a str,
        extensions: &'a [String],
        route: Route,
    },
    Start(&'a InstanceId),
    Route(&'a InstanceId, Route),
    Extensions(&'a InstanceId, &'a [String]),
}

pub(super) fn database(err: rusqlite::Error) -> RuntimeError {
    eprintln!("WARNING: The browsers could not be read or saved: {err}");
    RuntimeError::Internal(say("api.browser_database", json!({})).into())
}

fn not_found(id: &InstanceId) -> RuntimeError {
    let id = json!({ "browser": id.as_str() });
    RuntimeError::NotFound(say("api.browser_not_found", id).into())
}

fn proxy_of(route: Route) -> Option<i64> {
    match route {
        // Not known is counted as the box's own line, the strict case.
        Route::Fenced | Route::Unknown => None,
        Route::Proxy { proxy_id } => Some(proxy_id),
    }
}

/// The services in the `extensions` column, which holds what the worker last said.
fn slugs(extensions: &str) -> Vec<String> {
    let list: Value = serde_json::from_str(extensions).unwrap_or_default();
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|one| one["slug"].as_str().map(str::to_owned))
        .collect()
}

fn pending(raw: Option<String>) -> Option<Pending> {
    serde_json::from_str(&raw?).ok()
}

/// What the machines of one home have in common. Behind one IPv6 line each has an address of its
/// own, so only the network counts there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Address {
    V4(Ipv4Addr),
    V6Network(u64),
}

impl Address {
    fn of(system_info: &Value) -> Option<Self> {
        match public_exit_ip(system_info.get("egress_ip"))?.parse().ok()? {
            IpAddr::V4(ip) => Some(Self::V4(ip)),
            IpAddr::V6(ip) => Some(Self::V6Network((u128::from(ip) >> 64) as u64)),
        }
    }

    /// `None` when they cannot be compared: an IPv4 and an IPv6 address can be one line.
    fn same(self, other: Self) -> Option<bool> {
        match (self, other) {
            (Self::V4(mine), Self::V4(theirs)) => Some(mine == theirs),
            (Self::V6Network(mine), Self::V6Network(theirs)) => Some(mine == theirs),
            _ => None,
        }
    }
}

struct Worker {
    id: i64,
    name: String,
    /// The machine's public address, from its last report. Also while it is off.
    address: Option<Address>,
    /// The slugs of its containers, the ones behind a proxy included.
    containers: Vec<String>,
}

fn workers(db: &Connection) -> rusqlite::Result<Vec<Worker>> {
    db.prepare(
        "SELECT id, COALESCE(name, ''), COALESCE(system_info, '{}'), COALESCE(containers, '[]')
         FROM workers ORDER BY id",
    )?
    .query_map([], |row| {
        let info = crate::placement::decode_info_lossy(Some(&row.get::<_, String>(2)?));
        let direct: Value = serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
        let direct = direct.as_array().into_iter().flatten();
        Ok(Worker {
            id: row.get(0)?,
            name: row.get(1)?,
            address: Address::of(&info),
            containers: direct
                .chain(&proxied_entries(&info))
                .map(container_slug)
                .collect(),
        })
    })?
    .collect()
}

/// The browsers of a worker that have `slug`, or will when a pending change gets through.
fn browsers_with(
    db: &Connection,
    worker_id: i64,
    slug: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let all: Vec<(String, String, String, Option<String>)> = db
        .prepare(
            "SELECT instance_id, name, extensions, pending FROM desktop_instances
             WHERE worker_id = ?1 ORDER BY instance_id",
        )?
        .query_map([worker_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(all
        .into_iter()
        .filter(|(_, _, extensions, next)| {
            let next = pending(next.clone()).map(|next| next.extensions);
            slugs(extensions)
                .into_iter()
                .chain(next.into_iter().flatten())
                .any(|one| one == slug)
        })
        .map(|(id, name, _, _)| (id, name))
        .collect())
}

/// Why browser `id` of `worker_id` may not have `slug`: somebody in its household has it.
/// `answered` are the workers whose browsers were just read. With `None`, a worker that is away
/// counts only with what it said last.
fn household_problem(
    db: &Connection,
    slug: &str,
    provider: &Provider,
    (worker_id, id): (i64, &InstanceId),
    answered: Option<&BTreeSet<i64>>,
) -> rusqlite::Result<Option<String>> {
    let workers = workers(db)?;
    let mine = workers
        .iter()
        .find(|worker| worker.id == worker_id)
        .and_then(|worker| worker.address);
    let mut silent: Option<String> = None;
    for other in &workers {
        let same = mine
            .zip(other.address)
            .and_then(|(mine, theirs)| mine.same(theirs));
        let why_one = match same {
            _ if other.id == worker_id => String::new(),
            Some(false) => continue,
            Some(true) => say(HOUSEHOLD_SAME_ADDRESS, json!({})),
            None => {
                let mut without_ipv4 = workers
                    .iter()
                    .filter(|one| one.id == worker_id || one.id == other.id)
                    .filter(|one| !matches!(one.address, Some(Address::V4(_))))
                    .map(|one| &one.name);
                match (without_ipv4.next(), without_ipv4.next()) {
                    (Some(worker), Some(other)) => say(
                        HOUSEHOLD_ADDRESSES_UNKNOWN,
                        json!({ "worker": worker, "other": other }),
                    ),
                    (worker, _) => say(HOUSEHOLD_ADDRESS_UNKNOWN, json!({ "worker": worker })),
                }
            }
        };
        let browser = browsers_with(db, other.id, slug)?
            .into_iter()
            .find(|(other_id, _)| other.id != worker_id || other_id != id.as_str())
            .map(|(_, name)| {
                let who = json!({ "browser": name, "worker": other.name });
                say(HOUSEHOLD_BROWSER, who)
            });
        let container = other
            .containers
            .iter()
            .any(|one| one == slug)
            .then(|| say(HOUSEHOLD_CONTAINER, json!({ "worker": other.name })));
        let refusal = |who: String| {
            let first = say(HOUSEHOLD_REFUSED, json!({ "name": provider.name }));
            [first, who, why_one.clone()]
                .join(" ")
                .trim_end()
                .to_owned()
        };
        if let Some(who) = browser.or(container) {
            return Ok(Some(refusal(who)));
        }
        if silent.is_none() && answered.is_some_and(|answered| !answered.contains(&other.id)) {
            let who = say(HOUSEHOLD_SILENT, json!({ "worker": other.name }));
            silent = Some(refusal(who));
        }
    }
    Ok(silent)
}

/// What the page says on a browser whose household has a second one by now, for example after
/// an address changed. Nothing is stopped for it.
pub(super) fn warnings(
    store: &ServerStore,
    rules: Rules,
    worker_id: i64,
    desktop: &DesktopInstance,
) -> Result<Vec<String>, RuntimeError> {
    store
        .with_connection(|db| {
            let mut found = Vec::new();
            for extension in &desktop.extensions {
                let slug = &extension.slug;
                if let Some(provider) = rules(slug).filter(|one| one.one_per_household) {
                    let me = (worker_id, &desktop.id);
                    found.extend(household_problem(db, slug, &provider, me, None)?);
                }
            }
            Ok(found)
        })
        .map_err(database)
}

fn home_connection(provider: &Provider, proxy_id: Option<i64>) -> Result<(), RuntimeError> {
    if provider.home_connection_only && proxy_id.is_some() {
        let name = json!({ "name": provider.name });
        return Err(RuntimeError::Conflict(say(PROXY_REFUSED, name).into()));
    }
    Ok(())
}

/// Checks the rules and writes the change as pending, in one transaction.
#[allow(clippy::too_many_arguments)]
pub(super) fn reserve(
    store: &ServerStore,
    writes: &Writes,
    rules: Rules,
    worker_id: i64,
    change: &Change<'_>,
    now: i64,
    answer_wait: Duration,
    answered: &BTreeSet<i64>,
) -> Result<Reserved, RuntimeError> {
    store.with_connection_mut(|db| {
        // Immediate: another process, such as `cashpilot restore`, may hold the file too.
        let tx = Transaction::new(db, TransactionBehavior::Immediate).map_err(database)?;
        let (id, extensions, proxy_id, old) = match change {
            Change::Create {
                id,
                name,
                extensions,
                route,
            } => {
                if browser_name(name).is_none() {
                    let max = json!({ "max": MAX_NAME });
                    return Err(RuntimeError::InvalidInput(
                        say("reason.browser.name_length", max).into(),
                    ));
                }
                let id = match id {
                    Some(id) if row(&tx, worker_id, id)?.is_some() => {
                        let id = json!({ "browser": id.as_str() });
                        return Err(RuntimeError::Conflict(say("api.browser_exists", id).into()));
                    }
                    // The worker refuses one too many as well. But until it has answered, each
                    // request would leave a row here.
                    _ if count(&tx, worker_id)? >= MAX_BROWSERS as i64 => {
                        let max = json!({ "max": MAX_BROWSERS });
                        return Err(RuntimeError::Conflict(
                            say("reason.browser.too_many", max).into(),
                        ));
                    }
                    Some(id) => (*id).clone(),
                    None => free_id(&tx, worker_id)?,
                };
                let extensions = extensions.to_vec();
                (id, extensions, proxy_of(*route), Vec::new())
            }
            Change::Start(id) | Change::Route(id, _) | Change::Extensions(id, _) => {
                let old = row(&tx, worker_id, id)?.ok_or_else(|| not_found(id))?;
                if old.busy {
                    return Err(RuntimeError::Conflict(
                        say("api.browser_change_under_way", json!({})).into(),
                    ));
                }
                let (extensions, proxy_id) = match change {
                    Change::Route(_, route) => (old.extensions.clone(), proxy_of(*route)),
                    Change::Extensions(_, wanted) => (wanted.to_vec(), old.proxy_id),
                    _ => (old.extensions.clone(), old.proxy_id),
                };
                ((*id).clone(), extensions, proxy_id, old.extensions)
            }
        };
        // Each one once, like the worker. The first unknown one ends it, so this stays short.
        let mut wanted: Vec<String> = Vec::new();
        for slug in &extensions {
            if wanted.contains(slug) {
                continue;
            }
            wanted.push(slug.clone());
            let is_new = !old.contains(slug);
            let Some(provider) = rules(slug) else {
                if is_new {
                    let slug = json!({ "service": slug });
                    return Err(RuntimeError::InvalidInput(
                        say("api.browser_not_an_extension", slug).into(),
                    ));
                }
                continue;
            };
            home_connection(&provider, proxy_id)?;
            // An address that changed later stops nothing: a browser may keep what it has while
            // its other extensions change. And while another worker is off, it can start again.
            let checked = is_new || !matches!(change, Change::Extensions(..));
            if provider.one_per_household && checked {
                let answered = is_new.then_some(answered);
                let me = (worker_id, &id);
                let problem =
                    household_problem(&tx, slug, &provider, me, answered).map_err(database)?;
                if let Some(why) = problem {
                    return Err(RuntimeError::Conflict(why.into()));
                }
            }
        }
        // Chrome runs a removed one until the change is done, also when the worker's list no
        // longer shows it.
        let mut both = wanted;
        both.extend(old.into_iter().filter(|slug| !extensions.contains(slug)));
        let token = format!("{now}-{}", writes.now());
        let pending = Pending {
            token: token.clone(),
            // Twice the wait, for a worker that got the request late.
            until: now + 2 * answer_wait.as_secs() as i64,
            extensions: both,
            proxy_id,
        };
        if let Change::Create { name, .. } = change {
            let name = browser_name(name);
            tx.execute(
                "INSERT INTO desktop_instances (worker_id, instance_id, name, proxy_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![worker_id, id.as_str(), name, proxy_id],
            )
            .map_err(database)?;
        }
        tx.execute(
            "UPDATE desktop_instances SET pending = ?3 WHERE worker_id = ?1 AND instance_id = ?2",
            params![worker_id, id.as_str(), json!(pending).to_string()],
        )
        .map_err(database)?;
        tx.commit().map_err(database)?;
        writes.one_more();
        Ok(Reserved {
            worker_id,
            id,
            token,
        })
    })
}

/// The browsers of a worker, with those it has not confirmed.
fn count(db: &Connection, worker_id: i64) -> Result<i64, RuntimeError> {
    let sql = "SELECT count(*) FROM desktop_instances WHERE worker_id = ?1";
    db.query_row(sql, [worker_id], |row| row.get(0))
        .map_err(database)
}

struct Row {
    extensions: Vec<String>,
    proxy_id: Option<i64>,
    busy: bool,
}

fn row(db: &Connection, worker_id: i64, id: &InstanceId) -> Result<Option<Row>, RuntimeError> {
    db.query_row(
        "SELECT extensions, proxy_id, pending IS NOT NULL FROM desktop_instances
         WHERE worker_id = ?1 AND instance_id = ?2",
        params![worker_id, id.as_str()],
        |row| {
            Ok(Row {
                extensions: slugs(&row.get::<_, String>(0)?),
                proxy_id: row.get(1)?,
                busy: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(database)
}

/// `default`, then `browser-2` and on.
fn free_id(db: &Connection, worker_id: i64) -> Result<InstanceId, RuntimeError> {
    let names = (2..).filter_map(|n| InstanceId::new(format!("browser-{n}")).ok());
    for id in std::iter::once(InstanceId::default_id()).chain(names) {
        if row(db, worker_id, &id)?.is_none() {
            return Ok(id);
        }
    }
    Ok(InstanceId::default_id())
}

fn write(db: &Connection, worker_id: i64, desktop: &DesktopInstance) -> rusqlite::Result<()> {
    let desired = match desktop.status {
        InstanceStatus::Stopped => "stopped",
        _ => "running",
    };
    db.execute(
        "INSERT INTO desktop_instances
             (worker_id, instance_id, name, desired, proxy_id, extensions)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (worker_id, instance_id) DO UPDATE SET
             name = excluded.name, desired = excluded.desired, proxy_id = excluded.proxy_id,
             extensions = excluded.extensions, updated_at = datetime('now')",
        params![
            worker_id,
            desktop.id.as_str(),
            desktop.name,
            desired,
            proxy_of(desktop.route),
            json!(desktop.extensions).to_string()
        ],
    )
    .map(drop)
}

fn release(db: &Connection, done: &Reserved) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE desktop_instances SET pending = NULL
         WHERE worker_id = ?1 AND instance_id = ?2 AND json_extract(pending, '$.token') = ?3",
        params![done.worker_id, done.id.as_str(), done.token],
    )
    .map(drop)
}

/// The worker answered with the browser as it is now.
pub(super) fn store_one(
    store: &ServerStore,
    writes: &Writes,
    worker_id: i64,
    desktop: &DesktopInstance,
    done: Option<&Reserved>,
) -> Result<(), RuntimeError> {
    store
        .with_connection_mut(|db| {
            let tx = Transaction::new(db, TransactionBehavior::Immediate)?;
            write(&tx, worker_id, desktop)?;
            if let Some(done) = done {
                release(&tx, done)?;
            }
            tx.commit()?;
            writes.one_more();
            Ok(())
        })
        .map_err(database)
}

/// The worker answered with all of its browsers. `asked` is [`Writes::now`] and `asked_at` the
/// time from before the question. `failed` is a change the worker refused before it. False when
/// another write came in between, and the answer was not stored.
pub(super) fn store_all(
    store: &ServerStore,
    writes: &Writes,
    worker_id: i64,
    all: &[DesktopInstance],
    asked: u64,
    asked_at: i64,
    failed: Option<&Reserved>,
) -> Result<bool, RuntimeError> {
    store
        .with_connection_mut(|db| {
            if writes.now() != asked {
                return Ok(false);
            }
            let tx = Transaction::new(db, TransactionBehavior::Immediate)?;
            if let Some(failed) = failed {
                release(&tx, failed)?;
            }
            tx.execute(
                "UPDATE desktop_instances SET pending = NULL
                 WHERE worker_id = ?1 AND json_extract(pending, '$.until') < ?2",
                params![worker_id, asked_at],
            )?;
            for desktop in all {
                write(&tx, worker_id, desktop)?;
            }
            let ids: Vec<&str> = all.iter().map(|desktop| desktop.id.as_str()).collect();
            tx.execute(
                "DELETE FROM desktop_instances WHERE worker_id = ?1 AND pending IS NULL
                 AND instance_id NOT IN (SELECT value FROM json_each(?2))",
                params![worker_id, json!(ids).to_string()],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .map_err(database)
}

/// The worker removed it. A change that is still on its way keeps the row.
pub(super) fn forget(
    store: &ServerStore,
    writes: &Writes,
    worker_id: i64,
    id: &InstanceId,
) -> Result<(), RuntimeError> {
    store
        .with_connection(|db| {
            db.execute(
                "DELETE FROM desktop_instances
                 WHERE worker_id = ?1 AND instance_id = ?2 AND pending IS NULL",
                params![worker_id, id.as_str()],
            )
        })
        .map_err(database)?;
    writes.one_more();
    Ok(())
}

#[cfg(test)]
mod tests;
