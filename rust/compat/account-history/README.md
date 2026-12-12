# Account history replay for #1326

Run on a disposable Ubuntu runner with Python 3.13, uv and stable Rust.
Place the candidate and a trusted checkout of CashPilot at
`254ec122f98d9f741be9c400f5fe8b3c86693400` in sibling directories. Name the
Python checkout `mapping-reference`. Disable persisted checkout credentials,
supply no secrets and keep user volumes unmounted. From the candidate's
`rust/` directory, prepare dependencies and the binary during setup.

```sh
uv sync --frozen --project ../../mapping-reference --python 3.13 --no-install-project
cargo build --locked -p cashpilot-account-history-replay
```

Disable network access for the replay. Use the frozen environment from that checkout.

```sh
../../mapping-reference/.venv/bin/python -IB compat/account-history/check.py \
  --source ../../mapping-reference \
  --candidate target/debug/cashpilot-account-history-replay
```

The driver verifies the contents of the Python and JSON files under `app/`,
`pyproject.toml` and `uv.lock`. Each case gets a fresh interpreter and a
private directory. Both processes start with empty environments. The Python
helper sets temporary home, data and fleet paths before imports and blocks
network calls, subprocesses and unrelated SQLite opens with an audit hook.
The application generates its own disposable signing material locally.

## Evidence

The cases follow `tests/test_account_mapping.py`. Python runs `init_db`,
server upserts, desktop imports and the account preview and apply handlers.
It checks every column of every earnings row before and after approval.
It collects daily and total figures, latest balance, dashboard USD balance,
measured USD accrual, native export steps, raw closes and group membership
for yesterday, today and tomorrow. Random group names are compared by
membership. Steps with equal dates are compared without assuming registry order.

Python closes the database before Rust opens the same file with SQLite
read-only and immutable flags. The driver requires a clean checkpoint with
no sidecars. Rust calls `cashpilot_account_history::load` and uses the ledger
for all reported values. A separate query enumerates stream keys to check
each raw close, including losing and retired readings. Rust checks the
connection change count. The driver compares the database SHA-256, file
identity, timestamps and directory modification time across the replay.
Any mismatch or failed process exits nonzero.

- Two identified streams at 10, 11 and 12 must retain six closes. Separate
  accounts yield a USD balance of 24 and gain of 4. Historical linking yields
  12 and 2. Repeating an earlier import at 9 yields 12 and 3 with eight closes.
- Untagged streams on the migrated schema yield 12 and 4 before approval
  and 12 and 2 after linking. Two untagged desktop sources with different
  balances check that the last import wins a tie. A retired source still
  contributes past gains.
- A pending link leaves 24 and 4 today. To exercise a boundary, the helper
  sets the approval handler's clock to yesterday and writes 13 on each
  stream today. Joining yields 13 and 5. Splitting yields 26 and 4.
- A missing server day followed by settlement preserves the counter gain.
  A currency change and missing XMR quote exercise native and priced gains separately.

## Limits

The fixtures use one provider and small exact amounts. The retirement case
sets the stored flag directly. The replay does not exercise collector rotation,
HTTP authorization, real clock rollover, concurrent writers, recovery from
a live WAL, older schema migrations or Rust writes. A fixture crossing UTC
midnight fails and should be rerun. Record the candidate revision and hosted
result separately. Static checks alone establish no runtime parity.
