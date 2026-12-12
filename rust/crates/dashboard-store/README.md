# cashpilot-dashboard-store

`dashboard(database, inventory, rates, now) -> Result<Dashboard, Error>` is a
blocking read for synthetic server and Desktop SQLite files. The host supplies
a migrated handle, ordered service metadata, cached `Rates` and Unix seconds.
The result is the shared `cashpilot_dashboard::Dashboard` for JSON or local IPC.

Use `snapshot(database, inventory, rates, now) -> Result<Snapshot, Error>` when
you also need earnings history. It loads the ledger once and evaluates one
report per inventory slug. The same reports supply the native rows and the
valuation. `dashboard(...)` calls `snapshot(...)` and returns its `dashboard`
field, so callers that need both should call only `snapshot`.

- `dashboard` keeps the requested service order.
- `reports` is a `BTreeMap<String, cashpilot_earnings::Report>` keyed by exact
  slug. A requested service with no history has an empty report.
- `through` is the inclusive UTC day since the Unix epoch, computed as
  `now.div_euclid(86_400)`.
- On the server, `dashboard.daily` sums each report's daily `accrued_usd`
  over 30 UTC days ending at `through`. Account decisions, earlier baselines
  and recorded prices come from those reports. A priced comparison of zero
  counts. Days without gains show zero. With no priced comparisons in the
  window, no current total or an invalid sum, the chart stays empty.

The snapshot owns its results. Later closes or account decisions appear on
the next read and leave earlier snapshots unchanged. Both APIs apply the same
validation and return an error if the ledger cannot be restored.

```rust
use cashpilot_dashboard::{Dashboard, Status};
use cashpilot_dashboard_store::{Database, Error, Service, dashboard, snapshot};
use cashpilot_pricing::Rates;
use cashpilot_store_desktop::Store;
use rusqlite::Connection;

fn examples(db: &Connection, store: &Store, rates: &Rates, now: i64)
    -> Result<(Dashboard, Dashboard), Error>
{
    let inventory = [Service {
        slug: "repocket", name: "Repocket", status: Status::Running,
    }];
    let server = Database::Server {
        db, fiat_updated: Some(now), crypto_updated: Some(now),
    };
    let desktop = Database::Desktop { store, display: "USD", updated: Some(now) };
    let view = snapshot(server, &inventory, rates, now)?;
    let _accrued = view.reports["repocket"].total.accrued_usd;
    Ok((view.dashboard, dashboard(desktop, &inventory, rates, now)?))
}
```

## Read boundary

- Supply a server connection or borrowed transaction. `Database::Server` reads
  `PRAGMA main.user_version` to choose the loader. For a synthetic v21 file,
  run `cashpilot_store_server::migrate` in compatibility mode during setup.
  To opt into v22, explicitly call [`cashpilot_account_schema::upgrade`](../account-schema/README.md)
  on a private v21 copy. Reopen v22 directly with SQLite. The v21 migrator
  cannot open it for migration. Prepare baseline Desktop files with
  `cashpilot_store_desktop::Store::open`. For Desktop #553 (`968759f1`),
  open and reopen a private copy with `Store::open_with_accounts`.
  Keep the schema stable during a read.
- Server v21 and Desktop use [readings](../readings/README.md) to replay
  daily closes in loader order. Untagged server sources retain independent
  histories and contribute one legacy holding per platform.
- Desktop keeps a separate gain baseline for each local UUID and for
  unassigned closes. Equal balances never link accounts. Following
  `app.go::computeEarningsSummary`, once a platform has a successful tagged
  close by the requested UTC day, only identified accounts contribute to
  its current holdings. Even a later unassigned close stays historical.
  The dashboard retires that unassigned stream only in its in-memory view
  for the requested day. Earlier queries still see the legacy balance.
- Server v22 uses [account history](../account-history/README.md) to restore
  closes, registrations, retirement and persisted rules in one read snapshot.
  Identical local IDs on different sources stay separate until a rule links
  them. Empty IDs retain legacy behavior. The [ledger](../earnings/README.md)
  applies rules through the whole UTC day containing `now` on each read.
- Unsupported versions, a tagged v21 earnings table, missing v22 history tables
  or registrations, and invalid closes fail the read, even outside the inventory.
  A failed v22 load never retries as v21. Errors use the existing `Readings`
  and `Ledger` variants. The dashboard does not repair or upgrade the file.
