# Worker documentation replay

The worker at `c3c833f` constructs FastAPI with the title `CashPilot Worker`, the build version and the default documentation settings. The separate dashboard app disables these defaults. All four worker paths accept public GET and HEAD. A HEAD response keeps the GET media type and byte length and has an empty body.

## Optional fixture inputs

With `{}` all routes are enabled at the app root and the version is `dev`. The following synthetic configuration mounts the app under a prefix and disables only the redirect.

```json
{"docs":{"root_path":"/worker/","version":"1.2.3","swagger_ui_oauth2_redirect_url":null}}
```

- `version` is the raw build string. Whitespace is trimmed and blank values fall back to `dev`.
- `root_path` is the trusted ASGI mount prefix, with trailing slashes removed. Requests use app-relative paths. The link to `/openapi.json` uses the prefix. A nonempty prefix adds a schema server unless `root_path_in_servers` is false.
- Omit the URL fields for the pinned defaults. Set one to null or an empty string to simulate a disabled FastAPI constructor setting. Disabling `openapi_url` hides all four routes. Disabling `docs_url` hides both `/docs` and its redirect. Disabling `redoc_url` hides only `/redoc`. Disabling `swagger_ui_oauth2_redirect_url` hides the redirect. Disabled GET and HEAD return 404.

## The pages

FastAPI's `/docs` and `/redoc` load Swagger UI, ReDoc, fonts and an icon from other sites. Here both routes serve one plain HTML page, written from the same schema as `/openapi.json`. It lists every operation with its parameters, and every model with its fields. It has no script, so it cannot send a request. Its Content-Security-Policy allows no load at all. `/docs/oauth2-redirect` keeps FastAPI's document, which loads nothing.

## Evidence and limits

The [route contract](../../compat/http/routes.jsonl) and [model contract](../../compat/http/models.jsonl) supply the 37 visible operations and 11 worker input models. Function names, parameter order and docstrings come from the pinned worker source. FastAPI 0.165.0 supplies two validation components and the redirect document. The schema follows the declared annotations, including the cases where manual reads leave a body out of OpenAPI. No response document can be injected.

The replay covers the four fixed paths only. It does not remap custom URLs, follow slash redirects, fetch assets, execute embedded scripts or generate transport headers such as Date and Server. The JSON serializer may reorder keys. The tests check the route inventory, selected schema details, the reference pages, the redirect document's digest, and GET/HEAD headers. A full runtime comparison with FastAPI and Pydantic has not been performed.
