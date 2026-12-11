# Fleet upgrades and server onboarding: design

Status: **accepted, being built** (CashPilot-t5ja). The first version of this
page (#307) predates the in-app update (#346). This version keeps that update
as the one upgrade mechanism and says what is built on top of it.

Two problems share one design surface:

1. **Worker version skew.** Workers drift behind their dashboard, because
   upgrading one means a shell on that server. The fleet page shows the skew
   but says nothing about the newest release.
2. **Adding a server.** The fleet page shows three `.env` lines with the shared
   fleet key in them. Everything else (the compose file, the bind address, the
   start) is manual work from the docs, and the shared key ends up pasted on
   every server, for good.

The rules, in order:

* **The operator's pipeline wins.** An operator who deploys with GitOps must be
  able to keep CashPilotClub read-only about its own containers. The guarantee
  must live on the server itself, in addition to a setting in the dashboard.
* **No stored server credentials.** The dashboard already commands the Docker
  proxy of every enrolled worker. SSH credentials beside that would turn "the
  dashboard is compromised" into "root on every server it was ever given".
* **A worker keeps its identity through an upgrade.** `/data` holds the
  per-worker key and the client id. Losing either locks the worker out.

---

## Part A: worker upgrades

### What exists today

The **About and updates** card in Settings runs the documented update on one
worker: `POST /api/update?worker_id=` on the dashboard calls the worker's
`POST /api/update/self`. The worker starts the pinned `cashpilot-updater`
helper, which runs `docker compose pull` and `docker compose up -d --no-deps`
for the CashPilotClub services of its own compose project. Before that it checks
four things:

* Compose accepts the file.
* No variable in the file is unset.
* The published ports stay the same.
* On a proxied install, `CASHPILOT_COMPOSE_DIR` names the compose folder.

The worker refuses a downgrade while a copy move or a
tunnel promotion is half done (#1077).

The first version of this page asked for an upgrade "sidecar". The helper
already is one. It is a short-lived container from a pinned image, and it
recreates the worker with the same compose file, the same `/data` and the
same `.env`. **We keep it
and do not build a second updater.** Three consequences:

* The helper applies the compose file as it is on disk and never edits it.
  With the shipped files, "upgrade to tag X" means the newest patch of the
  series they pin (`drumsergio/cashpilot-worker:3.4`). Moving to a new series
  is a change the operator makes in the compose file (UPGRADING.md). If the
  operator edits the pin or the `/data` mount first, the next update applies
  that edit, as `docker compose up -d` by hand would. We document this rather
  than second-guess the operator's file.
* On a proxied install whose owner isolation hides the dashboard container,
  the helper updates the worker only, and the card says so (this exists
  today).
* The order travels on the existing authenticated call from the dashboard to
  the worker. It names no image, tag or path. The worker derives all of them
  from its own container labels.
* Health-gated rollback is **not** part of this work. `compose up -d` with a
  broken image leaves the server reachable over its usual shell, and the
  operator rolls back by pinning the previous patch. If we see a release break
  workers in practice, rollback becomes its own bead.

What is missing is the opt-in, and a per-worker view of the newest release.

### `upgrade_mode`, per worker, in the dashboard

A per-worker setting, stored like `watts` and `dedicated` (the `config` table,
key `worker_{client_id}_upgrade_mode`, written through the owner-only
`POST /api/config`, keyed by client id only):

| Mode | Meaning |
|---|---|
| `announce` (**default**) | The fleet page and the update card show "vX.Y.Z available". The dashboard never asks this worker to update. |
| `managed` | The update card offers **Update** for this worker, which runs the helper above. |

`POST /api/config` refuses any other value. `POST /api/update` refuses, with
409 and without calling the worker, for a worker whose mode is not `managed`.
The card shows the mode with a switch next to it, so turning a worker to
`managed` is one owner click in the place the update happens.

**Existing installs.** Every worker starts in `announce` after the upgrade,
including the ones whose owners used the **Update** button before. The card
then shows the switch where the button was. That costs those owners one click
per worker. We accept it, because "managed is opt-in" is the point of the mode.

### `CASHPILOT_UPGRADE_MODE`, on the worker

The dashboard setting is policy. The worker enforces the lock:

* `CASHPILOT_UPGRADE_MODE=announce` in the worker's environment makes
  `/api/update/self` refuse with 409 before it touches Docker, whatever the
  dashboard says.
* `managed`, empty or unset: the worker follows the dashboard's mode.
* Any other value locks too, and the worker logs it, so a typo such as
  `anounce` cannot leave a GitOps server open.
* The shipped compose files pass `CASHPILOT_UPGRADE_MODE` to the worker
  service. A copied compose file needs the same line, and UPGRADING.md says
  so: a value only in `.env` never reaches the container otherwise. Unraid
  installs have no compose project, so the in-app update never runs there
  and the template needs no variable.
* The lock exists from the release that ships it on. An older worker ignores
  the variable. The dashboard shows such a worker's lock as unknown (no
  `upgrade_lock` feature), never as unlocked.
* The worker reports the lock in its heartbeat (`system_info.upgrade_lock`,
  plus the feature `upgrade_lock`, so the dashboard can tell an old worker
  from an unlocked one). The card then shows "locked on the server" and no
  switch.

On a proxied install the helper also needs `CASHPILOT_COMPOSE_DIR`. That
variable stays a separate opt-in. It decides whether the proxy lets the helper
bind the compose folder, which has a cost of its own
(security-defaults.md). A GitOps operator sets `CASHPILOT_UPGRADE_MODE=announce`
and leaves `CASHPILOT_COMPOSE_DIR` unset. Either one alone stops the update.

**Negative control.** A test sends `/api/update/self` to a worker with the
lock set and a Docker client that fails the test if it is called. The same
test without the lock reaches the helper. That proves the refusal comes from
the lock and not from a broken path.

### The newest release, per worker

The daily release check already caches the newest CashPilotClub tag (and the
newest Android tag). `/api/workers` adds, per worker:

* `latest_version`: the newest release on that worker's track (server or
  Android). Desktop gets none, because it updates itself.
