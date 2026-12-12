# Kryptex Pool (Ethereum Classic)

> **Category:** mining | **Status:** Beta
>
> **Website:** [Kryptex Pool](https://pool.kryptex.com/?ref=2444cca8)
>
> <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

## Description

Mine Ethereum Classic (ETC) with SRBMiner-Multi on one NVIDIA GPU with at least 5 GB of memory. Kryptex converts the rewards to Bitcoin and keeps the balance in your account until you request a withdrawal. Kryptex says ETC mining needs ASICs and calls GPU mining of ETC useless. CashPilotClub has not yet tested the email login with SRBMiner-Multi on this pool.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $1 (estimate) |
| Payout methods | crypto |
| Minimum payout | 0.00001 BTC via Lightning (other methods vary) |

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP required | No |
| VPS allowed | Yes |
| Devices per account | Not documented |
| Devices per IP | Not documented |

## Setup

1. Sign up at [Kryptex Pool (Ethereum Classic)](https://pool.kryptex.com/?ref=2444cca8).

    <small>Referral link: the CashPilot maintainer may earn a commission from it.</small>

2. Verify the email address on your Kryptex account. Kryptex's account-mining guide asks for a verified email before you mine to the account.
3. Set up a Linux amd64 CashPilotClub worker with an NVIDIA GPU that has at least 5 GB of memory, and the [NVIDIA Container Toolkit](../gpu.md).
4. Select **Kryptex Pool (Ethereum Classic)** in the **Mining** catalog. Enter the verified account email and a worker name. The worker name takes up to 32 Latin letters and digits, with no spaces, dashes or other characters. Use a different name for each machine.
5. Deploy. CashPilotClub grants one NVIDIA GPU and connects SRBMiner-Multi to `etc.kryptex.network:8033` over TLS with the `etchash` algorithm. The miner sends the login as `email/worker`. Check **Pool Workers** in your Kryptex account a few minutes after the miner starts.

<!-- Everything above is derived from services/mining/kryptex-etc.yml.
     Add anything a user genuinely needs a human to explain BELOW this line:
     captcha quirks, account gotchas, what the dashboard calls things. -->

## Before you start: GPU mining of ETC barely pays

Kryptex's own [ETC guide](https://pool.kryptex.com/en/articles/how-to-mine-etc-en) says ETC mining needs ASICs, and that mining it on graphics cards is useless because of the network's high difficulty.

Our estimate, from the network hashrate, block reward and ETC price on 2026-12-09: a card that does 60 MH/s earns about 0.004 ETC a day. That is about $0.02 a day, or about $0.57 in 30 days, before the 1% pool fee, the 0.65% miner fee and electricity. The card's electricity will usually cost more than that. Kryptex Ravencoin or Ergo use the same image and the same GPU; see [Kryptex Pool coins](../mining.md#kryptex-pool-coins).

## GPU memory

Ethash miners keep the whole DAG in GPU memory, and the DAG grows with every epoch. On 2026-12-09 it was 4,472 MB (epoch 431), so 4 GB cards can no longer mine ETC. Kryptex's [DAG calculator](https://pool.kryptex.com/etc/dag-size-calculator) puts the end of 5 GB cards at about 13 December 2028 and of 6 GB cards at about 12 February 2032. Use a card with 6 GB or more if you can.

## What is not tested yet

The entry is beta. CashPilotClub has not run it on its own machines yet. Kryptex's account-mining table lists ETC with the mining username (`krxXXXXXX`), and says that not every miner accepts an email as the login. The [Ergo](kryptex-ergo.md) entry uses the same email/worker login, but it has not been tested there either. If your worker does not appear under **Pool Workers** within a few minutes, check the miner's log on the dashboard. The login may be the cause.

The deployment uses the same SRBMiner-Multi image as the [SRBMiner-Multi](srbminer-multi.md) entry. The first start downloads the pinned SRBMiner-Multi release and checks its SHA-256. The worker needs outbound HTTPS to GitHub and its release asset host. Keep the cache volume to reuse the download. SRBMiner-Multi is closed source, and antivirus tools can flag mining executables.

CashPilotClub grants each GPU miner the worker's first NVIDIA GPU, so two GPU miners on one worker share that GPU. To mine two coins, run each on its own worker, or pick one coin.

If you rent the worker, check the host's mining policy. Some hosts, including Hetzner Cloud, prohibit mining.

## Fees and withdrawals

SRBMiner-Multi keeps 0.65% of hashing time on `etchash` as its miner fee. See the [SRBMiner-Multi 3.9.0 fee list](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md). Kryptex charges a separate 1% Ethereum Classic PPS+ pool fee. Its [CashPilot rating](https://geiserx.github.io/CashPilot/ratings/#kryptex-etc) records where Kryptex states it.

Kryptex converts the ETC you mine to Bitcoin and keeps it in your account. From **Request payment**, choose a payout method and confirm the request by email. Bitcoin Lightning takes 2% and starts at 0.00001 BTC. On-chain Bitcoin costs 0.00003 BTC and starts at 0.00025 BTC. Check the [Kryptex withdrawal limits and fees](https://www.kryptex.com/en/fees) for the method you choose.

Kryptex can suspend an account with no login or mining for six months, and delete it after one year. Withdraw what you want to keep before you stop mining.
