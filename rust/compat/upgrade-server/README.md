# Server upgrade from v3.7.0

Use a GitHub-hosted Ubuntu runner with Python 3.13, uv, Git and stable Rust.
Check out the candidate at the workspace root and CashPilot
`0d9e6f7616023c47091034f66896b0a0f533d126` in `release/` with
`persist-credentials: false`. Give the job read-only access and no secrets.
Keep the separate `reference/` checkout for the newer storage contract.

From the candidate's `rust/` directory, prepare dependencies and run the gate.

```sh
uv sync --frozen --project ../release --python 3.13 --no-install-project
cargo build --locked -p cashpilot-store-server
../release/.venv/bin/python -IB compat/upgrade-server/check.py \
  --source ../release --candidate target/debug/cashpilot-store-server
```

For a candidate in `reviewed/`, run from `reviewed/rust/` and use
`../../release` throughout. With populated caches add `--offline` to both
preparation commands. The check itself runs offline and exits nonzero on
drift, child failure or timeout. It accepts no database path.

The gate imports the released `app` tree from a Git archive of the pinned commit.
Only the dependencies come from the prepared virtual environment.
The released `app.database.init_db()` creates a private SQLite file under
`/tmp`. The check seeds [synthetic rows](../storage/rows.sql), a saved
preference and an encrypted marker with a disposable key. It takes a SQLite
backup, runs `compat storage migrate --database PATH` twice on a copy and
checks both results against [the target schema](../storage/server.sql).
Both versions stamp 21. The upgrade must add `claim_state`, `claim_log` and
`idx_claim_log_slug_at` while preserving existing rows, sequences, schema
metadata, WAL and incremental vacuum. On disposable copies of the target and
each migrated database, the gate inserts and deletes a claim, then checks
that the next insert advances the ID instead of reusing it.

Fresh release processes run initialization and application reads on an
upgraded copy with populated claim tables and on a separate backup restore.
Each reopen must preserve the entire logical snapshot. The restore runs
even after migration failure. The check assumes trusted binaries and uses
clean child environments. It covers offline server storage only. Full
startup, live writers, crash recovery and Rust credential conversion remain
outside this check.