- Supply the full set of services to display and value. Slugs match exactly.
  Blank and duplicate slugs fail. Other platforms contribute nothing. Status
  comes from the caller. [Native rows](../dashboard/README.md) retain inventory
  order, with one row per current currency and a null balance and currency
  for an absent holding. [Pricing](../pricing/README.md) values those same
  reports before bonuses. Use uppercase units and `None` for a missing refresh.
  When a quote is missing, the server uses each selected close's own recorded
  price. Unpriced holdings remain visible in native units and the summary
  flags the platform. Desktop uses the display currency.

There is no transport, authorization, inventory discovery, quote refresh,
collection, file opening, schema change or persistent write in this function.
It does not implement the full server earnings endpoint, bonuses or payouts.

## Offline evidence

CashPilot c3c833f4 `app/main.py::api_earnings_summary` and
`tests/test_beads_batch_19.py`, `test_beads_batch_4.py` and `test_log_noise.py`
cover presence, fallback pricing and points. The shared summary distinguishes
a completely unpriced monetary balance with a null total.

Desktop follows the existing pricing policy and the daily account cases in
`account_history_test.go` at #553. This adapter uses all retained history
through the requested UTC day. Go limits its summary to a recent window.
The shared dashboard aggregates holdings by native unit and exposes no
account IDs or per-account breakdown. Go selects the active pool address
using local settings. The generic snapshot has no address selection, so a requested
pool with tagged closes returns `UnsupportedPool` instead of adding every
address. The raw loader still returns the closes. Legacy pool reads retain
the existing daily view and cannot establish the active address.

For a Desktop dashboard with pools, use `desktop_holdings` and a map
of service slugs to the host's resolved selectors. The active balance uses
the last matching successful observation through the supplied UTC day.
Missing selectors and unknown addresses produce an unavailable row.
The ordinary services and pool matches share one SQLite read transaction.
A caller's existing transaction stays open. For income exports, supply
all observations to `cashpilot_desktop_pools::income_steps`. The active
holding alone cannot reconstruct a previous address period.

`desktop_overview(store, display, updated, active_hashes, inventory, rates, now)`
takes the same arguments as `desktop_holdings` and returns
`Result<DesktopOverview, DesktopOverviewError>`. Its `dashboard` and
[`periods`](../desktop-periods/README.md) share one transaction, one daily
load and one intraday load per requested pool. A caller's transaction stays
open. Both results cover only the inventory. Periods retain unassigned gains
and all pool address changes even when the active selector is unknown.
Holdings and daily points end on the UTC day containing `now`. Following
Desktop, the month ends at the latest retained observation, which can be
later in a file with future dates. Errors distinguish `Dashboard(Error)`
from `Periods(cashpilot_desktop_periods::Error)`.

For Desktop charts use `desktop_overview`. Its `dashboard.daily` copies the
30 labels and display-currency gains from `periods.daily` when the window
has a convertible observation, a known total and valid gains. An empty install
keeps its zero total and empty chart. Desktop `snapshot`, `dashboard` and
`desktop_holdings` keep their existing payloads with `daily` omitted.

The [integration tests](tests/dashboard.rs) use temporary files, read-only
server reopens and query-only Desktop reads. They compare the same legacy
dashboard before and after an explicit upgrade. Two tagged sources that each
close at 10, 11 and 12 USD show 24 USD held and 4 USD accrued. Linking both
from the start of history yields 12 USD held and 2 USD accrued after reopen.
The Desktop case writes two local IDs through `write_desktop`, reopens in
account mode and checks 24 USD held and 4 USD accrued despite a 99 USD
unassigned balance. When one account drops to zero and the other rises to
13 USD, that day earns 1 USD. The tests compare dashboard holdings with
snapshot reports, check accruals and verify that a later write on either
host leaves the earlier snapshot unchanged.

These JSON examples describe synthetic inputs for the typed API.

```json
{"now":1735689600,"inventory":["repocket","grass","packetstream"],"closes":[["repocket",1735689599,0,"USD"],["repocket",1735689600,6.25,"USD"],["grass",1735689600,420,"GRASS"]],"expected":{"total":6.25,"balances":[6.25,420,null],"unpricedPlatforms":[]}}
```
```json
{"now":1735689600,"inventory":["repocket","repocket"],"closes":[],"expectedError":"InvalidInventory"}
```

After workspace lockfile integration and dependency caching, run
`cargo test --locked --offline -p cashpilot-dashboard-store` on hosted CI.
