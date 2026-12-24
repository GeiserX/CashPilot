# CashPilot dashboard and Desktop demo

The server and Tauri WebView pass the same synthetic `cashpilot_dashboard::Dashboard`
to `cashpilot_dashboard::view::project`. Both render the resulting snapshot and
labels with the Leptos component in `cashpilot-ui`. Keep the repository's
`app/i18n` directory alongside `rust` in the build context. SSR and Desktop
builds extract the dashboard messages and their source stamps from all 20
web catalogs. Missing or stale translations fall back to English per key.
Keep the dashboard key list in `build.rs` in sync with the shared labels.
The script also extracts a separate table for Desktop navigation and screens.
It reads the catalog, preferences and fleet message inventories and includes
the web labels shared with the account screen. These language tables come
from the same `app/i18n` checkout. Only Desktop and native unit tests include
the extra table. The account component supplies English fallback copy for
review instructions that have no web equivalent.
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
| `sh apps/web/build.sh csr` | `apps/web/dist-csr` | Fixed example, mounted in an empty body |
| `sh apps/web/build.sh hydrate` | `apps/web/dist-hydrate` | Same example paired with the CLI's `--hydrate` output |
| `sh apps/web/build.sh desktop` | `apps/web/dist-desktop` | Earlier demo screens of the Desktop window |

The default mode is `csr`. Each mode writes to its own `dist-<mode>` folder so
builds never clobber one another. The Desktop window no longer embeds
`dist-desktop`: it shows the screens in [`../desktop/frontend`](../desktop/README.md).
For browser use, serve the whole selected
directory with Wasm as `application/wasm`. Module loading can fail over
`file://`.

## Desktop integration

The window does not show these pages any more. They stay until the demo commands
of the shell are removed with them.

The opt-in `desktop` feature enables CSR. The window normally opens on
Dashboard and keeps the Offline demo marker on every screen. Navigation uses the
owner layout from `cashpilot_pages_api::navigation` with default features
disabled. This layout is a fixed demo choice and grants no account access.
The localized buttons mark the current page. Switching pages updates the
document title and moves keyboard focus to the named content group.

| Destination | Bundled sample |
| --- | --- |
| Fleet and Activity | `crates/fleet-ui/fixtures/screens.json` |
| Catalog and Add service | `crates/catalog-ui/fixtures/catalog.json` |
| Payouts and Settings | `crates/preferences-ui/fixtures/screens.json` |

The samples are independent of the native dashboard. Catalog search and
category filters work in memory. Activating Add on a card opens Setup with
that sample checked. Only selectable fixture services are accepted. The
WebView handles the link locally and prevents navigation to a server route.
Checkboxes are temporary and have no deployment or save action. The other
sample screens are read-only. Returning to Dashboard keeps its request and
last snapshot. A refresh completing in the background leaves the active
screen and its controls alone.

The desktop build includes the sibling styles in the local stylesheet.
SSR, standalone CSR and hydration keep their dashboard-only output.

### Synthetic account review

Open **Settings → Synthetic account review** to try grouping sample rows.
The review has its own title, current-page marker and main landmark.
**Back to Settings** returns to the settings sample. The example runs
entirely on synthetic accounts in the local host. It has no connection
to dashboard services, real accounts or credentials.

Choose rows from one service and a time period, then preview the changes.
Cancel to discard the proposal, or check the approval box and confirm.
The WebView sends the shared component’s Serde `Response` as a JSON object.
The local command returns a `cashpilot_account_ui::ReviewResult` for each
step. Before calling `cashpilot_account_ui::review`, the WebView validates
the screen, requires finite USD amounts and limits the CSV to 16 KiB.
The balance, accrued income and income CSV
reflect committed Repocket history even while a preview is open. The CSV
appears as text. Only the Desktop build enables the component’s CSR feature.

Each screen can send one action. Leaving drops the displayed selection and
proposal. If you return before a call finishes, the WebView discards the old
reply and requests a new list once the call settles. A rejected command or
invalid reply clears the controls and report and offers **Reload account list**.
An approval may already have taken effect, so reload always sends a null
action and never resubmits a decision.

