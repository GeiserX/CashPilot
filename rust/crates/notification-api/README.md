# CashPilot notification API

In-process Axum/Tower replay of the three server routes at CashPilot
`c3c833f4`. The response shapes and status signals follow
`rust/compat/http/routes.jsonl`. Use only disposable synthetic inputs.

## Running a fixture

1. Create a fresh temporary file with
   `cashpilot_store_server::migrate(path, CredentialMigration::SkipForCompatibility)`.
   Open that file with `rusqlite::Connection`. Seed history and collection
   status through `cashpilot_notification_store::Store` if needed.
2. Build `Fixture::new(Clock { utc, local, last_run_age_seconds, interval_minutes })`.
   Supply UTC for audit and activity timestamps and whole elapsed seconds
   for staleness. `local` is an optional pair of owner-local `LocalTime`
   (Monday is 0) and zone name. With `None` the view reports UTC and
   `quiet_now: false`. The router never consults the system clock.
3. Set optional `Channels` presence flags, synthetic catalog `DeviceMasks`,
   and any extra synthetic rows described below. Call `routes(db, fixture)`
   to validate the schema and take ownership of the idle connection.
4. Use `tower::ServiceExt::oneshot` on a router clone. Insert a synthetic
   `Caller` in the request extensions. Without it all three operations
   return 401. No header, cookie or request field supplies a role.

The router serializes small blocking SQLite operations with a mutex.
Use one private database per fixture with no concurrent external writers.
See `tests/routes.rs` for complete examples.

## Coverage

| Route | Python source | Behavior |
| --- | --- | --- |
| GET /api/notifications | app/routers/notifications.py, app/notify_prefs.py | Owner view from shared preferences, six English groups, available channel names, timezone and quiet hours |
| PUT /api/notifications | app/routers/notifications.py | Owner check before reading JSON, replacement with defaults for omitted groups, validation errors as 400 detail, persisted settings and audit, updated view |
| GET /api/collector-alerts | app/main.py, api_collector_alerts and _warm_collector_alerts | Restored and extra alerts, role filtering, 200-character clipping, focus hashes, reminders, badge exclusions, collection status and staleness after 2.5 intervals |

`Caller::Viewer` and `Writer` can read the bell. `Reader` and `Fleet`
receive 403 on all three operations. `Owner { uid, name }` and `Admin`
can also manage settings and see activity, image updates, paused claims
and tax reminders. Admin saves use actor `api` and UID 0. Only an owner
with a positive UID receives synthetic device fields.

The tests cover cases from `test_notify_prefs.py`, `test_main_routes.py`,
`test_ui_health_endpoint.py`, `test_collector_error_taxonomy.py`,
`test_device_id_masking.py` and `test_reminder_bell.py`. They also check
schema rejection, audit rollback, restart, HTTP methods and redirects.

## Fixture boundaries and gaps

- The shared store rebuilds the persisted bell on each read. For worker,
  Docker, proxied and stall entries, a second read of the newest 100 rows
  recovers focus targets in distinct restoration order. If the sequences
  of kinds differ, the router omits those hashes. Restored disabled accounts
  use the platform name and an empty support URL without catalog enrichment.
- `Fixture.alerts` appends synthetic Python-shaped in-memory rows after
  restored entries. Supply distinct rows with public display text and
  synthetic metadata only. `Fixture.reminders` appends already evaluated
  deadline, claim and tax_export rows in fixture order. Neither list sets
  the collection status. The router projects allowed fields and does no
  scheduling, obligation evaluation, catalog lookup or live collection.
- Settings are read from SQLite on demand. The store commits settings and
  audit together, while Python commits them separately. The router reads
  JSON regardless of Content-Type. Nonempty malformed JSON
  gets a generic 400 detail instead of Python decoder diagnostics. Storage
  failures return a generic 500 without database details.
- English only. No authentication, application middleware, environment
  reads, secrets, delivery addresses, network calls, listener or push
  transport. Synthetic device examples must use invented values.
