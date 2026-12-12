# Desktop earnings period replay

Compare the Rust period projection with CashPilot-Desktop
[#553](https://github.com/GeiserX/CashPilot-Desktop/pull/553) at
`968759f19db9b2c45f8f99561a05dea6d0df57ad`. From the Rust workspace, use
Python 3.11+, Go 1.26.12, a populated Cargo cache and a local checkout of
the pinned Desktop source on an offline runner.

```sh
cargo build --offline --locked -p cashpilot-desktop-periods-replay
python3 -IB compat/desktop-periods/check.py --source ../desktop-accounts-reference --candidate target/debug/cashpilot-desktop-periods-replay
```

The driver checks SHA-256 digests of the complete Go files before extracting
any executable code. It builds a private, standard-library-only Go module
using an overlay. The module includes the date window, balance maps,
carry-forward and delta functions, latest day, pool histories, percentages
and daily points from `app.go`'s `computeEarningsSummary`. It also includes
the original `store.DailyBalance` type and the exchange methods `ToUSD`,
`FromUSD` and `ToDisplay`. The driver disables downloads, workspace discovery,
toolchain switching and cgo.

Each process receives the same JSON fixture on stdin. The Go adapter supplies
a fixed UTC clock, display setting, synthetic rates and in-memory successful
readings. It models the inclusive lower bound and last insert per account,
platform and UTC day, retaining every pool observation in day and ID order.
The fixture identifies pool platforms and uses opaque labels. Rust passes
ordinary closes and separate pool histories directly to
`cashpilot_desktop_periods::project` and serializes its result.

The 13 cases check empty and sparse histories, leap day, year rollover,
both sides of the cutoff, dips, account separation, same-day pool switches
and returns, legacy openings, currency changes, missing prices and the
latest close beyond today. The driver spot-checks Go results and compares
all four numbers and all 30 ordered day labels and amounts exactly.
Multi-account sums use exactly representable gains to avoid Go map order
differences. One single-account case distinguishes conversion before
subtraction from conversion of the net gain.

This covers successful histories and period figures only. It excludes SQL
execution, failed readings, current holdings, active address selection,
payouts, collection, credentials, live rates, Wails and UI behavior.
