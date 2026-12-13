# Collector readings

This blocking adapter connects the offline collector parsers, the two migrated
SQLite formats and the earnings ledger. Use private synthetic files only.
It opens no files itself. The caller owns the connections and the UTC clock.

## API

Pass the same platform slug to `cashpilot_collectors::parse` and
`cashpilot_earnings::Stream::new`. The caller supplies a trusted source.
The parser output contains neither the slug nor the source.

- For server, migrate with `cashpilot_store_server::migrate` and
  `CredentialMigration::SkipForCompatibility`, then open the file with rusqlite.
  Call `write_server(&db, &stream, &output, unix_seconds, fx_rate_usd)`.
  Use `"server"` for local readings. A distinct trusted source keeps its own
  daily history. The single-reading upsert follows CashPilot `c3c833f4`,
  `app/database.py::upsert_earnings`, including same-unit FX backfill,
  unchanged timestamps, address changes and invalidation of a low after a drop.
  The supplied time sets both the observation day and write timestamp.
- For baseline Desktop files use `cashpilot_store_desktop::Store::open`.
  To opt into Desktop #553 (`968759f1`), open and reopen the private copy with
  `Store::open_with_accounts`. Call
  `write_desktop(&mut store, &stream, &output, unix_seconds, fx_rate_usd)`
  with `DESKTOP_SOURCE` (`"desktop"`). Other sources fail. Each success
  appends through `Store::write`. On an account store, pass the local
  lowercase UUIDv4 to `Stream::new` or use `None` for an unassigned close.
  Baseline Desktop and the server v21 writer reject tagged streams.
- Following Desktop `internal/store/store.go` (`saveEarnings` and
  `readDailyBalances`), the highest successful insert ID wins per platform,
  local account and UTC day. The empty ID remains a separate unassigned
  series. Failed and superseded attempts stay on disk. An invalid nonempty
  ID on a winning row fails the load.
- `load_server(&db)` and `load_desktop(&store)` return a complete
  `Vec<(Stream, Reading)>` ordered by day and row ID, or an error.
  Feed each pair to `ledger.upsert(&stream, reading)` in that order before
  calling `ledger.report(platform, through_day)`. Days count from 1970-01-01
  UTC. Load each database into its own ledger. These calls make no account
  grouping decisions and perform no writes.

A finite zero is a real close. Unknown and failed observations return
`Error::NoReading(state)` without writing. Missing balances, nonfinite values
and blank units fail. Currency codes are trimmed and uppercased. USD has rate
1. Other units accept a finite positive USD price per native unit, with an
absent or invalid price treated as unknown. Rates never carry across units.
Existing server settlement counters flow into `Reading::earned`.

## Staging limits

The trusted host supplies each ID. Go resolves a selector during collection.
This adapter never looks up credentials, generates IDs, changes the account
registry or advances import checkpoints. Neither a source nor a pool address
serves as an ID. The Desktop handle selects the layout. A stale baseline
handle after a peer upgrade fails reads and writes until reopened in account
mode. Keep the schema stable during use.

The loader returns all daily closes, including future dates and unassigned
history, in day and insert order. Go sets a lower date bound and orders by
platform within each day. Use [dashboard-store](../dashboard-store/README.md)
for the Desktop current-holdings policy when unassigned readings continue
after tagged collection starts.

Node settlement writes and Desktop pool writes need additional state and
return explicit errors. The Desktop loader is the daily dashboard view only.
Pool-specific income history, account rotation checks, credentials, bulk
imports, failure logging, alerts, device lists, hashrate and payout processing
remain outside this adapter. A warning on a successful balance does not block
the write. The caller retains the original output for any ancillary processing.

## Hosted CI

After workspace lockfile integration and dependency caching, run from the
Rust workspace on hosted CI.

```sh
cargo fmt --check -p cashpilot-readings
cargo test --locked --offline -p cashpilot-readings
```

The integration tests use temporary databases and existing JSON fixtures.
They replay Repocket and Grass, close and reopen both stores, and check
ledger reports. Other cases cover retries, parallel sources, FX and unit
changes, Desktop tagged retries, failed attempts, stale handles, legacy
counters, an unknown pool response and rejected writes. No provider requests
or application startup are needed.
