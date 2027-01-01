# Account earnings

Use UTC days since 1970 and the trusted source assigned by the host.
Each account ID is local to a provider and source. Equal balances or
matching IDs across sources never establish a link.

## Server account mapping

Use `Ledger::account_mapping()` for the revised [server examples](https://github.com/GeiserX/CashPilot/blob/2391fbcf78073e44a4550a60c1a745b3553a98a5/tests/test_account_mapping.py).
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

## Confirmed payouts in earned steps

Confirmed payouts added with `Ledger::add_payout` are allocated once per
provider over the full history of all streams via `allocate_payouts` and
`balance_gain`, producing one gain per balance-difference step (never on
cumulative `earned` counters). Every consumer sums only the steps inside
its window:

- A payout only matches a covering step `(since, day]` in the same currency
  whose remaining delta (`raw_delta + already assigned`) is still negative.
- Each payout is allocated at most once per provider across all streams, so
  multiple accounts or sources never double-count one payout, and native
  and USD figures always credit the same account.
- Requiring a negative remaining delta stops late payout dates, duplicate
  entries (detected plus manual), and non-dropping balances from overstating
  income by a full payout. As an explicit trade-off, a payout smaller than
  that day's gain (where the balance still rises, e.g. 0.30 paid on a 0.50
  day) stays short because the stored readings cannot distinguish it from a
  wrong date. Unconfirmed, unrecorded, and pre-retention payouts stay zero.
- Desktop `project_with_payouts` uses the same single-pass step sums for
  `today`, `month`, `prev_month`, and `daily` bars even without payouts, so
  `10 -> 20 -> 10` shows `10` earned for the month instead of `0` (matching
  the Server), while Go 2.x replay stays on `project` / `PeriodIndex::delta`.

## Integration

Previews bind the owner, selection, UTC day and provider revision. The
host handles authorization, durable decisions, retention and wire tokens.
Run `cargo test --locked -p cashpilot-earnings` from the Rust workspace.
The regression cases use synthetic in-memory data.
