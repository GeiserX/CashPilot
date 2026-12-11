# Traffmonetizer

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [Traffmonetizer](https://traffmonetizer.io/?aff=2111758)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

Traffmonetizer lets you monetize your internet traffic by sharing bandwidth with verified businesses. Its [terms](https://traffmonetizer.io/terms-of-service) allow only a residential IP and forbid servers, VPNs and proxies, so it does not belong on a VPS. Uses a simple token-based authentication passed via command-line arguments. Supports ARM architectures for Raspberry Pi and similar devices.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $4 (estimate) |
| Per | device |
| Minimum payout | $10 |
| Payout frequency | On request |
| Payment methods | Crypto, Bank |

> US/EU locations earn more. Each home connection you run it on adds its own residential IP. The terms forbid VPNs and proxies, so a proxy is not a way to add IPs.

> **One public IP shares the traffic.** When multiple devices use the same residential IP, Traffmonetizer splits traffic between them. Adding devices on that connection does not increase total earnings.

## Cashing out

Minimum $10. PayPal is no longer offered. Save one payout method in the profile first: USDT on Solana or TON (lowest fees), Arbitrum (low fees) or Tron TRC20 (high network fees), or a bank transfer from $1,000. The first address you save applies at once; changing it later needs an email confirmation. The dashboard may ask for a messenger contact (WhatsApp, Telegram or Skype) before the first withdrawal. A request pays whole dollars and the cents stay in the balance.

## Traffmonetizer domain move (November 2026) { #domain-move-to-traffmonetizerio-november-2026 }

On 2 November 2026 the old domain stopped resolving: the registrar put the domain on hold. Traffmonetizer moved the website, the dashboard and the API to a new domain, announced it by email on 3 November, and published a new `traffmonetizer/cli_v2` image the same day. Containers on the older image keep logging `Status: [any ip] - disconnected` and earn nothing.

If you ran Traffmonetizer before the move:

1. **Remove the container from VPSs and servers.** Do not run Traffmonetizer on a VPS or a server. If it already runs there, remove the container in CashPilot.
2. **Redeploy only on residential workers.** On each worker with a residential IP, open the Traffmonetizer row in CashPilot and deploy again without changing anything. The deploy pulls the new image and keeps your token and device name. `docker logs cashpilot-traffmonetizer` should then show `connected`. Your current token keeps working for the container.
3. **Replace the earnings-collector token if it is rejected.** The token we had copied from the old dashboard got `401 Unauthorized` from the new API, and a fresh one from the new dashboard worked at once. If CashPilot reports your Traffmonetizer token as rejected, sign in to your Traffmonetizer dashboard, copy `authToken` as in step 2 of the setup, and paste it under **Settings → Earnings collection**.

The account, balance and devices carried over unchanged. Referral links on the old domain stopped working. If you share your own Traffmonetizer referral link, keep your `?aff=<your code>` part and change only the domain to the current one, the same domain as the sign-up link below.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes (the terms forbid servers, VPNs and proxies) |
| Devices per IP | Unlimited |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Android |

## Setup Instructions

### 1. Create an account

Sign up at [Traffmonetizer](https://traffmonetizer.io/?aff=2111758).

<small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

### 2. Get your credentials

Sign in to your Traffmonetizer dashboard, press F12, open **Application → Local Storage → the Traffmonetizer dashboard entry** and copy the `authToken` value. CashPilot's earnings collector uses the same token, under **Settings → Earnings collection**.

### 3. Deploy with CashPilot

Choose a worker with a residential IP. In the CashPilot web UI, open **Catalog** and click **Add** on the **Traffmonetizer** row, or click **+ Add service** in the top bar and pick it there. Paste your token, then click **Deploy Traffmonetizer**.

## Docker Configuration

- **Image:** `traffmonetizer/cli_v2`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7. Docker Hub labels every tag of this image `linux/amd64`, including the real ARM builds, so Docker cannot pick them itself. CashPilot deploys `arm64v8` on a 64-bit ARM worker and `arm32v7` on a 32-bit one, going by the architecture the worker reports. Running it by hand on a Raspberry Pi, use the `arm64v8` (or `arm32v7`) tag explicitly.

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `TRAFFMONETIZER_TOKEN` | Token | Yes | Yes | The `authToken` value in your browser's Local Storage at the current dashboard |
| `TRAFFMONETIZER_DEVICE_NAME` | Device name | No | No | Name displayed in dashboard for device management (default: `cashpilot-{hostname}`) |
| `HOME` | Data folder | No | No | Where the agent keeps its device id, inside the data volume. Leave it as it is (default: `/var/lib/tm`) |

### Device id

The agent keeps its device id in `$HOME/.config/traffmonetizer/cli_device_ids.json`. CashPilot sets `HOME=/var/lib/tm` and mounts the `traffmonetizer-data` volume there, as Traffmonetizer's own [Docker Hub page](https://hub.docker.com/r/traffmonetizer/cli_v2) does, so the device keeps its id across image updates and redeploys. Each extra copy on a worker gets its own volume (`traffmonetizer-data-2`, `-3`, ...) and its own device id. Removing a copy removes its volume.

Copies deployed before the volume existed kept the id in the container itself, so every update registered a new device. The first redeploy after the upgrade creates the volumes, and each copy registers as a new device once. After that it keeps its id. Remove the old offline devices in the Traffmonetizer dashboard if you want a tidy list.
