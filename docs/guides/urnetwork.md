# URnetwork

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [URnetwork](https://ur.io/c?bonus=1Q3G19)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

URnetwork is a decentralized VPN and bandwidth-sharing network. You earn by providing bandwidth as a community provider. The provider container authenticates itself with your account email and password (the binary's `auth-provide` subcommand), stores the session JWT in the `urnetwork-data` volume, and starts providing, with no manual token extraction involved.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Minimum payout | None stated |
| Payout frequency | Per epoch (weekly), claimed |
| Payment methods | Crypto (SN25α on Bittensor) |

> Works on VPS and residential. Paid in SN25α (Bittensor subnet 25) per weekly epoch since 2026-10-06. Supports proxy mode for multi-IP setups.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | No |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Linux, Android |

## Setup Instructions

### 1. Create an account

Sign up at [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

### 2. Get your credentials

The provider signs in with your URnetwork account email and password. Need an account? Sign up with [URnetwork](https://ur.io/c?bonus=1Q3G19). If you created the account with Google or Apple sign-in, set a password on it first: the headless provider has no browser to run an SSO flow in.

### 3. Deploy with CashPilotClub

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **URnetwork** row, or click **+ Add service** in the top bar and pick it there. Enter your email and password and click **Deploy URnetwork**. The provider authenticates on first start (`Jwt written to /root/.urnetwork/jwt` in its log), keeps the session in the `urnetwork-data` volume, and starts providing.

### 4. Get paid

URnetwork pays providers in SN25α, the token of Bittensor subnet 25. Settlement v2 credits accumulate without expiry.

1. Sign in to your URnetwork account and open **Earnings**. The subscription portal handles payments for subscriptions.
2. Link your Bittensor coldkey and grant payout consent.
3. Wait for an automatic payout or use **Claim now** when the page shows you are eligible. URnetwork covers the network fee for both options.

To claim directly, use an EVM gas key funded with TAO. SN25α goes to your coldkey. [URnetwork settlement API](https://ur.io/docs/api/other)

> **Deployed URnetwork before and it never earned anything?** CashPilotClub releases before this fix asked for a `UR_AUTH_TOKEN` variable that the provider binary has never read, so the container simply ran unauthenticated (issue #344). Upgrade CashPilotClub, then **Deploy** URnetwork again from the catalog with your email and password.

## Android app

The URnetwork Android app starts as a VPN client with **Provide mode** set to **Never**. Installing it and signing in shares nothing and earns nothing until you turn providing on:

1. Open **Account > Settings > Provide mode** and choose **Always**. (**Auto** shares publicly only while your own VPN is connected; **Network** shares only with your own devices.) Directly below it, leave **Allow providing on cellular network** off unless you want to spend mobile data.
2. Under **Settings > General**, turn on **Ignore battery optimizations** so Android does not stop background sharing.
3. Open **Earnings** and link a Bittensor wallet so payouts can be sent.

Turning Provide mode on routes other people's traffic through your connection.

## Docker Configuration

- **Image:** `bringyour/community-provider:g4-latest` (the release channel the [provider docs](https://docs.ur.io/provider) name as most stable)
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Yes | No | Your URnetwork account email |
| `UR_PASSWORD` | Password | Yes | Yes | Your URnetwork account password (no spaces); used by `auth-provide`, session persists in the volume |
