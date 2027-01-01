# Direction and Roadmap

This page records the current CashPilotClub product line and the work that takes it through the 4.x transition. It is written for operators planning an upgrade, so compatibility details are explicit.

## What CashPilotClub is today { #what-cashpilot-is-today }

CashPilotClub is a self-hosted dashboard for passive-income services. A catalog under `services/` is the source of truth for the UI, deployment path, collectors and documentation. The UI schedules work and stores encrypted credentials. One worker per machine owns the Docker socket, talks through `sockguard`, reports an authenticated heartbeat and applies the catalog definition.

The shipped v1.x–v3.x line includes the YAML-driven catalog, mining promoted out of beta, earnings intelligence, per-worker fleet keys, the socket proxy with LAN/Tailscale fence and isolation check, multi-currency, Home Assistant integration and add-on, the MCP server, n8n nodes, the CashPilot-android companion, the Secure VM for workers on x86_64 Linux, and Go/Wails Desktop 2.x, whose version 2.3.0 has the Secure VM on Macs with Apple silicon. The CashPilotClub brand transition covers docs, catalog, stores and companion clients.

Existing automation remains compatible with `CASHPILOT_*` environment variables, `drumsergio/cashpilot*` images and `https://github.com/GeiserX/CashPilot` repository links. These are migration contracts.

## v4.0 — Unified Rust Server, Worker & Desktop

**Status: shipped.** The server, worker and Desktop come from one Rust workspace, under `apps/server`, `apps/worker` and `apps/desktop`, and share one version number. They replace the Python server and worker and the Go/Wails Desktop. The dashboard keeps its HTML, CSS and JavaScript pages, served by the Rust server. Desktop keeps its TypeScript screens on Tauri. `.cpbackup` files remain service identity and volume bundles for service backup and restore. The pre-4.0.0 rollback uses the database snapshot and saved configuration described in [UPGRADING.md](upgrading.md). Release images cover `amd64` and `arm64`, while the `:latest` tag remains frozen on 3.x during the transition. Later 4.0.x versions restore the Desktop 2.x features that 4.0.0 does not have yet: commands from the server, services through a proxy, backup and restore of service data, and history retention.

## v4.1 — Fenced Chrome Desktops, In-App VNC & Pinned Fleet TLS

Managed Chrome runs in a hardened, LAN-fenced Docker container, one browser per earner by default, on every system, with no separate browser VM. Its renderer sandbox stays on through a custom seccomp profile and an optional AppArmor profile. WebRTC local-IP leaks and local file access are blocked, and VNC has no published port. The dashboard embeds an offline `noVNC` viewer. Clipboard auto-sync is off and the viewer has a one-way Type drawer. A probe reads whether an extension is installed and signed in, without remote debugging. Opt-in TLS 1.3 between server and worker pins the key on both sides, on `:8443` and `:8081`, and a remote viewer requires it. Settings gets a Users card to add, remove and reset look-only users. Desktop gets the Linux Secure VM, on KVM.

## v4.1.1 — Zero-Config Mesh

Opt-in `iroh` pairing over QUIC lets a worker or Desktop app behind NAT or CGNAT join a server with a short-lived ticket. It moves to a direct LAN connection when possible, works with a self-hosted relay and uses the existing Ed25519 fleet identity key.

## v4.1.x — Firefox Desktops, Companion Telemetry & Server Helm Chart

A Firefox image joins Chrome as an option, and an optional companion extension reports the status of providers that leave no marker in local storage. A Helm chart runs the CashPilotClub server on Kubernetes and also manages your existing Docker workers.

## v4.2 — Isolated Linux Desktop Apps, First Kubernetes Worker & Declarative Fleet State

Linux desktop apps run isolated from your computer and apart from your browser sessions, managed like every other service. A first Kubernetes worker runs the simple bandwidth earners, tested on k3s first. Desired fleet state is reconciled from `cashpilot-fleet.yml` and SQLite, with no secrets in YAML.

## v4.2 / v4.3 — Multi-Brain P2P Federation

CashPilotClub Web servers and Desktop apps can link over one `iroh` identity without a central server. The authoritative owner signs delta snapshots. Per-peer ACLs support presets, granular scopes and immediate revocation. The server enforces a view-only VNC guard and never puts secrets on the wire. Active-passive worker leases preserve one authoritative owner during failover.

## Secure VM — hosts and guests { #secure-vm-hosts-and-guests }

A Secure VM puts earners in a virtual machine, with a fence between it and your home network. The host is your computer. The guest is the system inside the VM.

| Host | Works today | Planned next |
|---|---|---|
| Linux, x86_64 with KVM | A worker in a Linux guest, set up with a command on the host ([The Secure VM on Linux](secure-vm.md)) | The same VM from Desktop, in 4.1 |
| macOS, Apple silicon | A macOS guest, in Desktop 2.3.0 only | Planned again, with no version set. It is not decided yet if the macOS guest returns |
| Windows | Nothing yet | Planned for Desktop, with no version set |

Desktop 4.0 has no Secure VM yet, on any host.

**Direction, with no version set.** The goal is a fenced Secure VM on any host with any guest (Linux, macOS or Windows), built with open-source tools. Linux guests on all three hosts come first, and the other combinations follow over time. The Mac Secure VM is not there yet: it uses Tart, whose [licence](https://github.com/cirruslabs/tart/blob/main/LICENSE) lets you read and use the code but is not an open-source licence.

**Limits that stay:**

- **macOS guests.** [Apple's macOS licence](https://www.apple.com/legal/sla/docs/macOSGoldenGate.pdf) allows macOS only on Apple computers (section 2J). On a Mac that already runs macOS it allows at most two more copies in virtual machines (section 2B). They are for software development, testing, macOS Server or personal, non-commercial use, and not for relay services.
- **Windows guests.** [Microsoft's Windows 11 licence](https://www.microsoft.com/content/dam/microsoft/usetm/documents/windows/11/oem-%28pre-installed%29/UseTerms_OEM_Windows_11_English.pdf) covers one installation on one device, physical or virtual (section 2). A Windows guest needs a licence of its own.
- **Providers.** Some providers forbid virtual machines. [EarnApp](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers) is an example. CashPilotClub warns you before you deploy such a service, but it does not stop you. The warning does not show if the check before the deploy fails or takes too long. So read the terms of the provider yourself: it can refuse to pay.

## Later, only if people ask

VMs on Kubernetes will follow only if operators ask for them.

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

The short version, with the catalog counts, is [ROADMAP.md](https://github.com/GeiserX/CashPilot/blob/main/ROADMAP.md).
