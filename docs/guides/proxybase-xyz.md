# ProxyBase Markets

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [ProxyBase Markets](https://proxybase.xyz/console?ref=cashpilot)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

ProxyBase Markets is a SOCKS5 proxy marketplace built for AI agents. Sellers run a lightweight Rust CLI daemon that connects via WebSocket to relay buyer traffic through their internet connection, earning USDC on Tempo Chain per GB sold. Supports both **direct mode** (sell your own bandwidth) and **upstream mode** (resell external SOCKS5 proxies alongside your own connection). The official multi-arch Docker image (amd64/arm64) handles wallet creation, authentication, and seller startup automatically.

## Referral link

The link above opens the ProxyBase console with referral code `cashpilot`. It is for **buyers** of proxy sessions, not for sellers: running the seller container needs no account and no code.

- A buyer who opens the link and then connects a wallet in the console is linked to the code. Each wallet keeps the first code it uses.
- The buyer gets 10% extra on their first deposit.
- The referrer gets 15% of every deposit that buyer makes, as credit to spend on their own proxy sessions.

Source: [ProxyBase's referral program rules](https://proxybase.xyz/referrals).

## Earning Estimates

| Metric | Value |
|--------|-------|
| Minimum payout | $1 |
| Payout frequency | On request |
| Payment methods | Crypto (USDC on Tempo Chain) |

> Earnings are based on GB sold at market rates. VPS/datacenter IPs typically earn less than residential. Multi-upstream mode can combine your own bandwidth with external proxies for additional throughput.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | No (datacenter/VPS is fine) |
| VPS/Datacenter IP | Yes |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker (amd64/arm64), Linux, macOS, Windows, Android (direct APK) |

## Setup Instructions

### 1. Deploy with CashPilotClub

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **ProxyBase Markets** row, or click **+ Add service** in the top bar and pick it there. Then click **Deploy ProxyBase Markets**. No account signup or credentials are needed: the container auto-generates a secp256k1 wallet (BIP-39), authenticates via ECDSA challenge-response against the ProxyBase backend, creates a default seller config for direct-only mode, and starts relaying traffic.

### 2. Check the wallet address

On first start, check the container logs for your wallet address:

```text
==> No wallet found — creating one...
Wallet created successfully!
Address: 0xb956cb455901fba57a330221bb1caa00c3ec7acb
```

This address receives your seller payouts. Save the mnemonic shown in the logs if you want to back up the wallet.

### 3. (Optional) Add upstream proxies

To resell external SOCKS5 proxies alongside your own bandwidth, run the container with the `--upstream` flag:

```bash
docker run --rm -v proxybase-data:/home/proxybase/.proxybase \
  ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268 \
  proxybase-cli seller start --foreground \
  --upstream proxy-host:1080 --upstream-user user --upstream-pass pass
```

This saves the upstream config to the volume. Subsequent starts without `--upstream` will reuse the saved config.

## Android app

The ProxyBase Markets Android app (direct APK from GitHub Releases) opens on the buyer market after you create a wallet and sign in, with selling turned off. Installing it and signing in shares nothing until you start the seller:

1. Open the **Seller** tab and tap **Start Seller**.
2. Keep **Include direct (sell own bandwidth)** on and **Volunteer Mode** off (**Volunteer Mode** donates bandwidth without earnings).

Starting the seller routes other people's traffic through your connection. Use Wi-Fi unless you want to spend mobile data.

## Docker Configuration

- **Image:** `ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268` (digest-pinned; the catalog entry is authoritative if they ever differ)
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `PROXYBASE_BACKEND` | Backend API URL | No | No | Override the backend API URL (default: `https://api.proxybase.xyz`) |

### Volumes

| Mount | Purpose |
|-------|---------|
| `proxybase-data:/home/proxybase/.proxybase` | Persists wallet keyfile, session token, and seller config across restarts |

> The wallet, session token, and seller config are all stored in this volume. The volume holds the only copy of the wallet key: there is no server-side copy, so deleting it destroys the funds in that wallet. A new, empty wallet is generated on the next start.

## Payouts

Payouts are managed via the CLI:

```bash
# Check your seller credit balance
docker run --rm -v proxybase-data:/home/proxybase/.proxybase \
  ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268 proxybase-cli seller status

# Lock earnings for payout (amount in microcredits, tempo_address = your Tempo wallet)
docker run --rm -v proxybase-data:/home/proxybase/.proxybase \
  ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268 proxybase-cli seller payout create --amount 1000000 --tempo-address <your-tempo-address>

# List payout history
docker run --rm -v proxybase-data:/home/proxybase/.proxybase \
  ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268 proxybase-cli seller payout list
```

Payments settle in USDC on Tempo via the Machine Payments Protocol (MPP). Minimum payout is $1. Tempo is an EVM chain, so any EVM address whose key you hold, such as a MetaMask one, receives the USDC with nothing to sign. Add the Tempo network to the wallet to see it.

## Troubleshooting

### Container exits with "No saved seller config"

The entrypoint creates a default `seller_config.json` on first run. If you see this error, the config file may have been deleted from the volume. Run:

```bash
docker run --rm -v proxybase-data:/home/proxybase/.proxybase \
  --entrypoint /bin/bash ghcr.io/proxybasehq/proxybase-cli:proxybase-cli-v0.1.60@sha256:007e2be8087e6926230ac69de9b23b4b9d7d195f63e0d87fd8626916c91cc268 \
  -c 'echo "{\"upstream_proxies\":[],\"no_direct\":false}" > /home/proxybase/.proxybase/seller_config.json && chown proxybase:proxybase /home/proxybase/.proxybase/seller_config.json'
```

### WebSocket keeps reconnecting

The seller auto-reconnects with exponential backoff (1s → 60s max). If it cycles indefinitely, check that:

1. Your server can reach `api.proxybase.xyz` on port 443 (outbound WebSocket).
2. The session token hasn't expired. The entrypoint re-authenticates on container restart if the token is missing, but long-running containers may hit token expiry. Restart the container to refresh.

### How do I back up my wallet?

The wallet keyfile is stored at `/home/proxybase/.proxybase/wallet/keyfile.enc` inside the volume. For a full backup, save the **mnemonic phrase** printed in the container logs on first start, or back up the entire `proxybase-data` volume.
