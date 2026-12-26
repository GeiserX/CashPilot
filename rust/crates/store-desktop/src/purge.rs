//! Retention purge for local Desktop SQLite storage.
//!
//! - `PURGE_BUDGET = 20s` (strictly below `RETRY_BUDGET = 30s`).
//! - In-process purge gate (`hold_for_purge` / `wait_purge`) shared between the
//!   purge's own connection and every `Store::write` in the process.
//! - One `BEGIN IMMEDIATE` transaction that snapshots expired platforms,
//!   computes `expected_delete` keeping `MAX(id)` and the `MAX(id)` without an error
//!   per `(platform, account_id)`,
//!   executes `DELETE ... RETURNING id`, and proves exact ID equality before
//!   pruning `runtime_events` and committing outside the budget.
//!
//! **Do not switch the purge on yet.** Its switch is `PURGE_OLD_DATA` in
//! `desktop-earnings` (`maintenance.rs`). Before that, every direct writer must go through [`Store::write`]: a write that does not
//! fails while a purge holds the database. Still open are the writers in
//! `desktop-services` (`lifecycle.rs`, `image_updates.rs` and `catalog_ops.rs`).

use crate::{BUSY_TIMEOUT, Error, RETRY_PAUSE_NS, Store};
use rusqlite::{Connection, ErrorCode, OpenFlags, params};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Bounds how long `purge_old_data` may hold the write lock before rolling back
/// and deferring to the next cycle. Strictly below `RETRY_BUDGET` (30 s) so a
/// peer process sharing the WAL database can wait out a purge via `retry_busy`
/// without failing on `SQLITE_BUSY`.
pub const PURGE_BUDGET: Duration = Duration::from_secs(20);

/// Error returned by [`Store::purge_old_data`] and [`PurgeHandle::purge_old_data`].
#[derive(Debug)]
pub enum PurgeError {
    /// Purge exceeded [`PURGE_BUDGET`]; transaction rolled back, nothing was
    /// deleted, and any prior `retention_warning` was preserved.
    Deferred(String),
    /// In-transaction deleted-ID proof or schema check failed; transaction rolled
    /// back, nothing was deleted, and `retention_warning` was updated.
    Refused(String),
    /// The [`Store`] this purge belongs to was closed first; nothing was deleted. The
    /// file at its path may belong to another store by now.
    Closed,
    /// Underlying SQLite or store error.
    Store(Error),
}

impl fmt::Display for PurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Deferred(msg) | Self::Refused(msg) => f.write_str(msg),
            Self::Closed => {
                f.write_str("retention skipped: the store was closed; nothing was deleted")
            }
            Self::Store(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for PurgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(err) => Some(err),
            Self::Deferred(_) | Self::Refused(_) | Self::Closed => None,
        }
    }
}

impl From<Error> for PurgeError {
    fn from(err: Error) -> Self {
        Self::Store(err)
    }
}

impl From<rusqlite::Error> for PurgeError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Store(Error::Sqlite(err))
    }
}

/// In-process gate coordinating retention purge, writer permits
/// (`with_store_mut` / `with_store_and_key_mut`), and `Store::write`.
///
/// Lock order everywhere: writer permit first, then the app's store lock.
#[derive(Default)]
struct GateState {
    /// The store is gone. No purge starts any more.
    closed: bool,
    purge_active: bool,
    permits: usize,
}

#[derive(Default)]
pub(crate) struct PurgeGate {
    state: Mutex<GateState>,
    cv: Condvar,
}

/// The [`Store`]'s own hold on its gate. Dropping it closes the gate, so a store that is
/// dropped without [`Store::close`] ends its purges too.
#[derive(Default)]
pub(crate) struct StoreGate(Arc<PurgeGate>);

impl std::ops::Deref for StoreGate {
    type Target = Arc<PurgeGate>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for StoreGate {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Why a purge did not get the gate.
pub(crate) enum NotHeld {
    Closed,
    TimeOver,
}

pub(crate) struct PurgeGuard<'a> {
    gate: &'a PurgeGate,
}

impl Drop for PurgeGuard<'_> {
    fn drop(&mut self) {
        let mut st = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        st.purge_active = false;
        self.gate.cv.notify_all();
    }
}

