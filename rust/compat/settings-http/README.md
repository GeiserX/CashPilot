# Offline settings HTTP replay

Use a disposable offline Linux runner with the integrated workspace lockfile,
cached Rust dependencies and a Python 3.13 environment provisioned from the
pinned server's lockfile. Run from the candidate's `rust/` directory. The
example places the trusted server export and its environment in `../../server`.

```sh
cargo test --offline --locked -p cashpilot-settings-replay
cargo build --offline --locked -p cashpilot-settings-replay
../../server/.venv/bin/python -IB compat/settings-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-settings-replay
```

The candidate path above is the default. Add `--group worker-health` to
select a single group. [cases.py](cases.py) defines 171 requests across 17
operations. The first 164 requests retain their order. The seven appended
restore requests expect two successful previews and five selection errors.
A match requires running both sides.

| Group | Requests | Cases |
| --- | ---: | --- |
| `user-directory` | 35 | Empty and ordered GET /api/users, PATCH role changes including promotion, DELETE, readbacks, missing users, invalid roles, self and last-owner restrictions |
| `service-settings` | 46 | GET and POST /api/config, signup bonus, paired rent and currency, heat months, invalid update mode, tariff save, stale precondition, clear and readbacks, empty credential health and service clears |
| `worker-health` | 62 | GET /api/layers, runtime choices and resets, filtering and duplicate inventory, isolation and gVisor reports, self-test acknowledgement, isolation status, missing and report-only workers, denials |
| `restore` | 17 | Ten bodyless denials, two owner POST /api/restore/upload previews and five owner POST /api/restore selection errors |
| `api-docs` | 11 | Two owner GET /api/openapi.json documents and denials for that route and GET /api/docs, excluding the anonymous page redirect |

## Comparison

[check.py](check.py) uses [server-http](../server-http/check.py) to verify
CashPilot `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` before importing the
app, check expected HTTP status and JSON content type on each side, and
compare complete decoded bodies. Numeric spellings compare by decimal value.
Object order is immaterial. Array order, types, omitted fields and nulls
matter. Duplicate keys and non-finite numbers fail. Disagreements identify
the request and first differing JSON path and produce a nonzero exit.

The same helper attributes results to the [route inventory](../http/routes.jsonl).
A route needs a matched 2xx response for `success=1` and all recorded cases
matched for `full=1`. Two operations have no recorded success.

## Inputs and isolation

The [Tower binary](../../apps/settings-replay/src/main.rs) accepts a JSON
array of synthetic scenarios on stdin and emits a flat, ordered array of
`[status, content_type, body_text]` triples. Each scenario selects one fresh
router with the group's own fixture. Each step injects a trusted caller of
UID 1 when a role is present. Router clones retain writes within the scenario.

```json
[{"group":"user-directory","fixture":{"users":[
  {"id":4,"username":"alpha","role":"viewer","created_at":"2025-01-04 00:00:00"}
]},"steps":[
  {"method":"PATCH","path":"/api/users/4","role":"owner","body":{"role":"writer"}},
  {"method":"GET","path":"/api/users","role":"owner"},
  {"method":"DELETE","path":"/api/users/4","role":"viewer"}
]}]
```

[reference.py](reference.py) regenerates only the selected fixed cases in
a separate process. It uses HTTPX ASGI transport without lifespan or redirects.
The [control replay's isolation helper](../control-http/reference.py) blocks
network operations, subprocesses, filesystem writes and disk databases.
The original scenarios use a fresh named in-memory SQLite database with
just public user columns and settings, including the second tariff connection.
The empty service scenario blocks database connections.

## Success boundaries

Use `--group restore` to compare both restore routes. Each side receives an
empty upload request. The ASGI staging adapter supplies a plain text sample
to the byte counter and SHA-256 calculation, a memory sink, an observed
header and a deterministic upload ID. Tower receives the corresponding
metadata. The pinned handler looks up the catalog, calculates the preview
and retains the upload for subsequent selections. The comparison includes
the entire JSON response, including the ID, digest, mount, worker order,
reasons and history. It excludes archive parsing, file I/O and expiry.

- An unknown MystNodes sample exercises an eligible worker, an offline
  worker, an old worker and two excluded devices. Selections check the
  missing upload (404), offline destination (409), excluded destination
  (404) and service name confirmation prompt (400).
- A known Anyone Protocol sample links an export from a removed worker
  to another backup restored on a running worker. Selecting a different
  worker returns the identity conflict (409).

The empty service scenario declares a single field name without any stored
value, presence flag or timestamp. It uses the pinned handlers and report
calculation with empty configuration, timestamps and collector alerts.

- GET `/api/credentials/health` expects an empty array for viewer, writer
  and owner, including an owner read after two clears. Anonymous requests
  expect 401 and fleet and reader requests expect 403.
- DELETE `/api/config/{slug}` expects `{"status":"cleared"}` twice for
  the owner of the empty `sample` service and 404 for `missing`. Anonymous
  requests expect 401 and fleet, reader, viewer and writer expect 403.
  The reference checks the selected key names and discards the request
  at the storage boundary. No deployment exists and removal is blocked.

The worker cases exercise the pinned ASGI server handler and its worker proxy.
An in-process adapter checks the downstream POST path, timeout and JSON input.
Tower uses the sibling worker router. The existing report cases run the pinned
Python calculations for complete, partial and exposed isolation reports and
missing, passing and failed runtime reports. No probes run.

- POST `/api/workers/7/secure-vm/selftest` compares the server's response to
  an observed acceptance. The adapter supplies the worker acknowledgement
  `{"status":"asked"}` at the transport boundary. Tower derives it from the
  synthetic worker flags. This covers server forwarding only. No host request
  is written and no self-test result is implied.
- POST `/api/workers/7/isolation` checks the server-generated
  `{"enable":true}` and compares the entire status for empty and mixed
  inventories. The pinned `lan_fence` helpers project a private in-memory
  state with a fixed timestamp, duplicate names and overlapping running and
  stopped entries. No enable or firewall operation runs.
- Both worker routes also cover a missing worker (404) and a report-only
  worker (503) before dispatch.
- GET `/api/openapi.json` uses FastAPI's `get_openapi` with the pinned
  documentation router, alone and alongside a synthetic operation. Tower
  receives an independent schema fixture that includes both hidden routes.
  The comparison checks their exclusion and preservation of response and
  extension metadata. It does not check the full CashPilot schema.

## Unsupported successes

GET `/api/docs` renders a themed HTML page in Python and a standalone page
in Tower. The full bodies differ, so the replay keeps the JSON denials and
gives no credit for a partial page match. POST `/api/restore` checks a
nonempty passphrase and password and requires step-up before dispatch.
An inert worker result alone cannot reach the successful receipt. The
replay supplies neither input and blocks dispatch. The separate Tower
receipt tests do not count toward ASGI comparisons.

The development build returns the unavailable-command message. Caller lookup,
session effects, collection and consent checks are inert. Authentication,
populated credential reports, secret handling, persisted service removal,
real workers, host changes and headers beyond Content-Type are outside this comparison.
