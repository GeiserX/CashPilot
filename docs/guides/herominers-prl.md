# HeroMiners Pearl

> **Category:** Mining | **Status:** Beta
>
> **Website:** [HeroMiners Pearl](https://pearl.herominers.com/)

HeroMiners pools work from Pearl miners and pays them in PRL. CashPilotClub reads
the unpaid balance for your public payout address. Run the miner yourself, or
let CashPilotClub deploy [SRBMiner-Multi](srbminer-multi.md), which mines Pearl on
this pool by default.

## Pool terms

| | |
|---|---|
| Pool fee | 1% (PPS+), and 1% for solo mining |
| Minimum payout threshold | 1 PRL, adjustable on the pool site |
| Payout schedule | HeroMiners checks for eligible payouts every hour |
| Account | The pool uses your Pearl address in place of an account |

See the [pool dashboard](https://pearl.herominers.com/) for current terms and
mining servers.

## Setup

1. Pick your miner and the nearest server on the pool's
   [How to Mine page](https://pearl.herominers.com/how-to-mine-pearl-prl/).
   Use your public Pearl payout address as your miner's username.
2. In CashPilotClub, open **Settings**, then **Earnings collection**, and select
   **HeroMiners Pearl**. You can also get there from **Add your payout address**
   in the setup wizard.
3. Paste your public address into **Address**. A Pearl address starts with
   `prl1` and has 63 characters. Leave out any worker name.
4. Click **Save HeroMiners Pearl**. Click **Collect now** to read the balance
   immediately, or wait for the next hourly run.

CashPilotClub stores this address in plain text. Anyone with the address can look
up its mining activity on the pool's site.

## Balances and payouts

The **Balance** is the PRL the pool still holds for you. The **Payouts** page
shows the destination address. When CashPilotClub sees a balance drop of at least
1 PRL, it can ask you to confirm a payout. Check your wallet for the amount you
received. A pool credit between readings can make the drop smaller than the
payout. See [Mining](../mining.md).

HeroMiners can also pay Pearl miners in BTC or XMR. This entry reads Pearl
addresses only, so it cannot track those payouts.

## Troubleshooting

- If HeroMiners has no record of the address, check it against your miner's
  username. If you have just started mining, wait for your first shares.
- If HeroMiners rejects the address, copy the full mainnet address from your
  wallet. Check that it starts with `prl1`.
- If CashPilotClub reports an old share, check that your miner is running and
  sending shares to HeroMiners. CashPilotClub still shows the pool balance.
