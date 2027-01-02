# How CashPilotClub compares { #how-cashpilot-compares }

This page compares CashPilotClub with the other open projects that run several passive income apps in Docker. We checked every project on 2026-12-09: its newest commit and release, its stars, and the dead providers it still starts. We also read every IGM and CashFactory cell again that day. The money4band and HA add-ons columns describe the releases named below, which we read on 2026-11-04. We read CashPilotClub's column on 2026-11-28, and InternetIncome's on 2026-12-09. Each cell about another project links to the file it comes from, at a fixed commit, so you can check it yourself. If a cell is wrong or out of date, please [open an issue](https://github.com/GeiserX/CashPilot/issues).

## Projects compared

| Project | What we checked | Stars on 2026-12-09 | License |
|---|---|---|---|
| [money4band][m4b-tree] | Release 5.0.0, tag commit `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Release 3.0.0-beta.10, tag commit `79f0193` (2026-12-04), plus the README's claims about its closed binary | 245 | Proprietary, [own license v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` at `91c3389` (2026-12-07) | 259 | No LICENSE file. The [README][ii-license] allows copying the original and forbids distributing modified copies |
| [CashFactory][cf-tree] | `main` at `0ff4bd0` (2025-04-08) | 410 | The [LICENSE][cf-license-file] file is GPL-3.0, but the [README][cf-license] forbids distributing modified copies |
| [home-assistant-passive-income][ha-tree] (HA add-ons) | Release 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | The current catalog on `main`: the counts in its column are generated, so they move with every catalog change | 91 | GPL-3.0 |

money4band had two code lines when we checked. Its default branch `main` (`3bfafb1`) held the 4.x code, and release 5.0.0 was built from a separate history. Since then `main` has moved to 5.x. It is at `de001e9` (2026-11-23), three commits after release 5.1.2. This page compares release 5.0.0.

IGM's web UI, fleet management and installer binary are closed source and not in its repository. Where a cell depends on them, it says "README claims" and links the README line. Everything else in IGM's column comes from the shell scripts and compose files in the repo.

Left out: [earning-machine](https://github.com/jf-m/earning-machine) and [passiveMachine](https://github.com/Xpl0itU/passiveMachine) have had no commits since 2024. A GitHub search found nothing else maintained that runs more than one app, only single-app images.

## Short version

- **InternetIncome, money4band, IGM and, since v1.69.0, CashPilotClub can earn on many IPs through proxies.** The first three run each app once per proxy, and proxies are InternetIncome's main feature. CashPilotClub runs extra copies of a service already deployed on a worker, each through a SOCKS5, HTTP CONNECT or Tailscale exit-node proxy ([proxied copies](proxies.md)).
- **InternetIncome starts 25 apps, IGM starts 20 and CashPilotClub's worker starts <!-- n:docker -->31<!-- /n -->.** CashPilotClub tracks more services in total (<!-- n:live -->66<!-- /n -->) because it also follows browser extension, desktop and GPU services that it does not run. Since v1.64.0 it can also run any image you name as a [custom service](custom-services.md).
- **money4band and IGM claim daily rewards for you, and CashPilotClub does not.** money4band and IGM keep app images current with Watchtower. In money4band, Watchtower holds the Docker socket. In IGM, it goes through a socket proxy once IGM Guard has switched it over, and holds the socket when Guard is off. Since v3.2.1 CashPilotClub has its own daily check, through its socket proxy. New installs update by themselves, and upgraded installs start with the check off. It skips images pinned by digest. When a new build fails, it starts the old container again, and tells you if that fails too.
- **CashPilotClub is the only one here that reads balances from your provider accounts and keeps a history.** money4band 5.0.0 shows estimates from its own catalog, not your accounts. The others link to each provider's dashboard.
- **CashPilotClub is the only open-source one here with one UI for many servers.** IGM's README claims fleet management, but that code is in its closed binary.
- **CashPilotClub (since v1.70.0) and IGM (since 3.0.0-beta.10, 2026-12-04) keep earner containers off your LAN by default, with limits.** In IGM the default covers new installs and installs with no IGM app yet. An install that already runs IGM apps stays off until you turn IGM Guard on ([release notes][igm-release], [code][igm-guard-mode]). In CashPilotClub it is on for new installs and for upgraded installs with no earner on Docker's default bridge. An upgraded install whose earners already sit on that bridge keeps them there until you turn isolation on, and a network you name in `CASHPILOT_CONTAINER_NETWORK` gets no fence from CashPilotClub ([isolation](isolation.md#modes)). Since 2.0.7 Mysterium runs behind the fence too; a node deployed through 2.0.6 stays on the host's network, unfenced, until you redeploy it ([Mysterium behind the fence](mysterium-fence.md)).
- **Every other project here still starts IPRoyal Pawns, which ended bandwidth sharing in 2026 ([Pawns][pawns-end]).** IGM still offers 5 dead providers, InternetIncome 4, money4band 5.0.0 3 (1 in 5.1.2), CashFactory 2 and the HA add-ons 1 ([row below](#side-by-side)). CashPilotClub keeps a maintained catalogue: it hides every provider it marks dead and refuses to deploy it. [Discontinued services](discontinued-services.md) gives the reason for most of them. A weekly check looks for provider links that stopped working ([workflow][cp-liveness]).

## Side by side

CashPilotClub's column describes the current catalog on `main`, not a release: its counts are generated from the catalog, so between releases they can describe unreleased code. Each of its cells is short, and the [notes under the table](#cashpilot-notes) hold the details and the code links. The other columns describe the commits in the table above.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA add-ons |
|---|---|---|---|---|---|---|
| Apps it can start (see [how we counted](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> run by the worker, plus [custom images](custom-services.md); <!-- n:live -->66<!-- /n --> tracked in total | 15 ([catalog][m4b-catalog]). The README says 35, which [includes][m4b-readme-35] community and dropped apps | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([compose file][cf-compose]) | 10 ([add-on folders][ha-tree]) |
| Dead providers it still starts (see [how we counted](#how-we-counted)) | None. A provider marked dead, broken or dropped is hidden and refused at deploy ([code][cp-undeployable]) | 3 of 15: IPRoyal Pawns, BearShare and PacketShare ([catalog][m4b-catalog]). Release 5.1.2 dropped BearShare and PacketShare and still starts Pawns ([5.1.2][m4b-512-pawns]) | 5 of the 20 in `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode and WizardGain ([apps][igm-apps]). Its compose files also still define BearShare and PacketShare, 7 in all ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 of 25: Pawns, PacketShare, Peer2Profit and WizardGain ([script][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). Its Depin block also logs in to Gradient, whose node rewards ended in August 2025 ([script][ii-depin]) | 2 of 11: Pawns and Peer2Profit ([compose][cf-dead]) | 1 of 10: Pawns ([add-on][ha-pawns]) |
| How you install it | Docker Compose: one UI, plus a worker on each server ([fleet](fleet.md)) | Python CLI or a prebuilt binary that writes a compose file ([release][m4b-tree]) | `curl \| sh` installer ([README][igm-install]) that downloads a closed binary, checked only against a SHA256SUMS file from the same release ([installer][igm-installer-sums]) | One bash script of 1,788 lines that calls `sudo docker run` ([script][ii-script]) | A static compose file plus `setup.sh` run with sudo ([setup][cf-setup]) | A Home Assistant add-on repository; needs Home Assistant OS or Supervised |
| Many servers, one view | Yes ([fleet](fleet.md)) | No, one stack per device | README claims yes, in the closed binary ([README][igm-features]) | No | No | No |
| Many proxies or IPs | Yes, through SOCKS5, HTTP CONNECT or Tailscale exit-node proxies ([proxied copies](proxies.md), [notes](#cashpilot-notes)) | Yes ([README][m4b-features], [code][m4b-multiproxy]) | Yes ([README][igm-features], [compose][igm-proxy]) | Yes, its main feature ([README][ii-readme-top]) | No | No |
| Earnings | <!-- n:collectors -->23<!-- /n --> collectors read balances from your provider accounts and keep a history | Estimates from catalog ranges, not account data ([code][m4b-earnings]) | None found in the scripts | None | None | None |
| Payouts | Proposes a payout when a balance drops, and records it once you confirm ([schema][cp-payouts]) | None | None | None | None | None |
| Daily reward claiming | No | Yes, sidecars ([README][m4b-features]) | Yes ([README][igm-features], [compose][igm-sidecars]) | No | No | No |
| Credentials at rest | Encrypted (Fernet) in the UI's database. Since v3.1.0 the key can live outside the data folder, as a Docker secret or from a secret manager ([notes](#cashpilot-notes)) | Encrypted (Fernet); the key file sits in the data directory ([code][m4b-crypto]) | Encrypted (AES-256 with openssl); the key file sits beside the vault ([code][igm-encryptor]) | Plain text in `properties.conf`; some passwords are passed as `docker run` arguments ([script][ii-password-arg]) | Plain text in `.env` ([file][cf-env]) | Add-on options, stored by the Supervisor in `/data/options.json` ([HA docs][ha-options]) |
| Earner container settings | Capabilities dropped except those the catalog grants; `no-new-privileges`, a pids limit; privileged refused ([notes](#cashpilot-notes)) | `no-new-privileges` on every non-privileged service ([code][m4b-nnp]); the proxy container is privileged with `NET_ADMIN` ([template][m4b-tun]) | Nothing set on app services; Mysterium gets `NET_ADMIN` ([compose][igm-hosting-myst]); the proxy container gets `NET_ADMIN`, with `no-new-privileges` and a pids limit ([compose][igm-proxy]) | Ebesucher runs with `seccomp=unconfined` ([script][ii-seccomp]); proxy containers and Mysterium get `NET_ADMIN` | Nothing set | No add-on asks for privileged, host network or Docker API access ([example config][ha-config]) |
| Docker socket mounted into | The socket proxy, which filters every call, and a one-shot container when you move an older install ([notes](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | With IGM Guard on, the default for new installs: a socket proxy (sockguard) on an internal network, which Watchtower calls ([compose][igm-sockguard]). If that switch fails, IGM says so and Watchtower keeps the raw socket ([code][igm-guard-switch]). With Guard off: Watchtower, with the raw socket ([compose][igm-watchtower-raw]). Watchtower's root filesystem is read-only and it sets `no-new-privileges` ([compose][igm-watchtower]) | Four restart helper containers ([script][ii-sock-helper]) and Watchtower ([script][ii-watchtower]) | Portainer, published on ports 8000, 9000 and 9443 on all interfaces ([compose][cf-portainer]), and two Watchtowers ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | None |
| Image tags | Every catalog earner image the worker can deploy (<!-- n:digest_pinned -->31<!-- /n --> of <!-- n:docker -->31<!-- /n -->) is pinned by digest, checked by a test ([test][cp-pin-test]). A [custom service](custom-services.md) can use a tag without a digest | All 15 app images use `:latest` ([example][m4b-image]); proxy container pinned to v2.6.0, Watchtower to `:1` | Mostly no tag, so Docker uses `latest` ([compose][igm-hosting]). A few apps get a tag from `apps.json`, such as EarnApp's `:alpine` on every platform and Traffmonetizer's ARM tags ([apps][igm-apps]) | Mostly `:latest` ([example][ii-seccomp]); EarnApp `:lite`, Honeygain pinned to 0.6.6 when proxied on amd64 ([script][ii-honeygain]), Traffmonetizer per-arch tags on ARM; Watchtower `:nightly` | `:latest` or no tag, except EarnApp `:lite` ([compose][cf-compose]) | One version per add-on, bumped by a daily CI job ([workflow][ha-bump], [example][ha-dockerfile]) |
| App image updates | Since v3.2.1, a daily check that you set per fleet, box or app: off, notify only or update automatically. New installs start on update automatically, upgraded installs on off. Images pinned by digest are skipped. A new container that fails within 2 minutes is replaced by the old one, and you are told if the old one does not start ([image updates](image-updates.md), [code][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | Watchtower every 4 hours ([compose][igm-watchtower]) | Watchtower once a day, if you turn it on ([script][ii-watchtower]) | Two Watchtowers, each limited to one app, PacketStream ([compose][cf-watchtower-ps]) and EarnFM ([compose][cf-watchtower-efm]); the other 9 apps are not updated | Home Assistant's add-on updates |
| LAN isolation | On by default for new Docker installs, not on Podman ([isolation](isolation.md#lan-isolation-by-default), [notes](#cashpilot-notes)) | Own bridge subnet ([config][m4b-subnet]), which does not block the LAN | IGM Guard, on by default for new installs since 3.0.0-beta.10. A firewall table drops private ranges, the tailnet range, link-local metadata and traffic to the host ([code][igm-guard]). An install that already runs IGM apps stays off until you turn it on ([code][igm-guard-mode], [release notes][igm-release]) | None found | None found | None found |
| ARM | arm64 UI and worker, with a platform check before each deploy ([ARM](arm.md)) | arm64 and armv7 binaries ([release][m4b-release]) | README claims amd64 and arm64, arm32 with limits, and sets up QEMU ([README][igm-arch]) | Needs binfmt emulation for amd64-only images ([README][ii-arm]) | README says it does not work on a Raspberry Pi ([README][cf-raspberry]) | Per add-on; ProxyRack is amd64 only ([config][ha-proxyrack]) |
| UI | Web UI, plus Desktop, Android, MCP and Home Assistant clients | CLI, menus and a local web dashboard bound to 127.0.0.1 by default ([code][m4b-bind]) | CLI, menus, and per the README a web UI on port 4747 reachable on the LAN ([README][igm-webui]) | None, a script | A bookmarks page on port 80 plus Portainer ([README][cf-ui]) | The Home Assistant add-on panel |
| Latest release | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. This page compares 5.0.0 | 3.0.0-beta.10, 2026-12-04 | No versioned releases | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. This page compares 2.0.6 |
| Outbound calls besides the apps | Update check, public-IP lookup, exchange rates and on-chain balances ([notes](#cashpilot-notes)) | GitHub releases, for its update check ([code][m4b-updater]); Docker Hub and ghcr.io, to check image tags ([code][m4b-registry]); when you run the IP check, `api.ipify.org`, `ifconfig.me` or `icanhazip.com` for your public IP and `ip-api.com` over plain HTTP for IP scores ([code][m4b-ipscore]) | GitHub releases ([code][igm-version]); `api.ipify.org`, `ifconfig.me` or `icanhazip.com` for your public IP ([code][igm-ifconfig]); `ip-api.com` over plain HTTP for IP scores ([code][igm-ipscore]). The closed binary was not checked | None found | None found | None found |

### Notes on CashPilotClub's column { #cashpilot-notes }

- **Many proxies or IPs.** Since v1.69.0 CashPilotClub runs extra copies of a service already deployed on a worker, each through its own proxy. SOCKS5 and HTTP CONNECT carry TCP only: the tunnel lets out only TCP to the proxy's port, so SOCKS5 UDP relays are dropped. A Tailscale exit node carries UDP too. The earner shares the network namespace of a tunnel container ([code][cp-proxy-deploy]). That namespace lets out only loopback, the tunnel and the tunnel's own connection to the proxy: TCP to its address and port, or tailscaled's marked packets ([tunnel firewall][cp-tunnel-fw]). Since v3.2.1, a copy that holds `NET_ADMIN`, `NET_RAW` or `/dev/net/tun` gets a namespace of its own on an internal network, whose only way out is a gate. The gate applies those rules in its own namespace, out of the copy's reach ([isolated tunnels](proxies.md#copies-that-need-net_admin-or-net_raw)). So a dead proxy stops the earner instead of leaking its traffic ([how it works](proxies.md#how-it-works)). A service cannot run through a proxy when it needs host networking, published ports, a GPU, a host device other than `/dev/net/tun`, or `SYS_ADMIN`, or when its terms forbid proxies or containers. A copy also cannot share a host folder with the original. Since v3.2.1, `NET_ADMIN`, `NET_RAW` and `/dev/net/tun` run after the owner ticks each; before, each was refused. A service whose terms can suspend the account (Honeygain) ran before, and now needs a tick too. So since v3.2.1 <!-- n:noproxy -->15<!-- /n --> of the <!-- n:docker -->31<!-- /n --> earners earn only from the server's own IP ([what cannot](proxies.md#what-cannot-run-through-a-proxy)).
- **Earnings.** Some collectors need a cookie or token copied from your browser, and some of those expire. Each service's guide says which.
- **Credentials at rest.** By default the UI keeps the encryption key file in the same data volume as the database ([code][cp-fernet]). Since v3.1.0, `CASHPILOT_ENCRYPTION_KEY_FILE` moves the key out of it, for example to a Docker secret or a secret manager. The UI then refuses to start on a key that decrypts none of the stored credentials ([guide](encryption-key.md)). On new installs (and on upgraded installs after switching in Settings or setting `CASHPILOT_EARNER_SECRETS=file`), the worker keeps the passwords of supported catalog earners out of Docker's container config (`docker inspect`) by handing them in through a file before the container starts ([guide](earner-secrets.md)). Upgraded installs that already hold earner passwords in Docker's config stay on environment variables until you switch them.
- **Earner container settings.** The worker drops every capability, then adds back what the catalog lists for the service. It sets `no-new-privileges` and a pids limit, and it refuses privileged containers ([code][cp-hardening], [code][cp-privileged], [security defaults](security-defaults.md)). Mysterium runs in its own network namespace on the fenced bridge with `NET_ADMIN`, `SETUID` and `SETGID`, on an image pinned by digest ([catalog][cp-myst]). An optional gVisor runtime can add a user-space kernel ([runtimes](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Docker socket.** Since v1.71.0 the worker has no socket. The socket proxy holds it: `drumsergio/cashpilot-socket-proxy` with the sockguard policy baked into the image ([compose][cp-sock]). Its filtering is the control. Its `:ro` mount is not, because a read-only bind of a Unix socket still allows the full Docker API. The worker gets a filtered copy that refuses privileged containers, binds of `/` or of the socket, and capabilities or devices outside the catalog's ([socket proxy](security-defaults.md#docker-socket-proxy)). An earner never gets the socket ([code][cp-mounts]). Since sockguard 2.4.10 the proxy binds a listed host path only as itself, so a symlink planted in an allowed folder leads nowhere, and since v4.0.2 `cashpilot-socket-proxy` refuses nested paths in `CASHPILOT_PROXY_BIND_MOUNTS` and `CASHPILOT_COMPOSE_DIR` at startup ([details](security-defaults.md#docker-socket-proxy)). The TrueNAS and Cosmos listings, and an Unraid worker installed before the proxy template, still mount the raw socket in the worker ([app stores](app-stores.md)).
- **LAN isolation.** On by default since v1.70.0, for new installs and for upgraded installs with no earner on Docker's default bridge. The worker puts earners on its own bridge and writes a firewall table for it ([code][cp-fence]). The table drops private ranges, the tailnet range, cloud metadata, the host's connected subnets and the host itself. With public IP detection on, it also drops the home's public IP ([isolation](isolation.md#lan-isolation-by-default)). An upgraded install whose earners already sit on the default bridge stays there until you press **Turn on isolation**. `CASHPILOT_ISOLATION=off` turns it off. With `CASHPILOT_CONTAINER_NETWORK` set, CashPilotClub writes no fence for that network, and the firewall rules are yours. On Podman there is no fence, and the fleet page says so ([modes](isolation.md#modes), [code][cp-fence-mode]). Since 2.0.7 Mysterium is fenced too. A node deployed through 2.0.6 stays on the host's network until you redeploy it ([Mysterium behind the fence](mysterium-fence.md)). A check shows what earners can reach ([check](isolation-check.md)).
- **Outbound calls.** Besides the apps themselves, CashPilotClub calls:
    - GitHub releases, once a day, for its update check (`CASHPILOT_UPDATE_CHECK=off` stops it, [code][cp-update]).
    - `api.ipify.org`, `ifconfig.me` or `icanhazip.com` once an hour from each worker, for its public IP (`CASHPILOT_EGRESS_DETECT=off` stops it, [code][cp-egress]).
    - CoinGecko and Frankfurter, for exchange rates ([code][cp-rates]).
    - mempool.space, api.kaspa.org and public Ethereum, Ethereum Classic, Polygon and Solana RPC nodes, for [on-chain balances](onchain.md).
    - iptoasn.com, for CashPilotClub's network-name table, at most once a week, while a worker has [activity](activity.md#network-names-and-countries) turned on or IP checks are not off ([code][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org and spamhaus.org, for the [IP quality](ip-quality.md) lists, at most daily (the Tor list every 6 hours). No egress address is sent. Settings → IP checks → Off stops them.
    - proxycheck.io, api.ipapi.is and api.abuseipdb.com, only when the owner turns IP checks to online. Each gets the egress address it checks ([IP quality](ip-quality.md#the-online-services)).
    - each provider, for collectors.

    The dashboard serves its fonts and Chart.js itself, so a page view calls no CDN.

None of the projects sends usage telemetry in the code we read. IGM's closed binary could not be read.

The other projects here pass app credentials to containers as environment variables, and InternetIncome passes some as command arguments too, so on the host that runs the apps they are plain text in Docker's container config (`Env` and `Args` in `docker inspect`), readable by anyone with Docker access. CashPilot Club keeps the passwords of supported catalog earners out of Docker's config by default on new installs; upgraded installs that have not switched keep them in `Env` until you switch in Settings (see the CashPilot Club notes). The "Credentials at rest" row describes the stored copy only.

## How we counted

- **CashPilotClub.** Services in the catalog with status active or beta and a Docker image, not counting GPU compute or mining pools. The number on this page comes from `scripts/generate_readme_tables.py`, and CI fails if it drifts.
- **money4band 5.0.0.** One JSON file per app in `config/catalog/supported/`: 15. The README's "35 apps" also counts the community catalog, which is off by default ([config][m4b-community]), apps with no Docker image, and dropped apps.
- **IGM.** Entries in `apps.json`: 20, all enabled. The proxy container, Watchtower and the claim sidecars are not counted.
- **InternetIncome.** Each `# Starting ... container` comment block in `internetIncome.sh`, other than the proxy and Watchtower blocks: 26. Ebesucher's Chrome and Firefox blocks are one app, and so are EarnFM and EarnFM Fleetshare, which use the same EarnFM account. The Depin extensions block starts Grass and Gradient ([script][ii-depin]), two apps. Total 25. The README table lists 30 apps, some with a signup link only.
- **CashFactory.** Earning services in `docker-compose.yml`: 11. Portainer, the web server and the two Watchtowers are not counted. One service is commented out.
- **HA add-ons.** Add-on folders with a config file: 10. Nine use `config.yaml` and EarnFM uses `config.yml` ([EarnFM][ha-earnfm]).
- **Dead providers.** A provider counts as dead when our [discontinued services](discontinued-services.md) page lists it as dead. Pawns counts too: its own page says it no longer offers bandwidth sharing ([Pawns][pawns-end]). We checked each list on 2026-12-09.

We did not check whether each app on each list still pays out.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
