# Legacy SQLite databases

[legacy_stores.rs](../../apps/server/tests/legacy_stores.rs) replays the server
upgrade cases on Linux. Run the [verification commands](../../crates/store-server/README.md#verification)
to build the two helper programs and include the three integration tests.
Three negative tests change a worker identity, a trigger body and a table
constraint. The last case gives the table and trigger the same name so the
snapshot must distinguish them by type.

`stores.json.gz` contains 25 named SQL dumps, including the empty input for a
fresh install. The 4.0.7 compatibility drivers at `93dda27bb` used three older
versions to create these synthetic databases.

| Source | Entries | What the test checks |
| --- | --- | --- |
| `c3c833f4` | Seven inputs and the corresponding `-first` and `-rows` results | Fresh install, legacy duplicates, obsolete index, version 20 rollback, unstamped rows, populated version 21 and failed seed followed by retry |
| `c3c833f4` and `2391fbcf` | `v21`, `v22` | Account registration, overlapping readings, constraints, collector rotation, reopen and recovery |
| Server 3.7.0 at `0d9e6f76` and the target schema in `server.sql` | `release`, `with-claims` | Claim tables, ID allocation, encrypted marker, version 23 conversion and restore over a live WAL |

Each dump includes the original journal, vacuum and schema version settings.
The test compares schema metadata, indexes, foreign keys, every typed cell
and SQLite sequences after reloading. It also compares the account schema's
trigger bodies and constraints. Only the comparison with the recorded v22
output substitutes stream names for the three random registry IDs. Reopening
the Rust database must preserve each ID exactly.

The release marker uses the same public test input as the Fernet fixtures.
All data is synthetic. The archived readers ran when recording the fixtures.
The Rust tests compare the resulting state and exercise the current binaries.
