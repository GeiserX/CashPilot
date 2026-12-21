# Kryptex Pool (Monero)

Kryptex Pool lets you mine Monero (XMR) on your CPU with XMRig using your
Kryptex account email as the worker login. Rewards accrue in your Kryptex
account so you can cash out in BTC, USDT, or gift cards from $1.

!!! note "Default CPU option"
    [unMineable](unmineable.md) remains CashPilotClub's default CPU mining option:
    with CashPilotClub's referral code it charges a 0.75% platform fee (versus
    Kryptex Pool's 1% PPS+ fee) and pays directly to your wallet. Use Kryptex
    Pool (Monero) if you prefer Kryptex's account-balance withdrawals (BTC,
    USDT, or gift cards from $1) or already mine other coins on Kryptex.

## Set up XMRig on Kryptex Pool

1. [Create a Kryptex account](https://pool.kryptex.com/?ref=2444cca8) and verify your email.

    <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

2. Choose a Linux amd64 or arm64 CashPilotClub worker with at least 3 GiB of RAM
   available for the miner.
3. Open **Catalog**, select **Mining**, and add **Kryptex Pool (Monero)**.
4. Enter your verified **Kryptex account email** and a **Worker name** (use a
   distinct name for each machine).
5. Set **Max CPU threads (%)** (default `50`) and **RandomX mode** (default
   `auto`). CashPilotClub caps the container's thread count on both x86_64 and
   arm64.
6. Deploy. CashPilotClub runs its pinned XMRig image against
   `stratum+ssl://xmr.kryptex.network:8029` with `--user=<email>/<worker>`.
   Check **Pool Workers** in your Kryptex account after the miner connects and
   submits shares.

Check your electricity costs before mining. If you rent the worker, check your
hosting provider's mining policy first; providers such as Hetzner Cloud
prohibit cryptocurrency mining.

## Fees and withdrawals

- **Miner developer fee:** 1% (XMRig's upstream `--donate-level=1`, kept intact
  in CashPilotClub's signed release build — see
  [XMRig donate.h](https://github.com/xmrig/xmrig/blob/v6.27.0/src/donate.h)).
- **Pool fee:** Kryptex Pool charges 1% for PPS+ or SOLO Monero mining. Its [CashPilotClub rating](https://geiserx.github.io/CashPilot/ratings/#kryptex-xmr) records where Kryptex states it.
- **Withdrawals:** Direct XMR pool payouts start at 0.01 XMR. When mining with
  your Kryptex account email, rewards are credited to your Kryptex balance and
  can be withdrawn in BTC (from 0.00001 BTC via Lightning), USDT, or gift cards
  from $1. Check the
  [Kryptex withdrawal limits and fees](https://www.kryptex.com/en/fees) for the
  method you choose.
- **Inactivity rule:** Under
  [Kryptex's terms](https://www.kryptex.com/terms-and-conditions), inactive
  accounts can be suspended after six months and deleted after one year.
