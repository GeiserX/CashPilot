# Reproducing the compatibility references

The fixtures below preserve the inputs and expected results of the original
compatibility checks. Use the Rust tests to check the current implementation.

| Check | Evidence and limits |
| --- | --- |
| [HTTP](http/README.md) | Checks dispatch against 222 route registrations. The recorded replays check responses. |
| [Storage](storage/README.md) | Replays synthetic server migrations, reopen and restore against 25 recorded SQLite snapshots. |
| [Fleet](fleet/README.md) | Checks messages and acknowledgments across 12 recorded groups. |
| [Collectors](collectors/README.md) | Records synthetic responses and selected Go test vectors. |
| [Assets](assets/README.md) | Records asset digests, key sets and format signatures from separate product snapshots. |
| [Installation](install/README.md) | Checks declared deployment interfaces. The pinned Home Assistant repository predates its add-on manifests. |
| [Defensive tests](safety/manifest.json) | Inventories existing sources and acceptance criteria. Run the original suites separately for test results. |

## Checking the dashboard

- [Readings](../crates/readings/README.md) replays provider responses into both stores. The adapters reject tagged writes until the database and protocol changes are available.
- [Earnings replay](earnings/README.md) checks the ledger against both the legacy server and the provisional account mapping implementation.
- [HTTP replays](http/recordings/README.md) compare 1,864 responses in 14 suites, including 40 earnings requests and the order of tied history rows.
- [Runtime checks](runtime/README.md) exercise live Rust health endpoints and the demo charts and CSV download on loopback.

## Cross-product checks

- [Desktop collector replay](desktop/README.md) compares 28 provider responses with the recorded Go results. Keep the four documented differences visible when changing a parser.
- [Server upgrades](storage/README.md) compare Rust migrations and restores with recorded databases. The old server readers ran when the fixtures were recorded.
- [Desktop upgrades](desktop/README.md) replay the released Desktop database through two migrations and a restore. Neither upgrade test runs an installer.
