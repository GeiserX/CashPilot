# Repocket

> **Category:** Bandwidth Sharing | **Status:** Discontinued
>
> Repocket ended individual bandwidth sharing in December 2026 (announced at the top of Repocket's website). CashPilot blocks new deployments and stops reading its balance. Existing containers can be removed from the dashboard without losing past earnings history.

> **What to run instead.** Repocket no longer pays for individual bandwidth sharing. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

Repocket lets you earn passive income by sharing your unused internet bandwidth. Residential IPs earn the most; VPS/datacenter IPs are accepted at lower rates. The Docker container authenticates with your account email and an API key from the Repocket dashboard (not your password).

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $4 (estimate) |
| Per | device |
| Minimum payout | $4 ($2 after the first payout) |
| Payout frequency | On request |
| Payment methods | Gift card (Tremendous), Crypto (USDT on Polygon) |

> Residential IPs earn more. VPS/datacenter IPs accepted but at lower rates.

## Cashing out

Repocket sets the minimum per account: $4 before the first payout and $2 after it in October 2026, far below the $20 it used to advertise. Methods: Tremendous (to your email) or USDT on Polygon. Each request is confirmed from an emailed link within 2 hours, and only one request can be pending at a time. In October 2026 Repocket refused a Tremendous request with "Please, message support", while USDT on Polygon went through.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Devices per account | Repocket may impose limits. Its terms give no fixed cap. |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Linux, Android |

## Former Docker configuration

- **Image:** `repocket/repocket`
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Yes | No | Your Repocket account email |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Yes | Yes | Your Repocket API key from the dashboard's Bandwidth sharing page (not your account password) |
