//! Which key pair each worker is pinned to, and what that lets a request do
//! (docs/fleet-transport.md sections 7 and 8).
//!
//! The table `worker_identities` holds one row per worker that has shown a key pair. Every
//! decision reads and writes it in one transaction, with the server's clock.

use std::{
    collections::HashMap,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    task::{Context, Poll},
    time::Instant,
};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cashpilot_fleet_tls::{
    FleetPeer,
    connections::{Connections, Registered},
    identity::load_identity,
    parse_endpoint_id,
    pinned::client_config,
};
use cashpilot_server_auth::{AuthMethod, AuthState, Principal, Role, parse_utc_timestamp};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

/// How long **Pair** admits the approved id.
const PAIR_WINDOW: Duration = Duration::minutes(30);
/// A worker process that was silent this long no longer holds its row.
const HOLDER_SILENT: Duration = Duration::seconds(90);
/// How long the page keeps showing something that a worker does with every heartbeat.
const RECENT: Duration = Duration::minutes(10);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn stamp(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn owner(worker_id: i64) -> String {
    format!("worker {worker_id}")
}

/// What this process knows about the links of one store.
struct Links {
    /// Folder of the server's own key pair.
    data_dir: PathBuf,
    /// Not the wall clock: that one can be set back.
    started: Instant,
    /// Requests and streams from this server to its workers.
    out: Connections,
    /// Upgraded streams that run over plain HTTP. They end when their worker gets pinned.
    plain_streams: Connections,
    /// The fleet connections the workers opened, once one was seen.
    peers: Mutex<Option<Connections>>,
    /// Pinned workers that used their key over plain HTTP, and when.
    plain_refused: Mutex<HashMap<i64, DateTime<Utc>>>,
    client: tokio::sync::OnceCell<Arc<cashpilot_fleet_tls::identity::Identity>>,
}

impl Links {
    /// This fleet connection is from that worker now, so it ends with the worker.
    fn list_peer(&self, worker_id: i64, peer: &FleetPeer) {
        peer.connection.set_owner(owner(worker_id));
        *lock(&self.peers) = Some(peer.connection.list());
    }
}

fn links_of(conn: &Connection) -> Arc<Links> {
    static LINKS: OnceLock<Mutex<HashMap<String, Arc<Links>>>> = OnceLock::new();
    let path = conn.path().filter(|p| !p.is_empty());
    let key = path.map_or_else(
        || format!("mem:{}", std::ptr::from_ref(conn) as usize),
        str::to_owned,
    );
    lock(LINKS.get_or_init(Mutex::default))
        .entry(key)
        .or_insert_with(|| {
            Arc::new(Links {
                data_dir: path
                    .and_then(|p| std::path::Path::new(p).parent())
                    .map(PathBuf::from)
                    .unwrap_or_default(),
                started: Instant::now(),
                out: Connections::default(),
                plain_streams: Connections::default(),
                peers: Mutex::default(),
                plain_refused: Mutex::default(),
                client: tokio::sync::OnceCell::new(),
            })
        })
        .clone()
}

fn links(store: &ServerStore) -> Arc<Links> {
    store.with_connection(links_of)
}

#[derive(Default)]
struct Row {
    /// The confirmed pin.
    pin: Option<String>,
    approved: Option<String>,
    approved_until: Option<String>,
    /// The last key pair that came with a valid key and is not the pin.
    presented: Option<String>,
    presented_at: Option<String>,
    run: Option<String>,
    run_addr: Option<String>,
    previous_run: Option<String>,
    refused_run: Option<String>,
    refused_addr: Option<String>,
    refused_at: Option<String>,
    /// Whether the worker finished its enrolment.
    joined: bool,
}

impl Row {
    fn read(conn: &Connection, worker_id: i64) -> rusqlite::Result<Self> {
        let mut row = conn
            .query_row(
                "SELECT endpoint_id, approved_id, approved_until, presented_id, presented_at, \
                 run_id, run_addr, previous_run, refused_run, refused_addr, refused_at \
                 FROM worker_identities WHERE worker_id = ?1",
                [worker_id],
                |r| {
                    Ok(Self {
                        pin: r.get(0)?,
                        approved: r.get(1)?,
                        approved_until: r.get(2)?,
                        presented: r.get(3)?,
                        presented_at: r.get(4)?,
                        run: r.get(5)?,
                        run_addr: r.get(6)?,
                        previous_run: r.get(7)?,
                        refused_run: r.get(8)?,
                        refused_addr: r.get(9)?,
                        refused_at: r.get(10)?,
                        joined: false,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        row.joined = joined(conn, worker_id)?;
        Ok(row)
    }

    /// Read the row to decide about a request. An approval never has more time left than it got:
    /// it would after the server's clock was set back.
    fn read_for_request(
        conn: &Connection,
        worker_id: i64,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<Self> {
        let mut row = Self::read(conn, worker_id)?;
        let most = now
            + if row.joined {
                PAIR_WINDOW
            } else {
                enrol_window()
            };
        let until = row.approved_until.as_deref().and_then(parse_utc_timestamp);
        if until.is_some_and(|until| until > most) {
            row.approved_until = Some(stamp(most));
            conn.execute(
                "UPDATE worker_identities SET approved_until = ?2 WHERE worker_id = ?1",
                params![worker_id, row.approved_until],
            )?;
        }
        Ok(row)
    }

    /// The approved id, while its window is open.
    fn open_approval(&self, now: DateTime<Utc>) -> Option<&str> {
        let until = parse_utc_timestamp(self.approved_until.as_deref()?)?;
        self.approved.as_deref().filter(|_| now < until)
    }

    /// Whether this row takes its own key pair only. An unfinished enrolment stays bound after
    /// its approval ran out: else the next caller with the shared key would get the worker's key.
    fn bound(&self) -> bool {
        self.pin.is_some() || (self.approved.is_some() && !self.joined)
    }
}

/// How long an enrolment admits the key pair that enrolled. `enrollment_state` counts whole
/// seconds and still says "pending" in the last one, so this one includes it too.
fn enrol_window() -> Duration {
    Duration::seconds(crate::fleet_bridge::WORKER_KEY_CONFIRM_WINDOW_SECS + 1)
}

/// Another worker that has `id` as its pin, or as an approval that is still open.
fn taken_by(
    conn: &Connection,
    id: &str,
    worker_id: Option<i64>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT w.name FROM worker_identities i JOIN workers w ON w.id = i.worker_id \
         WHERE i.worker_id IS NOT ?1 \
           AND (i.endpoint_id = ?2 OR (i.approved_id = ?2 AND i.approved_until > ?3)) LIMIT 1",
        params![worker_id, id, stamp(now)],
        |r| r.get(0),
    )
    .optional()
}

fn record_presented(
    conn: &Connection,
    worker_id: i64,
    id: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO worker_identities (worker_id, presented_id, presented_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(worker_id) DO UPDATE SET presented_id = ?2, presented_at = ?3",
        params![worker_id, id, stamp(now)],
    )
    .map(|_| ())
}

/// Admit `id` for this worker until `until`, and nothing else.
fn approve(
    conn: &Connection,
    worker_id: i64,
    id: &str,
    until: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO worker_identities (worker_id, approved_id, approved_until) VALUES (?1, ?2, ?3) \
         ON CONFLICT(worker_id) DO UPDATE SET approved_id = ?2, approved_until = ?3",
        params![worker_id, id, stamp(until)],
    )
    .map(|_| ())
}

/// Why a request with a valid key was refused. Never `401`: a worker drops its key after ten of
/// those in a row, and none of these cases means that the key is unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    /// The worker is pinned, and the request came without its key pair.
    PinnedOnly,
    /// The owner has not approved this key pair for this worker.
    Unapproved,
    /// Another process of this worker still counts as reporting.
    Held,
    /// This key pair belongs to another worker, or to another running copy of this one.
    Copy,
}

impl Refusal {
    pub(crate) fn into_response(self) -> Response {
        let (status, word, detail) = match self {
            Self::PinnedOnly => (
                StatusCode::UPGRADE_REQUIRED,
                "pinned_only",
                "This worker is pinned: use the fleet port with its key pair",
            ),
            Self::Unapproved => (
                StatusCode::CONFLICT,
                "unapproved",
                "The owner has not approved this worker's key pair yet",
            ),
            Self::Held => (
                StatusCode::CONFLICT,
                "held",
                "Another process of this worker reported moments ago",
            ),
            Self::Copy => (
                StatusCode::CONFLICT,
                "copy",
                "Another worker uses this key pair",
            ),
        };
        let body = Json(json!({"detail": detail, "fleet_link": word}));
        (status, body).into_response()
    }
}

/// What a heartbeat says about the process and the connection it came from.
pub(crate) struct Caller<'a> {
    pub peer: Option<&'a FleetPeer>,
    pub run: Option<&'a str>,
    pub url: &'a str,
}

impl Caller<'_> {
    fn id(&self) -> Option<&str> {
        self.peer?.endpoint_id.as_deref()
    }

    fn addr(&self) -> Option<String> {
        self.peer
            .map(|peer| peer.addr.ip().to_canonical().to_string())
    }
}

/// A `run_id` as a worker makes it. Anything else counts as none.
pub(crate) fn run_id(payload: &Value) -> Option<&str> {
    payload
        .get("run_id")?
        .as_str()
        .filter(|run| run.len() == 32 && run.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn immediate<T>(
    conn: &mut Connection,
    work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = work(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Decide about a heartbeat that carries the worker's own key. `Ok` is the `fleet_link` word of
/// the answer.
pub(crate) fn admit_own_key(
    store: &ServerStore,
    worker_id: i64,
    caller: &Caller<'_>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Admitted> {
    let uptime = Duration::from_std(links(store).started.elapsed()).unwrap_or(Duration::MAX);
    admit_own_key_at(store, worker_id, caller, now, uptime)
}

/// [`admit_own_key`] of a server that runs for `uptime`.
fn admit_own_key_at(
    store: &ServerStore,
    worker_id: i64,
    caller: &Caller<'_>,
    now: DateTime<Utc>,
    uptime: Duration,
) -> rusqlite::Result<Admitted> {
    let (links, admitted) = store.with_connection_mut(|conn| {
        let links = links_of(conn);
        let (admitted, changed) =
            immediate(conn, |conn| own_key(conn, worker_id, caller, now, uptime))?;
        // Before the store is free again: a removal that comes next must find this connection.
        if let Some(peer) = caller.peer.filter(|_| admitted.is_ok()) {
            if changed {
                let peers = peer.connection.list();
                peers.close_others(&owner(worker_id), &peer.connection);
                links.out.close(&owner(worker_id));
            }
            links.list_peer(worker_id, peer);
        }
        Ok::<_, rusqlite::Error>((links, admitted))
    })?;
    if admitted == Err(Refusal::PinnedOnly) {
        lock(&links.plain_refused).insert(worker_id, now);
    } else if admitted.is_ok() {
        lock(&links.plain_refused).remove(&worker_id);
    }
    if admitted == Ok(Some("pinned")) {
        links.plain_streams.close(&owner(worker_id));
    }
    Ok(admitted)
}

type Admitted = Result<Option<&'static str>, Refusal>;

/// The two tables of section 7.3 for the worker's own key. The second value: a pin was replaced.
fn own_key(
    conn: &Connection,
    worker_id: i64,
    caller: &Caller<'_>,
    now: DateTime<Utc>,
    uptime: Duration,
) -> rusqlite::Result<(Admitted, bool)> {
    let row = Row::read_for_request(conn, worker_id, now)?;
    let approved = row.open_approval(now);
    let Some(id) = caller.id() else {
        return Ok((
            if row.bound() {
                Err(Refusal::PinnedOnly)
            } else {
                Ok(None)
            },
            false,
        ));
    };
    if row.pin.as_deref() == Some(id) {
        let run = holds_row(conn, worker_id, &row, caller, now, uptime)?;
        return Ok((run.map(|()| Some("pinned")), false));
    }
    if approved == Some(id) {
        if taken_by(conn, id, Some(worker_id), now)?.is_some() {
            return Ok((Err(Refusal::Copy), false));
        }
        conn.execute(
            "UPDATE worker_identities SET endpoint_id = ?2, confirmed_at = ?3, approved_id = NULL, \
             approved_until = NULL, presented_id = NULL, presented_at = NULL, run_id = ?4, \
             run_addr = ?5, previous_run = NULL, refused_run = NULL, refused_addr = NULL, \
             refused_at = NULL WHERE worker_id = ?1",
            params![worker_id, id, stamp(now), caller.run, caller.addr()],
        )?;
        return Ok((Ok(Some("pinned")), row.pin.is_some()));
    }
    record_presented(conn, worker_id, id, now)?;
    if row.bound() {
        return Ok((Err(Refusal::Unapproved), false));
    }
    Ok((Ok(Some("waiting")), false))
}

/// Whether this worker finished its enrolment.
fn joined(conn: &Connection, worker_id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COALESCE(key_confirmed, 0) != 0 FROM workers WHERE id = ?1",
        [worker_id],
        |r| r.get(0),
    )
    .optional()
    .map(|joined| joined.unwrap_or(false))
}

/// Section 8.6: two processes with one key pair, one key and one `client_id`.
fn holds_row(
    conn: &Connection,
    worker_id: i64,
    row: &Row,
    caller: &Caller<'_>,
    now: DateTime<Utc>,
    uptime: Duration,
) -> rusqlite::Result<Result<(), Refusal>> {
    let Some(run) = caller.run else {
        return Ok(Ok(()));
    };
    let addr = caller.addr();
    let set = |run: &str, previous: Option<&str>, refused: Option<(&str, Option<&str>)>| {
        let (refused_run, refused_addr) = refused.unzip();
        conn.execute(
            "UPDATE worker_identities SET run_id = ?2, run_addr = ?3, previous_run = ?4, \
             refused_run = ?5, refused_addr = ?6, refused_at = ?7 WHERE worker_id = ?1",
            params![
                worker_id,
                run,
                addr,
                previous,
                refused_run,
                refused_addr.flatten(),
                refused_run.map(|_| stamp(now)),
            ],
        )
    };
    let Some(holder) = row.run.as_deref() else {
        set(run, None, None)?;
        return Ok(Ok(()));
    };
    if run == holder {
        // The first process reports again after a second one appeared: that one is a copy.
        if row.refused_run.is_some() && row.refused_at.is_none() {
            conn.execute(
                "UPDATE worker_identities SET refused_at = ?2 WHERE worker_id = ?1",
                params![worker_id, stamp(now)],
            )?;
        }
        return Ok(Ok(()));
    }
    if row.previous_run.as_deref() == Some(run) {
        // So the process that took over from it was not a restart.
        set(run, None, Some((holder, row.run_addr.as_deref())))?;
        return Ok(Ok(()));
    }
    let (last, url): (Option<String>, Option<String>) = conn.query_row(
        "SELECT last_heartbeat, url FROM workers WHERE id = ?1",
        [worker_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // A report from the future was stamped before the clock was set back. It says nothing about
    // the silence, and no refused report replaces it. The time since the start of the server does.
    let since_last = last
        .as_deref()
        .and_then(parse_utc_timestamp)
        .map(|last| now - last)
        .filter(|since| *since >= Duration::zero());
    let silent = since_last.map_or(uptime, |since| since.min(uptime)) >= HOLDER_SILENT;
    let proven_copy = row.refused_run.as_deref() == Some(run) && row.refused_at.is_some();
    let restart = row.run_addr == addr && url.as_deref().unwrap_or("") == caller.url;
    if silent || (restart && !proven_copy) {
        set(run, Some(holder), None)?;
        return Ok(Ok(()));
    }
    conn.execute(
        "UPDATE worker_identities SET refused_run = ?2, refused_addr = ?3, refused_at = ?4 \
         WHERE worker_id = ?1",
        params![worker_id, run, addr, proven_copy.then(|| stamp(now))],
    )?;
    Ok(Err(if proven_copy {
        Refusal::Copy
    } else {
        Refusal::Held
    }))
}

/// What the shared key may do for a worker that has a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SharedKey {
    /// No pin and no approval: the rules of 4.0 decide.
    AsBefore,
    /// The owner approved this key pair: the worker gets its key again.
    Reissue,
}

/// Decide about the shared key on an existing row. Without a certificate a pinned row gives
/// `Refusal::PinnedOnly`.
pub(crate) fn admit_shared_key(
    conn: &Connection,
    worker_id: i64,
    peer: Option<&FleetPeer>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Result<SharedKey, Refusal>> {
    let row = Row::read_for_request(conn, worker_id, now)?;
    let approved = row.open_approval(now);
    let id = peer.and_then(|peer| peer.endpoint_id.as_deref());
    if let Some(id) = id
        && approved == Some(id)
    {
        return Ok(Ok(SharedKey::Reissue));
    }
    let Some(id) = id else {
        return Ok(if row.bound() {
            Err(Refusal::PinnedOnly)
        } else {
            Ok(SharedKey::AsBefore)
        });
    };
    if !row.bound() && !row.joined {
        return Ok(Ok(SharedKey::AsBefore));
    }
    // This box lost its key. The owner can admit the key pair it has now.
    record_presented(conn, worker_id, id, now)?;
    Ok(Err(Refusal::Unapproved))
}

/// A token re-issues the key of an unfinished enrolment. It is bound to the key pair that
/// enrolled.
pub(crate) fn token_may_reissue(
    conn: &Connection,
    worker_id: i64,
    peer: Option<&FleetPeer>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Result<(), Refusal>> {
    let row = Row::read_for_request(conn, worker_id, now)?;
    let id = peer.and_then(|peer| peer.endpoint_id.as_deref());
    let approved = row.open_approval(now);
    Ok(if !row.bound() || approved.is_some() && approved == id {
        Ok(())
    } else if id.is_some() {
        Err(Refusal::Unapproved)
    } else {
        Err(Refusal::PinnedOnly)
    })
}

/// Show the owner the key pair of a refused token, so that they can approve it. Call it after the
/// transaction that refused the token.
pub(crate) fn record_refused_token(
    conn: &Connection,
    client_id: &str,
    peer: Option<&FleetPeer>,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let Some(id) = peer.and_then(|peer| peer.endpoint_id.as_deref()) else {
        return Ok(());
    };
    let worker_id = conn
        .query_row(
            "SELECT id FROM workers WHERE client_id = ?1",
            [client_id],
            |r| r.get(0),
        )
        .optional()?;
    worker_id.map_or(Ok(()), |worker_id| {
        record_presented(conn, worker_id, id, now)
    })
}

/// Whether a new worker may enrol with this key pair.
pub(crate) fn may_enrol(
    conn: &Connection,
    peer: Option<&FleetPeer>,
    now: DateTime<Utc>,
) -> rusqlite::Result<Result<(), Refusal>> {
    let Some(id) = peer.and_then(|peer| peer.endpoint_id.as_deref()) else {
        return Ok(Ok(()));
    };
    Ok(match taken_by(conn, id, None, now)? {
        Some(_) => Err(Refusal::Copy),
        None => Ok(()),
    })
}

/// Bind a worker row that was just made to the key pair that enrolled it. Call it in the
/// transaction that made the row.
pub(crate) fn enrolled(
    conn: &Connection,
    worker_id: i64,
    peer: Option<&FleetPeer>,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    // Never let a row inherit the pin of a removed worker that had its number.
    conn.execute(
        "DELETE FROM worker_identities WHERE worker_id = ?1",
        [worker_id],
    )?;
    let Some(id) = peer.and_then(|peer| peer.endpoint_id.as_deref()) else {
        return Ok(());
    };
    approve(conn, worker_id, id, now + enrol_window())
}

/// Whether the worker's own key may be used by this caller on a route other than the heartbeat.
pub(crate) fn may_use_own_key(
    store: &ServerStore,
    worker_id: i64,
    peer: Option<&FleetPeer>,
) -> rusqlite::Result<Result<(), Refusal>> {
    let now = Utc::now();
    store.with_connection(|conn| {
        let row = Row::read(conn, worker_id)?;
        let links = links_of(conn);
        let admitted = match peer.and_then(|peer| peer.endpoint_id.as_deref()) {
            _ if !row.bound() => Ok(()),
            Some(id) if row.pin.as_deref() == Some(id) => Ok(()),
            Some(_) => Err(Refusal::Unapproved),
            None => {
                lock(&links.plain_refused).insert(worker_id, now);
                Err(Refusal::PinnedOnly)
            }
        };
        if let Some(peer) = peer.filter(|_| admitted.is_ok()) {
            links.list_peer(worker_id, peer);
        }
        Ok(admitted)
    })
}

/// Whether this worker is pinned: the server reaches it over pinned TLS only. A failed read is
/// an error, and the caller must not use plain HTTP then.
pub fn is_pinned(store: &ServerStore, worker_id: i64) -> rusqlite::Result<bool> {
    store.with_connection(|conn| pinned(conn, worker_id))
}

pub(crate) fn pinned(conn: &Connection, worker_id: i64) -> rusqlite::Result<bool> {
    Row::read(conn, worker_id).map(|row| row.pin.is_some())
}

/// Refuse to send a key over plain HTTP to a worker that got its pin since [`outgoing`] looked.
pub(crate) fn still_plain(store: &ServerStore, worker_id: i64) -> Result<(), String> {
    match is_pinned(store, worker_id) {
        Ok(false) => Ok(()),
        Ok(true) => Err("the worker was pinned before its key was sent".to_owned()),
        Err(err) => Err(format!("the worker's pin cannot be read: {err}")),
    }
}

/// Runs [`still_plain`] when a connection without the pin is open and nothing was sent on it yet.
/// Looking up a name and connecting take time, and the worker can get its pin meanwhile.
#[derive(Clone)]
pub(crate) struct PinCheck {
    pub store: ServerStore,
    pub worker_id: i64,
}

impl<S> tower::Layer<S> for PinCheck {
    type Service = PinChecked<S>;

    fn layer(&self, connector: S) -> PinChecked<S> {
        PinChecked {
            connector,
            check: self.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct PinChecked<S> {
    connector: S,
    check: PinCheck,
}

impl<S, R> tower::Service<R> for PinChecked<S>
where
    S: tower::Service<R, Error = tower::BoxError>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = tower::BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, tower::BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), tower::BoxError>> {
        self.connector.poll_ready(cx)
    }

    fn call(&mut self, to: R) -> Self::Future {
        let connect = self.connector.call(to);
        let PinCheck { store, worker_id } = self.check.clone();
        Box::pin(async move {
            let connection = connect.await?;
            still_plain(&store, worker_id)?;
            Ok(connection)
        })
    }
}

/// The way to a worker, for one request or stream.
pub(crate) struct Outgoing {
    pub registered: Registered,
    /// The TLS settings for a pinned worker.
    pub tls: Option<rustls::ClientConfig>,
}

/// List a call to this worker and read its pin. Every read comes after the listing it belongs
/// to, so a worker that is removed or pinned in between ends the call.
fn list_call(
    links: &Links,
    worker_id: i64,
    stream: bool,
    read: impl Fn() -> Result<Option<String>, String>,
) -> Result<(Registered, Option<String>), String> {
    loop {
        let registered = links.out.register(owner(worker_id));
        let pin = read()?;
        if pin.is_some() || !stream {
            return Ok((registered, pin));
        }
        let registered = links.plain_streams.register(owner(worker_id));
        if read()?.is_none() {
            return Ok((registered, None));
        }
        // Pinned between the two reads: start again with the other list.
    }
}

/// How to call this worker now. With `stream`, a call over plain HTTP ends when the worker gets
/// pinned.
pub(crate) async fn outgoing(
    store: &ServerStore,
    worker_id: i64,
    stream: bool,
) -> Result<Outgoing, String> {
    let links = links(store);
    let read = || {
        store
            .with_connection(|conn| Row::read(conn, worker_id))
            .map(|row| row.pin)
            .map_err(|err| format!("the worker's pin cannot be read: {err}"))
    };
    let (registered, pin) = list_call(&links, worker_id, stream, read)?;
    let Some(pin) = pin else {
        return Ok(Outgoing {
            registered,
            tls: None,
        });
    };
    let pin = parse_endpoint_id(&pin).map_err(|_| "the worker's pin is damaged".to_owned())?;
    let identity = links
        .client
        .get_or_try_init(|| async {
            let dir = links.data_dir.clone();
            tokio::task::spawn_blocking(move || load_identity(&dir))
                .await
                .map_err(|err| err.to_string())?
                .map(Arc::new)
                .map_err(|err| err.to_string())
        })
        .await?;
    let tls = client_config(identity, pin).map_err(|err| err.to_string())?;
    Ok(Outgoing {
        registered,
        tls: Some(tls),
    })
}

/// End everything that is open to and from a worker that was removed or unpinned.
pub fn close_worker(store: &ServerStore, worker_id: i64) {
    close_worker_but(store, worker_id, None);
}

/// [`close_worker`] for a request of the worker itself: the connection `asking` still has to
/// carry the answer.
pub(crate) fn close_worker_but(store: &ServerStore, worker_id: i64, asking: Option<&FleetPeer>) {
    let links = links(store);
    let owner = owner(worker_id);
    links.out.close(&owner);
    links.plain_streams.close(&owner);
    if let Some(peers) = lock(&links.peers).as_ref() {
        match asking {
            Some(peer) => peers.close_others(&owner, &peer.connection),
            None => peers.close(&owner),
        };
    }
    lock(&links.plain_refused).remove(&worker_id);
}

/// Add `link` to a worker of the Fleet page: how it is connected, and what the owner can do.
/// Phones and Desktop have no pin yet, so they get none.
pub(crate) fn annotate(
    conn: &Connection,
    worker_id: i64,
    worker: &mut Value,
) -> rusqlite::Result<()> {
    let info = &worker["system_info"];
    if crate::fleet_bridge::is_phone_system_info(Some(info))
        || crate::fleet_bridge::is_desktop_system_info(Some(info))
    {
        return Ok(());
    }
    let now = Utc::now();
    // A time in the future is from before the clock was set back.
    let recent = |at: DateTime<Utc>| at <= now && now - at < RECENT;
    let still = |at: Option<&str>| at.and_then(parse_utc_timestamp).is_some_and(recent);
    let row = Row::read(conn, worker_id)?;
    // A worker shows its key pair with every heartbeat, so an old one is somebody else's try.
    let presented = row
        .presented
        .as_deref()
        .filter(|_| still(row.presented_at.as_deref()));
    let mut link = Map::new();
    let state = if row.pin.is_some() {
        if lock(&links_of(conn).plain_refused)
            .get(&worker_id)
            .copied()
            .is_some_and(recent)
        {
            "plain_again"
        } else if presented.is_some() {
            "new_key"
        } else {
            "pinned"
        }
    } else {
        match info.get("fleet_link").and_then(Value::as_str) {
            Some("closed") => "closed",
            Some("no_key_pair") => "no_key_pair",
            Some("no_fleet_url") => "no_fleet_url",
            Some("paired") if presented.is_some() => "unknown",
            _ if presented.is_some() => "waiting",
            _ => "legacy",
        }
    };
    link.insert("state".into(), json!(state));
    link.insert("id".into(), json!(row.pin));
    let approved = row.open_approval(now);
    link.insert(
        "can_unpair".into(),
        json!(row.bound() || approved.is_some()),
    );
    if approved.is_some() || presented.is_some() {
        // Of the id on the page. Without one, the worker did not report lately.
        let of_shown = approved.is_some() && presented.is_none_or(|id| approved == Some(id));
        link.insert("approved".into(), json!(of_shown));
    }
    if let Some(id) = presented {
        link.insert("presented_id".into(), json!(id));
        link.insert(
            "taken_by".into(),
            json!(taken_by(conn, id, Some(worker_id), now)?),
        );
    }
    if still(row.refused_at.as_deref()) {
        link.insert(
            "copy_from".into(),
            json!(row.refused_addr.as_deref().unwrap_or("?")),
        );
    }
    if row.pin.is_some() && worker.get("url_refused").is_some() {
        // Its address may start with http://, but the server only uses pinned TLS.
        worker["url_refused"] = Value::Null;
    }
    worker["link"] = Value::Object(link);
    Ok(())
}

fn owner_session(principal: Option<&Extension<Principal>>) -> Option<Response> {
    let refuse = |detail| (StatusCode::FORBIDDEN, Json(json!({"detail": detail}))).into_response();
    match principal {
        Some(Extension(p)) if p.role != Role::Owner => Some(refuse("Owner access required")),
        Some(Extension(p)) if p.method == AuthMethod::Session => None,
        // An API key must not be able to change whom the server trusts.
        _ => Some(refuse("Sign in to the dashboard as the owner to do this")),
    }
}

fn database_error() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn no_worker() -> Response {
    let body = Json(json!({"detail": "Worker not found"}));
    (StatusCode::NOT_FOUND, body).into_response()
}

fn worker_exists(conn: &Connection, worker_id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM workers WHERE id = ?1)",
        [worker_id],
        |r| r.get(0),
    )
}

#[derive(serde::Deserialize)]
pub(crate) struct PairInput {
    /// The full id the owner saw and compared.
    #[serde(default)]
    endpoint_id: String,
}

/// `POST /api/workers/{worker_id}/pair`: admit exactly this key pair for this worker.
pub(crate) async fn pair(
    State(auth): State<Arc<AuthState>>,
    principal: Option<Extension<Principal>>,
    Path(worker_id): Path<i64>,
    Json(input): Json<PairInput>,
) -> Response {
    if let Some(refused) = owner_session(principal.as_ref()) {
        return refused;
    }
    let Ok(id) = parse_endpoint_id(&input.endpoint_id) else {
        let body = Json(json!({"detail": "endpoint_id must be 64 hex characters"}));
        return (StatusCode::UNPROCESSABLE_ENTITY, body).into_response();
    };
    let id = cashpilot_fleet_tls::endpoint_id(&id);
    let now = Utc::now();
    let done = auth.store.with_connection_mut(|conn| {
        immediate(conn, |conn| {
            if !worker_exists(conn, worker_id)? {
                return Ok(Err(None));
            }
            if let Some(name) = taken_by(conn, &id, Some(worker_id), now)? {
                return Ok(Err(Some(name)));
            }
            approve(conn, worker_id, &id, now + PAIR_WINDOW)?;
            Ok(Ok(()))
        })
    });
    match done {
        Ok(Ok(())) => Json(json!({"status": "approved", "endpoint_id": id})).into_response(),
        Ok(Err(None)) => no_worker(),
        Ok(Err(Some(name))) => {
            let detail = format!("This key pair belongs to {name}");
            (StatusCode::CONFLICT, Json(json!({"detail": detail}))).into_response()
        }
        Err(_) => database_error(),
    }
}

/// `POST /api/workers/{worker_id}/unpair`: Back to Legacy.
pub(crate) async fn unpair(
    State(auth): State<Arc<AuthState>>,
    principal: Option<Extension<Principal>>,
    Path(worker_id): Path<i64>,
) -> Response {
    if let Some(refused) = owner_session(principal.as_ref()) {
        return refused;
    }
    let done = auth.store.with_connection_mut(|conn| {
        immediate(conn, |conn| {
            if !worker_exists(conn, worker_id)? {
                return Ok(false);
            }
            conn.execute(
                "DELETE FROM worker_identities WHERE worker_id = ?1",
                [worker_id],
            )?;
            Ok(true)
        })
    });
    match done {
        Ok(true) => {
            close_worker(&auth.store, worker_id);
            Json(json!({"status": "legacy"})).into_response()
        }
        Ok(false) => no_worker(),
        Err(_) => database_error(),
    }
}

#[cfg(test)]
mod tests {
    use cashpilot_store_server::OpenOptions;

    use super::*;

    const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    struct Fleet {
        _dir: tempfile::TempDir,
        store: ServerStore,
        listed: Connections,
        started: DateTime<Utc>,
    }

    impl Fleet {
        /// One pinned worker, number 1, that process `run` reports from `home`.
        fn new(run: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
            let fleet = Self {
                _dir: dir,
                started: Utc::now(),
                store,
                listed: Connections::default(),
            };
            fleet.store.with_connection(|conn| {
                conn.execute(
                    "INSERT INTO workers (id, client_id, name, url, key_confirmed) \
                     VALUES (1, 'cid', 'box', 'http://home:8081', 1)",
                    [],
                )
                .unwrap();
                approve(conn, 1, ID, fleet.started + PAIR_WINDOW).unwrap();
            });
            assert_eq!(fleet.beat(run, "home", 0), Ok(Some("pinned")));
            fleet
        }

        /// A heartbeat `at` seconds after the server started.
        fn beat(&self, run: &str, host: &str, at: i64) -> Admitted {
            self.beat_after(run, host, at, at)
        }

        /// A heartbeat when the clock says `at` and the server runs for `up` seconds.
        fn beat_after(&self, run: &str, host: &str, at: i64, up: i64) -> Admitted {
            let now = self.started + Duration::seconds(at);
            let ip = if host == "home" { 20 } else { 99 };
            let peer = FleetPeer {
                endpoint_id: Some(ID.to_owned()),
                addr: ([192, 168, 1, ip], 40000).into(),
                connection: Arc::new(self.listed.register(String::new())),
            };
            let url = format!("http://{host}:8081");
            let caller = Caller {
                peer: Some(&peer),
                run: Some(run),
                url: &url,
            };
            let admitted =
                admit_own_key_at(&self.store, 1, &caller, now, Duration::seconds(up)).unwrap();
            if admitted.is_ok() {
                // What the heartbeat route stores.
                self.store.with_connection(|conn| {
                    conn.execute(
                        "UPDATE workers SET last_heartbeat = ?1, url = ?2 WHERE id = 1",
                        params![stamp(now), url],
                    )
                    .unwrap();
                });
            }
            admitted
        }

        fn warned(&self) -> bool {
            self.store
                .with_connection(|conn| Row::read(conn, 1))
                .unwrap()
                .refused_at
                .is_some()
        }
    }

    #[test]
    fn a_worker_that_restarts_with_a_new_address_is_back_within_two_minutes() {
        let fleet = Fleet::new("one");
        assert_eq!(fleet.beat("one", "home", 600), Ok(Some("pinned")));
        // It restarts at once and reports every 60 seconds.
        assert_eq!(fleet.beat("two", "away", 610), Err(Refusal::Held));
        assert_eq!(fleet.beat("two", "away", 670), Err(Refusal::Held));
        assert_eq!(fleet.beat("two", "away", 730), Ok(Some("pinned")));
        assert_eq!(fleet.beat("two", "away", 790), Ok(Some("pinned")));
        assert!(!fleet.warned());
    }

    /// Else a removal between the two finds no connection to end, and this one stays open.
    #[test]
    fn a_connection_gets_its_worker_before_the_store_is_free_again() {
        let fleet = Fleet::new("one");
        let links = links(&fleet.store);
        // The heartbeat cannot finish its listing while this is held.
        let held = lock(&links.peers);
        std::thread::scope(|threads| {
            let beat = threads.spawn(|| fleet.beat("two", "home", 600));
            let (tell, told) = std::sync::mpsc::channel();
            let store = &fleet.store;
            threads.spawn(move || {
                let admitted = || {
                    let row = store.with_connection(|conn| Row::read(conn, 1)).unwrap();
                    row.run.as_deref() == Some("two")
                };
                while !admitted() {
                    std::thread::yield_now();
                }
                let _ = tell.send(());
            });
            let early = told.recv_timeout(std::time::Duration::from_secs(1));
            drop(held);
            assert_eq!(beat.join().unwrap(), Ok(Some("pinned")));
            assert!(early.is_err(), "the store was free before the listing");
        });
    }

    #[test]
    fn a_restarted_server_gives_the_first_process_time_to_report() {
        let fleet = Fleet::new("one");
        fleet.store.with_connection(|conn| {
            conn.execute(
                "UPDATE workers SET last_heartbeat = '2020-01-01 00:00:00'",
                [],
            )
            .unwrap();
        });
        assert_eq!(fleet.beat("two", "away", 60), Err(Refusal::Held));
        assert_eq!(fleet.beat("one", "home", 70), Ok(Some("pinned")));
        assert_eq!(fleet.beat("two", "away", 120), Err(Refusal::Copy));
        assert!(fleet.warned());
    }

    #[test]
    fn a_clock_that_is_set_back_locks_no_restarted_worker_out() {
        // The server's clock was an hour ahead, and then it was corrected.
        let fleet = Fleet::new("one");
        assert_eq!(fleet.beat("one", "home", 3600), Ok(Some("pinned")));
        assert_eq!(
            fleet.beat_after("two", "away", 10, 3610),
            Ok(Some("pinned"))
        );
        assert!(!fleet.warned());

        // The same, and the server restarts too. The first process still gets its 90 seconds.
        let fleet = Fleet::new("one");
        assert_eq!(fleet.beat("one", "home", 3600), Ok(Some("pinned")));
        assert_eq!(fleet.beat_after("two", "away", 10, 10), Err(Refusal::Held));
        assert_eq!(fleet.beat_after("two", "away", 80, 80), Err(Refusal::Held));
        assert_eq!(
            fleet.beat_after("two", "away", 140, 140),
            Ok(Some("pinned"))
        );
    }

    #[test]
    fn a_clock_that_is_set_back_keeps_no_old_try_on_the_page() {
        let fleet = Fleet::new("one");
        fleet.store.with_connection(|conn| {
            let state = |at| {
                record_presented(conn, 1, &"b".repeat(64), at).unwrap();
                let mut worker = json!({"system_info": {}});
                annotate(conn, 1, &mut worker).unwrap();
                worker["link"]["state"].clone()
            };
            assert_eq!(state(Utc::now()), "new_key");
            assert_eq!(state(Utc::now() + Duration::hours(1)), "pinned");
        });
    }

    #[test]
    fn a_clock_that_is_set_back_gives_an_approval_no_extra_time() {
        let fleet = Fleet::new("one");
        let other = "b".repeat(64);
        fleet.store.with_connection(|conn| {
            let ahead = fleet.started + Duration::hours(1);
            approve(conn, 1, &other, ahead + PAIR_WINDOW).unwrap();
        });
        let open = |at| {
            let now = fleet.started + Duration::minutes(at);
            fleet.store.with_connection(|conn| {
                let row = Row::read(conn, 1).unwrap();
                row.open_approval(now).is_some()
            })
        };
        // The next report of the worker sees the corrected clock.
        assert_eq!(fleet.beat("one", "home", 0), Ok(Some("pinned")));
        assert!(open(29));
        assert!(!open(31));
    }

    #[test]
    fn a_copy_is_named_only_after_the_first_process_reports_again() {
        let fleet = Fleet::new("one");
        assert_eq!(fleet.beat("copy", "away", 30), Err(Refusal::Held));
        assert!(!fleet.warned());
        for at in [60, 120, 180] {
            assert_eq!(fleet.beat("one", "home", at), Ok(Some("pinned")));
            assert_eq!(fleet.beat("copy", "away", at + 30), Err(Refusal::Copy));
            assert!(fleet.warned());
        }
        // The first one stops for good: the owner moved the folder. Then this one takes over.
        assert_eq!(fleet.beat("copy", "away", 280), Ok(Some("pinned")));
        assert!(!fleet.warned());
    }

    #[test]
    fn an_approval_for_a_key_pair_that_another_worker_got_meanwhile_confirms_nothing() {
        let fleet = Fleet::new("one");
        fleet.store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, client_id, name, key_confirmed) VALUES (2, 'two', 'b', 1)",
                [],
            )
            .unwrap();
            approve(conn, 2, ID, fleet.started + PAIR_WINDOW).unwrap();
            let peer = FleetPeer {
                endpoint_id: Some(ID.to_owned()),
                addr: ([192, 168, 1, 21], 40000).into(),
                connection: Arc::new(fleet.listed.register(String::new())),
            };
            let caller = Caller {
                peer: Some(&peer),
                run: None,
                url: "",
            };
            let (admitted, _) =
                own_key(conn, 2, &caller, fleet.started, Duration::zero()).unwrap();
            assert_eq!(admitted, Err(Refusal::Copy));
            assert!(!pinned(conn, 2).unwrap());
        });
    }

    #[test]
    fn the_approval_of_an_enrolment_lasts_exactly_as_long_as_the_enrolment() {
        let issued = Utc::now();
        let row = Row {
            approved: Some(ID.to_owned()),
            approved_until: Some(stamp(issued + enrol_window())),
            ..Row::default()
        };
        for ms in [86_399_500, 86_400_100, 86_400_900, 86_401_000, 86_402_000] {
            let now = issued + Duration::milliseconds(ms);
            let pending = crate::fleet_bridge::enrollment_state(Some(&stamp(issued)), false, now);
            assert_eq!(
                row.open_approval(now).is_some(),
                pending == "pending",
                "{ms} ms"
            );
        }
    }

    #[test]
    fn a_stream_never_misses_that_its_worker_was_closed_while_it_was_listed() {
        let fleet = Fleet::new("one");
        let links = links(&fleet.store);
        let reads = std::cell::Cell::new(0);
        // The worker gets its pin after the first read. Right after the second one, the owner
        // replaces that pin, and everything that is open to the worker ends.
        let read = || {
            reads.set(reads.get() + 1);
            Ok(match reads.get() {
                1 => None,
                2 => {
                    links.out.close(&owner(1));
                    Some("old".to_owned())
                }
                _ => Some("new".to_owned()),
            })
        };
        let (registered, pin) = list_call(&links, 1, true, read).unwrap();
        assert!(registered.is_closed() || pin.as_deref() == Some("new"));
    }

    #[test]
    fn the_page_learns_why_a_worker_that_wants_the_link_is_still_on_plain_http() {
        let fleet = Fleet::new("one");
        fleet.store.with_connection(|conn| {
            conn.execute("DELETE FROM worker_identities", []).unwrap();
            for (word, state) in [
                ("closed", "closed"),
                ("no_key_pair", "no_key_pair"),
                ("no_fleet_url", "no_fleet_url"),
                ("something new", "legacy"),
            ] {
                let mut worker = json!({"system_info": {"fleet_link": word}});
                annotate(conn, 1, &mut worker).unwrap();
                assert_eq!(worker["link"]["state"], state);
            }
        });
    }

    #[test]
    fn an_approval_ends_with_the_server_s_clock() {
        let fleet = Fleet::new("one");
        let until = fleet.started + PAIR_WINDOW;
        fleet.store.with_connection(|conn| {
            approve(conn, 1, ID, until).unwrap();
            let row = Row::read(conn, 1).unwrap();
            assert!(row.open_approval(until - Duration::seconds(2)).is_some());
            assert!(row.open_approval(until).is_none());
        });
    }
}
