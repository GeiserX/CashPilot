# Recorded account and earnings checks

The [Rust account replay tests](../../apps/server/tests/account_replays.rs)
run the six compatibility programs on Linux. The inputs and outputs come from
the 4.0.7 drivers at `93dda27bb`. Those drivers use the v21 application at
`c3c833f4` for the legacy ledger and the v22 application at `2391fbcf` for the
account-aware ledger and databases.

Each compressed JSON array contains the command arguments, input SQL or stdin,
and expected response. The data is synthetic. A day number in the arguments
fixes the same clock for both sides.

| Fixture | Cases |
| --- | --- |
| earnings | 5 legacy and 10 account-aware ledgers. The `legacy` fields preserve the original values for three known differences in the Rust reports. |
| history | 23 histories, including split boundaries, missing quotes and purged observers |
| decisions | 6 owner decisions, including stale approval and rollback |
| import | 12 consecutive requests against one database, with a snapshot after every commit |
| views | 15 databases with 6 requests each |
| income | 9 databases with 31 complete CSV responses and audit records |

Only export steps can appear in a different order because registry IDs are
random. The check keeps duplicate steps. For writes it compares the original
six closes in full and excludes the creation time only on new rows. Read-only
requests must leave the file and its directory unchanged.

From the Rust workspace on Linux run

```sh
cargo build --locked -p cashpilot-earnings-replay -p cashpilot-account-history-replay \
  -p cashpilot-account-decisions-replay -p cashpilot-account-import-replay \
  -p cashpilot-account-views-replay -p cashpilot-account-income-replay
CASHPILOT_REPLAY_BIN="$PWD/target/debug" cargo test --locked -p cashpilot-server --test account_replays -- --include-ignored
```