impl PurgeGate {
    /// Wait until no purge is active and no writer permit is out, bounded by
    /// `deadline`. A closed gate is never held, and closing it ends the wait.
    pub(crate) fn hold_until(&self, deadline: Instant) -> Result<PurgeGuard<'_>, NotHeld> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        loop {
            if st.closed {
                return Err(NotHeld::Closed);
            }
            if !st.purge_active && st.permits == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(NotHeld::TimeOver);
            }
            let (guard, _) = self
                .cv
                .wait_timeout(st, remaining)
                .unwrap_or_else(|poison| poison.into_inner());
            st = guard;
        }
        st.purge_active = true;
        Ok(PurgeGuard { gate: self })
    }

    /// Let no purge start any more, and wait for one that already runs. Afterwards no
    /// handle of this store touches the file at its path. The wait is about as long as
    /// [`PURGE_BUDGET`] at most.
    pub(crate) fn close(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        st.closed = true;
        self.cv.notify_all();
        while st.purge_active {
            st = self
                .cv
                .wait(st)
                .unwrap_or_else(|poison| poison.into_inner());
        }
    }

    /// Block until any active retention purge releases its hold; returns
    /// whether the caller had to wait. Does not wait for writer permits or for
    /// a purge that is only waiting to become active.
    pub(crate) fn wait(&self) -> bool {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut waited = false;
        while st.purge_active {
            waited = true;
            st = self
                .cv
                .wait(st)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        waited
    }
}

/// Cloneable handle to a [`Store`]'s purge gate for taking a writer permit
/// before locking an outer store mutex.
///
/// Lock order everywhere: writer permit first, then the app's store lock.
#[derive(Clone)]
pub struct WriteGate {
    gate: Arc<PurgeGate>,
}

/// RAII writer permit held across a mutable store closure. Released on drop,
/// including on panic.
pub struct WritePermit {
    gate: Arc<PurgeGate>,
}

impl Drop for WritePermit {
    fn drop(&mut self) {
        let mut st = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        st.permits = st.permits.saturating_sub(1);
        if st.permits == 0 {
            self.gate.cv.notify_all();
        }
    }
}

