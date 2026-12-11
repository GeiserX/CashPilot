# IdlePay

> **Category:** bandwidth | **Status:** Beta
>
> **Website:** [idlepay.io](https://idlepay.io/?ref=5896D60E)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

Not verified yet: we have found no independent proof that IdlePay pays out, the company is young (its domain dates from May 2025), and it also sells proxies and an app SDK. CashPilotClub runs only the bandwidth client. IdlePay pays a fixed rate per GB for the bandwidth your connection carries: $0.10/GB on a home connection and $0.05/GB on a datacenter or VPS address. The official Docker image links itself to your account with an enrollment key and keeps its sign-in on a volume. Only one connection per public IP earns across the whole account. Payouts are in USDT from $10, and each one is reviewed and sent by hand.

!!! warning "Not verified yet"
    We have not seen IdlePay pay anyone. We found no independent report of a payout, and each payout is reviewed and sent by hand. The company is young: its domain was registered in May 2025 and its terms name Proxiware LLC. IdlePay also sells proxies and an app SDK; CashPilotClub runs only the bandwidth client. CashPilotClub never deploys IdlePay by itself. It runs only where you add it.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $3 (estimate) |
| Payout methods | crypto |
| Minimum payout | $10 |

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Preferred; VPS/datacenter allowed |
| VPS allowed | Yes |
| Devices per account | Unlimited |
| Devices per IP | 1 |

## Setup

1. Sign up at [IdlePay](https://idlepay.io/?ref=5896D60E).

    <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

2. Open the confirmation link IdlePay emails you. It is valid for one hour, and you need a confirmed email to link devices.
3. In the IdlePay dashboard, open **Devices** and fill in **Enrollment keys**. Give a label, how many machines the key may link and how many days it stays valid, and tick the consent box. Click **Create** and copy the key. It starts with `ipk_` and is shown only once.
4. In CashPilotClub, open **Catalog**, click **Add** on the **IdlePay** row, paste the key and deploy. Deploy it once on each box that has its own public IP.
5. After a minute, open **Nodes** in the IdlePay dashboard. Each box shows as one connection, `online`, with a `testing` badge for about its first hour.

<!-- Everything above is derived from services/bandwidth/idlepay.yml.
     Add anything a user genuinely needs a human to explain BELOW this line:
     captcha quirks, account gotchas, what the dashboard calls things. -->

## How the container works

The key is read only on the first start. The container then keeps its sign-in, a device token, on the `idlepay-data` volume, so a restart or a redeploy keeps the same device. Remove the volume and the next start needs a key again, which makes a new device.

Never copy that volume to another machine. The same device token showing up from two IPs is flagged as a cloned token. Each box gets its own volume, and so its own device.

The container opens no ports. It only makes outgoing connections.

## One connection per IP

IdlePay pays one connection per public IP, across the whole account. Two boxes behind the same home connection earn once: the second shows as **duplicate** on the Nodes page. CashPilotClub warns before you deploy a second copy behind an IP that already runs one.

Datacenter and VPS addresses are accepted at $0.05/GB, half the home rate, and get less traffic. Do not try to pass one off as a home connection: IdlePay's rules make that a reason to suspend the account.

## Updates

IdlePay updates itself inside the container a few minutes after each release, downloading the new build from its GitHub releases and checking its checksum. The version in the image tag only sets the version it starts from. IdlePay documents no setting that turns this off. If the container cannot reach GitHub, it keeps running on its current version, but IdlePay says very old versions may be refused.

## Cash out

1. Open **Payouts** in the IdlePay dashboard and add a USDT address on TRC-20, BEP-20 or Solana. Use a personal wallet: IdlePay does not support an address that needs a memo or tag.
2. Open the confirmation link IdlePay emails you within one hour. After a new or changed address, every withdrawal pauses for 48 hours, so add it before you need it.
3. Request a payout of $10 or more. Each request is reviewed and sent by hand, and you can have one open request at a time. The network fee comes out of the amount.

IdlePay may ask for identity verification at any time, for example once your lifetime payouts pass a threshold shown in the dashboard.

## The earnings collector

Under **Settings → Earnings collection**, enter your IdlePay email and password. The collector signs in the way the dashboard does and reads the balance that is booked plus what today has earned so far. It cannot sign in to an account with two-factor authentication turned on.

## What else IdlePay sells

IdlePay also sells static and rotating proxies, including proxies set up to run other earning apps, and an SDK that app developers put in their own apps. CashPilotClub runs only the bandwidth client and does not use either. Other providers can treat traffic from proxies bought for earning as fraud, so this guide does not point to them.

