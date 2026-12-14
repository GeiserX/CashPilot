# cashpilot-demo

`server_snapshot()` and `desktop_snapshot()` return
`Result<cashpilot_dashboard_store::Snapshot, &'static str>`. One read supplies
the dashboard, its reports keyed by service slug and the inclusive UTC day
(`through = 1` at Unix second 86,400). Use one snapshot for all views of a
demo. The `server_dashboard()` and `desktop_dashboard()` wrappers still return
`Result<Dashboard, &'static str>`. All four functions block and take no
database path, network client or account configuration.

Each call replays the bundled Repocket and Grass collector responses into a
fresh temporary SQLite database using the host's schema. It closes the writer
and reopens the server file read-only or enables SQLite query-only mode after
Desktop initialization. Both pass the reopened handle, the same ordered
inventory and a fixed UTC clock to [dashboard-store](../dashboard-store/README.md).
The snapshot owns its data after the temporary directory is removed.

For repeated Desktop reads, `DesktopFixture::new()` replays the cases once.
Each `dashboard()` reads the same query-only store and projects the same
calendar as `desktop_dashboard()`. Call `close()` to report cleanup errors.
Dropping the fixture also closes SQLite before removing the directory.

The first UTC day records a measured zero for Repocket. At the next midnight
the dashboard shows 6.25 USD for Repocket, 420 GRASS for Grass and an unknown
balance and currency for PacketStream. Service statuses remain unknown.
[Pricing](../pricing/README.md) keeps points visible in their native unit and
excludes them from both the 6.25 USD total and the list of missing prices.
Only the server summary supplies `hasReadings`.

The [fixture tests](src/lib.rs) cover both UTC days, a spurious GRASS quote
and the serialized dashboards. For each host the [report test](src/reports.rs)
passes the reports to `Snapshot::from_reports` with the default earnings
context, then moves the Grass and Repocket reports into the income CSV
fixture with no payouts. All five in-process GETs use the dashboard's cutoff.

The native window uses `desktop_dashboard()` to read holdings and the 30-day
Desktop calendar together. The export fixture uses `desktop_snapshot()` for
its underlying ledger without chart data. The server sample compares all
30 chart points with the JSON earnings route. Both clients display the same
6.25 USD gain on January 2 in this two-day fixture.
