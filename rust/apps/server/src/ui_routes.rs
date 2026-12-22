//! Live UI pages (`/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`,
//! `/activity`, `/fleet`), static assets (`/static/*`), i18n JS bundles (`/i18n/{locale}.js`),
//! and API reference (`/api/docs`, `/api/openapi.json`).
//!
//! Reuses `cashpilot-pages-api`, `cashpilot-assets-api`, `cashpilot-api-docs-api`, and
//! compile-time `cashpilot-bundled-assets` (no `CARGO_MANIFEST_DIR` at runtime).
use std::sync::{Arc, LazyLock};

use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
};
use cashpilot_server_auth::{Principal, RequestBasePath};
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};

static OPENAPI_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let mut schema: Value = serde_json::from_slice(cashpilot_bundled_assets::openapi_json())
        .expect("parse bundled 3.x openapi.json");
    schema["info"]["version"] = json!(crate::store_bridge::release().current.as_str());
    schema
});

/// Mount all UI, static, i18n, and API docs routes onto the server UI router.
pub(crate) fn routes(store: Arc<ServerStore>, trusted_proxy: bool) -> Router {
    let assets = cashpilot_assets_api::routes_bundled().route_layer(middleware::from_fn(
        |mut request: Request, next: Next| async move {
            let base = request
                .extensions()
                .get::<RequestBasePath>()
                .map(|p| p.0.clone())
                .unwrap_or_default();
            request
                .extensions_mut()
                .insert(cashpilot_assets_api::Fixture(json!({
                    "version": crate::store_bridge::release().current.as_str(),
                    "base_path": base,
                })));
            next.run(request).await
        },
    ));

    let api_docs = cashpilot_api_docs_api::routes().route_layer(middleware::from_fn_with_state(
        (store.clone(), trusted_proxy),
        inject_api_docs_context,
    ));

    let pages = cashpilot_pages_api::routes_protected()
        .route_layer(middleware::from_fn_with_state(store, inject_pages_context));

    Router::new().merge(assets).merge(api_docs).merge(pages)
}

fn load_user_preferences(store: &ServerStore, uid: i64) -> Value {
    if uid <= 0 {
        return Value::Null;
    }
    store
        .with_connection(|conn| cashpilot_preferences_api::Store::new(conn).get(uid))
        .ok()
        .flatten()
        .and_then(|prefs| serde_json::to_value(prefs).ok())
        .unwrap_or(Value::Null)
}

// As in app/routers/api_docs.py, the curl example must use the external
// scheme when a trusted reverse proxy terminates TLS.
fn public_origin(request: &Request, trusted_proxy: bool) -> String {
    let first = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let forwarded = |name: &str| if trusted_proxy { first(name) } else { None };
    let scheme = forwarded("x-forwarded-proto")
        .map(str::to_ascii_lowercase)
        .filter(|s| matches!(s.as_str(), "http" | "https"));
    let scheme = scheme
        .as_deref()
        .or_else(|| request.uri().scheme_str())
        .unwrap_or("http");
    let host = forwarded("x-forwarded-host")
        .or_else(|| first("host"))
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or("localhost");
    format!("{scheme}://{host}")
}

async fn inject_api_docs_context(
    State((store, trusted_proxy)): State<(Arc<ServerStore>, bool)>,
    mut request: Request,
    next: Next,
) -> Response {
    let base_path = request
        .extensions()
        .get::<RequestBasePath>()
        .map(|b| b.0.clone())
        .unwrap_or_default();
    let principal = request.extensions().get::<Principal>().cloned();

    let origin = public_origin(&request, trusted_proxy);
    let exts = request.extensions_mut();
    exts.remove::<cashpilot_api_docs_api::Caller>();
    let prefs = if let Some(p) = &principal {
        exts.insert(cashpilot_api_docs_api::Caller {
            uid: p.uid,
            role: p.role.as_str().to_owned(),
        });
        load_user_preferences(&store, p.uid)
    } else {
        Value::Null
    };
    exts.insert(cashpilot_api_docs_api::Fixture(json!({
        "schema": *OPENAPI_SCHEMA,
        "base_url": format!("{origin}{base_path}"),
        "base_path": base_path,
        "preferences": prefs,
        "username": principal.as_ref().map(|p| &p.username),
        "version": crate::store_bridge::release().display,
    })));
    next.run(request).await
}

async fn inject_pages_context(
    State(store): State<Arc<ServerStore>>,
    mut request: Request,
    next: Next,
) -> Response {
    let base_path = request
        .extensions()
        .get::<RequestBasePath>()
        .map(|b| b.0.clone())
        .unwrap_or_default();
    let principal = request.extensions().get::<Principal>().cloned();
    let fleet = request
        .extensions()
        .get::<cashpilot_fleet_tls::Status>()
        .map(|status| {
            let mut identity = json!(status);
            identity["short"] = json!(
                status
                    .endpoint_id
                    .as_deref()
                    .map(cashpilot_fleet_tls::short_id)
            );
            identity
        });

    let exts = request.extensions_mut();
    exts.remove::<cashpilot_pages_api::Caller>();
    let prefs = if let Some(p) = &principal {
        exts.insert(cashpilot_pages_api::Caller {
            uid: p.uid,
            role: p.role.as_str().to_owned(),
        });
        load_user_preferences(&store, p.uid)
    } else {
        Value::Null
    };

    exts.insert(cashpilot_pages_api::Fixture(json!({
        "base_path": base_path,
        "has_any_users": true,
        "preferences": prefs,
        "username": principal.as_ref().map(|p| &p.username),
        "version": crate::store_bridge::release().display,
        "version_series": crate::store_bridge::release().series,
        "fleet_identity": fleet,
    })));
    next.run(request).await
}
