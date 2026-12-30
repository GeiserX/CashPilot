# CashPilot Rust workspace

This workspace is under development alongside the Python and Go applications.
Use synthetic databases only. The [compatibility guide](compat/README.md)
maps the checks to their source revisions and lists the remaining limits.

## Offline dashboard

From this directory, run `cargo run --locked -p cashpilot-server --features demo -- --disposable`.
The server prints a loopback health URL. Use the same origin with `/_demo`
for the rendered dashboard and `/_demo/dashboard.json` for the underlying data.
The default build has neither route. Without an observation snapshot the
health endpoint returns 503, independently of the demo. Stop with Ctrl-C.

The HTML route selects a supported `cp-lang` cookie first, then a weighted
`Accept-Language` preference and finally English. It renders and caches each
requested language separately. The JSON representation uses the same
snapshot for every language. The standalone example stays in English.

The [desktop shell](apps/desktop/README.md) uses the same model through
a local command. Both hosts replay two synthetic provider histories, close
and reopen separate temporary SQLite stores and build the same view.
Repocket holds 6.25 USD, Grass has 420 unpriced points, and PacketStream has
no reading. No real account, database or provider is used. The standalone
[web example](apps/web/README.md) has a separate fixed dataset for hydration.

## Heartbeat versions

The offline CLI shares `cashpilot-contracts` with the desktop shell.
The version checker uses only the Rust standard library.

Run these commands from this directory. rustup installs the Rust version of `rust-toolchain.toml`.
The workspace uses edition 2024 and Cargo resolver 3.

```sh
cargo fetch --locked
cargo fmt --all -- --check
cargo test --workspace --locked --offline
cargo run --quiet --locked --offline -p cashpilot-compat -- skew 1.11.15 1.11.2
cargo run --quiet --locked --offline -p cashpilot-compat -- desktop-version ' v4.5.6 '
```

The CLI prints `same-series` for the first example and `4.5.6` for the second.
The integration tests also check the following failure case, which prints
`skewed` and exits with status 1.

```sh
cargo run --quiet --locked --offline -p cashpilot-compat -- skew 1.11.15 1.4.4
```

## Choosing a reference

Pass `skew` the reference release first and the reported heartbeat version
second. The caller selects the release track, just as the fleet API does.

- For a server worker, use the UI version.
- For Android, use the latest known Android release.
- Desktop has no reference in this server revision. Pass an empty string
  for a missing reference or report, as in `skew '' 4.5.6`.

Each release must contain at least two dot-separated components of one to
nine ASCII digits each. Surrounding whitespace and one leading lowercase
`v` are allowed. The check compares major and minor as written and ignores
differences in later components. Missing or malformed input prints `unknown`.
Both `unknown` and `same-series` exit 0 because neither triggers a fleet
warning. Only `same-series` establishes a known match. Usage errors exit 2.

The separate `desktop-version` command formats a build tag for the heartbeat.
It trims whitespace and strips one leading `v`. An unstamped build produces
an empty line.

## Contract sources

- CashPilot `c3c833f4` defines comparison and track selection in
  `app/version.py` and `app/main.py`. Cases come from
  `tests/test_beads_batch_33.py`, `tests/test_android_version_skew.py` and
  `tests/test_update_feature.py`.
- CashPilot-Desktop `26eaf87a` defines build tag handling in `version.go`
  and checks the heartbeat field in `version_test.go`.

## Adding packages

Place executable packages under `apps/*` and shared libraries under
`crates/*`. Use the `cashpilot-` prefix, inherit workspace package settings
and commit the shared lockfile. Keep shared rules independent of Axum, Leptos and Tauri so the headless
worker can use them without a webview.

On Linux, build the CLI with `cargo build --locked -p cashpilot-compat` and run
`python3 compat/versions.py target/debug/cashpilot-compat` to compare the
warning and unknown states against the current Python implementation.

## Offline collector replay

Run `cargo test -p cashpilot-collectors --locked` to check the response parsers
against the [provider fixtures](compat/collectors/README.md). The parsers consume
recorded responses in request order. They distinguish zero, an unseen address
and an unsuccessful reading. The harness rejects extra or missing calls.

The crate implements response interpretation. Live transports, sign-in,
scheduling and persistence remain separate work. Test data contains only
synthetic provider replies.
