//! Manual collection only. No task executor, timers or provider transport.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cashpilot_account_readings::{self as account_readings, write_collectors};
use cashpilot_collection_runtime::{Batch, Job, Runtime, Stream};
use cashpilot_earnings::Reading;
use cashpilot_notification_store::Store;
use cashpilot_notifications::DeviceMasks;
use cashpilot_readings::{self as readings, load_server, write_server};
use cashpilot_scheduler::{
    Action, Clock, CollectionHealth, Config, Outcome, Restored, Run, Scheduler,
};
use cashpilot_store_server::{LEGACY_3X_SCHEMA_PIN, is_supported_account_version};
use rusqlite::{Connection, OptionalExtension, params};

pub type Rates = BTreeMap<String, f64>;

/// Summarize a completed gather for any scheduler driver, independent of storage.
pub fn collection_outcome(batch: &Batch) -> Outcome {
    Outcome::Collection {
        configured: batch.configured,
        platforms_ok: batch.readings().count(),
    }
}

/// Run an ordered offline gather against a migrated synthetic server database.
/// SQLite is the history of record. A fresh parser cache per gather prevents a
/// failed transaction from providing a later job's previous balance.
pub fn run_server_batch(
    db: &mut Connection,
    observed_at: i64,
    mut jobs: Vec<Job>,
    rates: &Rates,
) -> Result<Batch, readings::Error> {
    let tx = db.transaction()?;
    for job in &mut jobs {
        // Only this parser uses a historical baseline for its fallback.
        if job.stream.platform() == "bytelixir"
            && job.context.previous_balance.is_none()
            && job.stream.account_id().is_none()
        {
            job.context.previous_balance = tx
                .query_row(
                    "SELECT balance FROM earnings WHERE platform=?1 AND source=?2
                 AND created_at <= datetime(?3, 'unixepoch') ORDER BY date DESC LIMIT 1",
                    params![job.stream.platform(), job.stream.source(), observed_at],
                    |row| row.get(0),
                )
                .optional()?;
        }
    }
    let batch = Runtime::default().run_batch(observed_at, jobs);
    for (stream, output) in batch.readings() {
        let rate = output
            .currency
            .as_ref()
            .and_then(|unit| rates.get(unit))
            .copied();
        write_server(&tx, stream, output, batch.observed_at, rate)?;
    }
    tx.commit()?;
    Ok(batch)
}

/// Replay trusted local jobs against an upgraded v22 synthetic server.
/// Only successful readings enter the writer's single transaction. A missing
/// ByteLixir baseline comes from committed history for the exact stream.
pub fn run_account_batch(
    db: &mut Connection,
    observed_at: i64,
    mut jobs: Vec<Job>,
    rates: &Rates,
) -> Result<Batch, account_readings::Error> {
    // Check before querying account_id, which does not exist on v21.
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !is_supported_account_version(version) {
        return Err(account_readings::Error::UnsupportedSchema);
    }
    for job in &mut jobs {
        let stream = &job.stream;
        if stream.platform() == "bytelixir" && job.context.previous_balance.is_none() {
            job.context.previous_balance = db
                .query_row(
                    "SELECT balance FROM main.earnings
                     WHERE platform=?1 AND source=?2 AND account_id=?3
                       AND created_at <= datetime(?4, 'unixepoch')
                     ORDER BY date DESC LIMIT 1",
                    params![
                        stream.platform(),
                        stream.source(),
                        stream.account_id().unwrap_or(""),
                        observed_at
                    ],
                    |row| row.get(0),
                )
                .optional()?;
        }
    }

    let batch = Runtime::default().run_batch(observed_at, jobs);
    let readings = batch.readings().map(|(stream, output)| {
        let rate = output
            .currency
            .as_ref()
            .and_then(|unit| rates.get(unit))
            .copied();
        (stream, output, rate)
    });
    write_collectors(db, readings, batch.observed_at)?;
    Ok(batch)
}

struct Storage {
    db: Connection,
    masks: DeviceMasks,
}

impl Storage {
    fn status(&mut self) -> cashpilot_notification_store::Result<Store<'_>> {
        Store::new(&mut self.db, &self.masks)
    }
}

/// A single synthetic installation, shared by all callers of one router.
/// The scheduler stays accessible while a gather holds the SQLite lock.
#[derive(Clone)]
pub struct Memory {
    scheduler: Arc<Mutex<Scheduler>>,
    storage: Arc<Mutex<Storage>>,
}

