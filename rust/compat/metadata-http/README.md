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
group below to narrow a run. The default `--suite ready` selects 189 requests.
`--suite incomplete` selects 10 additional comparisons with known differences.
`--suite all` runs all 199. Both latter runs are expected to exit nonzero
while differences remain. These counts describe inputs across 23 operations.
They do not establish a match.

| Group | Ready | Incomplete | Scope |
| --- | ---: | ---: | --- |
| `proxy-directory` | 38 | 0 | Empty and populated GET /api/proxies with usage, copies and rotation. Missing name, bad kind, missing import text, missing PATCH target, DELETE conflicts, removal and readback. |
| `compose` | 18 | 6 | Single, all and multi-service exports. Empty selections, missing image, retired service, unknown worker, architecture validation and error precedence. |
| `score-history` | 28 | 1 | Empty, disabled and local scores, owner visibility of static and rotating proxy labels, phone filtering, empty checks inventory, known and unknown refresh labels. |
| `supporter` | 33 | 0 | Empty, stale, named and unnamed public views, invalid and absent PUT bodies, repeated removal and readback. |
| `identity-metadata` | 30 | 1 | Empty and populated lists, empty reuse and unknown field, incomplete addition, retained active row, retired row removal and repeated DELETE. |
| `enrollment` | 42 | 2 | Presence and origin booleans, empty and newest-first lists, expiry at the exact deadline, live, used and revoked details, worker association, revocation with readback, unconfigured and invalid forms. |

## Comparison and known differences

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

- The four successful Compose previews use a shorter Rust header. YAML
  serialization can also differ. The checker preserves both complete bodies.
- Two Compose validation failures and a missing refresh field have different
  422 details. The pinned handler keeps the rejected JSON input on these paths.
- The populated ledger has no device values. Python masks absence as `...`
  while Rust currently emits an empty string.
- The two configured enrollment POSTs include empty strings for both required
  location fields. Python reaches name or mode validation and returns 400.
  The narrower Rust metadata form rejects the extra fields with 422. The two
  sides receive the same JSON. No form can reach issuance in the reference.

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
transport without redirects or lifespan. The [heartbeat audit hook](../heartbeat-http/reference.py)
blocks network operations, subprocesses and SQLite connections. Additional
guards block filesystem writes. The harness omits server startup, middleware,
authentication, sessions, production storage, auditing and headers beyond
Content-Type. It supplies in-memory row observations, including the delete and
revoke decisions, and a fixed UTC enrollment clock. No worker is contacted.

- Proxy rows have no targets. Compose uses two invented preview images and
  the pinned generator. Nothing is executed, installed or deployed.
- Score inputs use opaque `exit-*` labels. The reference recognizes a small
  fixed set instead of parsing addresses. The pinned score function computes
  the local result from worker hints without Rust's assessment fixture.
  Settings use source IDs as public labels and absent tables. Refresh has an
  inert queue. Remote answers, budgets, caches and real providers are excluded.
- Supporter verification is a public observation. The original projection and
  name cleanup run with a presence label. No valid save, cryptography or
  credential material is exercised.
- Identity rows contain public field names and no values. No change, reveal,
  export, successful addition or populated reuse is attempted. Enrollment
  uses public IDs and configuration booleans only. Creation, probing, commands
  and real enrollment are excluded.
