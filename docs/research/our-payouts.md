# Our own payouts

We use our payout and support records as first-hand evidence for the [provider ratings](../ratings.md).

Dates are in UTC. We confirm receipt from a PayPal payment notice or an on-chain transfer to a wallet we control.

| Provider | Method | Requested | Confirmed receipt | Time or outcome |
|---|---|---|---|---|
| EarnApp | PayPal, auto-redeem | 2026-10-29 | 2026-10-29 | Same day. The amount received was slightly lower than the amount redeemed. |
| EarnApp | PayPal, auto-redeem | 2026-11-27 | 2026-11-29 | About 2 days |
| Honeygain | PayPal through Tipalti | 2026-10-29 | 2026-10-30 | About 1 day, including the one-time Tipalti sign-up |
| Honeygain | PayPal through Tipalti | 2026-12-01 | 2026-12-02 | About 1 day |
| Honeygain | PayPal through Tipalti | 2026-12-14 | 2026-12-15 | About 1 day |
| PacketStream | PayPal | 2026-10-30 | 2026-10-30 | About 15 hours |
| Pawns.app (IPRoyal) | PayPal through Tremendous | 2026-10-30 | — | Pawns deactivated the account 7 hours after the request. |
| Pawns.app (IPRoyal) | PayPal through Tremendous | 2026-11-27 | 2026-11-28 | About 20 hours |
| Repocket | USDT on Polygon | 2026-10-29 | 2026-11-10 | About 12 days |
| Traffmonetizer | USDT on Arbitrum | 2026-10-30 | 2026-11-01 | About 2.5 days |
| Bytelixir | USDC on Polygon | 2026-11-24 | 2026-11-24 | About 4 minutes |
| ProxyBase | USDC on Polygon | 2026-10-29 | — | The dashboard marked the withdrawal complete. Receipt is unverified. |
| MystNodes (Mysterium) | MYST, automatic settlement | — | — | Nodes settle by themselves to a wallet we own. One of our nodes settled eight times between 2026-09-28 and 2026-11-26, with no failed settlement. |

## Pawns.app account deactivation

On 2026-10-30 we requested a PayPal payout. Seven hours later Pawns.app sent an account deactivation notice that cited a compliance review, and the payout was not made. We appealed the same day and wrote again on 2026-11-24 and 2026-11-25. Pawns.app answered on 2026-11-27, said the account had been disabled by mistake and re-enabled it. A new payout request that day arrived in PayPal the next day.

The second payout covered the full balance. Support first answered after our third message, four weeks after the original request.

## Honeygain account suspension

On 2026-12-22 Honeygain blocked our account without warning. From about 04:24 its API refused all of our devices, and we stopped the containers that evening. We received no email with a reason. We appealed the same day and asked for a human review.

An answer arrived in less than a minute, so we read it as automated. It said that suspensions are issued automatically and that credits earned before a suspension are removed. It also said that Honeygain's guidance does not guarantee a human review. It did not say which rule we broke, but it said that devices sharing an IP address could be relevant.

What happened after that first answer:

- **2026-12-24:** we asked again for a person to review the case.
- **2026-12-25:** support said it had forwarded the appeal to its fraud team. The same day we sent a correction to our own account of events: our logs showed one more "Network Overused" message, on 2026-12-19.
- **2026-12-29:** support wrote that it had no update from that team yet. It gave no reason and no date.
- **2026-12-31:** we sent Honeygain a formal request under the GDPR. Under Article 15 we asked for a copy of our data, including the logs behind the suspension and the balance records. Under Article 22(3) we asked for a human review and the specific reason for the block. The GDPR gives Honeygain one month to answer, counted from the day it receives the request.

On 2026-12-31 we still had no decision on the appeal.

Our setup was not free of faults:

- Honeygain allows one active device per IP address. When one of our lines failed over to another, two of our devices could share an address for a few minutes. Our logs show Honeygain's "Network Overused" message on six days between 2026-11-29 and 2026-12-19. Honeygain's page about [that message](https://support.honeygain.com/hc/en-us/articles/30688404694428-Error-Network-overused) says nothing is wrong with the account. Its page on [avoiding suspension](https://support.honeygain.com/hc/en-us/articles/30688524338332-How-can-I-ensure-that-my-account-will-not-be-suspended) says several apps on one IP address may lead to one.
- CashPilotClub read our balance and referral totals about once an hour. We told Honeygain so and asked if that was a problem. The answer said it could not tell.

We do not know what caused the suspension. The last balance that CashPilotClub recorded, about 40 minutes before the block, was just over $10. That is below the $20 minimum, so no payout was pending. We have not received that balance, and Honeygain's answer says such credits are removed.

## Repocket payout methods

Repocket refused a separate payout request through Tremendous and directed us to support.

## Support tickets

| Provider | Opened | First answer | Time taken |
|---|---|---|---|
| PacketStream | 2026-03-25 | 2026-03-25 | About 5 hours |
| EarnApp | 2026-10-15 | 2026-10-23 | 8 days |
| Pawns.app (IPRoyal) | 2026-10-30 | 2026-11-27 | 4 weeks, after our third message |
| Kryptex | 2026-11-27 | 2026-11-27 | About 5 hours |
| Honeygain | 2026-12-22 | 2026-12-22 | Less than a minute, apparently automated. Support wrote again on 2026-12-25 and 2026-12-29, without a decision. |
