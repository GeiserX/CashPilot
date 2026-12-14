# CashPilot HTTP compatibility baseline

Run from `rust/compat/http` with Python 3.12 or later. The default check reads the checkout starting at `Path(__file__).resolve().parents[3]`. It imports no CashPilot code, opens no sockets and starts no services.

```sh
python3 check.py
python3 -B negative.py
```

The initial fixtures come from commit `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`. To reproduce them from another directory, supply the CashPilot repository and SHA. These commands only read Git objects.

```sh
rev=c3c833f44ac80b9286c31cd9650ce6cd307e5ebf
python3 check.py --source "$CASH_PILOT_ROOT" --revision "$rev"
python3 -B negative.py --source "$CASH_PILOT_ROOT" --revision "$rev"
```

A difference prints a unified diff and exits nonzero. Only use `--capture` to replace the three JSONL files after deciding to change the baseline. Review the diff before accepting it. The negative checks mutate in-memory source copies, including method, path, router prefix, nested mount, stacked decorator, worker docs, request type, query default, manual body key, heartbeat response, status and validation envelope.

## What the fixtures establish

These are **static source findings**. No response was observed over HTTP. Each JSONL line contains one keyed record.

* `routes.jsonl` follows registration order, including 51 operations from 14 included routers. The 177 server pairs comprise 172 ordinary decorated operations, one conditional metrics operation and four mount pairs. The 45 worker pairs comprise 37 decorated operations and eight inferred framework documentation pairs. The 24 server pairs under `/fleet`, `/api/fleet` and `/api/workers` are included in the server total. The worker API is a separate application.
* `models.jsonl` preserves field annotations, default expressions, constraints, configuration and inheritance. Its 41 declarations include nested models and the outbound Desktop deploy model. A field without a default is required. `Field(...)` without a default or factory can also be required. A nullable type alone does not make a field optional. A single body parameter's Python name does not wrap the JSON object.
* `validation.jsonl` records both apps' request validation handlers and their 422 envelope. Validation, middleware, authorization, proxy behavior and exception translation can change the result of a request.

`request` lists declared bindings. `reads` lists manual reads seen in the handler and selected helpers, including headers, streams and possible JSON keys. `output` is the return annotation or explicit response model. `default` is the declared or framework default status, even on endpoints returning only redirects. `signals` records direct response constructions, status assignments and HTTP exception sites. `helper_signals` adds sites from request-forwarding functions, dependencies and selected return helpers. Both are partial. A caught exception can appear, and a response from a deeper function can be absent.

`shapes` contains structural hints from literals, collections and updates. A bare key has unknown type, `+` denotes a write, `item` a shared enrollment view, `*` a computed key or spread, and `?` an unknown. These hints do not establish required fields, a status-to-body mapping, value semantics or all branches. They omit response values. Broad dictionary annotations and forwarded results still need behavioral tests, including when some keys are known.

The `gaps` entries identify hidden routes, manual inputs, opaque outputs, dynamic statuses, inferred framework behavior and file-dependent responses. In particular, `/metrics` depends on `CASHPILOT_METRICS_ENABLED`. The static mount is represented by GET and HEAD on a wildcard. The locale mount contains a Starlette route with GET and implicit HEAD. The worker keeps the framework's OpenAPI, Swagger, OAuth redirect and ReDoc defaults. No automatic HEAD is assumed for FastAPI GET decorators. Paths are relative to the app before reverse proxy prefixes.

## Runtime cross-check

In an existing isolated CashPilot test process with both applications already loaded, put this folder on the Python import path and export the following metadata. Keep the export outside the fixture directory. Importing the applications themselves can initialize local state, so the checker leaves that to the test harness.

```python
import json
from pathlib import Path

from check import runtime_snapshot
from tests.route_enumeration import all_routes

# main and worker_api are the already loaded app modules.
snapshot = runtime_snapshot(main.app, worker_api.app, all_routes())
Path("http-runtime.json").write_text(json.dumps(snapshot, sort_keys=True), encoding="utf-8")
```

Run `python3 check.py --runtime /path/to/http-runtime.json` against the same source. It compares registration sets, mounted locale methods, static mount presence, schema visibility, parameter locations and names, declared body presence and OpenAPI success codes. Metrics may be enabled or disabled. The export contains no sample payloads. This checks runtime metadata only. It cannot verify handler execution, middleware or HTTP bodies.

## Source evidence and boundaries

* `tests/route_enumeration.py` documents pathless FastAPI include placeholders. The static check follows actual `include_router` calls. The runtime export uses the project's route helper plus OpenAPI to cross-check visible operations.
* `tests/test_openapi_owner_only.py` describes the owner schema and docs exclusions. `tests/test_every_route_rejects_anonymous.py` explains why static guard detection cannot prove authorization.
* `tests/test_workers.py` distinguishes the minimal phone heartbeat from Desktop features and checks fleet summary counts. `tests/test_ui_health_endpoint.py` and `tests/test_worker_docker_health.py` specify healthy and degraded bodies. `tests/test_worker_api_coverage.py` covers worker rejection and deploy conflicts. These are upstream assertions read as source, with no claim that the tests ran here.

The extractor targets this tree's registration patterns. New factories, aliases, middleware, dynamically computed routes and model validators can require additional extraction or behavioral coverage. Unknown registration patterns encountered by the checker should be reviewed before recapture.
