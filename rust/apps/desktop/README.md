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
It stops when `index.html` or a file it names is missing.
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

Supply exactly `--daemon --disposable` in either order. The pair with an extra
argument, an alias or a value exits 2, and so do `--disposable` alone and the
pair without `headless`. `--daemon` alone is not this mode: it starts the
[background helper](#start-and-background-helper) on the real data folder.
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

Both dash forms of the legacy flags are recognized. `--daemon`, `--check` and
`--uninstall-cleanup` do their work without a window. The Secure VM modes of
Windows that this version does not have exit 2 before GUI startup. Ordinary
launches ignore unrecognized OS arguments and exit 1 without the GUI feature.
The single-instance plugin runs before window creation. Its callback can
bring the window forward and signal a resume request. It never sends raw
arguments or a working directory to the page.

Only the local main window has command permissions. Its webview accepts
navigation only within the bundled origin and denies new windows. The page
policy in `tauri.conf.json` allows only files of the application: no code made
from text, no style in the markup and no address outside. The browser checks
open the screens with the same policy.

The commands in `permissions/local.toml`, the registered ones and the ones the
screens call are the same list. Three of them speak for the shell itself:

| Command | Contract |
| --- | --- |
| `desktop_info` | Returns `name`, `version` and `setupAvailable`. An unstamped build returns an empty version. The optional compile-time tag is `CASHPILOT_BUILD_TAG`. |
| `take_setup_resume` | Returns and clears the pending `--resume-setup` boolean. Listen for `setup:resume` before the first read and read again on each event. |
| `start_note_shown` | The page calls it when the note of the start is on the screen. Until then each start gives the news of an update again. |

A resume request opens the Runtime page. The setup of Docker is not available
yet, so `setupAvailable` remains false.
The setup journal is part of `config.json` in the data folder.

## Start and background helper

Each start of the window or of `--daemon` first looks at the data folder. Data
of an earlier version is copied to `backups/`, then updated. A background helper
of that version for this folder is stopped, and background earning is set up for
this version. When that is not possible, the window does not open its screens and
says why. An installed helper of this version is never stopped.
[NOT-READY.md](NOT-READY.md#what-a-start-does-with-an-installed-background-helper)
has the rule for each kind of helper, and `--check` says what a start would do
without a change to the data.

When background earning starts another copy of this version, that stays as it is.
The screens open with a note that names both copies. The helper works while no
window is open: one process at a time works on a data folder.

`--check --upgrade` answers one question for a setup program: may this version
replace the earlier one? It exits 0 for yes and 3 for no, with the reason. A
yes comes with what this version does not have yet, for the user who changes. Any
other end is no answer, and a setup takes that as a no.

## Package compatibility

The reference is CashPilot-Desktop at `26eaf87a`. The Tauri CLI filename
is `CashPilot Desktop` with the platform extension. A plain Cargo build
retains the package name `cashpilot-desktop`. The macOS bundle directory
is `cashpilot-desktop.app` with identifier `com.wails.cashpilot-desktop`
and a macOS 12 minimum. The separate legacy macOS data directory identifier
is `com.cashpilot.desktop`. The shell keeps its data there and its keys in
the keyring service `CashPilot Desktop`, as the older app did.

The Linux D-Bus ID uses `com.cashpilot.desktop.window`. The plugin derives
its Windows and macOS locks from the bundle identity. An open window of an
earlier version does not take part in that lock. The start looks for it by its
process: while it uses the same data folder, this version does not open its
screens and asks the user to close the other window.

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
