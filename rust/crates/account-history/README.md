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

## Retention

A platform keeps every close while it has one on or after the cutoff day;
otherwise its closes are deleted.

Call `cashpilot_account_history::retain(&mut connection, cutoff)` with a UTC
day since 1970-01-01. It starts its own immediate transaction and requires
journaling. Only `earnings` rows go. Registrations, rules and node
registrations stay for every platform, as with the 3.x `purge_old_data`. A
retired account therefore stays retired when a late reading arrives, and a
platform that returns keeps its mapping decisions. A registration without
closes never reaches the ledger, so the snapshot still loads. Collector
identities, node figures, payouts and every other table stay.

When nothing expires, `retain` returns at once and writes nothing. Otherwise
it rereads every row of `earnings`, `source_accounts`, `account_rules` and
`node_sources` before it commits, and compares each row with the one from
before the delete, bit for bit. Only the closes of expired platforms may
differ, and they must be gone. Then the result must load. A report reads
only these rows of its own platform, so equal rows keep every kept report
unchanged through any day. Any other outcome rolls the whole pass back with
an error:

- `WouldChangeReport` names the table and the platform whose rows changed.
- `Incomplete` names an expired platform whose closes remain.
- `History` reports a close date that `load` rejects, found before any
  delete, or a result that does not load.

Nothing schedules retention yet. The job that runs it must report
`WouldChangeReport` and `Incomplete` to health.

### Accepted effects of expiry

Expiry removes an idle platform's closes, as 3.x purging does. We accept
these visible effects:

- The dashboard total no longer includes the platform's last balance.
- The 30-day chart changes when the cutoff falls inside it.
- Payout progress for the platform shows an unknown balance.
- The bell's "collected" flag turns false when every platform has expired.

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
