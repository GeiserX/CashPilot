# CashPilot income download fixture

`cashpilot-income-api` replays `GET /api/earnings/income.csv` from
CashPilot `c3c833f4` in a standalone Axum 0.8 router. It uses the earnings and
income-export interfaces at `07fa3c2f`. Use disposable, invented inputs only.

## In-process API

`Fixture::new(today: cashpilot_earnings::Day)` creates an empty snapshot.
Supply a valid UTC day since 1970-01-01 with `cashpilot_income_export::parse_day`.
The constructor for the router is

```rust
pub fn routes(
    fixture: Fixture,
    audit: impl Fn(AuditEvent) -> Result<(), AuditUnavailable> + Send + Sync + 'static,
) -> axum::Router
```

This example exercises the empty download in an async Tower test.

```rust
use axum::{body::Body, http::Request};
use cashpilot_income_api::{Caller, Fixture, routes};
use cashpilot_income_export::parse_day;
use tower::ServiceExt;

#[tokio::test]
async fn download() {
    let fixture = Fixture::new(parse_day("2026-01-15").unwrap());
    let app = routes(fixture, |event| {
        assert_eq!(event.target, "2026-01-15..2026-01-15");
        Ok(())
    });
    let request = Request::get("/api/earnings/income.csv")
        .extension(Caller::Owner { uid: 1, name: "owner" })
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
}
```

Populate these public fields before calling `routes`. The router shares one immutable snapshot across requests.

- `reports` holds one `(Service<'static>, Report)` per provider. Use
  `cashpilot_earnings::Ledger::report` through the fixed day with opening
  history intact. The exporter filters steps by closing date. The service
  supplies the category and pool flag.
- `payouts` holds `cashpilot_income_export::Payout<'static>` values with UTC
  timestamps. Only confirmed payouts enter the export. Use string literals
  for borrowed metadata in both collections.
- `fx` maps uppercase currency strings to `cashpilot_income_export::Rates`
  (local units per USD by UTC day). The selected series starts at the most
  recent quote on or before the first surviving record and runs through the
  effective end. The first record is determined before the Koinly basis split.
  USD and empty histories skip the lookup. A missing currency gives 400.
  An empty table, missing opening quote or nonpositive or nonfinite rate in
  the selected series gives 502.

## HTTP behavior

The harness supplies a trusted `Caller` request extension. Absence gives 401.
`Viewer`, `Writer`, `Reader` and `Fleet` give 403. `Owner { uid, name }` and
`Admin` (audit actor `api`, UID 0) may download. Access is checked before the
query. Other methods, including HEAD, give 405 with `Allow: GET`. A trailing
slash gives a 307 with a relative location preserving the query.

| Query field | When omitted | Accepted values |
| --- | --- | --- |
| `start` | All available history | Blank or inclusive UTC `YYYY-MM-DD` |
| `end` | Fixed today | Blank or inclusive UTC `YYYY-MM-DD` through today |
| `currency` | `USD` | Three uppercase ASCII letters |
| `format` | `cashpilot` | `cashpilot`, `koinly-cash`, `koinly-accrual` |

Query values use form decoding. Unknown keys are ignored and the last value
wins. Blank dates behave as omitted dates. Blank currency and format fail.
Validation checks format, start and end dates, future end, currency, reversed
range and finally the accrual window. Koinly cash contains payouts. Koinly
accrual expands to full months, excludes the current month and applies the
exporter's 400-day retention boundary. An empty accrual window gives 400.

Success returns UTF-8 CSV with CRLF endings, `Content-Type: text/csv; charset=utf-8`,
`Cache-Control: no-store` and an attachment named
`cashpilot-{name}-{start}_{end}-{currency}.csv`. The name is `income` or the
Koinly format. Without an explicit or expanded start, the first record supplies
the filename and audit start, falling back to the effective end for empty data.

The callback receives `income_export`, target `start..end`, outcome `exported`,
the actor and UID, and detail `currency` or `currency format`. It runs once
after a successful build, before headers, even for a header-only download.
Access, validation and FX failures return English JSON with a `detail` field
and skip audit. Returning `Err(AuditUnavailable)` gives plain-text 500 without
an attachment. Invalid dates in exported fixture records also give 500.

## Limits and hosted checks

There is no production mount, listener, credential verification, locale
middleware, persistent audit, SQLite cursor, live FX request or clock read.
The exporter computes all chunks in memory before the response. Axum emits
one body frame per chunk of up to 500 rows, with the header in the first.
This cannot exercise concurrent database changes or bounded-memory generation.

`tests/router.rs` maps the HTTP cases in `tests/test_income_export.py` to
Tower requests. It reuses the two pinned Koinly golden files under
`../income-export/tests/fixtures`. Run these on the hosted runner from the
integrated Rust workspace after its lockfile includes the new member.

```sh
cargo fmt -p cashpilot-income-api -- --check
cargo test --locked -p cashpilot-income-api
cargo clippy --locked -p cashpilot-income-api --all-targets -- -D warnings
```
