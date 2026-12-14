# CashPilot pages

In-process Axum adapter for the nine GET entries in `compat/http/routes.jsonl`.
With default features disabled, Desktop can use `navigation::{Page, Role, Decision, Navigation}` alone. `Page::decide` selects a screen, redirect or rejection. `Role::navigation` supplies ordered tabs and the separate owner action.

| GET | Result with a trusted caller |
| --- | --- |
| `/onboarding` | 303 to `/login` when users exist, otherwise the standalone welcome and ranked provider links |
| `/` | Dashboard frame and the shared read-only dashboard when data is supplied |
| `/setup`, `/catalog`, `/fleet` | Provider selection, catalog filters and fleet observations |
| `/settings`, `/payouts`, `/activity` | Owner preferences, payouts and activity observations, otherwise 403. Settings retains the import anchor |
| `/import` | Owner 307 to `/settings#set-import` with `Cache-Control: no-store`, otherwise 403 |

## Replay

Call `routes()` with an Axum request. Insert `Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)` as request extensions. The examples below map `caller` and `fixture` to those extensions. Send `method`, `path` and optional `headers` through Tower. The example envelope is for the host only. There is no HTTP input body.

```json
{
  "method": "GET", "path": "/",
  "caller": {"uid": 42, "role": "viewer"},
  "fixture": {
    "base_path": "/demo",
    "preferences": {"language": "es", "theme": "sunrise"},
    "dashboard": {
      "summary": {"total": 12.5, "totalKnown": true, "displayCurrency": "EUR"},
      "services": [{"name": "Example", "status": "running", "balance": 0, "currency": "USD"}]
    }
  },
  "expect": {"status": 200, "contains": ["Panel", "12,50 EUR", "0,00 USD"]}
}
```

```json
{
  "method": "GET", "path": "/import",
  "headers": {"Accept-Language": "es"},
  "caller": {"uid": 42, "role": "writer"},
  "fixture": {"preferences": {"language": "ar"}},
  "expect": {"status": 403, "json": {"detail": "Se requiere acceso de propietario"}}
}
```

The host requires a caller on **all nine** routes, including first run. Missing callers get 401. Only the exact role `owner` gets owner access. The host supplies preferences for this caller, with no account lookup. All fixture fields are optional.

- `has_any_users` defaults to true. Set it to false for first run. Onboarding ignores account preferences.
- `base_path` is the host's prevalidated local mount. Invalid path syntax falls back to the root. Send the unprefixed request path.
- `preferences.theme` falls back to the built-in default. Supported `preferences.language` wins over the last `cp-lang` preference and then `Accept-Language`. Only a changed saved language mirrors to `cp-lang`. Denials use the request language before reading preferences.
- `dashboard` uses `cashpilot_dashboard::Dashboard`. Absent or invalid data leaves the heading alone. No totals or service observations are synthesized.

- `screen` accepts the corresponding [catalog](../catalog-ui/fixtures/catalog.json), [fleet](../fleet-ui/fixtures/screens.json) or [preferences](../preferences-ui/fixtures/screens.json) data. The host supplies authorized observations for each page. Settings falls back to the caller’s own preferences. Catalog and setup accept `q`, `category` and repeated `service` query parameters. Only owners may select services, and selection never starts a deployment.

## Evidence and limits

Pinned CashPilot `c3c833f` supplies `app/routers/pages.py`, the GET and provider helper in `app/routers/auth.py`, the page templates and `app/themes.json`. The adapter reads shipped messages, themes and public service metadata in the checkout layouts supported by `cashpilot_catalog_api::shipped_services`. The local resources must be present at runtime. Provider links use the catalog signup value or website verbatim, with normal HTML escaping. No provider is contacted.

Tower cases follow the pinned add-service button, active navigation, themes, i18n, import and onboarding tests. The ranking unit case uses synthetic services. A separate policy test exercises the Desktop surface without SSR.

This is partial Leptos SSR. Persistent edits, account creation, pickers, alerts, live refresh, owner background-language persistence and scripts remain outside this crate. Anonymous browser redirects, authentication, session handling, proxy trust, static asset delivery and production mounting belong to the host. No external actions run.