impl Memory {
    pub fn new() -> rusqlite::Result<Self> {
        let db = Connection::open_in_memory()?;
        // migrate() takes a filesystem path. Use the identical fresh schema and
        // the daily uniqueness index that migrate adds after upgrading columns.
        db.execute_batch(include_str!("../../store-server/src/schema.sql"))?;
        db.execute_batch(
            "CREATE UNIQUE INDEX idx_earnings_platform_source_date
             ON earnings(platform, source, date)",
        )?;
        // Legacy v21-only in-memory fixture store (matches run_server_batch -> readings).
        db.pragma_update(None, "user_version", LEGACY_3X_SCHEMA_PIN)?;
        let now = Clock::default();
        let (mut scheduler, startup) =
            Scheduler::start(Config::default(), now, now, Restored::default());
        for action in startup {
            if let Action::Run(run) = action {
                scheduler.finish(run, now, Outcome::Cancelled);
            }
        }
        Ok(Self {
            scheduler: Arc::new(Mutex::new(scheduler)),
            storage: Arc::new(Mutex::new(Storage {
                db,
                masks: DeviceMasks::from_catalog([], None),
            })),
        })
    }

    pub fn health(&self) -> CollectionHealth {
        self.scheduler.lock().unwrap().health()
    }

    pub fn readings(&self) -> Result<Vec<(Stream, Reading)>, readings::Error> {
        load_server(&self.storage.lock().unwrap().db)
    }

    pub fn last_attempt(&self) -> cashpilot_notification_store::Result<Option<bool>> {
        self.storage
            .lock()
            .unwrap()
            .status()?
            .last_collection_attempt()
    }

    fn stamp(&self, succeeded: bool) -> cashpilot_notification_store::Result<()> {
        self.storage
            .lock()
            .unwrap()
            .status()?
            .record_collection_attempt(succeeded)
    }

    /// Reserve the same manual collection slot used by POST /api/collect.
    /// A skipped overlap never modifies the attempt stamp.
    pub fn begin(&self, now: Clock) -> cashpilot_notification_store::Result<Option<Pending<'_>>> {
        let actions = self.scheduler.lock().unwrap().collect_now(now);
        let [Action::BeginCollection(run)] = actions.as_slice() else {
            return Ok(None);
        };
        let saved = self.stamp(false);
        let start = self
            .scheduler
            .lock()
            .unwrap()
            .collection_started(*run, now, saved.is_ok());
        saved?;
        let [Action::Run(active)] = start.as_slice() else {
            return Ok(None);
        };
        Ok(Some(Pending {
            memory: self,
            run: Some(*active),
            now,
        }))
    }
}

#[derive(Debug)]
pub enum Failure {
    Readings(readings::Error),
    Stamp(cashpilot_notification_store::Error),
}

/// Dropping a reservation cancels it. No actual task is spawned.
pub struct Pending<'a> {
    memory: &'a Memory,
    run: Option<Run>,
    now: Clock,
}

impl Pending<'_> {
    pub fn complete(mut self, jobs: Vec<Job>, rates: &Rates) -> Result<Batch, Failure> {
        let at = i64::try_from(self.now.wall.as_secs())
            .map_err(|_| Failure::Readings(readings::Error::InvalidReading))?;
        let result = run_server_batch(&mut self.memory.storage.lock().unwrap().db, at, jobs, rates);
        let outcome = match &result {
            Ok(batch) => collection_outcome(batch),
            Err(_) => Outcome::Failed,
        };
        // Serialize the success write with admission of the next attempt.
        let mut scheduler = self.memory.scheduler.lock().unwrap();
        let actions = scheduler.finish(self.run.take().unwrap(), self.now, outcome);
        if actions.contains(&Action::SaveCollectionSuccess) {
            self.memory.stamp(true).map_err(Failure::Stamp)?;
        }
        result.map_err(Failure::Readings)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(run) = self.run {
            self.memory
                .scheduler
                .lock()
                .unwrap()
                .finish(run, self.now, Outcome::Cancelled);
        }
    }
}

pub(crate) fn clock(seconds: u64) -> Clock {
    let time = Duration::from_secs(seconds);
    Clock {
        wall: time,
        monotonic: time,
    }
}
