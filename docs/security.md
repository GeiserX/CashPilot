# Security

CashPilot runs closed-source apps from third parties on your own machines, on your own network, with logins to accounts that hold money. So security comes first in every design choice. This page is the start. It says what CashPilot never does, how it compares with other projects, and where to read more.

- [Threat model](threat-model.md): what we protect, from whom, and the code that enforces each control.
- [Security defaults](security-defaults.md): what is always on, what you can change, and what each change costs.
- [Security layers](security-layers.md): the socket proxy, the LAN fence, gVisor and the Secure VM, and how to add each one.
- [Network isolation](isolation.md) and [Test your isolation](isolation-check.md): how earners are kept off your LAN, and how to check it on your own box.
- [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md): how to report a vulnerability. Use [a private advisory](https://github.com/GeiserX/CashPilot/security/advisories/new), never a public issue.

## Banned by design

Each row is a decision we made on purpose. A pull request that adds one of them will be declined.

| CashPilot never | Why, and where it is enforced |
|---|---|
| Holds your keys, passwords or seeds on a server we run | Software on your machine is a different thing from a service that holds other people's secrets. Everything stays on your hardware ([SECURITY.md][sec-never]) |
| Offers key recovery | A recovery path we could run would mean we could decrypt your data. Back up `/data/.fernet_key` ([SECURITY.md][sec-never]) |
| Ships tooling to make one household look like several accounts | Providers that forbid it close accounts and keep the balance ([SECURITY.md][sec-never]) |
| Sends usage telemetry | The daily release check sends no identifier, only an `Accept` header, and `CASHPILOT_UPDATE_CHECK=off` stops it ([code][cp-update-check], [security defaults](security-defaults.md#tier-1-always-on-not-configurable)) |
| Runs a privileged container | The worker refuses it ([code][cp-privileged]), the deploy code fixes it to off ([code][cp-hardening]), and the socket proxy refuses it too ([policy][cp-policy]) |
| Gives the worker the raw Docker socket, in the shipped compose files | A proxy holds the socket and filters every call the worker sends. The filtering is the control ([compose][cp-proxy]). The TrueNAS app does not ship the proxy yet ([app stores](app-stores.md)) |
| Adds a fee of its own, or mines for the maintainer | A miner mines to the wallet you enter ([example][cp-wallet]). Every fee that the miner software or the pool takes must be in the catalog with a source, and CashPilot shows it before you deploy ([code][cp-devfee]) |
| Sells a better rating | A provider's rating block has no grade, sponsor or featured field, and the loader refuses any key it does not know ([code][cp-ratings]) |
| Hides how it earns | The only income is referral links, and each one is disclosed ([README](https://github.com/GeiserX/CashPilot#supported-services), [Tools & Discounts](tools.md)) |

## Security scorecard

This table compares CashPilot with four other open projects that run several passive income apps in Docker. Each cell about another project links to the file it comes from, at the commit we read on 2026-11-29. If a cell is wrong or out of date, please [open an issue](https://github.com/GeiserX/CashPilot/issues). The [full comparison](comparison.md) covers more projects and more rows.

| | CashPilot | money4band | income-generator (IGM) | InternetIncome | earning-machine |
|---|---|---|---|---|---|
| Commit read | `main` at `cd7d87e` (2026-11-29) | `main` at `de001e9` (2026-11-23), after release 5.1.2 | `main` at `65e900d` (2026-10-20) | `main` at `4ebf4b0` (2026-11-23) | `main` at `ddd8c8d` (2024-02-16), no commits since |
| Code you can read | All of it, GPL-3.0 | All of it, GPL-3.0 | The scripts and compose files. The installer downloads a closed binary ([installer][igm-install]), and the licence forbids reverse engineering it to redistribute, integrate or host it ([licence][igm-license]) | One bash script, with no licence file | One compose file, GPL-3.0 |
| Logins at rest | Encrypted (Fernet) in the UI's database. By default the key file sits in the same data folder. `CASHPILOT_ENCRYPTION_KEY_FILE` moves it elsewhere ([code][cp-fernet], [guide](encryption-key.md)) | Encrypted (Fernet) in `user-config.json`. By default the key file sits in a `.m4b` folder in the install folder, apart from the config. `M4B_DATA_DIR` moves it elsewhere ([code][m4b-key], [paths][m4b-datadir]) | Encrypted (AES-256 with openssl). The key file sits beside the vault ([code][igm-key]) | Plain text in `properties.conf` ([file][ii-conf]) | Plain text, typed into `docker-compose.yml` ([file][em-creds]) |
| Passwords in Docker's container config (`docker inspect`) | Yes by default. With `CASHPILOT_EARNER_SECRETS=file`, most are kept out ([code][cp-secret-env]) | Yes, Honeygain's password is a command argument ([catalog][m4b-honeygain]) | Yes, as variables and as command flags ([compose][igm-password]) | Yes, as `docker run` arguments ([script][ii-password]) | Yes, as command arguments ([file][em-creds]) |
| App container limits | Every capability dropped except those the catalog grants, `no-new-privileges` and a process limit. Privileged mode refused ([code][cp-hardening]) | `no-new-privileges` on every non-privileged app ([code][m4b-nnp]). The proxy container is privileged ([template][m4b-tun]) | None on the apps. The proxy container gets `NET_ADMIN` with `no-new-privileges` and a process limit ([compose][igm-proxy]) | None. Ebesucher runs with `seccomp=unconfined` ([script][ii-seccomp]) | None |
| Who holds the Docker socket | Three holders. The worker goes through a filtering proxy with no network ([compose][cp-proxy]). The one-shot `cashpilot-migrate` holds the raw socket as root while it runs, at every `docker compose up` ([compose][cp-migrate]). The Unraid template and the TrueNAS app still give the worker the raw socket ([app stores](app-stores.md)) | Watchtower, with the raw socket ([template][m4b-watchtower]) | Watchtower, with the raw socket, in a read-only container ([compose][igm-watchtower]) | Four restart helpers ([script][ii-helper], [2][ii-helper2], [3][ii-helper3], [4][ii-helper4]) and Watchtower ([script][ii-watchtower]), each with the raw socket | Watchtower, with the raw socket ([file][em-watchtower]) |
| App image updates | Since v3.2.1, a daily check you set per fleet, box or app. It watches each new container for 2 minutes and starts the old one again if the new one fails ([code][cp-image-updates]) | Watchtower every 4 hours ([template][m4b-watchtower]), on by default ([template][m4b-wt-default]) | Watchtower every 4 hours ([compose][igm-watchtower]) | Watchtower `:nightly` once a day, off by default ([script][ii-watchtower], [config][ii-autoupdate]) | Watchtower every 60 seconds, meant for PacketStream only. It names `earning-machine_psclient_1`, but the container is called `psclient`, so it updates nothing ([file][em-watchtower]) |
| Image tags | Some earner images pinned by version or digest, and the rest follow a tag ([comparison](comparison.md#side-by-side)) | 14 of its 15 apps use `:latest`, and URnetwork uses `:g4-latest` ([example][m4b-honeygain], [URnetwork][m4b-urnetwork]) | Mostly no tag, so Docker uses `latest` ([compose][igm-hosting]). A few apps get a tag from `apps.json`, such as EarnApp's `:alpine` ([apps][igm-apps]) | Mostly `:latest` ([example][ii-seccomp]). Watchtower uses `:nightly` ([script][ii-watchtower]) | `:latest` or no tag, except EarnApp `:lite` ([file][em-images]) |
| LAN isolation | On by default for new installs: a firewall table drops your LAN, the host, your tailnet and cloud metadata ([code][cp-fence]) | Its own bridge subnet, which does not block the LAN ([config][m4b-subnet]) | None | None | None. Its bridge uses `172.106.0.0/16`, which is public address space, not a private range ([file][em-subnet]) |
| Dashboard exposure | Bound to `127.0.0.1` by default ([compose][cp-bind]). The first account needs a setup token from the logs ([code][cp-setup]) | Bound to `127.0.0.1` by default ([code][m4b-bind]) | Per its README, a web UI on port 4747 that the LAN can reach ([README][igm-webui]) | Browser apps published on every interface unless you set `CLOSE_ALL_PORTS` ([script][ii-port]), with the default password `internetincome` ([config][ii-browser-pw]) | No dashboard |
| Private vulnerability reporting | On, with a [SECURITY.md](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md) | Off. A [SECURITY.md][m4b-security] asks you to contact the developers | Off, no SECURITY.md | Off, no SECURITY.md | Off, no SECURITY.md |

"Private vulnerability reporting" is the answer of GitHub's API (`GET /repos/<owner>/<repo>/private-vulnerability-reporting`) on 2026-11-29.

Every project here passes app logins to the containers, so the logins of the apps on a host are readable by anyone with root on that host. CashPilot cannot change that. It can keep the logins out of Docker's container config and off your other machines ([threat model](threat-model.md#limits)).

[sec-never]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/SECURITY.md#what-cashpilot-will-never-do
[cp-update-check]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/update_check.py#L137-L138
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/worker_api.py#L2149-L2150
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/orchestrator.py#L1713-L1730
[cp-policy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L322-L344
[cp-proxy]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L139-L179
[cp-migrate]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/docker-compose.yml#L97-L128
[cp-wallet]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/services/mining/unmineable.yml#L59-L64
[cp-devfee]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/catalog.py#L241-L253
[cp-ratings]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/ratings.py#L10-L36
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/database.py#L52-L109
[cp-secret-env]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/secret_env.py#L1-L25
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/lan_fence.py#L106-L116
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
[igm-license]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/LICENSE#L77-L79
[igm-key]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/scripts/encryptor.sh#L15-L22
[igm-password]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/compose/compose.hosting.yml#L195
[igm-proxy]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/compose/compose.proxy.yml#L1-L20
[igm-watchtower]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/compose/compose.yml#L1-L23
[igm-hosting]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/compose/compose.hosting.yml
[igm-apps]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/apps.json#L12-L16
[igm-webui]: https://github.com/XternA/income-generator/blob/65e900dcd4342ba011b7093e9800d300804c2f2e/README.md?plain=1#L79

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
