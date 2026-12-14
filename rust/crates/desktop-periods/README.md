# Desktop earnings periods

`cashpilot_desktop_periods::project(rows, pools, today, rates, display)` reproduces
the period figures in CashPilot Desktop #553 (`968759f1`, `computeEarningsSummary`).
It takes one installation's successful non-pool daily closes in day order and
all successful pool observations in (UTC day, insert ID) order per platform.
Keep pool platforms exclusively in `pools`. Days count from 1970-01-01 UTC.
The caller supplies current rates and an uppercase display unit (empty means USD).

The inclusive cutoff is seven days before the day preceding the previous
calendar month. Each platform and account carries its last close forward.
Matching currencies earn the positive difference between converted balances.
Missing baselines or prices contribute zero. Pool observations go through
`cashpilot_desktop_pools::PeriodIndex` to retain intraday openings and switches.

`Periods` includes 30 daily points ending today, today's gain and the current
month's net gain through the latest retained reading. Percentage changes compare
with yesterday and the full previous month, returning zero for a zero denominator.
`Error::InvalidWindow` indicates an unrepresentable calendar window.
