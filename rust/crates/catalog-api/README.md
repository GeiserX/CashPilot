# cashpilot-catalog-api

In-process Tower replay of five server GET operations at CashPilot 7812c7bb.
Public catalog views omit monthly estimates while preserving the raw records.
The host injects trusted `Extension(Caller { uid, role })` and optional
`Extension(Fixture(json))` into each request. This crate has no authentication,
persistent state, worker access or provider I/O. Use synthetic data only.

| GET path | View |
| --- | --- |
| `/api/services` | All localized documents in catalog order |
| `/api/services/available` | Active and beta services with wizard and route fields |
| `/api/services/{slug}` | Any known status or masked custom definition, with scaling and image choices |
| `/api/services/deployed` | Aggregates, then external and confirmed missing deployments |
| `/api/collectors/meta` | Sorted owner-only form metadata, including English hints |

A missing caller gets 401. Fleet gets 403 throughout. Reader can only read
deployed rows and never gets their route field. Other callers can read the
catalog. Only owners see custom commands and non-secret values.

`routes()` caches the checkout's services, overlays and web messages on first
use. It expects the Rust tree inside the server checkout, or a server checkout
beside the Rust tree's parent. `routes_with_catalog(services_dir)` loads a
separate snapshot and returns an I/O result. It uses adjacent `app/i18n` if
present, otherwise the shipped web messages. The pure `enrich`,
`deployed_services` and `collector_metadata` projections also work without HTTP.

## Fixture

All fields are optional. Empty input has no observed deployments or balances.

- `locale` is the saved picker code, ahead of the `cp-lang` cookie and
  Accept-Language. Catalog URLs and other non-display fields are untouched.
- `containers[]` holds normalized `_get_all_worker_containers` observations
  with `slug`, `status`, `name`, `image`, `category`, `instance`, `deployed_by`,
  `cpu_percent`, `memory_mb`, `_node`, `_worker_id`, `_has_docker`, `_can_command`,
  `_desktop_report_only`, `_is_android`, `_net_tx_24h`, `_net_rx_24h`, `_layers`,
  `fatal`, `held`, per-copy `hints` and an optional public `route` observation.
- `deployments[]` has `slug`, `status` and `deployed_at`. For missing rows,
  supply `now`, Docker host `inventories[]` with `worker_id`, `online`, `complete`,
  `seen_at`, optional `routed_moves[]` slugs, and optional `placements[]` with
  `slug`, `worker_id`, `deployed_at`. Times are UTC Unix seconds.
- `worker_specs[]` has `slug`, numeric `worker_id`, and `spec.route` with
  `proxy_id` and optional `acknowledged[]`. `custom_images` maps slug to a
  worker ID string to an image. `custom_services` maps custom slugs to
  synthetic definitions with name, image, command, data_path, mem_limit and
  env entries. Use only `is_set` to model a secret field.
- `earnings[]` has platform, balance and currency. `health[]` has slug, score,
  uptime_pct, restarts and crashes. `alerts[]` has platform, kind and error.
  `account_disabled[]` lists affected slugs. `configured_keys[]` lists filled
  setting names only. The owner form hides broken, dead and dropped providers
  on a fresh setup. A filled collector setting, a managed deployment or a
  worker-reported container keeps all repair fields visible. A cleared
  external placeholder alone does not. Use `collector_metadata_for` to pass
  these observations or `collector_metadata` for a fresh setup.

## Evidence and limits

See `compat/http/routes.jsonl`, `app/main.py`, `app/deps.py`,
`app/collectors/__init__.py`, `app/proxies.py`, `app/placement.py` and
`app/custom_services.py`. Tower cases in `tests/routes.rs` follow
`test_main_routes.py`, `test_i18n_catalog_api.py`,
`test_missing_deployments_dashboard.py` and `test_custom_services.py`.

The host normalizes heartbeat data and supplies current health and collector
evidence. Historical refusal reconciliation, alert timers, shape drift and move
advice are outside this snapshot. The collector field registry follows the
pinned server, which supports fewer providers than the shared parser.
