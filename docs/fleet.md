# Multi-Node Fleet Management

For power users running services across multiple servers, CashPilotClub supports a federated architecture where a single UI aggregates data from workers deployed on each server.

Each Docker host runs one CashPilotClub worker, under one dashboard. A worker manages every container on its host that carries CashPilotClub's labels, so a second CashPilotClub install on the same host would see and control the first one's earners ([One CashPilotClub per Docker host](getting-started.md#prerequisites)).

## Topology

```mermaid
graph TB
    UI[CashPilotClub UI<br>Port 8080<br>Dashboard + Earnings + Catalog]

    W1[Worker: server-a<br>Port 8081<br>Bandwidth services]
    W2[Worker: server-b<br>Port 8081<br>Storj + Compute]
    W3[Worker: server-n<br>Port 8081<br>DePIN services]

    W1 -->|Heartbeat every 60s| UI
    W2 -->|Heartbeat every 60s| UI
    W3 -->|Heartbeat every 60s| UI

    UI -->|Deploy/Stop/Restart| W1
    UI -->|Deploy/Stop/Restart| W2
    UI -->|Deploy/Stop/Restart| W3

    W1 --- D1[Docker Engine]
    W2 --- D2[Docker Engine]
    W3 --- D3[Docker Engine]
```

## Worker Communication

Workers use **REST HTTP** to communicate with the UI:

- **Heartbeats** (worker → UI): Every 60 seconds, each worker POSTs to `/api/workers/heartbeat` with its container list, system info, and status.
- **Commands** (UI → worker): The UI sends deploy/stop/restart/remove requests to the worker's HTTP API (port 8081).

Workers must be reachable from the UI for commands. The UI must be reachable from workers for heartbeats.

A worker can add [LAN miner readings](mining-devices.md) to its heartbeat. Fleet shows the last reading from each miner you list on that worker.

### Importing earnings a client collected on its own

`POST /api/workers/earnings-import` lets a client that has been reading a
provider account by itself (CashPilotClub Desktop, typically, before it was paired)
hand that history to the UI, so the fleet view shows the complete picture rather
than starting from the day of pairing.

```http
POST /api/workers/earnings-import
Authorization: Bearer <this worker's own key, not the shared enrollment key>
Content-Type: application/json

{
  "client_id": "desktop-laptop",
  "readings": [
    {"slug": "honeygain", "balance": 12.4, "date": "2026-07-01", "currency": "USD"},
    {"slug": "mysterium", "balance": 88.0, "date": "2026-07-01", "currency": "MYST", "fx_rate_usd": 0.41}
  ]
}
```

It answers:

| Status | Meaning |
|---|---|
| `200` | `{"status": "ok", "imported": N, "skipped": [...], "source": "<client_id>"}` |
| `400` | `client_id` was missing or blank |
| `401` | the key is wrong or revoked |
| `403` | this worker is not fully enrolled yet; send a heartbeat first, then retry |
| `422` | The body contains an invalid reading or more than 2000 readings. Each date must be a real `YYYY-MM-DD` day on or before today in UTC. The `balance` and any supplied `fx_rate_usd` must be finite. |

The server stores each authenticated source separately. Only an owner can
link accounts. A worker cannot select a canonical account or supply another
source. A shared enrollment key cannot import readings.

`date` must be `YYYY-MM-DD` and a real calendar day. It is not free text: both
delta readers order by it, so a differently shaped date sorts into the wrong
place in its own series and the readings either side then difference against the
wrong neighbour, silently and only in the earned figure. A request may carry at
most **2000 readings**; send larger histories in chunks.

`balance` and `fx_rate_usd` must be finite. JSON has no `NaN` or `Infinity`, but
Python's parser accepts them, and one `NaN` balance poisons every earned figure
taken from that series: every comparison against it is false, so the clamp
misbehaves silently and the account total becomes `NaN`. They are rejected with
`422`.

Unknown slugs come back in `skipped` as a **distinct, sorted** list, so a year of
one unrecognised platform is reported once rather than 400 times.

### Mapping earnings accounts

An account can have more than one observer. If two machines each report USD
10, 11 and 12 for one provider, keeping the two accounts separate gives USD
24 in current holdings and USD 4 earned. After the owner links the two
observers for all history, those figures are USD 12 and USD 2. Matching
amounts, dates or UUIDs never create a link.

**Client contract.** A server that understands account IDs returns
`"earnings_account_ids": true` at the top level of a successful heartbeat.
Wait for this signal before importing tagged readings. Older servers can
ignore unfamiliar fields. Each element of `readings` can include an
`account_id`, for example `"f14ab15a-8876-471d-b7e5-2bb99e249f60"`. Generate a
random lowercase UUID v4, persist it across restarts, and use a new one
when switching accounts. Never derive it from a login, login hash, secret
or address. Omit the field for historical rows whose identity is unknown.
An invalid supplied ID rejects the batch. The import accepts only the
worker's own key. The provider, authenticated source, local account ID and
UTC date identify a reading. A later upload updates that day's close.
`imported` includes accepted retries.

**How readings count.** A tagged account starts independent of every other
source. Legacy observations without an ID keep separate accruals per source
and a single current snapshot per provider. On the latest UTC day, the
untagged row with the highest database ID wins. When a source starts sending IDs,
its older untagged balance stops contributing to current holdings. Historical
accruals stay untouched. To continue an old series, review and link the
legacy and tagged streams. The next login setting change on the server
retires its old balance and starts a fresh stream. On token-only providers
a credential replacement can also start a fresh stream. Compare the dates
and IDs before linking it back.

For each mapped account and UTC day, CashPilotClub uses the server observation
first, then a running earnings counter if available, then a stable order of
sources and account IDs. A fallback-only day can supply the balance. When a
server counter resumes, the increase already counted during the gap is
deducted. Accruals use differences in the same native unit, with drops
clamped separately per account. A currency change starts a baseline. A
missing price breaks the USD baseline. Native exports can still contain
amounts with unknown USD value. Holdings in different currencies stay
separate. A pooled balance cannot establish cashout eligibility.
The payout progress response and each breakdown row's `cashout` object
report `projection_balance`, the largest individual balance used to compare
with the minimum. The displayed total still includes all accounts.

If an observer separates and reports late, its first gain starts from the
group's last reading before the effective date. The continuing group's
later gains belong to that group alone. Retention keeps the opening
reading for each retained interval, even if a different observer supplied it.

Python workers return a persistent random ID for each managed service copy
from `GET /api/node-earnings`. The server records the reporting worker and
provider alongside its node observation. Individual nodes are additive
components of the server account. Only the combined balance and cumulative
counter enter account reconciliation. Old workers can omit the ID.

**Owner API.** Use the dashboard's owner authentication for all three routes.

1. `GET /api/earnings/accounts` returns `accounts` with a registry `id`,
   `platform`, safe `source` label, local `account_id` (null for legacy),
   `first_date`, `last_date`, `balance`, `currency`, current `canonical_id`
   and any `pending_canonical_id` and `pending_date`.
2. `POST /api/earnings/accounts/preview` takes
   `{"ids":["<registry id>","<registry id>"],"scope":"history"}`.
   Select all streams that belong together, up to 256 for one provider.
   Selecting one gives it a separate account. Unselected streams keep
   their rules. The read-only response contains a `token`, `effective_date`,
   `before`, `after` and a `changes` array with the affected UTC days and
   their before and after figures. Top-level figures cover this provider's
   current `balances` by currency and retained `accrued_usd` and
   `accrued_native`. Daily figures cover that day's readings and gains.
   `unpriced` lists providers with missing prices, excluding points that have no USD price by design. USD totals exclude
   unpriced intervals.
3. To accept, POST the same selection with the returned `token` and
   `"approve":true` to `/api/earnings/accounts/apply`. Success returns
   `{"ok":true}`. A stale or reused token returns `409`. Preview again
   after changes to the provider's readings, mappings, owner, UTC day or
   selection, or after 15 minutes. Applying replaces the selected rules
   atomically and keeps the original readings.

Choose `"scope":"future"` for a rule starting tomorrow UTC. It leaves
previous days and their exports unchanged and replaces any scheduled rule
for the selection. A history decision replaces both historical and scheduled
rules for those streams and includes later imports of older dates. Review
the preview before applying, particularly for periods already exported.
Changing a mapping cannot recover rows that have expired under retention.

## Setting Up the Fleet

### Main server (UI + local worker)

Use `docker-compose.yml` on your main server to run both the UI and a local worker (uncomment the `8443` fleet TLS port if remote workers connect over TLS):

```bash
docker compose up -d
```

### Adding remote workers

On each additional server, deploy only a worker pointing back to the UI, with
its Docker socket proxy. `docker-compose.worker.yml` is that file:

```bash
curl -fsSLO https://raw.githubusercontent.com/GeiserX/CashPilot/main/docker-compose.worker.yml
cat > .env <<EOF
CASHPILOT_UI_URL=http://main-server:8080
CASHPILOT_API_KEY=your-shared-api-key
CASHPILOT_WORKER_NAME=server-b
CASHPILOT_WORKER_URL=http://server-b:8081
CASHPILOT_WORKER_BIND_ADDR=100.x.y.z
EOF
docker compose -f docker-compose.worker.yml up -d
```

`CASHPILOT_UI_URL` is the UI's published host port (`CASHPILOT_UI_PORT`).
The worker must reach the UI, and in Docker Compose the UI listens only on 127.0.0.1 by default.
On the main server, set `CASHPILOT_BIND_ADDR` to its LAN or Tailscale
address ([configuration](configuration.md#compose-level)).
The dashboard then no longer answers on 127.0.0.1, so an SSH tunnel to it
must name that address: `ssh -L 8080:<that address>:8080 <your-server>`.
If you set `CASHPILOT_UI_PORT`, use that port in place of the second `8080`.
`CASHPILOT_WORKER_BIND_ADDR` is this server's private or VPN address, never
`0.0.0.0` or a public IP. To use the in-app update, also add
`CASHPILOT_COMPOSE_DIR=$PWD`, and set **Updates from CashPilotClub** to **Allowed**
for this server in **Settings**, **About and updates** (every server starts in
**Announce only**). It is opt-in because it lets containers bind the
compose folder through the proxy, which weakens it
([what that costs](security-defaults.md#docker-socket-proxy)). Without it,
update the worker with `docker compose pull && docker compose up -d`.

!!! important "CASHPILOT_WORKER_URL"
    Set this to the address the UI should use to reach this worker (e.g. its LAN IP or Tailscale MagicDNS name, port 8081). Without it, the worker auto-detects its own outbound IP, which inside a container is often the Docker bridge address -- unreachable from the UI on another host.

!!! important "API Key"
    The `CASHPILOT_API_KEY` must be identical on the UI and all workers. It is the **enrollment key** each worker uses on first contact; after that, each worker uses its own automatically-issued key. A server added with a one-time token needs no shared key at all ([how](#add-a-server-with-a-one-time-token)).

### Add a server with a one-time token

A new server can enrol with a one-time token in place of the shared key, so
its setup command holds no key that lasts. On the fleet page, open **Add a
box** and fill in **New server, with a one-time token**:

- **Server name**: letters, digits, dots, hyphens or underscores.
- **This dashboard's address**: how the new server reaches this dashboard,
  `http(s)://host[:port]`. Plain http works only with a private address.
- **The new server's private or Tailscale IPv4 address**: where its worker
  listens (`CASHPILOT_WORKER_BIND_ADDR`). Never a public address.
- **Its host name** (optional): a private name for that address, which the
  dashboard then uses to reach the worker.
- **Updates from CashPilotClub**: **Announce only** or **Allowed**. **Allowed**
  also adds `CASHPILOT_COMPOSE_DIR` to the server's `.env`.

**Make the command** shows a block to paste into a shell on the new server, in
the folder that should hold CashPilotClub. It creates a `cashpilot-worker` folder,
downloads the worker compose file of this dashboard's release (of `main` for
a development build), writes the
`.env` with the token and starts the worker. It stops before it changes
anything when a `cashpilot-worker` container already runs on that server. The
panel then follows the new server: its first heartbeat, its first heartbeat
with its own key, and whether this dashboard reaches it on port 8081.
**Revoke the token** in the panel cancels it while nobody has used it. The panel
shows one token at a time. If you leave a token behind, by reloading the page
or with **Another server**, and no server uses it, it stops working when its
hour ends. A server that used it can still fetch its key again with it, as the
list below says.

To set a server up by hand instead, put `CASHPILOT_ENROLL_TOKEN` in its `.env`
and leave `CASHPILOT_API_KEY` out.

- Only the owner can make a token. The token is shown once, and the
  dashboard keeps only its SHA-256.
- A token enrols one new server, once, within an hour of being made. It never
  enrols a server the dashboard already lists.
- The server's first heartbeat presents the token and gets the server's own
  key back, as with the shared key. If that reply is lost, the same server gets
  the same key again until it uses it, for up to 24 hours.
- The dashboard never sends the shared key to a server a token enrolled. Until
  the server's first heartbeat with its own key, commands to it wait.
- The owner can revoke a token nobody has used. To undo an enrolment, remove
  the server on the fleet page. That also frees the old token's hold on the
  server's client id.
- If the dashboard loses the stored key of a server a token enrolled (a new
  encryption key, a restore), the shared key cannot enrol that server again.
  Remove it and add it with a new token.
- The dashboard makes no token while it has no fleet key, because every
  heartbeat after the first needs it.

The server's update mode is part of the token: **Announce only** or
**Allowed**, written for that server when it enrols
([updates from the dashboard](#updates-from-the-dashboard)).

A token can expire, be revoked or be used by another server. A worker that
holds such a token logs how to recover: make a new token and put it in
`CASHPILOT_ENROLL_TOKEN` in the server's `.env`. Then run
`docker compose -f docker-compose.worker.yml up -d` in that folder, with the
same `-f` options you started it with. That recreates the worker with the new
value. A plain restart keeps the old one.

## Why the UI and worker have separate data directories

The shipped compose files give each its own `/data` volume (`cashpilot_data`
for the UI, `cashpilot_worker_data_owned` for the worker), and that is a security
boundary, not tidiness.

The worker drives Docker. With the raw socket **that is root on the host**:
anything that can talk to it can start a privileged container and read any file
on the machine. The shipped compose files put a
[socket proxy](security-defaults.md#docker-socket-proxy) in between, which
refuses that and, with owner isolation, keeps the worker to the containers and
volumes it created, so it cannot read the UI's files or mount its volume
([what it can still reach](security-defaults.md#docker-socket-proxy)). The
UI's `/data` holds `cashpilot.db` and `.fernet_key`: the credential
store and the only key that can decrypt it.

Keeping them apart means a compromised or misbehaving worker cannot simply read
every provider password you have entered. It does not make the worker safe to
expose (a worker with the Docker socket is as privileged as the host, which is
why its API is unpublished or bound to loopback by default in Docker Compose), but it does stop one component's
blast radius from automatically including the other's secrets.

**`/fleet` is shared, deliberately.** It holds only the enrolment key, which both
sides need by definition.

!!! warning "Do not consolidate them"

    Merging the two into one volume is the obvious simplification when tidying a
    compose file, it looks harmless, and it silently removes the boundary.
    `tests/test_beads_batch_69.py` fails if anyone does, including if the UI
    ever gains the Docker socket, which is the premise the whole argument rests
    on.

## Authentication

CashPilotClub uses **per-worker fleet keys** (since v1.0.0). The shared `CASHPILOT_API_KEY` is only a bootstrap/enrollment credential; each worker then gets its own key.

- Set `CASHPILOT_API_KEY` on the UI and all workers (or let the UI + co-located worker auto-generate one via the `/fleet` volume).
- A new server can use a one-time token in place of the shared key ([how](#add-a-server-with-a-one-time-token)).
- **Enrollment:** a worker's first heartbeat authenticates with the shared key. The UI issues that worker its own unique key (stored encrypted on the UI, and returned once). The worker persists it under its private `/data`.
- **After enrollment:** the worker authenticates every heartbeat with its own key, and the UI calls that worker with the same key. The shared key **no longer works** for an enrolled worker, so a leaked worker key only affects that one worker, and no worker can impersonate another. The worker sends its next heartbeat at once, with its own key.

The fleet key is **never sent to the browser on page load**. The fleet dashboard reveals it only on an explicit, owner-only action (the **Reveal API Key** button), and copy-to-clipboard fetches it the same way.

!!! warning "Security"
    Keys grant container-management access: treat them as sensitive credentials, and never expose worker APIs (port 8081) to the public internet. See the [v1.0.0 upgrade steps](upgrading.md#v100-per-worker-fleet-keys) if you are moving an existing fleet.

### Plain HTTP only on your own network

Every heartbeat carries the worker's key, and every command from the UI carries it too. That key deploys containers on the worker. So neither side sends it over plain `http://` to an address that could be on the public internet:

- The worker sends nothing to a `CASHPILOT_UI_URL` that is `http://` to a public host.
- The UI sends no command to a worker whose `CASHPILOT_WORKER_URL` is `http://` to a public host.

`https://` works with any host. Plain `http://` works only with a host that cannot be on the public internet:

- `localhost`, or an IP in `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16` or `100.64.0.0/10` (Tailscale)
- IPv6 `::1`, `fc00::/7` or `fe80::/10`
- a single-label name, such as `cashpilot-ui` or `nas`
- a name under `.local`, `.lan`, `.home.arpa`, `.internal` or `.ts.net`

CashPilotClub Desktop and the Android app use the same list. This check reads the host as written in the URL and does not ask DNS, so a public name such as `nas.example.com` counts as public even when your router resolves it to a LAN address. Use the box's IP or one of the names above instead.

Desktop makes a second check when it sends a key over plain `http://`: a command to a worker, or a heartbeat to the server it joined. It looks the name up and connects only to an address in the list above. If a name such as `nas` leads only to public addresses, Desktop sends nothing. It also sends nothing to a cloud metadata address, and no command to a worker whose name leads to a loopback address (`127.0.0.0/8` or `::1`) or to `0.0.0.0` or `::`. It does not check whether the name leads to the LAN or Tailscale address of the computer that Desktop runs on. These requests use no proxy.

When a URL is refused, CashPilotClub says why and what to change:

- **A refused `CASHPILOT_UI_URL`.** The worker logs an error once at start, its status page on port 8081 shows the reason, and `/api/health` answers `503` with the reason in `error`, so Docker marks the container unhealthy. The worker does not appear in the UI until you fix the URL and recreate the container.
- **A refused worker URL.** The worker still reports in. On the Fleet page its row has a **plain HTTP refused** flag with the reason, and every deploy, start, stop or logs request to it fails with the same message.

To fix it, give the box an `https://` address (a reverse proxy with a certificate in front of it), or reach it through its LAN or Tailscale address.

### The fleet port

The UI listens on a second port for boxes, the fleet port (`CASHPILOT_FLEET_PORT`, default `8443`). It speaks TLS 1.3 only and answers only `POST /api/workers/heartbeat`, `POST /api/workers/earnings-import` and `POST /api/workers/retire`, with the same keys as on `8080`. Every other path answers `404`, so the dashboard is never on it.

- **The UI's key.** At first start the UI makes its own Ed25519 key in `/data/.identity_key`. The Fleet page shows its id under **Add a box**, and the block you copy there carries it as `CASHPILOT_UI_KEY`, next to `CASHPILOT_UI_FLEET_URL=https://<this host>:8443`. A worker that has both lines talks only to your UI once you [paired it](#pin-a-worker-to-this-server), so no other machine can pose as your UI to it. Desktop does not check the key yet. From the Android app release after 1.1.0, a phone checks it when you give it the key ([A phone on the fleet port](#a-phone-on-the-fleet-port)). The certificate is self-signed on purpose: the id is the check, not a certificate authority.
- **Back up the key file.** Keep `/data/.identity_key` with your other UI backups ([Backing up and restoring](backup-restore.md)). A UI restored with it keeps its id. A UI without it makes a new id, and every box that checks the id must be given the new one.
- **A broken key file closes the fleet port only.** If `/data/.identity_key` exists but is not a valid key, the log names the file, the Fleet page says why, and CashPilotClub never replaces the file by itself. Restore it, or delete it and restart for a new id. A key file CashPilotClub cannot read (wrong owner or mode) closes the port the same way: fix its owner or mode and restart. So does a key file other users can read when CashPilotClub cannot make it private: run `chmod 600` on it, or `chown` it to the user CashPilotClub runs as, and restart. The dashboard and `8080` keep working.
- **Behind a reverse proxy, pass the port through as TCP.** A proxy that ends TLS on the fleet port replaces the UI's certificate with its own, and a box that checks the id then refuses it. Use TCP passthrough (Caddy's layer4, nginx `stream`, Traefik TCP routers), or let boxes reach the port directly.
- **Publishing it.** In 4.0 it is opt-in: the compose files carry its line under `ports:` commented out, and publish it next to `8080` on `CASHPILOT_BIND_ADDR` once you uncomment it. `CASHPILOT_FLEET_PORT` moves it and is the same number on the host and in the container. `CASHPILOT_FLEET_PORT=off` keeps it closed when set as a container variable (`docker run -e`, Unraid) or outside Docker; in a compose install, leave its line under `ports:` commented instead.
- **An install updated in place does not publish it yet.** The update keeps your own compose file, and a compose file from before this release has no `8443` line. To open the port, add two lines to the UI service, one under `ports:` next to the `8080` line and one under `environment:`, then run `docker compose up -d`. The second line passes the same number into the container, so a port you move in `.env` matches inside and out:

    ```yaml
    ports:
      - "${CASHPILOT_BIND_ADDR:-127.0.0.1}:${CASHPILOT_FLEET_PORT:-8443}:${CASHPILOT_FLEET_PORT:-8443}"
    environment:
      - CASHPILOT_FLEET_PORT=${CASHPILOT_FLEET_PORT:-8443}
    ```

    If another program on the host already uses that port, Docker does not start the container at all, dashboard included. A busy port inside the app only closes the fleet port. Pick a free number for `CASHPILOT_FLEET_PORT` in `.env`, never the dashboard's own port.

#### Pin a worker to this server

By default a worker and your UI talk over plain HTTP, and the Fleet page shows it as **Legacy (unpinned HTTP)**. When you pair them, each side checks the other's key on every connection, in both directions, and refuses plain HTTP. Pairing is your choice, per worker. The earners on that machine keep running through all of it.

1. Publish the fleet port (above).
2. Add the `CASHPILOT_UI_KEY` and `CASHPILOT_UI_FLEET_URL` lines from **Add a box** to the worker's settings and recreate the worker container. The worker keeps reporting as before, and its row shows an id.
3. Compare that id with the one in the worker's log: `docker logs <your worker container>`. If they are the same, press **Pair**. You have 30 minutes until the next report, which comes within a minute.

The row then says **Pinned**. If it says **Not pinned: port 8443 closed**, the worker could not reach the fleet port and still reports over plain HTTP.

A new worker that joins over the fleet port is pinned by its second report. If it went offline before that report and comes back after more than 24 hours, it waits until you press **Pair**.

**To go back**, press **Back to Legacy** on the row, and run `docker exec <your worker container> cashpilot unpair` on the worker's machine. The command also works while the worker cannot reach your UI. The worker keeps its key, so a key that somebody read on your network before the pairing works for them again. To give the worker a new key, remove it on the Fleet page instead: it joins again with a new one.

**Before you take a paired worker or the UI back to 4.0**, go back to Legacy first. If you did not, the side that still knows the pairing refuses plain HTTP. The Fleet page and the worker's log say which of the two steps above is missing.

**A copied data folder is refused.** Two workers cannot share one `/data` folder. The first one keeps its row, and the page names the address of the second one. Give that one an empty data folder.

#### A phone on the fleet port

The [Android app](https://github.com/GeiserX/CashPilot-android) checks the UI's key from the release after 1.1.0 on. In the app's server settings:

- **Server address:** the value after `CASHPILOT_UI_FLEET_URL=` from **Add a box**, with `<this host>` replaced by the server's LAN or Tailscale address, for example `https://192.168.1.10:8443`.
- **API key:** the shared key, as before.
- **Server key:** the value after `CASHPILOT_UI_KEY=`.

The phone then talks TLS 1.3 to the fleet port and sends a report only after the UI's certificate chain proves it holds that key. It needs no certificate authority and checks no host name, so a LAN address works.

The phone must reach the port. `CASHPILOT_BIND_ADDR` defaults to `127.0.0.1`, which no phone can reach: set it to the server's LAN or Tailscale address in `.env`, as for remote workers, then run `docker compose up -d` so the UI container is recreated with it. A phone away from home reaches it over a VPN back to that address, such as Tailscale or WireGuard.

Port `8080` keeps answering the two box routes too, so workers and phones that use `CASHPILOT_UI_URL` work as before. The design and what comes next are in [Fleet transport](fleet-transport.md).

## Fleet Dashboard

The **Fleet** page lists every box:

- each worker with its system, worker version and last report, shown in red once it stops reporting;
- its wall power draw in watts, which the [Running costs](#running-costs) block weighs against what the machine earned in the last 30 days;
- the containers it reported or, for a phone running the [Android app](https://github.com/GeiserX/CashPilot-android), its earning apps. A box that stopped reporting keeps its last known list, greyed out;
- the newest release on that box's own track ("v3.4.5 available") when the box runs an older one. CashPilotClub only announces it. Updating stays your step: in **Settings**, **About and updates** for a box set to **Allowed**, or with your own pipeline (see [Updates from the dashboard](#updates-from-the-dashboard));
- **Check isolation** on Docker workers that support it ([what it tests](isolation-check.md)) and **Remove**;
- **Add a box** at the bottom, with the environment variables for the next worker. The owner also gets **New server, with a one-time token**, which writes the whole setup command ([how](#add-a-server-with-a-one-time-token)).
  A computer with [CashPilotClub Desktop](https://cashpilot.club/download/) can join using the **Add a box** block. Sign in as the CashPilotClub owner and press **Copy** under **Add a box** to fetch and copy the enrollment key with the rest of the block. In Desktop, pick **Join my CashPilotClub** (on first run, or in Settings under **How this computer runs**) and paste the block into **Paste from Add a box**.

  When a Desktop joins, the balances it has recorded go to the server. The payouts you recorded in Desktop do not. Compare them with the payouts that the server already has, for example from an earlier join. Enter only the missing ones on the server, with **Record a cash-out** on the page of each service. A payout that you enter twice counts twice. If the Desktop was joined to this server before, first press **Remove** on its old row here. Until the old row is gone, the server refuses it, even with the right key.

  A joined Desktop shows the **Desktop** tag. **Desktop 4.0.x reports to the server, but the server cannot control it yet.** Deploy, Stop, Restart, Logs and **Stop on all servers** do not work on its copies, and it has no switch for this. The dashboard shows it as **Desktop, reports only**, its buttons there are off and say why, and you add, start and stop services in its own app. Control from the server comes back with a later 4.0 version. Desktop 2.3.0 still has it, so stay on 2.3.0 if you need it.

  **With Desktop 2.3.0**, you deploy services to it, and use Stop, Restart, Logs and **Stop on all servers** on its copies, as on a Docker worker, while its dashboard switch **can start and stop services on this computer** is on. The switch is on by default on a new install, and off after an upgrade from Desktop 1.x. A Desktop takes these commands only from CashPilotClub 3.0 or later. CashPilotClub sends it only the key it gave that Desktop when it joined, never the shared key. The Desktop runs the image its own catalog pins, one copy per service, and refuses to delete data that cannot be recovered. Before a deploy, CashPilotClub asks the Desktop which container the deploy would replace. If a container holds the service's name, even one that no CashPilotClub made, CashPilotClub asks you before it replaces it, and the Desktop replaces only the container you approved. A Desktop without this check gets no deploy, and CashPilotClub asks you to update it to 2.0.0 or newer. When it sends no address to take commands at, it also shows **Desktop, reports only**: with the switch off, on Windows before you allow it through Windows Firewall on its dashboard, or with no private network or Tailscale address. It reports what runs there, its buttons on the dashboard are off and say why, and you add services in its own app. A deploy asks it for one copy only; copies you add on that computer stay there. A deploy through a proxy is refused for a Desktop: add that copy in CashPilotClub Desktop on that computer.

  **With every version**, a deploy that names no worker still goes to the one Docker worker. The update card lists Docker workers only. You update a Desktop by hand from the [download page](https://cashpilot.club/download/).

### Updates from the dashboard

Each Docker worker has an update mode, set in **Settings**, **About and
updates** with **Updates from CashPilotClub**:

- **Announce only** (the default): the Fleet page and the card show the newest
  release, and CashPilotClub never asks this worker to update.
- **Allowed**: the card offers the update for this worker. It runs
  `docker compose pull` and `docker compose up -d` from a helper container, for
  the CashPilotClub services of the worker's own compose project. It applies the
  compose file as it is on disk and never edits it. With the shipped files,
  that is the newest patch of the series they pin.

Removing a worker on the fleet page drops its mode. If the same server joins
again, it starts at **Announce only**.

If your own pipeline (GitOps) updates a server, lock it on the server: set
`CASHPILOT_UPGRADE_MODE=announce` in the `.env` next to its compose file and
recreate the worker. That worker then refuses every update the dashboard asks
for, whatever its mode says, and the card shows it as locked. Any value other
than `announce`, `managed` or empty locks it too. The lock needs a worker that
knows it, from the release after 3.4.0 on. An older worker ignores the
variable.

![The Boxes table on the Fleet page: three Linux boxes reporting, one offline box with its last known containers greyed out, and an Android phone listing its earning apps](images/screenshots/fleet-phone.png)

Starting, stopping, restarting and viewing logs happen on the **Dashboard**. There, a service running on several workers shows an expandable row with one sub-row per instance; the main row shows the average CPU and memory (prefixed with `~`), and each sub-row its own figures and buttons.

### Running costs

The **Running costs** block shows earnings for the last 30 days and estimates electricity costs for fleet machines and tracked devices. Enter your electricity price and currency at the top of the block. Set each machine's wall draw in the Boxes table: a machine without one says so in its **Power draw** column, with **Set in Boxes** to jump to the field.

- **Tracked devices.** If you track a mining pool or GPU service, enter the total wall draw of all equipment on that account in its **Device** row. Leave the field empty if you do not know the draw. The electricity cost and net stay unknown. Pool figures show what accrued during the period.

- **Break-even tariff.** If you pay per kWh and CashPilotClub knows the machine's draw and earnings, its row says "Earns more than its electricity below 0.069 EUR/kWh". That is the electricity price at which the machine's earnings exactly cover its power. If you pay less, it makes money. If you pay more, it costs you money. The line shows before you enter a price, in the currency of your tariff setting (in USD when no exchange rate is available). With a price entered it adds "(you pay 0.250)" so you can compare. A machine that earned nothing in the window loses money at any price, so its break-even is 0. A machine whose services have no earnings reading at all (no collector, no credentials or no exchange rate) shows no break-even, because CashPilotClub does not know what it earned.
- **Every figure rests on the watts you typed.** CashPilotClub measures no power. Read the draw from a plug meter or the machine's spec, and expect the figures to be only as good as that number.
- **Per-service figures start from the same watts.** CPU-based services, including CPU miners, split the machine's draw by CPU use. Their shares never add up to more than the typed draw. Without that value, the split falls back to a 65 W estimate or a configured host TDP. `/api/earnings/net` shows a service's break-even when its CPU share is at least 5 W or you enter its whole-device draw.
- **Fixed-price hosting.** Select **Not billed per kWh** in the machine's Boxes row and save. Fleet leaves out its electricity cost and break-even tariff. Clear the checkbox to restore these figures from the saved draw. Enter the hosting fee as its rent, or Fleet shows no net for the machine.
- **Rent.** If you rent the machine, such as a VPS or a rented server, type its monthly rent in its Boxes row and save. The field shows the currency it uses: your tariff's currency, or your display currency if you have set no tariff currency or price. The rent is saved with that currency and keeps it, so a later change to the tariff currency does not change what a saved rent means. To change a rent's currency, clear the rent and save, set the tariff currency, then type the rent again and save. To pick a currency without a price per kWh, type only the currency in the tariff setting and save. If a price is stored and you empty the price field, that save removes the price, so electricity is no longer counted. Fleet takes the rent off what the machine earned: gross − rent = net. A machine with a rent and a per-kWh bill pays both: gross − (rent + electricity) + heat = net. A row with a rent shows no break-even tariff, because that figure assumes electricity is the only cost. A machine billed per kWh with no price or draw yet counts its rent, and its net says it is before electricity. Until CashPilotClub reads what a rented machine earns, its row gives no verdict, and the fleet total leaves it out of the net. With no exchange rate to USD, the machine's cost shows as unknown. Per-service figures leave the rent out, because it belongs to the whole machine. Leave the field empty when there is no rent.
- **Heat credit.** A miner turns all the power it draws into heat. If that heat replaces heating you pay for, press the button in its **Heat** column (it names what the heat replaces, or "None") to open the heat form under its row. Pick what it replaces (electric resistive heating, a heat pump with its COP, or a fuel with the cost of one kWh of heat in your tariff currency) and tick the months you heat. No months are ticked for you, and a heat source without months is not saved. The credit is part of the net, and the **Net** column shows it under the figure as "incl. heat": gross − electricity + heat = net. A kWh of heat is never worth more than your tariff, because a resistive heater could always make it at that price, so the credit never exceeds the electricity cost. A machine on fixed-price hosting gets no credit. The credit counts the days of the last 30 that fall in your ticked months. The break-even line adds the price below which it pays in your heating months. The credit assumes all its heat replaces heating you pay for during those months. If the room overheats, that heat is wasted and the credit is too high.
- **Expected earnings (Bitcoin pools).** When a Bitcoin pool reports your hashrate with the balance (today OCEAN, over its last 5 minutes), the pool's row adds what that hashrate should earn in 30 days. Next to it is what the pool credited, compared with the estimate for the same days: a pool tracked for 3 days is compared over those 3 days, never against the 30-day figure. Days next to a reading with no exchange rate count in neither figure. CashPilotClub works it out from the network difficulty and the average reward of the last 144 blocks, read from the Bitcoin endpoint of the [Payouts lookup](onchain.md#choose-where-the-lookup-goes) (mempool.space by default). It is an estimate before the pool's fee, not money the pool owes you: luck, the fee and how the pool shares rewards move the real figure up or down in any month. It uses the pool's latest reading, so a short burst or dip in hashrate moves it too. If that read fails, the row shows no estimate until the next good read. If the network figures cannot be read, the row says so and shows no expected amount. Other coins get no estimate yet.

## Budgeting a small box

Earners differ a lot in what they use. Measure before you decide what runs
where, rather than spreading every service over every box.

**The usual heavy ones.** The catalog's memory caps (`docker.resources.mem_limit`
in each `services/*/*.yml`) are limits, not usage, but they show the spread:

| Kind | Examples | What it costs |
|---|---|---|
| Storage nodes | Sia (hostd), Storj | The highest memory caps (4 GB and 2 GB), steady disk I/O, a large data disk |
| Relays and VPN exits | Anyone Protocol, Mysterium | Memory caps of 1.5 GB and 768 MB, CPU that rises with traffic. Mysterium's published UDP ports also run `docker-proxy` processes outside its container ([what each port costs](mysterium-fence.md#what-each-port-costs)) |
| GPU compute | Salad, Vast.ai, io.net | The whole GPU, plus CPU and memory while a job runs |
| Most bandwidth earners | Honeygain, EarnApp, Traffmonetizer | Memory caps of 128 to 256 MB |

A [proxied copy](proxies.md) adds its earner; the box runs one tunnel container
per proxy, shared by every copy through it.

**Measure on the box.** The **Dashboard** shows each container's CPU and
memory, refreshed every few minutes, for the services it reports; earners
you started outside CashPilotClub may not show there. For a snapshot of everything
at once:

```bash
docker stats --no-stream --format 'table {{.Name}}\t{{.CPUPerc}}\t{{.MemUsage}}'
```

It lists every running container, including earners you started outside
CashPilotClub. CPU is per core: `100%` is one full core. Take a few snapshots at different
times of day, since bandwidth earners and exits are busiest when someone is
buying traffic. `docker stats` counts only what runs inside containers, so
also look at the host as a whole (`free -m`, `uptime`) and at the CashPilotClub UI
and worker themselves ([Memory](configuration.md#memory)).

**Then decide.** Put storage nodes and GPU work on the machine with the disk
or the card. Keep a small box to the light earners. When what you want from a
small box at another site is its IP rather than its hardware, make it an exit
node instead of a worker
([A second site as an exit node](proxies.md#a-second-site-as-an-exit-node-instead-of-a-worker)).

## Cross-Subnet Workers

If the worker and UI are on different subnets (e.g., connected via Tailscale):

1. The UI server must advertise its subnet: `tailscale set --advertise-routes=<UI-subnet>`
2. The worker server must accept routes: `tailscale set --accept-routes=true`
3. The worker uses the UI's LAN IP in `CASHPILOT_UI_URL` (not the Tailscale IP)

## Offline Handling

If a worker goes offline (no heartbeat for 180 seconds; 45 minutes for an Android phone, which reports every 15 minutes):

- The UI marks the worker as offline
- Historical earnings and health data is retained
- The worker reconnects automatically when back online
- Container status updates resume immediately after reconnection

## Environment Variables Reference

### UI

| Variable | Default | Description |
|----------|---------|-------------|
| `CASHPILOT_API_KEY` | *(auto-generated via /fleet volume)* | Shared secret for worker authentication |
| `CASHPILOT_FLEET_PORT` | `8443` | The TLS port for the two box routes, beside the dashboard. `off` keeps it closed when set as a container variable or outside Docker, never in a compose `.env` (it breaks `docker compose up`). See [The fleet port](#the-fleet-port) |
| `CASHPILOT_SECRET_KEY` | *(auto-generated)* | Signing key for login sessions. Persisted at `/data/.secret_key`. **Does not encrypt credentials** |
| `CASHPILOT_ENCRYPTION_KEY` | *(auto-generated)* | Fernet key encrypting stored credentials at rest. Persisted at `/data/.fernet_key`; adopted only when that file is absent |
| `CASHPILOT_ADMIN_API_KEY` | -- | Optional separate key granting full owner access (for integrations) |
| `CASHPILOT_READONLY_API_KEY` | -- | Optional read-only key for dashboards. Reporting GETs only; refused everywhere else |
| `CASHPILOT_CAPTCHA_PROVIDER` | -- | Optional CAPTCHA on the sign-in page: `turnstile`, `hcaptcha` or `recaptcha` (v2 checkbox). Empty means off. See [Protect the sign-in page with a CAPTCHA](security-defaults.md#protect-the-sign-in-page-with-a-captcha) |
| `CASHPILOT_CAPTCHA_SITE_KEY` | -- | The provider's site key. Required when `CASHPILOT_CAPTCHA_PROVIDER` is set |
| `CASHPILOT_CAPTCHA_SECRET_KEY` | -- | The provider's secret key. Required when `CASHPILOT_CAPTCHA_PROVIDER` is set |
| `CASHPILOT_WORKER_URL_POLICY` | `permissive` | Worker URL validation policy: `permissive` (LAN + Tailscale work out of the box) or `strict` (allowlist only) |
| `CASHPILOT_WORKER_ALLOWED_HOSTS` | -- | Comma-separated CIDRs and `*.suffix` hostnames allowed in `strict` mode, e.g. `192.168.1.0/24,100.64.0.0/10,*.ts.net` |
| `CASHPILOT_WORKER_ALLOW_METADATA` | `false` | Escape hatch to permit cloud-metadata IPs as worker targets (leave `false`) |
| `CASHPILOT_NTFY_URL` | -- | ntfy topic URL for out-of-band alerts, e.g. `https://ntfy.sh/my-topic` |
| `CASHPILOT_WEBHOOK_URL` | -- | Generic endpoint receiving alert JSON (`title`, `message`, `kind`, `subject`) |
| `CASHPILOT_TELEGRAM_BOT_TOKEN` | -- | Telegram bot token (needs `CASHPILOT_TELEGRAM_CHAT_ID` too) |
| `CASHPILOT_TELEGRAM_CHAT_ID` | -- | Telegram chat to send alerts to |

### Alerts

Passive income is unattended, so an alert that only appears in an open browser tab is an alert nobody sees. Collector failures are **persisted** (they survive a restart and repopulate the notification bell) and, if any target above is configured, pushed out-of-band.

Notifications fire **only the first time** a particular failure appears: a collector that has been broken for a week does not notify every hour. When the service recovers, its stored alert is cleared, so a later failure counts as new and notifies again. With no target configured the feature is entirely inert.

### Worker

| Variable | Required | Default | Description |
|----------|:--------:|---------|-------------|
| `CASHPILOT_UI_URL` | Yes | -- | URL of the CashPilotClub UI (e.g. `http://192.168.1.10:8080`). A remote worker uses the UI's published host port, so `:8088` if the UI host sets `CASHPILOT_UI_PORT=8088`. A worker beside the UI keeps `http://cashpilot-ui:8080`, the container port on the compose network. Plain `http://` works only to a private or Tailscale host; see [Plain HTTP only on your own network](#plain-http-only-on-your-own-network) |
| `CASHPILOT_API_KEY` | Yes, unless `CASHPILOT_ENROLL_TOKEN` is set | -- | Must match the UI's API key |
| `CASHPILOT_ENROLL_TOKEN` | No | -- | A one-time token from **Add a box**, in place of the shared key. See [Add a server with a one-time token](#add-a-server-with-a-one-time-token) |
| `CASHPILOT_WORKER_NAME` | No | *(hostname)* | Display name for this worker. Recommended on Docker workers: without it the name is the container hostname, so it changes on every recreate and the dashboard label churns -- see [Worker identity](#worker-identity) |
| `CASHPILOT_WORKER_URL` | No | *(auto-detected)* | URL the UI uses to reach this worker. Set explicitly for remote/cross-host workers -- auto-detection can report an unreachable address. The UI sends no command to a plain `http://` URL on a public host; see [Plain HTTP only on your own network](#plain-http-only-on-your-own-network) |
| `CASHPILOT_PORT` | No | `8081` | Port the worker **advertises** to the UI. It does *not* change the listen port, which is fixed by the image's `CMD`; see the [configuration reference](configuration.md) |
| `CASHPILOT_ALLOWED_VOLUME_ROOTS` | No | *(none)* | Colon-separated host directories this worker may bind-mount despite sitting under a blocked system root -- see [Volume mounts](#volume-mounts) |
| `CASHPILOT_UPGRADE_MODE` | No | *(unset)* | `announce` makes this worker refuse every update the dashboard asks for. Unset, empty or `managed` leaves it to the server's mode in **Settings**, **About and updates**. Any other value also locks. See [Updates from the dashboard](#updates-from-the-dashboard) |
| `CASHPILOT_PIDS_LIMIT` | No | `512` | Max processes a deployed service container may create. Raise only if a service legitimately needs more. An unparseable or non-positive value falls back to the default |
| `CASHPILOT_WORKER_NETWORK` | No | *(detected)* | `residential` or `hosting`. Overrides the hardware-based guess -- see [Egress IP and per-IP limits](#egress-ip-and-per-ip-limits) |
| `CASHPILOT_EGRESS_DETECT` | No | on | Set to `off` to stop this worker looking up its own public IP. The fleet then reports its exit as undetermined |
| `CASHPILOT_EGRESS_IP` | No | -- | State this worker's public IP directly instead of looking it up. Must be a public address; a LAN or tailnet address is rejected |
| `CASHPILOT_EGRESS_IP_URL` | No | -- | Use your own IP-echo endpoint (must return a bare IP) instead of the public ones |

The worker also reads `CASHPILOT_DRIFT_WARNINGS`, `CASHPILOT_ISOLATION`, `CASHPILOT_FENCE_EXITS`, `CASHPILOT_CONTAINER_NETWORK`, `CASHPILOT_CONTAINER_DNS`, `CASHPILOT_CONTAINER_RUNTIME` and `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES`. They are described in the [configuration reference](configuration.md).

### Egress IP and per-IP limits

Providers count devices per **IP address**, not per machine. Honeygain treats a
second active device on a network as "network overused", and EarnApp documents
that extra devices behind one IP share a single daily cap. Two workers in one
house are two machines on your dashboard and **one customer** to the provider,
so the second one usually earns nothing.

Each worker therefore reports the public address it leaves the internet through,
and the UI can group the fleet by that address (`/api/fleet/egress-groups`)
rather than by host. Deploying a service to a machine that shares an address
with one already running it is called out before the deploy, by name.

Three things worth knowing about how this behaves:

- **A worker whose exit could not be determined is reported as undetermined,
  never as sharing.** No warning is produced for it at all. That is deliberate:
  a wrong conflict warning is worse than none.
- **Private addresses are ignored.** A LAN or tailnet (`100.64/10`) address means
  detection failed, not that the machine exits there.
- **A service with no documented per-IP limit is treated as unknown, not
  unlimited.** You are told to check the provider's terms rather than reassured.

Detection is local where it can be. The "is this a hosted machine?" hint comes
from the machine's own hardware identifiers, so nothing is sent anywhere and it
works offline; a plain hypervisor such as QEMU or VMware is **not** treated as
hosting, because a VM on a home server is a residential connection.

The public-IP lookup is the one outbound call CashPilotClub makes purely to learn
about your setup. It is a single request per hour to a public IP-echo service.
Turn it off with `CASHPILOT_EGRESS_DETECT=off`, point it at your own endpoint
with `CASHPILOT_EGRESS_IP_URL`, or skip it entirely by stating the address with
`CASHPILOT_EGRESS_IP`.

With detection off, the fleet simply reports that worker's exit as undetermined
and raises no conflict warnings for it.

Known limitation: grouping matches on the exact address, so on a **native-IPv6**
connection each machine has its own global address and no conflict is detected.
The check is therefore best-effort: it can miss a conflict, but it will not
invent one.

[Browser desktops](browser-desktops.md#one-device-per-household) have a stricter
rule: there a second device is refused, and an unknown address counts as the same
household.

### Volume mounts

A worker refuses to bind-mount host paths under system roots such as `/`, `/etc`, `/var/run` (which covers the Docker socket), `/var/lib/docker` and `/mnt`, so a fleet-key holder cannot mount the host filesystem or a co-located app's secrets into a service container.

A few services legitimately need a directory under one of those roots -- most notably **Storj**, which wants a large data directory, and on Unraid the only such path is under `/mnt/user/...`. Opt in exactly that directory:

```yaml
environment:
  - CASHPILOT_ALLOWED_VOLUME_ROOTS=/mnt/user/storj
```

Multiple paths are colon-separated. Behind the [Docker socket proxy](security-defaults.md#docker-socket-proxy), the proxy has to allow the path too: list it in `CASHPILOT_PROXY_BIND_MOUNTS` instead, which counts for both. That list is exact: it opens each path it names, never a folder under one. An entry must clear two gates:

- **Never a system path.** Anything resolving under `/etc`, `/root`, `/proc`, `/sys`, `/dev`, `/boot`, `/usr`, `/bin`, `/sbin`, `/lib`, `/run` or `/var` is refused **at any depth**, so `/run/docker.sock`, `/var/lib/docker/...` and `/etc/shadow` cannot be opted in.
- **Specific enough to be a service directory.** It must sit at least two components below the root it belongs to, so `/mnt/user/storj` is accepted while `/mnt` and `/mnt/user` (the entire Unraid array) are not.

Relative paths are refused, and refusals are logged with the reason.

!!! warning "Residual risk: allowlist only directories you trust"
    The worker resolves paths in its **own** mount namespace and cannot see the host filesystem, so a symlink created *inside* an allowlisted directory by the service that owns it resolves differently here than in the Docker daemon. Only allowlist a directory whose contents you are willing to treat as trusted, and prefer a dedicated path (`/mnt/user/storj`) over a shared one.

### Deployed-container hardening

Service containers are third-party and closed-source, so the worker deploys them with the minimum kernel surface: **all capabilities dropped**, then only the ones that service's own catalog entry declares added back. They also get `no-new-privileges`, a PID limit, and are **never** privileged: `privileged` is refused by spec validation and is not an accepted argument in the deploy path at all.

If you add a service that genuinely needs a capability, declare it in that service's YAML (`docker.cap_add`). The check is **per service**: a slug may only request the capabilities its own catalog entry declares, so adding one to one service grants nothing to the others. Today that is Mysterium's `NET_ADMIN`, `SETUID` and `SETGID` (its node configures the VPN interface through `sudo`) Bitping's `NET_RAW`, and AntGain's `SETUID` and `SETGID` (its entrypoint drops from root to the `antgain` user with `setpriv`).

### Worker identity

The UI keys each worker's row -- and its per-worker fleet key -- on a `client_id`,
persisted at `/data/.worker_id`. That file is written on first run and reused forever,
so a worker keeps its row across restarts and upgrades.

Inside a container `socket.gethostname()` is the first 12 hex characters of the container
ID, regenerated every time the container is recreated -- which is exactly what an image
bump does. A name of that shape is therefore never adopted as an identity: a worker that
finds no `/data/.worker_id` generates and persists a random one instead.

Setting **`CASHPILOT_WORKER_NAME`** keeps the dashboard label stable across recreates
(otherwise it follows the container hostname and churns on every upgrade), and gives a
worker enrolled before `/data/.worker_id` existed a durable identity to migrate on.

!!! warning "Symptom: heartbeats 401 after an upgrade"
    If a worker's identity changes, it keeps its valid per-worker key but presents it
    under an unknown `client_id`, and the UI correctly refuses it. Every heartbeat then
    returns `401 Unauthorized` and the worker drops out of the fleet -- while its service
    containers keep running and earning, so nothing else looks wrong.

    To reclaim the existing row: stop the worker, write the `client_id` the UI lists for
    it into `/data/.worker_id` (owned/readable by the container user), start it again,
    and set `CASHPILOT_WORKER_NAME` so it cannot recur. The worker logs this remediation
    itself after three consecutive rejections.

### Worker URL Validation

The UI validates every worker URL before contacting it (the URL is fetched with the fleet bearer token attached, so an unchecked URL is an SSRF risk). Cloud-metadata addresses and loopback/link-local ranges are **always blocked**, and resolved hostnames are re-checked against the same rules to guard against DNS rebinding.

- **`permissive`** (default): LAN (RFC1918) and Tailscale (CGNAT `100.64.0.0/10`) workers keep working with no configuration. Only the always-blocked ranges are rejected. A worker on a public address must use `https://`.
- **`strict`**: workers must match `CASHPILOT_WORKER_ALLOWED_HOSTS`. Entries are either CIDRs (`192.168.1.0/24`) or hostname suffixes (`*.ts.net`).

!!! important "Tailscale in strict mode"
    If you use Tailscale and enable `strict` mode, include `100.64.0.0/10` in `CASHPILOT_WORKER_ALLOWED_HOSTS` (and/or `*.ts.net` for MagicDNS names). Without it, Tailscale workers are rejected.

Both policies refuse plain `http://` to a public host, even one on the allowlist ([Plain HTTP only on your own network](#plain-http-only-on-your-own-network)).
