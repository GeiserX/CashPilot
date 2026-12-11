# Bitping

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [https://app.bitping.com](https://app.bitping.com)

## Description

Bitping is a decentralized network monitoring platform that pays you for running a node. Your node performs website monitoring, latency testing, and network quality checks for Bitping's customers. Works on both residential and VPS connections. The Docker image logs in with the `BITPING_EMAIL` and `BITPING_PASSWORD` environment variables on first start, then persists the session in a volume mount so restarts do not re-authenticate.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $5 (estimate) |
| Per | device |
| Minimum payout | $0.05 |
| Payout frequency | On request |
| Payment methods | Crypto |

> Earnings depend on network quality and demand for monitoring from your location. VPS nodes accepted.

## Cashing out

Node earnings live on nodes.bitping.com; app.bitping.com is the API customer dashboard. Withdrawals are SOL only: once the unpaid balance is more than $0.05, type the Solana address into the request, processed within 24 hours. A new or empty Solana wallet needs about 0.001 SOL in it first, for the network's rent minimum.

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

Sign up at [Bitping](https://app.bitping.com).

### 2. Get your credentials

The node uses your normal account login: the same email and password you use at [app.bitping.com](https://app.bitping.com). No separate API token is needed.

### 3. Deploy with CashPilotClub { #3-deploy-with-cashpilot }

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **Bitping** row, or click **+ Add service** in the top bar and pick it there. Enter your email and password and click **Deploy Bitping**. The node logs itself in on first start and stores its session in the `bitping-data` volume.

> **Deployed Bitping before and it never earned anything?** CashPilotClub releases **v0.2.32 through v1.35.1** deployed the container with **no credentials at all** (the catalog had lost the two variables), so the node sat waiting for a login forever. Upgrade CashPilotClub, then **Deploy** Bitping again from the catalog with your email and password.

## Docker Configuration

- **Image:** `bitping/bitpingd`
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `BITPING_EMAIL` | Email | Yes | No | Your Bitping account email |
| `BITPING_PASSWORD` | Password | Yes | Yes | Your Bitping account password |
