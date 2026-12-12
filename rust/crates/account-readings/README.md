# Server account readings

This blocking adapter writes daily balances to an upgraded synthetic server
v22 database. It follows CashPilot `254ec12`, specifically
`app/database.py` (`upsert_earnings` and `upsert_earnings_many`) and the
account mapping, balance snapshot and payout evidence tests.

Use an idle, journaled `rusqlite::Connection` after
`cashpilot_account_schema::upgrade`. The caller owns the connection, clock,
platform selection and identity checks. Pass Unix seconds for timestamps and
UTC days since 1970-01-01 for `Reading.day`.

- `write_balance` takes a trusted `cashpilot_earnings::Stream`, a `Reading`,
  an optional public payout address and the write time. Use it for a resolved
  balance, including a late observation of a previous day.
- `write_collectors(db, readings, at)` accepts an iterator of
  `(&Stream, &Output, Option<f64>)` tuples for successful local server
  observations. Each output supplies its own payout address and the tuple
  supplies its optional USD quote. All rows share one timestamp and UTC day.
  The writer checks every tagged stream against its existing
  `collector_accounts` registration under the write lock. A rotated or
  retired stream rejects the whole batch with `StaleStream`. Success returns
  the input count, including retries. An empty batch takes no lock.
- `write_collector(db, stream, output, at, fx_rate_usd)` delegates one
  observation to `write_collectors` and returns `()` on success.
- `import_worker` takes one trusted, nonblank worker source, a slice of
  `WorkerReading` and the write time. Reserve `server` for local collection.
  The host decodes the request, enforces request limits and selects catalog
  platforms. Rows carry only the platform, optional local UUIDv4 and reading.
  A successful import returns the input count, including retries. An empty
  import takes no lock.

The key is platform, source, source-local account and observation day.
Only `None` denotes legacy history. Tagged IDs must be canonical lowercase
UUIDv4 values supplied by the host or worker. The existing v22 trigger
registers new streams. No balance, address or matching ID on another source
establishes a link. The writer never changes owner rules, provisions collector
IDs, reads settings or stores request bodies. Reload through
`cashpilot_account_history::load` after a commit to see corrections and late
closes under existing decisions.

## Update and failure behavior

Rows apply in input order. A priced, unchanged close keeps its timestamp.
As in the reference writer, a missing stored quote permits an update even
at the same balance. A missing new quote preserves a known rate only in the
same unit. Local reads trim and uppercase units, price USD at one and treat
nonpositive quotes as unavailable. Worker imports uppercase units without
trimming and preserve the supplied finite quote or NULL. Valuation still prices USD at one,
and a missing stored rate keeps the close eligible for backfill. Nonfinite worker quotes, nonfinite
balances, blank units and invalid or future observation days fail validation.

Single observations start the daily low at the balance. A drop or an unknown
low leaves it unknown for the rest of the day. A unit or address change
unbinds the address. Worker rows carry no low or address. When an import
updates a close it clears the low and invalidates any bound address.

This adapter handles balances only. It rejects node outputs, Mysterium and
incoming `earned` counters. It preserves an existing counter and rejects a
unit change that would give it a different denomination. No node settlement
or payout processing runs here.

Validation covers every row before the first upsert. Database checks and
writes share an immediate transaction. SQLite errors roll back changes to
both daily closes and stream registrations. Synthetic integration tests in
`tests/writes.rs` cover replay, independent UUIDs, late history, collector
rotation, price and low handling, settlement rejection and mid-batch rollback.
