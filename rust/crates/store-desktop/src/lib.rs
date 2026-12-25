//! Blocking SQLite adapter for offline Desktop migration and compatibility checks.
//! The caller supplies a private scratch directory. No keyring, crypto or service
//! initialization occurs here. Opaque encrypted fields are never decoded.

mod purge;
mod schema;

pub use purge::{PURGE_BUDGET, PurgeError, PurgeHandle, WriteGate, WritePermit};
#[cfg(any(test, feature = "test-hooks"))]
pub use purge::{PurgeAfterDeleteHook, PurgeNowFn};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use schema::Layout;
use std::fmt;
use std::fs::DirBuilder;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DATABASE_NAME: &str = "cashpilot-desktop.db";
const BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const RETRY_BUDGET: Duration = Duration::from_secs(30);
const RETRY_PAUSE_NS: u64 = 50_000_000;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Unsupported(String),
    /// The database is one this version supports, but it needs an upgrade that only
    /// a takeover may do, after it has copied the data. Holds what is missing.
    UpgradeNeeded(String),
}

/// What opening a supported database for writing would do to its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaWork {
    /// It holds no table yet: the open creates the schema.
    New,
    /// Nothing is created, changed or deleted.
    Current,
    /// Something the schema needs is missing, named here. Adding it can also delete
    /// duplicate rows.
    Pending(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => err.fmt(f),
            Self::Sqlite(err) => err.fmt(f),
            Self::Unsupported(reason) => write!(f, "unsupported Desktop database ({reason})"),
            Self::UpgradeNeeded(reason) => {
                write!(f, "the Desktop database needs an upgrade first ({reason})")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Sqlite(err) => Some(err),
            Self::Unsupported(_) | Self::UpgradeNeeded(_) => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `attempt` gets how long SQLite may wait by itself: never longer than what is left.
fn retry_busy<T>(budget: Duration, mut attempt: impl FnMut(Duration) -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + budget;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match attempt(BUSY_TIMEOUT.min(left)) {
            Err(Error::Sqlite(err)) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(Error::Sqlite(err));
                }
                // Restart SQLite's short busy handler at a different phase from a peer.
                let pause = Duration::from_nanos(fastrand::u64(..RETRY_PAUSE_NS));
                std::thread::sleep(pause.min(remaining));
            }
            other => return other,
        }
    }
}

/// Why a database is opened.
#[derive(Clone, Copy)]
enum Purpose<'a> {
    /// To use it. What the schema needs is added first.
    Use,
    /// To use it, unless old data must be upgraded first.
    UseCurrent,
    /// To upgrade it for a takeover. Holds how long a wait may still take.
    TakeOver(&'a dyn Fn() -> Duration),
}

impl Purpose<'_> {
    fn wait(self) -> Duration {
        match self {
            Self::TakeOver(left) => left().min(RETRY_BUDGET),
            _ => RETRY_BUDGET,
        }
    }
}

/// One connection per handle, shared by neither a pool nor a background task.
pub struct Store {
    /// Before `db`: fields are dropped in this order, and a purge must end first.
    pub(crate) purge_gate: purge::StoreGate,
    db: Connection,
    pub(crate) path: PathBuf,
    layout: Layout,
    pub(crate) retention_warning: Arc<Mutex<String>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) purge_hooks: Arc<Mutex<purge::PurgeHooks>>,
    #[cfg(any(test, feature = "test-hooks"))]
    write_retry_budget: Option<Duration>,
}

