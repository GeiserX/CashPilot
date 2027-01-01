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
cumulative `earned` counters). Every consumer and export filters that
single allocation to its window; because allocation runs over the full
history, a payout recorded later can change an older month.

- A payout only matches a covering step `(since, day]` in the same currency
  whose remaining balance drop (`-(raw_delta + already assigned)`) is at
  least 75% of the payout.
- Each payout is allocated at most once per provider across all streams, so
  multiple accounts or sources never double-count one payout, and native
  and USD figures always credit the same account.
- Limits of the 75% drop rule:
  - Single account with payouts dated on the right step: the shown total is
    never above the real one.
  - Multiple accounts paid in the same step: greedy largest-first assignment
    can pair a payout with the wrong dropping account (for example, account A
    drops 29 with payouts 12 and 17 while account B drops 26 with payout 26,
    nothing earned, showing 3.00).
  - Payout dated late: it is normally not counted. When another drop of at
    least 75% of it falls on that date, it can be assigned there and even push
    another payout onto a different drop (for example, A falls 7 on day 4, B
    falls 11 on day 3 and 9 on day 4, with 11 dated day 4 and 7 dated day 5,
    showing 4.00 with nothing earned). Across all cases (multi-account or late
    dates), the extra gain is at most 25% of each assigned payout, not only of
    each late payout.
  - More than 25% of a payout earned inside its own step (including a small
    payout on a rising day, e.g. 0.30 paid on a 0.50 day): not counted, so
    the total is too low.
  - Unconfirmed, unrecorded, wrong-currency, and pre-retention payouts count
    as zero.
- Desktop `project_with_payouts` uses the same single-pass step sums for
  `today`, `month`, `prev_month`, and `daily` bars even without payouts, so
  `10 -> 20 -> 10` shows `10` earned for the month instead of `0` (matching
  the Server), while Go 2.x replay stays on `project` / `PeriodIndex::delta`.

## Integration

Previews bind the owner, selection, UTC day and provider revision. The
host handles authorization, durable decisions, retention and wire tokens.
Run `cargo test --locked -p cashpilot-earnings` from the Rust workspace.
The regression cases use synthetic in-memory data.