impl WriteGate {
    /// Acquire a writer permit, waiting only while a retention purge is active.
    pub fn acquire(&self) -> WritePermit {
        let mut st = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while st.purge_active {
            st = self
                .gate
                .cv
                .wait(st)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        st.permits += 1;
        WritePermit {
            gate: Arc::clone(&self.gate),
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub type PurgeAfterDeleteHook = Box<
    dyn FnMut(&Connection, &mut Vec<i64>, Instant) -> std::result::Result<(), PurgeError> + Send,
>;

#[cfg(any(test, feature = "test-hooks"))]
pub type PurgeNowFn = Box<dyn Fn() -> SystemTime + Send>;

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Default)]
pub(crate) struct PurgeHooks {
    pub(crate) budget: Option<Duration>,
    pub(crate) now: Option<PurgeNowFn>,
    pub(crate) after_delete: Option<PurgeAfterDeleteHook>,
    pub(crate) after_events_delete: Option<Box<dyn FnMut() + Send>>,
    pub(crate) on_active: Option<Box<dyn FnMut() + Send>>,
}

/// Interrupts a SQLite connection when `deadline` arrives, and joins its timer
/// thread cleanly before `COMMIT` or `ROLLBACK` so no late interrupt can hit
/// a subsequent statement.
struct DeadlineInterrupt {
    disarmed: Arc<(Mutex<bool>, Condvar)>,
    triggered: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DeadlineInterrupt {
    fn start(conn: &Connection, deadline: Instant) -> Self {
        let interrupt = conn.get_interrupt_handle();
        let disarmed = Arc::new((Mutex::new(false), Condvar::new()));
        let triggered = Arc::new(AtomicBool::new(false));
        let d = Arc::clone(&disarmed);
        let t = Arc::clone(&triggered);
        let thread = std::thread::spawn(move || {
            let (lock, cv) = &*d;
            let mut is_disarmed = lock.lock().unwrap_or_else(|p| p.into_inner());
            while !*is_disarmed {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    t.store(true, Ordering::SeqCst);
                    interrupt.interrupt();
                    break;
                }
                let (guard, _) = cv
                    .wait_timeout(is_disarmed, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                is_disarmed = guard;
            }
        });
        Self {
            disarmed,
            triggered,
            thread: Some(thread),
        }
    }

    fn triggered(&self) -> bool {
        self.triggered.load(Ordering::SeqCst)
    }

    /// Switch off the deadline interrupt and wait for the timer thread to exit.
    /// Returns `true` if the deadline had already fired.
    fn disarm(&mut self) -> bool {
        {
            let (lock, cv) = &*self.disarmed;
            let mut is_disarmed = lock.lock().unwrap_or_else(|p| p.into_inner());
            *is_disarmed = true;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.triggered()
    }
}

impl Drop for DeadlineInterrupt {
    fn drop(&mut self) {
        let _ = self.disarm();
    }
}

struct RollbackGuard<'a> {
    conn: &'a Connection,
    committed: bool,
}

impl Drop for RollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

/// Drops `watchdog` (disarming and joining the timer thread) before `tx` runs
/// `ROLLBACK`, so rollback is never interrupted by a firing deadline.
struct PurgeTx<'a> {
    watchdog: DeadlineInterrupt,
    tx: RollbackGuard<'a>,
}

struct EarningsKey {
    id: i64,
    platform: String,
    account_id: String,
    good: bool,
}

fn deferred_err(budget: Duration) -> PurgeError {
    PurgeError::Deferred(format!(
        "retention deferred: data retention ran past its {:?} budget; nothing was deleted",
        budget
    ))
}

fn map_sql_err(err: rusqlite::Error, budget: Duration, watchdog: &DeadlineInterrupt) -> PurgeError {
    if err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) || watchdog.triggered() {
        deferred_err(budget)
    } else {
        PurgeError::Store(Error::Sqlite(err))
    }
}

fn begin_immediate(
    conn: &Connection,
    budget: Duration,
    deadline: Instant,
    watchdog: &DeadlineInterrupt,
) -> Result<(), PurgeError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if watchdog.triggered() || remaining.is_zero() {
            return Err(deferred_err(budget));
        }
        // Cap SQLite's busy_timeout to the remaining purge budget so the begin
        // wait itself cannot outlast the budget.
        conn.busy_timeout(BUSY_TIMEOUT.min(remaining))?;
        match conn.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => {
                conn.busy_timeout(BUSY_TIMEOUT)?;
                return Ok(());
            }
            Err(err)
                if err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted)
                    || watchdog.triggered() =>
            {
                return Err(deferred_err(budget));
            }
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || watchdog.triggered() {
                    return Err(deferred_err(budget));
                }
                let pause = Duration::from_nanos(fastrand::u64(..RETRY_PAUSE_NS));
                std::thread::sleep(pause.min(remaining));
            }
            Err(err) => return Err(PurgeError::Store(Error::Sqlite(err))),
        }
    }
}

/// Format `now` minus `retention_days` calendar UTC days as RFC3339Nano.
pub(crate) fn format_cutoff_rfc3339_nano(now: SystemTime, retention_days: i32) -> String {
    let (unix_secs, subsec_nanos) = match now.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let secs = d.as_secs() as i64;
            let nanos = d.subsec_nanos();
            if nanos == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - nanos)
            }
        }
    };
    let cutoff_secs = unix_secs - i64::from(retention_days) * 86_400;
    let days = cutoff_secs.div_euclid(86_400);
    let secs_of_day = cutoff_secs.rem_euclid(86_400) as u32;

    // Howard Hinnant's civil-from-days algorithm (UTC, proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    if subsec_nanos == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        let frac = format!("{subsec_nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{trimmed}Z")
    }
}

