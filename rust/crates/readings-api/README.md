# Offline readings API

`cashpilot_readings_api::routes()` returns an Axum router for small synthetic
Tower requests. Inject `Caller { uid: i64, role: String }` and `Fixture(Value)`
as request extensions. An absent caller gets 401. The shared guard refuses
`reader` and `fleet` with 403. The two owner routes also refuse viewers and
writers. The host supplies trusted roles.

| Method and path | Result |
| --- | --- |
| GET /api/earnings | One native close per platform sorted by platform. Greatest date wins, then greatest ID across sources. |
| GET /api/exchange-rates | Fiat and crypto quotes, older refresh timestamp and three freshness flags. |
| GET /api/services/{slug}/per-node-earnings | Owner only. Ordered MYST amounts from node measurements. Unknown, unsupported or failed observations yield an empty list. |
| GET /api/services/{slug}/producer-state | Seven-day movement, running state, traffic, log and address evidence. Optional integer `worker_id` scopes logs and address. Unknown slug returns 404. Invalid query returns 422 without echoing input. |
| POST /api/reminders/tax-export/done | Owner only. Stores and returns the local ISO date as `done_on` and records an audit entry. |

## Fixture

All keys belong to one JSON object. Omission models an empty or unavailable
observation. See [Tower examples](tests/routes.rs).

- `now` is Unix seconds, default 0. `monotonic` defaults to `now`.
  `obligations_today` is the host-resolved owner or container local date
  (YYYY-MM-DD), defaulting to the UTC date.
- `earnings` holds daily rows with `platform`, `date` (YYYY-MM-DD), numeric
  `balance`, optional `id` (default array order), `source` (server),
  `currency` (USD), nullable `fx_rate_usd` and cumulative `earned`. Use one
  close per platform, day and source. A missing reading never becomes zero.
- `rates` holds maps `fiat` (units per USD) and `crypto_usd` (USD per token)
  and Unix seconds `fiat_updated` and `crypto_updated`. USD starts at parity.
- `services[slug]` holds `has_collector` (collector registry membership),
  `collector.per_node_earnings`, `docker.health_signals` or top-level
  `health_signals`, and optional `docker.health_probe`.
  `per_node[slug]` needs `available: true` for a successful observation and a
  `nodes` array with raw identity, name, localIp, version, nodeStatus.online,
  country.code, earnings[].etherAmount and lifetimeEarnings fields
  totalEther, settledEther and unsettledEther.
- `containers` is the decoded inventory. Missing or null means lookup failed,
  while an empty array means no running containers. Rows use `slug` or
  `service`, `status`, `_worker_id`, `instance`, `_node`, `advertised_address`
  and optional `net_rx_bytes` and `net_tx_bytes`. Use decimal worker keys
  for `logs[worker][slug]` (synthetic tail string) and `egress[worker]` (IP).
  `resolved[hostname]` is an IP array, empty for definitive absence, omitted
  for no observation. `windowed_hints` holds ordered objects with `slug`,
  `worker_id`, `instance` and a `hints` string array.

Router clones share traffic baselines and reminder writes. For inspection,
pass a cloned `Memory::default()` to `routes_with_memory` and call
`memory.reminder()` on the retained handle. The balance, rate, node and
producer functions also work without HTTP.

## Evidence and limits

CashPilot c3c833f, `app/main.py` lines 11192, 11799, 12336, 13835 and 13842,
`deps.py`, `database.py`, `exchange_rates.py`, `collectors/mystnodes.py`,
`producer_state.py`, `net_activity.py`, `egress.py` and the pinned HTTP
manifest define these contracts. Tower cases draw on `test_beads_batch_29`,
`test_producer_state`, `test_net_activity`, `test_exchange_rates`,
`test_catalog_is_the_source_of_truth` and `test_reminder_bell`.

English responses and canonical paths only. Worker IDs are positive i64
fixture values. Rust regex skips unsupported Python expressions. The host
supplies resolved dates, collector availability, log tails, sweep hints and
network observations. No real auth, external calls, worker operations,
persistent database or production mount.
