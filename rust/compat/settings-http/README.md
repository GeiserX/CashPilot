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
select a single group. [cases.py](cases.py) defines 141 requests across 15
operations. Counts describe the inputs. A match requires running both sides.

| Group | Requests | Cases |
| --- | ---: | --- |
| `user-directory` | 35 | Empty and ordered GET /api/users, PATCH role changes including promotion, DELETE, readbacks, missing users, invalid roles, self and last-owner restrictions |
| `service-settings` | 32 | GET and POST /api/config, signup bonus, paired rent and currency, heat months, invalid update mode, tariff save, stale precondition, clear and readbacks |
| `worker-health` | 55 | GET /api/layers, runtime choices and resets, filtering and duplicate inventory, isolation and gVisor reports, missing and report-only workers, denied self-test and isolation changes |
| `restore` | 10 | Denied POST /api/restore and /api/restore/upload with empty bodies |
| `api-docs` | 9 | Denied GET /api/openapi.json and /api/docs, excluding the anonymous page redirect |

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
matched for `full=1`. Six operations have denial coverage only.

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
A fresh named in-memory SQLite database holds just public user columns and
settings for each scenario, including the second tariff connection. Only
public settings are used and the response's presence map stays empty.

The report adapter calls the pinned Python report calculations with synthetic
inventory, findings and observations. Tower uses the sibling worker router.
The cases cover complete, partial and exposed isolation reports plus missing,
passing and failed runtime reports. No probes run. The development build
returns the unavailable-command message. Caller lookup, session effects,
collection and consent checks are inert. Authentication, credentials,
secret handling, uploads, restore execution, host changes, real workers,
owner documentation rendering and headers beyond Content-Type are outside
this comparison.