impl Store {
    /// Open the baseline Desktop schema without opting into account imports.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_dir(data_dir.as_ref(), Layout::Baseline)
    }

    /// Open or reopen a Desktop #553 copy. Upgrade the baseline and account
    /// schema together under one writer lock, leaving older readings unassigned.
    pub fn open_with_accounts(data_dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_dir(data_dir.as_ref(), Layout::Accounts)
    }

    /// Open or upgrade a Desktop database with the account schema installed,
    /// running `before_commit` inside the schema migration write transaction
    /// right before it commits (for fault-injection rollback testing).
    ///
    /// `before_commit` can run more than once: when the commit returns
    /// `SQLITE_BUSY`, `Store::write` retries the whole transaction, hook
    /// included. Keep external side effects out of the hook; it may only act
    /// through the transaction it is given.
    pub fn open_with_accounts_before_commit<F>(
        data_dir: impl AsRef<Path>,
        before_commit: F,
    ) -> Result<Self>
    where
        F: FnMut(&Transaction<'_>) -> Result<()>,
    {
        Self::open_dir_with_hook(
            data_dir.as_ref(),
            Layout::Accounts,
            Purpose::Use,
            |_| Ok(()),
            |_| Ok(()),
            before_commit,
        )
    }

    /// Open a database that already has the account schema, or a new one. A database
    /// that needs an upgrade is refused with [`Error::UpgradeNeeded`] and stays as it is,
    /// also when the need appears while this waits for the writer lock.
    pub fn open_current_accounts(data_dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_dir_with_hook(
            data_dir.as_ref(),
            Layout::Accounts,
            Purpose::UseCurrent,
            |_| Ok(()),
            |_| Ok(()),
            |_| Ok(()),
        )
    }

    /// Upgrade a database for a takeover, and close it.
    ///
    /// The journal mode stays as it is, and a WAL is not moved into the main file before the
    /// upgrade is saved: when `before_change` refuses, the files are as they were. The next
    /// normal open switches to WAL.
    ///
    /// - `wait` says how long another program may still be waited for. It is asked at the
    ///   start of each wait, and no wait is longer than [`Store::write`] has.
    /// - `after_open` runs once on the new connection, before anything is written.
    /// - `before_change` runs inside the writer transaction, before its first change.
    ///   Nobody else can commit from there on, so what it reads is what is upgraded.
    /// - `before_commit` runs inside the same transaction, after the last change.
    ///
    /// The two transaction hooks run again on every busy retry. An error from any hook
    /// rolls back and is returned. Every error means that nothing was upgraded.
    pub fn migrate_accounts(
        data_dir: impl AsRef<Path>,
        wait: &dyn Fn() -> Duration,
        after_open: impl FnOnce(&Connection) -> Result<()>,
        before_change: impl FnMut(&Transaction<'_>) -> Result<()>,
        before_commit: impl FnMut(&Transaction<'_>) -> Result<()>,
    ) -> Result<()> {
        let store = Self::open_dir_with_hook(
            data_dir.as_ref(),
            Layout::Accounts,
            Purpose::TakeOver(wait),
            after_open,
            before_change,
            before_commit,
        )?;
        // An error here would say that nothing was changed, but the upgrade is saved.
        let _ = store.close();
        Ok(())
    }

    /// What a writable open would do to the database behind `conn`, without changing it.
    /// The database must have passed [`Store::validate_accounts_readonly`].
    pub fn accounts_schema_work(conn: &Connection) -> Result<SchemaWork> {
        let expected = schema::Reference::new(Layout::Accounts)?;
        if !conn.is_autocommit() {
            return expected.work(conn);
        }
        let read = conn.unchecked_transaction()?;
        expected.work(&read)
    }

    /// Validate that an already-opened read-only SQLite connection has a compatible
    /// Desktop schema (including `application_id=0`, `user_version=0`, and supported tables)
    /// without modifying the database or enabling WAL.
    pub fn validate_accounts_readonly(conn: &Connection) -> Result<()> {
        let expected = schema::Reference::new(Layout::Accounts)?;
        expected.validate(conn)
    }

    /// Whether this handle opened with the account schema installed.
    pub fn has_accounts(&self) -> bool {
        matches!(self.layout, Layout::Accounts)
    }

    fn open_dir(data_dir: &Path, layout: Layout) -> Result<Self> {
        Self::open_dir_with_hook(
            data_dir,
            layout,
            Purpose::Use,
            |_| Ok(()),
            |_| Ok(()),
            |_| Ok(()),
        )
    }

    fn open_dir_with_hook(
        data_dir: &Path,
        layout: Layout,
        purpose: Purpose<'_>,
        after_open: impl FnOnce(&Connection) -> Result<()>,
        before_change: impl FnMut(&Transaction<'_>) -> Result<()>,
        before_commit: impl FnMut(&Transaction<'_>) -> Result<()>,
    ) -> Result<Self> {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(data_dir).map_err(Error::Io)?;
        Self::open_file_with_hook(
            &data_dir.join(DATABASE_NAME),
            layout,
            schema::SEED_REMOVALS,
            purpose,
            after_open,
            before_change,
            before_commit,
        )
    }

    fn open_file(path: &Path, layout: Layout, seed: &str) -> Result<Self> {
        Self::open_file_with_hook(
            path,
            layout,
            seed,
            Purpose::Use,
            |_| Ok(()),
            |_| Ok(()),
            |_| Ok(()),
        )
    }

    fn open_file_with_hook(
        path: &Path,
        layout: Layout,
        seed: &str,
        purpose: Purpose<'_>,
        after_open: impl FnOnce(&Connection) -> Result<()>,
        mut before_change: impl FnMut(&Transaction<'_>) -> Result<()>,
        mut before_commit: impl FnMut(&Transaction<'_>) -> Result<()>,
    ) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut db = Connection::open_with_flags(path, flags)?;
        let taking_over = matches!(purpose, Purpose::TakeOver(_));
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        if taking_over && std::fs::symlink_metadata(wal).is_ok_and(|meta| meta.len() > 0) {
            // Closing the last connection would move the WAL into the main file, also after a
            // refusal.
            db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        }
        after_open(&db)?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.pragma_update(None, "foreign_keys", true)?;
        let expected = schema::Reference::new(layout)?;
        let refuse_upgrade = |conn: &Connection| match expected.work(conn)? {
            SchemaWork::Pending(why) if matches!(purpose, Purpose::UseCurrent) => {
                Err(Error::UpgradeNeeded(why))
            }
            _ => Ok(()),
        };

        // WAL is persistent and cannot be enabled inside the migration. Check
        // compatibility before changing it, then recheck under the writer lock.
        retry_busy(purpose.wait(), |wait| {
            db.busy_timeout(wait)?;
            let read = db.transaction()?;
            expected.validate(&read)?;
            refuse_upgrade(&read)?;
            read.commit()?;
            if taking_over {
                return Ok(());
            }
            let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(Error::Unsupported("WAL unavailable".into()));
            }
            Ok(())
        })?;

        let mut store = Self {
            db,
            path: path.to_path_buf(),
            layout,
            purge_gate: purge::StoreGate::default(),
            retention_warning: Arc::new(Mutex::new(String::new())),
            #[cfg(any(test, feature = "test-hooks"))]
            purge_hooks: Arc::new(Mutex::new(purge::PurgeHooks::default())),
            #[cfg(any(test, feature = "test-hooks"))]
            write_retry_budget: None,
        };
        store.write_within(purpose.wait(), |tx| {
            expected.validate(tx)?;
            refuse_upgrade(tx)?;
            before_change(tx)?;
            layout.upgrade(tx, seed)?;
            before_commit(tx)
        })?;
        if taking_over {
            // The upgrade is saved, so this must not look like a failure of it.
            let _ = store
                .db
                .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false);
        }
        Ok(store)
    }

    /// Use for reads. All changes should go through `write`.
    pub fn connection(&self) -> &Connection {
        &self.db
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_write_retry_budget(&mut self, budget: Option<Duration>) {
        self.write_retry_budget = budget;
    }

    /// Acquire the writer lock before reading mutable state. A busy error can
    /// replay the whole transaction, so keep external side effects out of `op`.
    pub fn write<T>(&mut self, op: impl FnMut(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let budget = {
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.write_retry_budget
                    .filter(|b| !b.is_zero())
                    .unwrap_or(RETRY_BUDGET)
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            {
                RETRY_BUDGET
            }
        };
        self.write_within(budget, op)
    }

    /// [`Store::write`] that waits for another writer no longer than `budget`.
    pub fn write_within<T>(
        &mut self,
        budget: Duration,
        mut op: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.purge_gate.wait();
        let mut deadline = Instant::now() + budget;
        let result = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let attempt = (|| {
                self.db.busy_timeout(BUSY_TIMEOUT.min(left))?;
                let tx = self
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let value = op(&tx)?;
                tx.commit()?;
                Ok(value)
            })();
            match attempt {
                Err(Error::Sqlite(err))
                    if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) =>
                {
                    if self.purge_gate.wait() {
                        deadline = Instant::now() + budget;
                        continue;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break Err(Error::Sqlite(err));
                    }
                    // Restart SQLite's short busy handler at a different phase from a peer.
                    let pause = Duration::from_nanos(fastrand::u64(..RETRY_PAUSE_NS));
                    std::thread::sleep(pause.min(remaining));
                }
                other => break other,
            }
        };
        // What uses the connection next has its own time.
        self.db.busy_timeout(BUSY_TIMEOUT)?;
        result
    }

    /// Close the connection. No [`PurgeHandle`] of this store deletes anything afterwards:
    /// a purge that already runs ends first, and a later one returns [`PurgeError::Closed`].
    /// Dropping the store does the same.
    pub fn close(self) -> Result<()> {
        self.purge_gate.close();
        self.db.close().map_err(|(_, err)| Error::Sqlite(err))
    }
}

/// Create or upgrade one explicitly named Desktop database and close it.
pub fn migrate(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    if path.file_name() != Some(std::ffi::OsStr::new(DATABASE_NAME)) {
        return Err(Error::Unsupported(format!("expected {DATABASE_NAME}")));
    }
    Store::open_file(path, Layout::Baseline, schema::SEED_REMOVALS)?.close()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_seed_rolls_back_schema_dedupe_backfill_and_partial_seed_before_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TABLE removed_services;
             DROP INDEX idx_fleet_devices_kind_name;
             ALTER TABLE securevm_sweeps DROP COLUMN owed;
             INSERT INTO runtime_events(slug,event,created_at) VALUES ('gone','removed','then');
             INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
               VALUES ('live','c','n','i','running','docker','then','then');
             INSERT INTO fleet_devices(kind,name,created_at,updated_at)
               VALUES ('worker','a','then','then'),('worker','a','then','then');",
        ).unwrap();
        drop(db);

        let failed = Store::open_file(
            &path,
            Layout::Baseline,
            "INSERT INTO removed_services(slug) VALUES ('partial');
            INSERT INTO no_such_table VALUES (1)",
        );
        assert!(matches!(failed, Err(Error::Sqlite(_))));
        let db = Connection::open(&path).unwrap();
        let check = |query| {
            db.query_row(query, [], |row| row.get::<_, bool>(0))
                .unwrap()
        };
        assert!(check(
            "SELECT count(*)=0 FROM sqlite_schema WHERE name IN ('removed_services','idx_fleet_devices_kind_name')"
        ));
        assert!(check(
            "SELECT count(*)=0 FROM pragma_table_info('securevm_sweeps') WHERE name='owed'"
        ));
        assert!(check("SELECT count(*)=2 FROM fleet_devices"));
        assert!(check("SELECT generation='' FROM deployments"));
        drop(db);

        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        let succeeded: bool = db
            .query_row(
                "SELECT (SELECT group_concat(slug) FROM removed_services)='gone'
             AND (SELECT count(*) FROM fleet_devices)=1
             AND (SELECT length(generation) FROM deployments)=16
             AND EXISTS(SELECT 1 FROM pragma_table_info('securevm_sweeps') WHERE name='owed')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(succeeded);
    }

    #[test]
    fn account_failure_rolls_back_both_upgrades() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_NAME);
        migrate(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "DROP TABLE removed_services;
             ALTER TABLE earnings DROP COLUMN fx_rate_usd;
             INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then');",
        )
        .unwrap();
        drop(db);

        // Inject a conflict after validation, so the account upgrade fails
        // only after it has appended account_id and created earnings_imports.
        let failed = Store::open_file(
            &path,
            Layout::Accounts,
            "CREATE TABLE earnings_accounts(old TEXT)",
        );
        assert!(matches!(failed, Err(Error::Unsupported(_))));
        let db = Connection::open(&path).unwrap();
        let rolled_back: bool = db
            .query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema
                 WHERE name IN ('removed_services','earnings_accounts','earnings_imports'))
             AND NOT EXISTS (SELECT 1 FROM pragma_table_info('earnings')
                 WHERE name IN ('fx_rate_usd','account_id'))
             AND (SELECT balance FROM earnings)=2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(rolled_back);
        drop(db);
        Store::open_with_accounts(dir.path())
            .unwrap()
            .close()
            .unwrap();
    }

    /// SQLite waits inside a write no longer than the write may take. What comes next has the
    /// normal wait again.
    #[test]
    fn a_short_write_leaves_the_connection_its_normal_wait() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let wait = |db: &Connection| {
            db.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let normal = i64::try_from(BUSY_TIMEOUT.as_millis()).unwrap();
        let inside = store
            .write_within(Duration::from_millis(90), |tx| Ok(wait(tx)))
            .unwrap();
        assert!(inside <= 90, "{inside}");
        assert_eq!(wait(&store.db), normal);
        assert_eq!(store.write(|tx| Ok(wait(tx))).unwrap(), normal);
    }

    #[test]
    fn retry_budget_expires_and_other_errors_do_not_replay() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let peer = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        peer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let error = retry_busy(Duration::ZERO, |wait| {
            assert!(wait.is_zero());
            store.db.execute("DELETE FROM routes", [])?;
            Ok(())
        })
        .unwrap_err();
        assert!(
            matches!(error, Error::Sqlite(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
        );
        peer.execute_batch("ROLLBACK").unwrap();

        let mut attempts = 0;
        let error = store
            .write(|tx| {
                attempts += 1;
                tx.execute("INSERT INTO routes VALUES('a',1,'then')", [])?;
                tx.execute("INSERT INTO routes VALUES('a',2,'later')", [])?;
                Ok(())
            })
            .unwrap_err();
        assert!(
            matches!(error, Error::Sqlite(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation))
        );
        assert_eq!(attempts, 1);
        store.close().unwrap();
        let reopened = Store::open(dir.path()).unwrap();
        let count: i64 = reopened
            .db
            .query_row("SELECT count(*) FROM routes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}
