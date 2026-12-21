# Kryptex Pool (Quantus)

Kryptex Pool converts Quantus (QTC) rewards to Bitcoin. It credits the BTC to
your Kryptex account and holds it until you request a withdrawal.

## Set up KRig

1. [Create a Kryptex account](https://pool.kryptex.com/?ref=2444cca8) and verify your email.

    <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

2. Set up a Linux amd64 CashPilotClub worker with an NVIDIA GPU and
   [NVIDIA Container Toolkit](../gpu.md). KRig 1.8.2 mines Quantus on NVIDIA
   Pascal (GTX 1000) and on Turing (GTX 1600, RTX 2000) and newer cards.
   Volta cards (V100, TITAN V) do not work. KRig can also mine Quantus on AMD
   and Intel Arc GPUs, but this entry uses NVIDIA only. See the
   [KRig 1.8.2 GPU list](https://github.com/kryptex/krig-miner/blob/v1.8.2/GPUs.md).
3. Select **Kryptex Pool (Quantus)** in the **Mining** catalog. Enter the
   verified account email and a worker name. Use a different name for each
   machine.
4. Deploy. CashPilotClub grants one NVIDIA GPU and connects KRig to
   `qtc.kryptex.network:8049` over TLS. KRig sends the username as
   `email/worker`. Check **Pool Workers** in your Kryptex account after the
   miner starts.

This entry uses the same KRig image as
[Kryptex Pool (Pearl)](kryptex-pearl.md). The first start downloads the pinned
KRig release and checks its SHA-256. The worker needs outbound HTTPS to GitHub
and its release asset host. Keep the cache volume to reuse the download.
Antivirus tools can flag mining executables. Check the version and source in
the [pinned KRig release](https://github.com/kryptex/krig-miner/releases/tag/v1.8.2).

CashPilotClub grants each GPU miner the worker's first NVIDIA GPU, so two GPU
miners on one worker share that GPU. To mine Pearl and Quantus, run each on its
own worker, or pick one coin. Quantus is a new coin, and its price and difficulty change fast.
Compare the two coins for your GPU in the
[Kryptex hashrate database](https://pool.kryptex.com/device/gpu?coin=QTC)
before you choose.

Check your electricity costs before mining. If you rent the worker, check the
host's mining policy.

## Fees and withdrawals

KRig has a 0% miner fee on Kryptex Pool. Kryptex lists a separate 3% Quantus
PROP pool fee. Its [CashPilotClub rating](https://geiserx.github.io/CashPilot/ratings/#kryptex-quantus) records where Kryptex states it.

Check your earned balance in Kryptex. From **Request payment**, choose a payout
method and then confirm the request by email. Bitcoin Lightning starts at
0.00001 BTC and Volet starts at $1. Check the [Kryptex withdrawal limits and fees](https://www.kryptex.com/en/fees)
for the method you choose.
