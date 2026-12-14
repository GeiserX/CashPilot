# Offline heartbeat differential

Replay 35 synthetic POST requests to `/api/workers/heartbeat` against
CashPilot `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` and the integrated
`cashpilot-heartbeat-api` Axum router. The sequence expects 18 HTTP 200
responses, 14 HTTP 422 responses and one each of 400, 401 and 403.

## CI

Use an offline Linux runner with stable Rust, cached crates, and the pinned
Python 3.13 dependencies already installed. Place the read-only Python
checkout at `../../server` relative to the candidate's `rust/` directory.
Include the new replay package in the integrated workspace lockfile before
running the following commands from `rust/`.

```sh
cargo fmt --check -p cashpilot-heartbeat-http-replay
cargo clippy --offline --locked -p cashpilot-heartbeat-http-replay --all-targets -- -D warnings
cargo test --offline --locked -p cashpilot-heartbeat-api
cargo build --offline --locked -p cashpilot-heartbeat-http-replay
../../server/.venv/bin/python -IB compat/heartbeat-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-heartbeat-http-replay
```

The checker verifies the paths and contents of the server's Python and JSON
files under `app/`, plus `pyproject.toml` and `uv.lock`. It sends the same
scenario on stdin to two isolated processes, with fresh temporary home
directories and a 60-second timeout each. The runner must supply trusted
sources and packages, with no network access, credentials or host services.

## Evidence

Every success requires matching status, JSON media type, complete decoded
body and a separate receipt. Object order and whitespace are ignored.
Array order, numeric types, booleans, absent keys and nulls are significant.
Duplicate keys, missing or extra replies and mismatches fail the check.

* The sequence checks stable IDs across renames and verifies the next ID
  after rejections. The trusted caller comes from outside the JSON body.
* No slugs omit earnings. An unmeasured platform has null USD even when
  its raw reading is zero. A measured zero contributes 0.0. A fixed peer
  shares one platform. Cases also cover sorted, trimmed and deduplicated
  slugs, four-place rounding and mixed known and unknown values.
* The receipt compares the ID passed to the Python upsert and the inventory
  completeness passed to reconciliation. For version skew the adapter uses
  the reported system info, pinned Desktop predicate and `version.skewed`,
  following the reference selection in `api_list_workers`. Cases include
  same-series updates, major and minor differences, malformed and missing
  versions and Desktop's independent release track.
* Activity can be disabled, enabled without a window, accepted or retried.
  Rejections cover caller absence or mismatch, empty identity, malformed
  JSON, missing fields, nulls, invalid types and invalid list entries.

## Limits

The reference compiles the pinned request model, decorated handler and
selected helpers unchanged into a fresh FastAPI app. This avoids server
initialization and its secret generation. HTTPX uses in-process ASGI and
Rust uses Tower. The Python audit hook refuses database opens, network
operations and process launches. Both registries exist only in memory.

The 401 and 403 cases exercise injected caller decisions only. Rejections
compare status and require no receipt and an empty Rust response. FastAPI
error details differ and are excluded. The receipt is outside HTTP and the
worker list endpoint is never called. Account readings, the peer, empty
fleet exits and activity writes are synthetic. The replay excludes real
authorization, enrollment, identity moves, phones, credentials, commands,
persistent storage, side effects, server middleware and network transport.
The advertised feature string is compared as inert response data.
