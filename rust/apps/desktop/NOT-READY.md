# What the Desktop app does not fill yet

The state answer names these parts in `notReady`. The screens show "not available yet"
there, never a zero or an empty list. The table itself is
`crates/desktop-app/src/not_ready.rs`, and a test compares it with this page.

No release may contain the Desktop app while a name stands under "Not ready" and not
under "Accepted for a release" (`tests/release_gate.rs`).

## Not ready

| Part | Today | Filled by | Filled already |
|---|---|---|---|
| `runtime` | the Docker engine is a stand-in | shared start |  |
| `isolation` | the LAN fence is a stand-in | shared start |  |
| `outdatedServices` | compared with an empty catalog | shared start |  |
| `retryingDevices` | looked up in an empty catalog | shared start |  |
| `services` | always empty | catalog record |  |
| `collectorFields` | always empty | catalog record |  |
| `credentialChecks` | always empty | catalog record |  |
| `scaling` | always empty | dashboard data |  |
| `copies` | always empty | dashboard data |  |
| `drift` | always empty | dashboard data |  |
| `health` | always empty | dashboard data |  |
| `producerStates` | always empty; `looping` is not sent | dashboard data |  |
| `addedDevices` | always empty | live collectors |  |
| `stateBackups` | always empty | service data backup |  |
| `stalls` | always empty | usage and proxy loops |  |
| `stallsServer` | always empty | usage and proxy loops |  |
| `fleet` | always null | fleet API |  |
| `pairing` | always null | fleet API |  |
| `serverCommands` | always null | worker API |  |
| `workerTargets` | always empty | fleet API |  |
| `summary` | every number is zero and none was computed; `accounts` and `fiatCurrencies` are not sent | dashboard data | displayCurrency |
| `route` | no proxy is read; `proxied` is not sent | usage and proxy loops | proxiedOnly |
| `reminders` | nothing computes the reminders in the window | dashboard data | joined, serverUrl |
| `notifications` | only the alerts whose source is real are in the list | dashboard data | * |
| `balanceReaders` | not sent | live collectors |  |
| `inUse` | not sent | in-use list |  |
| `inUseUnknown` | not sent | in-use list |  |
| `inUseAllUnknown` | not sent | in-use list |  |
| `collection` | no balance is collected, and the saved interval has no effect | live collectors |  |
| `holdDirect` | a proxy-only setting, saved or from CASHPILOT_PROXIED_ONLY, does not reach Docker yet, so a service that runs already keeps this computer's own IP | shared start |  |
| `backgroundHelper` | it starts and does no work, also where it replaced a working one of an earlier version; it holds no lock on its data folder | helper shell |  |
| `helperUpdate` | after an update a running 4.x helper stays until the next sign-in; only the Windows setup program restarts it | helper shell |  |

`*`: each item that is there is real, and some can be missing.

## What a start does with an installed background helper

- **Of an earlier version, for this data folder:** the start takes it over. It stops that
  helper, copies and updates the data, and sets background earning up for this version. If
  that is not possible, the app does not open and says why. An earlier version without a
  helper gets none.
- **Of this version, for this copy of the app:** the start keeps its setup up to date. It
  never stops the running helper.
- **Of another copy of this version:** it stays, and a note above the screens says so.
- **Of another data folder:** it stays.

Later starts follow the same rules, so an earlier version that came back is taken over
again. Settings can turn a helper off. It cannot turn one on yet.

An account has one helper. Turning it off removes it, also when it serves another data
folder. The version in Settings comes from the record in this data folder, so it is not
known for the helper of another folder. On Windows, Settings does not tell the version of
the installed helper yet.

## Accepted for a release

Nothing is accepted. An entry needs a written reason and a decision of the owner. It goes
on this page and into the code together. `backgroundHelper`, `helperUpdate` and
`holdDirect` can never be accepted.
