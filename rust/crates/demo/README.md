# cashpilot-demo

Axum calls `server_dashboard()` and Desktop calls `desktop_dashboard()`.
Both blocking functions return `Result<Dashboard, &'static str>` and take no
database path, network client or account configuration.

Each call replays the bundled Repocket and Grass collector responses into a
fresh temporary SQLite database using the host's schema. It closes the writer
and reopens the server file read-only or enables SQLite query-only mode after
Desktop initialization. Both pass the reopened handle, the same ordered
inventory and a fixed UTC clock to [dashboard-store](../dashboard-store/README.md).
The temporary directory lasts only through that read.

The first UTC day records a measured zero for Repocket. At the next midnight
the dashboard shows 6.25 USD for Repocket, 420 GRASS for Grass and an unknown
balance and currency for PacketStream. Service statuses remain unknown.
[Pricing](../pricing/README.md) keeps points visible in their native unit and
excludes them from both the 6.25 USD total and the list of missing prices.
Only the server summary supplies `hasReadings`.

The [fixture tests](src/lib.rs) cover both UTC days, a spurious GRASS quote
and the serialized dashboards. The [report test](src/reports.rs) reads the
same reopened stores to check agreement with the in-process earnings routes
and income CSV.
