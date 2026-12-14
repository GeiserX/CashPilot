# Desktop v2.3.0 to Rust on hosted Linux

Run from the Rust workspace root. Provide a separate local Desktop Git checkout
containing commit `0d0c3c0205666faabbffbce9bb091fdaf1e8e680` (v2.3.0).
Only the committed tree at that SHA is used. The argument is a Git checkout,
never an application data directory. The checkout stays untouched.

## CI commands

The hosted ubuntu-latest job uses Python 3.13, Git, Go 1.26.12 and the
runner's Rust toolchain. The run logs the actual tools, Python SQLite, the release's
`modernc.org/sqlite` module and Rust's bundled SQLite version. The release's
`go.mod` and `go.sum` and the workspace's `Cargo.lock` control dependencies.

With Desktop checked out at the exact release in a sibling directory, provision
the dependency caches in the runner's dependency setup stage. These commands
can download packages on a cold cache. Skip this stage with prepopulated caches.

```sh
set -eu
desktop=../CashPilot-Desktop
test "$(git -C "$desktop" rev-parse HEAD)" = 0d0c3c0205666faabbffbce9bb091fdaf1e8e680
(cd "$desktop" && GOWORK=off GOTOOLCHAIN=local go mod download)
cargo build --locked -p cashpilot-store-desktop --example compat_upgrade
```

Run the offline check as a required step with the same caches and toolchains.

```sh
python3 compat/upgrade-desktop/run.py ../CashPilot-Desktop
```

The runner disables Go proxy and VCS downloads and Git lazy fetching. Cargo
runs with `--frozen`. Missing sources, uncached dependencies, build errors,
store errors and mismatches return nonzero. Leave stderr visible in CI.
The runner deletes its private temporary tree on exit.

## What passes

1. A Go build overlay redirects only the config import in the released
   `internal/store/store.go` to a fixture key provider returning 32 zero bytes.
   The release's `Open`, migrations, encryption, decryption and `Close` run.
   The fixture uses an isolated home and writes synthetic credentials, service
   JSON, deployment choices, earnings history, events and a confirmed worker.
2. After close, the runner checks for outstanding journals, checks SQLite
   integrity and foreign keys, and makes a byte-checked backup. It passes
   the closed file to the Rust example on stdin. The example calls `migrate`
   on a private file and returns the closed database on stdout.
3. Both migration passes check every original row and value, including row IDs,
   sequences and ciphertext, plus the old indexes, generation backfill, null FX
   rates, removal seed and new schema elements. Pass two consumes pass one's
   output and must preserve the entire logical snapshot, including schema SQL.
   After each pass the released Go store reopens a separate copy, reads and
   decrypts the fixture, then closes without changing the logical snapshot.
4. Even if a migration check fails, the runner attempts to restore the
   pre-upgrade backup over the scratch database, compares bytes and schema
   with the original, and reopens a copy using the released Go store.
   Successful recovery does not clear an earlier failure.

## Limits

This covers a newly populated v2.3.0 store and two clean, offline migrations.
It does not exercise a live WAL, concurrent writers, interrupted writes,
platform key storage, real credentials, network services, application startup
or the installer. Only the listed state is populated. Rust preserves encrypted
values as opaque data. Go read-back on a copy does not establish safe ongoing
downgrades or compatibility with all existing installations. Recovery tests a
closed file copy, separate from any application backup or restore feature.