* `update_available`: the worker's version is older than `latest_version`,
  compared by patch (`version.is_newer`). An unknown or malformed version on
  either side gives false. A worker reports its version in JSON, so a number,
  a list or non-ASCII digits such as `3.4.²` must read as unknown, never
  raise. This is a published-release notice: a newer series is "available"
  even though the pinned compose file cannot install it. The update card
  keeps its own patch-level answer for what the button would do.
* `upgrade_mode` and `upgrade_lock`.

The fleet page shows "vX.Y.Z available" in the version cell next to the
existing skew warning. Skew against the dashboard and age against the newest
release are separate facts, and the page shows both.

### What about the dashboard container?

Out of scope, as before. The card already updates the dashboard together with
the worker on the same host when Compose manages both, and the banner stays
announce-only.

---

## Part B: adding a server from the dashboard

### The auth options

**1. A bootstrap command with a one-time enrollment token (chosen).**
The dashboard generates the commands for the new server. They download the
`docker-compose.worker.yml` of the release the dashboard runs, write its
`.env` and start it. The `.env` carries a **single-use enrollment token**, not
the shared fleet key. The operator pastes the block into a shell they already
have on that server.

* Stored server credentials: **none**. The dashboard stores only a SHA-256
  hash of each token.
* What a leaked command gives: one enrollment, within one hour, of a new
  worker the owner sees on the fleet page. It does not give the shared key,
  and it does not give access to any existing worker.
* Works wherever Docker Compose works, whatever way the operator reaches the
  server (SSH, console, a hosting panel).

**2. SSH from the dashboard: rejected.** We looked at three variants:

* a private key that the operator pastes,
* a key pair that the dashboard generates, with the public half installed by
  the operator,
* a password exchanged for a key at first use.

All of them leave the dashboard holding credentials that give
**root on the server**, beyond what the worker API allows. A dashboard
compromise would then own every machine it was ever given. They also need an
SSH client stack, host-key checks, reachability through NAT and VPNs, and
rotation and revocation, none of which the bootstrap path needs. A future need
(for example provisioning bare metal) would be a separate opt-in component,
never stored beside the fleet database.

**3. Remote Docker socket or Docker context: rejected.** Publishing a Docker
socket over TCP is what the security notes warn against. The worker API exists
to avoid it.

**4. Tailscale-aware variants.** Nothing special is needed. The wizard asks
for the address the dashboard uses to reach the server, and a Tailscale IP or
MagicDNS name works there like a LAN one. Tailscale SSH would be option 2 with
a different transport, and is rejected for the same reason.

### Enrollment tokens

