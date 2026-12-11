# WizardGain

> [!CAUTION]
> **Dead:** the site went into indefinite maintenance in March 2026 and the domain has had no name servers since at least August 2026. Deployment is blocked. This guide is kept for reference only.

> **Category:** Bandwidth Sharing | **Status:** Dead
>
> **Website:** wizardgain.com (no longer resolves, not linked)

> **What to run instead.** WizardGain no longer pays. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

WizardGain turns your unused internet bandwidth into a recurring revenue stream. Uses email-based authentication. Pays in cryptocurrency. Official Docker image available as wizardgain/worker.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $4 (estimate) |
| Per | device |
| Minimum payout | $5 |
| Payout frequency | On request |
| Payment methods | Crypto |

> Crypto payouts. Earnings depend on location and bandwidth demand.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Linux |

## Setup Instructions

### 1. Create an account

Not possible: wizardgain.com no longer resolves.

### 2. Deploy with CashPilotClub { #2-deploy-with-cashpilot }

You can't. CashPilotClub hides dead services from the catalog and the setup wizard, and refuses a deploy request for one.

## Docker Configuration

- **Image:** `wizardgain/worker`
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `EMAIL` | Email | Yes | No | Your WizardGain account email |