fn snapshot_expired_earnings_keys(
    conn: &Connection,
    cutoff: &str,
    budget: Duration,
    deadline: Instant,
    watchdog: &DeadlineInterrupt,
) -> Result<Vec<EarningsKey>, PurgeError> {
    // A platform with any unreadable `created_at` (strftime IS NULL) counts as
    // active so malformed timestamps can never cause history loss.
    const SQL: &str = "SELECT id, platform, account_id, error = '' \
         FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) IS NULL \
                OR strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
         ORDER BY id ASC";
    let mut stmt = conn
        .prepare(SQL)
        .map_err(|e| map_sql_err(e, budget, watchdog))?;
    let mut rows = stmt
        .query(params![cutoff])
        .map_err(|e| map_sql_err(e, budget, watchdog))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| map_sql_err(e, budget, watchdog))? {
        if watchdog.triggered() || Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }
        out.push(EarningsKey {
            id: row.get(0).map_err(|e| map_sql_err(e, budget, watchdog))?,
            platform: row.get(1).map_err(|e| map_sql_err(e, budget, watchdog))?,
            account_id: row.get(2).map_err(|e| map_sql_err(e, budget, watchdog))?,
            good: row.get(3).map_err(|e| map_sql_err(e, budget, watchdog))?,
        });
    }
    Ok(out)
}

/// Of each account of a silent platform its newest row stays, and its newest one without an
/// error. An earlier Desktop version kept only the newest, which can be a failed read. The
/// last good balance of a service that its provider ended counts whatever its age, so it
/// must outlive the failed reads after it.
fn delete_expired_earnings(
    conn: &Connection,
    cutoff: &str,
    budget: Duration,
    deadline: Instant,
    watchdog: &DeadlineInterrupt,
) -> Result<Vec<i64>, PurgeError> {
    const SQL: &str = "DELETE FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) IS NULL \
                OR strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
           AND id NOT IN (SELECT MAX(id) FROM earnings GROUP BY platform, account_id) \
           AND id NOT IN (SELECT MAX(id) FROM earnings WHERE error = '' GROUP BY platform, account_id) \
         RETURNING id";
    let mut stmt = conn
        .prepare(SQL)
        .map_err(|e| map_sql_err(e, budget, watchdog))?;
    let mut rows = stmt
        .query(params![cutoff])
        .map_err(|e| map_sql_err(e, budget, watchdog))?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().map_err(|e| map_sql_err(e, budget, watchdog))? {
        if watchdog.triggered() || Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }
        ids.push(row.get(0).map_err(|e| map_sql_err(e, budget, watchdog))?);
    }
    Ok(ids)
}

/// Handle for running retention purge on its own SQLite connection without
/// holding the caller's [`Store`] lock, while still sharing the in-process
/// purge gate and `retention_warning` with that [`Store`]. Once that [`Store`] is closed or
/// dropped, the handle deletes nothing and returns [`PurgeError::Closed`].
#[derive(Clone)]
pub struct PurgeHandle {
    path: PathBuf,
    purge_gate: Arc<PurgeGate>,
    retention_warning: Arc<Mutex<String>>,
    #[cfg(any(test, feature = "test-hooks"))]
    purge_hooks: Arc<Mutex<PurgeHooks>>,
}

impl PurgeHandle {
    fn set_retention_warning(&self, msg: String) {
        let mut slot = self
            .retention_warning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = msg;
    }

    /// Delete expired `earnings` and `runtime_events` rows in one `BEGIN IMMEDIATE`
    /// transaction on a dedicated SQLite connection.
    ///
    /// Platform is the retention unit: any platform with at least one `earnings`
    /// row inside the window (or with an unreadable timestamp) keeps all of its
    /// rows; a silent platform keeps its latest row and its latest one
    /// without an error per `(platform, account_id)`.
    /// Account registry and all other tables are never touched.
    ///
    /// Do not call it inside `with_store_mut` or `with_store_and_key_mut`: the purge
    /// waits for that writer permit until its budget is over.
    pub fn purge_old_data(&self, retention_days: i32) -> Result<u64, PurgeError> {
        if retention_days <= 0 {
            return Ok(0);
        }

        let (budget, now) = {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                let hooks = self
                    .purge_hooks
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let budget = hooks
                    .budget
                    .filter(|b| !b.is_zero())
                    .unwrap_or(PURGE_BUDGET);
                let now = hooks
                    .now
                    .as_ref()
                    .map(|f| f())
                    .unwrap_or_else(SystemTime::now);
                (budget, now)
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                (PURGE_BUDGET, SystemTime::now())
            }
        };