* **Making one.** `POST /api/fleet/enrollment-tokens` (owner only) takes the
  worker name, the dashboard URL the server should call, the server's own
  address and whether the owner wants this server managed. It returns the
  token once, its expiry and the finished command block. The dashboard writes
  an audit row before it answers, and answers nothing if that write fails, as
  the fleet key reveal does.
* **Form.** `cpe_` plus 32 random bytes (URL-safe base64). Only
  `sha256(token)` is stored, with the name, the creator, the creation time,
  the expiry (one hour) and, once used, the time and the client id it
  enrolled. At most 20 unused tokens may be live at once.
* **Using one.** The worker reads `CASHPILOT_ENROLL_TOKEN`. While it has no
  per-worker key, its heartbeat carries the token as the bearer, before
  `CASHPILOT_API_KEY` or a key read from `/fleet`. The token is kept apart
  from the worker's command credentials. `_active_key()` never returns it, so
  the worker never accepts it on its own API, and it never keys the identity
  digest. On the dashboard only the heartbeat route takes it.
  Earnings import and retirement keep requiring the worker's own key, and
  the token never gets the `fleet` role. The dashboard checks a token before
  it needs the shared key, so a token works even on a dashboard whose shared
  key is unset.
* **The client id.** A token enrols only a client id of the shape a current
  worker generates (32 lowercase hex characters, `uuid4().hex`). A name, the
  reserved `server` id and any other legacy id are refused. That id must have
  **no worker row**. A token cannot take over an existing worker's identity.
* **The claim.** One transaction does all of this:
  * checks that the token is unused, unrevoked and unexpired,
  * checks the client id as above,
  * binds the token to the id,
  * creates the worker row and stores the new key,
  * writes the initial `upgrade_mode`: `managed` when the token asked for it,
    else an explicit `announce`, so a removed worker that joins again never
    inherits an old setting.

  A second token for the same id, or a second claim of the same token, fails
  inside that transaction.
* **Retries.** The same token from the same client id re-delivers the issued
  key while that key is unconfirmed and the 24-hour confirm window is open.
  This holds after the token's one-hour expiry too. If the dashboard stopped after the
  claim but before the key was stored, the same token and id finish the
  enrolment. A token from another id is refused. After the worker confirms its
  own key, the token is never accepted again. Removing the worker unbinds its
  token, so the old token never reaches a later enrolment of the same id, and
  that later enrolment may use the shared key again.
* **One row per heartbeat.** A heartbeat writes only to the worker row its
  token or key was checked against, and a first contact only creates a row.
  If the owner removes the worker and the same id enrols again while a
  heartbeat runs, that heartbeat gets a 401. It never changes the new row's
  address or key, and never confirms its key.
* **No shared key to a token worker.** Today the dashboard signs calls to a
  worker whose key is unconfirmed with the shared fleet key. For a worker that
  enrolled with a token, that would hand the shared key to whatever address
  the token holder advertised. So a token-enrolled worker gets no
  authenticated call before it confirms its key, and only its own key after.
  The fallback to the shared key stays for shared-key enrolment only. If the
  dashboard loses a token worker's stored key (a new encryption key, a
  restore), the shared key cannot enrol that id again either. The owner
  removes the worker and adds it with a new token.
* **No fleet key, no token.** Every heartbeat after the claim needs the
  dashboard's fleet key, so the dashboard refuses to make a token without one.
* **Revoking.** The owner can revoke an unused token. Revoking a used one
  changes nothing for the worker it enrolled, and the page says so: removing
  the worker is how to cut that one off.
* **When the token is spent.** A worker whose row was removed discards its key
  after sustained 401s and tries to enrol again. With only a spent token it
  cannot. It logs that a new token from **Add a box** is needed.
* **The shared key stays.** Workers that already hold it, Desktop, Android and
  the app-store templates keep using it. Its block and its reveal stay in
  **Add a box**, next to the wizard, for those cases.
* **Plain HTTP on a private network.** The worker sends its heartbeat over
  plain `http://` only to a private or Tailscale address. The token rides
  that heartbeat as the bearer. Tailscale encrypts the traffic, and a plain
  LAN does not. Someone who can read the LAN sees the token and the client
  id. Until the worker confirms its key, that person could use the retry rule
  to fetch the key. This is an accepted risk, and no larger than today's. The
  same reader already sees the shared key, which enrols any number of
  workers, and every per-worker key, which travels the same way. The token
  narrows it: one use, one hour, one client id, and the 24-hour confirm
  window. The answer for an untrusted LAN is the same as today: an
  `https://` dashboard URL or Tailscale.

