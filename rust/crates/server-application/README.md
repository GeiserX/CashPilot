# cashpilot-server-application

`cashpilot_server_application::routes() -> axum::Router` merges the six synthetic
server routers once. Use it in process with Tower. The host supplies two typed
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

The keys follow [server-http-replay](../../apps/server-http-replay/src/main.rs).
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

Axum dispatches the 33 operations on 31 canonical paths by path and method.
The matched group's middleware replaces its local caller and fixture using
only the host extensions. Headers, query parameters and bodies cannot supply
identity or select a group. Each handler retains its authorization, validation
order, body handling, redirects and response extensions. The [Tower tests](tests/routes.rs)
exercise the methods drawn from the [pinned routes](../../compat/http/routes.jsonl)
at CashPilot c3c833f, including GET and PUT on `/api/image-updates` and POST
and DELETE on `/api/payout-registry/{slug}/backup-confirm`.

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
