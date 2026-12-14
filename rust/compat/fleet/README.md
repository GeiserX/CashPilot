# Offline fleet protocol fixtures

Run from the CashPilot root. Python 3.10+ and local Git objects suffice.

```sh
rust/compat/fleet/check.py --source . --revision c3c833f4 --desktop ../CashPilot-Desktop
```

The default root is three directories above this folder. The web revision defaults to c3c833f4. Omit `--desktop` to skip the Desktop repository check. [sources.json](sources.json) records both full revisions and the Git blob IDs of the implementations and tests read at those revisions. The check uses Git tree objects, so stale working files do not affect the result. A change anywhere in a pinned file requires review, even if its protocol stays the same.

[traces.json](traces.json) contains synthetic stimuli. [expected.json](expected.json) contains separately specified observations. The default check replays a small Python model against these observations. It runs neither application nor its tests. A pass alone says nothing about an untested candidate.

## Candidate replay

Use a local offline adapter with fake stores, a deterministic clock and an injected transport. Supply it the single JSON object from `--emit`. Return one JSON object with the exact keys and shapes in [expected.json](expected.json). Order matters for arrays. Missing fields, nulls, zero and false are distinct. The checker needs no server or candidate executable and opens no sockets.

```sh
set -o pipefail
rust/compat/fleet/check.py --emit | ./offline-candidate-adapter | rust/compat/fleet/check.py --actual -
```

The middle command represents the candidate's own adapter. Alternatively, pass a saved observation file to `--actual PATH` or import [check.py](check.py) and call `replay(transport)` with a callable from stimuli to observations. Treat all methods, paths and URLs as data only. Simulate acknowledgments and timeouts in memory. Never forward a command, dial a host, or operate a real worker. Each top-level trace starts from a clean state. There is no authentication, enrollment, session, real balance, container or privileged operation in this harness.

## Observations and evidence

Paths refer to CashPilot at c3c833f4 unless marked Desktop at 26eaf87a. The model covers only the listed examples and projections.

- **heartbeat** sends successive POST bodies to the web handler. Allocate IDs by first appearance, falling back to the name when the ID is empty. Use an empty exit list and disabled activity. The supplied shared set and measured map stand in for account queries. The HTTP body omits earnings for an empty inventory. A platform without a priced delta has null USD, while a measured zero contributes to the total. `complete` is the identity reconciliation flag. `reference_version` and `version_skew` come from the worker list, outside the heartbeat reply. Desktop has its own release track. See `app/main.py` lines 14918–15026, 15288–15479 and 15704–15729, `app/placement.py` heartbeat_partial, `app/version.py` skewed, `tests/test_workers.py`, `tests/test_beads_batch_33.py` and `tests/test_beads_batch_54.py`.
- **status** injects a list of container states or a failed inventory read (null). Count only running copies. See `app/worker_api.py` lines 3106–3126, `tests/test_worker_api_coverage.py` test_status_reports_docker_and_counts and test_status_handles_status_fetch_exception, Desktop `worker_api.go` handleWorkerStatus and `worker_api_test.go` TestServerCommandsDriveAServiceThroughEveryRoute.
- **copy_retry** and **copy_refused** model the server's pending removal of a single proxied copy. The first synthetic callback times out or fails to connect. Project the owner's HTTP 202 and status, excluding the translated note. Count cumulative callback attempts including the first. A matching heartbeat schedules one retry, concurrent heartbeats coalesce, another transport failure leaves it pending, and a successful callback finishes it. A 409 restores the listing. The callback is separate from the heartbeat. There is no generic command queue or acknowledgment ID in this heartbeat schema. See `app/main.py` lines 10466–10480, 10534–10653 and 15370–15376, `app/worker_api.py` lines 3038–3061 and `tests/test_proxied_copy_removal.py` lines 160–310.
- **activity** traces the worker's pending window sequence. The sequence numbers are local bookkeeping. A failed delivery or explicit stored=false retains the window. A stale reply cannot clear a newer one. An enabled reply without stored acknowledges a matching window. Three missing settings after a known setting switch activity off. See `app/worker_api.py` _apply_activity_reply, `tests/test_activity_worker.py` lines 611–630 and 814–851 and `tests/test_activity_ui.py` lines 316–379.
- **desktop_send** projects the unstamped Desktop's first outbound heartbeat and history JSON onto the fields shown. Read the two traffic counters as a pair, preserve measured zeros and omit unknown version and FX. **desktop_commands** assumes a command URL is available. Record each outgoing URL before processing the supplied response and the immediate follow-up decision afterward. Older servers can omit the feature list. **desktop_reply** projects ParseFleetExits and ParseEarnings. See Desktop `heartbeat_traffic.go` heartbeatContainers, `upstream_client.go` sendUpstream, upstreamPayload and historyReadings, `internal/upstream/upstream.go`, `heartbeat_traffic_test.go`, `upstream_commands_test.go`, `internal/upstream/upstream_test.go`, `internal/upstream/earnings_test.go` and `internal/upstream/import_test.go`.
- **import** applies successive requests against one synthetic catalog. Project only the HTTP code on failure. After each request, sort the store by platform, source and date and append balance, currency and FX to each key. Imported counts accepted input rows, including repeated days. Duplicate days update one row per source. Validate the whole batch before writing. **import_limit** repeats the given row in separate fresh stores at and just over the maximum. See `app/main.py` lines 15027–15155, `app/database.py` lines 2103–2225 and `tests/test_beads_batch_63.py` tests for unknown slugs, calendar validation, oversized requests, atomicity and repeated days.
- **handover** and **legacy_handover** feed per-chunk response codes on consecutive Desktop heartbeats to one synthetic target. A restart clears the temporary unsupported flag and contributes no observation. The local row count stays intact, including after success. See Desktop `internal/upstream/import.go` ImportChunk and Import, `upstream_client.go` pushHistoryOnce, `internal/upstream/import_test.go` TestChunkReadings and `upstream_history_test.go` TestAFailedHandOverIsRetriedRatherThanRecorded, TestAServerTooOldToImportIsAskedOnce and TestTheLocalRowsSurviveTheHandOver.

## Preservation and limits

The web import response reports distinct sorted skipped names. The separate `unmapped` observation is a migration requirement, outside the wire response. Keep every original unmapped source row in order, including duplicates, extra fields, whitespace and explicit nulls. Retain the original source through user preview and explicit approval. Neither the skipped list nor a successful upload permits deletion, merging or remapping. This harness only checks the supplied in-memory observations. It implements no approval flow or persistent migration.

The model excludes general schema coercion, translated errors, live timing, process races, actual SQL transactions, transport security, Android and full host-specific telemetry. Retry events use controlled ordering. Source pins and fixture checks cannot establish runtime parity without a separate candidate run.
