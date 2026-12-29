# Direction and Roadmap

This page records the current CashPilotClub product line and the work that takes it through the 4.x transition. It is written for operators planning an upgrade, so compatibility details are explicit.

## What CashPilotClub is today { #what-cashpilot-is-today }

CashPilotClub is a self-hosted dashboard for passive-income services. A catalog under `services/` is the source of truth for the UI, deployment path, collectors and documentation. The UI schedules work and stores encrypted credentials. One worker per machine owns the Docker socket, talks through `sockguard`, reports an authenticated heartbeat and applies the catalog definition.

The shipped v1.x–v3.x line includes the YAML-driven catalog with 66 earners, mining promoted out of beta, earnings intelligence, per-worker fleet keys, the socket proxy with LAN/Tailscale fence and isolation check, multi-currency, Home Assistant integration and add-on, the MCP server, n8n nodes, the CashPilot-android companion, and Go/Wails Desktop 2.x with Secure VM support for `macvm`, `winvm` and `linuxvm`. The CashPilotClub brand transition covers docs, catalog, stores and companion clients.

Existing automation remains compatible with `CASHPILOT_*` environment variables, `drumsergio/cashpilot*` images and `https://github.com/GeiserX/CashPilot` repository links. These are migration contracts.

## v4.0 — Unified Rust Server, Worker & Desktop

**Status: in progress / final parity.** The 4.0.0 release is a lockstep release from one Rust workspace. `apps/server`, `apps/worker` and `apps/desktop` share a Leptos UI. It replaces the Python server and worker and the Go/Wails Desktop after the 3.x and 2.x feature set reaches parity. `.cpbackup` files remain service identity and volume bundles for service backup and restore. The pre-4.0.0 rollback uses the database snapshot and saved configuration described in [UPGRADING.md](upgrading.md). Release images cover `amd64` and `arm64`, while the `:latest` tag remains frozen on 3.x during the transition. Docs, catalog entries and stores use the CashPilotClub name.

## v4.1 — Fenced Browser Desktops, In-App VNC & Zero-Config Mesh

Managed Chrome by default and Firefox run in hardened, LAN-fenced Docker containers. Renderer sandboxing is enabled with custom seccomp and AppArmor profiles. WebRTC and Private Network Access are locked, VNC is UDS-only, and the shared Web and Desktop UI embeds an offline `noVNC` viewer. Clipboard auto-sync is disabled and the viewer has a one-way Type drawer. `cashpilot-browser-probe` supplies profile telemetry without CDP. `iroh` pairs installations over zero-config QUIC, upgrades automatically to LAN UDP when possible and can use direct TLS or a self-hosted relay. Desired state is reconciled declaratively from `cashpilot-fleet.yml` and SQLite, with no secrets in YAML.

## v4.1.x / v4.2 — Multi-VM VNC Viewer

Each worker can reconcile N named Secure VMs through the same viewer. `macvm` plugs in Tart, `linuxvm` plugs in KVM with `virtio-vsock` and `cashpilot-guestd`, and `winvm` plugs in Hyper-V with `hv_sock` loopback VNC for Home and Pro. VM-to-VM sibling isolation is proved alongside the reconciler.

## v4.2 / v4.3 — Multi-Brain P2P Federation

CashPilotClub Web servers and Desktop apps can link over one `iroh` identity without a central server. The authoritative owner signs delta snapshots. Per-peer ACLs support presets, granular scopes and 0 ms revocation. The server enforces a view-only VNC guard and never puts secrets on the wire. Active-passive worker leases preserve one authoritative owner during failover.

## Mobile — The whole dashboard on iOS and Android

**Status: planned, no version set yet.** You will be able to check everything the web dashboard shows from your phone. A new iOS app signs in to your CashPilotClub server and shows balances, earnings, services, fleet, payouts and alerts. It only follows your server: it runs no earners and watches no other app on the iPhone. The Android app keeps watching the earning apps on the phone and gains an optional full view with the same content as the web. Both talk to your server directly, with no account or service of ours in between, and keep the sign-in in the phone's secure storage.

## Backup, migration and trust boundaries

The worker creates and verifies encrypted `.cpbackup` bundles. Passphrase mode keeps the passphrase transient and performs encryption on the worker holding the volume. Public-key mode lets the worker encrypt to an operator-supplied public key without receiving the private key. Neither mode stores a passphrase or private key, and neither mode uploads a bundle to a third party. The private key never leaves the owner's machine. A restore is accepted only after the bundle is verified and the target volume is checked before the service starts.

## What we will not build { #g-what-we-will-not-build }

CashPilotClub remains self-hosted. It will not become a hosted service that holds users’ keys, a key-recovery service, or an automatic multi-account setup. The operator keeps the secrets and controls every destination.

## Operating principles

- The user holds the keys and controls every destination.
- Irreversible operations require an explicit, understandable confirmation.
- The catalog is checked against provider evidence and reports uncertainty honestly.
- Earnings shown are readings from the user's workers, with no promised rate.
- Compatibility names remain stable through the 4.0.0 transition.

The release checklist and generated catalog counts live in [ROADMAP.md](https://github.com/GeiserX/CashPilot/blob/main/ROADMAP.md).
