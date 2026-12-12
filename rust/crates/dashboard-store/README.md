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

- Prepare the server file with `cashpilot_store_server::migrate` in compatibility
  mode, then supply a connection or borrowed transaction. Prepare Desktop with
  `cashpilot_store_desktop::Store::open`. Opening and migrating are separate
  setup operations that can write. Keep the schema stable during a read.
- [Readings](../readings/README.md) validates and loads all daily closes from
  the server v21 or Desktop legacy earnings table. A malformed close or wrong
  schema fails the request even outside the inventory. A fresh [ledger](../earnings/README.md)
  replays them in loader order. The cutoff includes the whole UTC day containing
  `now`, so it cannot reconstruct a point within that day.
- Supply the full set of services to display and value. Slugs match exactly.
  Blank and duplicate slugs fail. Other platforms contribute nothing. Status
  comes from the caller. [Native rows](../dashboard/README.md) retain inventory
  order and missing balances. [Pricing](../pricing/README.md) values those same
  reports before bonuses. Use uppercase units and `None` for a missing refresh.
  The server can fall back to recorded prices. Desktop uses the display currency.
- **Account mapping remains unresolved.** Both loaders produce untagged streams.
  Multiple server sources retain independent history and the ledger selects one
  legacy holding per platform. Their account relationships are unknown. A table
  with `account_id` returns `Error::Readings(UnsupportedSchema)`. Tagged storage
  and confirmed mappings need adapter support before they can be replayed.

There is no transport, authorization, inventory discovery, quote refresh,
collection, file opening, schema change or persistent write in this function.
It does not implement the full server earnings endpoint, bonuses or payouts.

## Offline evidence

CashPilot c3c833f4 `app/main.py::api_earnings_summary` and
`tests/test_beads_batch_19.py`, `test_beads_batch_4.py` and `test_log_noise.py`
cover presence, fallback pricing and points. The shared summary distinguishes
a completely unpriced monetary balance with a null total. Desktop follows the
26eaf87a rules in the pricing and readings adapters.

The [integration tests](tests/dashboard.rs) seed temporary files through both
adapters, close them, reopen the server read-only and set Desktop query-only.
These synthetic cases correspond to the first and last tests. The JSON describes
test inputs for the typed API.

```json
{"now":1735689600,"inventory":["repocket","grass","packetstream"],"closes":[["repocket",1735689599,0,"USD"],["repocket",1735689600,6.25,"USD"],["grass",1735689600,420,"GRASS"]],"expected":{"total":6.25,"balances":[6.25,420,null],"unpricedPlatforms":[]}}
```
```json
{"now":1735689600,"inventory":["repocket","repocket"],"closes":[],"expectedError":"InvalidInventory"}
```

After workspace lockfile integration and dependency caching, run
`cargo test --locked --offline -p cashpilot-dashboard-store` on hosted CI.
