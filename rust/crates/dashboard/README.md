# cashpilot-dashboard

The host joins service names and statuses to the latest valid native readings,
then returns a `Dashboard` through local Tauri IPC or web JSON. Missing readings
use `None`. Omitted, null or blank units display as USD. The adapter does no
I/O, FX conversion, bonus adjustment or summation.

With the optional `view` feature, pass a host-loaded `cashpilot_i18n::Catalog`
and a priced summary to the shared component. The host selects the Leptos
rendering mode separately.

```rust
use cashpilot_dashboard::{Dashboard, NativeRow, Status, Summary, view};
use cashpilot_earnings::Report;
use cashpilot_i18n::Catalog;

fn props(report: &Report, summary: Summary, catalog: &Catalog<'_>)
    -> (cashpilot_ui::Snapshot, cashpilot_ui::Labels)
{
    let data = Dashboard {
        summary: Some(summary),
        services: NativeRow::from_report("Example", Status::Running, report),
        daily: vec![],
    };
    view::project(&data, catalog)
}
```

`from_report` keeps each current unit separate, including points. Accrued USD
and historical price gaps describe earnings over time. The host supplies
the current pre-bonus `total`, `displayCurrency`, `hasReadings`, `totalKnown`,
`ratesStale` and `unpricedPlatforms`. The shared wire format uses camelCase
and accepts snake_case summary fields.

Hosts can supply `Dashboard.daily` as a chronological list of `DailyPoint`
values such as `{"date":"Jan 02","amount":0.0}`. Omitted lists default to
empty and empty lists are omitted from JSON. Supply local date labels and
finite, nonnegative gains in the summary's display currency. The view keeps
host order and raw values, formats amounts like the headline and looks up
`dashboard.chart.title` with the fallback “Earned per day”. Known totals,
including partial and zero totals, can show measured zero gains. An unavailable
total, empty list, blank label or invalid gain hides the entire chart.

- Desktop `26eaf87a` needs `totalKnown: true` and a finite total. A stale rate
  or an omitted platform marks a known total partial, even at zero.
- CashPilot `c3c833f4` sends `has_readings` instead. False means empty history.
  With omissions, the legacy web response cannot distinguish a zero subtotal
  from a complete pricing outage. Supply `totalKnown: true` for a confirmed
  partial zero. Otherwise the adapter shows that ambiguous zero as unavailable.

After workspace lockfile integration, run both `cargo test --locked -p cashpilot-dashboard`
and `cargo test --locked -p cashpilot-dashboard --features view` in hosted CI.
The tests use synthetic data. Transport wiring and rendering belong to the hosts.
