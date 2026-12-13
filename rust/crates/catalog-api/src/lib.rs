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
    path::Path as FsPath,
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

/// The server checkout normally contains rust/. A detached Rust workspace
/// can also be staged alongside a separate server checkout.
pub fn shipped_services() -> &'static FsPath {
    let nested = FsPath::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services"));
    if nested.is_dir() {
        nested
    } else {
        FsPath::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../server/services"
        ))
    }
}

struct Snapshot {
    catalog: Catalog,
    overlays: HashMap<&'static str, Overlay>,
    messages: HashMap<&'static str, Value>,
}

impl Snapshot {
    fn load(root: &FsPath) -> io::Result<Self> {
        let mut overlays = HashMap::new();
        let mut messages = HashMap::new();
        let mut ui = root.join("../app/i18n");
        if !ui.join("en.json").is_file() {
            ui = shipped_services().join("../app/i18n");
        }
        for &locale in LOCALES {
            overlays.insert(locale, Overlay::load(root, locale)?);
            let path = ui.join(format!("{locale}.json"));
            if locale == "en" || path.is_file() {
                let mut table: Value = serde_json::from_slice(&fs::read(path)?)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                if let Some(map) = table.as_object_mut() {
                    map.retain(|key, _| key.starts_with("api."));
                }
                messages.insert(locale, table);
            }
        }
        Ok(Self {
            catalog: Catalog::load(root)?,
            overlays,
            messages,
        })
    }
}

/// Load the shipped services once, in the repository's rust/crates layout.
pub fn routes() -> Router {
    static DEFAULT: LazyLock<Arc<Snapshot>> = LazyLock::new(|| {
        Arc::new(Snapshot::load(shipped_services()).expect("load CashPilot catalog and messages"))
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
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == COOKIE).then_some(value));
    let language = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|h| h.to_str().ok());
    let locale = resolve_available(fixture["locale"].as_str(), cookie, language, |code| {
        snapshot.messages.contains_key(code)
    });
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