        let deadline = Instant::now() + budget;
        let _guard = self
            .purge_gate
            .hold_until(deadline)
            .map_err(|why| match why {
                NotHeld::Closed => PurgeError::Closed,
                NotHeld::TimeOver => deferred_err(budget),
            })?;

        #[cfg(any(test, feature = "test-hooks"))]
        {
            let mut hooks = self
                .purge_hooks
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(hook) = hooks.on_active.as_mut() {
                hook();
            }
        }

        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.path, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "foreign_keys", true)?;

        let mut watchdog = DeadlineInterrupt::start(&conn, deadline);
        if let Err(err) = begin_immediate(&conn, budget, deadline, &watchdog) {
            watchdog.disarm();
            return Err(err);
        }
        let mut ptx = PurgeTx {
            watchdog,
            tx: RollbackGuard {
                conn: &conn,
                committed: false,
            },
        };

        let has_accounts: bool = ptx
            .tx
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('earnings') WHERE name = 'account_id')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| map_sql_err(e, budget, &ptx.watchdog))?;
        if !has_accounts {
            let msg =
                "retention refused: earnings table has no account_id column; nothing was deleted"
                    .to_owned();
            self.set_retention_warning(msg.clone());
            return Err(PurgeError::Refused(msg));
        }

        let cutoff = format_cutoff_rfc3339_nano(now, retention_days);
        let events_window = format!("-{retention_days} days");

        let cutoff_readable: bool = ptx
            .tx
            .conn
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%f', ?1) IS NOT NULL \
                 AND strftime('%Y-%m-%dT%H:%M:%f', datetime('now', ?2)) IS NOT NULL",
                params![cutoff, events_window],
                |r| r.get(0),
            )
            .map_err(|e| map_sql_err(e, budget, &ptx.watchdog))?;
        if !cutoff_readable {
            return Ok(0);
        }

        let keys =
            snapshot_expired_earnings_keys(ptx.tx.conn, &cutoff, budget, deadline, &ptx.watchdog)?;
        // The rows come in the order of their ids, so the last one of each kind stays.
        let mut latest: BTreeMap<(&str, &str), i64> = BTreeMap::new();
        let mut latest_good = latest.clone();
        for k in &keys {
            let account = (k.platform.as_str(), k.account_id.as_str());
            latest.insert(account, k.id);
            if k.good {
                latest_good.insert(account, k.id);
            }
        }
        let kept: BTreeSet<i64> = latest
            .into_values()
            .chain(latest_good.into_values())
            .collect();
        let ids = keys.iter().map(|k| k.id);
        let expected_delete: Vec<i64> = ids.filter(|id| !kept.contains(id)).collect();

        let mut deleted_ids =
            delete_expired_earnings(ptx.tx.conn, &cutoff, budget, deadline, &ptx.watchdog)?;

        #[cfg(any(test, feature = "test-hooks"))]
        {
            let mut hooks = self
                .purge_hooks
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(hook) = hooks.after_delete.as_mut()
                && let Err(err) = hook(ptx.tx.conn, &mut deleted_ids, deadline)
            {
                if ptx.watchdog.triggered() || Instant::now() >= deadline {
                    return Err(deferred_err(budget));
                }
                return Err(err);
            }
        }

        deleted_ids.sort_unstable();
        if deleted_ids != expected_delete {
            let msg = format!(
                "retention refused: deleted earnings IDs do not match expected expired set (expected={} deleted={}); nothing was deleted",
                expected_delete.len(),
                deleted_ids.len()
            );
            self.set_retention_warning(msg.clone());
            return Err(PurgeError::Refused(msg));
        }

        if ptx.watchdog.triggered() || Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }

        // runtime_events.created_at is written as datetime('now') ("YYYY-MM-DD HH:MM:SS", UTC).
        let events_deleted = ptx
            .tx
            .conn
            .execute(
                "DELETE FROM runtime_events \
                 WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) < strftime('%Y-%m-%dT%H:%M:%f', datetime('now', ?1))",
                params![events_window],
            )
            .map_err(|e| map_sql_err(e, budget, &ptx.watchdog))?;

        #[cfg(any(test, feature = "test-hooks"))]
        {
            let mut hooks = self
                .purge_hooks
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(hook) = hooks.after_events_delete.as_mut() {
                hook();
            }
        }

        // Switch off the interrupt before COMMIT so a finished purge is never called
        // deferred and a late interrupt never hits COMMIT or the next statement.
        if ptx.watchdog.disarm() || Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }

        ptx.tx.conn.execute_batch("COMMIT")?;
        ptx.tx.committed = true;
        drop(ptx);

        self.set_retention_warning(String::new());
        Ok(deleted_ids.len() as u64 + events_deleted as u64)
    }
}

