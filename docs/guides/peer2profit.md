# Peer2Profit

> [!CAUTION]
> **Deprecated:** Peer2Profit is completely dead: the domain is unreachable and all services are offline. Deployment is blocked. This guide is kept for reference only.

> **Category:** Bandwidth Sharing | **Status:** Dead
>
> **Website:** peer2profit.com (no longer resolves, not linked)

> **What to run instead.** Peer2Profit no longer pays. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

Peer2Profit monetizes unused internet bandwidth by routing legitimate traffic through your connection. Works on both residential and datacenter IPs, which is a differentiator from most bandwidth services. Registration via Telegram bot or website. Payouts via PayPal or crypto (MATIC).

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $5 (estimate) |
| Per | device |
| Minimum payout | $2 |
| Payout frequency | On request |
| Payment methods | Paypal, Crypto |

> Works on residential AND datacenter/VPS IPs. Mixed reviews - has had downtime scares. Payouts via PayPal or MATIC.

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

Not possible: peer2profit.com no longer resolves.

### 2. Deploy with CashPilotClub { #2-deploy-with-cashpilot }

You can't. CashPilotClub hides dead services from the catalog and the setup wizard, and refuses a deploy request for one.

## Docker Configuration

- **Image:** `peer2profit/peer2profit-linux`
- **Platforms:** linux/amd64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `P2P_EMAIL` | Email | Yes | No | Your Peer2Profit account email |
