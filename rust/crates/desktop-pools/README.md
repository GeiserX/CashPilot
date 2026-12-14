# Desktop pool projections

This crate follows CashPilot Desktop #553 (`968759f1`). Pass successful
`cashpilot_readings::PoolRow` values for **one provider**, ordered by UTC
day and then ascending insert ID, as returned by `cashpilot_readings::load_pool`.
Days count from 1970-01-01 UTC. Keep all intraday rows. The caller chooses
the history window and supplies opaque hashes and display conversion.
These functions perform no I/O and derive no identifiers.

## Current balance

`active(rows, pool_hash)` borrows the last exact match across accounts.
An empty or unmatched hash returns `None`. The result borrows only from
`rows`. This follows `activePool` in `app.go`.

## Display gains

`period_delta(rows, from_day, to_day, to_display)` returns the sum across
all accounts for `(from_day, to_day]`. For example, pass yesterday and today
for today's gain. The callback takes a native balance and unit and returns
an optional display amount, as in `|v, unit| rates.to_display(v, unit, display)`.

Following `periodDelta` in `app.go` and `ListPoolBalances` in
`internal/store/store.go`, each account carries forward its last reading
on or before the lower bound. Without one, a tagged account opens at its
first reading in the window. Unassigned history skips its first period
in that case. Each hash change starts a new period, including a same-day
switch or a return to a previous hash. The conversion uses the opening
unit for both endpoints, falling back to the account's latest supplied
unit when the opening unit is empty. Each period contributes its positive
net change, or zero if either conversion fails.

## Income export

`income_steps(rows)` returns `Vec<cashpilot_earnings::Step>` in day and
closing ID order. Supply history through the export end, then filter steps
by closing day so earlier balances remain available. These steps can replace
the pool provider's `Report::steps` for export.

Following `ListIncomeDailyReadings` and `internal/incomeexport/incomeexport.go`,
the highest ID closes each UTC day per account and hash. A returning hash
picks up its own previous close. Each close advances the baseline, including
dips and currency changes. Only positive same-unit gains outside GRASS
produce steps. Units are trimmed and uppercased, with empty units treated
as USD. USD uses rate 1. Other units use the closing day's finite positive
USD quote alone. Missing quotes leave both USD fields absent and preserve
the native gain.

The regression cases in `tests/projections.rs` use synthetic in-memory rows.
