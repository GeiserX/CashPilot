//! One browser per provider and household, for the providers whose terms ask for it, and the
//! copy of each worker's browsers that this is counted from.
//!
//! A change is first written here as `pending`, in the same transaction as the check, and then
//! sent to the worker. Until the worker's answer is known, both the old and the new state count.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cashpilot_desktop_instances::{DesktopInstance, InstanceId, InstanceStatus, Route};
use cashpilot_desktop_instances_api::RuntimeError;
use cashpilot_store_server::ServerStore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fleet_bridge::public_ipv4;
use crate::s6a_support::{container_slug, proxied_entries};

/// What a provider's terms say about more than one browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Rule {
    pub slug: String,
    pub name: String,
    pub one_per_household: bool,
    /// The terms exclude VPN and data centre lines.
    pub no_proxy: bool,
}

pub(super) type Rules = fn(&str) -> Option<Rule>;

/// Counts the writes to the copy. A list from a worker that was asked for before the last write
/// may be older than it, and is not stored.
#[derive(Default)]
pub(super) struct Writes(AtomicU64);

impl Writes {
    pub fn now(&self) -> u64 {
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

/// One thing that uses a provider: a browser with its extension, or its container.
struct User {
    worker_id: i64,
    worker: String,
    browser: Option<String>,
    proxied: bool,
    ip: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clash {
    SameAddress,
    UnknownAddress,
    Proxy,
}

impl User {
    fn clash(&self, other: &Self) -> Option<Clash> {
        if self.worker_id == other.worker_id {
            return Some(Clash::SameAddress);
        }
        // A proxy gives another address and not another household.
        if self.proxied || other.proxied {
            return Some(Clash::Proxy);
        }
        match (self.ip, other.ip) {
            (Some(mine), Some(theirs)) => (mine == theirs).then_some(Clash::SameAddress),
            _ => Some(Clash::UnknownAddress),
        }
    }

    fn what(&self) -> String {
        match &self.browser {
            Some(name) => format!("the browser \"{name}\" on {}", self.worker),
            None => format!("its container on {}", self.worker),
        }
    }
}

pub(super) fn database(err: rusqlite::Error) -> RuntimeError {
    RuntimeError::Internal(format!("The database could not be used: {err}"))
}

fn not_found(id: &InstanceId) -> RuntimeError {
    RuntimeError::NotFound(format!("The browser {id}"))
}

fn proxy_of(route: Route) -> Option<i64> {
    match route {
        Route::Fenced => None,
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

/// Everything in the fleet that uses `slug` now, or will when a pending change gets through.
fn users(db: &Connection, slug: &str) -> rusqlite::Result<Vec<(User, Option<String>)>> {
    let mut all = Vec::new();
    let mut workers = db.prepare(
        "SELECT id, COALESCE(name, ''), COALESCE(system_info, '{}'), COALESCE(containers, '[]')
         FROM workers ORDER BY id",
    )?;
    let mut browsers = db.prepare(
        "SELECT instance_id, name, proxy_id, extensions, pending FROM desktop_instances
         WHERE worker_id = ?1 ORDER BY instance_id",
    )?;
    let mut rows = workers.query([])?;
    while let Some(row) = rows.next()? {
        let (worker_id, worker): (i64, String) = (row.get(0)?, row.get(1)?);
        let info = crate::placement::decode_info_lossy(Some(&row.get::<_, String>(2)?));
        let ip = public_ipv4(info.get("egress_ip")).and_then(|ip| ip.parse().ok());
        let user = |browser: Option<String>, proxied: bool| User {
            worker_id,
            worker: worker.clone(),
            browser,
            proxied,
            ip,
        };
        let mut rows = browsers.query([worker_id])?;
        while let Some(row) = rows.next()? {
            let (id, name): (String, String) = (row.get(0)?, row.get(1)?);
            if slugs(&row.get::<_, String>(3)?).iter().any(|s| s == slug) {
                let proxied = row.get::<_, Option<i64>>(2)?.is_some();
                all.push((user(Some(name.clone()), proxied), Some(id.clone())));
            }
            if let Some(next) = pending(row.get(4)?)
                && next.extensions.iter().any(|s| s == slug)
            {
                all.push((user(Some(name), next.proxy_id.is_some()), Some(id)));
            }
        }
        let containers: Value = serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default();
        let containers = containers.as_array().into_iter().flatten();
        if containers.clone().any(|one| container_slug(one) == slug) {
            all.push((user(None, false), None));
        }
        if proxied_entries(&info)
            .iter()
            .any(|one| container_slug(one) == slug)
        {
            all.push((user(None, true), None));
        }
    }
    Ok(all)
}

fn refusal(rule: &Rule, other: &User, clash: Clash) -> RuntimeError {
    let (name, what) = (&rule.name, other.what());
    let why = match clash {
        Clash::SameAddress if other.proxied => format!("{what} already uses it"),
        Clash::SameAddress => format!("{what} already uses it from the same public address"),
        Clash::UnknownAddress => format!(
            "{what} already uses it, and the public address of one of the two workers is not \
             known, so they count as one household"
        ),
        Clash::Proxy => {
            format!("{what} already uses it, and a proxy does not make a second household")
        }
    };
    RuntimeError::Conflict(format!("{name} allows one device per household: {why}"))
}

/// Refuses `slug` in browser `id` of `worker_id` when the provider's rule forbids it.
fn check(
    db: &Connection,
    rule: &Rule,
    worker_id: i64,
    id: &InstanceId,
    proxied: bool,
) -> Result<(), RuntimeError> {
    if rule.no_proxy && proxied {
        return Err(RuntimeError::Conflict(format!(
            "{} does not allow VPN, proxy or data centre lines. Use this worker's own connection",
            rule.name
        )));
    }
    if !rule.one_per_household {
        return Ok(());
    }
    let info: String = db
        .query_row(
            "SELECT COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
            [worker_id],
            |row| row.get(0),
        )
        .map_err(database)?;
    let info = crate::placement::decode_info_lossy(Some(&info));
    let me = User {
        worker_id,
        worker: String::new(),
        browser: None,
        proxied,
        ip: public_ipv4(info.get("egress_ip")).and_then(|ip| ip.parse().ok()),
    };
    for (other, other_id) in users(db, &rule.slug).map_err(database)? {
        if other.worker_id == worker_id && other_id.as_deref() == Some(id.as_str()) {
            continue;
        }
        if let Some(clash) = me.clash(&other) {
            return Err(refusal(rule, &other, clash));
        }
    }
    Ok(())
}

/// Checks the rules and writes the change as pending, in one transaction.
pub(super) fn reserve(
    store: &ServerStore,
    writes: &Writes,
    rules: Rules,
    worker_id: i64,
    change: &Change<'_>,
    now: i64,
    answer_wait: Duration,
) -> Result<Reserved, RuntimeError> {
    store.with_connection_mut(|db| {
        // Immediate: another process, such as `cashpilot restore`, may hold the file too.
        let tx = Transaction::new(db, TransactionBehavior::Immediate).map_err(database)?;
        let (id, extensions, proxy_id, checked) = match change {
            Change::Create {
                id,
                extensions,
                route,
                ..
            } => {
                let id = match id {
                    Some(id) if row(&tx, worker_id, id)?.is_some() => {
                        return Err(RuntimeError::Conflict(format!(
                            "The browser {id} exists already"
                        )));
                    }
                    Some(id) => (*id).clone(),
                    None => free_id(&tx, worker_id)?,
                };
                let extensions = extensions.to_vec();
                (id, extensions.clone(), proxy_of(*route), extensions)
            }
            Change::Start(id) | Change::Route(id, _) | Change::Extensions(id, _) => {
                let old = row(&tx, worker_id, id)?.ok_or_else(|| not_found(id))?;
                if old.busy {
                    return Err(RuntimeError::Conflict(
                        "Another change to this browser is under way. Try again in a moment".into(),
                    ));
                }
                let (extensions, proxy_id, checked) = match change {
                    Change::Route(_, route) => {
                        (old.extensions.clone(), proxy_of(*route), old.extensions)
                    }
                    Change::Extensions(_, wanted) => {
                        // Two browsers that came into one household later are not touched, so
                        // only what is new counts here.
                        let new = wanted.iter().filter(|slug| !old.extensions.contains(slug));
                        (wanted.to_vec(), old.proxy_id, new.cloned().collect())
                    }
                    _ => (old.extensions.clone(), old.proxy_id, old.extensions),
                };
                ((*id).clone(), extensions, proxy_id, checked)
            }
        };
        for rule in checked.iter().filter_map(|slug| rules(slug)) {
            check(&tx, &rule, worker_id, &id, proxy_id.is_some())?;
        }
        // Unique: each reservation counts one write, under the lock of this connection.
        let token = format!("{now}-{}", writes.now());
        let pending = Pending {
            token: token.clone(),
            // Twice the wait, for a worker that got the request late.
            until: now + 2 * answer_wait.as_secs() as i64,
            extensions,
            proxy_id,
        };
        if let Change::Create { name, .. } = change {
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
/// time from before the question. `failed` is a change the worker refused before it.
pub(super) fn store_all(
    store: &ServerStore,
    writes: &Writes,
    worker_id: i64,
    all: &[DesktopInstance],
    asked: u64,
    asked_at: i64,
    failed: Option<&Reserved>,
) -> Result<(), RuntimeError> {
    store
        .with_connection_mut(|db| {
            if writes.now() != asked {
                return Ok(());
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
            tx.commit()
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

/// What the page says on a browser that shares a household with another one by now. Nothing is
/// stopped for it.
pub(super) fn warnings(
    store: &ServerStore,
    rules: Rules,
    worker_id: i64,
    desktop: &DesktopInstance,
) -> Result<Vec<String>, RuntimeError> {
    let mut found = Vec::new();
    for extension in &desktop.extensions {
        let Some(rule) = rules(&extension.slug).filter(|rule| rule.one_per_household) else {
            continue;
        };
        let problem = store.with_connection(|db| {
            check(
                db,
                &Rule {
                    no_proxy: false,
                    ..rule
                },
                worker_id,
                &desktop.id,
                proxy_of(desktop.route).is_some(),
            )
        });
        match problem {
            Ok(()) => {}
            Err(RuntimeError::Conflict(why)) => found.push(why),
            Err(err) => return Err(err),
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests;
