# Desktop SQLite compatibility

Use this blocking adapter only with synthetic, private scratch databases.
`Store::open(directory)` creates the directory and opens `cashpilot-desktop.db`.
`migrate(path)` accepts that filename in an existing directory and closes the
connection after the upgrade. There is no application startup, credential API,
master key lookup or encryption conversion.

The baseline schema follows Desktop `26eaf87a`. Use
`Store::open_with_accounts(directory)` to create, upgrade or reopen a copy
with Desktop #553 account imports. It runs both migrations under the same
writer lock and leaves legacy earnings unassigned. `Store::has_accounts()`
reports whether the handle opened with this extension. `Store::open` and
`migrate` continue to accept only the baseline schema.

There is no Desktop version stamp. Before requesting WAL, the adapter rejects
nonzero application IDs or user versions, unrecognized objects, and
incompatible definitions. Historical
layouts can omit whole tables, indexes or the 17 baseline additions. The
account upgrade also allows a missing `earnings.account_id` column. The
checks are deliberately conservative and may reject equivalent hand-edited
SQL. Validation repeats under the SQLite write lock.

The upgrade uses one immediate transaction, including fleet deduplication,
generation backfill and the one-time removal seed. This extends the Go seed
transaction to the full upgrade. A failure rolls back schema and row changes.
The file and its WAL setting can remain. No database is deleted or replaced.
`Store::write` can replay its closure on SQLite busy errors. Keep side effects
outside it. Each connection waits 250 ms in SQLite, with randomized pauses
under 50 ms and a 30 second retry budget per operation.

The tests compare installed definitions with the pinned Desktop inventory,
exercise old layouts and concurrent opens, and compare metadata and opaque
values across close and reopen. They do not execute Go or use a real key.
