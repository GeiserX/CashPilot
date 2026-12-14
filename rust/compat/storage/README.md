# SQLite compatibility

Run with Python 3.12+ and SQLite 3.35+ from the server checkout. This uses the Python standard library. The Git clones need the named objects locally. Omit a revision flag to check the corresponding working files. Omit both Desktop flags for server-only CI.

```sh
rust/compat/storage/check.py --source . --revision c3c833f4 \
  --desktop ../CashPilot-Desktop --desktop-revision 26eaf87a
```

## What runs

- **Static server checks** compare 33 table definitions, 18 explicit indexes and the retirement of `usage_daily` in `server.sql`. The unique earnings index comes from the migration after the column additions. The source digests in `server.sha256` cover the selected functions and constants, including comments. Review drift before updating the fixtures.
- **Executed server checks** run the pinned `init_db`, earnings deduplication and image update seeding functions against private temporary SQLite files. A small async adapter delegates to synchronous SQLite. It supplies connection settings and skips credential conversion. The checker never imports the application. Opaque strings stand in for encrypted data. No key, service, network, Docker or application data volume is needed.
- **Static Desktop checks** compare the Go store's 27 literal table definitions, 11 indexes and 17 guarded column additions in `desktop.txt`, plus selected connection and migration markers. This inventory is in source-file order and includes additions already present in fresh schemas. Do not execute it as SQL.

The seven server cases cover a fresh install, legacy duplicates and a partial worker rebuild, an obsolete unique index with saved settings, a version 20 rollback with stale payout evidence, unstamped rows from two sources, a populated version 21 database and an aborted seed transaction followed by retry. The older layouts combine independently guarded changes to exercise their branches. They are synthetic and do not represent complete historical releases.

The checker verifies deduplication by highest ID, default source, worker and device identities, fractional values, unknown FX, nullable evidence and the user preferences cascade. It checks integrity, indexes, foreign keys, schema version, WAL, fresh incremental vacuum and row stability across transaction rollback and another migration. Each SQLite connection closes before the next reader opens the file.

## Candidate contract

Append `--candidate /absolute/path/to/binary` to the command above. The checker invokes this proposed interface with no shell, a private working directory, a minimal environment and a 30-second timeout per call.

```sh
binary compat storage migrate --database /temporary/case/cashpilot.db
```

Create or upgrade only the supplied file, close it and exit 0. Exit 1 for a migration error, including the injected seed failure. Preserve the pre-seed schema and rows on that failure. The checker removes the trigger and retries. Use the supplied path even if the database does not yet exist. Run offline without starting other application components.

The checker compares the first migration, synthetic writes and repeated migration against the Python reference, then runs the Python migration on the candidate file to check fallback. It compares column order and defaults, index metadata, foreign keys, SQLite sequences and row values without requiring byte-identical database files. A skipped candidate supplies no evidence about Rust.

## Desktop differences and remaining CI

Desktop opens `cashpilot-desktop.db`. Its earnings history uses timestamps and pool hashes. Server `cashpilot.db` keeps one reading per platform, source and day. Desktop payouts have a paid date, while server payouts include confirmation state and detection time. Desktop deduplicates fleet devices by kind and name, preferring the newest heartbeat and then the highest ID. The server rebuilds older workers around a unique client ID. Keep the two file formats separate.

Run the checker with both pinned trees in CI and add the candidate gate once a binary exists. Full application startup, real driver concurrency, synthetic cryptographic round trips, Desktop Go migrations and recovery after process termination need separate integration coverage. The rollback probes here exercise SQL transactions and reference reopen only.
