<p align="center">
  <img src="https://raw.githubusercontent.com/GeiserX/CashPilot/main/docs/images/banner.svg" alt="CashPilot Club" width="100%">
</p>

<p align="center">
  <a href="https://github.com/GeiserX/CashPilot/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/GeiserX/CashPilot?style=flat-square"></a>
  <a href="https://github.com/GeiserX/CashPilot/actions/workflows/test.yml"><img alt="Tests" src="https://img.shields.io/github/actions/workflow/status/GeiserX/CashPilot/test.yml?style=flat-square&label=tests"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/GeiserX/CashPilot"><img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/GeiserX/CashPilot/badge"></a>
  <a href="https://github.com/GeiserX/CashPilot/blob/main/LICENSE"><img alt="License" src="https://img.shields.io/github/license/GeiserX/CashPilot?style=flat-square"></a>
  <a href="https://hub.docker.com/r/drumsergio/cashpilot"><img alt="Docker Pulls" src="https://img.shields.io/docker/pulls/drumsergio/cashpilot?style=flat-square&logo=docker"></a>
  <a href="https://github.com/GeiserX/CashPilot/stargazers"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/GeiserX/CashPilot?style=flat-square&logo=github"></a>
<!-- BEGIN GENERATED: earners-badge -->
<a href="#supported-services"><img alt="66 earners" src="https://img.shields.io/badge/earners-66-2ea44f?style=flat-square"></a>
<!-- END GENERATED: earners-badge -->
  <a href="https://owndata.club/projects/cashpilot/"><img alt="Member of OwnDataClub" src="https://owndata.club/assets/badge/member.svg"></a>
</p>

<p align="center"><strong>Every earner, every box, one view.</strong><br><a href="https://cashpilot.club">cashpilot.club</a> · <a href="https://www.youtube.com/@CashPilotClub">YouTube</a> · <a href="https://www.instagram.com/cashpilot.club/">Instagram</a> · <a href="https://www.tiktok.com/@cashpilot.club">TikTok</a> · <a href="https://x.com/CashPilotClub">X</a> · <a href="https://discord.gg/UzsZYAh2yk">Discord</a> · <a href="https://www.reddit.com/r/CashPilotClub/">Reddit</a></p>

<p align="center"><em>CashPilot is now CashPilot Club. Same project, same images and settings, new name.</em></p><!-- rename-notice -->

https://github.com/user-attachments/assets/cc89cce8-1194-4308-846e-62361fb6541b

**Run passive-income apps on your own hardware without opening your home network.** CashPilot Club tracks <!-- n:live -->66<!-- /n --> bandwidth-sharing, DePIN, GPU, mining, storage and sensor earners, and starts <!-- n:docker -->31<!-- /n --> of them in Docker on your servers, NAS and desktops. New Docker installs fence every earner CashPilot Club starts off your LAN. CashPilot Club reads your balances from <!-- n:collectors_live -->21<!-- /n --> providers, and the Android companion watches the earning apps on your phone, so one dashboard shows what each box really earns.

<p align="center">
  <a href="https://cashpilot.club/download/"><b>Desktop app</b></a> (Windows, macOS, Linux) ·
  <a href="#quick-start"><b>Server with Docker</b></a> ·
  <a href="https://geiserx.github.io/CashPilot/app-stores/">Unraid · TrueNAS · Umbrel</a> ·
  <a href="https://github.com/GeiserX/CashPilot-android/releases/latest">Android</a>
</p>

| <!-- n:live -->66<!-- /n --> earners in <!-- n:groups -->6<!-- /n --> groups | <!-- n:docker -->31<!-- /n --> start with one click | <!-- n:collectors_live -->21<!-- /n --> balances read for you | 0 telemetry, 0 fees |
|---|---|---|---|

