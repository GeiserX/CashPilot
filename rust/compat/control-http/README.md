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
For the owner's `PUT /api/claims/sample/auto` with `{"enabled":false}` (case
359), the checker verifies the pinned server's full claim and the shorter
HTTP 200 reply that later 3.x and Rust return, `{"slug":"sample","auto":{"enabled":false}}`.
The request to enable auto-claim still checks the HTTP 409 message.

| Group | Ready | Ready 200 | Ready 422 | Incomplete | Coverage |
| --- | ---: | ---: | ---: | ---: | --- |
| service-control | 97 | 19 | 6 | 6 | Status on three device types, aliases, logs, instance bounds, missing workers, removal flags and forgetting |
| worker-directory | 52 | 15 | 0 | 14 | List, populated detail, malformed telemetry, deletion, retirement, command gates and outcomes, imported history receipts and duplicate days |
| import | 106 | 20 | 0 | 13 | Custom definitions and role-dependent views, slug collisions, size limits, detection, draft metadata and deployment, apply and duplicate selections |
| claims | 95 | 25 | 18 | 2 | All seven reward and two obligation routes, manual rewards, status reads, resume, logs, strict booleans, missing fields and multi-field errors |
| deployment | 296 | 243 | 0 | 10 | Preflight, disclosure and risk for all 78 catalog entries, coverage, drift, device names, deployment, copy retries and unavailable targets |
| collection | 8 | 4 | 0 | 0 | Dispatch acknowledgment for owners and writers, ignored inputs and refusals |
| assets | 28 | 17 | 0 | 0 | Public GET and HEAD for four static files and four languages, three 206 ranges, unknown assets and disabled docs |
| Total | 682 | 343 | 24 | 45 | 727 cases including 356 expected HTTP 200, three HTTP 206 and 54 HTTP 422 |

The original 701 probes retain their order and suite assignments. The first
41 cases in `incomplete` capture historical differences. Some candidate code
has since changed. Only a fresh comparison establishes agreement.

* Six service and ten deployment validations exercise FastAPI's removal of
  input and context, masking of environment keys, and specific field paths.
* Ten worker validation cases cover path integers, command fields, missing
  client IDs, malformed readings and impossible dates.
* Two import schema errors exercise input echoes. Two file errors exercise
  malformed JSON and the abbreviated encrypted-file notice. Nine complete
  successful previews include the pinned tool-specific stop instructions.
* Two claims cases check JSON decoder diagnostics and invalid query data
  without a caller.

## Appended scenarios

These 26 probes expect HTTP 200 across the 15 operations without a matched
success in the earlier report. Numbers use one-based unfiltered `--suite all`
order. The first 701 probes still run before them. The checker compares the
full replies even for the four new `incomplete` cases.

| Cases | Group | Observations |
| --- | --- | --- |
| 702–711 | service-control | Legacy stop and restart, second-instance start, stop and restart, default logs, one-line tail, oversized line limit, legacy removal of one copy and service removal of two copies. Volumes stay untouched. |
| 712–715 | worker-directory | Writer start, stop, restart and remove. ASGI forwards the observed lifecycle result. The directory dispatches through the in-process worker for supplied lifecycle observations. |
| 716–720 | claims | Fresh due amount, fresh not-due status, a cached due amount inside the cooldown, resume from a pause with and without a future hold. |
| 721 | import | Auto-detected money4band preview with an enabled mystnode and a saved empty Mysterium draft. |
| 722, 724 | import | Empty Mysterium draft deployment with one automatically selected worker and with worker 7 selected from two. The target reports the required feature. |
| 723, 725 | deployment | First Anyone Protocol deployment with one automatically selected worker and with worker 7 selected from two. The latter requests one instance. |
| 726–727 | deployment | Device-name retry with no pending copies, then an inventory with a routed original, a capped copy, an unreported copy and a nonpending copy. Only the capped and unreported copies yield notes, in order. |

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
and escaping. The checker passes `--deployment-services` to the Rust child
process so the deployment simulation also reads the verified service files,
including disclosures.

The reference accepts only the fixed case set. HTTPX uses ASGI without lifespan
startup, an isolated environment and temporary home. A Python audit hook
rejects disk databases, file writes, network operations and process launches.
SQLite uses a shared memory URI for handlers with multiple connections and
resets after successful writes. The harness supplies synthetic caller, worker,
clock, catalog, draft and configuration observations. It intercepts persistence
of custom definitions and drafts and checks collection dispatch with an inert
job and scheduler. No accounts, external services, real worker actions or
production state are required.

For lifecycle requests a transport substitute reads the selected copy and
log chunks and models the worker's public acknowledgments. Only the directory
parser needs a URI, for which the fixture uses a reserved `.invalid` name.
Fresh reward checks use a status-only adapter. The reference stores the result
in memory and reevaluates the item. Cached reads and resume forbid adapter
calls. A generation number models a single unchanged account in Tower. ASGI
gets only availability and the same public state, with no login values.
Direct and draft deployments run the pinned server's normal policy and
response construction. The harness observes one synthetic container ID,
checks dispatch and save order, discards the plan and checks collection
scheduling. Copy retries never reach a rebuild.

Only use trusted code in an offline environment without secrets. This covers
HTTP responses with synthetic observations. It excludes live identity,
durable writes, cross-request history, actual collection results, provider
actions, real deployment or removal, transport, compression, filesystem validators
and headers beyond Content-Type. Imported file observations are supplied
separately to Rust. The candidate does not parse arbitrary uploaded settings.
