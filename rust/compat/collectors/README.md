# Offline collector fixtures

Run from the CashPilot root with Python 3.11+ and a local Git history.

```sh
rust/compat/collectors/check.py --source . --revision c3c833f4 \
    --desktop ../CashPilot-Desktop --desktop-revision 26eaf87a
```

Without flags, the checker uses the working files three directories above this directory. Pass `--source PATH` for another checkout or source export. A revision reads the specified Git tree in memory. With `--revision` and a desktop Git checkout, the default desktop revision is `26eaf87a`. Otherwise `--desktop PATH` reads working files. Omit it to skip the desktop source comparison.

Use trusted source trees. The checker executes the actual Python collector modules with an in-memory HTTP substitute, stubbed login methods, an inert database and an outbound socket guard. It requires no installed application dependencies, credentials, provider connections, or running services. A mismatch exits nonzero and identifies the provider and case for replay failures.

## Rust test format

Load each `fixtures/*.json` as UTF-8. Version 1 contains one provider per file. Use `slug` for dispatch and `slug/id` for the test name. The `source` field selects the reference implementation. `currency` applies to successful readings. `arguments` contains synthetic constructor inputs such as a pool address and coin. Inject an authenticated mock client directly. Freeze the clock at `now_unix` seconds when present.

For each case, create fresh state and consume `responses` in order. Match the HTTP `method` and the URL path ending in `path_suffix`, excluding query parameters. Return `status` and exactly one of a JSON value in `json` or unmodified UTF-8 in `text`. Preserve numeric strings and integer units. Use `final_path` for a simulated redirect destination. Retry delays are zero. Fail on any extra or unused response. No host, header, login payload or query matching is required.

Optional `context` supplies `device_ids` (default empty), `node_readings` (default absent), or `previous_balance` (default absent). Device IDs compare as a set on input. Node readings are synthetic worker reports in arrival order.

| Expected field | Meaning |
| --- | --- |
| `state` | `reading` records a balance, including zero. `unknown` means the pool has no record of this address. `error` covers other unsuccessful results. |
| `balance` | Native currency number for a reading, otherwise JSON null. The Python adapter checks the raw zero placeholder and nonempty error before converting a failed result to null. |
| `error_kind` | `auth`, `transient`, `shape`, `unread`, or null for no classification. Default null. The seven pool collectors signal unseen addresses through an unclassified error saying “has no record of this”. |
| `error_contains` | Optional diagnostic substring for otherwise unclassified failures. |
| `warning` | Whether a successful reading has a caveat. Default false. |
| `nodes`, `unlinked_devices` | Ordered output arrays. Default null means unavailable or unchecked. An empty array means checked and empty. |
| `payout_address`, `payout_threshold`, `hashrate` | Optional normalized address, native currency threshold and hashes per second. Default null. |

Compare amounts after provider-specific unit conversion and rounding. Keep zero distinct from one piconero (`1e-12` XMR). Avoid a blanket absolute tolerance that erases small balances. Skip persistence for both unsuccessful states.

## Evidence and limits

The web reference is CashPilot `c3c833f4`. The checker verifies the entire `COLLECTOR_MAP` and replays 129 cases across 21 collectors. Shapes come from the collector implementations, the field contracts under `tests/fixtures/collectors`, the collector contract and error taxonomy tests, the five pool test files, and the PacketStream, Storj and Mysterium tests. The executable behavior determines the expected result where field samples are incomplete. For example, Mysterium aggregates worker readings, ByteLixir checks history before accepting a fallback, and PacketStream reads HTML. Six cases distinguish unseen addresses from known zero balances across all five pools. One case, `idlepay/denied`, states the newer 3.x answer (`shape`, since #1440). The checker expects `auth` there from a reference without that change.

The optional CashPilot-Desktop `26eaf87a` check compares all 22 dispatch keys and extracts eight literal cases from `internal/collectors/collectors_http_test.go` and `collectors_test.go`. Five success cases overlap web replay (EarnFM, Honeygain, IPRoyal, Repocket and Traffmonetizer). The three desktop-only Vast.ai cases cover machine earnings, empty earnings and malformed JSON. This is a static comparison. It does not execute Go or establish desktop parity for the other cases.

`ADDED_LATER` in the checker names the collectors added after both references: `herominers-prl` and `herominers-quantus`. The pinned references must have neither, and the checker says that it did not replay them. Every newer source, such as the working files, must have both and replays them. The Rust tests replay all cases.

All 146 distinct cases use synthetic inputs. Scope excludes real authentication, token refresh, device registration, persistence, live provider drift, and elapsed retry timing. The fixtures can be consumed directly by Rust tests without Python or Git.
