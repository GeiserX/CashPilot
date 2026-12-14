# CashPilot reading health

`cashpilot-reading-health` implements two in-process GET views from the
CashPilot server at `c3c833f4`. Use only small synthetic fixtures with Tower.
There is no listener or authentication service.

## API

`demo_router(context, clock, seed)` returns a fallible Axum router. Provide
a `Context` containing slug-to-name and platform-to-quiet-days maps, a
synchronous `Fn() -> DateTime<Utc>` and a one-time
`FnOnce(&Connection) -> rusqlite::Result<()>` seed callback.
The shared server migration runs on a new empty temporary database. Only
its in-memory copy receives fixture rows. The connection switches to
query-only mode after seeding. Each accepted GET samples the clock once.
See [the fixture](tests/support/mod.rs) for construction and Tower calls.

Insert a trusted `Caller` directly into each request's extensions. Missing
roles receive 401. Fleet receives 403. Viewer, Writer, Owner and Admin can
read both views. Reader can read scores only. Headers are ignored.

- `/api/health/scores` groups events by slug across workers and instances,
  with an inclusive UTC cutoff. The last decoded `days` parameter wins,
  defaulting to 7. Malformed integers return 422 before authorization.
  Authorized callers receive 400 for values outside 1–90. Unknown names
  fall back to the slug. `HealthCounts` exposes the weighted score and
  optional uptime percentage independently of SQLite.
- `/api/earnings/flatlines` uses daily closes for platforms with a reading
  dated today or later. It compares balances within each source and
  currency, counts distinct growth dates, and uses the upper median gap
  over the last 30 days. The threshold is strict. A positive quiet-days
  override replaces the seven-day grace period for a new service and sets
  a floor once growth has occurred. The final row in date and source order
  supplies the reported balance and currency. The standalone
  `quiet_verdict` also accepts an optional first deployment date, which
  the HTTP handler omits as in Python.

Use ISO calendar days, finite balances and UTC event timestamps formatted
as `YYYY-MM-DD HH:MM:SS`. Both queries retain the server's lack of an
upper date bound. A single trailing slash redirects with 307. Other
methods on the canonical paths receive 405, including HEAD. Storage
failures return a generic fixture-specific 503. Responses use English.
The fixture omits production middleware, cache invalidation, notification
delivery and collection. Exotic integer coercions are unverified.

## Hosted verification

From the integrated Rust workspace with the lockfile updated and dependencies
cached, run the following. The ignored test requires Python 3.13 as
`python3` and a separate pinned checkout at `../../server`.

```sh
cargo test --locked --offline -p cashpilot-reading-health
CASHPILOT_SERVER_REFERENCE="$(realpath ../../server)" \
  cargo test --locked --offline -p cashpilot-reading-health --test hosted -- --ignored
```

The helper verifies both Python source hashes and extracts just the selected
functions. It runs their SQL on the same synthetic seed in memory, binding
the fixture clock to SQLite and Python. It compares complete successful
responses for 1, 7 and 90 days and the flatline list. It bypasses Python
authorization and the score cache. The Rust route tests cover roles,
validation, HTTP methods and changing clock boundaries separately.
