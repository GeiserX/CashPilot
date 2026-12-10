# CLAUDE.md — CashPilotClub

## Overview
Self-hosted passive income platform with a web UI that guides setup, deploys Docker containers for <!-- n:docker -->32<!-- /n --> services, and tracks <!-- n:tracked -->31<!-- /n --> more (browser extensions, desktop apps, self-managed nodes, GPU compute and mining pools) across bandwidth sharing, DePIN, storage, compute and mining. Collectors read the balances of <!-- n:collectors -->21<!-- /n --> providers into one earnings history. `scripts/generate_readme_tables.py` writes every count marked `<!-- n:... -->` in this file, and its `--check` fails when one is stale.

## Tech Stack

| Technology | Purpose |
|---|---|
| FastAPI | Backend framework (Python 3.15, async) |
| Jinja2 | Server-rendered HTML templates |
| SQLite | Database (aiosqlite, zero-config, stored in `/data`) |
| Docker SDK for Python | Container lifecycle management via socket |
| PyYAML | Service definition parsing |
| APScheduler | Periodic earnings collection |
| httpx | Async HTTP client for earnings collectors |
| cryptography (Fernet) | At-rest encryption for stored credentials |
| Chart.js | Frontend earnings charts |
| su-exec | Drops root to the `cashpilot` user after entrypoint setup (Dockerfile) |
| pytest | Testing |
| Zensical | Documentation site (`zensical.toml`) |

## Development

```bash
# Local development. uv.lock is the only source of truth: it is what the image
# builds from and what CI syncs, so this gets you exactly what ships.
uv sync --frozen --extra dev
uv run uvicorn app.main:app --reload --host 0.0.0.0 --port 8080

# Run tests
uv run pytest tests/

# Run dev environment
docker compose up -d

# Build docs (separate install: python -m pip install -r docs/requirements-docs.txt)
python -m zensical serve
# What CI runs: the strict build, then the checks it does not make
python -m zensical build --clean --strict
python -I .github/scripts/site-check.py site
```

