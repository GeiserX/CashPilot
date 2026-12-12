# CashPilot scheduler runtime

This library drives `cashpilot-scheduler` on
Tokio 1. It owns the scheduler, the timer wait, all job tasks and the stamp
writer. Applications supply the actual operations. The crate opens no
connections and uses no credentials or environment variables.

## Running the driver

Call `driver` with a scheduler config, implementations of `Jobs` and `Stamps`,
and a function that returns `Clock`. Poll the returned owner on a Tokio
runtime with time enabled. The control handle is cloneable. This example
accepts the host's adapters and a shutdown signal.

```rust
use cashpilot_scheduler::{Config, Job};
use cashpilot_scheduler_runtime::{Jobs, Stamps, driver, system_clock};

async fn run(jobs: impl Jobs, store: impl Stamps, shutdown: impl Future<Output = ()>) {
    let (control, owner) = driver(Config::default(), jobs, store, system_clock());
    let task = tokio::spawn(owner);

    // The first snapshot waits for startup. A fatal step closes the channel.
    if let Ok(view) = control.snapshot().await {
        println!("Collection age {:?}", view.health.age(view.now));
        let _ = control.collect_now().await;
        let _ = control.force_update(Job::UpdateCheckAndroid).await;
        shutdown.await;
    }

    control.shutdown();
    let report = task.await.expect("scheduler owner panicked");
    println!("Failed steps {:?}", report.failed_steps);
}
```

Keep a handle available to signal shutdown even during startup. Dropping
all handles also requests shutdown. Await the owner to guarantee cleanup.
A manual request acknowledges the scheduler's first action. Collection
returns `BeginCollection` or `CollectionSkipped`. Update checks return `Run`,
`Overlap` or `None` for opt-out or a non-update job. Acknowledgement does
not imply that the job or its write succeeded. Requests after shutdown
return `Stopped`.

`snapshot` reports the clock, collection health, active runs including
pending attempts, next interval times, release stamps, the last saved vacuum time, outstanding writes
and write failures. A successful snapshot means the scheduler is running.
`Jobs::observe` receives every dispatched action in order, including
misses, failures, overlaps and cancellations. Keep this callback short and
nonblocking. Tokio chooses when spawned job bodies first execute.

## Adapter contract and parity

The reference is CashPilot server `c3c833f4`, especially `lifespan`,
`_run_collection` and `_run_vacuum` in `app/main.py` and
`record_collection_attempt` in `app/database.py`.

* The owner samples boot time before awaiting each `BEFORE_START` step in
  order. Return `Err(Failed)` from `Jobs::step` for a fatal check. Handle
  best-effort checks inside the adapter. `Stamps::restore` returns
  `Restored` after startup checks. Use `None` for each missing or unreadable
  stamp. All startup jobs are spawned before the fleet listener starts.
  The first collection follows the startup exchange-rate task, including
  a failed refresh. Cancellation ends that chain.
* The scheduler controls all 19 intervals, coalescing, misfire grace,
  cooldowns, overlap and collection deadlines. Each wake uses the latest
  `next_wake_in`. `system_clock()` reads UTC and Tokio elapsed time. For
  paused tests, derive both fields from one Tokio `Instant`, adding a
  synthetic epoch to the wall reading. Independent wall jumps become
  visible on the next wake, completion or command.
* Implement `Jobs::run` using the supplied `Run`. Bound provider concurrency
  inside the collection job to `COLLECTOR_CONCURRENCY`. Return
  `Outcome::Collection { configured, platforms_ok }` for a completed gather
  even when every provider failed. Use `Failed` for a run-level failure.
  If work after gathering can fail, override `Jobs::collect` and await
  `gather.finished()` as soon as the gather returns. This sets the settling
  flag before postprocessing. A job that returns its gather outcome directly
  can use the default implementation, which calls `Jobs::run`.
  A worker panic is treated as failure. Job identity survives a panic or
  abort, so a timed-out collection keeps its lock until its task exits.
* Implement `Stamps::save` as a cancellation-safe, committed write.
  `Attempt(run)` replaces the single collection status with false. Its
  acknowledgement starts the collection deadline. A failed attempt write
  prevents collection. `Success` replaces that status with true. A failed
  success write preserves in-memory health. `Vacuum(at)` saves the UTC
  completion time since the Unix epoch. Only a successful write advances the
  cooldown. A failure or timeout preserves the previous saved time.
  A single FIFO writer prevents an
  old success from overwriting a newer attempt while other jobs continue.
* Shutdown stops the listener and scheduler, cancels and joins jobs and
  the stamp writer, stops IP checks, closes the database and finally
  closes collectors. Pending writes are discarded. A cancelled collection
  never emits a success stamp. A failed or interrupted startup still calls
  the last three cleanup steps, so they must tolerate partial initialization.
  Listener operations, each cleanup step and each write have an independent
  ten-second `IO_LIMIT`. A timeout counts as failure. Later cleanup steps
  still run. Keep diagnostics in the adapter. The final `Report` includes
  failed steps, completed write failures and optional final health.

## Differences and limits

The Rust scheduler enforces one active run per job across startup, manual
and interval work. Python's separate background tasks can overlap the
interval executor. This driver tracks and drains both kinds of work.
Adapters must yield cooperatively and keep work inside their futures.
Tokio cannot stop synchronous blocking code or tasks detached by an adapter.
Dropping the owner future aborts its task sets but skips asynchronous
cleanup and the join guarantee. Startup checks and restore have no automatic
timeout and can be interrupted with the control handle.

The host implements the startup checks, provider calls, persistence format,
fleet and IP services, notifications, release payloads and per-row retry
logic. The crate supplies no server route or process signal handler.

## Hosted checks

After the workspace lockfile includes this crate, run from `rust/` on a
hosted runner. The regression suite uses fake adapters and paused Tokio
time, including a blocked attempt, an expired deadline, panics, cancellation
during startup and cleanup, and checks for surviving tasks.

```sh
cargo fmt -p cashpilot-scheduler-runtime -- --check
cargo clippy --locked -p cashpilot-scheduler-runtime --all-targets -- -D warnings
cargo test --locked -p cashpilot-scheduler-runtime --all-targets
cargo test --locked -p cashpilot-scheduler-runtime --doc
```
