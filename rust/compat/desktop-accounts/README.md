# Desktop account import replay

Use a disposable Ubuntu runner with Python 3.13, Go 1.26.12 and stable Rust.
Check out CashPilot-Desktop [#553](https://github.com/GeiserX/CashPilot-Desktop/pull/553)
at `968759f19db9b2c45f8f99561a05dea6d0df57ad` as
`desktop-accounts-reference/` beside `rust/`. Disable persisted checkout
credentials and supply no secrets or user data directories.

From `rust/`, prepare the public dependencies and candidate during setup.
Keep the Go module cache available for the offline Go test compilation.

```sh
GOMODCACHE="$(go env GOMODCACHE)"
export GOMODCACHE
(cd ../desktop-accounts-reference && GOTOOLCHAIN=local GOWORK=off go mod download)
cargo build --locked -p cashpilot-desktop-account-replay
```

Disable network access for the replay. From the same directory run

```sh
python3 -IB compat/desktop-accounts/check.py \
  --source ../desktop-accounts-reference \
  --candidate target/debug/cashpilot-desktop-account-replay
```

## What runs

The driver verifies a SHA-256 digest over the paths and bytes of `go.mod`,
`go.sum` and the production Go files for `internal/store` and its local
dependencies. It compiles those copies under a private temporary directory
with module downloads, workspace discovery and toolchain switching disabled.
A Go test overlay adds one test and replaces the single SQLite clock literal
in `account_import.go` with 2025-03-01 noon UTC. Rust receives the same Unix
time. The selection, scanning and acknowledgment code comes from the pin.

The test constructs the store around a disposable SQL connection, bypassing
keyring initialization. It runs the Desktop migration, removes the account
column and tables as in Desktop's legacy migration test, and inserts one
unassigned reading. The driver copies the closed database before each side
upgrades its own copy. It inserts subsequent synthetic readings directly.
Each operation starts a fresh process with private home and temporary paths.

The driver compares every ordered balance field and the returned upper bound.
It also checks the raw readings, empty account registry and exact per-target
and per-client checkpoints on both disks after each operation. A mismatch,
unexpected fixture result or process failure exits nonzero.

- A legacy reading remains unassigned. An unassigned row written after
  upgrade also advances the bound without becoming a close.
- Zero-day and one-day windows cover UTC midnight, the preceding second
  and an offset timestamp. Multiple accounts share a platform. A later
  insertion wins despite an earlier timestamp, and a later failure leaves
  the successful close intact. Zero balances, currency and pool changes,
  positive, null and nonpositive FX rates exercise the row conversion.
- A retry precedes confirmation. Another connection commits two additions
  between the read and acknowledgment. Reopening and upgrading again must
  preserve both additions for the next batch. Duplicate and stale receipts
  cannot rewind the checkpoint. Other sources and targets remain independent.
- An error-only tail after an ID gap returns its own bound with zero rows.
  Confirming it yields a caught-up batch with bound zero after reopen.

The same command then passes one fresh `cashpilot-desktop.db` between Go
and Rust without copying it. Go runs the full #553 migration, saves an
unassigned reading and an assigned reading, and confirms different bounds
for two clients. Rust opens it with `Store::open_with_accounts`, appends a
third reading through `Store::write` and closes it. For each client a new
Rust process reopens the store and reads its pending batch. Go then reads
that file with `PendingAccountBalances`. The driver compares every returned
field and bound, and checks all readings, checkpoints and the empty account
registry after each process.

This deterministic interleaving covers writes between calls. It does not
exercise a race inside a query, lock contention, credential-derived account
IDs, collectors, the Desktop UI or a network heartbeat.
