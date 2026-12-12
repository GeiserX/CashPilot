# Offline metadata HTTP differential

Run from the integrated candidate's `rust/` directory on a disposable offline
Linux runner with the updated workspace lockfile, cached Cargo dependencies and
a Python 3.13 environment provisioned from the pinned server lockfile. The
example assumes the trusted server export and its environment in `../../server`.

```sh
cargo test --offline --locked -p cashpilot-metadata-replay
cargo build --offline --locked -p cashpilot-metadata-replay
../../server/.venv/bin/python -IB compat/metadata-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-metadata-replay
../../server/.venv/bin/python -IB compat/metadata-http/check.py \
  --source ../../server --suite all
```

The debug binary is the default. Use `--group score-history` or another
group below to narrow a run. The full matrix has 297 comparisons across 28
operations. `--suite ready` selects the original 189 cases, 72 inventory
comparisons and 26 supporter comparisons. `--suite incomplete` selects the
same 10 regressions.

| Group | Ready | Incomplete | Scope |
| --- | ---: | ---: | --- |
| `proxy-directory` | 110 | 0 | Empty and populated lists, create and edit projections, invalid forms, delete conflicts, copy needs and refusals, copy status and retirement, usage reset and readback. |
| `compose` | 18 | 6 | Single, all and multi-service exports. Empty selections, missing image, retired service, unknown worker, architecture validation and error precedence. |
| `score-history` | 28 | 1 | Empty, disabled and local scores, owner visibility of static and rotating proxy labels, phone filtering, empty checks inventory, known and unknown refresh labels. |
| `supporter` | 59 | 0 | Empty, stale, named and unnamed views, owner saves and replacements, denied and invalid writes, removal and readback. |
| `identity-metadata` | 30 | 1 | Empty and populated lists, empty reuse and unknown field, incomplete addition, retained active row, retired row removal and repeated DELETE. |
| `enrollment` | 42 | 2 | Presence and origin booleans, empty and newest-first lists, expiry at the exact deadline, live, used and revoked details, worker association, revocation with readback, unconfigured and invalid forms. |

## Comparison and regressions

[check.py](check.py) uses the [shared checker](../server-http/check.py) to
verify the CashPilot export at `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`
before launching the private ASGI process. Each response must have its
recorded status and exact Content-Type. The JSON comparison checks complete
decoded values, including types, missing fields, nulls and array order.
Object order is immaterial. Numbers compare by decimal value. Duplicate
keys and nonfinite values fail. Successful Compose responses must be nonempty
`text/plain; charset=utf-8` and byte-identical, including comments and
whitespace. A mismatch reports the case and first JSON path or byte offset.

The shared coverage helper maps requests to [routes.jsonl](../http/routes.jsonl).
A matched 2xx is required for `success=1`. All recorded cases for the operation,
including incomplete cases, must match for `full=1`. Denials and validation
errors alone earn neither. No expected difference is rewritten or waived.

The ten regressions cover exact Compose comments and YAML, validation
fields, the empty identity placeholder and enrollment validation order.
The enrollment fixture accepts empty location fields only. Missing score
labels in an empty object preserve the empty input in the error. Unrecognized
request properties are never copied into responses.

## Replay protocol

[inputs.json](inputs.json) is the shared allowlist of named fixtures and
requests. Each request tuple contains a method, a relative path and optionally
a JSON body. [cases.py](cases.py) selects roles, order and expected statuses.
The [Tower adapter](../../apps/metadata-replay/src/main.rs) embeds the inputs.
Its stdin accepts group, fixture and request names. A role of null omits the
caller. Other roles are owner, viewer, writer, reader and fleet, with UID 1.
Each scenario starts a fresh router. Clones share writes inside the scenario.

```json
[{"group":"supporter","fixture":"named","steps":[
  {"request":"read","role":"owner"},
  {"request":"remove","role":"viewer"},
  {"request":"remove","role":"owner"},
  {"request":"read","role":"owner"}
]}]
```

Pipe the array to `target/debug/cashpilot-metadata-replay`. The result is
a flat array of `[status, content_type, body_text]` triples. The example
expects 200, 403, 200 and 200, ending in an empty view. Rebuild the binary
after editing the public inputs.

## Reference boundaries

[reference.py](reference.py) selects the same fixed cases independently.
It loads original route decorators, handlers, validation errors and role
guards from the verified source into fresh FastAPI apps. HTTPX uses ASGI
transport without redirects or lifespan. The [runtime audit hook](../runtime/reference.py)
blocks network operations, subprocesses and SQLite connections. Additional
guards block filesystem writes. The harness omits server startup, middleware,
authentication, sessions, production storage, auditing and headers beyond
Content-Type. It supplies in-memory row observations, including the delete and
revoke decisions, and a fixed UTC enrollment clock. No worker is contacted.

- Proxy rows have no targets. The five added operations cover copy needs,
  addition, status changes, retirement and usage reset. Each includes
  anonymous and non-owner denials, a missing row and successful projections.
  The source computes requirements, refusals, acknowledgements, cap changes
  and public views. Synthetic records supply volume names. Exact row, worker
  and service IDs select final outcomes in memory. Retirement covers both a
  confirmed removal and an orphan. There are no probes, pending outcomes,
  worker actions, identity writes or successful imports.
- Only `create-row` and `edit-row` in the `edits` fixture supply prevalidated
  public fields to the source handlers. These compare storage, cap dates and
  readback. Target validation is outside their scope. The pinned validator
  still handles the missing name, bad kind and blank edit.
- Compose uses two invented preview images and the pinned generator. Nothing
  is executed, installed or deployed.
- Score inputs use opaque `exit-*` labels. The reference recognizes a small
  fixed set instead of parsing addresses. The pinned score function computes
  the local result from worker hints without Rust's assessment fixture.
  Settings use source IDs as public labels and absent tables. Refresh has an
  inert queue. Remote answers, budgets, caches and real providers are excluded.
- Both routers receive `{"key":true}` for the supporter `save` form. This
  boolean selects a prevalidated public candidate from the fixture. The pinned
  owner guard, PUT handler, name cleanup and view run unchanged. The reference
  substitutes public observations and stores only an `initial` or `candidate`
  label in memory. Checks cover replacement, repeat saves, readback, removal
  and unchanged state after refusal. Success covers public metadata only.
  No credential handling, verification or activation runs.
- Identity rows contain public field names and no values. No change, reveal,
  export, successful addition or populated reuse is attempted. Enrollment
  uses public IDs and configuration booleans only. Creation, probing, commands
  and real enrollment are excluded.