### The command block

Built on the server from validated fields, and tested as such:

* Name: 1 to 64 characters from `A-Z a-z 0-9 . _ -`.
* Dashboard URL: `http` or `https`, a host and an optional port from 1 to
  65535. No path, query, fragment or user info. The worker's own rule for
  plain `http://` applies here too, and it allows plain HTTP only to a
  private or Tailscale host. So the wizard never builds a command whose
  worker would refuse to send its heartbeat. The check refuses the spellings
  of the new server itself: `localhost`, `127.0.0.1`, `0.0.0.0`, `::`, and
  numbers a URL parser reads as an address (`127.1`, `2130706433`, `0x7f.1`).
  It does not resolve names, so a name that points at the new server passes.
  The owner gives an address the new server reaches this dashboard at.
* Server address: an IPv4 address in the networks the dashboard sends its
  key to over plain HTTP: `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` and
  Tailscale's `100.64.0.0/10`. IPv4, because the compose file writes it as
  `ADDR:8081:8081`.
  It becomes the bind address (`CASHPILOT_WORKER_BIND_ADDR`), so the worker
  API never listens on a public address or on every interface. An optional
  host name (a MagicDNS name, for example) can replace the IP in the
  advertised `CASHPILOT_WORKER_URL`.
* The block is one subshell that starts with `set -e`, so the first failed
  step stops the rest and an error never closes the owner's shell. The block
  stops when a `cashpilot-worker` container already runs on the server.
  Compose names the project after the folder, so an install in another
  `cashpilot-worker` folder would be recreated with the new `.env`. Then
  `mkdir cashpilot-worker` without `-p`: it fails when the folder exists, so
  the block never writes a `.env` over an install.
* The compose file downloads to a temporary file before the folder is made,
  so a failed download leaves nothing behind and the same block runs again.
* The `.env` is written under `umask 077`, so only its owner reads the token,
  and through a quoted heredoc (`<<'EOF'`), so the shell expands nothing
  inside it.
* With "Let CashPilotClub update this server", one more line appends
  `CASHPILOT_COMPOSE_DIR` with the folder's absolute path
  (`printf 'CASHPILOT_COMPOSE_DIR=%s\n' "$PWD" >> .env`), so `.env` holds a
  real path. The value is unquoted, so Compose would read `$`, `#`, spaces and
  quotes in it. The block first stops when the path holds anything other than
  letters, digits and `/ . _ -`, so Compose interpolates nothing. When the token is claimed, the
  dashboard sets that worker's `upgrade_mode` to `managed`.
* The compose file comes from the release tag the dashboard runs (for
  example `v3.5.0`), or from `main` on a development build, and is started
  with `-f docker-compose.worker.yml`. The worker compose file and image
  read the token variable from the release that ships this feature. A
  dashboard of that release therefore always points at a file and an image
  that read it.

### The wizard

**Add a box** on the fleet page gets a panel with three steps:

1. Name and address. The owner gives the worker name and the server's
   address. The dashboard URL is prefilled from the page, with the existing
   loopback warning. "Let CashPilotClub update this server" is off by default and
   says what it costs.
2. Run this on the server. The page shows the command block with a copy
   button, and the expiry.
3. Waiting for the server. The page polls the token's state: waiting,
   enrolled (key issued), confirmed. A heartbeat proves only that the worker
   reaches the dashboard. So once the key is confirmed, the status call asks
   the worker for `/api/status` with the worker's own key. The page then
   shows whether the dashboard reaches the worker at its address. An expired or revoked token says
   so and offers a new command, and so does a used token whose worker was
   removed. The panel holds one token, and a reply for an earlier token is
   dropped.

The existing Desktop instructions and the shared key reveal stay where they
were, above the wizard.

---

## Rollout

| Step | Ships | Risk |
|---|---|---|
| 1 | `upgrade_mode` (dashboard), `CASHPILOT_UPGRADE_MODE` (worker), newest release per worker on the fleet page and the update card | Low: a new refusal on an existing path, plus read-only fields |
| 2 | Enrollment tokens: table, owner API, heartbeat check, worker variable | Medium: a new way to enrol, covered by the tests above |
| 3 | The wizard in Add a box | Low: UI over steps 1 and 2 |

Each step is its own pull request. All of them ship in the next release.
