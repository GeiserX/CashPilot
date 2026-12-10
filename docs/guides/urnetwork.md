# URnetwork

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [ur.io](https://ur.io/c?bonus=1Q3G19)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

URnetwork is a decentralized VPN and bandwidth-sharing network. You earn by providing bandwidth as a community provider. The provider container authenticates itself with your account email and password (the binary's `auth-provide` subcommand), stores the session JWT in the `urnetwork-data` volume, and starts providing, with no manual token extraction involved.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $5 (estimate) |
| Per | device |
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
| Supported platforms | Docker, Windows, Macos, Linux |

## Setup Instructions

### 1. Create an account

Sign up at [URnetwork](https://ur.io/c?bonus=1Q3G19).

<small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

### 2. Get your credentials

The provider logs in with your normal URnetwork account: the email and password you use at [ur.io](https://ur.io). Need an account? Sign up with [ur.io](https://ur.io/c?bonus=1Q3G19). If you created the account with Google or Apple sign-in, set a password on it first: the headless provider has no browser to run an SSO flow in.

### 3. Deploy with CashPilotClub { #3-deploy-with-cashpilot }

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **URnetwork** row, or click **+ Add service** in the top bar and pick it there. Enter your email and password and click **Deploy URnetwork**. The provider authenticates on first start (`Jwt written to /root/.urnetwork/jwt` in its log), keeps the session in the `urnetwork-data` volume, and starts providing.

### 4. Get paid

URnetwork pays providers in SN25α, the token of Bittensor subnet 25. Settlement v2 credits accumulate without expiry.

1. Sign in at [ur.io/app/account/earnings](https://ur.io/app/account/earnings). The pay.ur.io portal is for subscriptions, not payouts.
2. Link your Bittensor coldkey and grant payout consent.
3. Wait for an automatic payout or use **Claim now** when the page shows you are eligible. URnetwork covers the network fee for both options.

To claim directly, use an EVM gas key funded with TAO. SN25α goes to your coldkey. [URnetwork settlement API](https://ur.io/docs/api/other)

> **Deployed URnetwork before and it never earned anything?** CashPilotClub releases before this fix asked for a `UR_AUTH_TOKEN` variable that the provider binary has never read, so the container simply ran unauthenticated (issue #344). Upgrade CashPilotClub, then **Deploy** URnetwork again from the catalog with your email and password.

## Docker Configuration

- **Image:** `bringyour/community-provider:g4-latest` (the release channel the [provider docs](https://docs.ur.io/provider) name as most stable)
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Yes | No | Your URnetwork account email (ur.io login) |
| `UR_PASSWORD` | Password | Yes | Yes | Your URnetwork account password (no spaces); used by `auth-provide`, session persists in the volume |
