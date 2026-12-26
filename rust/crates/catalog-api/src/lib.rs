//! Read-only catalog views for a synthetic host. Caller identity is trusted input.
#![forbid(unsafe_code)]

mod collectors;
mod custom;
mod deployed;
mod service;

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use cashpilot_catalog::{Catalog, LOCALES, Overlay};
use cashpilot_i18n::{COOKIE, Catalog as Messages, resolve_available};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, LazyLock},
};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

struct Snapshot {
    catalog: Catalog,
    overlays: HashMap<&'static str, Overlay>,
    messages: HashMap<&'static str, Value>,
}

fn filter_api_messages(mut table: Value) -> Value {
    if let Some(map) = table.as_object_mut() {
        map.retain(|key, _| key.starts_with("api."));
    }
    table
}

impl Snapshot {
    fn bundled() -> io::Result<Self> {
        let catalog = Catalog::load_entries(
            cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        )?;
        let mut overlays = HashMap::new();
        let mut messages = HashMap::new();
        for &locale in LOCALES {
            overlays.insert(
                locale,
                Overlay::from_bytes(
                    locale,
                    cashpilot_bundled_assets::catalog_overlay_yml(locale),
                ),
            );
            if let Some(raw) = cashpilot_bundled_assets::locale_json(locale) {
                let table: Value = serde_json::from_slice(raw)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                messages.insert(locale, filter_api_messages(table));
            } else if locale == "en" {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "missing bundled English messages",
                ));
            }
        }
        Ok(Self {
            catalog,
            overlays,
            messages,
        })
    }

    fn load(root: &FsPath) -> io::Result<Self> {
        let mut overlays = HashMap::new();
        let mut messages = HashMap::new();
        let ui = root.join("../app/i18n");
        let use_disk_ui = ui.join("en.json").is_file();
        for &locale in LOCALES {
            overlays.insert(locale, Overlay::load(root, locale)?);
            if use_disk_ui {
                let path = ui.join(format!("{locale}.json"));
                if locale == "en" || path.is_file() {
                    let table: Value = serde_json::from_slice(&fs::read(path)?)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    messages.insert(locale, filter_api_messages(table));
                }
            } else if let Some(raw) = cashpilot_bundled_assets::locale_json(locale) {
                let table: Value = serde_json::from_slice(raw)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                messages.insert(locale, filter_api_messages(table));
            } else if locale == "en" {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "missing English messages",
                ));
            }
        }
        Ok(Self {
            catalog: Catalog::load(root)?,
            overlays,
            messages,
        })
    }
}

/// Load the compile-time bundled services and messages once.
pub fn routes() -> Router {
    static DEFAULT: LazyLock<Arc<Snapshot>> = LazyLock::new(|| {
        Arc::new(Snapshot::bundled().expect("load bundled CashPilot catalog and messages"))
    });
    router(Arc::clone(&DEFAULT))
}

/// Load a host-selected services directory and its language overlays at construction.
pub fn routes_with_catalog(root: impl AsRef<FsPath>) -> io::Result<Router> {
    let root = root.as_ref();
    if !fs::metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "services path is not a directory",
        ));
    }
    Ok(router(Arc::new(Snapshot::load(root)?)))
}

#[derive(Clone, Copy)]
enum View {
    List,
    Available,
    Deployed,
    Detail,
    Collectors,
}

fn router(snapshot: Arc<Snapshot>) -> Router {
    let mut app = Router::new();
    for (path, view) in [
        ("/api/services", View::List),
        ("/api/services/available", View::Available),
        ("/api/services/deployed", View::Deployed),
        ("/api/services/{slug}", View::Detail),
        ("/api/collectors/meta", View::Collectors),
    ] {
        app = app.route(path, get(handle).layer(Extension(view)));
    }
    app.with_state(snapshot)
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

async fn handle(
    State(snapshot): State<Arc<Snapshot>>,
    Extension(view): Extension<View>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    headers: HeaderMap,
    Path(params): Path<HashMap<String, String>>,
) -> Reply {
    let fixture = fixture.map(|Extension(f)| f.0).unwrap_or_default();
    fn decode_latin1(h: &axum::http::HeaderValue) -> std::borrow::Cow<'_, str> {
        match h.to_str() {
            Ok(text) => std::borrow::Cow::Borrowed(text),
            Err(_) => {
                std::borrow::Cow::Owned(h.as_bytes().iter().copied().map(char::from).collect())
            }
        }
    }
    // Of several cookies with this name the last one counts, as in Starlette.
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| {
            let decoded = decode_latin1(h);
            decoded
                .split(';')
                .filter_map(|pair| pair.trim().split_once('='))
                .rfind(|(key, _)| key.trim() == COOKIE)
                .map(|(_, value)| value.trim().to_owned())
        })
        .next_back();
    let language = headers.get(header::ACCEPT_LANGUAGE).map(decode_latin1);
    let locale = resolve_available(
        fixture["locale"].as_str(),
        cookie.as_deref(),
        language.as_deref(),
        |code| snapshot.messages.contains_key(code),
    );
    let messages = Messages::web(
        locale,
        &snapshot.messages["en"],
        snapshot.messages.get(locale).unwrap_or(&Value::Null),
    );
    let error = |status, key: &str| {
        Err((
            status,
            Json(json!({"detail":messages.t(key, &Value::Null)})),
        ))
    };
    let Some(Extension(caller)) = caller else {
        return error(StatusCode::UNAUTHORIZED, "api.not_authenticated");
    };
    match caller.role.as_str() {
        "fleet" => return error(StatusCode::FORBIDDEN, "api.fleet_key_only_enrolls_workers"),
        "reader" if !matches!(view, View::Deployed) => {
            return error(StatusCode::FORBIDDEN, "api.read_only_token");
        }
        _ if matches!(view, View::Collectors) && caller.role != "owner" => {
            return error(StatusCode::FORBIDDEN, "api.owner_access_required");
        }
        _ => {}
    }
    let catalog = &snapshot.catalog;
    let overlay = &snapshot.overlays[locale];
    let rows = match view {
        View::List => catalog
            .services()
            .iter()
            .map(|s| overlay.localized(s))
            .collect(),
        View::Available => catalog
            .visible()
            .map(|s| service::enrich(overlay.localized(s), s.rating(), &fixture, &messages, false))
            .collect(),
        View::Detail => {
            let slug = &params["slug"];
            let unrated = json!({"rated":false, "grade":null, "summary":"Not rated yet"});
            let (svc, rating) = if let Some(s) = catalog.get(slug) {
                (overlay.localized(s), s.rating())
            } else if let Some(custom) = custom::detail(slug, &fixture, caller.role == "owner") {
                (custom, &unrated)
            } else {
                let detail = messages.t("api.service_not_found", &json!({"slug":slug}));
                return Err((StatusCode::NOT_FOUND, Json(json!({"detail":detail}))));
            };
            return Ok(Json(service::enrich(
                svc, rating, &fixture, &messages, true,
            )));
        }
        View::Deployed => deployed::rows(catalog, &fixture, caller.role != "reader"),
        View::Collectors => collectors::metadata_for(catalog, &fixture),
    };
    Ok(Json(Value::Array(rows)))
}

pub use collectors::{metadata as collector_metadata, metadata_for as collector_metadata_for};
pub use deployed::rows as deployed_services;
pub use service::enrich;
