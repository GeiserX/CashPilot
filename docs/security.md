# Security

CashPilotClub keeps the dashboard on loopback and encrypts stored service
credentials. In the shipped Docker Compose setup, a socket proxy filters
the worker's Docker requests. On supported Docker setups, new installs
also block connections from earners to your private network and the host.
For other installations, check the [LAN fence status](isolation.md#modes)
on **Fleet** and [test isolation](isolation.md#check-it-from-the-dashboard).

| Task | Guide |
|---|---|
| Check what your installation enforces | [Security defaults](security-defaults.md) and [Threat model](threat-model.md) |
| Verify a worker's firewall | [Network isolation](isolation.md) and [Test your isolation](isolation-check.md) |
| Protect the whole machine | [Set up and test a VLAN or guest network](home-network-security.md#1-give-it-its-own-network-segment) |
| Add gVisor or a separate guest kernel | [Security layers](security-layers.md) |
| Choose an exit IP for bandwidth sharing | [Proxy routes and monthly limits](home-network-security.md#choose-an-exit-ip-and-traffic-cap) |
| Verify an image or report a vulnerability | [Security policy](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md) and [private reporting](https://github.com/GeiserX/CashPilot/security/advisories/new) |

## Banned by design

We decline contributions that introduce any of these behaviors.

| CashPilotClub never | Why, and where it is enforced |
|---|---|
| Holds your keys, passwords or seeds on a server we run | Software on your machine is a different thing from a service that holds other people's secrets. Everything stays on your hardware ([SECURITY.md][sec-never]) |
| Offers key recovery | A recovery path we could run would mean we could decrypt your data. Back up `/data/.fernet_key` ([SECURITY.md][sec-never]) |
| Ships tooling to make one household look like several accounts | Providers that forbid it close accounts and keep the balance ([SECURITY.md][sec-never]) |
| Sends usage telemetry | The daily release check sends no identifier, only an `Accept` header, and `CASHPILOT_UPDATE_CHECK=off` stops it ([code][cp-update-check], [security defaults](security-defaults.md#tier-1-always-on-not-configurable)) |
| Sends your boxes' or proxies' public addresses to a lookup service unless you turn it on | IP checks score each address from public lists the UI downloads. That is `local`, the default, and it sends no address: it only fetches the lists from `iptoasn.com`, `raw.githubusercontent.com`, `check.torproject.org` and `www.spamhaus.org`. Only the owner can choose `online`, which sends each address to the services listed in [IP quality](ip-quality.md#the-online-services). With `off`, IP checks download and send nothing ([IP quality](ip-quality.md#three-modes)) |
| Runs a privileged container | The worker refuses it ([code][cp-privileged]), the deploy code fixes it to off ([code][cp-hardening]), and the socket proxy refuses it too ([policy][cp-policy]) |
| Gives the worker the raw Docker socket, in the shipped compose files | A proxy holds the socket and filters every call the worker sends. The filtering is the control ([compose][cp-proxy]). The TrueNAS app and the Cosmos listing do not ship the proxy yet ([app stores](app-stores.md)) |
| Adds a fee of its own, or mines for the maintainer | A miner mines to the wallet you enter ([example][cp-wallet]). Every fee that the miner software or the pool takes must be in the catalog with a source, and CashPilotClub shows it before you deploy ([code][cp-devfee]) |
| Sells a better rating | A provider's rating block has no grade, sponsor or featured field, and the loader refuses any key it does not know ([code][cp-ratings]) |
| Hides how it earns | The only income is referral links, and each one is disclosed ([README](https://github.com/GeiserX/CashPilot#supported-services), [Tools & Discounts](tools.md)) |

## Security scorecard

This table compares CashPilotClub with five other open projects that run several passive income apps in Docker. Each cell about another project links to the file it comes from, at the commit in the first row. We read them on 2026-11-29, and IGM and CashFactory again on 2026-12-09. If a cell is wrong or out of date, please [open an issue](https://github.com/GeiserX/CashPilot/issues). The [full comparison](comparison.md) covers more projects and more rows.

| | CashPilotClub | money4band | income-generator (IGM) | InternetIncome | earning-machine | CashFactory |
|---|---|---|---|---|---|---|
| Commit read | `main` at `cd7d87e` (2026-11-29) | `main` at `de001e9` (2026-11-23), after release 5.1.2 | Release 3.0.0-beta.10, tag commit `79f0193` (2026-12-04) | `main` at `4ebf4b0` (2026-11-23) | `main` at `ddd8c8d` (2024-02-16), no commits since | `main` at `0ff4bd0` (2025-04-08), no commits since |
| Code you can read | All of it, GPL-3.0 | All of it, GPL-3.0 | The scripts and compose files. The installer downloads a closed binary ([installer][igm-install]), and the licence forbids reverse engineering it to redistribute, integrate or host it ([licence][igm-license]) | One bash script, with no licence file | One compose file, GPL-3.0 | One compose file and a setup script. The LICENSE file is GPL-3.0, but the README forbids distributing modified copies ([licence][cf-license]) |
| Logins at rest | Encrypted (Fernet) in the UI's database. By default the key file sits in the same data folder. `CASHPILOT_ENCRYPTION_KEY_FILE` moves it elsewhere ([code][cp-fernet], [guide](encryption-key.md)) | Encrypted (Fernet) in `user-config.json`. By default the key file sits in a `.m4b` folder in the install folder, apart from the config. `M4B_DATA_DIR` moves it elsewhere ([code][m4b-key], [paths][m4b-datadir]) | Encrypted (AES-256 with openssl). The key file sits beside the vault ([code][igm-key]) | Plain text in `properties.conf` ([file][ii-conf]) | Plain text, typed into `docker-compose.yml` ([file][em-creds]) | Plain text in `.env` ([file][cf-env]) |
| Passwords in Docker's container config (`docker inspect`) | Yes by default. With `CASHPILOT_EARNER_SECRETS=file`, most are kept out ([code][cp-secret-env]) | Yes, Honeygain's password is a command argument ([catalog][m4b-honeygain]) | Yes, as variables and as command flags ([compose][igm-password]) | Yes, as `docker run` arguments ([script][ii-password]) | Yes, as command arguments ([file][em-creds]) | Yes, as command arguments ([file][cf-password]) |
| App container limits | Every capability dropped except those the catalog grants, `no-new-privileges` and a process limit. Privileged mode refused ([code][cp-hardening]) | `no-new-privileges` on every non-privileged app ([code][m4b-nnp]). The proxy container is privileged ([template][m4b-tun]) | None on the apps. The proxy container gets `NET_ADMIN` with `no-new-privileges` and a process limit ([compose][igm-proxy]) | None. Ebesucher runs with `seccomp=unconfined` ([script][ii-seccomp]) | None | None |
| Who holds the Docker socket | Two holders. The worker goes through a filtering proxy with no network ([compose][cp-proxy]). An Unraid worker installed before the proxy template, the TrueNAS app and the Cosmos listing still give the worker the raw socket, and so does the package in the open CasaOS app store pull request ([app stores](app-stores.md)) | Watchtower, with the raw socket ([template][m4b-watchtower]) | With IGM Guard on, the default for new installs: a socket proxy (sockguard) on an internal network, which Watchtower calls ([compose][igm-sockguard]). If that switch fails, IGM says so and Watchtower keeps the raw socket ([code][igm-guard-switch]). With Guard off, as an install that already runs IGM apps stays until you turn it on: Watchtower, with the raw socket ([compose][igm-watchtower-raw]) | Four restart helpers ([script][ii-helper], [2][ii-helper2], [3][ii-helper3], [4][ii-helper4]) and Watchtower ([script][ii-watchtower]), each with the raw socket | Watchtower, with the raw socket ([file][em-watchtower]) | Portainer, published on ports 8000, 9000 and 9443 on every interface ([file][cf-portainer]), and two Watchtowers ([file][cf-watchtower-ps], [2][cf-watchtower-efm]), each with the raw socket |
| App image updates | Since v3.2.1, a daily check you set per fleet, box or app. It watches each new container for 2 minutes and starts the old one again if the new one fails ([code][cp-image-updates]) | Watchtower every 4 hours ([template][m4b-watchtower]), on by default ([template][m4b-wt-default]) | Watchtower every 4 hours ([compose][igm-watchtower]) | Watchtower `:nightly` once a day, off by default ([script][ii-watchtower], [config][ii-autoupdate]) | Watchtower every 60 seconds, meant for PacketStream only. It names `earning-machine_psclient_1`, but the container is called `psclient`, so it updates nothing ([file][em-watchtower]) | Two Watchtowers, one for PacketStream and one for EarnFM. The other 9 apps are not updated ([file][cf-watchtower-ps], [2][cf-watchtower-efm]) |
| Image tags | Read later, at `02664c3` (2026-12-09): every active and beta catalog image is pinned by digest, since `60f4dba` (2026-11-30), and a test fails when one is not ([test][cp-pin-test]). A [custom service](custom-services.md) can use a tag without a digest | 14 of its 15 apps use `:latest`, and URnetwork uses `:g4-latest` ([example][m4b-honeygain], [URnetwork][m4b-urnetwork]) | Mostly no tag, so Docker uses `latest` ([compose][igm-hosting]). A few apps get a tag from `apps.json`, such as EarnApp's `:alpine` ([apps][igm-apps]) | Mostly `:latest` ([example][ii-seccomp]). Watchtower uses `:nightly` ([script][ii-watchtower]) | `:latest` or no tag, except EarnApp `:lite` ([file][em-images]) | `:latest` or no tag, except EarnApp `:lite` ([file][cf-compose]) |
| LAN isolation | On by default for new Docker installs, not on Podman: a firewall table drops your LAN, the host, your tailnet and cloud metadata ([code][cp-fence]) | Its own bridge subnet, which does not block the LAN ([config][m4b-subnet]) | IGM Guard, on by default for new installs since 3.0.0-beta.10. A firewall table drops private ranges, the tailnet range, link-local metadata and traffic to the host ([code][igm-guard]). An install that already runs IGM apps stays off until you turn it on ([code][igm-guard-mode], [release notes][igm-release]) | None | None. Its bridge uses `172.106.0.0/16`, which is public address space, not a private range ([file][em-subnet]) | None. Its bridge uses `172.106.0.0/16`, which is public address space, not a private range ([file][cf-subnet]) |
| Dashboard exposure | Bound to `127.0.0.1` by default in Docker Compose ([compose][cp-bind]). The Unraid template publishes it on every interface. The first account needs a setup token from the logs ([code][cp-setup]) | Bound to `127.0.0.1` by default ([code][m4b-bind]) | Per its README, a web UI on port 4747 that the LAN can reach ([README][igm-webui]) | Browser apps published on every interface unless you set `CLOSE_ALL_PORTS` ([script][ii-port]), with the default password `internetincome` ([config][ii-browser-pw]) | No dashboard | A bookmarks page on port 80 ([file][cf-web]) and Portainer ([file][cf-portainer]), both published on every interface |
| Private vulnerability reporting | On, with a [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md) | Off. A [SECURITY.md][m4b-security] asks you to contact the developers | Off, no SECURITY.md | Off, no SECURITY.md | Off, no SECURITY.md | Off, no SECURITY.md |

"Private vulnerability reporting" is the answer of GitHub's API (`GET /repos/<owner>/<repo>/private-vulnerability-reporting`) on 2026-11-29, and for IGM and CashFactory on 2026-12-09.

Every project here passes app logins to the containers, so the logins of the apps on a host are readable by anyone with root on that host. CashPilotClub cannot change that. It can keep the logins out of Docker's container config and off your other machines ([threat model](threat-model.md#limits)).

[sec-never]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/SECURITY.md#what-cashpilot-will-never-do
[cp-update-check]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/update_check.py#L137-L138
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L2149-L2150
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/orchestrator.py#L1713-L1730
[cp-policy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L322-L344
[cp-proxy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L139-L179
[cp-wallet]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/services/mining/unmineable.yml#L59-L64
[cp-devfee]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/catalog.py#L241-L253
[cp-ratings]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/ratings.py#L10-L36
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/database.py#L52-L109
[cp-secret-env]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/secret_env.py#L1-L25
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/lan_fence.py#L106-L116
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-bind]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L42-L43
[cp-setup]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/deps.py#L177-L190

[m4b-key]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/money4band/core/crypto.py#L20-L22
[m4b-datadir]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/money4band/core/paths.py#L68-L100
[m4b-honeygain]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/config/catalog/supported/HONEYGAIN.json#L7-L20
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/money4band/docker/compose_builder.py#L458-L461
[m4b-tun]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/template/user-config.json#L51-L77
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/template/user-config.json#L78-L98
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/config/m4b-config.json#L360-L364
[m4b-wt-default]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/template/user-config.json#L25-L28
[m4b-urnetwork]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/config/catalog/supported/URNETWORK.json#L7
[m4b-bind]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/money4band/api/server.py#L613-L624
[m4b-security]: https://github.com/MRColorR/money4band/blob/de001e9d9186f9d324f8d9615d67e1923bb35e40/.github/SECURITY.md

[igm-install]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L94-L119
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE#L77-L79
[igm-key]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-password]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L196
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json#L12-L16
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410

[ii-conf]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/properties.conf#L24-L30
[ii-password]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L986
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L559
[ii-helper]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L535
[ii-helper2]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L604
[ii-helper3]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L671
[ii-helper4]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L1210
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L1411-L1417
[ii-autoupdate]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/properties.conf#L107
[ii-port]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/internetIncome.sh#L548-L556
[ii-browser-pw]: https://github.com/engageub/InternetIncome/blob/4ebf4b07dc6c4b7589f0e79a463b2ad1c7c295cc/properties.conf#L131-L136

[em-creds]: https://github.com/jf-m/earning-machine/blob/ddd8c8dd735fcbf65146e4fc90db220da0fc9bf3/docker-compose.yml#L20-L21
[em-watchtower]: https://github.com/jf-m/earning-machine/blob/ddd8c8dd735fcbf65146e4fc90db220da0fc9bf3/docker-compose.yml#L42-L59
[em-images]: https://github.com/jf-m/earning-machine/blob/ddd8c8dd735fcbf65146e4fc90db220da0fc9bf3/docker-compose.yml#L7-L128
[em-subnet]: https://github.com/jf-m/earning-machine/blob/ddd8c8dd735fcbf65146e4fc90db220da0fc9bf3/docker-compose.yml#L138-L144

[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-password]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L76
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-web]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L16-L22
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-subnet]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L276-L282
