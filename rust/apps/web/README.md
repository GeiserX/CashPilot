# CashPilot dashboard demo

The web app and the Tauri WebView render the same Leptos 0.8 component from
`cashpilot-ui`. Both use synthetic data. The demo needs no account, network
service, runtime catalog, remote fonts or desktop commands.

## Native SSR

Run from the Rust workspace after its shared lockfile includes both packages
and the build machine has cached the locked dependencies.
Both packages default to `ssr`. A native workspace test needs no browser,
WebView, Wasm target or wasm-bindgen CLI for these packages.

```sh
cargo test --locked --offline --workspace
cargo test --locked --offline -p cashpilot-web --test ssr
cargo run --locked --offline --quiet -p cashpilot-web > dashboard.html
```

The executable prints a standalone, styled document to stdout. An HTTP
handler can return `cashpilot_web::render_document(false)` as HTML. There
is no listener in this package.

## Wasm and Tauri

Use a toolchain with `wasm32-unknown-unknown` installed, cached target
dependencies and a `wasm-bindgen` CLI matching the exact `wasm-bindgen`
crate version in the workspace lockfile. On a provisioned build machine
check with `wasm-bindgen --version`. The script uses a POSIX shell.

```sh
sh apps/web/build.sh csr
```

This builds the library with `--no-default-features --features csr` and
runs wasm-bindgen with `--target web`. The output is `apps/web/dist`.
Run this before the desktop GUI build. The Tauri configuration in
`apps/desktop` uses `../web/dist` for `frontendDist`. It loads
`index.html`, the local module and its Wasm companion. There is no
development server dependency. A browser needs a static host that serves
Wasm as `application/wasm`. Opening the module shell via `file://` can fail.

Build a pre-rendered page with hydration in a separate invocation.

```sh
sh apps/web/build.sh hydrate
```

This pairs a `--no-default-features --features hydrate` library with the
native executable's `--hydrate` output in `apps/web/dist-hydrate`. Serve
that directory together. CSR mounts into an empty body. Hydration expects
the matching SSR body. Build each mode separately so Cargo does not
unify incompatible Leptos features.

## Host contract and limits

Pass `Snapshot` and translated `Labels` to `Dashboard` and include
`cashpilot_ui::DASHBOARD_CSS` once. The host sets the language, direction,
status words, accessible missing-value text and amount formatter. Supply
each service's latest native balance and currency together. Use `None`
when either is absent. Keep real zeros. Choose precision appropriate to
the unit, including small token amounts.

CashPilot `c3c833f4` distinguishes absent readings from measured zero in
the earnings summary. CashPilot-Desktop `26eaf87a` also requires an explicit
`totalKnown` and a finite amount. Map an empty history to `Total::NoReadings`,
an unavailable valuation to `Total::Unpriced`, and a priced subtotal with
omissions to `Total::Partial`. Only use `Total::Priced` for a known total.
The host owns rates and any bonus adjustments. The component never sums
different currencies. GRASS points stay in the table outside the money total.

The demo borrows services and units from `scripts/ui_demo_seed.py` and
uses an illustrative snapshot with a missing balance and a measured zero.
It does not reproduce the historical seed. Live API or IPC adapters,
refresh, full translation catalogs, conversion detail, charts, payouts,
service actions and the remaining dashboard sections are outside this slice.
SSR tests check the HTML contract. They do not exercise browser hydration
or the Tauri runtime.
