# Offline earnings API

`cashpilot_earnings_api::demo_router(provider, clock) -> axum::Router` builds
a standalone, unauthenticated router for disposable synthetic data. Keep it
out of production. The crate starts no listener and reads no files, network,
credentials, databases or system clock.

Prepare immutable snapshots outside the request path. The provider returns
`Option<Arc<Snapshot>>` and the clock returns UTC Unix seconds as `i64`. Both
are synchronous, nonblocking, thread-safe callbacks. A valid GET observes
the provider once and samples the clock once if a snapshot is available.

```rust
use cashpilot_earnings::{Reading, Stream};
use cashpilot_earnings_api::{Context, Snapshot, demo_router};
use std::sync::Arc;

let rows = [(Stream::new("example", "server", None).unwrap(), Reading {
    day: 1, balance: 6.25, currency: "USD".into(),
    earned: None, fx_rate_usd: None,
})];
let context = Context {
    active_services: Some(0), payouts: Some(&[]), ..Default::default()
};
let snapshot = Arc::new(Snapshot::new(&rows, context).unwrap());
let app = demo_router(move || Some(snapshot.clone()), || 86_400);
```

## Revised account mapping

For CashPilot `2391fbc`, use `Snapshot::from_mapped_ledger` with a
`Ledger::account_mapping()` ledger or `Snapshot::from_mapped_reports`
with its saved reports. The breakdown sums signed changes only for
comparable accounts and supplies the largest balance in
`cashout.projection_balance`. The headline still adds all current accounts.
With partial prices, the difference between the known subtotal and its
prorated adjusted value counts toward `total_bonus`. This also removes the
priced share of the bonus from lifetime earnings.

## Earlier v22 snapshots at `254ec12`

`Snapshot::from_ledger(&ledger, &["node", "pool"], through, context)`
preserves the earlier response format for callers using the original
account rules. For the revised calculations use the mapped constructors
above. Supply an inclusive UTC day since 1970-01-01 in years
1–9999. The router still samples its clock, but the supplied day anchors
today, the calendar month, chart and history windows for this snapshot.
Rebuild it for a new day or after a ledger or context change.

When a host also needs the dashboard or a CSV, use
`Snapshot::from_reports(&saved.reports, saved.through, context)` with a
single `cashpilot_dashboard_store::snapshot` result. This borrows the
reports, leaving them available for export after the HTTP views have
been built. Later writes do not change the snapshot. Refresh all outputs
together after approval or a change of inventory, pricing context or UTC day.

The ledger constructor requests one `Ledger::report` per unique platform in
sorted order. Unknown platforms contribute no rows. The caller supplies the
complete platform selection, the ledger with any approved account rules
and retirements already applied, and matching context. The snapshot does
not retain the ledger or execute account decisions. A cutoff excludes
later readings. It cannot undo retirements or approvals already applied
to the supplied ledger.

- Summary and breakdown use one current row per platform and currency.
  The latest date comes from current accounts only. The breakdown shows
  their summed balance and signed change within the same account series
  and unit. On a link or split, a new series starts with zero previous
  balance for this trend. Accruals still carry the prior winning close.
  Only the largest individual balance can satisfy a cashout minimum.
- Apply the signup offset once per current platform and currency. Cached
  prices take precedence. With complete recorded coverage, the fallback
  rate is weighted by balance. With partial coverage, include the known
  USD subtotal, prorate the adjusted balance, and flag the platform once.
  With complete coverage and zero balance, use the maximum recorded
  quote to price a separate nonzero bonus, following the v22 query.
- Daily and summary gains use the same recorded USD accruals. History
  groups observed balances by date, platform and currency, including
  retired accounts. Every v22 period caps the newest rows at 50,000.
  Currency breaks ties within a platform and day. SQLite leaves that
  tie unspecified. Construction materializes history before truncation.

The v22 Tower fixtures in `tests/routes.rs` cover two distinct accounts
with a combined balance of 24 and monthly gains of 4, then 12 and 2 after
owner confirmation. They also exercise missing quotes and retirement.

## Legacy snapshot contract

