# CashPilot collection API

`routes()` serves only `POST /api/collect`. Inject trusted Axum extensions
`Caller { uid: i64, role: String }` and optionally `Fixture(serde_json::Value)`.
The route ignores the body. Missing callers get 401. Readers, fleet keys and
other non-writers get distinct 403 details. Owners and writers receive
200 `{"status":"collection_started"}` even on an overlap or worker failure.

## Synthetic input

```json
{
  "now": 172800,
  "rates": {"BTC": 25000.0},
  "jobs": [{
    "slug": "repocket",
    "arguments": {},
    "context": {},
    "responses": [
      {"method":"GET","path_suffix":"/reports/current","status":200,"json":{"centsCredited":450}}
    ]
  }]
}
```

Use nondecreasing Unix seconds for both synthetic clocks. Missing time,
rates and jobs default to zero, an empty map and an empty list. Rates are
USD per unit keyed by uppercase currency. Each job uses the local `server`
source and no account tag. Supply only synthetic parser arguments, optional
collector context and ordered responses including any retries. A response
can carry `text` instead of `json` and an optional `final_path`. Malformed
fixture JSON shapes can skip replay without changing the acknowledgement.

## Worker and evidence

Use `routes_with(memory.clone())` with `Memory::new()?` to inspect shared
`readings()`, `health()` and `last_attempt()`. One router represents one
installation. `Memory::begin` claims the scheduler's manual slot and saves
a failed attempt through the notification store. A concurrent request skips
before touching storage. Complete the reservation with typed jobs and rates
or drop it to cancel. Only a successful scheduler outcome saves success.
An empty gather succeeds. A configured gather needs at least one reading.

`run_server_batch` accepts a migrated synthetic SQLite connection, time,
runtime jobs and rates. It runs the collection runtime once and passes only
fresh readings to `write_server` in a single transaction. A missing ByteLixir
baseline comes from committed history for that source. The runtime cache is
batch-local. `collection_outcome` is a storage-independent scheduler mapping.

The references are server `c3c833f` in `app/main.py` (`api_collect`,
`_run_collection`), `app/deps.py` (`_require_writer`), the route inventory,
`test_main_routes.py` and `test_cancelled_collection_run.py`. The synthetic
tests in `tests/collect.rs` cover guards, shared overlaps, cancellation,
empty and partial runs, unknown/error history, measured zero, baseline
recovery, failed writes and a ledger delta across three kinds of retry.

## Account batches (v22)

`run_account_batch(db, observed_at, jobs, &rates)` accepts an idle, upgraded
synthetic SQLite connection and Unix seconds. The host builds local runtime
jobs with the existing collector UUIDv4 or `None` for legacy history. The
HTTP route and `run_server_batch` remain on v21.

A missing ByteLixir baseline uses the latest committed close available at
the observation time for that exact platform, source and account. Supply
an explicit baseline only for the same stream. Lookups precede the write
transaction. Serialize gathers if they share a database.

The returned `Batch` retains every attempt. Only readings, including warnings
and measured zero, go to `write_collectors` with matching USD quotes from
`Rates`. Stale registrations, unsupported node settlement and write failures
abort the entire write. See `tests/account_batch.rs` for isolation, retries
and ledger reloads from temporary SQLite files.

## Limits

HTTP replay runs inline, with in-memory SQLite and no timer, live transport,
credentials, background tasks, real deadlines or production mount. The
fresh schema uses the server SQL and migration's daily unique index.
Daily upserts follow submission order within a day. HTTP replay accepts only untagged
streams. Neither worker performs node settlement. A storage error rolls back the whole
gather, which can differ from the server's individual writes. Deployment
discovery, payout detection, alert delivery, device reconciliation,
localization and restart recovery remain outside this crate.
