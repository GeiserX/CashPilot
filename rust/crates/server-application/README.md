# cashpilot-server-application

`cashpilot_server_application::routes() -> axum::Router` merges six synthetic
server routers by default. Use it in process with Tower. The host supplies two typed
request extensions, `Caller { uid: i64, role: String }` and
`Observations(pub serde_json::Value)`. Omit the caller for anonymous requests.

```rust
use axum::{body::Body, http::Request};
use cashpilot_server_application::{Caller, Observations, routes};
use serde_json::json;

let app = routes();
let request = Request::get("/api/fleet/summary")
    .extension(Caller { uid: 42, role: "reader".into() })
    .extension(Observations(json!({
        "fleet-summary": {"workers": [{"id": 7, "status": "online"}]},
        "activity": {"audit_events": []}
    })))
    .body(Body::empty()).unwrap();
```

The default keys follow [server-http-replay](../../apps/server-http-replay/src/main.rs).
Each value is that group's fixture object. An absent key or missing observations
supplies `{}`. The links below describe the fields and route contracts.

| Key | Operations | Scope |
| --- | ---: | --- |
| [catalog](../catalog-api/README.md) | 5 | Services, detail, available, deployed and collector metadata |
| [readings](../readings-api/README.md) | 5 | Earnings, rates, per-node readings, producer state and tax reminder |
| [activity](../activity-api/README.md) | 6 | Audit, summary, container, settings, delete and ASN refresh |
| [updates](../updates-api/README.md) | 7 | Status, info, update, environment, image settings and manual check |
| [payout-registry](../payout-registry-api/README.md) | 5 | Registry, balances, receipts and backup confirmations |
| [fleet-summary](../fleet-summary-api/README.md) | 5 | Summary, economics, usage, egress groups and isolation guide |

Axum dispatches the 33 default operations on 31 canonical paths by path and method.
The matched group's middleware replaces its local caller and fixture using
only the host extensions. Headers, query parameters and bodies cannot supply
identity or select a group. Each handler retains its authorization, validation
order, body handling, redirects and response extensions. The [Tower tests](tests/routes.rs)
exercise the methods drawn from the [pinned routes](../../compat/http/routes.jsonl)
at CashPilot c3c833f, including GET and PUT on `/api/image-updates` and POST
and DELETE on `/api/payout-registry/{slug}/backup-confirm`.

## Optional suites

Enable either Cargo feature or both on the same application. Each feature
adds the full sibling routers. The replay binaries select their feature in
their manifests. Cargo may unify features when building both binaries together.
Disabled features avoid compiling their routers. Cargo still needs the optional
path dependency manifests when resolving the workspace.

| Feature | Fixture key and route contract | Scope |
| --- | --- | --- |
| `control` | [service-control](../service-control-api/README.md) | Status, logs and synthetic lifecycle changes |
| | [claims](../claims-api/README.md) | Claims, logs and obligations |
| | [worker-directory](../worker-directory-api/README.md) | Inventory, retirement, imported readings and command validation |
| | [import](../import-api/README.md) | Custom services, previews and drafts |
| | [deployment](../deployment-api/README.md) | Preflight, risk, disclosure and deployment decisions |
| | [assets](../assets-api/README.md) | Public files, language bundles and disabled root docs |
| | [collection](../collection-api/README.md) | In-memory collection dispatch |
| `settings` | [user-directory](../user-directory-api/README.md) | Directory reads, edits and removal |
| | [service-settings](../service-settings-api/README.md) | Public configuration and presence flags |
| | [worker-health](../worker-health-api/README.md) | Layers, runtime choices and observed reports |
| | [restore](../restore-api/README.md) | Synthetic upload and restore decisions |
| | [api-docs](../api-docs-api/README.md) | Guarded schema and documentation page |

The [control adapter](../../apps/control-replay/README.md) builds a fresh app
per case. The [settings adapter](../../apps/settings-replay/README.md) builds
one per scenario. Both use `Observations::for_group(group, fixture)` for flat
fixtures and supply the caller on each request. A label mismatch leaves the
matched handler with an empty fixture. Existing in-memory writes still apply.

GET and DELETE on `/api/services/{slug}` reach catalog and service control
respectively. Axum gives literal paths such as `/api/services/available`
priority over a slug. Worker detail and nested health reports use separate
`workers` lists. The worker health router's standalone fallback is removed
so unknown paths retain the application's default 404. The public `/docs`
and `/openapi.json` return 404, while `/api/docs` and `/api/openapi.json`
apply the documentation group's access rules when enabled.

## Assumptions and limits

- Use a fresh router per independent dataset. Clones share the groups' mutable
  state, including settings and confirmation changes across authorized owners.
  Identity and input extensions last one request. Repeat the base observations
  when reading changes. Groups have independent stores.
- Construction loads the catalog crate's cached services and web messages.
  Relative to the Rust workspace, the server root must be `..` or `../../server`
  with `services/` and `app/i18n/` present. Missing assets can panic at startup.
- Use synthetic data only. This library provides no listener, production mount,
  login, durable storage, worker access or external requests.
