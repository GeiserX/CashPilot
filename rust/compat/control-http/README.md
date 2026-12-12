# Control HTTP replay

Run from the integrated candidate's `rust/` directory on a disposable offline
Linux runner with stable Rust, a prepared lockfile, cached dependencies and
the pinned server's Python 3.13 virtual environment. Keep the candidate's
`services/` and `app/i18n/` next to `rust/` at the build location. Use a
trusted, read-only sibling export of CashPilot
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` as `../../server`.

```sh
cargo fmt --check -p cashpilot-control-replay
cargo clippy --locked --offline --no-deps -p cashpilot-control-replay --all-targets -- -D warnings
cargo test --locked --offline -p cashpilot-control-replay
cargo build --locked --offline -p cashpilot-control-replay
../../server/.venv/bin/python -IB compat/control-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-control-replay
../../server/.venv/bin/python -IB compat/control-http/check.py --source ../../server --suite all
```

The default `--suite ready` and separate `--suite incomplete` both require
exact agreement. `--suite all` combines them. Filter with `--group claims`
or another group below. The checker exits nonzero on any discrepancy and
reports the case index, role, request, first difference and totals per group.
The counts below describe selected cases and expected statuses. Execution on
the integrated workspace is pending.

| Group | Ready | Ready 200 | Ready 422 | Incomplete | Coverage |
| --- | ---: | ---: | ---: | ---: | --- |
| service-control | 87 | 9 | 6 | 6 | Status on three device types, aliases, logs, instance bounds, missing workers, removal flags and forgetting |
| worker-directory | 52 | 15 | 0 | 10 | List, populated detail, malformed telemetry, deletion, retirement, command gates, imported history receipts and duplicate days |
| import | 103 | 17 | 0 | 13 | Custom definitions and role-dependent views, slug collisions, size limits, detection, draft metadata, apply and duplicate selections |
| claims | 90 | 20 | 18 | 2 | All seven reward and two obligation routes, manual rewards, logs, strict booleans, missing fields and multi-field errors |
| deployment | 292 | 239 | 0 | 10 | Preflight, disclosure and risk for all 78 catalog entries, coverage, drift, device names, missing and unavailable targets |
| collection | 8 | 4 | 0 | 0 | Dispatch acknowledgment for owners and writers, ignored inputs and refusals |
| assets | 28 | 17 | 0 | 0 | Public GET and HEAD for four static files and four languages, three 206 ranges, unknown assets and disabled docs |
| Total | 660 | 321 | 24 | 41 | 701 cases including 330 HTTP 200, three HTTP 206 and 54 HTTP 422 |

The 41 additional cases capture differences anticipated from source inspection.

* Six service and ten deployment validations exercise FastAPI's removal of
  input and context, masking of environment keys, and specific field paths.
* Ten worker validation cases cover path integers, command fields, missing
  client IDs, malformed readings and impossible dates. The Rust schema
  errors use different types, messages or field locations.
* Two import schema errors exercise input echoes. Two file errors exercise
  malformed JSON and the abbreviated encrypted-file notice. Nine complete
  successful previews include the pinned tool-specific stop instructions,
  which the candidate abbreviates.
* Two claims cases check JSON decoder diagnostics and invalid query data
  without a caller. The candidate checks caller presence first.

## Protocol and isolation

The executable reads a JSON array on stdin and returns ordered
`[status, content_type, body_text]` triples. For example,

```json
[
  {"group":"worker-directory","method":"GET","path":"/api/workers","role":"viewer"},
  {"group":"claims","method":"PUT","path":"/api/claims/sample/auto","role":"owner","body":"{\"enabled\":1}"},
  {"group":"assets","method":"GET","path":"/static/demo.txt","byte_range":"bytes=0-2","fixture":{"assets":{"demo.txt":"sample"}}}
]
```

Each request gets a fresh Tower router, an optional trusted caller with UID 1
and a fixture defaulting to `{}`. The body is raw UTF-8 text. No listener is
opened. The checker reuses the sibling server-http SHA-256 manifest and pins
the additional locale, importer and static inputs before importing the app.
JSON comparisons require the expected status, JSON content type and complete
decoded values, preserving array order and distinguishing booleans from
numbers. Duplicate keys and non-finite numbers fail. Assets compare exact
UTF-8 content and MIME type, including empty HEAD bodies. Static bytes are
public fixture inputs read from the verified export. The replay supplies the
verified English messages and the requested language's raw catalog to Tower.
Each implementation builds its own locale bundles, including fallback order
and escaping. The checker sets
`CASHPILOT_REPLAY_SERVICES` only in the Rust child process so the deployment
simulation also reads the verified service files, including disclosures.

The reference accepts only the fixed case set. HTTPX uses ASGI without lifespan
startup, an isolated environment and temporary home. A Python audit hook
rejects disk databases, file writes, network operations and process launches.
SQLite uses a shared memory URI for handlers with multiple connections and
resets after successful writes. The harness supplies synthetic caller, worker,
clock, catalog, draft and configuration observations. It intercepts persistence
of custom definitions and drafts, rejects provider and worker deployment calls,
and checks collection dispatch with an inert job and scheduler. No accounts,
external services, real worker actions or production state are required.

Only use trusted code in an offline environment without secrets. This covers
HTTP responses with synthetic observations. It excludes live identity,
durable writes, cross-request history, actual collection results, provider
actions, successful deployment, transport, compression, filesystem validators
and headers beyond Content-Type. Imported file observations are supplied
separately to Rust. The candidate does not parse arbitrary uploaded settings.
