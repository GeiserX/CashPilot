# ProxyLite

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

ProxyLite monetizes your internet traffic by sharing bandwidth with verified organizations. Works on both residential and VPS/datacenter connections. Simple setup requiring only a user ID from the dashboard.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Minimum payout | — |
| Payout frequency | On request |
| Payment methods | Sberbank, phone top-ups (Russia and selected CIS countries), YooMoney, Visa/Mastercard/Belcard (BY) |

> Check Withdrawals before deploying. One account showed only Sberbank, phone top-ups (Russia and selected CIS countries), YooMoney and Belarusian cards (Visa, Mastercard or Belcard). No PayPal or crypto option was visible. The minimum is unverified.

> Residential IPs earn more. VPS/datacenter connections accepted at lower rates.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | No |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Linux |

## Setup Instructions

### 1. Create an account

Sign up at [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Open the link, then sign in with Google or VK on the site in the same browser window before you install the app, so the referral is kept.

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

### 2. Get your credentials

After signing up in step 1, your User ID is visible in your ProxyLite dashboard. It's a numeric ID (e.g. `521465`).

### 3. Deploy with CashPilotClub

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **ProxyLite** row, or click **+ Add service** in the top bar and pick it there. Paste your User ID, then click **Deploy ProxyLite**.

## Docker Configuration

- **Image:** `proxylite/proxyservice`
- **Platforms:** linux/amd64

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Yes | No | Your ProxyLite account ID (shown in your ProxyLite dashboard after registration) |
