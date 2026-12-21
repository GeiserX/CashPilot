//! Synthetic deployment decisions. No worker transport or production state.
#![forbid(unsafe_code)]
pub mod drift;
mod plan;
mod preflight;
mod risk;
mod validation;
pub use plan::{catalog_fingerprint, device_hostname};
pub use preflight::{Egress, assess, assess_with};
pub use risk::{coverage, deploy_risk, disclosure, parse_verdict};
use validation::Validation;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    routing::{get, post},
};
use cashpilot_catalog::{Catalog, LOCALES, Service};
use cashpilot_i18n::{Catalog as Messages, resolve_available};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}
#[derive(Clone, Default)]
pub struct Fixture(pub Value);

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn name(s: &Value) -> &str {
    s["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| text(&s["slug"]))
}
fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| text(v).trim().parse().ok())
}
fn worker(f: &Value, id: i64) -> &Value {
    list(&f["workers"])
        .iter()
        .find(|w| w["id"] == id)
        .unwrap_or(&Value::Null)
}
fn slug_of(c: &Value) -> &str {
    if present(&c["slug"]) {
        text(&c["slug"])
    } else {
        text(&c["service"])
    }
}

struct Snapshot {
    catalog: Catalog,
    messages: HashMap<&'static str, Value>,
}
fn filter_deploy_messages(mut table: Value) -> Value {
    if let Some(map) = table.as_object_mut() {
        map.retain(|k, _| {
            [
                "api.",
                "disclosure.",
                "preflight.",
                "lan_isolation.",
                "reason.fence.move.",
                "i18n.list_",
            ]
            .iter()
            .any(|&p| k.starts_with(p))
        });
    }
    table
}
impl Snapshot {
    fn bundled() -> io::Result<Self> {
        let catalog = Catalog::load_entries(
            cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        )?;
        let mut messages = HashMap::new();
        for &locale in LOCALES {
            let Some(raw) = cashpilot_bundled_assets::locale_json(locale) else {
                if locale == "en" {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "missing bundled English messages",
                    ));
                }
                continue;
            };
            let table: Value = serde_json::from_slice(raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            messages.insert(locale, filter_deploy_messages(table));
        }
        Ok(Self { catalog, messages })
    }

    fn load(root: &FsPath) -> io::Result<Self> {
        let mut messages = HashMap::new();
        for &locale in LOCALES {
            let path = root.join("../app/i18n").join(format!("{locale}.json"));
            if locale != "en" && !path.is_file() {
                continue;
            }
            let table: Value = serde_json::from_slice(&fs::read(path)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            messages.insert(locale, filter_deploy_messages(table));
        }
        Ok(Self {
            catalog: Catalog::load(root)?,
            messages,
        })
    }
}
#[derive(Clone)]
struct App {
    snapshot: Arc<Snapshot>,
    plans: Arc<Mutex<plan::Plans>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Preflight,
    Disclosure,
    Risk,
    Coverage,
    Ignore,
    Deploy,
    Names,
    Copies,
}

static CATALOG: OnceLock<Arc<Snapshot>> = OnceLock::new();

/// Choose the services tree once, before the first `routes()` call. The host
/// decides; this library never reads the process environment. Later calls
/// with another tree are refused, so every router shares one catalog.
pub fn use_catalog(root: impl AsRef<FsPath>) -> io::Result<()> {
    let root = root.as_ref();
    if !root.is_absolute() || !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the services tree must be an absolute directory",
        ));
    }
    let snapshot = Arc::new(Snapshot::load(root)?);
    CATALOG.set(snapshot).map_err(|_| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the catalog is already chosen",
        )
    })
}

/// A new simulation with an independent write history. Clones share that history.
/// Without [`use_catalog`], reads the compile-time bundled services and messages.
pub fn routes() -> Router {
    let snapshot = CATALOG.get_or_init(|| {
        Arc::new(Snapshot::bundled().expect("bundled CashPilot catalog and messages"))
    });
    router(Arc::clone(snapshot))
}
pub fn routes_with_catalog(root: impl AsRef<FsPath>) -> io::Result<Router> {
    Ok(router(Arc::new(Snapshot::load(root.as_ref())?)))
}
fn router(snapshot: Arc<Snapshot>) -> Router {
    let mut router = Router::new();
    for (path, op) in [
        ("/api/services/{slug}/preflight", Op::Preflight),
        ("/api/services/{slug}/disclosure", Op::Disclosure),
        ("/api/services/{slug}/deploy-risk", Op::Risk),
        ("/api/disclosure/coverage", Op::Coverage),
    ] {
        router = router.route(path, get(read).layer(Extension(op)));
    }
    for (path, op) in [
        ("/api/services/{slug}/drift/ignore", Op::Ignore),
        ("/api/deploy/{slug}", Op::Deploy),
        ("/api/deploy/{slug}/device-names", Op::Names),
        ("/api/deploy/{slug}/device-names/copies", Op::Copies),
    ] {
        router = router.route(path, post(write).layer(Extension(op)));
    }
    router.with_state(App {
        snapshot,
        plans: Arc::default(),
    })
}

