# Account history

`cashpilot_account_history::load(&connection)` reads a synthetic server v22
snapshot into a fresh `cashpilot_earnings::Ledger`. It accepts a read-only
connection or a caller's open transaction. Otherwise it starts a deferred
read transaction to keep closes, registrations and rules consistent.

Use `ledger.report(platform, through)` with a UTC day since 1970-01-01.
Each stream is identified by platform, source and local UUIDv4. An empty
local ID denotes legacy history. Matching UUIDs or balances across sources
never create a link. Only persisted rules keyed by the registry ID assign a
group. Each start day is inclusive and the next rule for that stream ends
the previous interval. The ledger selects daily and current balances and
computes gains from the recorded counters and prices.

## Explicit retention

For a disposable v22 server copy, call
`cashpilot_account_history::retain(&mut connection, cutoff)` with a UTC
cutoff in Unix seconds. It starts its own immediate transaction and returns
the number of earnings rows deleted. It checks the snapshot, requires
journaling and accepts server creation timestamps in seconds or milliseconds.
Loading alone never purges data.

The [retention rules](https://github.com/GeiserX/CashPilot/blob/2391fbc/app/database.py)
use `created_at` to keep all rows at or after the cutoff. Observation dates
determine which older daily winners to keep. A new observer can inherit
another source's close. A late split can need a winner from before the split
even when the continuing group has a newer opening balance. Registrations,
rules and other tables remain intact. Reload to see the retained snapshot.

## Reference cases

The original load cases follow CashPilot #1326 at `254ec12`. The schema comes from [database.py](https://github.com/GeiserX/CashPilot/blob/254ec12/app/database.py).
[earning_accounts.py](https://github.com/GeiserX/CashPilot/blob/254ec12/app/earning_accounts.py)
defines the stream and rule joins. The synthetic cases adapt
[test_account_mapping.py](https://github.com/GeiserX/CashPilot/blob/254ec12/tests/test_account_mapping.py).

Two sources closing at 10, 11 and 12 each show 24 USD held and 4 USD
accrued. Linking both from 0001-01-01 yields 12 USD held and 2 USD accrued,
with all six closes still available through `ledger.raw`. A link starting
on the fourth day preserves the earlier 4 USD and counts the next gain once.
The settlement case covers a missing server day, a falling balance and a
rising cumulative counter.

The [additional cases at `2391fbc`](https://github.com/GeiserX/CashPilot/blob/2391fbc/tests/test_account_mapping.py)
cover changes of observer, late splits and equal-date ties. Replay follows
row ID within each day. Unmapped legacy balances use the last ID, while
mapped accounts prefer the server. Legacy gains stay separate per source.

Run `cargo test --locked --offline -p cashpilot-account-history` from the
Rust workspace. Tests create temporary v21 stores and upgrade them with
`cashpilot_account_schema::upgrade`.

## Limits

- The adapter reads a trusted, already upgraded server schema. Migration,
  owner approval, rule writes, collection and Desktop storage are separate.
- Each load replays all retained closes in memory. Reload after corrections
  or backfills. A registration with no retained closes has no ledger entry.
  Its stored rules apply again when new readings are loaded.
- Raw ledger readings include the UTC day, balance, currency (uppercased by
  the ledger), cumulative earnings and recorded rate. SQLite keeps the row
  ID, timestamps, payout address and daily low. Loading changes no rows.
- A missing registration, duplicate daily close or invalid retained date
  fails the snapshot. This adapter does not repair incomplete migrations.
