# Owner API reference

`cashpilot_api_docs_api::routes()` returns an in-process Axum router. The host
injects `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` as
request extensions. Only the resolved role `owner` passes. Omit the caller for
anonymous requests.

| GET route | Owner | Anonymous | Other roles |
| --- | --- | --- | --- |
| `/api/openapi.json` | 200 JSON | 401 JSON | 403 JSON with separate reader and fleet details |
| `/api/docs` | 200 HTML | 303 to `/login` | 403 JSON requiring owner access |

Both successes set `Cache-Control: no-store`. Checks precede schema decoding.
The page uses native details, a local download link and no scripts or assets.
No listener, outbound requests, session logic or persistent state are involved.

## Schema provenance

CashPilot `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` registers these hidden
routes in `app/main.py`. Both handlers in `app/routers/api_docs.py` consume
`request.app.openapi()`, FastAPI's document for the registered application.
The host supplies its synthetic equivalent in `fixture.schema`. The static
`compat/http/routes.jsonl` confirms the routes and exclusions but lacks the
complete generated schema. This crate neither imports the app nor infers an
OpenAPI document from the route list.

Use only synthetic public schema data. `schema::OpenApi::from_fixture` requires
a 3.x version, nonempty `info.title` and a paths object. It drops both hidden
paths and preserves the other schema metadata. Missing or invalid document
input yields a local 500 for the owner. This is a fixture error convention.
`OpenApi::groups` projects typed operations and component models for the page.
It sorts groups and paths, places non-API pages last, uses GET, POST, PUT,
PATCH, DELETE order, and preserves first media type and field order.

The role checks and unprefixed anonymous redirect follow `app/deps.py` and
`app/base_path.py`. Rendering follows `app/templates/api_docs.html` and
`tests/test_openapi_owner_only.py`. The bundled `src/messages.json` contains
the pinned `app/i18n/*.json` entries for `apidocs.*` except the fetch prompt,
the Settings label and four guard messages, including translation stamps.
The page accepts optional `fixture.base_path` for local links and
`fixture.preferences.language` ahead of Accept-Language. The standalone page
omits the full theme, cookie and preference writes, proxy handling and the
absolute curl example. The schema projection targets FastAPI's emitted subset.

## Replay with Tower

Each object describes a GET request. Set the extensions from `caller` and
`fixture`, omitting a null caller. The first fixture also works with the JSON
route. The remaining cases cover denial and redirect.

```json
[
  {
    "path": "/api/docs",
    "caller": {"uid": 7, "role": "owner"},
    "fixture": {
      "schema": {
        "openapi": "3.1.0",
        "info": {"title": "Example", "version": "1"},
        "paths": {"/api/health": {"get": {"summary": "Api Health", "responses": {"200": {"description": "OK"}}}}}
      }
    },
    "status": 200
  },
  {
    "path": "/api/openapi.json",
    "caller": {"uid": 8, "role": "reader"},
    "fixture": {},
    "status": 403,
    "detail": "Read-only token"
  },
  {
    "path": "/api/docs",
    "caller": null,
    "fixture": {},
    "status": 303,
    "location": "/login"
  }
]
```

`tests/routes.rs` exercises both routes via Tower with synthetic requests.