impl Store {
    /// Return a cloneable writer gate sharing this [`Store`]'s purge gate.
    pub fn write_gate(&self) -> WriteGate {
        WriteGate {
            gate: Arc::clone(&self.purge_gate),
        }
    }

    /// Return a handle that can run retention purge on its own SQLite connection
    /// without holding a lock on this [`Store`].
    pub fn purge_handle(&self) -> PurgeHandle {
        PurgeHandle {
            path: self.path.clone(),
            purge_gate: Arc::clone(&self.purge_gate),
            retention_warning: Arc::clone(&self.retention_warning),
            #[cfg(any(test, feature = "test-hooks"))]
            purge_hooks: Arc::clone(&self.purge_hooks),
        }
    }

    /// Return the last retention refusal message, or `""` when no warning is active.
    pub fn retention_warning(&self) -> String {
        self.retention_warning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_budget(&mut self, budget: Option<Duration>) {
        self.purge_hooks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .budget = budget;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_now(&mut self, now: Option<PurgeNowFn>) {
        self.purge_hooks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .now = now;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_after_delete_hook(&mut self, hook: Option<PurgeAfterDeleteHook>) {
        self.purge_hooks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .after_delete = hook;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_after_events_delete_hook(&mut self, hook: Option<Box<dyn FnMut() + Send>>) {
        self.purge_hooks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .after_events_delete = hook;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_on_active_hook(&mut self, hook: Option<Box<dyn FnMut() + Send>>) {
        self.purge_hooks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .on_active = hook;
    }

    /// Delete expired `earnings` and `runtime_events` rows in one `BEGIN IMMEDIATE`
    /// transaction. Delegates to [`PurgeHandle::purge_old_data`].
    ///
    /// Do not call this while holding a writer permit, such as inside
    /// `DesktopApp::with_store_mut`. The purge waits until every permit is released, so it
    /// would wait for its own caller, delete nothing and return [`PurgeError::Deferred`]
    /// after [`PURGE_BUDGET`]. Take a [`Store::purge_handle`] there and run it outside the
    /// closure.
    pub fn purge_old_data(&mut self, retention_days: i32) -> Result<u64, PurgeError> {
        self.purge_handle().purge_old_data(retention_days)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_formatting_matches_rfc3339_nano() {
        let epoch = UNIX_EPOCH;
        assert_eq!(format_cutoff_rfc3339_nano(epoch, 0), "1970-01-01T00:00:00Z");
        // 2025-01-31T00:00:00.1Z minus 30 days = 2025-01-01T00:00:00.1Z
        let jan31_2025 = UNIX_EPOCH + Duration::new(1_738_281_600, 100_000_000);
        assert_eq!(
            format_cutoff_rfc3339_nano(jan31_2025, 30),
            "2025-01-01T00:00:00.1Z"
        );
    }

    #[test]
    fn purge_budget_strictly_below_retry_budget() {
        assert!(PURGE_BUDGET < crate::RETRY_BUDGET);
    }
}
