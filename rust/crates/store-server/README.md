# Server SQLite migration

`cashpilot-store-server` ports the server schema and upgrade steps through
version 21 from CashPilot `c3c833f4`. The embedded SQL is the server's
`_SCHEMA`. The unique earnings index follows the guarded column additions.
The CLI accepts only an explicit path to an offline scratch database.

```sh
cashpilot-store-server compat storage migrate --database /temporary/case/cashpilot.db
```

The command returns 0 on success, 1 on migration failure and 2 for usage
errors. Use a private synthetic server file. The command creates the file
if absent. The parent directory must exist. Desktop has its own file format.

The blocking Rust API is `migrate(path, CredentialMigration)`. The CLI selects
`SkipForCompatibility` to leave credential values opaque. `RequireConversion`
fails before opening the file. Legacy plaintext conversion and application
startup remain outside this compatibility tool.

Every supported version, including an unstamped file (0), runs the schema
guards. Negative versions and versions above 21 are rejected before enabling
WAL. Schema replay, seeding, deduplication, worker rebuild and the version
stamp share one immediate transaction. This also rolls back work that the
Python migration could commit before a later failure. WAL mode can persist
after rollback. An orphaned `workers_new` or unexpected columns in a
pre-client-ID worker table stop migration to avoid losing data.

## Upgrading a 3.x database

```sh
cashpilot-store-server upgrade --database /data/cashpilot.db
cashpilot-store-server compat upgrade --data-dir /data
```

Both commands take a pre-upgrade snapshot before they write, as the server's
first 4.0 start does. For the canonical `cashpilot.db`, that snapshot is
`backups/pre-4.0.0` of the database's folder; `upgrade --database` on any other
filename takes a separate single-file snapshot under `backups/pre-4.0.0-db-*` so
it never overwrites the server's `pre-4.0.0` rollback target. If a version-23
database still holds plaintext credentials (for example from an earlier
schema-only upgrade), both commands still take a pre-conversion snapshot before
encrypting them. Then they upgrade the schema to 23 and encrypt any credential
still stored as plaintext. Because of that second step, both need the encryption
key the server runs with: `CASHPILOT_ENCRYPTION_KEY_FILE`,
`CASHPILOT_ENCRYPTION_KEY` or the folder's `.fernet_key`. A missing or wrong key
stops them before the schema changes.

## Verification

From the Rust workspace after integrating the dependency lockfile and
caching dependencies, use Python 3.12+ and the pinned server source tree.

```sh
cargo test --locked --offline -p cashpilot-store-server
cargo build --locked --offline -p cashpilot-store-server
python3 compat/storage/check.py --source .. --revision c3c833f4 \
  --candidate "$PWD/target/debug/cashpilot-store-server"
```

For an extracted source tree, pass its directory to `--source` and omit
`--revision`. The checker validates source digests before running migrations.
