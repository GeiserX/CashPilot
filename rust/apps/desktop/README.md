# CashPilotClub Desktop

This shell embeds the shared Leptos CSR demo. The native demo replays
synthetic readings through a temporary SQLite database. It leaves existing
data untouched. The shell opens no listener and has no service, keychain,
container, VM, installation, startup or update operations.

## Build boundaries

Run from the Rust workspace on a provisioned build host with the workspace
lockfile and dependencies cached. Default tests need neither a webview nor
the generated web directory.

```sh
cargo test --locked --offline -p cashpilot-desktop
```

For a GUI build, first follow the [web build instructions](../web/README.md)
for the Wasm target and matching wasm-bindgen CLI. The host also needs the
[Tauri 2 platform prerequisites](https://v2.tauri.app/start/prerequisites/)
and tray support. On Linux use a desktop session with D-Bus and AppIndicator.
Windows needs an installed WebView2 runtime.

```sh
sh apps/web/build.sh desktop
cargo build --locked --offline -p cashpilot-desktop --features gui
cargo test --locked --offline -p cashpilot-desktop --features gui
```

Both the `desktop` and standalone `csr` builds write to `../web/dist`.
Build `desktop` last so the GUI embeds the IPC client. The GUI serves the
assets with Tauri's custom protocol. It has no
development server URL. The native frame supplies move, minimize and close
controls while the shared page lacks title bar controls. Closing the last
window ends the shell. Show restores and focuses the window. Quit exits.
The tray uses the system language preferences with English fallback.

## Launch and IPC

Both dash forms of the legacy flags are recognized. Helper, VM, password
and uninstall modes exit 2 before GUI startup. Unrecognized OS arguments
are ignored. An ordinary launch without the GUI feature exits 1.
The single-instance plugin runs before window creation. Its callback can
bring the window forward and signal a resume request. It never sends raw
arguments or a working directory to the page.

Only the local main window has command permissions. Its webview accepts
navigation only within the bundled origin and denies new windows. The
desktop client uses `window.__TAURI__.core.invoke("demo_dashboard")`
without arguments. Tauri exposes this API through `withGlobalTauri`.

| Command | Contract |
| --- | --- |
| `demo_dashboard` | Returns the synthetic `cashpilot_dashboard::Dashboard` from the native demo. |
| `desktop_info` | Returns `name`, `version` and `setupAvailable`. An unstamped build returns an empty version. The optional compile-time tag is `CASHPILOT_BUILD_TAG`. |
| `take_setup_resume` | Returns and clears the pending `--resume-setup` boolean. Listen for `setup:resume` before the first read and read again on each event. |
| `set_tray_locale` | Accepts a supported picker code in `locale` and changes Show and Quit for this session. |

The first call runs `cashpilot_demo::desktop_dashboard` on Tauri's blocking
pool. Concurrent calls and reloads share one result for the life of the
process. The promise rejects with the demo's static error message on failure
or `demo-dashboard-worker-failed` if the worker fails. Restart the shell to
retry initialization. A resume request records intent only. There is no
setup checklist, journal or RunOnce integration.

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
and `CashPilot-Desktop-windows-amd64-setup.exe`. Bundling is disabled.
No installer, signing, archive, upgrade or publication step runs here.
