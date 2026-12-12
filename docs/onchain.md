# On-chain payout balances

Open **Payouts** to see the balance at a public payout address. Bitcoin uses
[mempool.space](https://mempool.space/docs/api/rest) and Kaspa uses
[api.kaspa.org](https://api.kaspa.org/docs). Ethereum, Polygon and Solana use
public RPC nodes. CashPilotClub can read these addresses without a key.

| What you see | What it means |
|---|---|
| An amount | The explorer reported a balance. A reported zero appears as zero. Hover over the amount to see the source. |
| Pending | On Bitcoin, the explorer sees an unconfirmed change. A plus means funds are incoming. A minus means funds are being spent. The confirmed amount is shown separately. |
| Could not check | The explorer failed to respond or sent data CashPilotClub could not read. |
| Address not valid | The address failed a format check. CashPilotClub skipped the request. |
| Private chain | Reading a Monero balance needs your private view key. Check the balance in your wallet. CashPilotClub never asks you for this key. |
| A dash | There is no address or reader for this row, or the lookup is off. When a setting turns the lookup off, hover over the dash to see which one. |

Kaspa's public endpoint reports one balance. It supplies no separate pending
amount.

The on-chain column shows the balance at the address right now. It can include
transfers from other sources. The pool's unpaid balance shows what the pool
still holds for you. An OCEAN payout over Lightning does not appear in the
on-chain balance. The balance also cannot tell you which transfers came from
your pool.

## What arrived at the address

Under the balance, each row also says whether anything has ever arrived at the
address. A low balance proves nothing: it is what moving your money looks like.
So CashPilotClub reads incoming transfers instead. This describes the address.
Only in one case does the page go further and say a payout looks overdue (see
below).

| What you see | What it means |
|---|---|
| Transfers have arrived | At least one transfer of value reached the address. It does not show who sent it or what it is worth. |
| Nothing received yet | The explorer listed the address's whole history and nothing ever came in. That is normal before a service reaches your payout threshold, or for a service that pays only when you ask. |
| Receipts not checked | The explorer failed, the history is longer than one page, a payment is still unconfirmed, or no explorer can answer for this chain. Hover to see why. |

Bitcoin answers without a key. Ethereum and Polygon need your own
[Etherscan API key](https://etherscan.io/apis) in `CASHPILOT_ETHERSCAN_API_KEY`,
because public RPC nodes cannot list transfers. CashPilotClub ships no shared key.
Etherscan then sees which addresses you check, linked to your account.

On Ethereum and Polygon, CashPilotClub reads every list Etherscan keeps for the
address: token transfers (ERC-20, ERC-721 and ERC-1155), plain and internal
transactions, block rewards and, on Ethereum, uncle rewards and validator
withdrawals. A transfer from the address to itself does not count. One credit
no explorer lists: a token contract may give tokens to an address while the
contract is being created, without a transfer record. No service pays that way.

Kaspa shows only "Transfers have arrived", when the address holds a balance:
its public explorer cannot be trusted to list an address's full history.
Solana stays unchecked: a token payout lands in a separate token account that
the address's own history does not list.

An empty `CASHPILOT_ONCHAIN_URL_<CHAIN>` turns off this check for that chain
too.

### When a payout looks overdue

A row can also say **payout looks overdue**. CashPilotClub shows this only when all
four of these are true:

- The service pays by itself once your balance passes a minimum, and you cannot
  change that minimum. Today only OCEAN is such a service. A pool where you pick
  your own threshold never shows this warning: its balance can stay above the
  catalog's minimum while nothing is due.
- Nothing has ever arrived at the payout address, and the explorer listed its
  whole history.
- The qualifying readings span at least 7 UTC calendar days, measured from
  the first reading's date to the newest reading's date. The lowest balance
  CashPilotClub read on each date was above that minimum. That takes at least
  8 consecutive daily readings. A day exactly on the minimum does not
  count. The newest reading must be from today or yesterday.
- The balance grew during those days. A balance that only stays where it is
  shows no new earnings, so CashPilotClub cannot tell whether a payout is due.

CashPilotClub counts back from the newest reading. A day with no reading, a reading
for another address, a reading in another currency, or a drop in the balance
ends the count, and nothing before that point matters. The balance only grows
until money leaves, so after a drop the week starts again. Only this server's own readings count:
balances imported from workers do not. Readings from before CashPilotClub recorded
the address and the day's lowest balance do not count either, so the warning
can appear only after a week of new readings. The same holds after you run an
older CashPilotClub on the same data and then upgrade again: the older version does
not keep these records, so CashPilotClub forgets them and starts the week again.

Just before it shows the warning, CashPilotClub asks the explorer again and skips
its cache. A payout that arrived a few minutes ago removes the warning at once,
and the row shows that newer answer. If a new reading lands while the explorer
answers, CashPilotClub drops the warning until the next check. If the page cannot
refresh the receipts, it takes any warning down until a check succeeds.

The warning does not apply if you have a custom payout agreement with the
service, or if it pays you over Lightning: the explorer sees neither. Otherwise
it means a payout looks due and has not arrived. Check the service's dashboard.

## Choose where the lookup goes

Each lookup shares your public payout address and the UI server's IP with the
explorer. The explorer can link addresses you check from the same IP.

Set the base URL in the UI container's environment if you run your own node.
Leave the variable unset to use the default. Set it to an empty value to turn
off the lookup for that chain.

For example, a Compose override for the UI service could contain:

```yaml
services:
  cashpilot-ui:
    environment:
      CASHPILOT_ONCHAIN_URL_BITCOIN: "http://mempool.local:3006/api"
      CASHPILOT_ONCHAIN_URL_KASPA: ""
```

Use the Esplora or Kaspa API base URL when configuring Bitcoin or Kaspa.
The Bitcoin endpoint also gives the network difficulty and block rewards for the
[expected earnings](fleet.md#running-costs) of a Bitcoin pool. That read needs a
mempool backend (its `/v1/mining` API); a plain Esplora server answers only the
balance lookup, and the pool's row then shows no expected amount.
For Ethereum, Polygon and Solana, set the corresponding variables
`CASHPILOT_ONCHAIN_URL_ETHEREUM`, `CASHPILOT_ONCHAIN_URL_POLYGON` or
`CASHPILOT_ONCHAIN_URL_SOLANA` to a node's RPC URL. Use an HTTP or HTTPS URL
without credentials, a query string or a fragment. Apply the change by
recreating the UI container with the new environment.
