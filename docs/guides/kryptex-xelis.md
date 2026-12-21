# Kryptex Pool (Xelis)

Kryptex Pool converts Xelis (XEL) rewards to Bitcoin. It credits the BTC to
your Kryptex account and holds it until you request a withdrawal.

## Set up SRBMiner-Multi

1. [Create a Kryptex account](https://pool.kryptex.com/?ref=2444cca8) and verify your email.

    <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

2. Set up a Linux amd64 CashPilotClub worker with an NVIDIA GPU and
   [NVIDIA Container Toolkit](../gpu.md). Check that your card mines Xelis
   in the [Kryptex hashrate database](https://pool.kryptex.com/device/gpu?coin=XEL).
3. Select **Kryptex Pool (Xelis)** in the **Mining** catalog. Enter the
   verified account email and a worker name. Use a different name for each
   machine.
4. Deploy. CashPilotClub grants one NVIDIA GPU and connects SRBMiner-Multi to
   `xel.kryptex.network:8019` over TLS with the `xelishashv3` algorithm. The miner sends the username
   as `email/worker`. Check **Pool Workers** in your Kryptex account after the
   miner starts.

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

## Fees and withdrawals

SRBMiner-Multi keeps 1.5% of hashing time on `xelishashv3` as its miner fee. See
the [SRBMiner-Multi 3.9.0 fee list](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md).
Kryptex lists a separate 1% Xelis PROP pool fee. Its [CashPilotClub rating](https://geiserx.github.io/CashPilot/ratings/#kryptex-xelis) records where Kryptex states it.

Check your earned balance in Kryptex. From **Request payment**, choose a payout
method and then confirm the request by email. Bitcoin Lightning starts at
0.00001 BTC and Volet starts at $1. Check the [Kryptex withdrawal limits and fees](https://www.kryptex.com/en/fees)
for the method you choose.
