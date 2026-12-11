# SpeedShare

> **Category:** Bandwidth Sharing | **Status:** Dead
>
> **Website:** speedshare.app (old landing page still online, service dead, not linked)

> **Deprecated:** SpeedShare authentication is completely broken: login no longer works. The project was confirmed dead in their Discord (March 2026). Deployment is blocked. This guide is kept for reference only.

> **What to run instead.** SpeedShare no longer pays. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

SpeedShare lets you earn by sharing your unused internet bandwidth. Residential IPs only - datacenter and VPS connections are not accepted. There is no official Docker image; the community image (mrcolorrain) provides container support with a referral code and UUID-based authentication.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $3 (estimate) |
| Per | device |
| Minimum payout | $5 |
| Payout frequency | On request |
| Payment methods | Crypto, Paypal |

> Residential IPs only. No official Docker image - uses community build. API at api.speedshare.app is broken (returns Telegraf metrics instead of JSON). Service appears non-functional as of March 2025.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Linux |

## Setup Instructions

### 1. Create an account

Not possible: SpeedShare is dead (login stopped working in March 2026), even though its old landing page is still online.

### 2. Deploy with CashPilotClub { #2-deploy-with-cashpilot }

You can't. CashPilotClub hides dead services from the catalog and the setup wizard, and refuses a deploy request for one.

## Docker Configuration

- **Image:** `mrcolorrain/speedshare`
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `CODE` | Authorization Code | Yes | Yes | Your SpeedShare authorization code from the dashboard |
| `SPEEDSHARE_UUID` | Device UUID | No | No | Unique device identifier. Auto-generated if not provided. |
