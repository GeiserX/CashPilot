# Merged `cashpilot-server serve` Integration Plan (B17b + B17e)

This plan describes how B17b (scheduler, collector runtime, startup lifecycle) and B17e (authenticated 8080 UI listener, 8443 Fleet TLS listener, real `ServerStore` routes) converge into a single `cashpilot-server serve` entry point without duplicating state, SQLite connections, or shutdown hooks.

## 1. One `ServerStore`, Opened with B17b's `OpenOptions`
- `serve` opens a single `Arc<ServerStore>` using `OpenOptions` populated from `ServerSettings`:
  - `allow_ephemeral_key: settings.allow_ephemeral_key`
  - `accept_unreadable_credentials: settings.accept_unreadable_credentials`
  - any B17b startup/backup/migration flags (such as pre-4.0 backup creation and WAL/busy-timeout tuning).
- That single `Arc<ServerStore>` is handed to:
  - the startup sequence,
  - the scheduler and collector jobs,
  - `AuthState` and every HTTP/TLS router handler.
- No subsystem calls `ServerStore::open` a second time.

## 2. Startup Steps Run Before the Listeners Bind
- Before binding the 8080 UI TCP listener or starting the 8443 `FleetListener`, `serve` runs the ordered startup steps against the opened `ServerStore`:
  1. Key policy & pre-4.0 backup verification.
  2. One-time first-run setup token arming (`auth.arm_setup_token_if_needed()`).
  3. Collector credential backfill / external deployment reconciliation.
  4. Initial exchange-rate and catalog hydration.
  5. Scheduler task registration (marked running only once the scheduler loop has actually started).
- If a fatal startup step fails, `serve` exits non-zero before opening any listening socket.

## 3. Real Scheduler State in `/api/health` and the Bell (`/api/collector-alerts`)
- Replace the static `scheduler_running: false` flag in `ServerRouterConfig` and the 501 stub on `/api/collector-alerts` / `/api/notifications` with a shared `Arc<SchedulerState>` (or watch channel) updated by the live B17b scheduler:
  - `scheduler_running`: `true` only while the scheduler loop is alive and ticking.
  - `collected`: `false` until the first collection cycle completes (never "healthy" at startup).
  - `last_collection_finished`: `Instant` updated at the end of each cycle, so `last_run_age_seconds` and `collection_stale` are computed on every request rather than frozen at startup.
  - `PUT /api/notifications`: stamps `updated_at` with live `Utc::now()` per request rather than a startup clock.

## 4. One SIGTERM / SIGINT Future for Both Listeners and Scheduler
- A single `CancellationToken` (or broadcast shutdown channel) is driven by one `shutdown_signal()` future handling both `SIGINT` (`ctrl_c`) and Unix `SIGTERM`.
- When triggered:
  1. The 8080 `axum::serve` graceful shutdown begins draining in-flight UI requests.
  2. The 8443 `FleetListener` stops accepting new TLS handshakes and drains active heartbeats.
  3. The B17b scheduler receives cancellation, finishes or aborts in-flight collection jobs cleanly, and flushes final state before the process exits.

## 5. `stale_workers` as a Scheduler Job
- Marking workers offline after missing heartbeats (`stale_workers`) runs as a periodic job on the B17b scheduler against the shared `Arc<ServerStore>`.
- It updates `workers.status = 'offline'` in a bounded transaction and emits offline alerts into the shared bell state, keeping `/api/fleet/summary` (`unreachable_workers`, `locked_out_workers`) accurate without ad-hoc background tasks.

## 6. Extra `rusqlite` Connections Share the Store or Its Lock
- Crates that currently take their own `rusqlite::Connection` (`preferences_api`, `payout_api`, `reading_health`, and once wired `notification_api`) must not open unmanaged raw connections that race with `ServerStore` writes.
- In the merged `serve`, either:
  - refactor those routers to accept `Arc<ServerStore>` (using `with_connection` / `with_connection_mut`), or
  - route their read-only/write access through the store's shared lock / WAL-configured connection helper with consistent `foreign_keys = ON` and `busy_timeout = 5000ms` so SQLITE_BUSY never occurs under concurrent heartbeats, imports, and scheduled collections.

## 7. Carried Routes & Subsystems (B17e part3 -> train2 / B17b)

