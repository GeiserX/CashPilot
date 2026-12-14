# CashPilot access pages

`routes()` returns an in-process Axum router. Disable the default `ssr` feature to use `Operation::decide`, `Role`, `Outcome` and `Decision` from Desktop without Axum or Leptos.

| Operation | Presentation |
| --- | --- |
| GET /login | First run redirects to `/onboarding` before checking the role. A signed-in role redirects to `/`. Otherwise show the sign-in page. |
| GET /register | First run requires a private network. Later only an owner sees the add-user page. Other roles redirect to `/login`. |
| POST /login | `login_accepted` redirects to `/`. `login_denied` renders 401. `captcha_missing`, `captcha_rejected` and `captcha_unavailable` render 400. `rate_limited` returns 429 JSON. |
| POST /register | First run requires a private network and `owner_created` for a redirect to `/setup`. Later an owner with `viewer_added` goes to `/settings`. Role and network denials return 403 JSON before considering the outcome. |
| POST /logout | `logout_complete` redirects to `/login`. |

All redirects use 303. Registration outcomes `invalid_username`, `mismatch`, `too_short` and `taken` render 400. First-run outcomes `setup_denied` and `setup_rearmed` return 403 JSON. `setup_conflict` returns 409 JSON. `owner_conflict` renders 409 with the first-run title and a sign-in link, omitting the setup prompt.

## Replay

Send the method, path and optional headers through Tower with an empty body. Insert `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` from the example envelopes as request extensions. Only the host supplies these observations.

- Missing caller returns 401. Use `anonymous` for signed out. The shared roles `owner`, `writer`, `viewer` and `reader` represent signed-in callers. Unknown roles have no privileges. The synthetic uid is unused.
- `has_any_users` defaults to true for page selection. POST /register requires an explicit boolean for an outcome to apply. `private_network` defaults to false. `base_path` is an optional local mount. Invalid mounts fall back to the root.
- `identity_outcome` is a single string reporting the final identity-service decision, including any setup checks. Missing, malformed or incompatible POST outcomes return 503 JSON after the role and network gates. This is the adapter's fail-closed fallback.

```json
{
  "method": "GET", "path": "/login",
  "headers": {"Accept-Language": "es"},
  "caller": {"uid": 0, "role": "anonymous"},
  "fixture": {"has_any_users": true, "base_path": "/demo"},
  "expect": {"status": 200, "contains": ["Iniciar sesión", "/demo/login"]}
}
```

```json
{
  "method": "POST", "path": "/register",
  "caller": {"uid": 0, "role": "anonymous"},
  "fixture": {"has_any_users": false, "private_network": true, "identity_outcome": "owner_created"},
  "expect": {"status": 303, "location": "/setup"}
}
```

```json
{
  "method": "POST", "path": "/register",
  "caller": {"uid": 0, "role": "viewer"},
  "fixture": {"has_any_users": true, "identity_outcome": "viewer_added"},
  "expect": {"status": 403, "json": {"detail": "Only owners can add users"}}
}
```

## Evidence and limits

The route inventory is in `compat/http/routes.jsonl`. The pinned server at `c3c833f` supplies `app/routers/auth.py`, `app/deps.py`, `app/login_rate_limit.py`, `app/templates/auth.html` and the base path, setup and CAPTCHA tests. Rendering uses the shipped `app/i18n` catalogs at runtime via the checkout layout supported by `cashpilot_catalog_api::shipped_services`. Language follows `Accept-Language` with English fallback. The theme is the pinned default, classic.

Controls are disabled and empty. There is no form parsing, credential or setup-value handling, identity verification, account change, cookie or session access, provider interaction, listener or persistence. The adapter presents reported errors and redirects only. CAPTCHA widgets, recovery instructions, external links, scripts, live language changes and static asset delivery are omitted.
