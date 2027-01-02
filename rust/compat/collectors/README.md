# Offline collector fixtures

Run `cargo test --locked -p cashpilot-collectors --test replay` from the
Rust workspace. The [Desktop checks](../desktop/README.md) also replay
28 of these cases through the Desktop adapter.

## Rust test format

Load each `fixtures/*.json` as UTF-8. Version 1 contains one provider per file. Use `slug` for dispatch and `slug/id` for the test name. The `source` field selects the reference implementation. `currency` applies to successful readings. `arguments` contains synthetic constructor inputs such as a pool address and coin. Inject an authenticated mock client directly. Freeze the clock at `now_unix` seconds when present.

For each case, create fresh state and consume `responses` in order. Match the HTTP `method` and the URL path ending in `path_suffix`, excluding query parameters. Return `status` and exactly one of a JSON value in `json` or unmodified UTF-8 in `text`. Preserve numeric strings and integer units. Use `final_path` for a simulated redirect destination. Retry delays are zero. Fail on any extra or unused response. No host, header, login payload or query matching is required.

Optional `context` supplies `device_ids` (default empty), `node_readings` (default absent), or `previous_balance` (default absent). Device IDs compare as a set on input. Node readings are synthetic worker reports in arrival order.

| Expected field | Meaning |
| --- | --- |
| `state` | `reading` records a balance, including zero. `unknown` means the pool has no record of this address. `error` covers other unsuccessful results. |
| `balance` | Native currency number for a reading, otherwise JSON null. The recorded adapter converts failed results to null. |
| `error_kind` | `auth`, `transient`, `shape`, `unread`, or null for no classification. Default null. The seven pool collectors signal unseen addresses through an unclassified error saying “has no record of this”. |
| `error_contains` | Optional diagnostic substring for otherwise unclassified failures. |
| `warning` | Whether a successful reading has a caveat. Default false. |
| `nodes`, `unlinked_devices` | Ordered output arrays. Default null means unavailable or unchecked. An empty array means checked and empty. |
| `payout_address`, `payout_threshold`, `hashrate` | Optional normalized address, native currency threshold and hashes per second. Default null. |

Compare amounts after provider-specific unit conversion and rounding. Keep zero distinct from one piconero (`1e-12` XMR). Avoid a blanket absolute tolerance that erases small balances. Skip persistence for both unsuccessful states.

## Sources

The web cases came from CashPilot `c3c833f4`. The Desktop cases came from
CashPilot-Desktop `26eaf87a`. The Rust checks also cover two providers added
after those releases, `herominers-prl` and `herominers-quantus`.

All 146 distinct cases use synthetic inputs. Scope excludes real authentication, token refresh, device registration, persistence, live provider drift, and elapsed retry timing. The fixtures can be consumed directly by Rust tests without Python or Git.
