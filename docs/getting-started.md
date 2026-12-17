# Getting Started

## Prerequisites

- **Docker** with the **Compose v2 plugin, version 2.23.1 or newer**. Check
  with `docker compose version`. Older versions cannot read the inline config
  in the compose file. Docker Desktop includes the plugin. On a bare Docker
  Engine on Linux, install it from Docker's package repository
  (<https://docs.docker.com/compose/install/linux/>). On macOS with Colima,
  install it with Homebrew and link it as a Docker plugin:

    ```sh
    brew install docker-compose
    mkdir -p ~/.docker/cli-plugins
    ln -sfn "$(brew --prefix)/opt/docker-compose/bin/docker-compose" ~/.docker/cli-plugins/docker-compose
    ```

- A Linux, macOS, or Windows host (amd64 or arm64)
- At least 1 GB of RAM available for CashPilotClub + managed services
- **One CashPilotClub per Docker host.** See the warning below.

!!! warning "One CashPilotClub per Docker host"
    Do not run two CashPilotClub installs on one Docker host. The compose files
    use fixed container names (`cashpilot-ui`, `cashpilot-worker`,
    `cashpilot-socket-proxy`), so a second copy of the file fails on a name
    conflict. If you rename them to get past that, the two installs still
    share the host. Each worker manages every container that carries
    CashPilotClub's labels, whichever install made it. So each dashboard lists,
    stops and replaces the other one's earners. The two also share the
    `cashpilot-isolated` network, the earner names (`cashpilot-<service>`),
    their host ports and volumes such as `mysterium-data`. For a second
    install, use another host or VM. To run earners on more servers, add
    workers to one dashboard instead ([Fleet](fleet.md)).

## Quick Start

### 1. Fetch the compose file and launch

Run the [verified Docker install command](https://github.com/GeiserX/CashPilot#quick-start) in Bash. It creates a `cashpilot` folder and starts the app. Run later Compose commands from that folder.

This starts three long-running containers. Before them, a one-shot
`cashpilot-migrate` runs and exits with code 0 on every `up`, so
`docker compose ps -a` shows it as `Exited (0)`. That is normal.

| Container | Port | Purpose |
|-----------|------|---------|
| **cashpilot-migrate** | none | Runs once and exits. It moves data an older release made onto volumes the socket proxy accepts, and finds nothing to do on a new install |
| **cashpilot-ui** | 8080, 8443 | Web dashboard, earnings collection, service catalog. 8443 is the [fleet port](fleet.md#the-fleet-port): TLS only, for boxes to report to, never the dashboard |
| **cashpilot-worker** | 8081 | Docker agent that deploys and monitors service containers |
| **cashpilot-socket-proxy** | none | Holds the Docker socket and gives the worker a filtered copy ([Security defaults](security-defaults.md)) |

### 2. Open the dashboard

Navigate to [http://localhost:8080](http://localhost:8080) in your browser. Since no account exists yet, you land on the welcome page, which creates the owner account.

On a headless server, the dashboard listens on the server's loopback only. Open a tunnel from your own computer first, then browse http://localhost:8080 there: `ssh -L 8080:localhost:8080 <your-server>`.

!!! tip "Port 8080 already in use?"
    Choose another host port in a `.env` file next to `docker-compose.yml`,
    instead of editing the compose file:

    ```bash
    printf '\nCASHPILOT_UI_PORT=8088\n' >> .env
    docker compose up -d
    ```

    Then open http://localhost:8088. Keep the value in `.env`, because the
    in-app update reads that file and not your shell. (`printf` starts with a
    newline so the line never joins the last one of an existing `.env`.)

    The variable needs a `docker-compose.yml` whose `ports:` line reads
    `${CASHPILOT_UI_PORT:-8080}:8080`. The file from v1.61 and older hard-codes
    `8080:8080` and ignores it. Download the current file, or
    keep your own edited port mapping: the in-app update accepts that too.

For another device on your network, see [Bind the dashboard to a LAN
address](configuration.md#bind-the-dashboard-to-a-lan-address) or
[Dashboard HTTPS with Caddy or nginx](configuration.md#dashboard-https-with-caddy-or-nginx).

!!! warning "First-run setup token required"
    On first start, CashPilotClub generates a one-time setup token and prints it to the **cashpilot-ui** container logs:

    ```bash
    docker compose logs cashpilot-ui
    ```

    Look for a line like:

    ```
    Setup token to create the owner account: <token>  (first run: ...)
    ```

    To print only that line: `docker compose logs cashpilot-ui | grep "Setup token"`.

    Copy that token into the **Setup token** field on the **Owner account** step of the welcome page, together with a username and password, to create the first (owner) account. It is only ever shown in the logs, never in a URL, and is discarded permanently once the owner account exists.

### 3. Browse the service catalog

The **Catalog** page lists every service with its platforms and what it needs (residential IP, GPU). Filter by category (Bandwidth, DePIN, Storage, Compute, Mining, Sensors) or search by name. **Add** opens the setup wizard on that service, **Details** shows its description, payouts and deploy risk, and services that do not run in Docker get a **Visit** link instead.

Two kinds of service need a closer look first: services that pay only after you lock up a token stake, such as Anyone Protocol, Sia and Flux, and relays that publish your IP, which may lower what residential bandwidth apps pay you. See [Check two things before you deploy](guides/index.md).

### 4. Add services with the wizard

Once the owner account exists, **Add services** opens the setup wizard; later, the **+ Add service** button in the top bar opens it again. Pick categories, then services. For each service the wizard shows a **Sign Up** link, asks only for the credentials that service needs (email and password, API token, and so on) and lets you choose the workers to run it on. Click **Deploy** and CashPilotClub pulls the image, creates the container and starts watching it.

### 5. Watch it on the dashboard

The dashboard shows each deployed service with its status and balance, and the **Fleet** page shows every worker.

## How It Works

```mermaid
graph LR
    A[User] -->|Browse & Configure| B[CashPilotClub UI<br>Port 8080]
    B -->|Deploy Commands| C[CashPilotClub Worker<br>Port 8081]
    C -->|Docker API| D[Service Containers]
    D -->|Health & Status| C
    C -->|Heartbeat| B
    B -->|Collect Earnings| E[Service APIs]
    E -->|Balance Data| B
```

1. **You configure** services through the web UI -- pick a service, enter credentials, click deploy.
2. **The UI sends** the container spec (image, env vars, volumes) to the worker via REST API.
3. **The worker creates** the Docker container and starts monitoring its health.
4. **The worker reports** container status back to the UI every 60 seconds via heartbeats.
5. **The UI collects** earnings from service APIs on a configurable schedule (default: every hour).
6. **The dashboard** shows aggregated earnings, per-service breakdowns, and container health.

## Configuration

### UI Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `TZ` | `UTC` | Timezone for scheduling and display |
| `CASHPILOT_SECRET_KEY` | *(auto-generated)* | Signing key for login sessions. Persisted at `/data/.secret_key`. **Does not encrypt credentials** |
| `CASHPILOT_ENCRYPTION_KEY` | *(auto-generated)* | Fernet key encrypting stored credentials at rest. Persisted at `/data/.fernet_key`. Used only when that file is absent, and never written into `/data`. `CASHPILOT_ENCRYPTION_KEY_FILE` (a path) wins over both: see [Encryption key outside the data folder](encryption-key.md) |
| `CASHPILOT_API_KEY` | *(from `/fleet`)* | Shared enrolment key for workers. Each worker gets its own key when it enrols; see [Fleet](fleet.md) |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | Minutes between earnings collection cycles |
| `CASHPILOT_UI_PORT` | `8080` | Host port the UI is published on. Set it in `.env` when 8080 is taken |
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Host interface the UI port is published on. **Loopback by default**: the dashboard can command the Docker-socket worker, so it is not exposed to your network out of the box. Set a specific IP (e.g. a Tailscale/VPN address) or `0.0.0.0` to expose it, or (preferred) run an authenticating reverse proxy in front |

The UI's web port inside the container is fixed at `8080` (set via the container's `CMD`). `CASHPILOT_UI_PORT` and `CASHPILOT_BIND_ADDR` choose only the host port and interface it is published on.

### Worker Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `TZ` | `UTC` | Timezone |
| `CASHPILOT_UI_URL` | -- | URL of the UI container, e.g. `http://cashpilot-ui:8080` |
| `CASHPILOT_API_KEY` | -- | Must match the UI's enrolment key. Needed only to enrol; the worker then uses its own key |
| `CASHPILOT_WORKER_NAME` | *(hostname)* | Display name for this worker in the fleet dashboard |
| `CASHPILOT_WORKER_URL` | *(auto-detected)* | URL the UI uses to reach this worker, e.g. `http://192.168.1.50:8081`. Set explicitly for cross-host fleets: auto-detection can report an unreachable container-internal IP |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | **Fleet and remote-worker compose only** (`docker-compose.fleet.yml`): host interface the worker's Docker-socket API port is published on, loopback by default. The default `docker-compose.yml` does not publish port 8081 at all. The worker API can deploy/stop any container (= root on the host), so for a remote worker bind a private/VPN interface (e.g. a Tailscale IP), **never** a public IP |
| `CASHPILOT_PORT` | `8081` | Port the worker **advertises** to the UI. It does *not* change the listen port, which is fixed by the image's `CMD`; see the [configuration reference](configuration.md) |

### Docker Compose Example

```yaml
--8<-- "docker-compose.yml"
```

!!! note "This is the real file"

    The block above is included verbatim from `docker-compose.yml` in the
    repository, so it cannot drift from what actually ships. Earlier, a
    hand-copied version of it published the worker's Docker-socket API on every
    interface and pinned `:latest`, both of which the
    [security defaults](security-defaults.md) page tells you not to do.

!!! warning "Docker Socket Access"
    The worker manages service containers through Docker, but it does not mount `/var/run/docker.sock`. The `cashpilot-socket-proxy` container holds the socket and passes the worker only the calls it makes, refusing privileged containers and binds of host folders you have not listed ([what it refuses](security-defaults.md#docker-socket-proxy)). The in-app update is opt-in: it runs only with `CASHPILOT_COMPOSE_DIR=<this folder>` in the `.env` next to the compose file, and that setting lets containers bind the folder, which weakens the proxy ([what that costs](security-defaults.md#docker-socket-proxy)). Leave it unset and update with `docker compose pull && docker compose up -d`. The worker still controls every container on the host, so run CashPilotClub on a dedicated machine or VLAN for best security.

!!! tip "Secret Key Persistence"
    Credentials are encrypted with `CASHPILOT_ENCRYPTION_KEY`, **not** `CASHPILOT_SECRET_KEY`, which only signs login sessions. The encryption key is auto-generated on first run and stored at `/data/.fernet_key`. **Back that file up.** If the volume is recreated without it, a fresh key is generated and every stored credential becomes permanently unreadable. Setting `CASHPILOT_ENCRYPTION_KEY` is for restoring that backup; the key file always wins, so setting it on a healthy instance changes nothing.

!!! tip "Passwords and secrets in the UI"
    Change your own password any time from the avatar menu -> **Change password** (available to all roles); this signs out your other sessions. In **Settings**, stored secrets are write-only: enter a value to change it, or leave the field blank to keep the existing one. Saved credentials are never sent back to the browser.

## Updating CashPilotClub { #updating-cashpilot }

The compose file pins a major.minor series, such as `drumsergio/cashpilot:X.Y`, so `pull` fetches the newest patch of that series:

```bash
docker compose pull
docker compose up -d
```

`docker compose pull` fetches the newest published image and `up -d` recreates
only the containers whose image changed. The shipped compose files set
`pull_policy: always`, so even a bare `docker compose up -d` will pull the
latest image first.

**From the dashboard.** **Settings**, **About and updates** runs the same two
commands for you from a short-lived helper container. Each server starts in
**Announce only**: CashPilotClub shows its new releases and never updates it. Set
**Updates from CashPilotClub** to **Allowed** for that server in the same card to
get the button. The helper reads your
compose files and the `.env` next to them (or the files you passed with
`--env-file`), never the shell you started CashPilotClub from. Say you started it with `CASHPILOT_UI_PORT=8088 docker compose up -d`.
The update would put the dashboard back on 8080, so it stops and tells you why
instead. Put that value in `.env` and the button works.

!!! note "You do **not** need to rebuild"
    CashPilotClub ships prebuilt multi-arch images on Docker Hub
    ([`drumsergio/cashpilot`](https://hub.docker.com/r/drumsergio/cashpilot),
    [`drumsergio/cashpilot-worker`](https://hub.docker.com/r/drumsergio/cashpilot-worker)).
    `docker compose build` / `--build` is only relevant if you deliberately
    build from source with `docker-compose.build.yml`. For normal installs,
    `pull` + `up -d` is the complete and correct update procedure.

### Pinning a specific version

To stay on one exact release, replace the `X.Y` series tag in
`docker-compose.yml` with a full release tag `X.Y.Z` on both
`drumsergio/cashpilot` and `drumsergio/cashpilot-worker` (always the same tag on
both), and remove `pull_policy: always`. Browse tags on
[Docker Hub](https://hub.docker.com/r/drumsergio/cashpilot/tags).

To move to a newer series, edit both tags: on the UI host first, then on
every worker host. Read
[the release steps in UPGRADING.md](upgrading.md) first. Even a minor
upgrade can require changes to your compose file.

### Automating updates (optional)

If you want hands-off updates, point a scheduler at the same two commands,
for example with a daily cron entry:

```cron
0 4 * * *  cd /path/to/cashpilot && docker compose pull && docker compose up -d
```

Or run an auto-updater such as [Watchtower](https://containrrr.dev/watchtower/)
or [Diun](https://crazymax.dev/diun/) against the CashPilotClub containers. These
are optional. CashPilotClub does not bundle an updater.

### Cleaning up old images

CashPilotClub deletes an image only after an [app image update](image-updates.md)
replaced it, and only on a worker with the raw Docker socket. Otherwise each
update and each redeploy can leave the previous image on disk. On a three-server test fleet the old
CashPilotClub and earner images came to about 3 GB in total. That is small next
to what other programs on the same host usually leave behind, so look at the
whole host:

```bash
docker system df
```

The `RECLAIMABLE` value on the `Images` line is what Docker could free.

**Why CashPilotClub does not do this for you.** The worker reaches Docker through
the socket proxy. For images, the proxy lets it pull one and read one by name,
and nothing else. It cannot list the host's images or delete one. A worker that
could would also see and delete the images of every other program on the host.
See [what the proxy refuses](security-defaults.md#docker-socket-proxy).

**Step 1: remove dangling images.** A dangling image has no tag. Docker keeps images used by running or stopped containers when you run `docker image prune`. Updating a moving tag such as `X.Y` or `latest` can leave dangling images behind.

This prunes dangling images across the whole Docker host, including images
from other workloads. Run `docker image ls --filter dangling=true` to review
them before you prune.

```bash
docker image prune
```

This also deletes the image you ran before an update over a moving tag: once
the new image for that series arrives, the old one has no tag. To keep a way back, write
down the exact version before you update (the foot of the sidebar shows it), so
you can pull `drumsergio/cashpilot:<X.Y.Z>` again. Or pin the compose file to
an exact `X.Y.Z` tag; then the old image keeps its tag and step 2 applies.

In a cron entry, `--force` skips the confirmation prompt.

```cron
30 4 * * 0  docker image prune --force
```

!!! warning "Do not add `-a`"
    `docker image prune -a` deletes every image that no container uses right
    now, dangling or tagged. That includes images of stacks you stopped on
    purpose and images you built locally and cannot pull again.

**Step 2: remove old pinned tags.** An image pinned to a version keeps its tag
after you move to a newer one, so `prune` skips it. These CashPilotClub images are
pinned:

| Repository | What pins it |
|---|---|
| `drumsergio/cashpilot` | The compose file (an old series, or an exact version you pinned) |
| `drumsergio/cashpilot-worker` | The compose file, same as above |
| `drumsergio/cashpilot-tunnel` | The worker, one tag per worker version |
| `drumsergio/cashpilot-earnapp` | The EarnApp catalog entry |
| `drumsergio/cashpilot-anyone` | The Anyone Protocol catalog entry |

The same goes for the image of a service you removed: its tag stays until you
remove it. A catalog image pinned by digest, such as MystNodes or ProxyBase,
can become dangling on the classic image store and be removed by step 1.
The containerd image store can keep the old digest reference after
you switch digests. Find it with `docker image ls --digests` and, after
checking that no container uses it, remove the exact reference with
`docker image rm repo@sha256:<old-digest>`.

Keep the tag you run now and the tag you ran before it so you can roll back.
List candidate tags for removal. A container can still use the image by ID or
under another tag. This example is for the worker image.
For another repository from the table, change `repo`:

```bash
repo=drumsergio/cashpilot-worker
used=$(docker ps -a --format '{{.Image}}')
docker image ls "$repo" --format '{{.Repository}}:{{.Tag}}' | grep -vxF "$used"
```

Check for containers that use the image immediately before removing each old tag. This command removes the tag only if Docker finds no containers using the image.

```bash
old_tag=X.Y.Z
image="$repo:$old_tag"
if containers=$(docker ps -aq --filter "ancestor=$image") && [ -z "$containers" ]; then
  docker image rm "$image"
fi
```

Leave off `-f` and keep the image if Docker reports a conflict. Docker can
remove a tag while a container still uses the image if another reference
keeps the image data. Recreating that container by the removed tag may then
require a pull.

The dashboard's **Host disk** column shows free space on the filesystem that
holds the worker's `/data`. Images usually sit on the same filesystem, under
Docker's data root, but not always. `docker info --format '{{.DockerRootDir}}'`
shows Docker's data root. With the containerd image store, the default on a
new Docker Engine 29 install, images sit under containerd's root instead,
normally `/var/lib/containerd`. `docker info --format '{{.Driver}}'` prints
`overlayfs` for the containerd image store and `overlay2` for the classic one.
Check free space on the filesystem that holds the directory that applies.

## Supported Services

CashPilotClub supports **<!-- n:live -->66<!-- /n --> services** that are active or in beta, across six categories:

- **Bandwidth Sharing** (<!-- n:bandwidth -->19<!-- /n -->): share your internet bandwidth for passive income
- **DePIN** (<!-- n:depin -->17<!-- /n -->): decentralized physical infrastructure networks
- **GPU Compute** (<!-- n:compute -->7<!-- /n -->): rent out your GPU for AI and compute workloads
- **Storage** (<!-- n:storage -->3<!-- /n -->): share disk space on decentralized storage networks
- **Mining** (<!-- n:mining -->19<!-- /n -->): deploy a miner or track a pool by payout address ([Mining](mining.md))
- **Sensors**: stream GNSS correction data from an [onocoy station](guides/onocoy.md)

Of these, **<!-- n:docker -->32<!-- /n -->** can be deployed and managed automatically via Docker. The catalog also tracks <!-- n:tracked -->31<!-- /n --> external services (<!-- n:extension -->20<!-- /n --> browser extensions, apps, or self-managed nodes, <!-- n:gpu -->7<!-- /n --> GPU nodes, <!-- n:mining_pools -->4<!-- /n --> mining pools). CashPilotClub reads their balances where a collector exists. A further <!-- n:manual_miners -->3<!-- /n --> mining entries link to external setup guides and provider dashboards.

Browse the full catalog in the [Service Guides](guides/index.md) section.

## Next Steps

- [How it works](how-it-works.md) -- Understand the UI + Worker split design
- [Fleet Management](fleet.md) -- Deploy across multiple servers
- [Protecting your home network](home-network-security.md) -- Keep the containers off your LAN, and when gVisor helps
- [Service Guides](guides/index.md) -- Detailed setup instructions for each service
- [Removing CashPilotClub completely](uninstall.md) -- Remove everything it created, to start over or to leave
