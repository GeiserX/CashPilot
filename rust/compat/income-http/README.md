# Income download replay

Compare `GET /api/earnings/income.csv` on the pinned CashPilot FastAPI app
and the actual `cashpilot-income-api` Tower router. The checker uses the
[server replay](../server-http/check.py) source manifest for
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` and reports route coverage in
the same format.

## Hosted CI

Start in the integrated candidate's `rust/` directory on a disposable offline
Linux runner. Use a trusted, read-only sibling `../../server` checkout,
its prepared Python 3.13 environment, cached Rust dependencies and a
workspace lockfile that includes `cashpilot-income-http-replay`. Run without
secrets or persisted checkout credentials.

```sh
cargo fmt --check -p cashpilot-income-http-replay
cargo clippy --locked --offline --no-deps -p cashpilot-income-http-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-income-http-replay
../../server/.venv/bin/python -IB compat/income-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-income-http-replay
```

## Expected cases

| Status | GETs | Coverage |
| --- | ---: | --- |
| 200 | 12 | Owner and admin, CashPilot and both Koinly formats, blank or duplicate parameters, three header-only files, 501 payouts across the streaming boundary |
| 400 | 13 | Format and date validation, error precedence, currency and order, unfinished and expired months, unsupported fiat |
| 401 / 403 | 5 | Anonymous, viewer, writer, reader and fleet callers with an invalid query |
| 502 | 3 | Missing, late or invalid daily quotes before the download starts |
| 500 | 1 | The audit callback fails before headers are sent |

Each process receives the same JSON ledger, service metadata, quote series,
fixed UTC day and ordered requests on stdin. Rust builds reports from the
earnings ledger. Python seeds a shared in-memory SQLite database, then runs
both export cursors on separate query-only connections. HTTPX mock responses
exercise the reference quote parser. The adapters inject resolved roles,
capture audit attempts in memory and run the real route guards.

The checker compares status, Content-Type, Content-Disposition, Cache-Control,
audit fields and complete UTF-8 body bytes. This preserves CRLF, row order,
embedded newlines, spreadsheet escaping, numeric precision and error text.
Independent CSV counts and sample values check the seed data, including
pre-range balances, pool accrual, unpriced rows, weekend rates, settlement
counters, confirmed payments and monthly grouping. Mismatches, malformed
responses, timeouts or failed children fail CI.

## Limits

The Python child reuses [control replay isolation](../control-http/reference.py)
with disposable import defaults, a temporary home and guards against file
writes, disk databases, process launches and network access. ASGI runs
without lifespan startup. Tower has no listener. No request uses a session
or credentials. The comparison covers English responses, one synthetic
source per service and the assembled stream up to 8 MiB. It excludes live
FX, persistent audit storage, authentication, production routing, concurrent
changes, frame boundaries, timing, compression and disconnect handling.
