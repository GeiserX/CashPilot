# Worker API differential replay

Run on a disposable Ubuntu CI runner with Python 3.13, uv and stable Rust.
Use trusted checkouts, read-only checkout access, no persisted credentials and
no secrets. Check out the candidate in `reviewed/` and CashPilot at
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` in the sibling `server/`.
From `reviewed/rust/` run

```sh
uv sync --frozen --project ../../server --python 3.13 --no-install-project
cargo build --locked -p cashpilot-worker-api --example replay
../../server/.venv/bin/python -IB compat/worker-http/check.py --source ../../server
```

Use `--candidate PATH` for a binary outside `target/debug/examples/replay`.
The checker verifies the reference revision and checks for changes to the app
and dependency files. It invokes the ASGI oracle and the built example directly
with separate 90-second timeouts. Neither needs network access.

## What the comparison covers

The matrix contains 229 requests across 45 distinct method and route template
pairs. The checker enumerates the worker at runtime, identifies the matching
route for each ASGI scope and requires complete coverage of that inventory.
It reports the operation lists on success.

| Caller | Requests | Distinct operations |
| --- | ---: | ---: |
| Public | 14 | 9 |
| Admitted | 179 | 35 |
| Absent | 36 | 36 |

The 35 admitted operations also have absent-caller cases. The only operation
tested solely at the caller gate is `POST /api/containers/{slug}/wallet-seed`.
It receives no body. The admitted Secure VM request checks the separate
eligibility refusal, with no host request. FastAPI can reject invalid input
before checking identity, so every absent-caller case uses valid request
syntax. The oracle checks whether the identity stub ran.

The original 151 scenarios include successful responses for 20 operations.
Another 78 use synthetic observations for container lifecycles, copies,
deployments, updates, readiness reports and archive operations. In total
43 operations have at least one expected 2xx. The Secure VM self-test covers
errors only. Wallet coverage stops at the absent-caller refusal.

The four additional per-copy deploy probes cover joining a peer's shared
tunnel, replacing a running copy, a held copy and a stale target. The ASGI
worker and its deploy function validate the request, check the target and
assemble the response. A reserved `.invalid` hostname serves as validation
input. Local doubles supply the ready tunnel and synthetic container IDs,
skip egress discovery, settings generation and image pulls, and keep markers
in memory. The full comparison includes both IDs and the exit observation.

The checker prints one result per method and path. A matching success
requires agreement on the route, expected 2xx, status, Content-Type and full body.
Full recorded parity requires that success and no mismatch for the same
operation across any case. The comparison still fails on every difference.

Both processes receive the same ordered JSON array of probes. Each probe
contains `method`, `path`, `body`, `fixture` and `authorized`. Null input
means no request bytes. Each expected status is pinned independently. The
checker compares status, Content-Type and the complete body, preserving JSON scalar
types, keys and array order, raw UTF-8 HTML including whitespace, and null
for empty responses. It reports the first differing field or character per
failed request. No timestamps, IDs or response fields are discarded. The one
exception is the body of `GET /docs` and `GET /redoc`: FastAPI's pages load
scripts from other sites and the worker's own page does not, so the checker
compares only their status and Content-Type.

## Isolation and gaps

The oracle follows [the runtime harness](../runtime/README.md) and sends HTTP
scopes through HTTPX ASGITransport without starting the worker lifespan.
The example uses Tower in process. The driver gives each child a clean
environment and a temporary home. The oracle pins worker identity and host
observations, supplies an empty read-only inventory, and replaces external
checks, catalog reads and marker cleanup with synthetic observations.
A Python audit hook fails the run on attempted connections, binds, DNS
lookups, datagram sends, process launches or SQLite access. The checker
assumes trusted code and provides no OS sandbox.

The trusted caller decision replaces identity verification. This leaves
authentication, enrollment, approval flows, wallet access, populated
inventories, live probes, container changes, actual updates, backup
cryptography and recovery untested. No provider or host services are used.
The replay protocol omits other headers, transport behavior, concurrency and
startup tasks. Passing these cases establishes parity only for the supplied
observations and inputs.