| Item | Status | Notes |
| --- | --- | --- |
| `GET /api/services/available` | CARRIED (`501 not_implemented_in_rust_yet`) | Requires full 3.x `_eligibility` (`in_use`), `worker_specs`, `proxies` (`route_refusal`/`route_needs`/`route_udp`/`routes`/`route_acks_missing`), `COLLECTOR_MAP`, and `ratings.for_service` enrichment behind auth guards. |
| `GET /api/services/{slug}` | CARRIED (`501 not_implemented_in_rust_yet`) | Requires full 3.x `_eligibility` (`in_use`), `custom_services` decryption & non-owner redaction, `custom_images`, `worker_specs`, `proxies`, `scaling_limit`, and `COLLECTOR_MAP` enrichment behind auth guards. |
| `GET /api/services/deployed` | CARRIED (`501 not_implemented_in_rust_yet`) | Each row reads in-process 3.x state the Rust server does not keep yet: `collector_disconnected`, `collector_needs_setup` (where only an empty value is unset) and `collector_notice` need the collector loop's `_collector_alerts`, `hints` needs the health sweep's `_windowed_hints`, and `account_disabled` needs `_account_disabled_evidence` with `_account_disabled_clear_failed`. The port also needs `held` through `i18n.reword`, the `_layers` from `layers_ui.fence`/`layers_ui.kind`, `in_use`/`support_url` from `_eligibility`, `placement.missing_deployments` for the missing rows, the `get_health_scores` formula (reuse `reading-health`), and routed copies from `system_info.proxied`. `POST /api/services/{slug}/drift/ignore` ships. |
| Payout FX `rates` hydration (`app/exchange_rates.py`) | CARRIED (B17b scheduler) | CoinGecko + Frankfurter 15-minute FX rate hydration lives in B17b's scheduler. Until wired, `payout_ctx.rates` is empty (`Rates::default()`), which refuses to price non-USD payouts (`fx_rate_usd: null`, never a fake price). |
| UI pages, static assets, i18n JS & API docs (`/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`, `/activity`, `/fleet`, `/static/*`, `/i18n/{locale}.js`, `/api/docs`, `/api/openapi.json`) | DONE (car S5) | Wired in `rust/apps/server/src/ui_routes.rs` reusing `cashpilot-pages-api`, `cashpilot-assets-api`, `cashpilot-api-docs-api`, and compile-time `cashpilot-bundled-assets` (including the 3.x-generated `rust/compat/http/openapi.json`). The live server renders the bundled interactive 3.x templates. The HTTP oracle covers all nine page paths in English and Spanish across seven authentication states. |
| Static validators | DELIBERATE DEVIATION (S5) | Starlette hashes each checkout’s mtime and size. Bundled assets instead use a quoted build-time SHA-256 of the uncompressed bytes and a fixed Last-Modified of 1 January 2020 UTC. This keeps validators identical across checkouts, architectures and Docker images. A 3.x ETag gets a 200 once after upgrade. Current tags and date-only requests still support 304. ETags take precedence when both are sent. A date alone cannot distinguish bundle revisions, so versioned URLs and ETags identify content changes. |
| Worker-proxy & external-collector API routes (custom services, proxies, identities, restore, obligations, claims, IP checks, credential storage, worker isolation/commands, activity read/ASN, usage, fleet economics/egress/isolation-guide, preflight, producer-state, per-node-earnings, test-credentials, update-status/info/update, status, payout-registry/balances/receipts) | CARRIED (S4 follow-up API car) | Depend on live worker HTTP proxy transport, external collector/ASN/IP-check clients, or step-up password transport not yet wired into `cashpilot-server`. |
| Daily ECB rates for `GET /api/earnings/income.csv` (`exchange_rates.fetch_daily_fiat_rates`) | CARRIED (S4 review finding 4) | USD and genuinely empty histories can export and write an audit. Nonempty non-USD histories return 502 before audit because daily rates are unavailable, even when 3.x would convert the rows or reject an unknown currency with 400. Required before 4.0. |
| `GET /api/fleet/enrollment-tokens/{id}?probe=true` worker status probe | CARRIED (S4 review finding 9) | After a successful lookup, a confirmed worker probe returns 501 without writes. Add a box keeps retrying until worker status transport supplies reachable, url and error. Required before 4.0. |
| Missing-deployment alert recomputation after `DELETE /api/deployments/{slug}` | CARRIED (S4 review finding 2) | Forget commits first. It removes the persistent missing alert when the last record is gone. Scoped removal can leave a stale alert on a remaining healthy placement until the missing sweep and bell synchronization are wired for 4.0. |
| Deploy locks in the forget checks | CARRIED (S4 review finding 1) | Forget can commit after its SQLite reread without checking any in-flight deploy or restore. The per-worker service lock must cover scoped, fleet and legacy forget when deploy and restore are enabled for 4.0. |
| Image-update bell entries and push of held/failed rows | CARRIED (S4 review finding 11) | Settings save and return 200. Durable acknowledgement and push maps reconcile on successful reads and remain intact on failure. The visible bell and held/failed notifications are deferred to the 4.0 runtime. Mark a push only after delivery. |
| Activity `LAST_STATUS` and the image-update run lock | CARRIED (S4 review findings 12, 14) | Activity disable/delete succeeds without clearing an in-memory status round. Image update GET reports running=false because nothing takes the run lock. Wire both with the 4.0 summary, scheduled runs and run-now. |
| `GET /api/earnings/net?days=` above i64 | CARRIED | Read-only requests outside the supported magnitude return 422 before calling the provider. Parsing the magnitude also excludes the signed i64 minimum. 3.x accepts up to 4300 digits. Accepted 4.0 input limit. |
| Whole-service forget with an unrelated unreadable worker inventory | DELIBERATE DEVIATION (car B follow-up) | 3.x skips a corrupt offline row outside the target deployment. Whole-service forget checks every worker for running containers and routed moves, so Rust returns 409 and preserves all records if any inventory is unreadable. A per-box forget can still remove a verified placement. After the last placement, Rust retains the shared row and skips the removal tombstone if another worker has an unreadable, blind or partial inventory. 3.x skips malformed container JSON at that step. A record without placements (legacy, external, or no record at all) can belong to any box, so even a request naming one box needs fleet-wide proof of absence. 3.x checks only the named box unless the record is managed and legacy. |
| Forget when a target box `system_info` holds `NaN` | CARRIED (car B review P1) | 3.x writes `NaN` through `json.dumps`, and its forget accepts it. Rust `placement::decode_info` reads strictly, so forget on that box, or of the whole service, returns 409 and keeps the records. Read `NaN` the way 3.x does before 4.0. Required before 4.0. |
| Unauthenticated cross-site `POST /login` | DELIBERATE DEVIATION (car B follow-up) | With `Origin: http://evil.example` and no session cookie, Rust returns 403 JSON `{"detail":"cross site request refused"}` (localized here as `{"detail":"Solicitud entre sitios rechazada"}`), while 3.x performs the credential check and returns 401 HTML `auth.error.login` (`Nombre de usuario o contraseña no válidos` for Spanish). Rust keeps this login-CSRF hardening before credential checks. The authenticated cross-site path remains 403 JSON with the localized detail plus `hint: "Behind a reverse proxy, pass the original Host header or send X-Forwarded-Host."`. |
| Session issuance during account changes | DELIBERATE DEVIATION (car B) | 3.x signs a role read before password verification or taken from the incoming cookie. Rust rechecks the account and verified hash under the store lock at issuance. A reset or deletion invalidates the login attempt. A role change uses the current role. |
| Owner session during admin password reset | DELIBERATE DEVIATION (car B) | 3.x checks the actor before hashing and only guards the target at write time. Rust checks the signed session, current owner row and revocation cutoffs again in the reset transaction. Loss of authority during hashing returns the usual 401 with a Bearer challenge and leaves the target unchanged. |
| Last interactive owner | DELIBERATE DEVIATION (car B) | 3.x counts owners separately from a demotion and permits admin-key deletion of a sole owner. Rust serializes both writes with the owner check and the durable session cutoff. Either attempt to remove the last owner returns the localized 400 from the 3.x demotion guard. |
| Asset redirects and partial downloads | DELIBERATE DEVIATION (car B) | 3.x sends absolute slash redirects. Rust sends the same path and query relative to the origin to retain HTTPS through a terminating proxy. A bundled file's fixed date cannot identify a revision for If-Range. Only its current strong ETag authorizes a conditional range. |
| JSON nesting | DELIBERATE DEVIATION (car B) | CPython 3.14 limits JSON decoding by available native stack space. Rust uses a fixed heap stack limit of 57,853 open containers measured on the 3.x ASGI oracle. Exceeding it gives the same 400 parse error. Validation responses that would echo a value beyond the Python encoder's recursion budget fail with 500. The exact boundaries can vary by Python build and request stack. |
| Owner page background locale | CARRIED (car B) | Port the owner-only background language update, persistence with rollback and startup restore alongside the background alert and push consumers. Interactive pages already use the request language. |
