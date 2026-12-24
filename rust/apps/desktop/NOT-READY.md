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
| `config.sessionConsent` | not sent: an accepted notice looks as if it was never accepted | **no part yet** |  |
| `collection` | no balance is collected, and the saved interval has no effect | live collectors |  |
| `backgroundHelper` | the helper starts and does no work | helper shell |  |
| `helperUpdate` | nothing updates a helper that is installed already | **no part yet** |  |

`*`: each item that is there is real, and some can be missing.

## Accepted for a release

Nothing is accepted. An entry needs a written reason and a decision of the owner. It goes
on this page and into the code together. `backgroundHelper` and `helperUpdate` can never
be accepted.
