---
hide:
  - navigation
---

# CashPilotClub { .cp-visually-hidden }

<p align="center">
  <img src="images/banner.svg" alt="CashPilotClub" width="100%">
</p>

<p align="center"><em>CashPilot is now CashPilotClub. Same project, same images and settings, new name.</em></p><!-- rename-notice -->

<p align="center">
  <a href="https://hub.docker.com/r/drumsergio/cashpilot"><img alt="Docker Pulls" src="https://img.shields.io/docker/pulls/drumsergio/cashpilot?style=flat-square&logo=docker"></a>
  <a href="https://github.com/GeiserX/CashPilot/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/GeiserX/CashPilot?style=flat-square&logo=github"></a>
  <a href="https://github.com/GeiserX/CashPilot/releases"><img alt="Release" src="https://img.shields.io/github/v/release/GeiserX/CashPilot?style=flat-square"></a>
  <a href="https://github.com/GeiserX/CashPilot/blob/main/LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/github/license/GeiserX/CashPilot?style=flat-square"></a>
</p>

---

**Every earner, every box, one view.** CashPilotClub is a self-hosted dashboard for the software that earns from your spare bandwidth, compute and disk: bandwidth sharing, DePIN nodes, crypto mining, GPU compute and storage. A worker on each server starts the earners in Docker (through a socket proxy with the shipped compose files). CashPilotClub can fence the apps it runs off your home network, so they reach the internet and nothing else. The dashboard holds the catalog, the credentials and the earnings history, and shows every box: Docker workers, [CashPilotClub Desktop](https://github.com/GeiserX/CashPilot-Desktop) and [Android phones](https://github.com/GeiserX/CashPilot-android). Start with [Getting started](getting-started.md), then pick services in the [Service guides](guides/index.md).

Upgrading from 2.x? Upgrade the UI first, then every worker: [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) has the steps.

<div class="grid cards" markdown>

-   :material-docker: **[Getting started](getting-started.md)**

    ---

    Fetch the compose file, start the containers, create the owner account with the setup token.

-   :material-view-grid-outline: **[Service guides](guides/index.md)**

    ---

    <!-- n:catalogued -->78<!-- /n --> services: what each one needs, whether it runs in Docker, the payout minimum, and a setup guide.

-   :material-server-network: **[Fleet management](fleet.md)**

    ---

    One worker per server, one dashboard for all of them, every figure per server and per service.

-   :material-format-list-bulleted: **[Configuration reference](configuration.md)**

    ---

    Every setting, its default, and which source wins when two disagree.

</div>

## The dashboard

The dashboard is what you look at every day: the balances, a 7-day or 30-day earnings chart, the payouts waiting for your confirmation, and every deployed service with its status, balance, CPU and memory. Collectors read the balances of <!-- n:collectors -->21<!-- /n --> providers every hour; for the rest, check the provider's own dashboard. Below that, **Resource use per server** graphs hourly CPU, memory and network traffic for each server, or for one container, over 7 or 30 days. The **Payouts** page lists every service, the boxes that run it and the address each one pays to.

![The CashPilotClub dashboard: the balance first, a short list of what needs attention with a button for each, which service runs on which box, earnings per day, and the deployed services table with status, balance, CPU, memory and payout progress for eight services](images/screenshots/dashboard.png)

![Resource use per server for the desktop box over 7 days: hourly CPU, memory, and network down and up as three line charts](images/screenshots/resource-use.png)

<div class="cp-phone-gallery" markdown>
<figure markdown>
![The dashboard on a phone: the balance, then the problems to act on, each with its button](images/screenshots/dashboard-mobile.png)
<figcaption>The dashboard on a phone</figcaption>
</figure>
<figure markdown>
![The service catalog on a phone, with the services already running in the fleet listed first](images/screenshots/catalog-mobile.png)
<figcaption>The catalog</figcaption>
</figure>
<figure markdown>
![Step 2 of the setup wizard on a phone, picking services](images/screenshots/setup-wizard-mobile.png)
<figcaption>The setup wizard</figcaption>
</figure>
</div>

<div class="cp-shot-gallery" markdown>
<figure markdown>
![The first-run welcome page that appears after docker compose up, step 1 of 4, saying the owner account needs the setup token from the server logs](images/screenshots/onboarding.png)
<figcaption>First run: the welcome page creates the owner account with the setup token from the log</figcaption>
</figure>
<figure markdown>
![The service catalog: services already running in the fleet first, each row with what it runs on, its monthly estimate, what it needs, and Manage, Add, Details or Visit](images/screenshots/catalog.png)
<figcaption>The catalog, filterable by category</figcaption>
</figure>
<figure markdown>
![Step 2 of the setup wizard: a card per service, the ones already running marked with how many nodes run them, and app-only services greyed out](images/screenshots/setup-wizard.png)
<figcaption>The wizard: pick categories, pick services, enter credentials, deploy</figcaption>
</figure>
<figure markdown>
![The fleet page: four Linux boxes with their system, last report, power draw and containers, one box offline, the running cost of each machine, and the blocks to add a proxy or another box](images/screenshots/fleet.png)
<figcaption>The fleet: every worker, its host, and how to add the next one</figcaption>
</figure>
<figure markdown>
![The Payouts page: the service and box counts, the services whose state lives only on disk, and each deployed service with the boxes it runs on and where it pays out](images/screenshots/payouts.png)
<figcaption>Payouts: where each service pays, and what would be lost with a volume</figcaption>
</figure>
<figure markdown>
![The Settings page shows items that need attention above the earnings collection cards, with a section index on the left](images/screenshots/settings.png)
<figcaption>Settings: the credentials the collectors use, and their health</figcaption>
</figure>
</div>

## What it runs

- **<!-- n:docker -->32<!-- /n --> services run in Docker**, started by the worker from the catalog: no compose file to write. Bandwidth sharing (Honeygain, EarnApp, PacketStream, Repocket, Traffmonetizer, ProxyRack, and more), MystNodes, Anyone Protocol, Storj and Sia (hostd).
- **<!-- n:extension -->20<!-- /n --> services run as browser extensions, apps, or self-managed nodes** (Grass, Nodepay, Dawn, Helium, Blockcast BEACON, and more). CashPilotClub lists them with signup links and reads their balances where a collector exists.
- **Proxied copies**: an extra copy of a deployed service that leaves through a SOCKS5, HTTP CONNECT or Tailscale exit-node proxy, so one box earns on several IPs ([Proxied copies](proxies.md)).
- **<!-- n:gpu -->7<!-- /n --> GPU compute services** (Salad, Vast.ai, Clore.ai, io.net, Nosana, Golem, Flux) run on their own software, and Salad, Vast.ai, Clore.ai, io.net and Nosana need a GPU; CashPilotClub tracks them the same way.
- **Mining** includes CPU mining with [XMRig](guides/xmrig.md), [unMineable](guides/unmineable.md), and Kryptex Pool ([Monero](guides/kryptex-xmr.md) and [Tari RandomX](guides/kryptex-tari-randomx.md)), two GPU miners, [SRBMiner-Multi](guides/srbminer-multi.md) and KRig for Kryptex Pool ([Pearl](guides/kryptex-pearl.md) or [Quantus](guides/kryptex-quantus.md)), and **<!-- n:mining_pools -->4<!-- /n --> tracked pools**. Enter your pool payout address in CashPilotClub to read the unpaid balance. See [Mining](mining.md).
- <!-- n:active -->39<!-- /n --> active services and <!-- n:beta -->27<!-- /n --> in beta, <!-- n:catalogued -->78<!-- /n --> catalogued. The other <!-- n:retired -->12<!-- /n --> died, broke or were dropped; [Discontinued services](discontinued-services.md) says why, so nobody re-adds them.

The [Service guides](guides/index.md) table shows, for every service, what it needs (residential IP, GPU, disk), how it runs, the minimum payout and its status. Services marked residential-only do not pay a datacenter IP; the rest run on a VPS, except those that need your own hardware, such as onocoy's GNSS receiver.

## How it runs

```mermaid
graph LR
    A[You, in a browser] -->|Configure and deploy| B[CashPilotClub UI<br>port 8080, loopback in Compose]
    B -->|Container specs| C[CashPilotClub worker<br>one per server]
    C -->|Filtered Docker API| P[Socket proxy<br>one per server]
    P -->|Docker socket| D[Service containers]
    D -->|Status and resources| C
    C -->|Heartbeat every 60 s| B
    B -->|Collect balances every 60 min| E[Provider APIs]
    E -->|Balances| B
```

- The UI never touches Docker. It holds the catalog, the encrypted credentials, the earnings history and the users, and it is the only component that collects earnings, so nothing is counted twice.
- A worker reaches Docker on its server through a socket proxy, which holds the socket and refuses privileged containers and binds of `/` or of the socket. The worker starts the containers the UI asks for, and reports their status every 60 seconds. Every server that runs containers needs a worker; the UI can run on a machine without Docker.
- Both images (`drumsergio/cashpilot`, `drumsergio/cashpilot-worker`) share one version number and run on amd64 and arm64. See [How it works](how-it-works.md) and [Running on ARM](arm.md).
- An upgrade is `docker compose pull && docker compose up -d`. [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) lists only the releases that need more.

## What it does not do

- It does not create provider accounts. Each service needs your own signup; the wizard links to it and tells you which credentials to enter.
- It does not run the browser and desktop apps. It lists them, links their signup, and reads their balances where a collector exists.
- It does not collect in real time. Collectors run every 60 minutes by default (`CASHPILOT_COLLECT_INTERVAL`).
- It does not count a balance drop as a payout on its own. The dashboard asks you to confirm each one, because a drop can also be a provider correction.
- It does not fence every earner off your LAN. New Docker installs fence them by default, and Podman gets no fence. An upgraded install whose earners sit on Docker's default bridge stays unfenced until you press **Turn on isolation**. A network you name in `CASHPILOT_CONTAINER_NETWORK` gets your own rules only ([Network isolation](isolation.md#modes)). Since 2.0.7 Mysterium runs behind the fence too, but a node deployed through 2.0.6 stays on the host's network, unfenced, until you redeploy it ([Mysterium behind the fence](mysterium-fence.md)).
- It cannot promise earnings. What a setup makes depends on your country, your connection, your hardware and the services you run, and it can be zero; see the [FAQ](faq.md).

## Security

- Every service container runs with all Linux capabilities dropped (a few services add back only the ones they declare), `no-new-privileges` set and a PID limit.
- Stored credentials are encrypted at rest with a Fernet key at `/data/.fernet_key`. Back that file up: without it nothing can be decrypted. `CASHPILOT_ENCRYPTION_KEY` is used only when that file is absent, so on an instance that already has a key the variable changes nothing. To keep the key outside the data folder, see [Encryption key outside the data folder](encryption-key.md). It is not `CASHPILOT_SECRET_KEY`, which only signs login sessions.
- With the shipped Compose files, the worker reaches Docker through the socket proxy. The migration container also mounts the socket while it runs. In the Runtipi package, it then sleeps with the socket still mounted because Runtipi treats an exited service as a stopped app. The migration runs with no network or added capabilities. See [Security defaults](security-defaults.md) and [App stores](app-stores.md). In `docker-compose.yml` the UI is published on loopback by default and the worker's port 8081 is not published, because either could start containers on the host. The Unraid templates publish both.
- The proxy also limits the worker to the containers, volumes and networks it created, so a compromised worker cannot read the UI's `/data`, its encryption key or the keys in its environment ([owner isolation](security-defaults.md#docker-socket-proxy)).
- A redeploy replaces only the container you approved: the UI shows the container IDs it will replace, and the worker refuses if a container changed in the meantime. Proxied copies get the same check.
- [Security defaults](security-defaults.md) lists what ships enabled, [Protecting your home network](home-network-security.md) and [Network isolation](isolation.md) show how to keep the earners away from your LAN, router and host.
- To report a security problem, follow the [security policy](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md) and do not open a public issue.

## Getting help

- Something broken: read the [FAQ](faq.md), then open an [issue](https://github.com/GeiserX/CashPilot/issues) with your version and the `docker compose logs cashpilot-ui` lines around the error.
- Upgrading: [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) first, then the [release notes](https://github.com/GeiserX/CashPilot/releases).
- Removing CashPilotClub, or starting over on a clean machine: [Removing CashPilotClub completely](uninstall.md).
- Scraping metrics: [Prometheus metrics](guides/prometheus-metrics.md).
- Adding a service or sending a fix: [Development](development.md).
- The rest of the family: [Related projects](related.md).
- An AI agent setting CashPilotClub up for someone: [For AI agents](for-ai-agents.md).

## Useful tools & discounts

Hardware to run your earners on, crypto tax tools (10% off CoinTracking with code `G962413`, 10% off CoinLedger with code `CRYPTOTAX10`), hardware wallets and uptime monitoring: see [Tools & Discounts](tools.md).

<sub>The signup links in CashPilotClub and in these docs are referral links: if you sign up through one, the maintainer may earn a commission, at no extra cost to you.</sub>

## License

CashPilotClub is released under the [GPL-3.0-or-later](https://github.com/GeiserX/CashPilot/blob/main/LICENSE) license.
