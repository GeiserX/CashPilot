# Server HTTP replay

Run from the integrated candidate's `reviewed/rust/` directory on a disposable
offline Linux runner. Prepare stable Rust, the integrated lockfile, cached
dependencies and the pinned server's Python 3.13 virtual environment first.
The checker passes the verified reference's `services/` directory to the replay
binary. Both implementations read the same service descriptions and overlays.
An invalid directory fails the run. Running the binary without arguments uses
the current checkout's shipped catalog, as do normal application callers.

Use two trusted sibling exports of CashPilot. The 17 catalog requests use
`catalog-reference/` at `7812c7bb63c58851cec1fda2b69435745d28d4ee`.
The other 85 requests use `server/` at
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`. Both commits have identical
`pyproject.toml` and `uv.lock` files and can share the same Python environment.
Each batch uses its own ASGI process and Tower router. The checker verifies a SHA-256
manifest of the application Python files, English messages, service YAML and
JSON files, pyproject.toml and uv.lock before importing the app. It works
without repository metadata. The manifest hashes sorted lines containing the
file's SHA-256 hex digest, two spaces, its relative POSIX path and a newline.

## CI commands

```sh
cargo fmt --check -p cashpilot-server-http-replay
cargo clippy --locked --offline --no-deps -p cashpilot-server-http-replay --all-targets -- -D warnings
cargo test --locked --offline -p cashpilot-server-http-replay
cargo build --locked --offline -p cashpilot-server-http-replay
../../server/.venv/bin/python -IB compat/server-http/check.py \
  --source ../../server --catalog-source ../../catalog-reference --candidate target/debug/cashpilot-server-http-replay
```

The default `--suite ready` selects 96 probes, including the original 73 GETs.
The 23 additional success cases comprise 14 GETs, seven POSTs, one PUT and one
DELETE. Each group accepts a separate `--group` filter. These are fixture
counts. Only a completed replay can establish parity.

| Group | Ready cases | New success probes under /api/ |
| --- | ---: | --- |
| catalog | 14 | GET services/custom-fixture and six GET collectors/meta cases |
| readings | 15 | GET services/fixture/producer-state, POST reminders/tax-export/done |
| fleet-summary | 17 | GET fleet/economics, fleet/egress-groups and fleet/isolation-guide |
| activity | 26 | GET activity/container, POST activity/settings, activity/delete and activity/asn/refresh |
| payout-registry | 10 | POST and DELETE payout-registry/fixture/backup-confirm |
| updates | 14 | GET update-info and env-info, POST update and image-updates/run, PUT image-updates |

Each of the nine core paths covers successful access, no caller, fleet and
reader roles. Owner-only core paths also reject viewers and writers. The
checker requires the expected status and JSON content type on both sides,
then compares complete decoded bodies. Object order is ignored. Number
spellings compare by decimal value. Array order, booleans, nulls, strings and
missing fields remain distinct. Duplicate keys and non-finite values fail.
The first difference per request includes its JSON path.

### Incomplete cases

Run separately to see potential differences. The same strict checks apply and
a mismatch exits nonzero. Use `--suite all` to combine both sets for 102 probes.
Across both sets, each of the 33 method and path combinations has a 2xx case. The
coverage report counts a success only after the comparison passes. Full
credit requires every recorded case for the operation, including cases in
the other suite.

```sh
../../server/.venv/bin/python -IB compat/server-http/check.py --source ../../server --suite incomplete
```

Three additional cases compare enriched available services, Bitping detail
and collector metadata, including derived policy fields. Three combine a
malformed query with a denied caller on audit, activity summary and update
info. The pinned handlers validate these query parameters before their inline
role guard. The candidate may return a role error first.

## Protocol and limits

The executable takes one JSON array on stdin. Method defaults to GET.
The optional body is a JSON object. Fixture data is keyed by group and
travels as a trusted request extension, separately from the HTTP body.

```json
[
  {"group":"fleet-summary","path":"/api/fleet/summary","role":"reader"},
  {"group":"activity","path":"/api/audit","role":null},
  {"group":"activity","path":"/api/activity/settings","method":"POST","role":"owner",
   "body":{"worker_id":7,"enabled":false},"fixture":{"activity":{"workers":[{"id":7}]}}}
]
```

It emits one ordered array of `[status, content_type, body_text]` triples.
The batch uses one shared server application. Tower dispatches by method
and path. Each request gets its own observations and an optional caller
of UID 1. Router clones share in-memory changes. The probes read defaults
before mutations and compare immediate responses only.

The ASGI adapter regenerates the fixed cases from the suite and group
filters. It accepts no HTTP requests on stdin. HTTPX uses ASGI transport
without lifespan startup. The oracle uses a private temporary home,
mocked caller lookup and a fresh in-memory SQLite schema in query-only mode
during requests. Its audit hook refuses network connections, DNS, listeners,
external processes and disk databases. Use trusted inputs and a runner
without secrets.

Collector metadata uses setting names, deployment rows and worker
observations. The six #1400 cases cover a saved login, a managed deployment
after clearing, an external placeholder, a worker-only container, a worker
with a placeholder and unrelated settings. No login values are needed.

The list, available services and Bitping detail probes compare full JSON
against the public responses after #1289. The source YAML still contains
monthly estimates. The checker never strips fields from either response. New cases use
synthetic service definitions, worker reports, configuration, dates and
environment values. Usage and activity windows end at Unix time zero.
The quote cache clock is past the stale threshold.

Database writes, downloads, notification refreshes and background jobs are
inert mocks. The update probes use a mock worker transport driven by the
synthetic worker report on the ASGI side and the synthetic worker router
on the Tower side. They exercise server policy and response handling only.
The replay does not
verify persistence, actual worker updates, provider integrations, identity
resolution, production routing or headers beyond Content-Type.
