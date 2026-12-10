# Nodle

> **Category:** DePIN | **Status:** Active
>
> **Website:** [nodle.com](https://join.nodle.com/p/YDFoLA4iO08LI7igSskPjw)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

Nodle uses smartphone Bluetooth to create IoT infrastructure. The app passively detects and relays data from nearby IoT devices, earning NODL tokens. Featured in Forbes, enterprise partnerships with Vivendi and Hayden AI. Mobile-only (iOS and Android).

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $3 (estimate) |
| Per | device |
| Minimum payout |  |
| Payout frequency | Continuous |
| Payment methods | Crypto |

> Very low earnings. Background phone app using Bluetooth. Check pending rewards in the Nodle app. Use a ZKsync Era block explorer to view your wallet balance.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | No |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Ios, Android |

## Setup Instructions

### 1. Install the app

Download the Nodle app from [Google Play](https://play.google.com/store/apps/details?id=io.nodle.cash) or [App Store](https://apps.apple.com/app/nodle-cash/id1480763553). There is no Docker image — Nodle is mobile-only and uses your phone's Bluetooth to detect nearby IoT devices.

To join through the CashPilotClub invite, open [the invite link](https://join.nodle.com/p/YDFoLA4iO08LI7igSskPjw) on your phone, install Nodle from there, then open the link again so the app reads the invite.

### 2. Create a wallet

The app creates a wallet on ZKsync Era on first launch. A block explorer shows the NODL already in your wallet. Open the Nodle app to check and claim pending rewards. You may need available NODL in your wallet to cover the claim fee.

### 3. Enable permissions

Grant Bluetooth, Location, and Background Activity permissions. The app earns passively by scanning for nearby IoT beacons.

## Docker Configuration

Nodle does not support Docker deployment. It is a mobile-only app that requires Bluetooth hardware.

## Important Notes

- **Web3-only**: Nodle runs on ZKsync Era. It left its Polkadot parachain, and the Polkadot-to-ZKsync bridge closed on 31 December 2025, so NODL still on the Polkadot side can no longer move to ZKsync. There is no centralized API or web dashboard to check earnings or connected devices.
- **Token**: NODL on ZKsync Era. See [Nodle’s guide to claim fees and pending rewards](https://paragraph.com/@nodle/crypto-101-or-e3-gas-fees-blobs-and-layers).
- **No IP conflicts**: Since Nodle uses Bluetooth (not internet bandwidth), it does not conflict with other bandwidth-sharing services on the same network.
