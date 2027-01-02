# CashPilot payout rules

This crate takes catalog values, readings, quotes and a calendar date as inputs.
It has no storage, clock, exchange client or provider integration.

- The pinned server rules come from CashPilot `c3c833f4` in `app/payouts.py`.
  Pass a missing cashout section as `None`, an unknown minimum as
  `min_amount: None` and a documented zero as `Some(0.0)`. Normalize malformed
  catalog numbers to missing before calling. A missing balance stays unknown.
  Use `daily_rate` and `project` for one ordered balance series. The UI renders
  message keys and arguments, including the provider notes for an uncertain tier.
- Supply comparable readings for one account and currency to `detect`.
  A probable payout is a question. Only a confirmed ledger entry counts toward
  lifetime earnings. Comparing account identity, suppressing duplicates, clearing
  recovered questions and recording confirmations remain adapter responsibilities.
- The Desktop rules come from CashPilot-Desktop `26eaf87a` in `payouts.go`,
  `app.go` and `internal/store/payouts.go`. Use the current account's latest
  successful currency and fresh quotes for manual entries. Keep `Entry.paid_on`
  as a calendar date. The server storage boundary alone maps a specified date
  to noon and uses insertion time for an omitted server date. A Desktop ledger
  row does not establish eligibility for a lower tier.
- The separate account mapping cases in `tests/account_mapping.rs` use
  `project_report`. The threshold applies to the largest individual holding
  in the requested unit. The rate comes from the report's provider-wide native
  steps. Use the combined balance for lifetime earnings. The pinned Python
  implementation has no account mapping oracle.
- For the revised server progress card at `2391fbc`, use
  `Progress::from_report(&report, today - 30)` and `Progress::project`.
  The card shows the combined holding. With multiple current accounts and
  recent history, only the largest balance counts toward the minimum and
  no pooled daily rate supplies an estimate. Without recent history the
  server supplies neither a currency nor an individual maximum.

## Verification

Eighteen input and output pairs cover payout eligibility, thresholds, drops, projections, summaries and lifetime earnings.
The offline fixture was recorded with the 4.0.7 functions at `93dda27bb` and
checked against the earlier `c3c833f4` reference.

From the Rust workspace run `cargo test --locked -p cashpilot-payouts`.
