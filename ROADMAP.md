# CashPilotClub Roadmap

> Current status as of 2026-12-20. This is the release plan for the self-hosted CashPilotClub platform.

## Principles

- **YAML is truth.** The service catalog drives the UI, deployment, documentation and compose export.
- **The UI never holds the Docker socket.** A worker owns the socket on each machine and reports through an authenticated heartbeat.
- **Safe defaults.** Workers use the socket proxy (`sockguard`), LAN/Tailscale fencing and an isolation check. Credentials stay encrypted at rest.
- **D10 compatibility.** `CASHPILOT_*` environment variables, `drumsergio/cashpilot*` image names and `https://github.com/GeiserX/CashPilot` repository links remain stable throughout the transition.

## v1.x–v3.x — Shipped ✅

The established CashPilotClub product line is complete. It includes the following capabilities.

- YAML-driven catalog with 66 earners, with mining promoted out of beta. Collector and catalog totals remain generated from the catalog (`<!-- n:collectors -->21<!-- /n -->`, `<!-- n:catalogued -->78<!-- /n -->`).
- Earnings intelligence, balance collection, payout tracking, service health, and per-worker fleet keys.
- Socket proxy (`sockguard`), LAN/Tailscale fence, isolation check, least-privilege containers and encrypted credentials.
- Multi-currency earnings, Home Assistant integration and add-on, MCP server, and n8n nodes.
- CashPilot-android companion.
- Go/Wails Desktop 2.x with Secure VM support for `macvm`, `winvm` and `linuxvm`.
- CashPilotClub brand transition across the product, catalog, documentation and distribution stores.

## v4.0 — Unified Rust Server, Worker & Desktop

**Status: In progress / final parity.** A single shared Rust workspace under `apps/server`, `apps/worker` and `apps/desktop` uses a shared Leptos UI. The lockstep 4.0.0 release replaces the Python server and worker and the Go/Wails Desktop while retaining their behavior. It provides a full 3.x/2.x upgrade path. `.cpbackup` files remain service identity and volume bundles for service backup and restore. The pre-4.0.0 rollback uses the database snapshot and saved configuration described in [UPGRADING.md](UPGRADING.md). Release images cover `amd64` and `arm64`, the `:latest` tag stays frozen on the 3.x line, and the release completes `CashPilotClub` branding across docs, catalog entries and stores.

## v4.1 — Fenced Browser Desktops, In-App VNC & Zero-Config Mesh

Managed Chrome (the default) and Firefox run inside hardened, LAN-fenced Docker containers. Renderer sandboxing stays on through custom seccomp and AppArmor profiles. WebRTC and Private Network Access are locked, and VNC is UDS-only. The shared Web and Desktop UI embeds an offline `noVNC` viewer with clipboard auto-sync off and a one-way Type drawer. Zero-CDP profile telemetry comes from `cashpilot-browser-probe`. `iroh` provides zero-config QUIC pairing with automatic LAN UDP upgrade plus optional direct TLS or self-hosted relay. Declarative desired-state reconciliation uses `cashpilot-fleet.yml` and SQLite, with zero secrets in YAML.

## v4.1.x / v4.2 — Multi-VM VNC Viewer

Secure VM grows from one VM to N named VMs per worker. `macvm` uses Tart, `linuxvm` uses KVM with `virtio-vsock` and `cashpilot-guestd`, and `winvm` uses Hyper-V with `hv_sock` loopback VNC for Home and Pro. Every VM uses the same in-app `noVNC` viewer and declarative reconciler. Sibling VM-to-VM isolation is proven as part of reconciliation.

## v4.2 / v4.3 — Multi-Brain P2P Federation

Multiple CashPilotClub Web servers and Desktop apps link over the same `iroh` identity without a central server. Authoritative owners sign delta snapshots. Each peer gets configurable ACLs with presets and granular scopes, 0 ms revocation, a server-side view-only VNC guard and a zero-secret wire rule. Workers use active-passive leases so one owner remains authoritative during failover.

## Mobile — The whole dashboard on iOS and Android

**Status: planned, no version set yet.** Everything the web dashboard shows, on your phone, read from your own server.

- **iOS app, new.** It signs in to your CashPilotClub server and shows your balances, earnings, services, fleet, payouts and alerts. It only follows your server: it runs no earners and watches no other app on the iPhone.
- **Android app, optional full view.** The app keeps watching the earning apps on the phone. Owners who want it can also turn on the full dashboard, with the same content as the web.
- **Same rules as the web.** Your phone talks to your server directly, with no account or service of ours in between, and the sign-in is kept in the phone's secure storage.

## Release guardrails

- Keep existing `CASHPILOT_*` names, `drumsergio/cashpilot*` images and `GeiserX/CashPilot` links compatible during every upgrade.
- Keep rollback files verifiable before replacing a running installation.
- Keep catalog counts and generated README tables synchronized with `scripts/generate_readme_tables.py`.
- Do not claim an earnings figure for a service. The dashboard reports what the user's own workers collect.

See [docs/roadmap.md](docs/roadmap.md) for the design rationale and user-facing migration notes.
