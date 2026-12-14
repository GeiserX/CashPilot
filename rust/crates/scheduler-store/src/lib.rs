//! SQLite stamps for a single scheduler owner and an injected synthetic database.
//! Keep the blocking [`Worker`] outside Tokio and join it after the driver exits.
#![forbid(unsafe_code)]

mod storage;

use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::Restored;
use cashpilot_scheduler_runtime::{Failed, Stamp, Stamps};
use cashpilot_store_server::is_supported_reader_version;
use rusqlite::Connection;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

enum Request {
    Restore(oneshot::Sender<Restored>),
    Save(Stamp, oneshot::Sender<Result<(), Failed>>),
}

/// The nonblocking endpoint passed to `cashpilot_scheduler_runtime::driver`.
pub struct SqliteStamps {
    queue: mpsc::WeakSender<Request>,
}

/// Owns the only persistent sender and the SQLite thread. Dropping this guard
/// also closes admission and joins, including during unwinding.
#[must_use = "keep the worker until the scheduler exits, then call shutdown"]
pub struct Worker {
    queue: Option<mpsc::Sender<Request>>,
    thread: Option<JoinHandle<Result<(), Failed>>>,
}

/// Blocking setup. Transfer an idle, migrated, private synthetic connection.
/// Start exactly one worker per database. This crate never opens a path.
pub fn start(db: Connection) -> Result<(SqliteStamps, Worker), Failed> {
    db.busy_timeout(Duration::from_secs(1))
        .map_err(|_| Failed)?;
    let version: i32 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|_| Failed)?;
    if !db.is_autocommit() || !is_supported_reader_version(version) {
        return Err(Failed);
    }

    // The runtime submits one operation at a time. Leave one slot for its
    // successor if cancellation races with a SQLite call already in progress.
    let (queue, requests) = mpsc::channel(1);
    let thread = thread::Builder::new()
        .name("scheduler-store".into())
        .spawn(move || serve(db, requests))
        .map_err(|_| Failed)?;
    Ok((
        SqliteStamps {
            queue: queue.downgrade(),
        },
        Worker {
            queue: Some(queue),
            thread: Some(thread),
        },
    ))
}

impl Worker {
    /// Blocking teardown. Call outside the runtime after awaiting its owner.
    /// Returns failure on a worker panic, a poisoned transaction or close error.
    pub fn shutdown(mut self) -> Result<(), Failed> {
        self.join()
    }

    fn join(&mut self) -> Result<(), Failed> {
        drop(self.queue.take());
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Failed)??;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

impl SqliteStamps {
    // Never hold a strong sender across an await. A stopped runtime cannot
    // strand the worker waiting for the last sender to disappear.
    fn submit(&self, request: Request) -> Result<(), Failed> {
        self.queue
            .upgrade()
            .ok_or(Failed)?
            .try_send(request)
            .map_err(|_| Failed)
    }
}

impl Stamps for SqliteStamps {
    async fn restore(&self) -> Restored {
        let (reply, response) = oneshot::channel();
        if self.submit(Request::Restore(reply)).is_err() {
            return Restored::default();
        }
        response.await.unwrap_or_default()
    }

    async fn save(&self, stamp: Stamp) -> Result<(), Failed> {
        let (reply, response) = oneshot::channel();
        self.submit(Request::Save(stamp, reply))?;
        response.await.map_err(|_| Failed)?
    }
}

fn serve(mut db: Connection, mut requests: mpsc::Receiver<Request>) -> Result<(), Failed> {
    let masks = DeviceMasks::from_catalog([], None);
    while let Some(request) = requests.blocking_recv() {
        match request {
            Request::Restore(reply) => {
                if !reply.is_closed() {
                    let _ = reply.send(storage::restore(&mut db, &masks));
                }
            }
            Request::Save(stamp, reply) => {
                if reply.is_closed() {
                    continue;
                }
                let result = storage::save(&mut db, &masks, stamp, &reply);
                // Never let a failed rollback leak changes into a later request.
                if !db.is_autocommit() {
                    return Err(Failed);
                }
                let _ = reply.send(result);
            }
        }
    }
    db.close().map_err(|_| Failed)
}
