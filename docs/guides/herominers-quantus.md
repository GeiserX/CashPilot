# HeroMiners Quantus

> **Category:** Mining | **Status:** Beta
>
> **Website:** [HeroMiners Quantus](https://quantus.herominers.com/)

HeroMiners pools work from Quantus miners and pays them in QTC. CashPilotClub reads
the unpaid balance for your public payout address. You run the miner yourself.

## Pool terms

| | |
|---|---|
| Pool fee | 1% (PROP), and 1% for solo mining |
| Minimum payout threshold | 0.11 QTC, adjustable on the pool site |
| Payout schedule | HeroMiners checks for eligible payouts every hour |
| Account | The pool uses your Quantus address in place of an account |

See the [pool dashboard](https://quantus.herominers.com/) for current terms and
mining servers.

## Setup

1. Pick your miner and the nearest server on the pool's
   [How to Mine page](https://quantus.herominers.com/how-to-mine-quantus-qtc/).
   Use your public Quantus payout address as your miner's username.
2. In CashPilotClub, open **Settings**, then **Earnings collection**, and select
   **HeroMiners Quantus**. You can also get there from **Add your payout address**
   in the setup wizard.
3. Paste your public address into **Address**. A Quantus address starts with
   `qz` and has 49 characters. Leave out any worker name.
4. Click **Save HeroMiners Quantus**. Click **Collect now** to read the balance
   immediately, or wait for the next hourly run.

CashPilotClub stores this address in plain text. Anyone with the address can look
up its mining activity on the pool's site.

## Balances and payouts

The **Balance** is the QTC the pool still holds for you. The **Payouts** page
shows the destination address. When CashPilotClub sees a balance drop of at least
0.11 QTC, it can ask you to confirm a payout. Check your wallet for the amount you
received. A pool credit between readings can make the drop smaller than the
payout. See [Mining](../mining.md).

HeroMiners can also pay Quantus miners in BTC or XMR. This entry reads Quantus
addresses only, so it cannot track those payouts.

## Troubleshooting

- If HeroMiners has no record of the address, check it against your miner's
  username. If you have just started mining, wait for your first shares.
- If HeroMiners rejects the address, copy the full mainnet address from your
  wallet. Check that it starts with `qz`.
- If CashPilotClub reports an old share, check that your miner is running and
  sending shares to HeroMiners. CashPilotClub still shows the pool balance.
