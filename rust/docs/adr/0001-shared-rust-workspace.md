# ADR 0001 · One Rust workspace for CashPilotClub

Accepted 12 December 2026 · [Workspace guide](../../README.md) · [Compatibility guide](../../compat/README.md)

## Decision

Build the server, worker, Desktop, web client and demo in one Cargo workspace at `GeiserX/CashPilot/rust/`. Use Axum and Tokio for the server, Leptos for the shared UI and Tauri 2 for the Desktop shell. Keep the current products running while each replacement proves compatibility. This supersedes the earlier proposal to limit the port to a worker experiment.

A change to an earnings rule should need one implementation and run the same examples through both products. A workspace gives us one dependency lock, atomic cross-product changes and a test matrix on every change. Publishing shared crates or pinning them from another project adds an upgrade step where one product can fall behind. Keep CashPilot-Desktop as the source of the legacy oracle and the existing download and update channels. At cutover its distribution workflow will consume one immutable reviewed CashPilot commit. Keep the product versions and release approvals independent.

## Selection

These scores summarize engineering judgment on a scale of 1 to 5. Higher is better. Size estimates concern installed footprint and need measurements on each platform. Signing scores reflect tooling, with no claim that a package has been signed.

| Stack | Shared code | Maturity | Size | Installers | Signing | Updates | Tray and background | Ease of parallel work |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tauri 2 and Leptos | 5 | 4 | 4 | 5 | 5 | 5 | 4 | 4 |
| Tauri 2 and Dioxus Web | 5 | 4 | 4 | 5 | 5 | 5 | 4 | 3 |
| Dioxus fullstack and Desktop | 5 | 3 | 4 | 4 | 3 | 2 | 4 | 4 |
| Shared core, Axum and Tauri with the existing frontend | 3 | 5 | 5 | 5 | 5 | 5 | 4 | 4 |
| Electrobun Rust and Leptos | 5 | 2 | 4 | 3 | 3 | 2 | 1 | 2 |

