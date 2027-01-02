# CashPilot scheduler

This crate models the CashPilot server at `c3c833f4` using the Rust standard
library. It performs no I/O. A single owner advances the scheduler with a
`Clock` containing UTC time since the Unix epoch and a monotonic reading,
both expressed as `Duration`. Keep the same monotonic origin for the lifetime
of an instance.

## Driver contract

1. Complete the ordered `BEFORE_START` steps with the application's normal
   startup checks. Supply a positive collection interval in minutes, an
   optional timeout and the update opt-in in `Config`. Use
   `retry::updates_enabled` for the environment setting. Decode missing or
   unreadable vacuum and collection stamps as `None` in `Restored`.
2. Call `Scheduler::start(config, boot, now, restored)` to obtain
   `(Scheduler, Vec<Action>)`. The boot reading starts the health grace period.
   The current reading anchors the 19 timers in `Config::jobs()`. Spawn
   `Action::Run(run)` asynchronously, in order, before starting the fleet
   listener. Pass the same handle back to `finish(run, now, outcome)`. A
   failed rate fetch still allows the first collection. Cancelling the
   refresh aborts that chain.
3. Drain new actions after every call. For `BeginCollection(run)`, persist
   an unsuccessful attempt and call `collection_started(run, now, saved)`
   with the result. Only the ensuing `Run` starts the collection deadline.
   Limit collector concurrency to `COLLECTOR_CONCURRENCY`. Call
   `collectors_ran(run)` as soon as gather returns, before any postprocessing
   that can fail, so a later `Failed` keeps the node-settling latch. Do not
   call it when the run fails before gather; the latch then stays unset. Return
   `Outcome::Collection { configured, platforms_ok }` for a normal gather,
   including one where every collector returned an error. Use `Failed` for a
   run-level error. Serialize the success stamp write before any later
   attempt write. A failed success write leaves the in-memory result intact.
   For `SaveVacuumStamp(at)`, persist the stamp and call
   `vacuum_saved(at, saved)` with the result. Only a saved stamp moves the
   weekly cooldown; after a failed write the next weekly tick vacuums again.
4. Recompute `next_wake_in(now)` after processing events and call `tick(now)`
   when due. `next_at(job)` is the next scheduled wall time, including
   cooldown ticks. A deadline emits `Cancel(run)` once. Report cancellation
   with `finish` when the task actually exits to release its lock. Manual
   requests enter via `collect_now(now)` and `force_update(job, now)`.
5. Read `running()`, `health()` and `update_stamp(job)` for observations.
   Use `health().age(now)` for the process health check and
   `health().bell_stale(now, config)` for the whole-second bell comparison.
   Update stamps track attempts and the last successful check separately.
   The caller retains the last known release payload on lookup failure.
6. Process `shutdown(now)` in order. Stop the fleet listener, stop scheduling,
   cancel outstanding work without waiting, stop the IP queue even when its
   cleanup may fail, close the shared database, then close collectors. Late
   replies are ignored. Discard old handles before creating a new scheduler.

Intervals remain anchored to registration, coalesce to the latest slot and
drop slots over 300 seconds late. Skips and failures leave the next slot
unchanged. Configuration takes effect on startup. The Python source has no
runtime interval replacement. The Rust driver applies one active run per
job across startup, manual and scheduled dispatch, and explicitly cancels
all tracked runs at shutdown. Python's separately spawned background tasks
sit outside the interval executor's instance limit and shutdown.

## Scope and source cases

| Source in app | Cases in tests |
| --- | --- |
| main.py lifespan, interval jobs and shutdown | test_main_routes.py, test_health_check_runs_apart.py, test_retention_on_startup.py, test_rates_do_not_hold_startup.py, test_vacuum_survives_restarts.py |
| main.py collection lock, attempt stamps, deadline and health | test_collection_run_timeout.py, test_cancelled_collection_run.py, test_ui_health_endpoint.py |
| update_check.py independent cooldowns | test_update_check_retry_after_failure.py, test_update_security_releases.py |
| main.py and database.py device link retry window | test_device_link_retry.py, test_retrying_device_notice.py |
| image_updates.py, claims.py and routers/claims.py per-service timing | [images/tests.rs](../../apps/server/src/action_routes/images/tests.rs), test_claims.py |

The host owns startup checks, runtime task execution, database writes,
release payloads, metrics, notifications and the job bodies. For the
device-link tick, `retry::DeviceLink::pending` and `tick` model one row
using supplied deployment and registration results. For images, flush pending
writes first, supply the owner's local date and hour to `retry::ImageRun::due`
and persist only a returned `stamp`. For claims, the host checks opt-in,
pauses, consent and window eligibility and supplies the next window, validated
provider wait and jitter to `retry::next_claim` and `retry::claim_wait_until`.
The tests use synthetic times and actions only.
