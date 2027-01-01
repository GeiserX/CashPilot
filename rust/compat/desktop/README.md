# Desktop upgrade and replay checks

The CashPilot 4.0.7 drivers at `93dda27bb` used three CashPilot-Desktop
revisions. The Linux job now replays the recorded inputs and answers with
the [Rust integration tests](../../crates/store-desktop/tests/recorded.rs)
and the [daemon test](daemon.test.mjs).

| Go source | Recorded evidence | What the test checks |
| --- | --- | --- |
| 2.3.0 at `0d0c3c02` | SQL dump of a closed Go store with synthetic encrypted credentials, deployments, events and a fleet device | All original SQLite types, values, row IDs and indexes survive both migrations. The second migration changes nothing. Restoring the backup recovers the original bytes. |
| `968759f1` | Legacy and current stores and 25 account steps | Checkpoints, pending batches, stale acknowledgments, separate sources and a Rust write followed by two readbacks |
| `968759f1` | 26 pool readings and six date ranges | Observations, active accounts, exact CSV bytes and unchanged stored readings |
| `968759f1` | 13 calendar cases | Each period and all 30 daily points |
| `26eaf87a` | 28 responses from six collectors | Ordered readings and errors, including the four documented Go and Rust differences |
| `968759f1` | Daemon exit codes | Live readiness, a populated store, SIGINT, SIGTERM, startup failure and cleanup |

[collectors.json](collectors.json) contains the original request, the expected
Rust response and any differing Go response. The 4.0.7 driver fixed both
answers for three invalid readings and one zero balance.

The gzip archive contains a single JSON object. The SQL entries recreate
the four starting databases. The other entries hold ordered input and
response arrays. The 2.3.0 seed was captured after the original Go store
closed and passed its first integrity check. The Rust test restores the WAL
mode that SQLite dumps omit. Before each immutable read it rejects any
leftover journal. It compares rows and opaque ciphertext directly, without
starting a Go process or using a real key store.

Run from `rust/` on Linux with Node 26.

```sh
cargo build --locked -p cashpilot-store-desktop --example compat_upgrade
cargo test --locked -p cashpilot-desktop-collector-replay --test recorded
cargo build --locked -p cashpilot-desktop-account-replay \
  -p cashpilot-desktop-pools-replay -p cashpilot-desktop-periods-replay
cargo build --locked -p cashpilot-desktop --features headless
export CASHPILOT_REPLAY_BIN="$PWD/target/debug"
cargo test --locked -p cashpilot-store-desktop --test recorded -- --include-ignored
node --test compat/desktop/daemon.test.mjs
```
