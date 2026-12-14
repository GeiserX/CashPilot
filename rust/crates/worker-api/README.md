# In-process worker replay

`cashpilot-worker-api` assembles the routes defined in
`app/worker_api.py` at CashPilot revision `c3c833f4`. The
[HTTP baseline](../../compat/http/README.md) records the worker's 45
method and path pairs. Use invented observations only. Keep this router
out of production.

## Request inputs

Call `routes()` once and use Tower `oneshot` on a clone for each request.
Insert `Fixture(value)` into the request extensions to supply the route's
synthetic observations. Insert the separate `Authorized` marker only for an
accepted caller. The harness makes that decision independently for every
request. Headers, query parameters, body fields and fixture data cannot
supply the marker.

`GET /api/health` is public. The generated documentation paths
`/openapi.json`, `/docs`, `/docs/oauth2-redirect` and `/redoc` accept public
GET and HEAD. All other worker operations, including `GET /`, require the
marker. A missing marker returns 401 with the English detail
`Invalid API key`. The gate runs before handler extraction, so a malformed
unauthorized request may receive 401 where FastAPI would validate first.
The harness assumes a configured worker. Enrollment, key comparison,
rotation and the unconfigured-key 503 are outside this replay.

## Example

From the integrated Rust workspace, run the example with a trusted JSON
array on stdin. Each probe gets its own fixture and authorization decision.

```sh
cargo run --quiet --locked -p cashpilot-worker-api --example replay <<'JSON'
[
  {"method":"GET","path":"/api/containers","body":null,"fixture":{"inventory":{"cache":{"entries":[{"slug":"demo","status":"running"}]}}},"authorized":true},
  {"method":"GET","path":"/","body":null,"fixture":{},"authorized":false},
  {"method":"HEAD","path":"/docs","body":null,"fixture":{},"authorized":false}
]
JSON
```

The expected output is one array in request order.

```json
[
  {"status":200,"body":[{"slug":"demo","status":"running"}]},
  {"status":401,"body":{"detail":"Invalid API key"}},
  {"status":200,"body":null}
]
```

A null or omitted request body sends no bytes. Other values are encoded
as JSON. Omitted authorization defaults to false. The example decodes
JSON responses, preserves other UTF-8 text such as HTML as a string and
reports an empty response as null. It uses no listener, credentials,
containers or live worker services.

The health route uses the [shared worker observations](../health/README.md)
under `health` in the fixture. Missing or invalid observations produce 503.
The wallet route covers refusals only. Even an authorized replay has no
owner confirmation and cannot access or return wallet material.
