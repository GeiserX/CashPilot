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
- For Desktop, use `cashpilot_store_desktop::Store::open` and
  `write_desktop(&mut store, &stream, &output, unix_seconds, fx_rate_usd)`.
  The file has one implicit local source, represented by `DESKTOP_SOURCE`
  (`"desktop"`). Other sources fail. Each success appends through `Store::write`.
  Like Desktop `26eaf87a`, `internal/store/store.go` (`saveEarnings` and
  `readDailyBalances`), the adapter takes the highest successful row ID per
  platform and UTC day. It leaves all attempts in place.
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

Both schemas lack account IDs. Supply `None` for legacy streams. Tagged writes
fail, and a table with an `account_id` column requires a new adapter. Neither
a source nor a pool address serves as an account ID. The caller must keep the
schema stable during use.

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
changes, Desktop failed attempts, legacy counters, an unknown pool response
and rejected writes. No provider requests or application startup are needed.
