# CashPilot scheduler store

This adapter implements `cashpilot_scheduler_runtime::Stamps` for one scheduler
and one private, synthetic SQLite database. It follows Rust `44f7ee9b` and the
collection, bell warm-up and vacuum paths in server `c3c833f4`
(`app/main.py` and `app/database.py`). It opens no paths and performs no
migration, credential conversion, provider calls or vacuum work.

## Host integration

On a blocking host thread, pass an idle, already migrated synthetic
`rusqlite::Connection` to `cashpilot_scheduler_store::start`. It checks the
schema version, sets a one-second busy timeout and takes exclusive ownership
of that connection. Give the returned `SqliteStamps` to the driver. Keep
`Worker` on the host thread, outside the driver's cancellable hooks.

```rust
use cashpilot_scheduler::Config;
use cashpilot_scheduler_runtime::{Failed, Jobs, Report, driver, system_clock};
use cashpilot_scheduler_store::start;
use rusqlite::Connection;
use tokio::runtime::Runtime;

fn run(
    rt: &Runtime,
    db: Connection,
    jobs: impl Jobs,
    stop: impl Future<Output = ()>,
) -> Result<Report, Failed> {
    let (stamps, worker) = start(db)?;
    let (control, owner) = driver(Config::default(), jobs, stamps, system_clock());
    let report = rt.block_on(async {
        tokio::pin!(owner);
        tokio::select! {
            report = &mut owner => report, // also handles failed startup
            _ = stop => {
                control.shutdown();
                owner.await
            }
        }
    });
    worker.shutdown()?;
    Ok(report)
}
```

Use a time-enabled runtime. Await the scheduler owner even on early shutdown.
Then call blocking `Worker::shutdown(self) -> Result<(), Failed>` before
reopening or removing the database. It closes admission, drains accepted
requests, closes SQLite and joins the thread. A panic, failed rollback that
leaves a transaction open, or failed close is reported as `Failed`. Dropping
the guard also joins but discards the result. The scheduler's
`Step::CloseDatabase` covers the host's other connections. Keep this private
connection alive through that step.

## Persistence and limits

- `Attempt(run)` and `Success` use the notification store's
  `record_collection_attempt(false)` and `record_collection_attempt(true)`.
  The worker acknowledges only after commit. The runtime withholds collection
  on a failed attempt write. A failed final write leaves the previous false
  stamp available for restart. The scheduler decides when to retry.
- Restore reads `last_collection_attempt()`, earnings existence and the
  vacuum timestamp separately. Missing or unreadable fields yield absent
  values. The notification store requires the migrated alerts layout for
  its status and history APIs. With no status, the viewer bell supplies
  legacy evidence, including recovery of disabled accounts. With a status
  or an unavailable bell, the fallback counts eligible kinds among the
  newest 100 history rows, without rechecking disabled-account recovery.
  Owner activity and synthetic error messages never count as history.
  Live proxy state is outside this adapter.
- `Vacuum(at)` upserts `config._last_vacuum_at` as UTC ISO 8601 with
  `+00:00` and Python microsecond precision, truncating smaller fractions.
  Restore accepts RFC 3339 timestamps with an explicit offset in the Unix
  epoch through UTC year 9999, excluding leap seconds. The scheduler runs
  vacuum on a missing stamp or at seven days. Hosts report job success
  only after maintenance finishes.
- A single SQLite thread processes one request at a time with one additional
  FIFO slot. Full or closed queues fail saves immediately and yield an empty
  restore. This bound applies to the adapter, independently of the driver's
  pending actions. Keep one driver and writer per database. There is no
  cross-process ordering or run ID in the persisted status.
- Cancellation drops the reply receiver. The worker skips abandoned requests
  and checks again before commit. A commit already underway can still land,
  always before the next accepted write. SQLite calls can outlast the
  driver's ten-second timeout. The busy timeout bounds lock contention only.
  Shutdown waits for the worker, including any such call.

The tests use migrated temporary fixtures, rejecting triggers and a test-only
SQLite function that pauses a success write until its caller cancels.
