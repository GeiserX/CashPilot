# Offline schedule and notification comparison

Use Python 3.12+ and a trusted CashPilot checkout at `c3c833f4`. From
`rust/` on the hosted runner, after building `cashpilot-domain-replay`, run

```sh
python3 -IB compat/domain/check.py --source ../reference --candidate target/debug/cashpilot-domain-replay
```

The checker uses the Python standard library. It sends one JSON batch to
one Rust process with an empty environment. A mismatch exits nonzero and
prints up to 20 differences by job or by scenario, kind and field.

- The checker parses `app/main.py` and `app/update_check.py` without importing
  either. It compares registration order, IDs, intervals, first offsets and
  grace seconds using the source's default collection interval. For each
  Rust timer it jumps to the third slot, checks that only the latest run
  is emitted and holds it through the next slot to check overlap handling.
- It runs `app/notify_prefs.py` with a stub for the unused translation function.
  Synthetic cases compare normalization and errors, group membership, badge
  exclusions, clock requirements, quiet hours and push decisions. The checker
  uses `URGENT_KINDS` for automatic urgency and labels a blocked push deferred
  when its kind is in `WAITS` during quiet hours, following the server caller.

The schedule reader handles the pinned interval syntax. It does not run
APScheduler or exercise job bodies, startup ordering or late-run grace
boundaries. The [scheduler regression test](../../crates/scheduler/tests/parity.rs)
checks a run exactly 300 seconds late and one 1 ms past that limit.
The policy check uses injected local times and settings. It
opens no database and sends no notifications.
