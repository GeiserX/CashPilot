# CashPilotClub Desktop

This shell shows the screens in [frontend/](frontend/). They are written in
TypeScript and ask Rust for everything through `frontend/src/bridge/app.ts`.
What this version cannot do yet, the screens say in words: they show no zero
and no empty list for it. [NOT-READY.md](NOT-READY.md) lists it.

## Build boundaries

Run from the Rust workspace on a provisioned build host with the workspace
lockfile and dependencies cached. Default tests need neither a webview nor
the built screens.

```sh
cargo test --locked --offline -p cashpilot-desktop
```

For a GUI build, first build the screens. That needs Node 26 and, the first
time, the npm registry. The host also needs the
[Tauri 2 platform prerequisites](https://v2.tauri.app/start/prerequisites/)
and tray support. On Linux use a desktop session with D-Bus and AppIndicator.
Windows needs an installed WebView2 runtime.

```sh
(cd apps/desktop/frontend && npm ci --ignore-scripts && npm run build)
cargo build --locked --offline -p cashpilot-desktop --features gui
cargo test --locked --offline -p cashpilot-desktop --features gui
```

The screens are written to `frontend/dist`, and the build embeds that folder.
The GUI serves it with Tauri's custom protocol. It has no development server
URL. The native frame supplies move, minimize and close controls. Closing the last
window ends the shell. Show restores and focuses the window. Quit exits.
The tray uses the system language preferences with English fallback.

## Disposable foreground mode

The `headless` feature runs the synthetic dashboard without a web build,
window, tray or instance lock. From the Rust workspace run

```sh
cargo test --locked --offline -p cashpilot-desktop --features headless
cargo run --locked --offline -p cashpilot-desktop --features headless -- --daemon --disposable
```

Supply exactly `--daemon --disposable` in either order. Extra arguments,
aliases, values, either flag alone and the pair without `headless` exit 2.
The process stays in the foreground and never installs or registers a service.
Both features can be enabled together. On Windows, builds with `headless`
retain a console for Ctrl-C even when `gui` is also enabled.

The first successful refresh of the temporary SQLite store prints and
flushes `desktop ready`. Refreshes reuse the store every 60 seconds and
run one at a time. SIGINT or SIGTERM on Unix and Ctrl-C on Windows let any
active refresh finish. After closing and removing the store, a clean exit
prints and flushes `desktop stopped`. Failures exit 1 with a fixed diagnostic
on stderr. The process never prints dashboard data.

## Launch and IPC

Both dash forms of the legacy flags are recognized. Unsupported helper,
VM, password and uninstall modes exit 2 before GUI startup. Ordinary
launches ignore unrecognized OS arguments and exit 1 without the GUI feature.
The single-instance plugin runs before window creation. Its callback can
bring the window forward and signal a resume request. It never sends raw
arguments or a working directory to the page.

Only the local main window has command permissions. Its webview accepts
navigation only within the bundled origin and denies new windows. The page
policy in `tauri.conf.json` allows only files of the application: no code made
from text, no style in the markup and no address outside. The browser checks
open the screens with the same policy.

The screens ask only for commands in `permissions/local.toml`. They use none of
the `demo_*` commands, `refresh_dashboard` and `desktop_locale` below.

| Command | Contract |
| --- | --- |
| `demo_accounts` | Pass `{ action: null }` to read the list or a serialized `cashpilot_account_ui::Response` as `action` to preview, cancel or confirm. Each success returns a `cashpilot_account_ui::ReviewResult` with `screen` and `report`. |
| `demo_dashboard` | Returns the last successful synthetic `cashpilot_dashboard::Dashboard`. Runs the demo on a cold read. |
| `refresh_dashboard` | Replays the bundled fixtures in a fresh temporary database and returns the same dashboard type. |
| `desktop_locale` | Returns the first supported system preference as a canonical picker code, falling back to `en`. The tray uses the same rule at startup. |
| `desktop_info` | Returns `name`, `version` and `setupAvailable`. An unstamped build returns an empty version. The optional compile-time tag is `CASHPILOT_BUILD_TAG`. |
| `take_setup_resume` | Returns and clears the pending `--resume-setup` boolean. Listen for `setup:resume` before the first read and read again on each event. |
| `set_tray_locale` | Accepts a supported picker code in `locale` and changes Show and Quit for this session. |

The first account request creates a disposable SQLite demo for this app.
Tauri's blocking pool holds one lock through initialization, dispatch and
the read of committed Repocket USD totals and income CSV. A preview leaves
the committed report unchanged.
The account session survives page reloads and dashboard refreshes until
the app exits. A failed initialization (`demo-accounts-init-failed`) can
be retried on the next call. A failed dispatch (`demo-accounts-dispatch-failed`)
leaves the demo in place. A report read can fail (`demo-accounts-report-failed`)
after a confirmation commits. Reload with a null action to check the result
without replaying the confirmation. A worker or lock failure returns
`demo-accounts-worker-failed`. The shell never logs account requests,
screens or underlying errors.

Cold reads and refreshes share one in-flight replay through
`cashpilot_desktop_core::Core` on Tauri's blocking pool. During a
refresh, `demo_dashboard` still serves the previous snapshot. Success
atomically replaces the process cache, even if the requesting page reloads.
The fixtures are fixed, so a fresh replay can return identical values.
No live credentials or account data are used.

A failed replay rejects its callers with the demo's static error message
or `demo-dashboard-worker-failed` if the worker fails. The previous snapshot
remains available. Retry with `refresh_dashboard` or, if the cache is empty,
either dashboard command.

A resume request opens the Runtime page. The setup of Docker is not available
yet, so `setupAvailable` remains false.
The setup journal is part of `config.json` in the data folder.

## Package compatibility

The reference is CashPilot-Desktop at `26eaf87a`. The Tauri CLI filename
is `CashPilot Desktop` with the platform extension. A plain Cargo build
retains the package name `cashpilot-desktop`. The macOS bundle directory
is `cashpilot-desktop.app` with identifier `com.wails.cashpilot-desktop`
and a macOS 12 minimum. The separate legacy macOS data directory identifier
is `com.cashpilot.desktop`. The keyring service remains reserved as
`CashPilot Desktop`. This shell does not open either store.

The Linux D-Bus ID uses `com.cashpilot.desktop.window`. The plugin derives
its Windows and macOS locks from the bundle identity. Cross-locking with
an installed Wails process has not been established.

The release filenames to retain when packaging is validated are
`CashPilot-Desktop-darwin-amd64.zip`, `CashPilot-Desktop-darwin-arm64.zip`,
`CashPilot-Desktop-linux-amd64.tar.gz`, `CashPilot-Desktop-windows-amd64.exe`
and `CashPilot-Desktop-windows-amd64-setup.exe`. The Arm files are
`CashPilot-Desktop-linux-arm64.tar.gz`, `CashPilot-Desktop-windows-arm64.exe`
and `CashPilot-Desktop-windows-arm64-setup.exe`. The Linux files support Debian 12,
the 64-bit Raspberry Pi OS built on it, and newer systems, with these packages:

```sh
sudo apt install ca-certificates libwebkit2gtk-4.1-0 libayatana-appindicator3-1
```

Bundling is disabled.
[CI packaging checks](../../packaging/desktop/README.md) use temporary
unsigned candidates. They perform no installation, signing or publication.
