# Account history replay for #1326

Run on a disposable Ubuntu runner with Python 3.13, uv and stable Rust.
The original twelve cases used CashPilot at
`49bbadf50d295894797844cd0e37ea1b253a7355`. For the full replay, place the
candidate and a trusted checkout of the revision named by `PIN` in
`check.py` in sibling directories. Name the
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
today's USD earnings, measured USD accrual, native export steps, raw closes
and group membership for yesterday, today and tomorrow. It also checks
the current number of logical accounts. For each currency
it compares the service balance, previous balance, signed delta, largest
individual holding and latest observation date. Random group names are compared by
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

Eleven additional cases follow the original twelve.

- A split takes effect yesterday. The continuing account rises from 10 to
  30 and the other first reports 12 today. Both gains start at 10, so the
  total is 22 and today's gain is 2. Python repeats the fixture after
  purging expired closes. A continuing balance of 31 today requires two
  retained predecessors, 30 and 10, for today's gain of 3.
- An unpriced XMR winner followed by a switch to USD preserves the late
  account's native gain of 2 XMR. Points have no missing-price warning.
- Python purges an older reading while keeping the last server close for
  a desktop observer. A retired server winner and a new holding of 90
  give a balance of 102, a previous balance of 10 and a delta of 2.
- The last untagged row wins at 12 even against a server counter. An
  approved link selects the server's 10. Tagged readings suppress older
  or same-day untagged holdings only from their own source.

## Limits

The fixtures use one provider and small exact amounts. The retirement cases
set the stored flag directly. Python ages ingestion timestamps and runs
its retention routine before Rust reads the retained rows. The replay does
not exercise Rust deletion, collector rotation, HTTP authorization,
real clock rollover, concurrent writers, recovery from
a live WAL, older schema migrations or Rust writes. A fixture crossing UTC
midnight fails and should be rerun. Record the candidate revision and hosted
result separately. Static checks alone establish no runtime parity.
