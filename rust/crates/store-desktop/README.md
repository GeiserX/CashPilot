# Desktop SQLite compatibility

Use this blocking adapter only with synthetic, private scratch databases.
`Store::open(directory)` creates the directory and opens `cashpilot-desktop.db`.
`migrate(path)` accepts that filename in an existing directory and closes the
connection after the upgrade. There is no application startup, credential API,
master key lookup or encryption conversion.

The schema follows Desktop `26eaf87a`. There is no Desktop version stamp.
The adapter rejects nonzero application IDs or user versions, unrecognized
objects, and incompatible definitions before requesting WAL. Historical
layouts can omit whole tables, indexes or the 17 known added columns. The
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
