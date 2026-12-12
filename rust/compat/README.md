# Reproducing the compatibility references

The [hosted job](../../.github/workflows/rust-contracts.yml) checks out four immutable source trees next to the proposed change. Run the same commands from their common parent with Python 3.13 and PyYAML 6.0.3. Use only trusted source trees. The storage and collector checks execute code from those sources with synthetic inputs.

| Check | Evidence and limits |
| --- | --- |
| [HTTP](http/README.md) | Compares registrations and statically visible shapes. Dynamic responses need runtime replay. |
| [Storage](storage/README.md) | Exercises synthetic server migrations and inventories the separate Desktop schema. Encrypted round trips and real release upgrades need independent tests. |
| [Fleet](fleet/README.md) | Models messages and acknowledgments. A candidate can submit observations for comparison. |
| [Collectors](collectors/README.md) | Replays synthetic responses through Python and inspects selected Go test vectors. |
| [Assets](assets/README.md) | Checks byte identity, key sets and format signatures against separate product snapshots. |
| [Installation](install/README.md) | Checks declared deployment interfaces. The pinned Home Assistant repository predates its add-on manifests. |
| [Defensive tests](safety/manifest.json) | Inventories existing sources and acceptance criteria. Run the original suites separately for test results. |

A successful reference job establishes reproducibility. Report candidate parity separately, with the candidate revision, exercised cases and any omissions. To advance a reference, review the source changes and update the pinned checkout, corresponding fixtures and documentation together. Preserve old upgrade examples when a schema changes.

## Checking the dashboard

- [Readings](../crates/readings/README.md) replays provider responses into both stores. The adapters reject tagged writes until the database and protocol changes are available.
- [Earnings replay](earnings/README.md) checks the ledger against both the legacy server and the provisional account mapping implementation.
- [HTTP replay](earnings-http/README.md) compares 40 authorized requests. Hosted CI includes --strict-order to catch changes in the ordering of tied history rows.
- [Runtime checks](runtime/README.md) compare Python route metadata and exercise the two disposable Rust health endpoints.

## Cross-product checks

- [Desktop collector replay](collectors-desktop/README.md) compares 28 provider responses against Go. Keep the four documented differences visible when changing a parser.
- [Notification replay](notifications-http/README.md) and [payout replay](payout-http/README.md) compare 56 requests with the Python handlers. Each replay keeps state across requests in a disposable store.
- [Server upgrades](upgrade-server/README.md) and [Desktop upgrades](upgrade-desktop/README.md) exercise the released database readers before and after migration. Neither gate runs an installer.
- [Startup benchmark](bench/README.md) measures readiness, memory and the first accepted heartbeat on an isolated host. Compare the same workload and image configuration before drawing conclusions about Rust.
