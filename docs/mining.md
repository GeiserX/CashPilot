# Mining

Use the catalog's **Mining** section to deploy [XMRig](guides/xmrig.md) or [unMineable](guides/unmineable.md) on your own CPU, deploy [SRBMiner-Multi](guides/srbminer-multi.md) or one of the [Kryptex Pool coins](#kryptex-pool-coins) on an NVIDIA GPU, or track a pool you already use. To track a pool, give CashPilotClub your public payout address. CashPilotClub reads the unpaid balance the pool holds for you.

| Pool | Coin | Guide |
|---|---|---|
| OCEAN | Bitcoin | [OCEAN](guides/ocean.md) |
| SupportXMR | Monero | [SupportXMR](guides/supportxmr.md) |
| HeroMiners Kaspa | Kaspa | [HeroMiners Kaspa](guides/herominers-kas.md) |
| HeroMiners Pearl | Pearl | [HeroMiners Pearl](guides/herominers-prl.md) |
| HeroMiners Quantus | Quantus | [HeroMiners Quantus](guides/herominers-quantus.md) |
| 2Miners ETC | Ethereum Classic | [2Miners ETC](guides/2miners-etc.md) |
| unMineable | The coin you choose | [unMineable](guides/unmineable.md) |

## Kryptex Pool coins

CashPilotClub runs XMRig for Monero and Tari RandomX on a CPU. It runs SRBMiner-Multi or KRig for the other Docker entries. Set up Conflux, Nexa, and Tari Cuckaroo29 on your own GPU with lolMiner. The miner fee is the developer’s share of hashing time. Kryptex charges a separate pool fee.

| Coin | Miner | Miner fee | Kryptex pool fee | Paid as | Guide |
|---|---|---|---|---|---|
| Conflux (CFX) | lolMiner | 2% | 1% PPS+ | BTC on your Kryptex account | [Conflux](guides/kryptex-conflux.md) |
| Ergo (ERG) | SRBMiner-Multi | 1% | 1% PPS+ | BTC on your Kryptex account | [Ergo](guides/kryptex-ergo.md) |
| Ethereum Classic (ETC) | SRBMiner-Multi | 0.65% | 1% PPS+ | BTC on your Kryptex account | [Ethereum Classic](guides/kryptex-etc.md) |
| Monero (XMR) | XMRig | 1% | 1% PPS+ | BTC on your Kryptex account | [Monero](guides/kryptex-xmr.md) |
| Nexa (NEXA) | lolMiner | 2% | 3% PPS+ | BTC on your Kryptex account | [Nexa](guides/kryptex-nexa.md) |
| Pearl (PRL) | KRig | 0% | 3% PPS+ | BTC on your Kryptex account | [Pearl](guides/kryptex-pearl.md) |
| Quai (QUAI) | SRBMiner-Multi | 0.85% | 1% PROP | QUAI to your own wallet | [Quai](guides/kryptex-quai.md) |
| Quantus (QTC) | KRig | 0% | 3% PROP | BTC on your Kryptex account | [Quantus](guides/kryptex-quantus.md) |
| Ravencoin (RVN) | SRBMiner-Multi | 0.85% | 1% PPS+ | BTC on your Kryptex account | [Ravencoin](guides/kryptex-ravencoin.md) |
| Tari Cuckaroo29 (XTM) | lolMiner | 2% | 2% PROP | BTC on your Kryptex account | [Tari Cuckaroo29](guides/kryptex-tari-cuckaroo29.md) |
| Tari RandomX (XTM) | XMRig | 1% | 2% PROP | BTC on your Kryptex account | [Tari RandomX](guides/kryptex-tari-randomx.md) |
| Xelis (XEL) | SRBMiner-Multi | 1.5% | 1% PROP | BTC on your Kryptex account | [Xelis](guides/kryptex-xelis.md) |

We have not measured net earnings for any of these coins yet, so this table
ranks nothing. It is in alphabetical order. What a coin earns depends on your
GPU, the coin's price and difficulty, both fees and your power price. Look up
your card in the [Kryptex hashrate database](https://pool.kryptex.com/device/gpu)
before you choose.

## Accrued is not received

A pool keeps the coins your hashrate earns until they pass its payout threshold. That **unpaid balance** is money the pool owes you. It is not in your wallet yet, and a pool that closes or changes its rules may never pay it.

CashPilotClub keeps the two apart:

- The **balance** of a pool is its unpaid balance: the same "waiting" figure every provider's balance is. The catalog marks each pool entry with `collector.accrual: pool`, which says its balance is accrued, not received.
- When the pool pays you, the unpaid balance drops. The dashboard asks you to confirm that drop as a **payout**. Only a confirmed payout counts as received, in the lifetime total and on the Payouts page.
- The cash-out reminder skips pools that pay automatically. Some pools also let you request an early payout. See the pool's guide for the terms.

## No keys, ever

A pool is tracked by its **public payout address**. It is the same address anyone can look up on the pool's stats page, and it unlocks no funds. CashPilotClub stores it in plain text so Settings can show it back to you.

CashPilotClub never asks for a private key, a seed phrase or an exchange login, and it never signs or moves funds. See [What we will not build](roadmap.md#g-what-we-will-not-build).

## Fees

A pool keeps a fee from what your hashrate earns. Each guide states the pool's fee from the pool's own pages. The balance CashPilotClub reads is already net of that fee.

## What is not tracked yet

- **Solo pools** (CKPool solo, Public Pool). They hold no balance: you are paid only when your own miner finds a block. A balance read from them would always be 0, so CashPilotClub does not invent one.
- **P2Pool.** It pays each share straight into your wallet when a block is found, so nothing accrues at the pool. Tracking it needs a "received" reading of the wallet, which CashPilotClub does not have yet.
- **Lightning payouts.** A pool that pays you over Lightning sends small amounts CashPilotClub cannot see. It sees on-chain payouts only.
- **Pools that need an API key** (NiceHash, Braiins Pool). They come later.