type Error = (StatusCode, Json<Value>);
fn error(code: StatusCode, detail: impl Into<Value>) -> Error {
    let detail: Value = detail.into();
    (code, Json(json!({"detail":detail})))
}
fn query(raw: Option<&str>) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}
fn context<'a>(
    app: &'a App,
    headers: &HeaderMap,
    fixture: Option<Extension<Fixture>>,
    caller: Option<Extension<Caller>>,
    owner: bool,
) -> Result<(Messages<'a>, Value), Error> {
    let mut f = fixture.map(|Extension(Fixture(f))| f).unwrap_or_default();
    if let Some(workers) = f.get_mut("workers").and_then(Value::as_array_mut) {
        for worker in workers {
            for key in ["containers", "apps", "system_info"] {
                if let Some(s) = worker[key].as_str() {
                    worker[key] = serde_json::from_str(s).unwrap_or_default();
                }
            }
        }
    }
    let tables = &app.snapshot.messages;
    let lang = resolve_available(
        f["locale"].as_str(),
        None,
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|h| h.to_str().ok()),
        |l| tables.contains_key(l),
    );
    let m = Messages::web(
        lang,
        &tables["en"],
        tables.get(lang).unwrap_or(&Value::Null),
    );
    let key = match caller.as_ref().map(|c| c.0.role.as_str()) {
        None => {
            return Err(error(
                StatusCode::UNAUTHORIZED,
                m.t("api.not_authenticated", &Value::Null),
            ));
        }
        Some("reader") => "api.read_only_token",
        Some("fleet") => "api.fleet_key_only_enrolls_workers",
        Some(role) if owner && role != "owner" => "api.owner_access_required",
        _ => return Ok((m, f)),
    };
    Err(error(StatusCode::FORBIDDEN, m.t(key, &Value::Null)))
}

async fn read(
    State(app): State<App>,
    Extension(op): Extension<Op>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    headers: HeaderMap,
    Path(params): Path<HashMap<String, String>>,
    uri: Uri,
) -> Result<Json<Value>, Error> {
    let (m, f) = context(&app, &headers, fixture, caller, false)?;
    let catalog = &app.snapshot.catalog;
    if op == Op::Coverage {
        return Ok(Json(coverage(catalog.services().iter().map(Service::data))));
    }
    let slug = &params["slug"];
    let svc = catalog
        .get(slug)
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                m.t("api.unknown_service", &json!({"slug":slug})),
            )
        })?
        .data();
    Ok(Json(match op {
        Op::Disclosure => disclosure(svc, &m),
        Op::Risk => deploy_risk(svc, &m),
        Op::Preflight => {
            let q = query(uri.query());
            let mut validation = Validation::default();
            let id = validation.number(&q, "worker_id");
            let instances = validation.number(&q, "instances");
            validation.finish()?;
            if let Some(id) = id
                && worker(&f, id).is_null()
            {
                return Err(error(
                    StatusCode::NOT_FOUND,
                    m.t("api.unknown_worker", &json!({"worker_id":id})),
                ));
            }
            let plans = app.plans.lock().expect("plan state");
            let count = id.and_then(|i| plans.instances(&f, slug, i));
            let mut observations = if f.is_object() { f } else { json!({}) };
            if id.is_none() && plans.has_slug(slug) {
                let mut rows = list(&observations["deployments"]).to_vec();
                rows.push(json!({"slug":slug}));
                observations["deployments"] = rows.into();
            }
            drop(plans);
            assess(
                svc,
                catalog,
                &m,
                &observations,
                id,
                q.get("planned").map_or("", String::as_str),
                instances.or(count),
            )
        }
        _ => unreachable!(),
    }))
}

#[allow(clippy::too_many_arguments)]
async fn write(
    State(app): State<App>,
    Extension(op): Extension<Op>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    uri: Uri,
    body: Bytes,
) -> Result<([(&'static str, &'static str); 1], Json<Value>), Error> {
    let (m, f) = context(&app, &headers, fixture, caller, true)?;
    let mut validation = Validation::default();
    let id = validation.number(&query(uri.query()), "worker_id");
    let body = plan::request(op, &body, validation)?;
    let svc = app.snapshot.catalog.get(&slug).map(Service::data);
    let result = app.plans.lock().expect("plan state").apply(plan::Input {
        op,
        slug: &slug,
        id,
        service: svc,
        fixture: &f,
        m: &m,
        body,
    })?;
    Ok(([("x-cashpilot-dry-run", "true")], Json(result)))
}
