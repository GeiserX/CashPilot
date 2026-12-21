# Honeygain

> **Category:** Bandwidth Sharing | **Status:** Active
>
> **Website:** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

Share your unused internet bandwidth and earn passive income. Honeygain routes web intelligence, content delivery, and market research traffic through your connection. One of the most established bandwidth-sharing platforms with 12M+ users and over 1M payouts completed.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Minimum payout | $20 (Honeygain mode / PayPal); $0.50 via JumpTask ($1 first payout) |
| Payout frequency | On request |
| Payment methods | Paypal, Giftcard, Crypto |

> Varies by location. US/EU IPs earn more. Max 10 devices per account.

## Cashing out

Two modes with separate minimums. In Honeygain mode, the minimum is $20 (20,000 credits), paid to PayPal through Tipalti (about 15% fee) or transferred to JumpTask. In JumpTask mode, earnings accrue as fixed-rate JumpTask credits (1,000 credits = $1.00) with no Honeygain transfer fee and cash out through GIFQ (`redeem.gifq.com`) as gift cards, prepaid wallets, or crypto (Bitcoin, Ethereum, Tron, USDC) from $0.50 ($1 for the first payout; some options set a higher minimum). A Honeygain payout request needs a 6-digit code sent by email. The first PayPal payout stays "waiting for details" until you register on Tipalti from the link they email. That link works only once, so open it when you can finish in one sitting and have your phone at hand: after setting a password, Tipalti makes you confirm a mobile number by SMS (the codes expire within minutes), then asks for your name, address, country and date of birth, and your PayPal address. Tipalti charges $2.02 per payment; choose USD to avoid its 1.9-3% currency conversion fee. Payment follows within 2 business days. The balance leaves your account as soon as you request, even while the payout waits for Tipalti. Each later Tipalti login sends a new SMS code unless you tick the option to remember the device for 30 days. In October 2026 Tipalti did not ask a payee in Spain for a tax form.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Devices per IP | 1 |
| Devices per account | 10 |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Windows, Macos, Linux, Android |

## Setup Instructions

### 1. Create an account

Sign up at [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

### 2. Get your credentials

The container logs in with your Honeygain account email and password. CashPilotClub's earnings collector uses the same two, under **Settings → Earnings collection**.

### 3. Deploy with CashPilotClub

In the CashPilotClub web UI, open **Catalog** and click **Add** on the **Honeygain** row, or click **+ Add service** in the top bar and pick it there. Enter your email and password, then click **Deploy Honeygain**.

## When one copy stops getting work

A Honeygain copy can stay connected and get almost no traffic for days while your other copies keep working. Its container runs, its log looks normal, and your balance still grows from the other copies, so nothing else shows it.

If you run two or more copies, CashPilotClub compares the traffic each copy sends. When one copy sends less than 5% of the median of the other copies for 12 hours in a row, CashPilotClub alerts you in the bell and your notifications. The median must also be at least 10 MB an hour in each of those hours, so a quiet time for all copies raises no alert. The alert clears when the copy carries traffic again. CashPilotClub does not restart the copy by itself. Look at its logs, and restart it from the dashboard if the stall lasts.

## Docker Configuration

- **Image:** `honeygain/honeygain`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Yes | No | Your Honeygain account email |
| `HONEYGAIN_PASSWORD` | Password | Yes | Yes | Your Honeygain account password |
| `HONEYGAIN_DEVICE_NAME` | Device name | No | No | Name shown in your Honeygain dashboard (default: `cashpilot-{hostname}`) |
