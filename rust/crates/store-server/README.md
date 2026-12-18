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

Do not pass a separate hard-linked alias of `cashpilot.db` to
`upgrade --database` whenever SQLite recovery sidecars (`-wal`, `-shm`,
`-journal`) may exist: a hard link shares the main database inode but not the
WAL/journal sidecar names, and the CLI validates, checks credentials, and
upgrades through the alias path while selecting the backup from `cashpilot.db`.
Committed WAL frames sitting beside `cashpilot.db` would not be read through
the alias. Always pass the canonical `cashpilot.db` path when recovery sidecars
may exist, even if matching the upgrade and restore pathnames is not a concern.
Even without sidecars, restoring `pre-4.0.0` atomically replaces the
`cashpilot.db` directory entry (rolling back what the server opens), while any
separate hard-linked alias still points to the upgraded inode until removed or
replaced.

When a custom database backup is created, `upgrade --database` prints its label;
restore it with:

```sh
CASHPILOT_DATA_DIR=/path/to/folder cashpilot-server restore-backup pre-4.0.0-db-<name>-<sha8>
```

If a version-23 database still holds plaintext credentials (for example from an
earlier schema-only upgrade), both commands still take a pre-conversion snapshot
before encrypting them. A verified `pre-4.0.0` snapshot from a schema below 23
stays at `pre-4.0.0` when it matches the requested scope and protects the
selected database. If a conversion retry switches scope (between
`database-only` and `data-dir`) while a verified pre-23 `pre-4.0.0` snapshot
already exists and protects the selected database, the command refuses the
scope switch so `pre-4.0.0` remains the original 3.x rollback point; retry in
the original mode or restore `pre-4.0.0` first. If that pre-23 snapshot does
not protect the selected database (for example a database-only snapshot of a
different file), or the database has not yet upgraded, a scope mismatch
archives the earlier snapshot under `backups/pre-4.0.0-<n>` and takes a fresh
snapshot at `pre-4.0.0`. `<n>` is the lowest free number starting at 1 (check
`ls backups/`); restore the original snapshot with
`restore-backup pre-4.0.0-<n>`.
Then they upgrade the schema to 23 and encrypt any credential still stored as
plaintext.

Because of that second step, both commands resolve the encryption key the
server runs with (`CASHPILOT_ENCRYPTION_KEY_FILE`, `.fernet_key` in the data
folder, or `CASHPILOT_ENCRYPTION_KEY`) before changing the schema:

- If the database already holds encrypted credentials (`enc:`), a missing or
  non-matching key stops the command before the schema changes, unless
  `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true` explicitly permits proceeding.
  A whitespace-only (empty) `.fernet_key` is still refused even when
  `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true` is set, because the empty-file
  guard runs before the override: restore the original key, or if you intend to
  abandon those credentials, remove the empty `.fernet_key` file as well as
  setting the override.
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
