# B17b Part 3 Implementation Plan

Base: `origin/main` (`f59e40f453c7e798511483e431527c08b1432560`)
Worktree: `/Volumes/Data/scratch/cp-b8-fix/b17b-p3`
Target dir: `/Volumes/Data/scratch/cp-b8-fix/target-b17b-p3`

Every row marked Done must have a test that fails without the implementation, pinned to fixtures from the Python 3.x source.

## Train Split

Each train stays under 100 unique files against its base (target 70–92 unique files per train), builds cleanly, and passes all local gates and side CI (`rust/ci-b17b-p3-t<N>`) before the next train starts.

- **Train 1 (`b17b/p3-train1`, base `origin/main`)**: Real `ServerStore` operational layer, five-key wiring, config/API parity (`CASHPILOT_LOG`, `updates-api` env info `source`/`read_only`, payout-account key scoping, §7 #51), all 21 live HTTP collectors (`cashpilot-collectors-live`), durable SQLite scheduler stamps + all 18 startup steps + all 19 interval jobs (`cashpilot-server-jobs`, including `data_retention` wired to `account_history::retain` with `busy_timeout` and health warning surfacing), and real `cashpilot-server serve` keeping `ServerStore` and its process-lifetime lock.
- **Train 2 (`b17b/p3-train2`, base `b17b/p3-train1`)**: Real Docker Engine HTTP client (`unix://`, `tcp://`/`http://` requiring an explicit non-zero port and no path/query/fragment, refusing bare `host:port`, `https://`/TLS, `ssh://`, and `npipe://`, 60 s default timeout with `self.timeout + t` stop timeout and explicit 900 s migrator option, 32 MiB response body cap, strict JSON/shape/Id decoding, percent-encoded path segments), real `cashpilot-worker serve` runtime (matching `check` on `DOCKER_HOST` and tcp/http TLS env vars, keeping `WorkerStore` and its process-lifetime lock, installing `SIGTERM` handler before `WorkerRuntime::start`, pinging Docker, warn-only `policy.digest` check when proxied via `/run/cashpilot-docker/` with `CP_PROXY_DIGEST_PATH` override, initial server-side filtered `cashpilot.managed=true` container inventory, `SIGTERM`/Ctrl-C shutdown), `earners_outside_restarting` split, and §7 #52 linear-time lenient JSON parser + CPython-verified 16-char probe fingerprint and error fixtures (parser + fixture suite landed in `cashpilot-worker-api::lenient_json`; not yet wired into HTTP request body decoding). `migrate-owners` remains fail-closed exactly as on `main` (carried to Train 2b).
- **Train 2b (`b17b/p3-train2b`, CARRIED)**: Faithful port of `app/owner_migrate.py` (`copy`/`back_up`/`restore` with copy-helper container and digest checks, `copy_compose_volumes` with project-label lookup, plan/volume/network resume records, `_unusual_volumes` left alone with warning, `_with_joiners`/`_namespace_of` for `container:` network modes, relabelling legacy containers, image pinning by id, network migration with `all=True` members/IPAM/options/aliases/pinned IPs, and create-then-connect path for engines older than API 1.44), tested against a stateful fake daemon with crash-recovery assertions.

## Row List and Python Sources

### Train 1: Real `ServerStore`, Five Keys, Parity Fixes, and All 21 Live Collectors

| Row | Description | Python Source | Target Crates / Files |
| --- | --- | --- | --- |
| R1-01 | `CASHPILOT_LOG` in config schema (`info` default, `<level>[,json]`) and generated files | `CONFIG-AND-4.0-PROPOSAL.md` §3.6, `CARRIED.md` B17a q3 | `rust/crates/config/`, `rust/packaging/config/` |
| R1-02 | `updates-api` env info carries `source` and `read_only` (preserving pinned replay compat) | `app/main.py` env-info route, `BATCHES.md` B17b p3 checklist, `CARRIED.md` q2 | `rust/crates/updates-api/` |
| R1-03 | `_background_locale` read at start and takes effect in background i18n/locale state | `app/main.py` `_background_locale` startup & `app/i18n.py` | `rust/crates/store-server/`, `rust/crates/i18n/` |
| R1-04 | `supporter-api` wired to `ServerStore` `supporter_key` with real Ed25519 verification | `app/supporter_key.py`, `app/main.py` `/api/supporter-key` | `rust/crates/supporter-api/`, `rust/crates/store-server/` |
| R1-05 | `_removed_deployment:*` tombstones read and honoured during deployment sync/reconciliation | `app/database.py` `_removed_deployment:*`, `app/main.py` heartbeat & worker sync | `rust/crates/store-server/`, `rust/crates/deployment-api/` |
| R1-06 | `_setup_token` gates first-user registration; Umbrel seed reads via schema `_FILE` resolution without extra trimming | `app/setup_token.py`, `app/main.py` registration & startup seed | `rust/crates/store-server/`, `rust/crates/user-directory-api/` |
| R1-07 | `drift_ignored` mutes take effect in 3.x `{"<slug>|<worker_id>": fingerprint}` shape | `app/main.py:4572` drift mute/unmute & drift check | `rust/crates/store-server/`, `rust/crates/deployment-api/` |
| R1-08 | Payout-account key writes (`repocket_email` via `catalog.payout_account_key(slug)`) use `set_config_with_scope(.., true)` so `updated_at` is preserved; plain `set_config` always refreshes it | `app/database.py` `set_config`, `app/catalog.py` `payout_account_key` | `rust/crates/store-server/`, `rust/crates/service-settings-api/` |
| R1-09 | §7 #51 payout projection legacy path: per-currency daily sum, per-account step, skip step on currency change | `app/payouts.py:288-311`, `app/database.py:6692` (`e13b332ee`) | `rust/crates/payouts/`, `rust/crates/payout-api/` |
| R1-10 | Real `ServerStore` operational methods (readings, deployments, workers, notifications, obligations, claims, proxies, exchange rates, activity, IP checks, update checks, restore records, durable scheduler stamps, `busy_timeout`) | `app/database.py` | `rust/crates/store-server/` |
| R1-11 | Live collector transport, cookie/session/auth handling, and registry (`COLLECTOR_MAP`, `_COLLECTOR_ARGS`, `CREDENTIAL_LIFETIMES`, `account_setting`, `has_credentials`, `login_fingerprint`, `build_collector`, `make_collectors`, `fully_configured_slugs`) | `app/collectors/base.py`, `app/collectors/__init__.py` | `rust/crates/collectors/` |
| R1-12 | Live collector: `anyone-protocol` | `app/collectors/anyone.py` | `rust/crates/collectors/` |
| R1-13 | Live collector: `bitping` | `app/collectors/bitping.py` | `rust/crates/collectors/` |
| R1-14 | Live collector: `bytelixir` | `app/collectors/bytelixir.py` | `rust/crates/collectors/` |
| R1-15 | Live collector: `earnapp` | `app/collectors/earnapp.py` | `rust/crates/collectors/` |
| R1-16 | Live collector: `earnfm` | `app/collectors/earnfm.py` | `rust/crates/collectors/` |
| R1-17 | Live collector: `grass` | `app/collectors/grass.py` | `rust/crates/collectors/` |
| R1-18 | Live collector: `herominers-kas` | `app/collectors/herominers.py` | `rust/crates/collectors/` |
| R1-19 | Live collector: `honeygain` | `app/collectors/honeygain.py` | `rust/crates/collectors/` |
| R1-20 | Live collector: `idlepay` | `app/collectors/idlepay.py` | `rust/crates/collectors/` |
| R1-21 | Live collector: `iproyal` | `app/collectors/iproyal.py` | `rust/crates/collectors/` |
| R1-22 | Live collector: `mysterium` (+ claim adapter) | `app/collectors/mystnodes.py`, `app/collectors/mysterium_claim.py` | `rust/crates/collectors/` |
| R1-23 | Live collector: `ocean` | `app/collectors/ocean.py` | `rust/crates/collectors/` |
| R1-24 | Live collector: `packetstream` | `app/collectors/packetstream.py` | `rust/crates/collectors/` |
| R1-25 | Live collector: `proxyrack` | `app/collectors/proxyrack.py` | `rust/crates/collectors/` |
| R1-26 | Live collector: `repocket` | `app/collectors/repocket.py` | `rust/crates/collectors/` |
| R1-27 | Live collector: `salad` | `app/collectors/salad.py` | `rust/crates/collectors/` |
| R1-28 | Live collector: `storj` | `app/collectors/storj.py` | `rust/crates/collectors/` |
| R1-29 | Live collector: `supportxmr` | `app/collectors/supportxmr.py` | `rust/crates/collectors/` |
| R1-30 | Live collector: `traffmonetizer` | `app/collectors/traffmonetizer.py` | `rust/crates/collectors/` |
| R1-31 | Live collector: `2miners-etc` | `app/collectors/twominers.py` | `rust/crates/collectors/` |
| R1-32 | Live collector: `unmineable` | `app/collectors/unmineable.py` | `rust/crates/collectors/` |

### Train 2: Durable Scheduler, All 19 Interval Jobs, and Real Server Startup

| Row | Description | Python Source | Target Crates / Files |
| --- | --- | --- | --- |
| R2-01 | Durable SQLite `Stamps` implementation wired to `ServerStore` | `app/database.py` stamp keys, `app/main.py` | `rust/crates/scheduler-store/`, `rust/crates/store-server/` |
| R2-02 | Startup sequence (`BEFORE_START` 18 steps) wired to `ServerStore` & runtime state | `app/main.py` lifespan startup | `rust/crates/scheduler-runtime/`, `rust/apps/server/` |
| R2-03 | Job 1: `collect` (live collectors, readings persistence, payout detection, device links, alerts) | `app/main.py:3906` `_collect_all` | `rust/crates/scheduler-runtime/`, `rust/crates/collection-runtime/` |
| R2-04 | Job 2: `retry_device_links` | `app/main.py:3915` | `rust/crates/scheduler-runtime/` |
| R2-05 | Job 3: `health_check` (worker & container health, auto-restart, LAN fence) | `app/main.py:3924` | `rust/crates/scheduler-runtime/` |
| R2-06 | Job 4: `stale_workers` | `app/main.py:3939` | `rust/crates/scheduler-runtime/` |
| R2-07 | Job 5: `windowed_signals` | `app/main.py:3948` | `rust/crates/scheduler-runtime/` |
| R2-08 | Job 6: `data_retention` wired to `account_history::retain` with `busy_timeout` and `WouldChangeReport`/`Incomplete` surfaced to health warning | `app/main.py:3957`, `CARRIED.md` retention entry | `rust/crates/scheduler-runtime/`, `rust/crates/account-history/` |
| R2-09 | Job 7: `rate_backfill` | `app/main.py:3966` | `rust/crates/scheduler-runtime/` |
| R2-10 | Job 8: `activity_hourly` (+ startup `ActivityPurge`) | `app/main.py:3978`, `app/net_activity.py` | `rust/crates/scheduler-runtime/` |
| R2-11 | Job 9: `ip_checks_hourly` | `app/main.py:3990`, `app/egress.py` | `rust/crates/scheduler-runtime/` |
| R2-12 | Job 10: `db_vacuum` | `app/main.py:4000` | `rust/crates/scheduler-runtime/` |
| R2-13 | Jobs 11–13: `update_check`, `update_check_android`, `update_check_security` | `app/main.py:4014-4045`, `app/update_check.py` | `rust/crates/scheduler-runtime/` |
| R2-14 | Job 14: `proxy_cap_resets` | `app/main.py:4051`, `app/proxies.py` | `rust/crates/scheduler-runtime/` |
| R2-15 | Job 15: `obligations` | `app/main.py:4062`, `app/obligations.py` | `rust/crates/scheduler-runtime/` |
| R2-16 | Job 16: `exchange_rates` | `app/main.py:4071`, `app/exchange_rates.py` | `rust/crates/scheduler-runtime/` |
| R2-17 | Job 17: `image_updates` | `app/main.py:4082` | `rust/crates/scheduler-runtime/` |
| R2-18 | Job 18: `claims_tick` | `app/main.py:4096`, `app/claims.py` | `rust/crates/scheduler-runtime/` |
| R2-19 | Job 19: `restore_sweep` | `app/main.py:4109` | `rust/crates/scheduler-runtime/` |
| R2-20 | Real `cashpilot-server` startup path keeps `ServerStore` and its process-lifetime lock (no dropped `_store`), runs startup + durable scheduler, keeps `--disposable` | `app/main.py` lifespan | `rust/apps/server/` |

### Train 3: `migrate-owners`, Real Worker Docker & Socket-Policy Wiring, `earners_outside_restarting`, §7 #52

| Row | Description | Python Source | Target Crates / Files |
| --- | --- | --- | --- |
| R3-01 | `migrate-owners` ported from `app/owner_migrate.py`, non-zero stub removed (matrix row 21) — **DONE in Train 2b (`train/b17b-p3t2b`)**: `rust/crates/worker-runtime/src/owner_migrate/`, tested on an in-memory Docker with the 3.x cases and on the 3.x digest | `app/owner_migrate.py` | `rust/crates/worker-runtime/`, `rust/apps/worker/` |
| R3-02 | `cashpilot-worker check` names `migrate-owners` when a pre-3.0 volume needs relabelling (matrix row 21) and matrix row 9 exit-0 leg via `compat-python.sh` — row 9 exit-0 leg **DONE in Train 2b** (`smoke.sh` runs the 3.7 `cashpilot-migrate` shape twice); `check` naming `migrate-owners` **OPEN**, next train | `app/owner_migrate.py`, `rust/packaging/docker/compat-python.sh` | `rust/crates/config/`, `rust/apps/worker/`, `rust/packaging/docker/smoke.sh` |
| R3-03 | Real Docker Engine HTTP client (Unix socket, `tcp://`/`http://` `DOCKER_HOST` requiring an explicit port matching docker-py 7.2.0, `https://`/TLS, `ssh://` & `npipe://` refused as not supported in 4.0 yet, `60 + t` default stop timeout with explicit 900 s migrator option, response body cap) & socket-policy fingerprint wiring | `app/orchestrator.py`, `app/socket_policy.py` | `rust/crates/worker-runtime/`, `rust/crates/socket-policy/` |
| R3-04 | Real `cashpilot-worker serve` runtime keeping `WorkerStore` and its process-lifetime lock (no dropped `_store`), agreeing with `check` on `DOCKER_HOST` (`unix://` and plain `tcp://`/`http://` with explicit port accepted; `https://`/TLS, `DOCKER_TLS_VERIFY`, `DOCKER_CERT_PATH`, `ssh://`, and `npipe://` refused), installing `SIGTERM` before `WorkerRuntime::start`, pinging Docker, warn-only `policy.digest` check only when proxied (`/run/cashpilot-docker/`), initial managed-container inventory, and `SIGTERM`/Ctrl-C shutdown (heartbeat loop & LAN fence carried) | `app/worker_api.py`, `app/orchestrator.py:345-359` | `rust/apps/worker/`, `rust/crates/worker-runtime/`, `rust/crates/store-worker/`, `rust/crates/config/` |
| R3-05 | `earners_outside_restarting` split (`status` checked before boolean flags; `paused` counts as stopped; operator list has restarting names first, then stopped names) | `app/lan_fence.py:633,1732-1751,1859`, `CARRIED.md` | `rust/crates/worker-api/`, `rust/crates/worker-health-api/`, `rust/apps/settings-replay/` |
| R3-06 | §7 #52 worker JSON parsing parity (O(N) string parsing, `NaN`, `Infinity`, >f64, lone `\uD800` surrogates, nesting > 128, exact >u64 integers, strict 4-hex `\uXXXX` and 4300-digit integer limit matching CPython, `json.dumps` `ensure_ascii=True` + 16-char sha256 probe fingerprint verified against real `python3` fixtures; not yet wired into HTTP request body decoding) | `app/health_probe.py:185`, `app/worker_api.py`, `CONFIG-AND-4.0-PROPOSAL.md` §7 #52 | `rust/crates/worker-api/` |
| R3-07 | TLS (`https://`, `DOCKER_TLS_VERIFY`, `DOCKER_CERT_PATH`), `ssh://`, and `npipe://` `DOCKER_HOST` endpoints — **CARRIED** (not supported in 4.0 yet; both `check` and `serve` refuse them clearly) | `docs/gpu.md:79-81`, `app/orchestrator.py` | `rust/crates/worker-runtime/`, `rust/crates/config/`, `UPGRADING.md` |

## Train 1 Rework (`b17b/p3-train1r`): Faithfully Ported vs CUT / CARRIED

Rule: any job or startup step that does not faithfully match Python 3.x is removed from the scheduler registry (`IMPLEMENTED_JOBS` / `IMPLEMENTED_STARTUP_STEPS`) so it is neither registered nor stamped, never returns a fake `Success` / `Ok(())`, and is listed below as **CARRIED** with its 3.x reference function.

### Scheduler Jobs

| Job | Status | 3.x Reference Function |
| --- | --- | --- |
| `collect` | FIXED (partial; remaining divergences CARRIED below) | `app/main.py:_collect_all`, `app/database.py:collector_account`, `payout_account`, `upsert_earnings`, `record_node_figures`, `get_latest_balance`, `clear_alerts` |
| `data_retention` | FIXED | `app/database.py:purge_old_data`, `_purge_expired_earnings`, `_purge_other_expired`, `_EXPIRED_PROVIDER_ROWS`, `app/main.py:_run_data_retention` |
| `rate_backfill` | FIXED | `app/main.py:_run_rate_backfill`, `app/database.py:currencies_missing_rates`, `fill_missing_rates`, `app/exchange_rates.py:fetch_daily_usd_prices` |
| `activity_purge` | FIXED (startup one-shot) | `app/database.py:purge_activity_raw`, `_activity_connect` (`PRAGMA secure_delete=ON`), `_checkpoint` |
| `privacy_purge` | FIXED (hourly purge-only) | `app/database.py:purge_activity_raw` (24 h `activity_dest_raw` + removed-worker cleanup) + `app/ip_quality.py:purge` & `app/routers/ip_checks.py:known_egresses` (30-day `ipq-cache.sqlite` purge), both with `PRAGMA secure_delete=ON` |
| `db_vacuum` | FIXED | `app/database.py:vacuum_database` (restores `cache_size` on shared connection) |
| `claims_tick` | CUT / CARRIED | `app/routers/claims.py:_attempt`, `app/claims.py` — carried until full consent rules are ported: (1) `login_fp` NULL treated as a lapse through `_consent_lapsed` with `turned_off` and an audit event; (2) fresh yes required after a login change; (3) catalog verdict gate; (4) `store_status` and `hold_until` after a failure; (5) jitter, `scrub()`, and delivery of `notify_pending`. (`MysteriumClaimAdapter` and its tests remain in `cashpilot-collectors-live`.) |
| `activity_hourly` | CUT / CARRIED | `app/main.py:_run_activity_hourly`, `_activity_spikes`, `app/ipgeo.py:download` (24 h raw purge runs hourly in `privacy_purge` and at startup in `activity_purge`; spike check and ipgeo refresh remain carried) |
| `retry_device_links` | CUT / CARRIED | `app/main.py:_retry_device_links` |
| `health_check` | CUT / CARRIED | `app/main.py:_check_health` (must write `health_events`) |
| `stale_workers` | CUT / CARRIED | `app/main.py:_check_stale_workers` (180 s threshold, 45 min for Android) |
| `windowed_signals` | CUT / CARRIED | `app/main.py:_evaluate_windowed_signals` |
| `ip_checks_hourly` | CUT / CARRIED | `app/main.py:_run_ip_checks_hourly`, `app/egress.py`, `app/ip_quality.py` (30-day cache purge runs hourly in `privacy_purge`; list refresh and ipgeo download remain carried) |
| `update_check` | CUT / CARRIED | `app/main.py:_check_updates`, `app/update_check.py` |
| `update_check_android` | CUT / CARRIED | `app/main.py:_check_android_updates`, `app/update_check.py` |
| `update_check_security` | CUT / CARRIED | `app/main.py:_check_security_advisories`, `app/update_check.py` |
| `proxy_cap_resets` | CUT / CARRIED | `app/main.py:_reset_proxy_caps`, `app/proxies.py:reset_due` |
| `obligations` | CUT / CARRIED | `app/main.py:_check_obligations`, `app/obligations.py` |
| `exchange_rates` | CUT / CARRIED | `app/main.py:_refresh_exchange_rates`, `app/exchange_rates.py:refresh` (~20 coins + Frankfurter fiat) |
| `image_updates` | IMPLEMENTED | `app/main.py:_image_update_tick`, `_run_image_updates`. The server binds the HTTP image runner to `Job::ImageUpdates` for the same per-server lock and owner clock. |
| `restore_sweep` | CUT / CARRIED | `app/main.py:_restore_sweep` |

#### Remaining `collect` Divergences (CARRIED)

The following 3.x `app/main.py:_collect_all` behaviours are not yet ported and are explicitly CARRIED:
- `_read_node_figures` / `_attach_node_readings` (`app/main.py:14126`, `app/main.py:14219`): querying each online worker's `/api/node-earnings` on every run to populate `Context.node_readings` (currently passes `None` so Mysterium returns `Unread`, matching 3.x when no worker answers);
- `_detect_payout` (automatic payout detection and payout-prompt alerts);
- unlinked-device and warning notices (including `device_ids` / `_gave_up_device_ids` / `_retrying_device_ids` wiring and owner bell notice entries);
- suppressing `"collector"` alerts for disabled accounts (`credential_test.ACCOUNT_DISABLED` / `_account_disabled`);
- `observed_on` per-reading date override (currently uses UTC today);
- live `fx_rate_usd` population for non-USD readings while the `exchange_rates` job is carried (historical gaps are filled by `rate_backfill`);
- bounded concurrent execution (`_collect_bounded` / `asyncio.gather`; currently sequential);
- the in-memory collection-run bell (`_set_collection_bell_alert`, "Collection run failed — see server logs"): a run aborted by a `collector_account()` / `payout_account()` store error returns `Outcome::Failed` with no per-platform alert, as in 3.x, but no bell is set yet.

### Startup Steps (`BEFORE_START`)

- **Implemented (`IMPLEMENTED_STARTUP_STEPS`)**: `VerifyKeyPersistence`, `VerifyKeyMatches`, `RestoreLocale`, `TrackConfiguredServices` (skips `_removed_deployment:*`, `_import_waiting:*`, and slugs absent from the catalog; propagates store errors), `SetupIfNoUsers` (while zero users exist: seeds from `CASHPILOT_UMBREL_SETUP_TOKEN` if set, reuses persisted `_setup_token`, or generates `secrets.token_urlsafe(24)` equivalent, persists `_setup_token`, and announces it with `LOG_MARKER` — matching `app/main.py:3876-3882`, which logs the active token on boot whenever zero users exist).
- **CUT / CARRIED**: `CheckCaptcha` (`app/captcha.py`), `InitDatabase` (`app/database.py:init_db`), `ConnectShared` (`app/database.py:connect_shared`), `ReadIpConfig` (`app/egress.py`), `LoadNotificationPreferences` (`app/notify.py`), `WarmSessionEpochs` (`app/auth.py`), `WarmCollectorAlerts` (`app/main.py:_warm_collector_alerts`), `RefreshActivityBell` (`app/main.py:_refresh_activity_bell`), `CheckNotificationChannels` (`app/main.py:3883`), `LoadCatalog` (`app/catalog.py:load_services`), `RegisterReload` (`app/catalog.py:register_sighup`), `BackfillIdentities` (`app/main.py:_backfill_identities`), `RestoreSweep` (`app/main.py:_restore_sweep`).

### Note on B17e `serve` Merge

B17e owns the HTTP listener in `cashpilot-server serve`, while this train owns the `ServerStore` + process-lifetime lock + durable scheduler driver (handling both `SIGTERM` and `Ctrl-C`). When B17e is restacked onto this train, merge them into a single `serve` entry point: **one `ServerStore` instance, one process-lifetime `MigrateLock`, serving both the HTTP router and the scheduler driver under the same shutdown signal**.
