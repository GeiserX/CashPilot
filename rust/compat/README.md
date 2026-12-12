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
