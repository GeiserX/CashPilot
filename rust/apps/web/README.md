# CashPilot dashboard demo

The server and Tauri WebView pass the same synthetic `cashpilot_dashboard::Dashboard`
to `cashpilot_dashboard::view::project`. Both render the resulting snapshot and
labels with the Leptos component in `cashpilot-ui`. The English web catalog
comes from `app/i18n/en.json` in the repository root at compile time. Keep
that file in place when copying the Rust workspace into a build context.
The demo needs no network service, remote assets or runtime translation files.

## Server and standalone HTML

From the Rust workspace with the updated lockfile and cached dependencies, run

```sh
cargo test --locked --offline -p cashpilot-web
cargo run --quiet --locked --offline -p cashpilot-web > dashboard.html
```

The default `ssr` feature exposes `cashpilot_web::render_dashboard(&data)` for
a server handler returning HTML. It renders a complete document with inline
CSS, escaped text and no scripts. The host supplies the summary and the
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
| `sh apps/web/build.sh desktop` | `apps/web/dist` | One local Tauri command on mount |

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
without a payload. It shows a loading status until the promise settles.
Missing host, command failure and invalid response each show an alert.
There is no fallback request, fixture substitution, polling or event listener.
The native app owns storage.

For a smoke check, open the desktop bundle in the GUI and verify the
command's synthetic total and service rows. Opening that same bundle in
an ordinary browser should show the missing-host alert. Browser hydration
and the Tauri runtime are outside the native SSR tests.
