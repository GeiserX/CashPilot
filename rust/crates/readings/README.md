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

## Desktop pools

Both layouts support `2miners-etc`, `herominers-kas`, `herominers-prl`,
`herominers-quantus`, `ocean`, `supportxmr` and `unmineable`. For these
slugs, `write_desktop` still refuses a successful reading. Use `write_desktop_pool(&mut store, &stream, &output, unix_seconds,
fx_rate_usd, pool_hash)` with a nonblank, already-resolved `&str` from the
trusted caller. It appends through the same validation and writer lock,
persists the supplied string verbatim in `pool_address_hash` and ignores
any payout address in the output. The adapter never derives a hash.

`load_pool(&store, slug, through_day)` returns `Vec<PoolRow>`. Each row
contains the original `id: i64`, `stream: Stream`, `reading: Reading` and
`pool_hash: String`. Like Desktop's `ListPoolBalances`, it keeps every
success, including same-day retries, hash changes and legacy empty hashes.
Rows span all accounts for that slug, ordered by UTC day then insert ID.
The inclusive upper bound is an epoch day. There is no lower bound, so
earlier observations remain available for opening balances. Callers can
derive the income closes used by `ListIncomeDailyReadings` by taking the
last row per stream, day and hash.

Both Desktop loaders reuse an active transaction on the store connection.
Open one around multiple loads to share a snapshot. Otherwise each load
takes its own snapshot. Pool selection and income calculations stay with
the caller.

## Staging limits

The trusted host supplies each ID. Go resolves a selector during collection.
This adapter never looks up credentials, generates IDs, changes the account
registry or advances import checkpoints. Neither a source nor a pool address
serves as an ID. The Desktop handle selects the layout. A stale baseline
handle after a peer upgrade fails reads and writes until reopened in account
mode. Keep the schema stable during use.

`load_desktop` returns all daily closes, including future dates and unassigned
history, in day and insert order. Go sets a lower date bound and orders by
platform within each day. Use [dashboard-store](../dashboard-store/README.md)
for the Desktop current-holdings policy when unassigned readings continue
after tagged collection starts.

Node settlement writes return an explicit error. Account rotation checks,
credentials, bulk imports, failure logging, alerts, device lists, hashrate
and payout processing remain outside this adapter. A warning on a successful
balance does not block the write. The caller retains the original output for
any ancillary processing.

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
counters, intraday pool history, concurrent snapshots, an unknown pool
response and rejected writes. No provider requests or application startup
are needed.
