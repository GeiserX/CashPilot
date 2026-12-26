# What the Desktop app does not fill yet

The state answer names these parts in `notReady`. The screens show "not available yet"
there, never a zero or an empty list. The table itself is
`crates/desktop-app/src/not_ready.rs`, and a test compares it with this page.

No release may contain the Desktop app while a name stands under "Not ready" and not
under "Accepted for a release" (`tests/release_gate.rs`).

**Do not run such a build on a computer with live containers of CashPilot Desktop.** It is
connected to Docker: with only proxies allowed it stops services, it undoes deploys that did
not finish, it writes the LAN fence, and it restarts a service that is stuck. It deploys a
service when the user asks for it, and it can start, stop and remove one.
Nothing enforces the data limit of a proxied copy of an earlier version either.

It also reads the balances of the services with a saved login, at the start and in the interval
of the settings. Nothing deletes old readings yet, whatever the setting for the history says: other
parts of the app still write to the database in a way that a deletion would disturb.

It takes part in a fleet: it opens the port for the devices that report here, it sends commands to
them, and a computer that is joined to a server reports to it once a minute. It takes no command
from a server yet, and the server gets no earnings from before the join.

## Not ready

| Part | Today | Filled by | Filled already |
|---|---|---|---|
| `stateBackups` | always empty | service data backup |  |
| `stalls` | always empty | usage and proxy loops |  |
| `serverCommands` | always null | worker API |  |
| `route` | no proxy is read, and no data limit of a proxy is enforced; `proxied` is not sent | usage and proxy loops | proxiedOnly |
| `notifications` | only the alert for a service that stopped sending is missing | dashboard data | * |
| `history` | the earnings from before a join are not copied to the server | history of a joined computer, required before 4.0.0 |  |
| `stateRestore` | no backup of a service can be put back | service data backup |  |
| `usage` | no processor, memory or traffic is measured | usage and proxy loops |  |
| `activity` | nothing records what a service talks to | usage and proxy loops |  |
| `nativeServices` | no service can run without Docker, and one of an earlier version cannot be looked after | services without Docker |  |
| `secureVm` | the Secure VM cannot be installed, used or removed | Secure VM |  |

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
again. Settings can turn a helper on and off.

One process at a time works on a data folder: the window while it is open, and the helper
otherwise. When a window opens, the helper finishes its step and gives way. After an update of
the files the helper ends itself, and the system starts the new one. On Windows the setup starts
it, or the next window.

An account has one helper. Turning it off removes it, also when it serves another data
folder. The version in Settings comes from the record in this data folder, so it is not
known for the helper of another folder. On Windows, Settings does not tell the version of
the installed helper yet.

## Accepted for a release

An entry needs a written reason and a decision of the owner. It goes on this page and into the
code together. `backgroundHelper` and `helperUpdate` can never be accepted.

| Part | What it means for a user |
|---|---|
| `secureVm` | An earlier version with the Secure VM is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard. |
| `serverCommands` | An earlier version that takes commands from its server is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard. |
| `route` | An earlier version with a copy that uses a proxy is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard. |
| `stateBackups` | No new backup of the data of a service is made. An earlier version with such a backup on record is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard. |
| `stateRestore` | The backups of an earlier version stay on the disk, untouched. An earlier version with a restore that did not finish is not replaced: the setup and the app keep the earlier version, which goes on as before. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade guard. |
| `usage` | The screens say that usage is not available yet, and every service earns without it. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice. |
| `activity` | The screens say that this is not available yet, and every service earns without it. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice. |
| `stalls` | No alert comes for a service that runs and does nothing. The upgrade page says so. Accepted for 4.0.0 by GeiserX on 2026-12-25; deferred to 4.0.1 behind the 2.x upgrade notice. |
