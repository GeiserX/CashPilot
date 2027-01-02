# Uprock

> **Category:** DePIN | **Status:** Active
>
> **Website:** [UpRock](https://link.uprock.com/i/33e8492e)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

Uprock is a DePIN (Decentralized Physical Infrastructure Network) platform that lets you earn cryptocurrency by sharing your internet connection. Part of the broader Web3 ecosystem. Community Docker images available but no official image. It runs as an app on Windows, macOS, Linux, Android and iOS, or as the uprock command line program from npm.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Minimum payout | 250 UPT |
| Payout frequency | On request |
| Payment methods | Crypto |

> Crypto/token-based earnings. No official Docker image. It runs as an app on Windows, macOS, Linux, Android and iOS, or as the uprock command line program from npm.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | Yes |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Windows, macOS, Linux, Android, iOS |

## Setup Instructions

### 1. Create an account

Sign up at [Uprock](https://link.uprock.com/i/33e8492e).

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

### 2. Install the app

Uprock is available as:

- **Desktop app** for Windows, macOS (12 or later, on Apple silicon) and Linux (a `.deb` package). Download it from the UpRock website ([how to start](https://help.uprock.com/en/articles/1694780-how-do-i-get-started-with-uprock)).
- **Phone app** for Android and iOS. Use the link on the UpRock website. The iOS app cannot run in the background ([background running](https://help.uprock.com/en/articles/9714462-background-running)).
- **Command line program** for Windows, macOS and Linux, from npm ([uprock](https://www.npmjs.com/package/uprock)). It needs Node.js 18 or later:

  ```bash
  npm i -g uprock
  uprock auth login
  uprock daemon install
  ```

UpRock lists no browser extension and no Docker image.

### 3. Start earning

Log in to the app with your account. On a computer, click **Connect** and do not let it sleep. The command line program runs in the background once you log in and install its daemon.

## Docker Configuration

There is no official Docker image, so CashPilot Club does not deploy Uprock.

## Important Notes

- **Withdrawals**: rewards are UPT tokens, withdrawn to a Solana wallet once 250 UPT are available to withdraw, with two-factor authentication on. A withdrawal fee applies ([UpRock help centre](https://help.uprock.com/en/articles/2057635-security-and-user-asset-protection-2fa-and-withdrawals)). Earnings from an Android device stay locked until UpRock's device verification completes, so they do not count toward the 250 UPT until then ([device verification](https://help.uprock.com/en/help/articles/8124029-what-is-device-verification)).

- **Android works well**: The Android app runs reliably in the background with proper battery optimization settings.
- **No IP conflicts**: Can run alongside other bandwidth-sharing services on the same device/network.
- **Several devices**: You can use one account on different real devices, each on a real home connection. UpRock forbids proxies, servers, virtual machines and scripts ([UpRock help centre](https://help.uprock.com/en/articles/5220025-how-to-increase-earn-rateupt-earned)).
