# cashpilot-heartbeat

A serial heartbeat loop for synthetic worker and Desktop scenarios. Each attempt
carries a `cashpilot_fleet::worker::Heartbeat` that a test can pass directly to
`Registry::receive`. All communication stays in memory.

## API

1. Create a bounded Tokio `mpsc::channel::<Attempt>`. Pass its sender, a
   `Profile`, and a `Clock` to `Reporter::new`. The clock pairs a Tokio
   `Instant` with a supplied UTC offset since midnight. Create the reporter
   when starting the scenario so its initial health age begins there.
2. Await `reporter.run(observe, cancel)`. The injected closure returns a
   future yielding `Result<Observation, PreparationFailed>` for each turn.
   The cancellation future resolves to `()`. Await completion before starting
   another pairing. The reporter starts no background tasks.
3. In another future, read each `Attempt`, inspect its report, and send
   `Ok(Reply::default())`, a populated reply, or `Err(DeliveryFailed::Connection)` on
   `respond`. Dropping the responder also indicates failure. Ignore queued
   attempts whose responder is already closed after cancellation or timeout.
   Use `Unauthorized` or `Forbidden` to retain the corresponding health
   category. The failure type carries no raw response data.
4. Use the cloneable `Handle` to inspect `status()`, check `activity()` and
   `queue(window)`, or supply a synthetic runtime state to `health(...)`.
   The returned `cashpilot_health::Worker` is current at that instant. Call
   `Health::report(Duration::ZERO)` immediately or pass its age if cached.

## Cases

- Both active profiles observe immediately. A worker waits 60 seconds after
  each completed attempt. Desktop starts its ticker after the first attempt,
  defaults nonpositive intervals to one minute and skips missed ticks.
  Preparation errors, lost replies and timeouts retry on the regular schedule.
  The channel exchange budget is 15 seconds for a worker and 30 for Desktop.
- Status tracks completion and success separately. Success clears the error
  and failure streak. Before the first success the display stamp is `never`.
  Health applies its own thresholds of 12 consecutive failures or more than
  16 minutes since success or startup. A stalled observation ages without
  adding failures. Unconfigured and refused profiles return without observing.
- A listed empty inventory is complete if the other reads succeeded. Partial
  worker reports retain measured counters. Desktop falls back to stored
  first copies without counters, normalizes live copies and reports only
  paired traffic counters. Unknown values remain distinct from zero. Absent
  Desktop earnings preserve the last figures until the loop stops.
- Worker activity starts disabled. A completed window queued while enabled
  replaces its predecessor. The fleet activity contract applies the reply
  to the sent sequence. Failed delivery, explicit storage failure and delayed
  acknowledgment of an older window preserve the current one. Three replies
  missing a previously seen setting switch activity off.
- Cancellation takes priority over a ready turn, interrupts observation,
  channel delivery or waiting, and leaves the interrupted attempt uncounted.
  Dropping the task clears the paired earnings and queued activity even if
  the caller never resolves the cancellation future.

The paused-time integration cases are in `tests/cycles.rs`. The source
behaviors come from worker `app/worker_api.py` at `c3c833f4`, Desktop
`upstream_client.go`, `heartbeat_traffic.go` and `internal/upstream/upstream.go`
at `26eaf87a`, and the fleet and health contracts at `21e0b0dc`.

## Limits

Only the inventory, counter, disk, version and activity fields modeled in
`src/payload.rs` are projected. Activity windows are synthetic, already
finished and limited to a few sample fields. The caller supplies all input,
including runtime health. There is no live collection, address handling,
authorization, enrollment, command negotiation, persistence or external I/O.
This excludes immediate follow-ups tied to enrollment or command features.
The exchange deadline models a whole in-memory operation. Observation itself
may stall until cancelled. Sources should return typed errors and yield
cooperatively. Desktop uses the same worker health thresholds when projected
to `Worker`, even for a configured period longer than the stale window.
