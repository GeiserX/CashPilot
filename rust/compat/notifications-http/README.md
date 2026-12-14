# Notification HTTP replay

Compare GET and PUT `/api/notifications` and GET `/api/collector-alerts` in
English. The reference runs CashPilot's FastAPI app at
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`. The Tower adapter targets the
`notification-api` crate at `238042e727c6d6301afe2c29cf3363b3306b4dec`.
Its path dependency exercises the integrated candidate, so changes to
the actual router are included in the comparison.

## Hosted CI

Use a disposable `ubuntu-latest` runner with trusted sibling checkouts
`reviewed/` and `server/`, read-only permissions, no persisted checkout
credentials and no secrets. From `reviewed/rust/`, with stable Rust, the
integrated workspace lockfile, crates already fetched and the pinned
Python 3.13 environment already installed at `../../server/.venv`, run

```sh
cargo fmt --check -p cashpilot-notifications-http-replay
cargo clippy --locked --offline -p cashpilot-notifications-http-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-notifications-http-replay
../../server/.venv/bin/python -IB compat/notifications-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-notifications-http-replay
```

The checker verifies the server checkout root and HEAD, tracked application
and dependency files, and absence of non-ignored untracked application
files. Each scenario supplies identical JSON over stdin to fresh Python and
Rust processes. The checker requires the expected status and
`application/json`, checks selected fixture facts against Python, and
compares the entire decoded body. Object key order and JSON formatting are
immaterial. Array order, repetitions, text, field presence, nulls and types
must match. Duplicate keys and non-integral numeric representations fail.
The checker prints both replies on a mismatch and exits unsuccessfully.
Unexpected reply counts, child failures and timeouts also fail the job.

## The 19 requests

| Scenario | Requests | What changes |
| --- | ---: | --- |
| Fresh | 4 | Owner defaults, a never-run bell and viewer denial on settings reads and writes |
| Checked empty | 1 | A successful collection with no alerts at exactly 2.5 intervals |
| Replace | 12 | Save a partial preference object, check overnight weekdays and muted payout visibility, reject null, numeric push, malformed hour and boolean weekday, re-read unchanged settings and bell, then reset with an empty object |
| Restored | 2 | Owner and viewer after a failed collection one second beyond the stale threshold, newest row per kind and subject, distinct copy focus IDs, Unicode clipping, error category and activity at and beyond the one-day cutoff |

## Isolation and limits

The clock reads Friday 2024-03-01 01:30 UTC. Age is independent of wall
time, with a ten-minute collection interval. Both sides seed private
SQLite files in insertion order. Python runs the real history and activity
restoration routines before replay and freezes the SQLite clock for
settings and audit writes. Rust uses a fresh migrated file with credential
conversion skipped. The driver discards each scratch tree after replay.

HTTPX uses ASGI transport without lifespan startup. Python replaces user
lookup with a synthetic owner or viewer and supplies an empty reminder list.
The real route guards run. An audit hook blocks network connections, binds,
DNS queries, subprocess launches and SQLite opens outside the fixture file.
No delivery channels are configured and a call to Python's send function
fails the replay. Tower receives a synthetic caller extension. Neither side
uses a listener, production mount, real records or request credentials.

The gate covers HTTP results within each sequence. It excludes authentication,
other locales and roles, nonempty delivery channels, live collection,
reminder evaluation, audit row equivalence, storage faults and headers
besides Content-Type. Rejected bodies are valid JSON with invalid settings.
Malformed JSON diagnostics differ between the pinned implementations and
are outside this gate.
