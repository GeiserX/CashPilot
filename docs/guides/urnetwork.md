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

### 3. Deploy with CashPilot

In the CashPilot web UI, open **Catalog** and click **Add** on the **URnetwork** row, or click **+ Add service** in the top bar and pick it there. Enter your email and password and click **Deploy URnetwork**. The provider authenticates on first start (`Jwt written to /root/.urnetwork/jwt` in its log), keeps the session in the `urnetwork-data` volume, and starts providing.

### 4. Get paid

Since 2026-10-06 URnetwork pays providers in SN25α, the token of Bittensor subnet 25, not in USDC. Your points add up per weekly epoch, and each finalized epoch becomes a claim.

1. Sign in at [ur.io/app/account/earnings](https://ur.io/app/account/earnings). The pay.ur.io portal is for subscriptions, not payouts.
2. Set your Bittensor coldkey there. You prove you own it by signing a message with Talisman, TAO.com or a WalletConnect wallet such as Nova.
3. Claim each finalized epoch. The claim goes to a contract on Bittensor's EVM side, so you need a small amount of TAO on an EVM key for gas. The SN25α lands on your coldkey.

Claims expire, so don't leave them. URnetwork paid pre-switch earnings in one final USDC payout to networks that linked a payout wallet within 30 days. It canceled those payouts for networks that missed the deadline.

> **Deployed URnetwork before and it never earned anything?** CashPilot releases before this fix asked for a `UR_AUTH_TOKEN` variable that the provider binary has never read, so the container simply ran unauthenticated (issue #344). Upgrade CashPilot, then **Deploy** URnetwork again from the catalog with your email and password.

## Docker Configuration

- **Image:** `bringyour/community-provider:g4-latest` (the release channel the [provider docs](https://docs.ur.io/provider) name as most stable)
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `UR_USER_AUTH` | Email | Yes | No | Your URnetwork account email (ur.io login) |
| `UR_PASSWORD` | Password | Yes | Yes | Your URnetwork account password (no spaces); used by `auth-provide`, session persists in the volume |