![The CashPilot Club dashboard with sample data: the balance first, money waiting to be claimed or cashed out, what needs attention (an outdated app image, a payout to confirm), which earner runs on which of three fenced boxes across bandwidth, storage, mining, sensor and compute apps, earnings per day, resource use, and the services table](https://raw.githubusercontent.com/GeiserX/CashPilot/main/docs/images/screenshots/dashboard.png)

## Android testers wanted

**We need your help.** If you find CashPilot Club useful, please join the Google Play test of [its Android app](https://github.com/GeiserX/CashPilot-android). Google only lets us publish it after 12 people have been in the test for 14 days in a row.

1. Join the [testers group](https://groups.google.com/g/geiserx-android-testers) with the Google account you use in the Play Store.
2. Open the [test page](https://play.google.com/apps/testing/club.cashpilot.android) with the same account and tap **Become a tester**.
3. Tap **download it on Google Play**, install the app, and keep it installed until the test ends.

More details and help: [issue #1550](https://github.com/GeiserX/CashPilot/issues/1550).

## Security

Earners are closed-source apps from third parties, so CashPilot Club treats each one as hostile:

- **Your Docker host stays yours.** In the shipped compose files a socket proxy holds the Docker socket and filters every call: it refuses privileged containers, host folders you did not list and every call the worker does not need ([details](https://geiserx.github.io/CashPilot/security-defaults/#docker-socket-proxy)). The TrueNAS app and the Cosmos listing do not ship the proxy yet, and an Unraid worker installed before the proxy template still holds the raw socket until you [move it behind the proxy](https://geiserx.github.io/CashPilot/app-stores/#unraid-community-applications).
- **Every earner gets the minimum.** No Linux capabilities except the ones its catalog entry declares, `no-new-privileges` and a process limit. Every deployable catalog earner image (<!-- n:digest_pinned -->31<!-- /n --> of <!-- n:docker -->31<!-- /n -->) is pinned by digest.
- **Your LAN stays private.** New Docker installs fence earners off your LAN, the host, your tailnet and cloud metadata with a dedicated nftables table ([network isolation](https://geiserx.github.io/CashPilot/isolation/)). An upgraded install turns the fence on from the Fleet page. You can [test the fence](https://geiserx.github.io/CashPilot/isolation-check/) from the dashboard.
- **Your logins stay on your disk**, encrypted. In Docker Compose the dashboard listens on `127.0.0.1` by default, and the first account needs a one-time token from the logs. No telemetry, no fee, no key server and no key recovery.
- **Want more?** Add gVisor, or on an x86_64 Linux host with KVM a Secure VM. Each is off until you run its `sudo` command on the host ([security layers](https://geiserx.github.io/CashPilot/security-layers/)).

[Security](https://geiserx.github.io/CashPilot/security/) lists what CashPilot Club never does and compares it with other projects. The [threat model](https://geiserx.github.io/CashPilot/threat-model/) links each control to the code that enforces it. Our images are signed, and [SECURITY.md](SECURITY.md#verify-an-image) gives the commands that check one before you run it. Report a vulnerability through a [private advisory](https://github.com/GeiserX/CashPilot/security/advisories/new).

## Features

- Starts an earner with one click from the catalog, on x86-64 or ARM: bandwidth sharing, DePIN and storage nodes, and CPU and GPU miners.
- Shows every box in one fleet view (Docker workers, CashPilot Club Desktop, Android phones), with every figure per box and per service ([fleet](https://geiserx.github.io/CashPilot/fleet/)).
- Keeps every balance as history in the currency you pick, and counts a balance drop as a payout only after you confirm it.
- Reminds you before money waiting at a provider expires or a claim window closes, with a push before each deadline ([reminders](https://geiserx.github.io/CashPilot/reminders/)).
- Exports your income for taxes as a CSV, on a cash or an accrual basis ([income export](https://geiserx.github.io/CashPilot/income-export/)).
- Runs extra copies of an earner through a SOCKS5, HTTP CONNECT or Tailscale exit-node proxy, so one box earns on several IPs ([proxied copies](https://geiserx.github.io/CashPilot/proxies/)).
- Grades every provider from A to F on the same ten questions, each answer backed by a source ([provider ratings](https://geiserx.github.io/CashPilot/ratings/)).
- Talks to your AI agent through the [MCP server](https://github.com/GeiserX/cashpilot-mcp), and exports Prometheus metrics ([metrics](https://geiserx.github.io/CashPilot/guides/prometheus-metrics/)).

## Quick Start

- **Desktop:** download CashPilot Club Desktop for Windows, macOS or Linux from [cashpilot.club/download](https://cashpilot.club/download/). It runs the earners on that computer. [How to remove it](https://geiserx.github.io/CashPilot/uninstall/#remove-cashpilotclub-desktop).
- **Unraid, TrueNAS SCALE and Umbrel:** install from each one's app store, as [App stores](https://geiserx.github.io/CashPilot/app-stores/) shows. In Unraid Apps, search for CashPilot and install it with the socket proxy and worker. TrueNAS has no socket proxy yet. On Umbrel, add the [community app store](https://github.com/GeiserX/umbrel-app-store). It installs the dashboard, a socket proxy and a worker, so the earners can run on the Umbrel itself.
- **No Unraid licence yet?** Buy one through our [referral link](https://unraid.net/pricing?via=b4de8c). Referral link: CashPilot Club may earn a commission, at no extra cost to you.
- **Android:** install the [APK](https://github.com/GeiserX/CashPilot-android/releases/latest) to watch the earning apps on your phone. The phone does not run earners.

**Docker on any Linux, macOS or Windows host (amd64 or arm64).** One Bash command downloads the release's Compose file, checks its published SHA-256 before Docker reads it, and starts CashPilot Club in a `cashpilot` folder. You need Docker with the Compose v2 plugin, version 2.24.0 or newer, and a folder that supports hard links, such as your home folder (on Windows, your WSL home folder). Run one CashPilot Club per Docker host.

<details>
<summary>Show the install command</summary>

```bash
bash <<'CASHPILOT_INSTALL'
set -eu
release=v4.0.7
checksum=89c1937394c27b8272aff16e31b95c379657013025b10aeb84081a5f3a9a35cd
url="https://github.com/GeiserX/CashPilot/releases/download/$release/docker-compose.yml"

check_compose() {
    if command -v sha256sum >/dev/null 2>&1; then
        printf '%s  %s\n' "$checksum" "$1" | sha256sum -c -
    else
        printf '%s  %s\n' "$checksum" "$1" | shasum -a 256 -c -
    fi
}

# Require Docker Compose v2.24.0 or newer (for env_file required: false).
dc_ver=$(docker compose version --short 2>/dev/null | sed 's/^v//')
dc_min=$(printf '%s\n%s\n' "2.24.0" "${dc_ver:-0.0.0}" | sort -V | head -n1)
if [[ "$dc_min" != "2.24.0" ]]; then
    echo "Docker Compose 2.24.0 or newer is required (found ${dc_ver:-none})." >&2
    exit 1
fi

mkdir -p cashpilot
cd cashpilot
fresh=0
if [[ ! -e docker-compose.yml && ! -L docker-compose.yml && ! -e .env && ! -L .env ]]; then
    if existing_vols=$(docker volume ls -q --filter label=com.docker.compose.project=cashpilot 2>/dev/null) && [[ -z "$existing_vols" ]]; then
        fresh=1
    fi
fi
if [[ ! -e docker-compose.yml && ! -L docker-compose.yml ]]; then
    tmp=$(mktemp -d .install.XXXXXX)
    trap 'rm -rf "$tmp"' EXIT
    curl --proto '=https' --proto-redir '=https' --fail --silent --show-error \
        --location --retry 3 "$url" --output "$tmp/docker-compose.yml"
    check_compose "$tmp/docker-compose.yml"
    ln "$tmp/docker-compose.yml" . || [[ -e docker-compose.yml || -L docker-compose.yml ]] || mv -n "$tmp/docker-compose.yml" docker-compose.yml
fi
if [[ ! -f docker-compose.yml || -L docker-compose.yml ]] || ! check_compose docker-compose.yml >/dev/null 2>&1; then
    backup_dir="backups/pre-4.0.0-$(date -u +%Y%m%dT%H%M%SZ)"
    echo "Existing docker-compose.yml differs from the release asset." >&2
    echo "Back it up to a new folder (e.g. $backup_dir) and upgrade manually per UPGRADING.md." >&2
    exit 1
fi

if [[ "$fresh" -eq 1 ]]; then
    touch .env
    if ! grep -q '^CASHPILOT_EARNER_SECRETS=' .env; then
        [[ ! -s .env ]] || [[ -z "$(tail -c 1 .env)" ]] || printf '\n' >> .env
        printf 'CASHPILOT_EARNER_SECRETS=file\n' >> .env
    fi
fi

docker compose -f docker-compose.yml pull --quiet
docker compose -f docker-compose.yml up -d --pull missing

address=$(docker compose -f docker-compose.yml port cashpilot-ui 8080 2>/dev/null | head -n 1) || address=
address=${address:-localhost:8080}
address=${address/#0.0.0.0:/localhost:}
printf '\nDashboard: http://%s\n' "${address/#\[::\]:/localhost:}"
echo "On a first install, the setup token is in the server's log. Read it with:"
echo "  docker logs cashpilot-ui 2>&1 | grep 'Setup token'"
CASHPILOT_INSTALL
```

The Compose file follows the release’s major and minor image series. To review the configuration first, open the version shown in the command on the [releases page](https://github.com/GeiserX/CashPilot/releases) and download its Compose asset. Inspect it with `docker compose config` and verify its provenance with `gh attestation verify docker-compose.yml -R GeiserX/CashPilot`.

</details>

Open [http://localhost:8080](http://localhost:8080). Get the one-time token from `cd cashpilot && docker compose logs cashpilot-ui` and enter it on the welcome page to create your owner account. If port 8080 is taken, add `CASHPILOT_UI_PORT=8088` to `cashpilot/.env` and rerun the command. The dashboard listens on loopback and the worker port is private. [Getting started](https://geiserx.github.io/CashPilot/getting-started/) covers remote access and updates.

After creating your owner account, open `/import` on your local CashPilot Club dashboard to import settings from money4band, CashFactory or InternetIncome.

## Supported Services

CashPilot Club supports <!-- n:active -->57<!-- /n --> active services and <!-- n:beta -->9<!-- /n --> in beta, <!-- n:catalogued -->81<!-- /n --> catalogued. Each has a [guide](https://geiserx.github.io/CashPilot/guides/) with what it needs, whether it runs in Docker, the payout method and the minimum payout. Each guide also says whether the service needs a residential IP, runs on a VPS or needs your own hardware, such as onocoy's GNSS receiver. Where the provider documents neither, the guide says so.

<sub>Most signup links below, and the Sign Up buttons in CashPilot Club, are referral links: the maintainer may earn a commission, at no extra cost to you.</sub>

<!-- BEGIN GENERATED: docker-services -->
**Bandwidth, DePIN, storage and sensor earners in Docker (19):** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ), [Earn.fm](https://earn.fm/ref/GEISYB91), [Traffmonetizer](https://traffmonetizer.io/?aff=2111758), [EarnApp](https://earnapp.com/i/TSMD9wSm) \*, [PacketStream](https://packetstream.io/?psr=7xgZ), [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE), [ProxyBase](https://peer.proxybase.org/dashboard/signup?referral=nXzS3c6iTO) †, [ProxyRack](https://peer.proxyrack.com/ref/mpwiok3xlaxeycnn5znqlg7ipjeutxyxr6xl7vmn), [URnetwork](https://ur.io/c?bonus=1Q3G19), [AntGain](https://link.antgain.app/L3R06636) †, [Anyone Protocol](https://anyone.io), [Bitping](https://app.bitping.com), [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014), [IdlePay](https://idlepay.io/?ref=5896D60E) †, [onocoy](https://console.onocoy.com), [ProxyBase Markets](https://proxybase.xyz/console?ref=cashpilot), [Sia (hostd)](https://docs.sia.tech/provide-storage/setting-up-hostd/docker), [Storj](https://storj.dev/node/get-started/setup), [Swarm (Bee)](https://docs.ethswarm.org/docs/bee/installation/docker)
<!-- END GENERATED: docker-services -->

<!-- BEGIN GENERATED: extension-services -->
**Browser extensions, apps, and self-managed nodes, tracked (18):** [Bytelixir](https://bytelixir.com/r/OYEIRE0VSZBZ), [Bytebenefit](https://bytebenefit.io/invited?ref=Brl4z3), [Blockcast (BEACON)](https://app.blockcast.network/?referral-code=GQ5pYd), [Dawn Internet](https://infrastructure.finance/validator-extension?code=2QLQV97F), [Deeper Network](https://shop.deeper.network?sca_ref=12020100.q8Vxm3SliA), [Ebesucher](https://www.ebesucher.com/?ref=geiserx), [Grass](https://app.grass.io/register?referralCode=kn8FNEPnUr2tMqE), [Helium](https://helium.com), [Nodle](https://join.nodle.com/p/YDFoLA4iO08LI7igSskPjw), [PassiveApp](https://passiveapp.com/i/bqpC4M), [Sentinel dVPN](https://sentinel.co), [Spide](https://spide.network/register.html?f3bc51), [Teneo Protocol](https://hub.teneo.pro/signup?ref=PSA3BHPJ), [Theta Edge Node](https://thetatoken.org), [Titan Network](https://edge.titannet.info/signup?inviteCode=2GKKJ495), [Trees App](https://api.trees.app/invite/?invite_code=Q73XKFB3), [Uprock](https://link.uprock.com/i/33e8492e), [Wipter](https://wipter.com/register?via=FB1373FBDA)
<!-- END GENERATED: extension-services -->

<!-- BEGIN GENERATED: gpu-services -->
**GPU compute, tracked (8):** [CapaCloud](https://www.capa.cloud/join?code=GPU-CTMYWQC) †, [Clore.ai](https://clore.ai/register?ref_id=hq5z8kvc), [Flux](https://runonflux.io), [Golem Network](https://golem.network), [io.net](https://io.net), [Nosana](https://nosana.com), [Salad](https://salad.io), [Vast.ai](https://cloud.vast.ai/?ref_id=452772)
<!-- END GENERATED: gpu-services -->

<!-- BEGIN GENERATED: mining-services -->
**Crypto mining (21):** [2Miners ETC](https://etc.2miners.com/help), [HeroMiners Kaspa](https://kaspa.herominers.com/?lang=en), [HeroMiners Pearl](https://pearl.herominers.com/), [HeroMiners Quantus](https://quantus.herominers.com/), [Kryptex Pool (Conflux)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Ergo)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Ethereum Classic)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Monero)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Nexa)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Pearl)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Quai)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Quantus)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Ravencoin)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Tari Cuckaroo29)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Tari RandomX)](https://pool.kryptex.com/?ref=2444cca8), [Kryptex Pool (Xelis)](https://pool.kryptex.com/?ref=2444cca8), [OCEAN](https://ocean.xyz/getstarted), [SRBMiner-Multi (GPU mining)](https://github.com/doktor83/SRBMiner-Multi/releases), [SupportXMR](https://supportxmr.com), [unMineable (CPU mining, paid in your coin)](https://unmineable.com/?ref=cashpilot-club), [XMRig (Monero CPU mining)](https://xmrig.com)
<!-- END GENERATED: mining-services -->

> Dawn Internet's link does not pass the code on. Create the account in the DAWN Validator extension and enter referral code `2QLQV97F` when it asks.
>
> CapaCloud's link opens a page with our promo code. After you press **Use this code and continue**, that browser remembers the code for 30 days. On another browser or device, open the link again, or enter `GPU-CTMYWQC` in **Promo code (optional)** when you add the GPU. The code works only for a GPU that is new to CapaCloud.
>
> \* EarnApp's help centre **prohibits** Docker containers, VMs, hosting services and home servers, with account termination and cancellation of pending payments as the stated penalty, which is exactly how CashPilot Club deploys it. Read the [guide](https://geiserx.github.io/CashPilot/guides/earnapp/) before deploying.
>
> † Not verified yet: we found no independent proof that this service pays out — no payout of our own and no independent report of one. The service's guide says what was checked.
>
> These lists are **generated from the service YAML** by `cashpilot-tools-catalog generate-readme-tables` and checked in CI, so they cannot drift from the catalog. Edit the YAML, not the list.

## FAQ

**How much can I earn?** Nobody can promise a figure. It depends on your country, your ISP, your hardware and how many devices and services you run, and some setups earn very little. The dashboard shows what you really made, so you can drop what does not pay.

**Is bandwidth sharing safe?** These services route other people's traffic (market research, ad verification, price checks) through your connection, so strangers use your IP. Read each provider's terms, and read [Protecting your home network](https://geiserx.github.io/CashPilot/home-network-security/) before running them on a LAN you care about. This is not legal advice.

**Can I run it on a VPS?** CashPilot Club itself runs anywhere. The services marked residential-only will not pay, or will ban, a datacenter IP. The ones whose guide says they run on a VPS are the way to add machines without more home hardware; for the rest the provider does not say.

**Where are my credentials?** Encrypted at rest in SQLite with a key at `/data/.fernet_key`. Back that file up: without it nothing can be decrypted. More in the [FAQ](https://geiserx.github.io/CashPilot/faq/).

## Documentation

Full documentation: [geiserx.github.io/CashPilot](https://geiserx.github.io/CashPilot/).

- [Getting started](https://geiserx.github.io/CashPilot/getting-started/): install, first run, updating, pinning a version
- [Configuration](https://geiserx.github.io/CashPilot/configuration/): every setting and which source wins; [fleet management](https://geiserx.github.io/CashPilot/fleet/) and [running on ARM](https://geiserx.github.io/CashPilot/arm/)
- Security: [security defaults](https://geiserx.github.io/CashPilot/security-defaults/), [protecting your home network](https://geiserx.github.io/CashPilot/home-network-security/), [network isolation](https://geiserx.github.io/CashPilot/isolation/), [testing your isolation](https://geiserx.github.io/CashPilot/isolation-check/), [Activity per container](https://geiserx.github.io/CashPilot/activity/)
- [Service guides](https://geiserx.github.io/CashPilot/guides/): one page per service, plus [discontinued services](https://geiserx.github.io/CashPilot/discontinued-services/)
- Operations: [backup and restore](https://geiserx.github.io/CashPilot/backup-restore/), [backing up node identities](https://geiserx.github.io/CashPilot/backup/), [Prometheus metrics](https://geiserx.github.io/CashPilot/guides/prometheus-metrics/), [removing CashPilot Club completely](https://geiserx.github.io/CashPilot/uninstall/)
- [How it works](https://geiserx.github.io/CashPilot/how-it-works/): the UI and worker split
- [FAQ](https://geiserx.github.io/CashPilot/faq/), [how CashPilot Club compares](https://geiserx.github.io/CashPilot/comparison/) and [moving from money4band](https://geiserx.github.io/CashPilot/migrate/money4band/)
- [Development](https://geiserx.github.io/CashPilot/development/): adding a service, running the tests; [related projects](https://geiserx.github.io/CashPilot/related/)
- [For AI agents](https://geiserx.github.io/CashPilot/for-ai-agents/): read it first if you help someone set up CashPilot Club; it says to ask the person before you use a referral link

Upgrading an existing install? Read [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) first; it lists only the releases that need you to do something. Release notes are on [GitHub Releases](https://github.com/GeiserX/CashPilot/releases).

## Useful tools & discounts

If you run CashPilot Club on home hardware and keep what it pays, these tools and discounts pair well with it:

- **[Seeed Studio](https://www.seeedstudio.com/?ref=z9chjIn)** — single-board computers, mini PCs and small low-power boxes that run CashPilot Club and its earners around the clock.
- **[FreshMiners](https://freshminers.com/?ref=35)** — DePIN hardware such as GEODNET GNSS receivers and YOM nodes, shipped from the Netherlands, for the DePIN services CashPilot Club tracks.
- **[Unraid](https://unraid.net/pricing?via=b4de8c)** — NAS and Docker/VM OS for the home server that runs CashPilot Club and its earners; CashPilot Club, its worker and its socket proxy install from the Community Applications tab via `GeiserX/docker-templates`.
- **[CoinTracking](https://cointracking.info?ref=G962413)** — crypto tax reports and portfolio tracking for the coins your services pay out; **10% off** with code `G962413`.
- **[CoinLedger](https://coinledger.io?fpr=yzipn7)** — crypto tax reports from your wallets and exchanges; **10% off** with code `CRYPTOTAX10`.
- **[Koinly](https://koinly.io/?via=FFF185D5)** — crypto tax reports; CashPilot Club's [income export](https://geiserx.github.io/CashPilot/income-export/) writes a file that Koinly imports as it is.
- **[BitBox](https://bitbox.swiss/?ref=zqjjajhn)** — an open-source hardware wallet made in Switzerland, to keep your payouts off an online computer.
- **[Ledger](https://shop.ledger.com/?r=338845272f7e)** — a hardware wallet that keeps the keys to your payouts offline.
- **[Better Stack](https://betterstack.com/?ref=b-kcns)** — uptime monitoring and alerts, so you hear when a box or the dashboard stops answering.
- More tools and discounts across GeiserX projects: **[geiserx.github.io/referrals](https://geiserx.github.io/referrals/)**.

<sub>Some links above are affiliate links: if you use them, the author may earn a small commission at no extra cost to you, which helps keep CashPilot Club maintained. The full list is on the [Tools & Discounts](https://geiserx.github.io/CashPilot/tools/) page.</sub>

## Support

If CashPilot Club is useful to you, a [star on GitHub](https://github.com/GeiserX/CashPilot/stargazers) helps other people find it. You can also back the work directly on [GitHub Sponsors](https://github.com/sponsors/geiserx) or [Buy Me a Coffee](https://www.buymeacoffee.com/geiser).

## License

[GPL-3.0-or-later](https://github.com/GeiserX/CashPilot/blob/main/LICENSE). Sergio Fernandez, 2026.

The CashPilot Club name and logo are covered by the [Trademark Policy](https://github.com/GeiserX/CashPilot/blob/main/TRADEMARK.md).
