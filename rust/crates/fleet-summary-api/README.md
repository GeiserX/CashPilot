# Synthetic fleet projections

`routes()` is an in-process Axum router. The harness inserts a trusted
`Caller { uid, role }` and `Fixture(serde_json::Value)` as request extensions.
Missing callers get 401. The fleet role gets 403 on every route. Only the
summary permits the reader role. Query validation runs before these checks.
Desktop can call the five methods on `Snapshot::new(observations)` directly.

| GET | Method | Inputs and result |
| --- | --- | --- |
| `/api/fleet/summary` | `summary` | Online totals and separate unreachable and locked-out counts |
| `/api/fleet/economics` | `economics` | Machine and device costs in USD, coverage counts and comparable net |
| `/api/usage` | `usage` | Optional `days` (7, clamped to 1–30), `worker_id`, `container`. Hourly or six-hour series with gaps and partial flags |
| `/api/fleet/egress-groups` | `egress_groups` | Optional boolean `check_ip_quality` defaults to false. Known groups sorted by size then label, unknowns last |
| `/api/fleet/isolation-guide` | `isolation_guide` | Service classifications and inert guide text in catalog order |

## Observation object

All inputs are synthetic. Omitted lists are empty. The default clock is Unix
epoch. The examples in [route tests](tests/routes.rs) and
[economics tests](tests/economics.rs) show complete request inputs.

- `now` is Unix seconds or a UTC timestamp. Optional local date `today` in
  YYYY-MM-DD controls heating months and otherwise uses the UTC date.
- `workers[]` has integer `id`, `name`, `client_id`, `status`, optional
  `key_issued_at` and `key_confirmed` observations, and decoded or JSON-text
  `containers`, `apps` and `system_info`. Container and app rows carry
  `slug` and `status` or `running`. System info supplies Android markers,
  inventory flags, routed `proxied` copies, billing and egress hints.
- `usage_hourly[]` has `worker_id`, `hour` (Unix seconds), `container`, `slug`,
  `beats`, `cpu_sum`, `cpu_n`, `mem_sum`, `mem_n`, nullable `rx_bytes` and
  `tx_bytes`, `net_seconds`, `no_counters` and `traffic_lost`.
- `config` holds the source's tariff, worker and device settings. `rates_usd`
  maps currency to USD per unit. `earned` maps slug to 30-day USD gross.
  `measured` lists slugs with priced observations and defaults to numeric
  earnings entries. `covered_days` maps slug to period length.
- `services[]` carries catalog fields including `slug`, `name`, `docker`,
  `category`, `requirements`, `collector` and `payment`. `collector_args` maps
  registered slugs to argument names. `deployments[]` has `slug` and `status`.
  Optional `pool_hashrate[slug]` has `hashrate_hs` and `measured_at`.
  `network_stats` has `state`, `detail`, `difficulty`, `reward_btc_per_block`
  and `source`. Sanitized `system_info.miners.devices[]` observations use
  opaque `miner-*` targets, `ok`, `read_at` and `watts`.
- `system_info.egress_ip` uses opaque `exit-*` labels with ASCII letters,
  digits or hyphens. Other values count as undetermined. `config.ip_checks`
  selects local (default), off or online. `egress_signals[label]` accepts
  local boolean list results under `in`, optional `asn` with number, name
  and country, and normalized fixture `answers[]` with id, enabled, ok,
  at and data. `queued` and `source_enabled` model pending work.
  `scores_unavailable` selects the fallback for all groups.

## Evidence and limits

Based on CashPilot c3c833f, the five operations in
[the HTTP inventory](../../compat/http/routes.jsonl), the handlers in
`app/main.py`, their helpers and English messages. Reference cases include
`test_usage.py`, `test_machine_economics.py`, `test_locked_out_worker.py`,
`test_egress.py`, `test_ip_quality.py` and `test_lan_isolation.py`.

The harness supplies preaggregated earnings and usage, catalog data and
normalized signals. There is no database, live clock, address discovery,
lookup, refresh, provider access or application of the guide. Its static
reserved ranges are policy text. The refresh query only validates.
English only. The pinned economics rules distinguish offline gross (null)
from online, unmeasured gross (zero with no break-even tariff). Only the
rental branches set `gross_unread` on an online row. Partial rent stays out
of fleet cost, and a priced rental with unread gross stays out of net.
