//! Retention purge for local Desktop SQLite storage.
//!
//! Direct port of Go `internal/store/purge.go:18-275`:
//! - `PURGE_BUDGET = 20s` (strictly below `RETRY_BUDGET = 30s`).
//! - In-process purge gate (`hold_for_purge` / `wait_purge`) so writers wait for
//!   an active purge instead of exhausting retry budget.
//! - One `BEGIN IMMEDIATE` transaction that snapshots expired platforms,
//!   computes `expected_delete` keeping `MAX(id)` per `(platform, account_id)`,
//!   executes `DELETE ... RETURNING id`, and proves exact ID equality before
//!   pruning `runtime_events` and committing outside the budget.

use crate::{Error, RETRY_PAUSE_NS, Store};
use rusqlite::{Connection, ErrorCode, params};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Bounds how long `purge_old_data` may hold the write lock before rolling back
/// and deferring to the next cycle. Strictly below `RETRY_BUDGET` (30 s) so a
/// peer process sharing the WAL database can wait out a purge via `retry_busy`
/// without failing on `SQLITE_BUSY`.
pub const PURGE_BUDGET: Duration = Duration::from_secs(20);

/// Error returned by [`Store::purge_old_data`].
#[derive(Debug)]
pub enum PurgeError {
    /// Purge exceeded [`PURGE_BUDGET`]; transaction rolled back, nothing was
    /// deleted, and any prior `retention_warning` was preserved.
    Deferred(String),
    /// In-transaction deleted-ID proof failed; transaction rolled back, nothing
    /// was deleted, and `retention_warning` was updated.
    Refused(String),
    /// Underlying SQLite or store error.
    Store(Error),
}

impl fmt::Display for PurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Deferred(msg) | Self::Refused(msg) => f.write_str(msg),
            Self::Store(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for PurgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(err) => Some(err),
            Self::Deferred(_) | Self::Refused(_) => None,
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

/// In-process gate coordinating `Store::purge_old_data` and `Store::write`
/// (Go `holdForPurge` / `waitPurge`, `internal/store/purge.go:43-72`).
#[derive(Default)]
pub(crate) struct PurgeGate {
    active: Mutex<bool>,
    cv: Condvar,
}

pub(crate) struct PurgeGuard<'a> {
    gate: &'a PurgeGate,
}

impl Drop for PurgeGuard<'_> {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *active = false;
        self.gate.cv.notify_all();
    }
}

impl PurgeGate {
    pub(crate) fn hold(&self) -> PurgeGuard<'_> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while *active {
            active = self
                .cv
                .wait(active)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        *active = true;
        PurgeGuard { gate: self }
    }

    /// Block until any active retention purge releases its hold; returns
    /// whether the caller had to wait.
    pub(crate) fn wait(&self) -> bool {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut waited = false;
        while *active {
            waited = true;
            active = self
                .cv
                .wait(active)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        waited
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

struct EarningsKey {
    id: i64,
    platform: String,
    account_id: String,
}

fn deferred_err(budget: Duration) -> PurgeError {
    PurgeError::Deferred(format!(
        "retention deferred: data retention ran past its {:?} budget; nothing was deleted",
        budget
    ))
}

fn begin_immediate(
    conn: &Connection,
    budget: Duration,
    deadline: Instant,
) -> Result<(), PurgeError> {
    loop {
        match conn.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => return Ok(()),
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(deferred_err(budget));
                }
                let pause = Duration::from_nanos(fastrand::u64(..RETRY_PAUSE_NS));
                std::thread::sleep(pause.min(remaining));
            }
            Err(err) => return Err(PurgeError::Store(Error::Sqlite(err))),
        }
    }
}

/// Format `ts` minus `retention_days` calendar UTC days as RFC3339Nano,
/// matching Go's `now.UTC().AddDate(0, 0, -retentionDays).Format(time.RFC3339Nano)`.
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
    has_accounts: bool,
    budget: Duration,
    deadline: Instant,
) -> Result<Vec<EarningsKey>, PurgeError> {
    let sql = if has_accounts {
        "SELECT id, platform, account_id \
         FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
         ORDER BY id ASC"
    } else {
        "SELECT id, platform, '' \
         FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
         ORDER BY id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![cutoff])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        if Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }
        out.push(EarningsKey {
            id: row.get(0)?,
            platform: row.get(1)?,
            account_id: row.get(2)?,
        });
    }
    Ok(out)
}

