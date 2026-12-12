# Account earnings

The ledger takes daily observations from trusted adapters. Supply UTC days
since 1970 and the source assigned by the host. Keep the source and provider
alongside any account ID. Two installations may send identical IDs or
identical balances without sharing an account.

## What is covered

- The original CashPilot snapshot is `c3c833f4`. Legacy rows carry no ID.
  Keep them intact and replay them in database ID order within each day.
  The ledger counts legacy gains per source and shows one current legacy
  balance per provider until an owner links streams. On a same-day tie,
  the last imported balance wins. An explicit link gives server readings
  priority within that account.
- The mapping examples follow the [server tests](https://github.com/GeiserX/CashPilot/blob/2391fbcf78073e44a4550a60c1a745b3553a98a5/tests/test_account_mapping.py).
  Two identified streams reading 10, 11 and 12 show a combined balance of
  24 and gains of 4. After the owner confirms a historical link the balance
  is 12 and gains are 2. The six raw closes remain available.
- `Scope::Future` takes effect the next UTC day. A preview belongs to the
  owner, selection, day and provider revision that created it. Applying it
  once invalidates concurrent previews. A single selected stream can split
  from an existing group. Its opening balance comes from the last group
  reading before the split, even if that stream reports several days late.
- `Report::latest` filters on currency after selecting a current close.
  `Report::largest` keeps a payout threshold tied to an individual account.
  `Report::steps` contains positive native gains for export. Unpriced
  holdings and a measured zero have distinct representations.

## Integration limits

Run `cargo test --locked -p cashpilot-earnings` from the Rust workspace.
The account and balance cases are in-memory regression tests. The legacy
SQLite adapters cannot yet persist tagged accounts. The host must generate
IDs, authorize the owner, persist the accepted mapping atomically, and
supply preview tokens for HTTP or IPC. Recheck these examples against the
final mapping implementation before cutover.
