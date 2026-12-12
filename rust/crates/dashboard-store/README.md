# cashpilot-dashboard-store

`dashboard(database, inventory, rates, now) -> Result<Dashboard, Error>` is a
blocking read for synthetic server and Desktop SQLite files. The host supplies
a migrated handle, ordered service metadata, cached `Rates` and Unix seconds.
The result is the shared `cashpilot_dashboard::Dashboard` for JSON or local IPC.

```rust
use cashpilot_dashboard::{Dashboard, Status};
use cashpilot_dashboard_store::{Database, Error, Service, dashboard};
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
    Ok((dashboard(server, &inventory, rates, now)?,
        dashboard(desktop, &inventory, rates, now)?))
}
```

## Read boundary

- Supply a server connection or borrowed transaction. `Database::Server` reads
  `PRAGMA main.user_version` to choose the loader. For a synthetic v21 file,
  run `cashpilot_store_server::migrate` in compatibility mode during setup.
  To opt into v22, explicitly call [`cashpilot_account_schema::upgrade`](../account-schema/README.md)
  on a private v21 copy. Reopen v22 directly with SQLite. The v21 migrator
  cannot open it for migration. Prepare Desktop with `cashpilot_store_desktop::Store::open`.
  Keep the schema stable during a read.
- Server v21 and Desktop use [readings](../readings/README.md) to replay
  daily closes in loader order. Untagged server sources retain independent
  histories and contribute one legacy holding per platform.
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
a completely unpriced monetary balance with a null total. Desktop follows the
26eaf87a rules in the pricing and readings adapters.

The [integration tests](tests/dashboard.rs) use temporary files, read-only
server reopens and query-only Desktop reads. They compare the same legacy
dashboard before and after an explicit upgrade. Two tagged sources that each
close at 10, 11 and 12 USD show 24 USD held and 4 USD accrued. Linking both
from the start of history yields 12 USD held and 2 USD accrued after reopen.
The dashboard exposes holdings. The tests verify accruals on the restored ledger.

These JSON examples describe synthetic inputs for the typed API.

```json
{"now":1735689600,"inventory":["repocket","grass","packetstream"],"closes":[["repocket",1735689599,0,"USD"],["repocket",1735689600,6.25,"USD"],["grass",1735689600,420,"GRASS"]],"expected":{"total":6.25,"balances":[6.25,420,null],"unpricedPlatforms":[]}}
```
```json
{"now":1735689600,"inventory":["repocket","repocket"],"closes":[],"expectedError":"InvalidInventory"}
```

After workspace lockfile integration and dependency caching, run
`cargo test --locked --offline -p cashpilot-dashboard-store` on hosted CI.
