# cashpilot-application-replay

`cashpilot_application_replay::routes()` returns a fresh synthetic server
`Result<axum::Router, Box<dyn std::error::Error + Send + Sync>>`. Drive it with
Tower in process. Never mount it on a listener or supply real data.

The [server application](../server-application/README.md) provides 155 pinned
operations with `control`, `settings`, `metadata`, `policies` and `presentation`
enabled. This includes pricing through the readings group at
`GET /api/exchange-rates`. The [composition](src/lib.rs) adds 22 operations.

| Adapter | Operations | Fixture |
| --- | ---: | --- |
| earnings-api | 4 | Empty snapshot for summary, daily, breakdown and history |
| net-earnings | 1 | Empty trailing window with no inventory observation |
| income-api | 1 | Empty ledger and a successful, discarded audit event |
| payout-api | 6 | Empty SQLite ledger and service map |
| reading-health | 2 | Read-only SQLite scores and flatlines |
| notification-api | 3 | Empty SQLite settings and alerts, no delivery |
| preferences-api | 3 | Mode and an empty SQLite preferences store |
| heartbeat-api | 1 | Local registry starting at ID 1 with no earnings observations |
| health | 1 | Fixed healthy scheduler and database observations |

The added clocks use 2025-01-01 UTC and the collection interval is five
minutes. Only an empty schema passes through temporary files for migration.
The adapters keep separate in-memory stores. Router clones share state and
a new call starts over. The catalog and page adapters need the checkout's
shipped services, translations and themes as described in the server
application README. Missing assets can cause a panic.

No identity is supplied by default. The server application keeps its
`Caller` and `Observations` extensions. The added adapters keep their own
request extension types and access rules, including the unguarded synthetic
earnings views. No credentials, secrets, accounts or sessions are created
or managed. The replay runs no network requests, workers or host probes.
The income, notification and health routers drop their standalone fallbacks
when merged, so their fallback-only trailing slash redirects are absent.

## Dispatch checks

[Inventory tests](tests/inventory.rs) read the [pinned method and path
pairs](../../compat/http/routes.jsonl) and send empty requests through
Tower. They check 177 unique server operations and independently check 45
worker operations against [worker-api](../worker-api/src/lib.rs). The
worker router stays separate because paths such as `/api/health` overlap.

Each response must come from the expected Axum `MatchedPath`, including
the two wildcard asset routes. An unregistered path, a wrong template, a
405 or a server error fails the check. A matched 404 can be intentional,
as with disabled metrics. The worker check expects 200 on public paths
and 401 at the remaining access guards. Failures list the affected pairs.
[Fixture tests](tests/fixtures.rs) also exercise successful reads and the
lifetime of heartbeat registrations.

The inventory checks dispatch only. They do not establish payload parity,
successful privileged operations or an exact count of unpinned aliases.
After workspace lockfile integration, run the following from the Rust root.

```sh
cargo test --locked --offline -p cashpilot-application-replay
```
