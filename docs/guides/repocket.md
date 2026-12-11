# Repocket

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [repocket.com](https://link.repocket.com/b1zM)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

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

## Setup Instructions

### 1. Create an account

Sign up at [Repocket](https://link.repocket.com/b1zM).

<small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

### 2. Get your API key

Sign in and open [Bandwidth sharing](https://app.repocket.com/dashboard/share-internet). Copy the **API key** shown under **Use this API key with Docker**. This API key, not your account password, is what the Docker container uses to authenticate.

### 3. Deploy with CashPilotClub { #3-deploy-with-cashpilot }

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **Repocket** row, or click **+ Add service** in the top bar and pick it there. Enter your account email and the API key, then click **Deploy Repocket**. The key is a version 4 UUID: eight hex characters, then three groups of four, then twelve, separated by hyphens. CashPilotClub refuses anything else before it contacts the worker, so a password pasted in by mistake never reaches the container. The earnings collector under **Settings → Earnings collection** is a separate login with your account email and password; it does not configure the container.

### Recover a container that keeps restarting

A Repocket container started with a password, or any other wrong value, in `RP_API_KEY` logs a 403 `Access denined.` error (that spelling is Repocket's), exits, and Docker restarts it. Changing the CashPilotClub image or restarting the container does not touch its environment, so the only way out is a new container:

1. Open Repocket on the dashboard and click **Remove**. Nothing is lost: Repocket keeps your balance and devices on its side.
2. Deploy Repocket again and enter the API key from the [Bandwidth sharing page](https://app.repocket.com/dashboard/share-internet). CashPilotClub now rejects the old recorded value, so a redeploy cannot bring it back.
3. Check the container's logs and restart count after a minute to confirm it connects.

## Docker Configuration

- **Image:** `repocket/repocket`
- **Platforms:** linux/amd64, linux/arm64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `RP_EMAIL` | Email | Yes | No | Your Repocket account email |
| `RP_API_KEY` | API Key (UUIDv4, not your password) | Yes | Yes | Your Repocket API key from the dashboard's Bandwidth sharing page (not your account password) |
