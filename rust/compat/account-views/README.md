# Account-aware earnings GET replay

This standalone differential targets CashPilot
`2391fbcf78073e44a4550a60c1a745b3553a98a5` and SQLite schema v22.
It contributes **no baseline HTTP coverage credit**. Record its result and
candidate revision separately.

## CI commands

Use a disposable Linux runner with stable Rust, uv and Python 3.13. Place
the trusted candidate and pinned `mapping-reference` checkout in sibling
directories. Disable persisted checkout credentials and supply no secrets
or user volumes. Include the replay package in the integrated workspace
lockfile. Start in the candidate's `rust/` directory and stage dependencies
before disabling network access.

```sh
uv sync --frozen --project ../../mapping-reference --python 3.13 --no-install-project
cargo fetch --locked
```

Run the following with networking disabled.

```sh
cargo fmt --check -p cashpilot-account-views-replay
cargo clippy --locked --offline -p cashpilot-account-views-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-account-views-replay
../../mapping-reference/.venv/bin/python -IB compat/account-views/check.py \
  --source ../../mapping-reference --candidate target/debug/cashpilot-account-views-replay
```

## What the comparison checks

The driver uses [account-history](../account-history/README.md) to verify
the pinned application and dependency inputs, isolate the Python process,
seed a private database and check its fingerprint. Each case has a fresh
directory and processes with empty initial environments. The Python audit
hook restricts SQLite opens to the fixture and blocks network operations
and subprocess launches. ASGI runs without lifespan startup. A synthetic
viewer is supplied at user lookup. No request carries a credential.

The Python handlers use the seeded database in query-only mode with empty
worker, node, configuration and rate inputs. Both sides use a synthetic
service with a USD 20 minimum and an empty payout history. Python closes
SQLite before Rust opens the same file read-only and immutable. The driver
requires a checkpoint without sidecars and checks file identity, timestamps,
directory modification time and SHA-256 across the Rust invocation.

Rust receives only the UTC epoch day, signup bonus and request paths. It calls
`cashpilot_account_history::load`, builds `Snapshot::from_ledger` through
that day and invokes `demo_router` over Tower with a Unix-seconds clock.
Neither adapter opens a listener. Each fixture must stay within one UTC
date during the Python observation. Rerun if the clock crosses midnight.

All 15 cases request `summary`, `daily`, `daily?days=2`, `breakdown`,
`history` and `history?period=all` under `/api/earnings/`. The 90 GETs must
return HTTP 200 and `application/json`. Every decoded field and array element
must match, including order and duplicate rows. Object key order is ignored.
Numbers compare by exact decimal value, booleans remain distinct from
numbers and duplicate keys or non-finite numbers fail the replay.

- Separate identified accounts at 10, 11 and 12 yield a balance of 24
  and seven-day gains of 4. Neither account can cash out individually.
  Linking their histories yields 12 and 2. A pending link leaves 24 and 4.
- Legacy sources yield 12 and 4 before linking and 12 and 2 after.
  A legacy tie selects the later import at 22, enough to cash out.
- Repeated backfill, retirement, a missing counter day and a currency
  change with a missing quote check history, deltas and priced gains.
- The window case extends the linked fixture with identical closes seven
  and eight days ago. Only the seven-day boundary belongs in weekly history.
- On the day two streams join, the surviving balance of 13 has a
  predecessor of 12. After a split each account starts from that same
  pre-split close. The resulting balance deltas are 1 and 2 respectively.
  The earned amounts still use the previous close, giving weekly gains of
  5 and 4.
- Two accounts hold 10 MYST each. Only the first has a USD quote. The
  priced dollar contributes a 20-cent signup offset and 80 cents each
  to the adjusted balance and lifetime earnings.
- With two zero XMR balances and valid recorded prices of 2 and 4,
  a signup bonus of 2 converts to USD 8. The holding is a measured zero.

## Limits

The fixtures cover one platform and one currency per date. They do not
establish parity for ordering ties across currencies, the 50,000-row limit,
live quotes, node settlements, authentication, production routing, headers
beyond Content-Type, concurrent writes or recovery from live WAL files.
Static checks provide no runtime evidence.