The oracle for `Snapshot::new` is CashPilot `c3c833f4`,
`app/main.py` lines 11198–11426,
`_validation_error_handler`, `_to_usd_with_stored` and `app/database.py`
lines 2229–2293 and 2353–2593. The Tower cases in `tests/routes.rs` name
the matching Python tests. They run against in-memory Rust fixtures.

| GET path | Behavior |
| --- | --- |
| `/api/earnings/summary` | Legacy numeric totals, UTC today and month, change from yesterday's unrounded gain, null month change, presence and latest date, worker count, signup offsets, omitted platforms, payouts and lifetime earnings. |
| `/api/earnings/daily` | Default seven days, inclusive range 1–365. Exactly that many UTC days ending today, oldest first, with zero-filled gaps and English labels such as `Jan 01`. |
| `/api/earnings/breakdown` | Raw balance descending, signed previous-date delta, twelve decimal places of native precision, clamped adjusted balance and nested cashout data. Eligibility uses the raw balance. |
| `/api/earnings/history` | Default `week`. Include the cutoff date 7, 30 or 365 days ago for `week`, `month` or `year`. Only `all` caps the result at 50,000. Sort by date descending then platform ascending and omit source, counter and FX. |

`cashpilot-earnings` supplies per-source gains for both chart and cards.
The opening reading contributes no gain. A currency change or missing price
breaks the baseline. A pair of counters survives a settlement. Price the
clamped native gain at the recorded closing rate. Current holdings instead
use `cashpilot-pricing` cached rates, then positive finite recorded rates.
Unpriced GRASS points do not count as an omission. Round the USD subtotal
and then each converted holding in platform order.

The old SQL has three different selections. Gross USD includes every row
on each platform's last USD day, even after switching units. Adjustments and
non-USD additions use just the greatest ID on the latest day. Breakdown
pairs every latest row with every row on the previous observed date. These
quirks can produce duplicate rows or different gross and adjusted totals.
The legacy month and history queries have no upper date cutoff.

Unknown query keys are ignored and the last scalar wins. Out-of-range
integer days and invalid periods return English 400 detail strings.
Malformed days use a 422 detail array with the decoded input. Non-GET
methods including HEAD return 405 with `Allow: GET`. A single trailing
slash redirects with 307 and keeps the query. A missing snapshot or an
unsupported legacy clock date returns a demo-specific 503. Other paths
retain the enclosing router's fallback.

## Inputs and limits

- For `Snapshot::new`, pass one untagged daily close per platform and source
  in ascending database ID order within ties. Use uppercase currency codes, UTC days since 1970,
  finite balances and counters, and years 1–9999. Duplicate closes, account
  IDs and invalid readings or dates fail snapshot construction. There is
  no ingestion, account mapping or persistent state.
- Supply synthetic quotes, active worker count, catalog names, translated
  notes, unmodified URLs, signup bonus strings and current-account payout
  tiers. `cashpilot-payouts` handles eligibility and lifetime arithmetic.
  The caller resolves tiers and replaces overlapping confirmations with net
  node settlements before construction. A missing worker or payout read is
  null. Use `Some(&[])` for a successful empty payout read.
- This covers English responses for already authorized callers. There is
  no authentication, locale selection, proxy integration, OpenAPI or
  production mount. Query parsing covers ordinary signed decimal integers,
  separators and zero fractions. Exotic Pydantic coercions and exact
  floating-point summation order across SQLite versions are unverified.
  The legacy date-index scan returns same-day history ties for one
  platform in descending row ID order. The breakdown join visits prior
  balances in ascending order. Both depend on the SQLite query plan.
  Use bounded fixtures because the legacy breakdown join can expand
  quadratically with source count.

## Hosted verification

From the integrated Rust workspace on a hosted runner with a refreshed
workspace lockfile and cached dependencies, run

```sh
cargo fmt --check -p cashpilot-earnings-api
cargo test --locked --offline -p cashpilot-earnings-api
cargo clippy --locked --offline -p cashpilot-earnings-api --all-targets -- -D warnings
```
