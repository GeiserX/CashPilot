# Livepeer Open Pool (Guide Only)

> **Status:** Guide only — **not** a deployed CashPilotClub catalog service
>
> **Website:** [open-pool.com/connect](https://open-pool.com/connect)

## Overview

Livepeer Open Pool lets GPU owners contribute NVIDIA video transcoding and AI
compute capacity to a pooled Livepeer orchestrator and earn **ETH on
Arbitrum**. It supports **Linux x86-64 with NVIDIA GPUs only** and does not
have a referral programme.

## Why CashPilotClub does not deploy it { #why-cashpilot-does-not-deploy-it }

CashPilotClub intentionally omits Livepeer Open Pool from the deployable Docker
catalog because its architecture directly conflicts with CashPilotClub's security
baseline:

- **Direct Docker socket mount:** The Open Pool agent mounts
  `/var/run/docker.sock` directly into its container. With the shipped Compose
  files, CashPilotClub's worker reaches Docker through a restricted socket proxy.
  [Direct-socket installs such as Unraid](../app-stores.md) give the worker
  root access to the host. CashPilotClub keeps the socket out of managed earners
  in both setups.
- **Remote Compose execution:** The agent pulls and executes Docker Compose
  definitions signed by the pool operator. Allowing an external pool operator
  to orchestrate arbitrary containers on the host bypasses CashPilotClub's
  capability drops and LAN fence. CashPilotClub Desktop pins service images by
  digest. In the web app, pinning depends on the catalog or the image you
  configure under Advanced.
- **Operator-gated membership:** Each worker must be approved by the pool
  operator, and the pool's own terms note that the operator can ban a member
  for any reason.

## If you still want to run it

If you have a **dedicated Linux x86-64 NVIDIA host** that you are comfortable
isolating from your home network and from CashPilotClub's managed worker:

1. Use a separate machine or VM with no access to your LAN, personal files, or
   CashPilotClub secrets.
2. Review the current requirements, payout terms, and operator rules at
   [open-pool.com/connect](https://open-pool.com/connect).
3. Request operator approval and follow the pool's official setup instructions
   directly on that isolated host.
4. Keep your Arbitrum payout wallet separate from any hot keys on the worker.

## Sources

- Livepeer Open Pool onboarding:
  [open-pool.com/connect](https://open-pool.com/connect)
- CashPilotClub security defaults:
  [Security defaults](../security-defaults.md)
