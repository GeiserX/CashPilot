# Account earnings

Use UTC days since 1970 and the trusted source assigned by the host.
Each account ID is local to a provider and source. Equal balances or
matching IDs across sources never establish a link.

## Server account mapping

Use `Ledger::account_mapping()` for the revised [server examples](https://github.com/GeiserX/CashPilot/blob/49bbadf50d295894797844cd0e37ea1b253a7355/tests/test_account_mapping.py).
Loading a server snapshot with `restore_rules` also selects this behavior,
even with an empty rule list. Replay closes in ascending database ID order
within each day. An update keeps the original row's position.

- The highest row ID wins a legacy balance tie. Legacy gains remain
  independent per source. Explicitly linked accounts prefer the server
  on equal dates, then a cumulative counter.
- `Scope::Future` begins the next UTC day. A split inherits the last group
  winner strictly before the rule starts. If 10 wins over 9 and the two
  branches later report 30 and 12, their gains are 20 and 2. Retention
  must keep that 10 even if the continuing group has a newer close.
- `Report::previous` sums comparable opening balances. `Report::delta`
  sums signed changes per currency. Initial holdings and currency changes
  contribute zero. A missing quote interrupts USD accrual but preserves
  native steps. Previews exclude GRASS points from price warnings.
- `Report::account_count` counts current logical winners across currencies,
  including zeros. `Report::largest` keeps payout thresholds tied to one
  account. `Report::latest` filters by currency after selecting winners.

For compatibility, `Ledger::default()` without a restored snapshot keeps
same-series previous balances and point warnings on reports. Both modes
keep the highest row ID on a legacy tie and use the split boundary for gains.

## Integration

Previews bind the owner, selection, UTC day and provider revision. The
host handles authorization, durable decisions, retention and wire tokens.
Run `cargo test --locked -p cashpilot-earnings` from the Rust workspace.
The regression cases use synthetic in-memory data.
