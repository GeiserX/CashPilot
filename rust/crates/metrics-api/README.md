# Synthetic metrics API

`cashpilot_metrics_api::routes()` serves only `GET /metrics`. The host injects
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` into request
extensions. Disabled or absent fixtures give 404 with `{"detail":"Not Found"}`.
Enabled requests require a caller of any role. A missing caller or a denied
host decision gives 401 with body `Unauthorized`. Successful requests return
Prometheus text. Desktop can call `enabled(&flag)` and `exposition(&snapshot)`
directly after deciding access.

## Replay

Each object below describes one request. Pass the `fixture` field to `Fixture`.
The successful example returns 200 and includes a collection count of one.

```json
{
  "method": "GET", "path": "/metrics",
  "caller": {"uid": 7, "role": "reader"},
  "fixture": {
    "enabled": true, "uptime_seconds": 45, "created_at": 10,
    "counters": [{"name":"collection_runs_total","labels":{"result":"success"},"value":1}],
    "observations": [{"name":"collection_duration_seconds","value":5}],
    "earnings_summary": [{"platform":"sample","balance":2.5}]
  }
}
```

The host can replay a denied request without supplying headers.

```json
{
  "method": "GET", "path": "/metrics",
  "caller": {"uid": 7, "role": "reader"},
  "fixture": {"enabled": true, "authorized": false}
}
```

## Snapshot fields

Supply synthetic, public labels only. Omitted arrays and maps are empty, numbers
default to zero and times are Unix seconds unless noted.

- `enabled` accepts true or case-insensitive strings `1`, `true`, `yes`.
  Omit `authorized` for open scraping through the trusted host. The caller
  requirement applies even in that mode. No request header enters the adapter.
- `version` defaults to `dev`. `created_at` supplies a shared creation time for
  counters and histograms. Set `uptime_seconds`, `collection_last_success_timestamp`,
  `collection_platforms_scraped`, `collection_collectors_configured`,
  `notify_last_success_timestamp` and `services_available_total` directly.
  `http_requests_in_progress` maps HTTP methods to counts.
- `counters` and `observations` contain increments and individual duration samples
  respectively. Use `name` without the `cashpilot_` prefix, numeric `value`, and
  string `labels` matching [the registry](src/families.rs). Unknown names, missing
  labels and negative increments are ignored. Use public route paths without a
  proxy prefix or query. The renderer collapses dynamic segments and excludes
  the scrape itself.
- `workers` rows use `name`, `client_id`, `status`, ISO or SQLite UTC
  `last_heartbeat` relative to `now`, `system_info` with `docker_available`,
  and `containers` with `slug`, `status`, `cpu_percent`, `memory_mb`. Both nested
  fields accept decoded data or JSON text. Only online workers contribute containers.
- `earnings_summary` rows have `platform`, `balance` and `currency` (default USD).
  `fiat` maps units per USD and `crypto_usd` maps USD per unit for cashpilot-pricing.
  Following CashPilot 49bbadf, each platform keeps its native balances by currency
  and a single USD sum across holdings. A missing quote falls back to the row's
  optional `priced_usd` subtotal, including zero. GRASS points stay in native units.
  Platforms without any USD valuation have no USD sample. The overall total sums
  the platform USD samples.
- `deployments` contributes its array length. `health_scores` rows carry `slug`,
  `score` and optional `uptime_pct`.

## Evidence and limits

CashPilot c3c833f registers the conditional route in `app/main.py` and defines
all 36 families in `app/metrics.py`. See `tests/test_metrics.py` in that checkout,
the [route baseline](../../compat/http/routes.jsonl) and [Tower cases](tests/routes.rs).
The ignored [hosted differential](tests/hosted.rs) requires
`CASHPILOT_SERVER_REFERENCE` at that pin and a Python interpreter with
`prometheus-client==0.26.0` (override `PYTHON` if needed). It compares the
media type and full empty and populated scrapes with isolated Python functions.

Each request supplies a fresh snapshot. The host owns timing, access decisions,
historical counters and refresh cadence. There is no 30-second cache, live
instrumentation, clock, database, external collection or production mount.
The Python comparison excludes real access checks and middleware. Exotic ISO
date formats and extreme float formatting may differ.
