# Kryptex Pool (Quai)

Kryptex Pool pays Quai (QUAI) to your own Quai address. It does not convert
Quai to Bitcoin yet: Kryptex lists auto-convert for Quai as "coming soon", and
the pool refuses an account email as the login. So this entry needs a Quai
wallet, and no Kryptex account.

Kryptex counts a miner who opens its pool through the link below and then
mines to a wallet address as a referral, with no account or worker name. If
you also mine a coin that Kryptex converts to Bitcoin, create the Kryptex
account for that coin from the same link. Open
[Kryptex Pool](https://pool.kryptex.com/?ref=2444cca8) once before you start mining.

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Set up SRBMiner-Multi

1. Create a Quai wallet, for example [Pelagus Wallet](https://www.pelaguswallet.io/),
   and select an account on shard Cyprus-1. Kryptex pays only to Cyprus-1
   addresses. If your account is on another shard, create a Cyprus-1 account
   first. A Cyprus-1 Quai address starts with 0x00, then a digit from 0 to 7.
   See [How to create a Quai wallet](https://pool.kryptex.com/en/articles/quai-wallet-en).
   CashPilotClub checks only the address format and shard. Copy the address from
   your Quai wallet (Pelagus or Koala) on Quai mainnet; an Ethereum address can
   look the same and would lose the payouts. Never enter a seed phrase or a
   private key in CashPilotClub.
2. Set up a Linux amd64 CashPilotClub worker with an NVIDIA GPU and
   [NVIDIA Container Toolkit](../gpu.md). Check that your card mines Quai
   in the [Kryptex hashrate database](https://pool.kryptex.com/device/gpu?coin=QUAI).
3. Select **Kryptex Pool (Quai)** in the **Mining** catalog. Enter your Quai
   address and a worker name. Use a different name for each machine.
4. Deploy. CashPilotClub grants one NVIDIA GPU and connects SRBMiner-Multi to
   `quai-kawpow.kryptex.network:8043` over TLS with the `kawpow` algorithm.
   The miner sends the username as `address/worker`. Look up your address on
   the Quai page in Kryptex Pool after the miner starts.

This entry uses the same SRBMiner-Multi image as the
[SRBMiner-Multi](srbminer-multi.md) entry. The first start downloads the
pinned SRBMiner-Multi release and checks its SHA-256. The worker needs
outbound HTTPS to GitHub and its release asset host. Keep the cache volume to
reuse the download. SRBMiner-Multi is closed source, and antivirus tools can
flag mining executables.

CashPilotClub grants each GPU miner the worker's first NVIDIA GPU, so two GPU
miners on one worker share that GPU. To mine two coins, run each on its own
worker, or pick one coin. See [Kryptex Pool coins](../mining.md#kryptex-pool-coins)
for the fees of every coin. We have not measured net earnings for any of them.

Check your electricity costs before mining. If you rent the worker, check the
host's mining policy.

## Fees and payouts

SRBMiner-Multi keeps 0.85% of hashing time on `kawpow` as its miner fee. See
the [SRBMiner-Multi 3.9.0 fee list](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md).
Kryptex lists a separate 1% Quai PROP pool fee. Its [CashPilotClub rating](https://geiserx.github.io/CashPilot/ratings/#kryptex-quai) records where Kryptex states it.

Kryptex pays your address once your balance reaches 100 QUAI. Quai blocks take
about two weeks to confirm, and the pool pays only confirmed coins, so the
first payout comes at least two weeks after you start.
