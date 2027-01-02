# HTTP compatibility

The [inventory test](../../crates/application-replay/tests/inventory.rs) checks
dispatch against the pinned registrations. The [HTTP replays](recordings/README.md)
check responses. The [coverage report](../coverage/README.md) keeps those
measurements separate.

## What the fixtures establish

These are **static source findings**. No response was observed over HTTP. Each JSONL line contains one keyed record.

* `routes.jsonl` follows registration order, including 51 operations from 14 included routers. The 177 server pairs comprise 172 ordinary decorated operations, one conditional metrics operation and four mount pairs. The 45 worker pairs comprise 37 decorated operations and eight inferred framework documentation pairs. The 24 server pairs under `/fleet`, `/api/fleet` and `/api/workers` are included in the server total. The worker API is a separate application.
* `models.jsonl` preserves field annotations, default expressions, constraints, configuration and inheritance. Its 41 declarations include nested models and the outbound Desktop deploy model. A field without a default is required. `Field(...)` without a default or factory can also be required. A nullable type alone does not make a field optional. A single body parameter's Python name does not wrap the JSON object.
* `validation.jsonl` records both apps' request validation handlers and their 422 envelope. Validation, middleware, authorization, proxy behavior and exception translation can change the result of a request.

`request` lists declared bindings. `reads` lists manual reads seen in the handler and selected helpers, including headers, streams and possible JSON keys. `output` is the return annotation or explicit response model. `default` is the declared or framework default status, even on endpoints returning only redirects. `signals` records direct response constructions, status assignments and HTTP exception sites. `helper_signals` adds sites from request-forwarding functions, dependencies and selected return helpers. Both are partial. A caught exception can appear, and a response from a deeper function can be absent.

`shapes` contains structural hints from literals, collections and updates. A bare key has unknown type, `+` denotes a write, `item` a shared enrollment view, `*` a computed key or spread, and `?` an unknown. These hints do not establish required fields, a status-to-body mapping, value semantics or all branches. They omit response values. Broad dictionary annotations and forwarded results still need behavioral tests, including when some keys are known.

The `gaps` entries identify hidden routes, manual inputs, opaque outputs, dynamic statuses, inferred framework behavior and file-dependent responses. In particular, `/metrics` depends on `CASHPILOT_METRICS_ENABLED`. The static mount is represented by GET and HEAD on a wildcard. The locale mount contains a Starlette route with GET and implicit HEAD. The worker keeps the framework's OpenAPI, Swagger, OAuth redirect and ReDoc defaults. No automatic HEAD is assumed for FastAPI GET decorators. Paths are relative to the app before reverse proxy prefixes.
