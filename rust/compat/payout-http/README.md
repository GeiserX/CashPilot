# Payout HTTP replay

Compare the six English payout operations on a disposable Ubuntu runner. The
reference is CashPilot `c6eef498f8992372a1fd7d544fd7b52e05a6845d`, newer than
the shared pin because confirmation arms the star note since 3.x #1395. The Rust
adapter targets `cashpilot-payout-api` at
`238042e727c6d6301afe2c29cf3363b3306b4dec` and builds the integrated candidate
through a path dependency. Record the candidate revision with the CI result.

## CI

Start in `reviewed/rust/` with trusted sibling checkouts `reviewed/` and
`server/`, stable Rust, cached crates, the integrated lockfile and the pinned
Python 3.13 environment from [runtime replay](../runtime/README.md). Use
read-only repository access, no persisted checkout credentials and no secrets.

`server/` stays at the shared pin, which is older than this reference. Add a
third clean sibling checkout, `payout-reference/`, at
`c6eef498f8992372a1fd7d544fd7b52e05a6845d`, and pass it as `--source`. The
Python environment still comes from `server/`.

```sh
cargo fmt --check -p cashpilot-payout-http-replay
cargo clippy --locked --offline -p cashpilot-payout-http-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-payout-http-replay
../../server/.venv/bin/python -IB compat/payout-http/check.py \
  --source ../../payout-reference --candidate target/debug/cashpilot-payout-http-replay
```

The checker verifies the reference checkout root and HEAD, tracked changes
under `app/` or to `pyproject.toml` and `uv.lock`, and non-ignored untracked
files under `app/`. Rebuild the Rust binary after changing [seed.sql](seed.sql).
The binary embeds that file and Python reads it directly.

## What the 37 requests check

Each adapter receives the same ordered requests, raw JSON bodies, synthetic
roles, quotes and clock over stdin. Each keeps one ledger for the sequence.
The clock reads 2024-03-01 19:05:47 UTC in Python, SQLite and Rust.

| Operation | Observations |
| --- | --- |
| GET `/api/earnings/payouts` | Pending and confirmed rows, order, ticker alias, platform filters, stored FX and the result of each mutation |
| POST `/api/earnings/payouts` | Pending conflict, service scope, required earlier unit, unpriced leap day, explicit today at noon, omitted date at insertion time |
| POST `/api/earnings/payouts/{id}/confirm` | One successful answer, decoded method with spaces and a plus sign, original detection and rate, repeat and opposite answer refused |
| POST `/api/earnings/payouts/{id}/reject` | One successful removal, repeat and opposite answer refused, later manual payment allowed |
| DELETE `/api/earnings/payouts/{id}` | Pending row protected, confirmed and manual rows removable, repeat refused |
| GET `/api/services/{slug}/payout-progress` | Converted minimum, first and repeat tiers across confirmation and deletion, lifetime, projection and separate points and payout units |

The sequence also exercises missing and restricted callers, invalid IDs,
amounts and dates, and unknown services. The checker requires the expected
status and JSON content type on both sides and verifies selected reference
facts independently. It compares every decoded field and list position.
JSON object order and formatting are immaterial. Numbers compare by exact
decimal value, so 1 and 1.0 agree and true stays distinct. Duplicate keys,
nonfinite numbers, unexpected counts, timeouts, failed processes and any
mismatch fail the gate. Response differences print both observations.

## Isolation and limits

HTTPX drives the pinned FastAPI app without lifespan startup. Tower calls
the real demo router in process. Neither opens a listener. Python substitutes
the resolved user and Rust uses a request extension. The route guards run.
The adapters use two synthetic service policies, cached quotes and no node
totals. There are no account credentials, production mounts or provider calls.

The children have separate temporary homes and clean environments. The
Python audit hook blocks network connections, listeners, DNS lookups, process
launches and other SQLite databases. A named memory database lets the real
manual writer use its own connection and transaction with the same SQL clock.
The Rust router migrates an empty temporary file, copies the schema to memory
and drops the file before seeding. Both adapters verify in-memory storage.
Use trusted checkouts only. These controls do not sandbox arbitrary code.

This is a sequential HTTP comparison. It does not exercise concurrent writes,
real authentication, alert delivery or cleanup state, other languages,
malformed JSON, proxy behavior, production routing, collectors or restarts.
