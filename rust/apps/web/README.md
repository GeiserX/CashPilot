# CashPilot dashboard demo

The server and Tauri WebView pass the same synthetic `cashpilot_dashboard::Dashboard`
to `cashpilot_dashboard::view::project`. Both render the resulting snapshot and
labels with the Leptos component in `cashpilot-ui`. Keep the repository's
`app/i18n` directory alongside `rust` in the build context. SSR and Desktop
builds extract the dashboard messages and their source stamps from all 20
web catalogs. Missing or stale translations fall back to English per key.
Keep the key list in `build.rs` in sync with the shared dashboard labels.
The demo needs no network service, remote assets or runtime translation files.

## Server and standalone HTML

From the Rust workspace with the updated lockfile and cached dependencies, run

```sh
cargo test --locked --offline -p cashpilot-web
cargo run --quiet --locked --offline -p cashpilot-web > dashboard.html
```

The default `ssr` feature exposes
`cashpilot_web::render_dashboard_localized(&data, locale)` for a server
handler returning HTML. Pass a language tag or the canonical result of
`cashpilot_i18n::resolve`. Unsupported tags use English, as does the
`render_dashboard(&data)` wrapper. Both return a complete document with
inline CSS, escaped text and no scripts. The host supplies the summary and the
current readings. The component never sums different currencies or points.
A known zero, a missing reading and an unavailable valuation remain distinct.

The CLI and `render_document(false)` keep the fixed standalone example from
`src/demo.rs`. Its synthetic readings include a missing balance and a measured
zero. This app starts no listener. The native tests cover both HTML paths
and check that the hydration body matches the standalone body.

## Wasm builds

Install the `wasm32-unknown-unknown` target and use a `wasm-bindgen` CLI
matching the exact crate version in the workspace lockfile. The POSIX
script uses cached dependencies and selects one rendering mode per build.

| Command from the Rust workspace | Output | Data source |
| --- | --- | --- |
| `sh apps/web/build.sh csr` | `apps/web/dist` | Fixed example, mounted in an empty body |
| `sh apps/web/build.sh hydrate` | `apps/web/dist-hydrate` | Same example paired with the CLI's `--hydrate` output |
| `sh apps/web/build.sh desktop` | `apps/web/dist` | Local Tauri dashboard and tray commands on mount |

The default mode is `csr`. The two CSR modes overwrite the same output,
so build `desktop` last before packaging the GUI. Tauri's `frontendDist`
points to `../web/dist`. For browser use, serve the whole selected
directory with Wasm as `application/wasm`. Module loading can fail over
`file://`.

## Desktop integration

The opt-in `desktop` feature enables CSR. Only this Wasm build uses the
Tauri bridge. Enable the global API in the native app, register and permit
`demo_dashboard` for the local window, and return a serialized dashboard
object. The WebView calls `window.__TAURI__.core.invoke("demo_dashboard")`
without a payload. On mount it passes the ordered `navigator.languages`
preferences (or `navigator.language` alone) to `resolve_desktop`. It applies
the resulting locale to the document, dashboard and native tray. A failed
`set_tray_locale` call leaves dashboard loading unaffected.

It shows a loading status until the dashboard promise settles. Missing host,
command failure and invalid response each show an alert. The offline demo
marker and detailed IPC diagnostics stay in English with explicit language
and direction attributes because the web catalogs have no matching messages.
There is no fallback request, fixture substitution, polling or event listener.
The native app owns storage.

For a smoke check, open the desktop bundle in the GUI and verify the
command's synthetic total and service rows. Opening that same bundle in
an ordinary browser should show the missing-host alert. Browser hydration
and the Tauri runtime are outside the native SSR tests.
