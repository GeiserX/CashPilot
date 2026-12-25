//! Live UI pages (`/`, `/setup`, `/catalog`, `/settings`, `/import`, `/payouts`,
//! `/activity`, `/fleet`), static assets (`/static/*`), i18n JS bundles (`/i18n/{locale}.js`),
//! and API reference (`/api/docs`, `/api/openapi.json`).
//!
//! Reuses `cashpilot-pages-api`, `cashpilot-assets-api`, `cashpilot-api-docs-api`, and
//! compile-time `cashpilot-bundled-assets` (no `CARGO_MANIFEST_DIR` at runtime).
use std::sync::{Arc, LazyLock, Mutex};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use cashpilot_server_auth::{Principal, RequestBasePath, Role};
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};

/// Shared handle to the in-memory background locale (`app/i18n/__init__.py:_background`).
/// Wired to `RuntimeHealth::background_locale` when running with `ServerJobs`, or backed
/// by a local mutex initialized from `_background_locale` in SQLite for standalone routers.
#[derive(Clone)]
pub(crate) enum BackgroundLocale {
    Health(Arc<Mutex<cashpilot_server_jobs::RuntimeHealth>>),
    Local(Arc<Mutex<String>>),
}

/// Held over the change in memory, the write and its rollback, so two owner pages in
/// different languages cannot leave the memory and the database apart.
static LOCALE_WRITE: Mutex<()> = Mutex::new(());

impl BackgroundLocale {
    fn keep(&self, locale: &str, write: impl FnOnce(&str) -> bool) {
        let _write = LOCALE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let (previous, changed) = self.set(locale);
        if changed && !write(locale) {
            // Roll back in-memory locale so the next owner page retries the write
            // (`app/routers/pages.py:55-59`).
            self.set(&previous);
            eprintln!("Could not keep the owner's language for alerts");
        }
    }

    pub(crate) fn from_health(
        store: &ServerStore,
        health: Option<Arc<Mutex<cashpilot_server_jobs::RuntimeHealth>>>,
    ) -> Self {
        if let Some(h) = health {
            Self::Health(h)
        } else {
            let initial = store
                .get_background_locale()
                .ok()
                .flatten()
                .and_then(|code| cashpilot_i18n::supported(code.trim()))
                .unwrap_or("en")
                .to_owned();
            Self::Local(Arc::new(Mutex::new(initial)))
        }
    }

    fn set(&self, locale: &str) -> (String, bool) {
        let chosen = cashpilot_i18n::supported(locale).unwrap_or("en");
        match self {
            Self::Health(h) => {
                let mut guard = h.lock().unwrap_or_else(|e| e.into_inner());
                let prev = guard.background_locale.clone();
                let changed = prev != chosen;
                if changed {
                    guard.background_locale = chosen.to_owned();
                }
                (prev, changed)
            }
            Self::Local(l) => {
                let mut guard = l.lock().unwrap_or_else(|e| e.into_inner());
                let prev = guard.clone();
                let changed = prev != chosen;
                if changed {
                    *guard = chosen.to_owned();
                }
                (prev, changed)
            }
        }
    }
}

fn page_cookie_lang(headers: &HeaderMap) -> Option<String> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        let text: String = raw.as_bytes().iter().map(|&b| b as char).collect();
        for part in text.split(';') {
            let trimmed = part.trim();
            let Some((name, value)) = trimmed.split_once('=') else {
                continue;
            };
            if name.trim() == cashpilot_i18n::COOKIE {
                let mut v = value.trim();
                if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
                    v = &v[1..v.len() - 1];
                }
                found = Some(v.to_owned());
            }
        }
    }
    found
}

static OPENAPI_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let mut schema: Value = serde_json::from_slice(cashpilot_bundled_assets::openapi_json())
        .expect("parse bundled 3.x openapi.json");
    schema["info"]["version"] = json!(crate::store_bridge::release().current.as_str());
    schema
});

/// Mount all UI, static, i18n, and API docs routes onto the server UI router.
pub(crate) fn routes(
    store: Arc<ServerStore>,
    trusted_proxy: bool,
    health: Option<Arc<Mutex<cashpilot_server_jobs::RuntimeHealth>>>,
) -> Router {
    let bg_locale = BackgroundLocale::from_health(&store, health);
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

    let pages = cashpilot_pages_api::routes_protected().route_layer(
        middleware::from_fn_with_state((store, bg_locale), inject_pages_context),
    );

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
    State((store, bg_locale)): State<(Arc<ServerStore>, BackgroundLocale)>,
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

    let cookie_lang = page_cookie_lang(request.headers());
    let accept_lang = request
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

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

    let owner_locale = if principal.as_ref().is_some_and(|p| p.role == Role::Owner) {
        let saved_language = prefs.get("language").and_then(Value::as_str);
        Some(cashpilot_i18n::resolve(
            saved_language,
            cookie_lang.as_deref(),
            accept_lang.as_deref(),
        ))
    } else {
        None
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
    let response = next.run(request).await;
    if response.status() == StatusCode::OK
        && let Some(locale) = owner_locale
    {
        bg_locale.keep(locale, |code| store.set_background_locale(code).is_ok());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_locale_write_never_undoes_a_later_one() {
        let locale = BackgroundLocale::Local(Arc::new(Mutex::new("en".to_owned())));
        let saved = Arc::new(Mutex::new("en".to_owned()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let first = std::thread::spawn({
            let locale = locale.clone();
            move || {
                locale.keep("es", |_| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    false
                });
            }
        });
        entered_rx.recv().unwrap();
        let second = std::thread::spawn({
            let (locale, saved) = (locale.clone(), saved.clone());
            move || {
                locale.keep("de", |code| {
                    *saved.lock().unwrap() = code.to_owned();
                    true
                });
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        release_tx.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
        let BackgroundLocale::Local(memory) = &locale else {
            unreachable!()
        };
        assert_eq!(*memory.lock().unwrap(), "de");
        assert_eq!(*saved.lock().unwrap(), "de");
    }
}
