//! Live UI pages (`/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`,
//! `/activity`, `/fleet`), static assets (`/static/*`), i18n JS bundles (`/i18n/{locale}.js`),
//! and API reference (`/api/docs`, `/api/openapi.json`).
//!
//! Reuses `cashpilot-pages-api`, `cashpilot-assets-api`, `cashpilot-api-docs-api`, and
//! compile-time `cashpilot-bundled-assets` (no `CARGO_MANIFEST_DIR` at runtime).
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
};
use cashpilot_catalog::Overlay;
use cashpilot_server_auth::{Principal, RequestBasePath};
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};

use crate::live_routes;

static OPENAPI_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_slice(cashpilot_bundled_assets::openapi_json())
        .expect("parse bundled 3.x openapi.json")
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
                    "version": env!("CARGO_PKG_VERSION"),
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
        "version": concat!("v", env!("CARGO_PKG_VERSION")),
    })));
    next.run(request).await
}

fn load_catalog_screen(store: &ServerStore, locale: &str) -> Value {
    let deployed: HashSet<String> = store.with_connection(|conn| {
        let mut stmt = match conn.prepare("SELECT slug FROM deployments") {
            Ok(s) => s,
            Err(_) => return HashSet::new(),
        };
        stmt.query_map([], |r| r.get::<_, String>(0))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect()
    });
    let cat = live_routes::load_catalog();
    let overlay = Overlay::from_bytes(
        locale,
        cashpilot_bundled_assets::catalog_overlay_yml(locale),
    );
    let services: Vec<Value> = cat
        .services()
        .iter()
        .map(|svc| {
            let mut item = overlay.localized(svc);
            if let Some(obj) = item.as_object_mut() {
                obj.insert(
                    "deployed".to_owned(),
                    Value::Bool(deployed.contains(svc.slug())),
                );
            }
            item
        })
        .collect();
    json!({ "services": services })
}

fn load_workers_screen(store: &ServerStore) -> Value {
    let workers: Vec<Value> = store.with_connection(|conn| {
        let mut stmt = match conn.prepare(
            "SELECT id, name, status, last_heartbeat, system_info FROM workers ORDER BY id",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            let name: String = r.get(1)?;
            let status: String = r.get(2)?;
            let last_heartbeat: Option<String> = r.get(3)?;
            let sys_raw: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
            let sys: Value = serde_json::from_str(&sys_raw).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "id": id,
                "name": name,
                "status": status,
                "last_heartbeat": last_heartbeat,
                "system_info": sys,
            }))
        })
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .collect()
    });
    let total = workers.len();
    let online = workers.iter().filter(|w| w["status"] == "online").count();
    json!({
        "summary": {
            "total_workers": total,
            "online_workers": online,
        },
        "workers": workers,
    })
}

fn load_payouts_screen(store: &ServerStore) -> Value {
    let (confirmed, probable) = store.with_connection(|conn| {
        let mut confirmed = Vec::new();
        let mut probable = Vec::new();
        let mut stmt = match conn.prepare(
            "SELECT id, platform, amount, currency, payout_date, COALESCE(confirmed, 0) \
             FROM payouts ORDER BY payout_date DESC, id DESC LIMIT 200",
        ) {
            Ok(s) => s,
            Err(_) => return (confirmed, probable),
        };
        let rows = stmt
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let platform: String = r.get(1)?;
                let amount: f64 = r.get(2)?;
                let currency: String = r.get(3)?;
                let payout_date: Option<String> = r.get(4)?;
                let is_confirmed: bool = r.get::<_, i64>(5)? != 0;
                Ok((
                    is_confirmed,
                    json!({
                        "id": id,
                        "platform": platform,
                        "amount": amount,
                        "currency": currency,
                        "date": payout_date,
                    }),
                ))
            })
            .ok();
        for (is_confirmed, row) in rows.into_iter().flatten().flatten() {
            if is_confirmed {
                confirmed.push(row);
            } else {
                probable.push(row);
            }
        }
        (confirmed, probable)
    });
    json!({
        "confirmed": confirmed,
        "probable": probable,
    })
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
    let path = request.uri().path().to_owned();
    let principal = request.extensions().get::<Principal>().cloned();
    let req_locale = live_routes::resolve_locale(request.headers());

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

    let effective_locale = prefs["language"].as_str().unwrap_or(req_locale);
    let screen = match path.as_str() {
        "/catalog" | "/setup" => load_catalog_screen(&store, effective_locale),
        "/fleet" | "/activity" => load_workers_screen(&store),
        "/payouts" => load_payouts_screen(&store),
        _ => Value::Null,
    };

    exts.insert(cashpilot_pages_api::Fixture(json!({
        "base_path": base_path,
        "has_any_users": true,
        "preferences": prefs,
        "username": principal.as_ref().map(|p| &p.username),
        "version": concat!("v", env!("CARGO_PKG_VERSION")),
        "screen": screen,
    })));
    next.run(request).await
}
