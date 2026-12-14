# CashPilot notification store

This blocking adapter follows CashPilot server `c3c833f4`. Use synthetic data
only. Give `Store::new` an idle mutable `rusqlite::Connection` and shared
`cashpilot_notifications::DeviceMasks`. The caller prepares a disposable
database with `cashpilot_store_server::migrate` and `SkipForCompatibility`.
The store checks the server version and alert columns. It opens no files,
reads no clock or environment and sends nothing.

## History and delivery

1. Construct `Alert::new(kind, subject, message)` with public routing metadata.
   Supply UTC instants to timestamped operations. The default cooldown is 24
   hours. Override `cooldown_hours` as the producer does, for example 1 for a
   claim, 8760 for a disabled account and 87600 for a flatline or reminder.
   Pass only synthetic, structured data in `account_evidence`. Only disabled
   accounts retain that JSON and `refused_at`.
2. Call `record_alert`. It serializes the lookup and write in an immediate
   transaction. The newest matching kind and subject inside the strict window
   gets updated text, category and evidence, even when the result is `None`.
   Switching a disabled account to collector evidence refreshes its timestamp.
   `Some(id)` identifies a new push or a still-pending claim or disabled
   account. Check `alert_push_pending` before retrying those two kinds.
3. Build a shared `Preferences::plan` for that same alert using an explicit
   owner-local time and synthetic channel availability. Pass the original ID,
   matching plan and simulated successful channel count to `settle`. It applies
   the policy's row action, acknowledges settled pushes and returns retry and
   worker cooldown decisions. Handle `release_error` even when retry is true.
   A failed acknowledgement propagates as an error. An adapter that tracks
   successful pushes can repeat just `acknowledge_alert_push`. The caller owns
   in-flight exclusion, scheduling, worker cooldowns and the claim job state.
4. Use `delete_alert(id)` for a single attempt and `clear_alerts(kind, subject)`
   for recovery. Each absent filter matches everything. `move_worker_alerts`
   moves worker and Docker subjects. `list_alerts(limit)` reads newest IDs
   first, with 50 matching the Python default. Treat history as private.
   `alert_subjects` and `alert_first_times` summarize a kind. Maintenance calls
   `trim_alerts(now)` to remove rows strictly older than 400 days.

## Bell and settings

- Call `record_collection_attempt(succeeded)` when the collection finishes.
  `last_collection_attempt` distinguishes no record from failure and success.
  `bell(owner, now, age_seconds, interval_minutes)` uses this status, falling
  back to restored alerts or earnings for older databases. Supply the elapsed
  monotonic age as whole seconds. Staleness begins after 2.5 intervals.
- The bell restores one row per eligible kind and subject from the newest 100
  rows. It resolves worker names, checks stored balance times against disabled
  account evidence, and replaces related collector and container symptoms.
  Owners also see the last day's activity by subject from the newest 500 rows.
  `Entry::group` exposes the shared group. `Bell::badge_count` excludes muted
  kinds while keeping every entry visible. Reading never acknowledges a push.
  This server revision has no per-user read receipts.
- Authorize the owner before reading `preferences` or calling
  `save_preferences(raw, actor, uid, now)`. Invalid settings leave the old
  value intact. Use the returned snapshot for the shared `Preferences::view`
  and planner. Missing or malformed stored JSON uses shared defaults.

## Scope and differences

The source rules are in `app/database.py`, `app/routers/notifications.py`,
`app/routers/claims.py` and the alert, activity and bell functions in
`app/main.py`. This is the persisted portion of the bell. The host supplies
authorization, live collection and balance observations, catalog details,
focus IDs, dynamic reminders, image updates, proxy caps and browser state.
A failed history read adds a warning. Other database read failures propagate.
The Rust save commits settings and audit together. Python commits them separately.

Shared redaction applies to every new message and restored entry. This caps
stored display text at 400 characters plus an ellipsis even for producers that
would store longer text in Python. Bell text clips at 200 plus an ellipsis.
Supply matching catalog masks and pre-mask known device IDs before recording.
Evidence uses JSON values and UTC timestamps, with no guarantee of byte-for-byte
Python JSON formatting. The store has no HTTP routes or delivery transport.

## Hosted verification

The synthetic cases in `tests/replay.rs` cover the database, delivery and
restart rules from `test_database.py`, `test_alert_pipeline_truth.py`,
`test_claims.py`, `test_account_disabled.py`, `test_notify_prefs.py`,
`test_collection_run_timeout.py` and `test_device_id_masking.py`.
They migrate temporary databases and inject all delivery results.

After including the crate under the workspace's `crates/*` glob, run from
`rust/` on a hosted runner with cached dependencies. The first command adds
the local package to the shared lockfile if needed.

```sh
cargo metadata --offline --format-version 1 >/dev/null
cargo fmt -p cashpilot-notification-store -- --check
cargo test --locked --offline -p cashpilot-notification-store
cargo clippy --locked --offline -p cashpilot-notification-store --all-targets -- -D warnings
```
