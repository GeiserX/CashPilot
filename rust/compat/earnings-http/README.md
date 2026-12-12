# Earnings GET replay

Compare the four authorized English earnings views on a disposable Linux
runner. The Python reference is CashPilot
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`, including `app/main.py`,
`app/deps.py`, `app/database.py` and the frozen dependency files. The
Rust adapter targets `rust/crates/earnings-api/{src/lib.rs,src/snapshot.rs}`
at `08d0422decfa2a49fc0166cf196a378d87a88931`. Build the integrated candidate
and record its revision separately. The adapter calls its actual router
through a path dependency so changes to that router get tested.

## Hosted commands

Use trusted sibling checkouts in `reviewed/` and `server/`, read-only
repository permissions, no persisted checkout credentials and no secrets.
Start in `reviewed/rust/` with stable Rust, the integrated lockfile, cached
crates and the reference Python 3.13 virtual environment prepared as in
[the runtime replay](../runtime/README.md).

```sh
cargo fmt --check -p cashpilot-earnings-http-replay
cargo clippy --locked --offline -p cashpilot-earnings-http-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-earnings-http-replay
../../server/.venv/bin/python -IB compat/earnings-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-earnings-http-replay
```

The checker verifies the server checkout root and HEAD, rejects tracked
changes to the application or dependency files and rejects untracked,
non-ignored application files. Each fixture sends the same JSON over stdin
to two fresh processes. Timeouts, failed children, unexpected response
counts, status codes, content types or body differences fail the run.
Neither process needs a listener, a running service or a network connection.

## What the 40 requests check

Every fixture requests `summary`, `daily`, `breakdown` and `history` under
`/api/earnings/`. The clock reads 2024-03-01 00:00:01 UTC in Python, SQLite
and Rust. The script checks the reference against selected fixture facts,
then compares the full decoded bodies. Object key order is immaterial.
JSON numbers compare by exact decimal value, so 0 and 0.0 agree. Booleans,
null, strings, missing fields, duplicate rows and list ordering stay distinct.

| Fixture | Coverage |
| --- | --- |
| unavailable | Fresh database, unknown worker and payout reads, absent dates, zero-filled chart |
| measured-zero | A real zero on February 29, zero running services, successful empty payouts |
| pricing | Recorded and cached rates, missing and invalid rates, points exclusions, confirmed and unpriced payouts, bonus clamping, signed deltas, small native amounts and cashout thresholds |
| sources | Server and desktop closes, latest USD sum versus latest ID, previous-date joins, settlement counter, missing-price reset, currency switch, history without source, FX or counter fields |
| windows | Inclusive 7, 30 and 365 day cutoffs, all history, daily bounds, unknown and duplicate keys, percent decoding, malformed integers, English 400 and 422 bodies |

The checker reports both bodies if only the order within a SQL tie differs
in `sources`. SQLite orders history by date descending and platform, and
breakdown by balance descending. Rust models the pinned query plan with
descending row IDs for history ties and ascending prior balances for
the breakdown join. Another SQLite version may choose a different plan.
Only contiguous ties for the same
platform and date in history or platform and balance in breakdown may be
reordered. All rows must still match. Add `--strict-order` to fail on those
differences too.

## Isolation and limits

HTTPX uses ASGI transport without lifespan startup. The reference initializes
a private SQLite database, seeds closes and payouts in fixture order and
enables query-only mode before requests. The two-argument SQLite date
function uses the frozen day and the handler's day modifier. Other injected
observations cover worker status, node availability, configuration, catalog
metadata and quote caches. An audit hook blocks socket connections, binds,
DNS lookups, subprocess launches and SQLite opens outside the fixture
database. Each temporary directory includes the app's private data, fleet
and home directories and is removed after replay.

The reference supplies a synthetic signed-in `viewer` at user lookup.
The real guards remain in place. The separate `reader` token role cannot
read daily or history. No request carries a credential. Tower invokes the
standalone demo router with one immutable snapshot. This exercise excludes
authentication parity, production mounts, live collection, account mapping,
node payout deduplication, the 50,000-row cap and headers beyond Content-Type.
