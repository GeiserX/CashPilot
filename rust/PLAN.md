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
| UI pages, static assets, i18n JS & API docs (`/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`, `/activity`, `/fleet`, `/static/*`, `/i18n/{locale}.js`, `/api/docs`, `/api/openapi.json`) | CARRIED (S4 follow-up UI car) | Split out to keep car S4 focused on core API routes and under the file-count budget; SSR/static asset wiring follows in the UI car. |
| Worker-proxy & external-collector API routes (custom services, proxies, identities, restore, obligations, claims, IP checks, credential storage, worker isolation/commands, activity read/ASN, usage, fleet economics/egress/isolation-guide, preflight, producer-state, per-node-earnings, test-credentials, update-status/info/update, status, payout-registry/balances/receipts) | CARRIED (S4 follow-up API car) | Depend on live worker HTTP proxy transport, external collector/ASN/IP-check clients, or step-up password transport not yet wired into `cashpilot-server`. |
| Daily ECB rates for `GET /api/earnings/income.csv` (`exchange_rates.fetch_daily_fiat_rates`) | CARRIED (S4 review finding 4) | 3.x prices each row at its own day's Frankfurter rate. The Rust server has no daily-rates provider, so a non-USD export with rows answers 502 `Could not get the daily exchange rates. Try again or export in USD.` with no audit row, as 3.x does when the provider fails. One live quote is never used as a daily rate. USD exports are unaffected. |
| `GET /api/fleet/enrollment-tokens/{id}?probe=true` worker status probe | CARRIED (S4 review finding 9) | 3.x asks a confirmed worker for `/api/status` and returns `reachable`, `url` and `error`. Without the worker HTTP transport the route answers 501 `not_implemented_in_rust_yet` for a token whose worker is confirmed; every other probe answer matches 3.x. |
| Missing-deployment alert recomputation after `DELETE /api/deployments/{slug}` | CARRIED (S4 review finding 2) | The forget drops the `missing` alert once nothing is recorded, as 3.x `_drop_missing_alert` does. The in-process `_recompute_missing` sweep belongs to the collector loop, which the server does not run yet. |
| Deploy locks in the forget checks | CARRIED (S4 review finding 1) | 3.x refuses a forget while a deploy holds the service lock. The Rust server has no deploy route, so no lock can be held; the check returns when deploys move. |
| Image-update bell entries and push of held/failed rows | CARRIED (S4 review finding 11) | `PUT /api/image-updates` takes the settings lock and reconciles `image_updates_cleared` / `image_updates_pushed` as 3.x does. The in-process bell list, `record_alert` and the push for held or failed rows need the notification runtime. |
| Activity `LAST_STATUS` and the image-update run lock | CARRIED (S4 review findings 12, 14) | 3.x clears the in-process last-round status on disable/delete; the Rust server keeps none yet. `running` in `GET /api/image-updates` reflects a run lock that nothing takes until the run route is ported. |
| `GET /api/earnings/net?days=` above i64 | CARRIED | 3.x accepts any integer up to 4300 digits. The Rust parser answers 422 `int_parsing_size` past i64. Only reachable by hand. |
