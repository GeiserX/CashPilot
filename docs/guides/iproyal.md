# IPRoyal Pawns

> **Category:** Bandwidth Sharing | **Status:** Discontinued
>
> Pawns.app discontinued bandwidth sharing in 2026. CashPilotClub blocks new deployments. The setup details below document the former service. [Pawns.app product information](https://pawns.app/llm-info/)

> **What to run instead.** IPRoyal Pawns no longer pays for bandwidth sharing. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

IPRoyal Pawns paid users for sharing unused residential bandwidth. Its CLI Docker image accepted credentials via command-line flags.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $5 (estimate) |
| Per | device |
| Minimum payout | $5 |
| Payout frequency | On request |
| Payment methods | Paypal, Crypto, Giftcard |

> Earnings depend on location and bandwidth usage. US/EU residential IPs earn more.

## Cashing out

Minimum $5. Select your country first; the methods depend on it. From Spain (October 2026): PayPal 4% with a $0.25 minimum fee, paid through Tremendous, which emails a link where you enter your name and PayPal address; USDT (BEP20, ERC20, TRC20) or USDC (BEP20, ERC20) with a $1 network fee; Bitcoin with a $2 minimum fee; gift cards with no fee. The first payout needs a one-time SMS check of your phone number: Withdraw opens it, and the number goes in with its country code. Every payout then asks for a code sent to your account email and is reviewed for up to 72 hours before it is sent.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Devices per IP | 1 |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Linux, Android, Ios |

## Former Docker configuration

- **Image:** `iproyal/pawns-cli`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7, linux/arm/v6

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `IPROYALPAWNS_EMAIL` | Email | Yes | No | Your IPRoyal Pawns account email (passed as -email flag) |
| `IPROYALPAWNS_PASSWORD` | Password | Yes | Yes | Your IPRoyal Pawns account password (passed as -password flag) |
| `IPROYALPAWNS_DEVICE_NAME` | Device name | No | No | Name shown in your Pawns dashboard (passed as -device-name flag) (default: `cashpilot-{hostname}`) |
| `IPROYALPAWNS_DEVICE_ID` | Device ID | No | No | Unique device identifier (passed as -device-id flag) (default: `cashpilot-{hostname}`) |
