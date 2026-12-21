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
| Worker `POST /api/containers/{slug}/deploy[-checked]`: `orchestrator.deploy_raw` | CARRIED (`501 not_implemented_in_rust_yet` after the spec checks) | Missing: the pull with its deadline, kept data mounts (`keep_targets`, `moved_mounts`), the set-aside replace and roll-back, `expected_container` / `replace_existing` under the deploy lock, the `cashpilot-tunnel-` name refusal, `route_gate.deploying` and its release, the image-update settle check, wallet seeds, secret env, labels (`cashpilot.version`, `cashpilot.category`). The checks before it are ported from `_validate_deploy_spec` except `_validate_gpu`, `device_link_limit_reason`, serial devices (`serial_devices` services are refused as blocked devices), the compose-folder and socket-proxy bind refusals, `CASHPILOT_ALLOWED_VOLUME_ROOTS` (an allowlisted path is refused), `_validate_critical_spec` and `_validate_route_approval`; every one of those ends in the same refusal with nothing changed. |
| Worker proxied copies: `app/proxy_tunnel.py` (`deploy`, `start`, `stop`, `restart`, `remove`, `remove_all`) | CARRIED (`501 not_implemented_in_rust_yet`) | Missing: the shared tunnel `cashpilot-tunnel-p<id>` and its settings, the egress check, held markers, start targets and `confirm_proxy_start_targets`, `unless_tripped`, the recovery rules. The routes check the request first (runtime choice, removal or deploy running, proxy shape, start approval). `DELETE /api/containers/{slug}` refuses whole while a proxied copy of the service exists. Reads (`/api/containers`, proxied logs, deploy state) use 3.x's labels (`cashpilot.proxy`, `cashpilot.role=tunnel`). |
| Worker LAN fence: `lan_fence.enable` / `apply_fence` / `fence_problem` | CARRIED | `POST /api/isolation` answers 409 "The LAN fence could not be applied on this host: …", sets the fence state `failed` and makes no network. A fence-gated start or restart answers 503 `err.orchestrator.not_started` with `reason.fence.unread` (the fence cannot be read), as 3.x answers a fence it cannot confirm. |
| Worker `DELETE /api/containers/{slug}` of a restore that did not finish | CARRIED (`501 not_implemented_in_rust_yet`) | With `delete_volumes` and a restore helper or record present: the helper removal, nonce checks (`_restore_owned`), the record rewrite and the helper put back. `only_if_restore_unfinished` without an unfinished restore (409 `restore_cleared`) and a delete without `delete_volumes` (409 `restore_unfinished`) are ported. |
| Worker removal `identity_digests` (`orchestrator.copy_identity_digests`, `_identity_entry`) | CARRIED | The removal answers omit them, as 3.x does when it cannot read them. |
| Worker log `match` regex | CARRIED | Rust `regex` refuses look-around and backreferences that Python `re` accepts (400 "match is not a valid regular expression"). |
| Worker `POST /api/proxy-test` | CARRIED after request validation (500 `worker.proxied_copy_operation_failed`) | `proxy_tunnel.test` needs a fresh sidecar, secret files, the worker's own egress address, a verified public exit, timing and cleanup. The worker makes no Docker calls and never reports an exit from an existing tunnel. |
| Worker `POST /api/isolation-check` | CARRIED (503 `isolation_check_unavailable`) | `isolation_check.run` needs paired host and earner probes, placement, DNS, IPv6 and firewall observations, and cleanup. No Docker calls or synthetic reachability report. A concurrent check returns 409. 3.x has no GET handler. |
| Worker `POST /api/update/self` | CARRIED after the upgrade lock (409 `self_update_unavailable`) | Without `spawn_self_update`'s Compose project discovery, service scoping, bind and port drift checks and pinned helper, the worker refuses before Docker access. |
| Worker `POST /api/layers/gvisor-check` follow-up | CARRIED for heartbeat publication and persistent LAN mode | The HTTP check measures kernel and DNS with a native worker-image probe. Publishing the last result through `layers.set_last_check` and persisting the isolation marker belong to the heartbeat and fence lifecycle. Unexpected probe or cleanup replies fail the check. Docker errors use a fixed reason to avoid exposing engine output. |
| Worker `POST /api/containers/{slug}/restore` | CARRIED (`503`, refused before the step-up approval is checked or Docker is touched) | Needs `orchestrator.restore_state` (restore volumes, helper container, `put_archive`, manifest compare, restore marks) and the deploy checks it runs first (`_validate_deploy_spec`, `_validate_critical_spec`). Backup, verify and the `.restore_unfinished` / helper refusal are ported (`apps/worker/src/state_backup.rs`); the bundle format is `cashpilot-backup`. |
| Worker `POST /api/containers/{slug}/wallet-seed` on a seed file over 32 MiB | DEVIATION (deliberate, kept) | 3.x `wallet_seed._read_file` reads the archive with no size limit and answers `200`. The worker keeps the 32 MiB `MAX_RESPONSE_BYTES` cap and answers `409 {"detail": {"error": "wallet_file_too_large", ...}}`, which says the file is too large and nothing was read. An unbounded read lets a corrupt or hostile file exhaust the worker's memory, and a real seed file is a few hundred bytes (`apps/worker/src/wallet_seed.rs`). |
| Worker `POST /api/containers/{slug}/image-check` on an image with no id | DEVIATION (deliberate, kept) | After a pull, 3.x reports an image whose inspect carries no `Id` (or an empty one) as the newest build: `200 {"floating": true, "latest": {"id": null}}`. The worker refuses it with 503 `The worker's Docker daemon did not answer.`, the answer 3.x gives a pull stream it cannot decode, because an image Docker cannot name is no update to report (`apps/worker/src/container_routes.rs`). |
| Worker request bodies nested deeper than 128 levels | DEVIATION (deliberate, kept) | 3.x parses a body with `json.loads` until its C stack runs out: about 57,000 to 130,000 levels on CPython 3.14 and 3.15, depending on the platform. Past that, `RecursionError` gives `400 {"detail": "There was an error parsing the body"}` on the model routes, and a bare `500 Internal Server Error` on `POST /api/isolation` and `POST /api/containers/{slug}/restore`, which call `json.loads` themselves and catch only `ValueError`. The worker gives those same answers from 129 levels on, `serde_json`'s own recursion limit, because converting, reading and dropping a `serde_json::Value` recurse once per level and would overflow the stack. No request the dashboard sends nests more than a few levels. |
| Worker `POST /api/containers/{slug}/backup/verify` body size | DEVIATION (deliberate, kept) | 3.x reads the verify body into its Pydantic model whole, with no size limit. The worker caps it at `MAX_RESTORE_BODY`, the cap 3.x puts on a restore of the same bundle: the largest export (64 MiB) in base64 plus 1 MiB of slack and 256 KiB for the other fields. Every bundle an export can make fits. A larger body gets 413, never an unbounded read. |
