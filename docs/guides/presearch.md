# Presearch

> **Category:** DePIN | **Status:** Dead
>
> **Website:** presearch.com (shut down July 2026, not linked)
>
> **Presearch shut down permanently in July 2026.** The company announced the closure on July 24, 2026 (effective July 28, 2026): the search platform and the node program are gone, backend infrastructure was decommissioned, and node operators were told to unstake and withdraw their PRE before the deadline. The `presearch/node` Docker image received its last update on July 21, 2026 and running it earns nothing. This page is kept for reference only — do not deploy.

> **What to run instead.** Presearch no longer pays. [Grass](https://app.grass.io/register?referralCode=kn8FNEPnUr2tMqE) ([guide](grass.md)) and [Titan Network](https://edge.titannet.info/signup?inviteCode=2GKKJ495) ([guide](titan.md)) are live DePIN apps in the catalog, and bandwidth-sharing apps such as [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) ([guide](honeygain.md)) and [EarnFM](https://earn.fm/ref/GEISYB91) ([guide](earnfm.md)) start in Docker. CashPilotClub (formerly CashPilot) is free and open source. It starts the Docker ones from one dashboard and reads the Grass, Honeygain and EarnFM balances into one history. Titan rewards show in Titan's own dashboard. On a new Docker install it fences the apps it starts off your home network. [Get CashPilotClub](https://cashpilot.club/) or see [every live service](index.md).
>
> <small>Referral links: the CashPilot maintainer may earn a commission from them.</small>

## Description

Presearch was a decentralized search engine where node operators ran Docker containers to process search queries and earned PRE tokens. It required staking a minimum of 4,000 PRE tokens to earn rewards.

## Earning Estimates

| Metric | Value |
|--------|-------|
| Monthly range | $0 - $30 (estimate) |
| Per | node |
| Minimum payout |  |
| Payout frequency | Daily |
| Payment methods | Crypto |

> Requires 4,000 PRE stake (~$100-200). Earnings depend on search query volume routed to your node. Fast internet and low latency prioritized.

## Requirements

| Requirement | Value |
|-------------|-------|
| Residential IP | No |
| Minimum bandwidth | None |
| GPU required | No |
| Minimum storage | None |
| Supported platforms | Docker, Linux |

## Historical reference

The node ran as the `presearch/node` Docker image (linux/amd64 + linux/arm64) with a single
`REGISTRATION_CODE` secret from the node dashboard, and required a 4,000 PRE stake. None of
this works anymore: registration, the dashboard and the node backend were all decommissioned
in the July 2026 shutdown, so there is nothing to sign up for and nothing to deploy.
