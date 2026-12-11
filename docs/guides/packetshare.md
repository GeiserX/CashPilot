# PacketShare

> [!CAUTION]
> **Dead:** the catalog marks PacketShare as dead. Deployment is blocked. This guide is kept for reference only.

!!! warning
    **2026-01-28:** Google's threat intelligence team found that some Windows programs contacting the control servers of IPIDEA, the residential proxy network it disrupted, were PacketShare's proxy software. The report does not say PacketShare is part of IPIDEA, and says IPIDEA's operators did not distribute these programs directly. [Source](https://cloud.google.com/blog/topics/threat-intelligence/disrupting-largest-residential-proxy-network)

> **Category:** Bandwidth Sharing | **Status:** Dead
>
> **Website:** www.packetshare.io (now a parked domain, not linked)

> **What to run instead.** PacketShare no longer pays. These bandwidth-sharing apps are live in the catalog and start in Docker: [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)), [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) and [Traffmonetizer](https://traffmonetizer.io/?aff=2111758) ([guide](traffmonetizer.md)). CashPilotClub (formerly CashPilot) is free and open source. It starts them from one dashboard and reads their balances into one history. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

PacketShare lets you earn passive income by sharing your unused internet bandwidth. The official Docker image supports headless deployment with email/password authentication via command-line flags. Each container should have a different public IP address. Works on residential and some datacenter connections.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $4 (estimate) |
| Per | device |
| Minimum payout | $5 |
| Payout frequency | On request |
| Payment methods | Paypal, Crypto |

> One device per public IP. Residential IPs only. Earnings depend on location and bandwidth usage.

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

Not possible: packetshare.io is now a parked domain. For bandwidth sharing that CashPilot can deploy today, see the [service guides](index.md).

### 2. Deploy with CashPilot

You can't. CashPilot hides dead services from the catalog and the setup wizard, and refuses a deploy request for one.

## Docker Configuration

- **Image:** `packetshare/packetshare`
- **Platforms:** linux/amd64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `PACKETSHARE_EMAIL` | Email | Yes | No | Your PacketShare account email |
| `PACKETSHARE_PASSWORD` | Password | Yes | Yes | Your PacketShare account password |