[Leptos](https://docs.rs/leptos/latest/leptos/) supports server rendering, hydration and client rendering. It has documented integrations with [Axum](https://docs.rs/leptos_axum/latest/leptos_axum/) and [Tauri](https://v2.tauri.app/start/frontend/leptos/). Validate current dependencies together. The guide alone cannot prove compatibility. [Dioxus Web](https://dioxuslabs.com/learn/0.7/essentials/fullstack/axum/) is close. It adds another build integration with Tauri. [Dioxus Desktop](https://docs.rs/dioxus-desktop/latest/dioxus_desktop/) can run UI logic natively. The cost is additional work to prove equivalent installer and update behavior. Existing templates and TypeScript remain useful as test oracles during migration. They would leave two UI implementations to maintain. [Electrobun's Rust tray support](https://docs.electrobun.dev/electrobun/apis/main/) and [platform requirements](https://docs.electrobun.dev/electrobun/guides/compatability/) do not cover the current Desktop contract.

## Boundaries

- Put pure calculations in `crates/domain`, wire types in `crates/contracts`, and use cases and adapter interfaces in `crates/application`. Split catalog, collectors, translations, fleet, runtime and UI by responsibility. Each provider owns its parser and fixtures. Keep lockfile, migration sequencing and shared registries under one integration owner.
- Assemble native adapters in `apps/server`, `apps/worker` and `apps/desktop`. Keep the headless helper independent of the webview. Share validation and operations between HTTP and local commands. Preserve public paths and payloads independently of the UI framework.
- Render the same components through SSR and hydration on the web, static WASM in Desktop and a synthetic in-memory adapter in the offline demo. Build SSR, hydration and CSR separately to avoid feature unification. Route browser requests through HTTP and local requests through typed IPC. Keep native dependencies out of WASM. Test base paths, CSP, keyboard behavior, RTL, plural rules and locale fallback. Preserve both translation namespaces until matching screens converge.
- Use rusqlite on bounded blocking workers with explicit transactions. Keep separate server and Desktop adapters for their different schemas, locking and encryption. Test backups, upgrades, contention, interrupted writes and rollback using synthetic data. Preserve identities and keychain access. Never replace the database to make migration pass.
- Keep canonical YAML and exact referral destinations, manual codes and disclosures. Apply Desktop overlays and digest pins at the boundary. Treat the Android client, site, Home Assistant, add-ons and store packages as compatibility consumers.

## Distribution and cutover

Preserve the [existing artifacts](https://github.com/GeiserX/CashPilot-Desktop/blob/26eaf87a/.github/workflows/desktop-release.yml) and verify installed identities from packages. The macOS [bundle template](https://github.com/GeiserX/CashPilot-Desktop/blob/26eaf87a/build/darwin/Info.plist) and [configuration identifier](https://github.com/GeiserX/CashPilot-Desktop/blob/26eaf87a/internal/config/config.go) differ. Keep Intel and Apple Silicon ZIPs, macOS 12 compatibility, the same Developer ID team, hardened runtime, notarization, stapling and Gatekeeper checks. Retain Windows portable and per-user NSIS installs, signing and cleanup, Linux x64 tarball, package managers, checksums and provenance. Test upgrades and removal on each OS. Keep manual upgrades. Any future [signed updater](https://v2.tauri.app/plugin/updater/) needs separate enablement. Preserve the daemon, launch agents, scheduled task, systemd service, opt-in startup and helper replacement. Provide [menu actions on Linux](https://v2.tauri.app/learn/system-tray/).

Use standard GitHub-hosted runners and read-only PR jobs. Verify one provider end to end through collection, storage, heartbeat, dashboard, Desktop and demo before treating the architecture as proven. Measure compressed WASM, installer and image size, RSS, readiness and first accepted heartbeat. Repeat comparable cold and warm runs. Keep the previous implementations available for rollback. Never point two controllers at the same runtime. Require a reviewed parity report, mixed-version tests and a reversible upgrade from each last shipped artifact before switching defaults. Reversible means a verified restore of the pre-upgrade backup, then 3.x writing and reading on it. A tag-only downgrade does not count. Release, tags and image publication require separate authorization.

## Amendment 1 · One repository, one release (14 December 2026)

This amendment replaces one sentence of the Decision: "Keep CashPilot-Desktop as the source of the legacy oracle and the existing download and update channels. At cutover its distribution workflow will consume one immutable reviewed CashPilot commit. Keep the product versions and release approvals independent." The rest of this record stands.

We release the server and Desktop together from `GeiserX/CashPilot`:

- **One version.** Every release is one lockstep `vX.Y.Z` tag in `GeiserX/CashPilot`. The first one is `v4.0.0`. Desktop goes from 2.3.0 straight to 4.0.0. There is no Desktop 3.x release.
- **One release page.** Each release carries the server and worker images, the compose files and the Desktop installers, named `CashPilot-Desktop-<os>-<arch>.<ext>`. `SHA256SUMS` covers the server's files. The Desktop files join the public release afterwards, with `CashPilot-Desktop-SHA256SUMS` and a provenance file of their own, so nothing that a server install reads changes after publication.
- **Two approvals.** The server release goes first. A second run, started by hand, adds the Desktop files to it. The release hold and its authorization rule are unchanged.
- **CashPilot-Desktop is sunset.** It stays readable as the legacy Go oracle for the upgrade fixtures. It gets no new releases after 2.3.x.

The [Distribution and cutover](#distribution-and-cutover) requirements still apply to the Desktop installers: the same identities, signing, notarization, package formats, upgrade and removal tests. Only the repository that builds and publishes them changes.

## Amendment 2 · Desktop keeps its TypeScript screens (23 December 2026)

This amendment changes the Decision, the Selection and the third Boundary for the Desktop only. The server's web client stays in Leptos.

The Rust Desktop uses the existing TypeScript screens. They live in `rust/apps/desktop/frontend`. A small adapter connects them to the Tauri commands. The adapter carries calls, answers and events. It holds no rules and changes no values.

We decided this because the screens work and have 77 automated checks. A rewrite would be 15,500 to 21,500 lines and could lose behaviour that users rely on. The screens depend only on the commands they call.

We accept three costs. We maintain two user interfaces. The Desktop build needs Node.js and two development packages, and none of them ships. The Desktop keeps its own translation files.

These rules hold:

- The window loads no remote code. The content security policy allows no inline script, no inline style and no evaluated code.
- A command that is not finished says so. The window never shows sample data as real data.
- Referral links and codes stay exactly as they are in the catalog.
- Secrets stay in Rust. The window shows only that a value is saved; the wallet phrase is the one exception.
- A calculation belongs in Rust. The screens only show its result.

We may move single screens to Leptos later, when both products need the same screen.
