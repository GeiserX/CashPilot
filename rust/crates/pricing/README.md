# cashpilot-pricing

Pass the current reports, cached quotes and UTC clock to `Rates::summary`.
The result is a `cashpilot_dashboard::Summary` for the balance before signup
bonus adjustments. Use `NativeRow::from_report` on the same reports to retain
all native units, including points and unpriced tokens.

```rust
use std::collections::BTreeMap;
use cashpilot_earnings::Report;
use cashpilot_pricing::{Host, Rates};

let mut report = Report::default();
report.total.balances.insert("MYST".into(), 8.0);
let reports = BTreeMap::from([("example", &report)]);
let mut rates = Rates::default();
rates.crypto_usd.insert("MYST".into(), 0.25);
let host = Host::Desktop { display: "USD", updated: Some(9_000) };
let summary = rates.summary(&reports, host, 10_000);
assert_eq!(summary.total, Some(2.0));
```

Use uppercase codes. Fiat quotes express units per USD and crypto quotes
express USD per token. USD always has parity. Use Unix seconds for times
and translate a never-fetched sentinel to `None`. Exactly 1,800 seconds
after success a quote is still fresh. `Host::staleness(now).any()` reports
the worse clock. A stale cached quote remains usable for display.

## Host rules

- CashPilot `c3c833f4`, `app/exchange_rates.py`, `app/database.py` and
  `app/main.py::api_earnings_summary`. Fiat and crypto age independently.
  `Rates::from_usd` accepts fiat destinations. The server summary stays in
  USD and rounds the USD subtotal to cents, then rounds after each converted
  holding in platform and unit order. A cached price wins. Without one, the
  ledger adds up the recorded USD value of each current account separately.
  When a quote is missing, the known subtotal survives and the platform
  appears once in the omissions. This follows the provisional [account
  mapping change](https://github.com/GeiserX/CashPilot/blob/c6c757bf8739fd5522cbaec22af97a035f65c87a/app/database.py#L2277-L2285).
  Only imported summaries without ledger details use the optional per-unit
  price in `Host::Server::recorded_usd`. Supply an empty map if unavailable.
- Desktop `26eaf87a`, `internal/exchange/exchange.go` and
  `app.go::computeEarningsSummary`. Both tables share one refresh clock.
  `Rates::to_display` routes through USD even for matching units, allows
  crypto destinations and keeps full precision. Missing prices and a stale
  snapshot both set `rates_stale`. `Rates::fresh_usd_rate` rejects stale
  quotes for new records while preserving USD parity. Desktop treats an
  empty install as a known zero and omits the web-only `has_readings` flag.

## Shared dashboard behavior

For the server metrics at `2391fbc`, call `Rates::platform_usd(&report)`
once per platform. It adds each currency at full precision, using cached
prices first and the recorded USD subtotal when only some accounts have
quotes. A measured zero produces `Some(0.0)`. Points and entirely
unpriced holdings alone produce `None`. The dashboard keeps its separate
cent rounding rules.

Only `Report::total.balances` contributes. The ledger has already selected
current accounts and units. Earlier balances, accruals and historical price
gaps cannot change the result. Callers select the reporting window and
applicable accounts before valuation. The old server SQL can pick up a
superseded USD balance after a unit change. Using current reports avoids
that double count.

A web install with no current readings returns `NoReadings`. GRASS counts
as a native reading and never as missing money. If every monetary holding
lacks coverage, the shared summary sets `total = None` and
`total_known = Some(false)`. Both old hosts used a numeric zero placeholder.
A priced zero alongside an omission stays a known partial zero. Omitted
platforms appear once in sorted order.

Two safeguards extend the server response. Both hosts reject nonpositive
and nonfinite quotes, including malformed crypto cache entries accepted
by the old Python helper. The shared server summary marks a used stale
quote or a recorded fallback as stale. The old server exposes source age
separately and has no summary flag for fallback use. Neither host prices
points even if supplied a spurious quote.

## Verification

Five conversions in both directions and eight dashboard cases cover stored rates, rounding, missing rates and empty holdings.
The offline fixture was recorded with the 4.0.7 functions at `93dda27bb` and
checked against the earlier `c3c833f4` reference.

From the Rust workspace run `cargo test --locked -p cashpilot-pricing`.