fn delete_expired_earnings(
    conn: &Connection,
    cutoff: &str,
    has_accounts: bool,
    budget: Duration,
    deadline: Instant,
) -> Result<Vec<i64>, PurgeError> {
    let sql = if has_accounts {
        "DELETE FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
           AND id NOT IN (SELECT MAX(id) FROM earnings GROUP BY platform, account_id) \
         RETURNING id"
    } else {
        "DELETE FROM earnings \
         WHERE platform NOT IN ( \
             SELECT DISTINCT platform FROM earnings \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', ?1) \
         ) \
           AND id NOT IN (SELECT MAX(id) FROM earnings GROUP BY platform) \
         RETURNING id"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![cutoff])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        if Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }
        ids.push(row.get(0)?);
    }
    Ok(ids)
}

impl Store {
    /// Return the last retention refusal message, or `""` when no warning is active.
    pub fn retention_warning(&self) -> String {
        self.retention_warning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn set_retention_warning(&self, msg: String) {
        let mut slot = self
            .retention_warning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = msg;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_budget(&mut self, budget: Option<Duration>) {
        self.purge_hooks.budget = budget;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_now(&mut self, now: Option<PurgeNowFn>) {
        self.purge_hooks.now = now;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_purge_after_delete_hook(&mut self, hook: Option<PurgeAfterDeleteHook>) {
        self.purge_hooks.after_delete = hook;
    }

    /// Delete expired `earnings` and `runtime_events` rows in one `BEGIN IMMEDIATE`
    /// transaction. Direct port of Go `Store.PurgeOldData` (`internal/store/purge.go:84-148`).
    ///
    /// Platform is the retention unit: any platform with at least one `earnings`
    /// row inside the window keeps all of its rows; a silent platform keeps its
    /// latest row per `(platform, account_id)`. Account registry and all other
    /// tables are never touched.
    pub fn purge_old_data(&mut self, retention_days: i32) -> Result<u64, PurgeError> {
        if retention_days <= 0 {
            return Ok(0);
        }
        let _guard = self.purge_gate.hold();

        let budget = {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.purge_hooks
                    .budget
                    .filter(|b| !b.is_zero())
                    .unwrap_or(PURGE_BUDGET)
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                PURGE_BUDGET
            }
        };
        let deadline = Instant::now() + budget;

        begin_immediate(&self.db, budget, deadline)?;
        let mut tx = RollbackGuard {
            conn: &self.db,
            committed: false,
        };

        let now = {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.purge_hooks
                    .now
                    .as_ref()
                    .map(|f| f())
                    .unwrap_or_else(SystemTime::now)
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                SystemTime::now()
            }
        };
        let cutoff = format_cutoff_rfc3339_nano(now, retention_days);
        let has_accounts = self.has_accounts();

        let keys =
            snapshot_expired_earnings_keys(tx.conn, &cutoff, has_accounts, budget, deadline)?;
        let mut latest_by_account: BTreeMap<(String, String), i64> = BTreeMap::new();
        for k in &keys {
            latest_by_account.insert((k.platform.clone(), k.account_id.clone()), k.id);
        }
        let mut expected_delete = Vec::new();
        for k in &keys {
            if latest_by_account.get(&(k.platform.clone(), k.account_id.clone())) != Some(&k.id) {
                expected_delete.push(k.id);
            }
        }

        let mut deleted_ids =
            delete_expired_earnings(tx.conn, &cutoff, has_accounts, budget, deadline)?;

        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = self.purge_hooks.after_delete.as_mut()
            && let Err(err) = hook(tx.conn, &mut deleted_ids, deadline)
        {
            if Instant::now() >= deadline {
                return Err(deferred_err(budget));
            }
            return Err(err);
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

        if Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }

        // runtime_events.created_at is written as datetime('now') ("YYYY-MM-DD HH:MM:SS", UTC).
        let events_deleted = tx.conn.execute(
            "DELETE FROM runtime_events \
             WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) < strftime('%Y-%m-%dT%H:%M:%f', datetime('now', ?1))",
            params![format!("-{retention_days} days")],
        )?;

        if Instant::now() >= deadline {
            return Err(deferred_err(budget));
        }

        // Commit runs outside the budget so a timeout during commit cannot report
        // Deferred for a purge that already deleted rows.
        tx.conn.execute_batch("COMMIT")?;
        tx.committed = true;
        drop(tx);

        self.set_retention_warning(String::new());
        Ok(deleted_ids.len() as u64 + events_deleted as u64)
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