### Desktop commands

The Desktop window has screens of its own now and no longer offers the commands
below, except `take_setup_resume`. No application embeds this build.

Only the Desktop Wasm build uses `window.__TAURI__.core.invoke` and
`window.__TAURI__.event.listen`.

| Command | Arguments | Purpose |
| --- | --- | --- |
| `take_setup_resume` | None | Return and clear the pending setup flag. |
| `desktop_locale` | None | Return the canonical picker code on mount. |
| `set_tray_locale` | `{ locale }` | Apply the chosen code to the native tray. |
| `demo_dashboard` | None | Return the initial serialized dashboard. |
| `refresh_dashboard` | None | Return a fresh dashboard in the same format. |
| `demo_accounts` | `{ "action": null }` or `{ "action": <Response> }` | List synthetic accounts or process a preview, cancellation or confirmation. |

Launching with `--resume-setup` opens the same demo Setup screen as Add
service. This also works when the window is already running. The WebView
registers for `setup:resume` before its first read and coalesces wakeups during
an in-flight read, ignoring event payloads. Only a boolean `true` opens Setup.
The native flag combines launches that arrive before a single read.
A rejected registration still allows the startup read. Failed reads leave
the current page alone. Cleanup detaches the listener and ignores late replies.

Entering Setup focuses the localized content group. Another request while
Setup is open leaves the active control and checkbox selections in place.
Resume does not restore saved data, run a checklist or install services.

If the locale command is missing, rejects or returns an unsupported code,
the WebView uses `resolve_desktop` with the ordered `navigator.languages`
preferences or the singular `navigator.language`. The chosen language sets
the document language and direction, page titles, navigation, labels and tray.
A tray failure leaves the dashboard available.

Refresh and Retry use a native button. While a request is pending the
button is disabled, the dashboard is marked busy and a live region reports
loading. A second activation shares the pending request. A failed initial
load offers another `demo_dashboard` call. Once a snapshot has loaded, both
Refresh and Retry call `refresh_dashboard`. A rejection or invalid reply
raises a localized alert and leaves the previous readings visible. A
successful refresh replaces the readings and announces completion. Late
results from an old request or a disposed view have no effect.

The offline demo marker and the missing-host and invalid-response details
use explicit English language and direction attributes. The WebView never
displays raw IPC errors. The dashboard uses no polling, network fallback or
substitute fixture. The native app owns storage.

The native unit tests cover locale selection, command choice, concurrent
activation, stale completions and rendered loading, error and recovery
states. They also cover navigation order and current-page semantics, all
20 message tables, RTL screens, link selection, setup resume and refresh
across pages. Account tests cover command payloads, duplicate actions,
re-entry during a pending call, single landmarks and recovery after approval.
The Linux window check exercises both startup and second-instance requests.

For a keyboard check, open the account example from Settings. Verify focus,
the title and the isolation notice. Preview two rows, cancel and preview
again. Check that approval enables Confirm. After a rejected confirmation,
verify that only the list can be reloaded. Leave using Back to Settings,
then reopen the example and use `--resume-setup` to switch to Setup.

For a WebView smoke check, use a native locale different from the
browser preference, verify the title, dashboard and tray, then activate
Refresh from the keyboard. With a rejected refresh, check that Retry keeps
the old rows until a successful response arrives. Opening the desktop
bundle in a plain browser should show the missing-host alert.

Launch with `--resume-setup` and verify that Add service is current and the
named content group has focus. Toggle a checkbox, launch a second instance
with the flag and verify selection and focus stay on that control. Switch
to Settings, launch without the flag and verify Settings stays active.
Repeat with the flag and check that focus moves to Setup.

With a refresh pending, switch to Catalog. Filter for Sample Compute and
press Enter on its Add link. Check that only Sample Compute is selected,
focus moves into Setup, the page title changes and the document URL stays
unchanged. Visit each remaining page, then return to Dashboard to check
the refresh outcome. Repeat with Arabic and a narrow window. Native tests
do not run WebView IPC, DOM event handlers or browser hydration.
