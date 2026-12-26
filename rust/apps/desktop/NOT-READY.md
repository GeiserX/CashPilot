# What the Desktop app does not fill yet

The state answer names these parts in `notReady`. The screens show "not available yet"
there, never a zero or an empty list. The table itself is
`crates/desktop-app/src/not_ready.rs`, and a test compares it with this page.

No release may contain the Desktop app while a name stands under "Not ready" and not
under "Accepted for a release" (`tests/release_gate.rs`).

**Do not run such a build on a computer with live containers of CashPilot Desktop.** It is
connected to Docker: with only proxies allowed it stops services, it undoes deploys that did
not finish, and it writes the LAN fence. It has no button yet to start or remove a service.
Nothing enforces the data limit of a proxied copy of an earlier version either.

It also reads the balances of the services with a saved login, at the start and in the interval
of the settings. Nothing deletes old readings yet, whatever the setting for the history says: other
parts of the app still write to the database in a way that a deletion would disturb.

The app itself already takes part in a fleet: it opens the port for the devices that report here
when the settings allow that, and a computer that was joined to a server before reports to it once
a minute. This window shows none of it yet. It has no button to join or to leave a server, and none
to send a command to another computer.

## Not ready

| Part | Today | Filled by | Filled already |
|---|---|---|---|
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
| `route` | no proxy is read, and no data limit of a proxy is enforced; `proxied` is not sent | usage and proxy loops | proxiedOnly |
| `notifications` | no alert comes for a service that stopped sending, or for a device that is not in its account; the other alerts are real | dashboard data | * |
| `serviceActions` | no service can be started, stopped or looked at from here | service actions |  |
| `imageUpdates` | no new build of an image is looked for | service actions |  |
| `deploy` | no service can be deployed | deploy from the window |  |
| `wallet` | the wallet of a service cannot be made or shown | deploy from the window |  |
| `customServices` | no service of your own can be added | deploy from the window |  |
| `composeExport` | no Compose file can be saved | deploy from the window |  |
| `sessionConsent` | the risk notice of an app that you run yourself cannot be accepted | credential commands |  |
| `stateRestore` | no backup of a service can be put back | service data backup |  |
| `usage` | no processor, memory or traffic is measured | usage and proxy loops |  |
| `activity` | nothing records what a service talks to | usage and proxy loops |  |
| `secureVm` | the Secure VM cannot be installed, used or removed | Secure VM |  |
| `removal` | no service can be removed, so the notice of a discontinued service has no Remove button | service actions |  |
| `backgroundHelper` | it starts and does no work, also where it replaced a working one of an earlier version | helper shell |  |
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
on this page and into the code together. `backgroundHelper` and `helperUpdate` can never
be accepted.
