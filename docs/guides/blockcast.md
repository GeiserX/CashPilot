# Blockcast (BEACON)

> **Category:** DePIN | **Status:** Beta (self-managed, BEACON only)
>
> **Website:** [app.blockcast.network](https://app.blockcast.network/?referral-code=GQ5pYd)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

Blockcast BEACON is an outbound-only telemetry and reachability node for the
Blockcast broadcast CDN network. It currently earns **points only** — Blockcast
has not launched a token and its documentation notes that earning and tracking
rewards are still coming soon.

!!! warning "BEACON only — never enable RELAY"
    CashPilotClub covers **BEACON only**. Never enable Blockcast's **RELAY** mode
    (`docker-compose.relay.yml`) on a home network: RELAY requires a stake and
    inbound ports `53`, `80`, `443`, and `2268` on your public IP, which breaks
    CashPilotClub's LAN-fence isolation model.

## Why CashPilotClub does not deploy it directly

Blockcast's official
[beacon-docker-compose](https://github.com/Blockcast/beacon-docker-compose)
stack runs `blockcastd` (`blockcast/cdn_gateway_go`) as root (`0:0`) with
`/var/run/docker.sock` mounted so its `compose_manager` can dynamically spawn
`beacond` and `control-proxy`. CashPilotClub never mounts the host Docker socket
into an earner container and never runs root earner orchestrators.

If you want to run Blockcast BEACON, run it yourself on a dedicated, isolated
Linux host or VM behind your LAN fence — without enabling the relay compose
file.

## Requirements

| Requirement | Value |
|-------------|-------|
| Mode | BEACON only (outbound-only, no inbound ports) |
| Residential IP | Recommended |
| VPS allowed | Not recommended |
| GPU required | No |
| Supported platforms | Docker on Linux (`amd64`; ARM support not guaranteed on all tags) |

## Setup Instructions (Self-Managed)

1. On a dedicated, network-isolated Linux host, clone
   [Blockcast/beacon-docker-compose](https://github.com/Blockcast/beacon-docker-compose).
2. Inspect `docker-compose.yml` and confirm you are running **only** the core
   BEACON stack (do **not** pass `-f docker-compose.relay.yml`).
3. Pull and start the core service:

   ```bash
   docker compose pull
   docker compose up -d
   ```

4. Retrieve your node's Hardware ID and Challenge Key:

   ```bash
   docker compose exec -u blockcast blockcastd blockcastd init
   ```

5. Open [app.blockcast.network](https://app.blockcast.network/?referral-code=GQ5pYd) in your browser
   and register the node with the Hardware ID and Challenge Key. The
   registration page asks for your browser's location, and Blockcast's docs
   say you must allow it. Blockcast receives that location.
6. Keep the node online. Blockcast notes that rewards begin accruing after 24
   hours of uptime.

## Disclosure and Referrals

- **Third-party traffic:** No in BEACON-only mode (outbound-only telemetry and
  reachability checks). Do not enable RELAY mode.
- **Referral programme:** The Blockcast sign-up form accepts a referral code,
  and CashPilotClub's sign-up link carries one. Blockcast publishes no referral
  bonus, and the programme terms are unverified.

## Sources

- Official BEACON compose repo:
  [github.com/Blockcast/beacon-docker-compose](https://github.com/Blockcast/beacon-docker-compose)
- Blockcast dashboard: [app.blockcast.network](https://app.blockcast.network/?referral-code=GQ5pYd)
