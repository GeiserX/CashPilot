# Noderr Micronodes

> **Category:** DePIN | **Status:** Beta
>
> **Website:** [https://micronodes.noderr.xyz](https://micronodes.noderr.xyz)

## Description

Noderr Micronodes is the free entry tier of the Noderr Protocol on Base. A micronode runs on a spare Android phone, a Windows PC, a Mac, a Linux box (including a Raspberry Pi) or a Chromium browser. It can share part of your internet connection with the network and earn NODR. Sharing is off unless you turn it on. When it is on, sites other people visit through your node see your IP address.

CashPilotClub only lists this service. It does not deploy it, run it or read its balance. You install the client yourself from the official download page and keep track of it there.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 today |
| Payout methods | crypto (NODR, on Base) |
| Minimum payout | Not documented |

The network is still a testnet. The provider publishes this reward rule: up to 0.1 NODR for each hour your node is online and sharing for at least 45 minutes, if its wallet holds the Utility NFT, and up to 2.4 NODR a day per wallet. Rewards are paid in batches, a new wallet waits 7 days for its first payout, and a batch can be lower if its budget is reached. Testnet NODR has no market value, so CashPilotClub counts it as $0.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP required | Not documented |
| VPS allowed | Not documented |
| Devices per account | Unlimited (one node per device) |
| Devices per IP | Not documented |

What each client needs, as published on the download page on 2026-12-02:

| Client | Version | Needs |
|--------|---------|-------|
| Android | 2.6.1 | Android 7 or newer, 64-bit ARM, Wi-Fi or mobile data, kept plugged in |
| Windows | 1.1.11 | Windows 10 or later, x64. SmartScreen may show a notice: click **More info**, then **Run anyway** |
| Mac | 1.0.8 | macOS 12 or later, Intel or Apple Silicon. Not notarized: allow the first launch in **Privacy & Security** |
| Linux | Install script | amd64, arm64 or arm (Raspberry Pi 3, 4, 5, Zero 2 W), Debian 12 or Raspberry Pi OS bookworm or newer, with or without a desktop |
| Browser | Web Store | Chrome, Edge or Brave, earns only while the browser is open |

There is no iOS client.

## What it does with your device

With sharing on, other people's web traffic goes through your node and the sites they visit see your IP address. On Android, shared traffic over mobile data counts against your data plan, and sharing the carrier connection needs a SIM with mobile data. The Android app asks for consent before it starts, and you can withdraw it in the app. The Linux installer asks the same question, and you run it again to change the answer. The provider warns that some carriers' acceptable-use policies do not allow this, so check yours.

On Android you can also choose **Set up a full node**. That role runs the provider's automation tasks and needs Accessibility, Developer Options and wireless debugging. Connection sharing alone needs none of them.

The provider says wallet keys stay on the device. Wallet addresses and TrustFingerprint scores are public on-chain. Noderr's design builds the score from uptime, success rate and stake; its docs say the on-chain scores are still starting values. Unless you turn off **Send anonymous setup counts**, the app sends a random install ID, the platform and the app version. It also reports sharing consent if you grant it and whether the first node registration succeeds or fails.

## Setup

1. Open [micronodes.noderr.xyz](https://micronodes.noderr.xyz/) and pick your platform. The Windows installer is `noderr-windows-micronode-setup.exe`; the browser client is on the [Chrome Web Store](https://chromewebstore.google.com/detail/noderr-micronode/mlbjidgmenkenbjinkknejaljlhmefhi).
2. Install it. On Windows, click through the SmartScreen notice; it installs for your user only, with no admin rights. On Android, allow installs from your browser, then open the app and choose **Share its connection**. On Linux, run the one-line install command from the page as your normal user, not root.
3. Create or import the node wallet as your client allows. Noderr claims the free Utility NFT automatically. Back up the wallet as your platform's instructions say (on Windows, **Back up wallet** saves an encrypted keystore; in the browser, use **Back up / restore wallet**). The wallet is the node's identity: lose the device without a backup and the node and its rewards are gone.
4. Keep it running. On Windows leave **Keep node running** on (it is on from the first start) so it survives a reboot; on Linux the installer starts the node at boot; on Android disable battery optimisation for the app and, to share its carrier connection, leave mobile data on.
5. Rewards arrive in the node wallet in batches designed to run weekly. To see your totals, connect the node wallet at [dapp.noderr.xyz/nodes](https://dapp.noderr.xyz/nodes).

There is nothing to add in CashPilotClub. The service shows in the catalog with its signup link and no deploy button.

## Referral

CashPilotClub uses the plain Micronodes download link without a referral code. The project confirmed in October 2026 that the download page has no invite parameter.

## Sources

- Download page and platform notes: [micronodes.noderr.xyz](https://micronodes.noderr.xyz/)
- Micronode docs: [requirements](https://docs.noderr.xyz/node-operators/micro-nodes/requirements), [setup](https://docs.noderr.xyz/node-operators/micro-nodes/setup-and-installation), [rewards](https://docs.noderr.xyz/node-operators/micro-nodes/rewards)
