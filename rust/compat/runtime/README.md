# ASGI route and health replay

Run on a GitHub-hosted Ubuntu runner with Python 3.13 and stable Rust. Use a
clean CashPilot checkout at `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` for
the reference. The checker imports Python code from that tree and runs the
candidate binaries. Give the job read-only checkout access, disable persisted
credentials and supply no secrets.

With the candidate at the workspace root and the reference checked out in
`reference/`, run these commands from the candidate's `rust/` directory.

```sh
python -m pip install uv
uv sync --frozen --project ../reference --python 3.13 --no-install-project
cargo build --locked -p cashpilot-server -p cashpilot-worker
../reference/.venv/bin/python -IB compat/runtime/check.py --source ../reference \
  --export "$RUNNER_TEMP/cashpilot-routes"
```

For the compatibility job's sibling checkouts, run from `reviewed/rust`
and replace `../reference` with `../../server` throughout. Use `--bin-dir`
to override `rust/target/debug`. Only dependency preparation and the build
require package downloads. Omit `--export` to discard all observations.

## What a pass demonstrates

- Each metrics configuration loads fresh copies of both apps. The checker
  uses `tests.route_enumeration.all_routes()` and the HTTP harness's
  `runtime_snapshot`, asserts the requested metrics registration and runs
  [the static checker](../http/README.md) with `--runtime`. The two optional
  exports are `routes-metrics-0.json` and `routes-metrics-1.json`. They contain
  route sets and selected OpenAPI metadata, including parameter locations,
  body presence and declared success codes.
- The 30 probes send matching requests to the original ASGI handlers and to
  a new `--disposable --state-json` process per observation. Server cases
  cover healthy, stopped scheduler, stale collection at a custom interval,
  unreadable configuration and combined failures. Worker cases cover
  standalone and configured operation, short outages, 12 missed heartbeats,
  a stale success, refused UI, all four supported error messages, both
  Docker remedies and concurrent failures.
- Both apps exercise HEAD, POST, OPTIONS and slash redirects with a query.
  Server cases include an untrusted peer, both proxy headers, stripped and
  intact prefixes, a prefixed redirect and collisions with metrics and a mount.
  The comparison checks status, decoded JSON including field types and list
  order, empty bodies, Content-Type, Allow, X-Frame-Options and resolved
  Location. Redirects are never followed. Only the two worker age strings
  can vary, by whole seconds bounded by the measured process and request time.

## Isolation and gaps

The reference subprocess has a fresh environment, temporary home, data
and fleet directories and a nonexistent Docker socket. A Python audit hook
blocks socket connections, listeners, DNS lookups, subprocess launches and
SQLite connections. HTTPX ASGITransport skips lifespans. Synthetic inputs
replace the scheduler, configuration read, module clocks, heartbeat state,
Docker outage stamp and proxy selection. The Rust client accepts only the
binary's announced IPv4 loopback port and fixed health URL. The driver
bounds startup and requests, terminates and reaps each child, and kills it
on a shutdown timeout. These checks assume trusted code.

Route metadata covers the Python baseline. Only health behavior is compared
with Rust. This leaves other handlers, full header and schema equivalence,
authorization, real observation providers, startup tasks, live outages and
recovery untested. The Rust-only missing-snapshot response and precise clock
boundaries remain covered by the health crate's own tests.
