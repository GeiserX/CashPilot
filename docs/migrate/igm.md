# Moving from income-generator (IGM)

This guide explains how to move your earning services from [income-generator (IGM)](https://github.com/XternA/income-generator) to CashPilotClub by hand.

> **Guide only (no automated importer):** CashPilotClub does not ship a code importer for IGM's config or vault files, out of respect for IGM's license terms. Moving takes only a few minutes by copying your provider credentials into CashPilotClub directly.

## Before you start

You need a running CashPilotClub install with an owner account and at least one CashPilotClub worker on the machine where IGM runs now, or on a new machine.

Stop IGM before deploying the same services in CashPilotClub on the same IP address. Running two copies of a bandwidth-sharing app behind one connection earns no more than one, and reusing the same EarnApp or ProxyRack device UUID across two active containers causes conflicts.

1. Stop all running IGM containers and disable any IGM systemd service or cron job on the host.
2. Confirm no earner containers are still running (`docker ps`).

## Moving your services

Open the CashPilotClub web UI, go to **Catalog**, and add each service you want to keep running. Copy your existing account credentials (emails, API keys, tokens, or device UUIDs) from your provider dashboards or your existing notes:

| Provider | What to carry over | Notes |
|---|---|---|
| EarnApp | Device UUID (`sdk-node-...`) | Reusing your existing UUID keeps the device linked to your EarnApp dashboard. |
| Honeygain | Account email and password | CashPilotClub also uses these for earnings tracking if you add them under **Settings → Earnings collection**. |
| IPRoyal Pawns | Account email and password | Same login works for deployment and earnings collection. |
| Earn.fm | UUID API key | Open **Account Settings** in your Earn.fm dashboard. |
| Traffmonetizer | Application token | Found in the Traffmonetizer dashboard. |
| PacketStream | CID | Found in the PacketStream dashboard. |
| Repocket | Account email and API key | Found in the Repocket dashboard. |
| ProxyRack | API key and device UUID | Reusing the device UUID avoids re-registering the device. |
| ProxyLite | User ID | Found in the ProxyLite dashboard. |
| URnetwork | Account email and password | CashPilotClub signs in directly rather than using a pre-extracted session token. |
| MystNodes | Node keystore (optional) | Settle pending earnings first, or follow the [Mysterium backup guide](../guides/mysterium.md) to carry your node identity over. |

For browser-extension or desktop-only earners (such as Grass, Dawn, Nodepay, or Teneo), CashPilotClub tracks them without deploying a container. Add their tracking credentials under **Settings → Earnings collection**.

## Moving proxies

If you ran multiple instances through proxies in IGM, add each proxy under **Fleet → Proxies** in CashPilotClub, then deploy proxied copies of the services that allow proxies. See [Proxied copies](../proxies.md) for details on how CashPilotClub routes each copy through a pinned tunnel sidecar without `--privileged`.

## What changes in CashPilotClub { #what-changes-in-cashpilot }

- **Open source (GPLv3):** CashPilotClub is fully open source with no closed-source binary, no dev fee, and no hidden URL shorteners.
- **Network isolation:** On Docker, a new CashPilotClub install fences earner containers off your LAN, host, tailnet, and cloud metadata by default ([Network isolation](../isolation.md)).
- **No Watchtower:** CashPilotClub never mounts `docker.sock` into Watchtower. Catalog earner images are pinned by digest, and only a CashPilotClub release moves those pins. Images that follow a tag such as `latest` (custom services, an image you set by hand) are checked once a day, and a new install updates them by itself. You can turn this off or set it to notify only on the **Fleet** page ([App image updates](../image-updates.md)).
- **Encrypted credentials:** Provider credentials are encrypted at rest with a Fernet key (`/data/.fernet_key`).
- **Unified earnings tracking:** CashPilotClub collects balances across your providers and boxes in one view, confirms payouts before counting them as income, and exports CSV reports for taxes ([Income export](../income-export.md)).
