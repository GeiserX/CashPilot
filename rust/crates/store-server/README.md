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
first 4.0 start does. `compat upgrade --data-dir` captures the full server data
folder under `backups/pre-4.0.0` (scope `data-dir`). File-mode
`upgrade --database` backs up only the selected database (and its SQLite
sidecars via SQLite backup, scope `database-only`), without copying sibling
files: it uses `backups/pre-4.0.0` when the target resolves to the folder's
canonical `cashpilot.db`, and a separate `backups/pre-4.0.0-db-*` label for any
other filename so it never overwrites `pre-4.0.0`. The two scopes do not
substitute for each other: if one mode finds an existing `pre-4.0.0` snapshot
created by the other mode, it preserves that snapshot under
`backups/pre-4.0.0-<n>` and writes a fresh snapshot matching its own scope under
`backups/pre-4.0.0`.

If you pass a separate hard-linked alias of `cashpilot.db` to
`upgrade --database`, it shares filesystem identity with `cashpilot.db`, so the
snapshot is stored under `backups/pre-4.0.0` as `cashpilot.db` while the
upgrade modifies the shared inode. Running `restore-backup pre-4.0.0` then
atomically replaces the `cashpilot.db` directory entry (rolling back what the
server opens), while the separate hard-linked alias name still points to the
upgraded inode until you remove or replace that link. Pass `cashpilot.db`
directly if you want the upgraded and restored pathnames to be identical.

When a custom database backup is created, `upgrade --database` prints its label;
restore it with:

```sh
CASHPILOT_DATA_DIR=/path/to/folder cashpilot-server restore-backup pre-4.0.0-db-<name>-<sha8>
```

If a version-23 database still holds plaintext credentials (for example from an
earlier schema-only upgrade), both commands still take a pre-conversion snapshot
before encrypting them (unless a verified pre-4.0.0 snapshot from a schema
below 23 already exists, in which case that original 3.x snapshot is kept).
Then they upgrade the schema to 23 and encrypt any credential still stored as
plaintext.

Because of that second step, both commands resolve the encryption key the
server runs with (`CASHPILOT_ENCRYPTION_KEY_FILE`, `.fernet_key` in the data
folder, or `CASHPILOT_ENCRYPTION_KEY`) before changing the schema:

- If the database already holds encrypted credentials (`enc:`), a missing or
  non-matching key stops the command before the schema changes, unless
  `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true` explicitly permits proceeding.
- If no key is configured and the database holds only plaintext credentials (no
  existing `enc:` rows), both commands generate `.fernet_key` in the data
  folder and proceed.
- When there are no existing ciphertexts to decrypt, a syntactically valid
  configured key cannot be verified as a match against prior data.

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