Three long-running containers in `docker-compose.yml`: `cashpilot-ui` (port 8080, web dashboard + earnings collection), `cashpilot-worker` (port 8081, Docker agent) and `cashpilot-socket-proxy` (holds the host's Docker socket). Since v1.71.0 the worker has no Docker socket: it reaches Docker through the proxy's filtered socket (`DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock`), and since v1.73.0 the proxy's owner isolation limits it to containers, volumes and networks that carry the worker's owner label (`cashpilot.deployed-by=worker`); images are not scoped. See `docs/security-defaults.md`. The Unraid templates run the same proxy (`unraid/cashpilot-socket-proxy.xml`); the TrueNAS app still mounts the raw socket in the worker (`docs/app-stores.md`).

### Testing traps

- **A test that enters the real `lifespan` with `database.connect_shared` mocked must also stub every startup task that touches the DB** (`_run_data_retention`, `_run_vacuum`, and any new `_spawn(...)` you add). Otherwise that task opens a connection on the test's loop, and conftest `_reset_shared_db` waits forever to close it once the loop is gone. The CI test job then hangs with no failure, on Linux only. See `TestLifespanScheduler` in `tests/test_main_routes.py`.

### Adding a New Service

1. Run `python scripts/new_service.py {category} {slug} --name "Name" [--image name:semver@sha256:digest]`. It writes the entry with every required field marked `TODO(scaffold)`, a guide stub and a test stub. Fill every marker, then `python scripts/check_catalog_intake.py`: CI fails a new entry with a floating or `:latest` image, a referral programme but no code, or no `terms` block with its VM verdict
2. **Include a `cashout` section** in the YAML — every service must define how users can cash out (API endpoint, redirect URL, or manual instructions). This is mandatory.
3. Redraw the guide stub from the filled entry with `scripts/new_service_stub.py {slug} --force` first (it replaces the whole file), then write `docs/guides/{slug}.md` on top of it, then run `scripts/generate_readme_tables.py` and `scripts/sync_docs_nav.py`: they regenerate the README lists, every service count in the docs, and the guide nav
4. Add a collector in `app/collectors/{slug}.py` and register it in `__init__.py`
5. Submit a PR (one service per PR)

## Architecture

### Directory Structure

```
cashpilot/
  app/                  # FastAPI application
    main.py             # App entrypoint, lifespan, container/fleet/earnings routes
    deps.py             # Shared auth guards + Jinja2 template environment
    routers/            # Route groups split out of main.py: auth, pages, users
    catalog.py          # Loads YAML service definitions, caches, SIGHUP reload
    orchestrator.py     # Docker SDK: deploy, stop, restart, remove, logs
    database.py         # Async SQLite: earnings, config, deployments, users, workers tables
    worker_api.py       # Worker REST API: heartbeat, container commands, mini-UI
    setup_token.py      # First-run setup-token gate (owner-account creation)
    metrics.py          # Optional Prometheus metrics (/metrics)
    exchange_rates.py   # Crypto/fiat conversion (CoinGecko + Frankfurter)
    collectors/         # Earnings collectors (one module per service, UI only)
      base.py           # BaseCollector ABC + EarningsResult dataclass
      honeygain.py      # Honeygain JWT auth + /v2/earnings
      __init__.py       # COLLECTOR_MAP registry + make_collectors() factory
    templates/          # Jinja2: base, dashboard, setup (4-step wizard), catalog, settings, service_detail
    static/
      css/style.css     # The themes in app/themes.json; Classic night is the default
      js/app.js         # Vanilla JS, CP namespace, Chart.js, wizard state machine
  services/             # YAML service definitions (SINGLE SOURCE OF TRUTH)
    _schema.yml         # Schema documentation
    bandwidth/          # <!-- n:bandwidth -->19<!-- /n --> live services (honeygain, earnapp, etc.)
    depin/              # <!-- n:depin -->17<!-- /n --> live services (grass, teneo, nodepay, etc.)
    storage/            # <!-- n:storage -->3<!-- /n --> live services (storj, sia-hostd)
    compute/            # <!-- n:compute -->7<!-- /n --> live services (vast-ai, salad, nosana, golem, etc.)
    mining/             # <!-- n:mining -->19<!-- /n --> live services (xmrig, unmineable, kryptex-pearl, etc.)
  docs/guides/          # Per-service setup guides (manually maintained)
  unraid/               # Unraid-specific deployment templates
  Dockerfile            # UI image: multi-stage python:3.15-alpine, su-exec, non-root
  Dockerfile.worker     # Worker image: minimal deps, no collectors/templates
  docker-compose.yml    # Example deployment (UI + worker on same server)
  docker-compose.fleet.yml  # Multi-server example (UI + remote workers)
  .github/workflows/
    build.yml           # QEMU + Buildx multi-arch, Docker Hub push
    release.yml         # One release a day, of everything merged since the last
```

### Key Design Decisions

- **YAML is the source of truth.** Every service lives in `services/{category}/{slug}.yml`. The web UI, container deployment, earnings collection, and documentation ALL derive from these files. Never hardcode service-specific logic in `app/`.
- **Container naming:** All managed containers are `cashpilot-{slug}` with labels `cashpilot.managed=true` and `cashpilot.service={slug}`.
- **Data directory:** `/data` volume holds SQLite DB and persistent config. Never write outside `/data` at runtime.
- **Credentials:** Encrypted at rest with Fernet using a key at `/data/.fernet_key`, auto-generated when absent and overridable via `CASHPILOT_ENCRYPTION_KEY_FILE` (wins over everything, never falls back) and `CASHPILOT_ENCRYPTION_KEY` (the data file wins over it; the env key is used when no key file exists and is never persisted). Startup refuses a key that decrypts none of the stored credentials (`verify_encryption_key_matches`, override `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS`). Earner secrets reach the container through `app/secret_env.py` in file mode: the default on a new install (no earner with a secret in Docker's config; recorded in `/data/.earner_secrets_file`), the Settings switch on an upgraded one, or `CASHPILOT_EARNER_SECRETS=file`. This is NOT `CASHPILOT_SECRET_KEY`, which signs sessions (`/data/.secret_key`).
- **README lists and doc counts are generated.** Never type a service count by hand: write `<!-- n:docker -->32<!-- /n -->` and `scripts/generate_readme_tables.py` fills it in (CI runs it with `--check`).

## UI + Worker Architecture

CashPilotClub is split into two **always-separate** components. The UI never touches Docker — all container operations go through workers.

### Components

| Component | Description |
|-----------|-------------|
| **CashPilotClub UI** | The single web dashboard. Collects all earnings centrally, shows global fleet view, manages workers. **Has NO Docker socket.** Can be hosted anywhere. Only ONE UI instance exists. |
| **CashPilotClub Worker** | Agent running on each server that has Docker. **Reaches Docker through the socket proxy** (`cashpilot-socket-proxy`) in the shipped compose files and the Unraid templates; the TrueNAS listing still mounts the raw socket. Manages local containers, reports status to UI via heartbeats. Has a minimal config page. |

Two separate Docker images:
- **`drumsergio/cashpilot`** — UI image: FastAPI, Jinja2, templates, static assets, collectors, APScheduler. **No Docker SDK.**
- **`drumsergio/cashpilot-worker`** — Worker image: FastAPI (minimal), Docker SDK, heartbeat timer, tiny config page. No collectors, no templates.

**There is no standalone mode.** Every server that runs Docker containers needs a worker. The UI is a pure dashboard/scheduler.

### Core Principles

1. **Separation of concerns.** UI handles: dashboard, earnings collection, scheduling, user auth. Workers handle: Docker container lifecycle, health reporting.
2. **Workers need Docker, through the socket proxy.** A worker without Docker access is useless, but in the shipped compose files it never gets the raw socket: the proxy refuses privileged containers and binds of `/` or the socket, and limits the worker to containers, volumes and networks with its owner label. The proxy takes `CASHPILOT_PROXY_BIND_MOUNTS` and `CASHPILOT_COMPOSE_DIR` as given, so the worker refuses to start when they list `/`, the socket, a system folder or one path inside another (`orchestrator.bind_list_problem`). The TrueNAS listing still gives it the raw socket, which is root on the host (`docs/app-stores.md`).
3. **Single source of truth.** The UI instance is the only one that collects earnings and stores historical data.
4. **Earnings are never duplicated.** Since only the UI collects, there is no risk of double-counting.
5. **Workers are stateless satellites.** A worker knows which containers to keep running and the UI URL to report to.
6. **Drill-down per server and per service.** The UI shows global totals by default with per-server drill-down.

### Deployment Topology

```
┌──────────────────┐     ┌──────────────────┐     ┌──────────────────┐
│  Server A        │     │  Server B        │     │  Server C        │
│  CashPilot UI    │◄────│  CashPilot Worker│     │  CashPilot Worker│
│  CashPilot Worker│◄────│  Reports health  │     │  Reports health  │
│  Port 8080 (UI)  │     │  Port 8081       │     │  Port 8081       │
│  Port 8081 (wkr) │     │                  │     │                  │
└──────────────────┘     └──────────────────┘     └──────────────────┘
```

### Authentication & Credential Flow

- **Per-worker fleet keys** (v1.0.0+): `CASHPILOT_API_KEY` is the shared **enrollment/bootstrap** key. On a worker's first heartbeat the UI issues it a unique key (stored encrypted on the UI, returned once, persisted on the worker under `/data/.worker_key`); thereafter each worker authenticates — in both directions — with its own key, and the shared key is rejected for an enrolled worker.
- Credentials are Docker-native: UI sends full container spec (image, env vars, volumes, ports) to worker on deploy. Worker passes to Docker API. Docker stores env vars in container config. Restarts preserve env vars natively.

### Worker Environment Variables

| Variable | Required | Default | Description |
|----------|:--------:|---------|-------------|
| `CASHPILOT_UI_URL` | Yes | -- | URL of the CashPilotClub UI |
| `CASHPILOT_API_KEY` | Yes | -- | Shared API key for worker-to-UI auth |
| `CASHPILOT_WORKER_NAME` | No | hostname | Human-readable name for this worker |
| `CASHPILOT_WORKER_NETWORK` | No | detected | `residential`/`hosting`; overrides the DMI-vendor guess |
| `CASHPILOT_EGRESS_DETECT` | No | on | `off` disables the hourly public-IP lookup |
| `CASHPILOT_MINERS` | No | empty | Comma-separated AxeOS and cgminer addresses for [LAN miner readings](docs/mining-devices.md) |
| `CASHPILOT_EGRESS_IP` | No | -- | State the public IP directly (validated; a LAN/tailnet address is rejected) |
| `CASHPILOT_EGRESS_IP_URL` | No | -- | Custom IP-echo endpoint returning a bare IP |
| `CASHPILOT_ISOLATION` | No | `auto` | `auto`/`on`/`off`. Fences bridge earners off the LAN, host, tailnet and metadata on new installs (app/lan_fence.py); upgraded installs stay on the default bridge until switched from the Fleet page |
| `CASHPILOT_FENCE_EXITS` | No | -- | Public IPv4s and DDNS names of the owner's other lines; the fence drops them as it drops this box's own IP. The other workers' egress IPs come from the UI's heartbeat reply (`fleet_exits`) with no setting |
| `CASHPILOT_PROXIED_ONLY` | No | `false` | `true` = refuse any earner not inside one of this worker's tunnels (app/route_gate.py, checked in `orchestrator.deploy_raw`, `start_service` and `restart_service`; running direct earners are stopped by `orchestrator.hold_direct_earners` at worker start and on each guard pass). The UI cannot change it |
| `CASHPILOT_CONTAINER_NETWORK` | No | -- | A bridge you created; bridge-networked containers join it instead of Docker's default, so host firewall rules can confine them (docs/home-network-security.md). Missing = deploy refused |
| `CASHPILOT_EARNER_SECRETS` | No | `file` new, `env` upgraded | Unset: `file` on a new install, `env` on an upgraded one until switched in Settings (`secret_env.resolve`, the LAN fence's rule). `file` = catalog earners with a `secret: true` variable are created without its value in Docker's config: a `cashpilot-secret-<id>` volume at `/run/cashpilot-secret` gets the env file and the static shim (`app/shim/cashpilot-env.c`) by put_archive before start (app/secret_env.py, docs/earner-secrets.md). Opt-out per service: `docker.secrets_in_file: false`; custom services never |
| `CASHPILOT_CONTAINER_DNS` | No | `1.1.1.1,9.9.9.9` | Resolvers for containers on that bridge only, so their lookups skip a LAN/tailnet resolver the firewall rejects. Empty = the daemon's list |

### Egress IP awareness (CashPilot-5qc)

Providers cap per **IP**, not per device, so two workers behind one home
connection are one customer to the provider and the second earns nothing. Each
worker reports its public egress IP (`system_info.egress_ip`) and a
hosting/residential hint (`system_info.egress_network_type`); `app/egress.py`
groups the fleet by exit and `app/preflight.py` warns before a conflicting
deploy.

Three invariants that must not be "simplified" away:

- **Undetected is not shared.** A worker with no detected IP produces no
  conflict finding and is bucketed as undetermined.
- **Private addresses are detection failures.** `100.64/10` is both CGNAT and
  the tailnet range every reference-fleet worker uses; grouping on it would put
  the whole fleet into one fabricated conflict.
- **An absent `devices_per_ip` is undocumented, not unlimited.** `0` is a
  verified no-limit and *downgrades* the warning to a shared-bandwidth note (it
  does not silence it); only write it when the provider actually says so.

Note that heartbeat container entries key the service as **`slug`**; code that
filtered on `service` silently matched nothing in production. Use
`egress.container_slug()`.

### Dashboard UI Features

- **Expandable instance rows**: Multi-node services show expand chevron with per-instance status, CPU/memory, and action buttons.
- **Per-instance actions**: Sub-row buttons target the correct node via `?worker_id=X` query parameter.
- **CPU/Memory averaging**: Multi-instance services show average (prefixed with `~`) in main row, individual in sub-rows.
- **Notification bell**: Polls `/api/collector-alerts` every 60s. Red badge with count on collector failures.
- **External services**: Services deployed outside Docker appear with "External" badge, no container actions.

### Multi-Currency & Exchange Rates

- `app/exchange_rates.py` fetches crypto-to-USD from CoinGecko (free) and USD-to-fiat from Frankfurter API. Cached, refreshed every 15 min.
- Each collector returns native currency in `EarningsResult.currency` (MYST, GRASS, USD, etc.).
- Frontend converts via `/api/exchange-rates`. Display currency auto-detected from locale, user-overridable in Settings.

## Key Rules
- Never hardcode credentials; all secrets via environment variables
- Docker images: `drumsergio/cashpilot` with semver tags, never `:latest`
- In the shipped compose files the worker reaches Docker only through the socket proxy (`DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock`) and never mounts `/var/run/docker.sock` (the proxy does, and so does the one-shot `cashpilot-migrate`)
- Always use bind mounts (not named volumes) on Unraid
- License: GPL-3.0

## CI/CD

### `release.yml` — Auto Release

Runs once a day (03:17 UTC), not on each merge, and releases everything merged since the last tag in one version. It ends early when nothing a release is built from changed (`app/`, `services/`, `tunnel/`, `Dockerfile*`, `entrypoint.sh`, `pyproject.toml`, `uv.lock`). An urgent fix does not wait for the daily run: `gh workflow run release.yml` releases `main` as it is. Chooses the version bump from conventional-commit markers since the last tag — **major** on a `BREAKING CHANGE` footer or `type!:` subject, **minor** on `feat:`, else **patch** — then creates an annotated git tag + GitHub Release.

Type a commit that fixes a security problem `security:` (or `security(scope):`; `fix(security):` does not count). Its release notes then carry a `### Security` section, and the dashboard shows that release's update banner at once, also inside the week a dismissal pauses it and also for a patch in the running series (`app/update_check.py`). Any other release shows at most once a week after a dismissal.

The release also renders CHANGELOG.md from commit subjects with git-cliff (`cliff.toml`) and pushes it to `main`. The commit title is the changelog entry, and the changelog drops the `(scope)`, so the description must name the component on its own. Never edit CHANGELOG.md by hand and never add `changelog.d/` fragments: nothing reads them.

**CRITICAL: NEVER manually create tags or GitHub releases.** The workflow handles version bumping automatically. Manual tags cause `already_exists` conflicts and skip Docker builds.

### `build.yml` — Docker Build & Push

Runs only when `release.yml` calls it (`workflow_call`) or by hand (`workflow_dispatch`), never on a tag push: no workflow triggers on tags. Lints with ruff, builds multi-arch (amd64 + arm64) via QEMU + Buildx, pushes to Docker Hub.

**Required GitHub Secrets:** `DOCKERHUB_USERNAME`, `DOCKERHUB_TOKEN`

## Deployment Notes

### Performance Learnings

- **`container.stats(stream=False)` is slow** (~1-2s per container). Never call in request path. Use `get_status_cached()` for page loads; background health check refreshes every 5 min.
- **`--read-only` breaks Docker socket access**: The entrypoint modifies `/etc/group`. Drop `--read-only` or add tmpfs for `/etc`.
- **Cross-subnet workers**: Ensure Tailscale subnet routing between UI and worker subnets.
- **SQLite data retention**: 400-day retention with daily purge job.
- **Collection interval**: 1 hour. Earnings cached in SQLite, served instantly.
- **Health check deduplication**: Multi-instance services record only one health event per slug per check cycle (best status wins).
- **No third-party loads in the browser**: IBM Plex (`app/static/fonts`, rules in `app/static/css/fonts.css`) and Chart.js (`app/static/vendor/chart.js`) are served from `/static`, and the CSP names no other host. `tests/test_no_third_party_loads.py` fails on a new CDN, font or pixel URL.
- **First earnings baseline**: a platform's FIRST reading has no predecessor, so it contributes nothing to any earned figure — the delta is only taken when a previous reading exists in the same currency. No synthetic row is written, and none should be: inventing a prior-day balance would make the first real reading look like a gain.

### Service-Specific: MystNodes / Mysterium

- No env var links the node to a MystNodes account. The catalog's only settings are `UI_ADDRESS` and `UDP_PORTS`. Link it from the node's own WebUI or CLI by setting the beneficiary (settlement) wallet to match the mystnodes.com account, as the catalog's `earnings.notes` says. CashPilotClub's collector logs in to MystNodes with email and password (Settings → Earnings collection), and the worker reads balance and lifetime from the node's TequilAPI inside the container (`app/node_read.py`).
- Node identity lives in Docker volume (`mysterium-data:/var/lib/mysterium-node/keystore/`). Deleting volume = new identity.
- Registration is blockchain-based (Polygon). Hermes "internal error" = temporary server issue.
- Image: `mysteriumnetwork/myst` (NOT `mysteriumnet/myst`).
- **Needs `/dev/net/tun`, not just `NET_ADMIN`.** Without the device the node starts, registers and advertises normally but cannot carry wireguard/dvpn traffic — so it looks healthy, earns nothing, and MystNodes emails "unable to track its status". Diagnose with `docker exec <container> wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses` (look for `tun_device_problem`; 4050 is never published on the host, so a host-side `curl` always fails) and `docker exec <container> ls -l /dev/net/tun`. **Fixed in v1.5.1+:** the catalog declares it (`docker.devices` in `services/bandwidth/mysterium.yml`), so a CashPilotClub-deployed container gets it automatically; only containers created before that need recreating. A container created between v1.5.1 and v1.36.6 has the device but lacks the `SETUID` and `SETGID` capabilities, which the node also needs to carry traffic, so it needs recreating too (`docs/guides/mysterium.md`). The device ceiling in `app/worker_api.py` (`_ALLOWED_DEVICES`) is `/dev/net/tun` alone, and a service may only request what its own catalog entry declares. A GPU is a separate grant (`docker.gpu`, `app/gpu.py`, `docs/gpu.md`): the worker adds the NVIDIA device request or the render nodes itself, from its own catalog, never for a custom service or a proxied copy, and stamps `NVIDIA_VISIBLE_DEVICES=void` on every container without an NVIDIA grant. See `docs/guides/mysterium.md` for the full runbook.
- A container recreate is safe: the identity lives in the mounted data dir, not the container. Always confirm the address is unchanged afterwards via `docker exec <container> wget -qO- http://127.0.0.1:4050/identities`.

## Collector Implementation Status

Working collectors (15 total, in `app/collectors/__init__.py` `COLLECTOR_MAP`):
- **Honeygain** — JWT auth, `/v1/users/tokens` + `/v1/users/balances`
- **EarnApp** — XSRF rotation + cookie auth, `/money`. Auto-redeem: Amazon ($50), Wise ($10), PayPal ($10)
- **MystNodes** — Balance (unsettled) and lifetime from each node's TequilAPI identity, read by the worker (`collector.node_read`, `/api/node-earnings`); the cloud `earningsTotal` is a 30-day sum and is not used. Cloud login (`my.mystnodes.com/api/v2`) checks the credentials; per-node 30-day breakdown via `GET /api/v2/node`
- **Traffmonetizer** — JWT token, `data.traffmonetizer.io/api/app_user/get_balance` (moved from .com in Nov 2026)
- **IPRoyal** — Email/password auth
- **Repocket** — Firebase auth (Google Identity Toolkit)
- **Bitping** — JWT cookie auth, `/api/v2/payouts/earnings`
- **Earn.fm** — Supabase auth, `/v2/harvester/view_balance`
- **PacketStream** — Manual JWT cookie, HTML scraping `window.userData`
- **ProxyRack** — API key auth, POST `/api/balance`
- **Storj** — API URL-based
- **Grass** — Bearer token from localStorage, `api.getgrass.io`. GRASS token converted via CoinGecko
- **Bytelixir** — Laravel session cookie (~3.5h), `dash.bytelixir.com`. hCaptcha blocks automated login
- **Anyone Protocol** — AO smart-contract dry-run (relay-rewards process) per relay fingerprint, ANYONE price via CoinGecko
- **Salad** — `auth` cookie (ASP.NET Core double-submit XSRF), `app-api.salad.com/api/v1/profile/balance`

### Per-Node/Per-Device Earnings

| Service | Per-Device Earnings | Notes |
|---------|:------------------:|-------|
| MystNodes | **Yes** | `GET /api/v2/node` returns per-node 30d MYST earnings |
| ProxyRack | Bandwidth only | `POST /api/bandwidth` with `device_id` — no per-device USD |
| All others | No | Account-level balance only |

### API/Dashboard Access Gotchas

| Service | Issue |
|---------|-------|
| **PacketStream** | CAPTCHA blocks login. Need manual JWT from browser. |
| **ProxyRack** | Cloudflare-protected dashboard. Need API key from browser. |
| **Nodepay** | Behind Cloudflare. Requires browser session cookies. |
| **Grass** | Token from browser localStorage at `app.grass.io`. |
| **Bytelixir** | hCaptcha blocks login. Manually extract cookie. "Remember Me" sessions last days/weeks. |

## Service Status

### Counts

Per-status and per-category counts come from `services/*/*.yml`; `scripts/generate_readme_tables.py` prints them into the README and docs. Do not keep a copy here.

### Services Without Docker Support (Extension/App Only)

| Service | Type | Notes |
|---------|------|-------|
| Grass | Browser extension | OTP-only login. WebSocket approach using `user_id` UUID bypasses login |
| Gradient | Browser extension | `?referralCode=` param (camelCase) |
| Teneo | Beacon app (Android, iOS, macOS, Windows, Linux) | No collector yet; Points and Fragments show in the Expedition Hub |
| Dawn | Chrome extension / hardware | Community Python bots (HTTP API) exist, containerizable |
| Nodepay | Browser extension | Behind Cloudflare |
| Wipter | Desktop/mobile only | No web login/dashboard |
| Titan | Desktop/mobile | WebUI cannot generate device ID |
| Golem | Provider node | Complex setup |
| Nosana | Solana-based | Requires Solana wallet + GPU |
| Salad | Desktop app | Requires GPU passthrough |
| Vast.ai | Provider dashboard | Requires GPU passthrough |

### URnetwork API Reference

Base URL: `https://api.bringyour.com`

| Method | Endpoint | Auth | Purpose |
|--------|----------|------|---------|
| `POST` | `/auth/login-with-password` | None | Login → `{network:{by_jwt:"..."}}` |
| `GET` | `/auth/refresh` | Bearer JWT | Refresh token |
| `GET` | `/account/referral-code` | Bearer JWT | Returns referral code + total referrals |
| `GET` | `/account/epochs` | Bearer JWT | Points and share per epoch (the SN25α payout basis since 2026-10-06) |
| `GET` | `/account/payout-wallet` | Bearer JWT | The Bittensor coldkey set for claims (`wallet_id` null when none) |
| `GET` | `/account/payments` | Bearer JWT | The old USDC payments, with `canceled` and `wallet_address` |

### Services Requiring Special Setup

**GPU Required:** Salad (NVIDIA), Nosana (RTX 30/40/50), io.net (8GB+ VRAM)
**Hardware Required:** Helium (hotspot $200-500), Deeper Network (router $350-400), Flux (1000 FLUX stake)
**No Account Needed:** Golem, Anyone Protocol (`AgreeToTerms 1` in anonrc, port 9001 forwarded), Sentinel dVPN (~50 DVPN for gas)

## Contribution Rules

- One PR per feature or fix
- Service YAMLs must follow `services/_schema.yml`
- Never hardcode service-specific logic in `app/` — belongs in YAML or collector
- Keep Docker image under 100 MB
- All Python code must pass `ruff` linting

## CashPilot-Desktop mirrors this repo

[CashPilot-Desktop](https://github.com/GeiserX/CashPilot-Desktop) is the same product as a Go and TypeScript app. It vendors `services/` byte for byte (`make catalog-sync SRC=../CashPilot` over there, with the Desktop-only digest pins in `catalog-overlay/image-pins.yml`), and it re-implements the deploy form, the deploy validation and the catalog's facts in its own code. A fix that lands here alone is a fix half the users never get.

Every PR here that touches one of these gets a Desktop follow-up in the same session, and the follow-up's link goes in the report next to this repo's:

- `services/`: sync the catalog in Desktop. A new live service with a floating image needs a digest pin there first, or the sync refuses.
- The deploy route or the deploy form (`api_deploy` in `app/main.py`; `envInputFields` and `_deployToWorkers` in `app/static/js/app.js`): port the behaviour to `internal/services` and `frontend/src/render` in Desktop, with its test.
- `docs/guides/`: Desktop has no guides, but a fact that changed there (a payout rate, a caution, a recovery step) usually also sits in the catalog text, which the sync carries.

When Desktop needs nothing, the PR body says so and why. The PR template asks for it. Desktop's weekly drift check (`catalog-drift.yml`, the standing "Catalog drift" issue) is the backstop, not the plan: it sees the catalog and never a behaviour change.

## What NOT to Build Yet

- Auto-discovery (mDNS, Tailscale API)
- Worker-to-worker communication
- Multi-UI failover
- Android service worker

*Generated by [LynxPrompt](https://lynxprompt.geiser.cloud) CLI*


<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:6cd5cc61 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/SYNC_CONCEPTS.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->

## Where the tracker syncs

This repo is public, so its tracker syncs only to the private remote named by `sync.remote` in `.beads/config.yaml`. The block above says sync uses "your git remote". Here that never means this GitHub repo. Don't add it as a Dolt remote and don't push `refs/dolt/*` to it.
