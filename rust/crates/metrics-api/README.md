# cashpilot-metrics-api

This crate renders the CashPilot `/metrics` page in the Prometheus text
format, the same way 3.x does.

## What it serves

- `routes()` serves `GET /metrics`. A request to `/metrics/` gets a redirect,
  as in 3.x.
- The route answers only when metrics are switched on. Otherwise it gives 404.
- The host decides access. It puts a `Caller` and a `Fixture` into the request
  extensions. The handler never reads a request header.
- `exposition(&snapshot)` renders a snapshot directly. Desktop uses it too.

## The 3.x families

The page has all 36 metric families of 3.x `app/metrics.py`, with the same
names, types and labels. The list is in `src/families.rs`.

- The `live` module holds the counters, histograms and the in-progress gauge
  for the life of the process. The server feeds them through the same hooks
  that 3.x calls (`app/metrics.py`).
- The gauges that 3.x reads from the database come from a fresh snapshot on
  each scrape.
- The host passes the clock. The crate never reads one.

## Tests

- **Golden test** (`tests/golden.rs`). It compares our output, byte for byte,
  with the `.prom` files that 3.x rendered for `tests/golden_inputs.json`.
  It also checks that all 36 families are present on an empty store. It runs
  in every `cargo test`.
- **HTTP encoder test** (`tests/hosted.rs`). The 4.0.7 collector with
  prometheus-client 0.26.0 reproduced both files byte for byte. This test
  sends both inputs through the router and checks the media type and body.
- `tests/routes.rs` covers the route: 404 when off, the redirect, 405 and 401.
