# Earnings query replay

Use a disposable hosted Ubuntu runner with Python 3.13 and stable Rust. Give
the job read-only access to trusted checkouts, disable persisted credentials
and supply no secrets. Place these checkouts inside the candidate root.

| Directory | Python reference | Role |
| --- | --- | --- |
| `reference/` | `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` | Legacy main, untagged sources |
| `history-reference/` | `2391fbcf78073e44a4550a60c1a745b3553a98a5` | Merged account mapping, including untagged sources |

The mapping checkout is shared with eligibility, upgrade, history, import,
owner decisions, earnings views and CSV comparisons. The early ledger runs
used `c6c757b`, then `49bbadf`. The merged reference retains both Python
regression files byte for byte. Before updating the checkout, review the Python changes,
the test and source digests, and the independently pinned upgrade and CSV
fixtures. The preflight checks the checkout and all eight source contracts
before the hosted comparisons. Keep the legacy reference fixed.

From the candidate's `rust/` directory, run the following commands. Both
pins have identical `pyproject.toml` and `uv.lock`. Each Python process loads
the application from its own checkout using the same frozen environment.

```sh
python3 -IB compat/earnings/verify_reference.py ../history-reference
python -m pip install --only-binary=:all: uv
uv sync --frozen --project ../reference --python 3.13 --no-install-project
cargo build --locked -p cashpilot-earnings-replay
../reference/.venv/bin/python -IB compat/earnings/check.py \
  --legacy ../reference --mapping ../history-reference \
  --candidate target/debug/cashpilot-earnings-replay
```

The checker accepts either reference alone for diagnosis. Report which
pins ran. It verifies each requested checkout root and HEAD, rejects tracked
changes to the app and dependency files, and rejects untracked, non-ignored
app files. A missing reference, failed subprocess, invariant violation or
unexpected difference exits nonzero. Record the candidate revision separately.

## Evidence

Each case sends identical JSON to a fresh Rust ledger and a Python process
with a temporary SQLite database. Both start with an empty environment.
The Python helper sets private data, home and fleet directories before imports,
limits SQLite opens to the fixture database and blocks network calls and
subprocess launches through an audit hook. Only setup needs package downloads.

- The Python helper runs `init_db`, `upsert_earnings` for the server and
  `upsert_earnings_many` for desktop imports. It reads raw closes and calls
  the actual dashboard, chart, per-platform accrual, latest balance,
  per-service, balance history, earnings history and export-step queries.
  It compares the two Python histories over the fixture window, then
  compares the common history to Rust. Projection uses `payouts.daily_rate`
  for the requested unit. A missing measured pair remains distinct from
  a measured zero. Preview totals and chart points use Python's zero default.
- Both pins cover a flat balance, a settlement with a rising lifetime counter,
  a late desktop close on the same date, duplicate untagged streams and a
  USD to XMR switch with a missing quote. Inputs fit five UTC days. A run
  crossing UTC midnight within a case fails and should be repeated.
- The provisional pin also exercises the actual `accounts`, `preview` and
  `apply` handlers. Compare the effective date, before and after figures
  and each changed day. Check read-only preview, refusal, a different owner,
  one successful approval, rejection of reuse and preservation of raw rows.
  Identified streams at 10, 11 and 12 must give balance 24 and gain 4,
  then 12 and 2 after historical consent. Repeated imports of an earlier
  day must leave 12 and 3. Other fixtures cover a pending future link,
  partial settlement overlap, a missing server day and linked XMR gains.
- Compare exact values. The samples use whole or quarter units, so dashboard
  rounding does not obscure differences. Compare export steps as a multiset
  of closing day, opening day, currency, native amount and closing quote.
  Random registry IDs and their tie ordering have no Rust equivalent.

## Legacy differences

The checker prints and verifies both values of each known difference in
`LEGACY_DIFFERENCES`. Either side changing fails the check. The legacy comparison
uses `Ledger::default()`. The mapped comparison uses
`Ledger::account_mapping()` and requires exact matches for every field. A successful
run establishes reproducibility for these fixtures. The legacy discrepancies remain.

- For mirrored untagged sources, legacy main sums both latest USD rows
  (24), returns six history rows and joins two latest rows to two previous
  rows. Rust selects a single balance (12), three history rows and one
  service row. Both still accrue 4 across the independent sources.
- After a late 2.25 desktop close alongside the server's 2, legacy main
  selects the last inserted row for latest balance, totals 4.25 on the
  dashboard and projects 1.125 per day. Rust keeps the server close and
  projects 1 in legacy mode. The service rows and history lengths differ
  too. In mapping mode the unassigned row with the highest ID wins.
  Both implementations select 2.25 and project 1.125 per day.
- Legacy main finds the latest USD date before considering the currency
  switch, retaining 50 on the dashboard. Rust selects the latest close
  first, leaving zero USD. The merged mapping pin has no exceptions.

The comparison covers one synthetic provider per case. It excludes HTTP
authorization, token expiry, concurrency, actual future-day rollover, CSV
formatting, real collectors and Rust persistence. The merged mapping pin is
independent of legacy main.


## Merged regression cases

From the merged `history-reference/` checkout, include the locked development
dependencies for pytest and its asyncio plugin.
The payout progress test uses Node.js to run the original rendering function.

```sh
uv sync --frozen --extra dev --python 3.13 --no-install-project
.venv/bin/python -B -m pytest -q @../rust/compat/earnings/regressions.txt
```

The six named tests produce seven results because the late split runs both
before and after retention. The balance snapshot file adds five cases. A late
Desktop reading wins an unassigned tie at 2.1. Preview leaves it unchanged.
Approval selects the server balance of 2 and retains a daily gain of 1.
The Rust counterparts live in the earnings, account history and payout API
integration tests. These checks supplement the strict differential replay.
