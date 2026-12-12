# Net earnings from synthetic observations

This crate models CashPilot server `c3c833f4` in process. It opens no listener,
reads no database or hardware and makes no worker, provider or FX requests.

## Entry points

- `Snapshot::summarise(days: i64) -> Report` calculates the USD response.
  `Report` and its `Row` values implement Serde serialization.
- `estimate_watts(cpu_percent, host_tdp_watts, container_count)` and
  `energy_cost(watts, hours, price_per_kwh)` expose the power arithmetic.
- `demo_router(provider)` returns an Axum router for Tower `oneshot` requests.
  The nonblocking `Fn(i64) -> Option<Snapshot>` receives the normalized window
  once per authorized GET. A missing snapshot produces a demo-specific 503.
  Use `request.extensions_mut().insert(Caller::Viewer)` in the test harness.
  Viewer, Writer and Owner can read. Reader and Fleet receive 403. A missing
  extension receives 401. Headers never supply a role.

`GET /api/earnings/net` defaults to 30 days and clamps nonpositive days to one.
The last decoded `days` wins. Invalid integers produce a 422 detail array
before the role check. A trailing slash redirects with 307, preserving the
query. Other methods, including HEAD, receive 405 on the canonical path.

## Supplying a window

Pass the USD gains for that exact window in `Snapshot::earned`, keyed by slug.
The caller computes deltas and prices them. `Earning::usd = None` means unknown.
A priced zero sets `usd = Some(0.0)` and `measured = true`. The Python ledger
also emits zero for a baseline without a priced delta. With `measured = false`
that placeholder survives on ordinary services, becomes null on accrued and
device-powered services, and never yields a break-even price. Running miners
without ledger entries follow the sorted earnings rows in slug order.

Supply synthetic text settings in `config` and cached quotes in `rates`.
The tariff uses `power_price_per_kwh`, falling back to
`electricity_price_per_kwh` for a missing or empty setting. The currency
defaults to EUR. Fiat quotes are units per USD, crypto quotes USD per unit.
Missing FX and an absent or nonpositive tariff suppress cost and net.
Gross and cost totals each include all known amounts. Net sums only pairs
with both amounts known. Totals and loss flags use values before rounding.

- `inventory = None` indicates a worker or metadata read failure.
  `Some(Inventory::default())` represents a successful empty read.
  Supply decoded worker metadata. Containers use `slug` with a legacy
  `service` fallback. Every named running copy shares its worker's idle
  floor. A stopped copy still counts as deployed.
- `worker_<client_id>_watts` takes precedence over legacy row-ID watts,
  worker TDP, `power_host_tdp_watts` and the 65 W default. Only a positive
  entered draw caps the combined shares on that worker. The unmetered
  override uses `worker_<client_id>_unmetered` with the ID as key only
  when the client ID is empty. Otherwise the worker's metering flag applies.
- `Service` distinguishes mining facts, mining category, GPU requirement,
  pool accrual and external deployment. GPU and external mining device
  estimates use `power_device_<slug>_watts` from 1 W upwards. An entered
  draw can survive an inventory outage. CPU estimates become attributable
  at 5 W. Measured gross permits break-even even without a tariff.
- The reference skips unread CPU shares for ordinary metered containers.
  A lone unread ordinary copy can therefore yield zero watts. Missing CPU
  on a metered CPU miner or alongside an unmetered copy makes cost unknown.
  Fixed-price copies alone contribute zero watts.

## Limits

The fixture boundary excludes production authentication, localization,
catalog loading, persistence, middleware and proxy behavior. Use positive
worker IDs, finite and bounded readings, uppercase currency codes and valid
quotes. The shared pricing crate rejects invalid quotes and points.
Query parsing covers signed decimal integers with optional separators and
zero fractions within signed 64-bit magnitude. Exotic Python coercions
and arbitrary-precision inputs are outside this adapter. Floating-point
sums across workers and capped shares can differ in the last bits because
Rust traverses sorted keys and Python uses insertion order and compensated
summation.

## Linux CI

Run from the integrated Rust workspace with an updated lockfile, cached
dependencies, Python 3.13 as `python3`, Ruff and a separate clean server
checkout at `../../server` pinned to `c3c833f4`.

```sh
cargo fmt --check -p cashpilot-net-earnings
ruff format --check --no-cache crates/net-earnings/tests/reference.py
ruff check --no-cache crates/net-earnings/tests/reference.py
cargo clippy --locked --offline -p cashpilot-net-earnings --all-targets -- -D warnings
cargo test --locked --offline -p cashpilot-net-earnings
CASHPILOT_SERVER_REFERENCE="$(realpath ../../server)" \
  cargo test --locked --offline -p cashpilot-net-earnings --test hosted -- --ignored --exact compare_pinned_server
```

The ignored differential checks source hashes and compiles selected Python
functions and constants without app startup. Synthetic inputs replace the
ledger, inventory, catalog and rates. It compares each full successful Tower
JSON response with the Python handler. Router tests cover access and errors.
