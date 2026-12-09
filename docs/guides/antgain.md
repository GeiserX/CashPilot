# AntGain

> **Category:** bandwidth | **Status:** Beta
>
> **Website:** [antgain.app](https://link.antgain.app/L3R06636)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

Not verified yet: we have found no independent proof that AntGain pays out, no company is named anywhere on its site or in its terms, and its domain dates from September 2025. AntGain pays for the spare bandwidth your connection shares with its network. It publishes no rate: earnings depend on demand and on the traffic it records, and the earning rules can differ by IP type (Mobile, Residential or Hosting). The official Docker image signs in with your account API key and keeps the device identity on a volume. Withdrawals are in crypto from $5, on the networks your Wallet shows, such as Solana.

!!! warning "Not verified yet"
    We have not seen AntGain pay anyone. We found no independent report of a payout, and one setup blog from February 2026 had not withdrawn yet. AntGain names no company, address or jurisdiction anywhere on its site or in its terms, and its domain was registered in September 2025. It does not say who uses the bandwidth it sells. CashPilotClub never deploys AntGain by itself. It runs only where you add it.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $1 (estimate) |
| Payout methods | crypto |
| Minimum payout | $5 |

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Preferred; VPS/datacenter allowed |
| VPS allowed | Yes |
| Devices per account | Not documented |
| Devices per IP | Not documented |

## Setup

1. Sign up at [AntGain](https://link.antgain.app/L3R06636).

    <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

2. Confirm your email with the code AntGain sends, or sign in with Google or GitHub. The referral link sets a cookie that lasts 24 hours, so finish sign-up in the same browser that day.
3. In the AntGain dashboard, open **Settings** and find **API Key** under Account Settings. Click **Generate API Key** if there is none yet, and copy it. Treat it like a password.
4. In CashPilotClub, open **Catalog**, click **Add** on the **AntGain** row, paste the key and deploy. Leave **Update the client at start** at `0`.
5. After a few minutes, open **Devices** in the AntGain dashboard. The box shows as **Online**, with an IP label: Mobile, Residential or Hosting.

<!-- Everything above is derived from services/bandwidth/antgain.yml.
     Add anything a user genuinely needs a human to explain BELOW this line:
     captcha quirks, account gotchas, what the dashboard calls things. -->


## How the container works

The container signs in with the API key from its environment on every start. It keeps the device ID it generates on the first start in the `antgain-data` volume, so a restart or a redeploy keeps the same device. Remove the volume and the next start makes a new device.

Never copy that volume to another machine. AntGain says not to run two nodes with copies of the same identity: each box gets its own volume, and so its own device.

The image starts as root and switches to its own `antgain` user, so CashPilotClub gives it the SETUID and SETGID capabilities for that one step. It gets no others.

The container opens no ports. AntGain says not to open router ports or turn off a firewall to make a node look online.

The image has its own health check, `antgain health`. Docker runs it as root, and it talks to the node through a socket file that the node creates as its `antgain` user. Root in a CashPilotClub container cannot override file permissions, so CashPilotClub starts the image's entrypoint with umask `0000`. The node then creates a socket that root can open. Without this, Docker would show every AntGain container as unhealthy, even when the node works. AntGain's Docker guide says the node exits after three failed checks in a row so that Docker restarts it. If the container restarts often, check the API key and the logs.

## Changing the API key

If you regenerate the key in Settings, every container using the old one stops signing in. A restart does not help, because the key comes from the container's environment. Redeploy AntGain with the new key, and keep its volume so the device stays the same.

## Updates

AntGain's client can update itself inside the container, even from an image with a version tag. CashPilotClub sets `ANTGAIN_DOCKER_AUTO_UPDATE=0`, which skips the update check at each start, so the container starts the client from the pinned image. AntGain says manual and service updates still work with that setting, so the running client can still move to a newer version. Do not set it to `1`. The start-up update runs as root, and root in a CashPilotClub container cannot write the client, so the update only fails and logs an error.

## Hosting addresses

AntGain accepts datacenter and VPS addresses. It labels each IP Mobile, Residential or Hosting in **Devices**, and the label can change which earning rules apply. AntGain does not publish the rates for any of them.

## Cash out

1. Open **Wallet** in the AntGain dashboard and choose **Review withdrawal options**.
2. Pick one of the networks the Wallet offers your account. Solana is one. The networks appear when your balance reaches $5, and AntGain says they can change.
3. Enter a wallet address for that network and an amount of $5 or more, check the fee and the time shown, and submit. An address on the wrong network can be hard or impossible to recover.
4. Follow the request under **History**. **Pending** or **Processing** does not mean the money has arrived. Check History before you submit again, so you do not send the request twice.

## Referrals

The **Referrals** page shows your invite link and QR code. AntGain publishes no referral percentage. The dashboard lists an **Invite Friends** getting-started task worth $0.70 when a friend signs up with your link and starts a client. The current terms are shown in your account and can change.
