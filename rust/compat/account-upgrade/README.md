# Server account upgrade replay

Use a disposable Linux runner with Python 3.13, a trusted candidate and
two clean CashPilot source trees next to the candidate's `rust/` directory.

| Directory | Python revision | Role |
| --- | --- | --- |
| `reference/` | `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` | Create and restore v21 |
| `history-reference/` | `49bbadf50d295894797844cd0e37ea1b253a7355` | Upgrade and reopen v22 |

Prepare the frozen `history-reference/.venv` dependencies and the
`cashpilot-account-upgrade-replay` binary during setup. Disable network access,
omit credentials and leave host data volumes unmounted. From `rust/`, run

```sh
../history-reference/.venv/bin/python -IB compat/account-upgrade/check.py \
  --legacy ../reference --mapping ../history-reference \
  --candidate target/debug/cashpilot-account-upgrade-replay
```

The driver verifies both sets of Python and JSON files under `app/` and
both dependency manifests and lockfiles by digest. Each initializer runs
in a new interpreter with private data, home and fleet paths. An audit hook
restricts SQLite opens and blocks network calls and subprocesses. Child
output is discarded. The Rust executable takes no path or other arguments
and opens only an existing fixture in the driver's temporary directory.

The v21 initializer creates the database. Four fixed-date readings cover
three streams, a same-day overlap, FX, counter and payout evidence. A saved
preference, a payout and an extra index check unrelated state. SQLite backup
creates an independent recovery copy and two migration inputs. Each engine
upgrades twice. The check compares schema definitions, metadata, every row,
sequences, WAL and vacuum settings. Only the cross-engine comparison replaces
generated registry keys with stream membership after validating format and
uniqueness. Replays and the Python reopen of the Rust copy must preserve
each key exactly.

Rolled-back writes exercise the daily unique key, registration and collector
rotation on insert, unchanged or changed update, and delete. Even on upgrade
failure, the driver restores the untouched backup and checks v21 application
reads and the entire logical snapshot. Recovery uses the original schema
backup. The replay does not cover in-place downgrade, concurrent writes,
crash recovery or credential migration.
