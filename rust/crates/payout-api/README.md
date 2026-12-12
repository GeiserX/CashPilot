# cashpilot-payout-api

In-process Axum fixtures for the server at `c3c833f4`. Use Tower
`ServiceExt::oneshot` with synthetic requests only. There is no listener,
production mount, authentication, worker access or provider I/O.

## Fixture API

`demo_router(context, clock, seed)` returns a fallible `Router`. Populate
`Context.services` with synthetic slugs and `Service` values. Each service
accepts a static `cashpilot_payouts::Cashout`, optional English notes and an
optional node lifetime. Supply uppercase quotes through `Context.rates`
and a function returning a synthetic `DateTime<Utc>`. Each time-dependent
request reads the clock once.

For the progress endpoint at `49bbadf`, use
`demo_router_with_progress(context, clock, seed, progress)`. Key the map by
service slug and supply `cashpilot_payouts::Progress::from_report(&report, today - 30)`
for each mapped service. Refresh the snapshots when the day or ledger
changes. A pooled 12 USD held as two 6 USD balances returns
`current_balance = 12`, `projection_balance = 6` and `comparable = false`.
With a 10 USD minimum, 4 remains. Confirmed payouts add to the pooled
lifetime figure. Unlisted slugs retain the original SQLite progress query.

The server migration accepts filenames only. Setup migrates an empty
temporary database with `SkipForCompatibility`, copies it into SQLite
memory using the backup API, and drops the temporary directory before
calling `seed(&Connection)`. The callback can insert synthetic readings,
pending payouts and alerts. Give each seeded timestamp an explicit value.
Cloned routers share the same in-memory connection. A synchronous mutex
serializes these small fixtures.

Insert a `Caller` into request extensions, e.g. `.extension(Caller::Writer)`.
A missing extension gives 401 on a valid request. Reader and Fleet get
403. Viewer can read, and Writer and Owner can also mutate. No HTTP
header, cookie or query selects the role.

## Coverage

The route and model inventory comes from `rust/compat/http`. Behavior
comes from the pinned `app/main.py`, `app/database.py`, `app/deps.py`
and `app/payouts.py`. The synthetic tests in `tests/routes.rs` follow
`test_payouts.py`, `test_lifetime_earned.py`, `test_auth.py` and
`test_audit_guards.py`.

| Operation | Behavior |
| --- | --- |
| GET `/api/earnings/payouts` | Optional platform filter, newest first, separate confirmed and probable arrays, integer flags, original timestamps, stored FX and service-specific ticker aliases. |
| POST `/api/earnings/payouts` | Flat manual body, 422 validation, unknown service 404, earlier preferred-unit cash-out without a currency 400, pending conflict 409. Omitted dates use insertion time. Explicit dates use noon UTC. Past non-USD entries stay unpriced. |
| POST `/api/earnings/payouts/{payout_id}/confirm` | Answer once, preserve the detection and its FX, store the decoded method query verbatim. |
| POST `/api/earnings/payouts/{payout_id}/reject` | Delete pending rows only. Both answers attempt to clear stored payout alerts for that platform after success. |
| DELETE `/api/earnings/payouts/{payout_id}` | Remove confirmed records only. An absent or ineligible row gives 404 for each transition. |
| GET `/api/services/{slug}/payout-progress` | Latest balance, 30-day projection, confirmed comparable lifetime, optional supplied node total, strict account timestamp ordering and threshold conversion. |

`cashpilot-payout-store` owns ledger operations, including the transactional
pending check. `cashpilot-payouts` handles manual preparation, aliases,
lifetime, tiers and projection. `cashpilot-pricing` values today's non-USD
entries from the supplied snapshot. No quote refresh or live catalog is involved.

## Limits

* The harness covers the six operations above. It omits detection scheduling,
  the in-memory alert bell, push delivery, payout registry, balances, receipts,
  backup actions and income exports. Synthetic node totals and notes come
  from the fixture.
* English messages only. The 422 detail array covers ordinary model and path
  errors. Parser text, malformed JSON offsets, nonstandard numeric literals,
  uncommon coercions and integers beyond SQLite's range can differ from
  Python. Axum handles body limits and path decoding. There is no proxy,
  trailing-slash redirect or application middleware.
* Store failures return a local 503 detail without database diagnostics.
  A failed alert cleanup leaves the successful answer intact. Synchronous
  SQLite and caller extensions are for disposable in-process tests only.
