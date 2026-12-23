//! Server update routes for synthetic in-process fixtures only.
#![forbid(unsafe_code)]

mod environment;
pub mod images;
pub mod release;
mod validation;
mod worker;

use std::{
    borrow::Cow,
    collections::HashSet,
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use images::{Settings, Target};
use serde_json::{Value, json};

pub use environment::{EnvLabels, live_info as env_info_live, trim_py_whitespace};
pub use worker::upgrade_mode;

/// Trusted request extensions for the fixture host.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

/// Successful POST responses carry this extension for the harness, never on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    CheckImages(Vec<Target>),
    Update {
        worker_id: i64,
        timeout_seconds: u32,
    },
}

#[derive(Default)]
struct Memory {
    saved: Option<Settings>,
    checking: bool,
    updating: HashSet<i64>,
}

impl Memory {
    fn settings(&self, f: &Value) -> Settings {
        self.saved
            .clone()
            .unwrap_or_else(|| Settings::parse(&f["config"]["image_updates"]))
    }
}

type Shared = Arc<Mutex<Memory>>;

struct Failure(StatusCode, Value);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn decoded(raw: &Value) -> Cow<'_, Value> {
    match raw.as_str() {
        Some(text) => Cow::Owned(serde_json::from_str(text).unwrap_or_default()),
        None => Cow::Borrowed(raw),
    }
}

struct Worker<'a> {
    id: i64,
    row: &'a Value,
    info: Cow<'a, Value>,
}

impl Worker<'_> {
    fn desktop(&self) -> bool {
        self.info["device_type"] == "desktop"
    }
    fn online(&self) -> bool {
        self.row["status"] == "online"
    }
    fn commands(&self) -> bool {
        self.row["url"].as_str().is_some_and(|s| !s.is_empty())
    }
}

fn workers(f: &Value) -> Vec<Worker<'_>> {
    let mut list: Vec<_> = rows(&f["workers"])
        .filter_map(|row| {
            Some(Worker {
                id: row["id"].as_i64()?,
                row,
                info: decoded(&row["system_info"]),
            })
        })
        .collect();
    list.sort_by(|a, b| a.row["name"].as_str().cmp(&b.row["name"].as_str()));
    list
}

const STATUS: &str = "/api/update-status";
const INFO: &str = "/api/update-info";
const UPDATE: &str = "/api/update";
const ENV: &str = "/api/env-info";
const IMAGES: &str = "/api/image-updates";
const RUN: &str = "/api/image-updates/run";

pub fn routes() -> Router {
    Router::new()
        .route(STATUS, any(handle))
        .route(INFO, any(handle))
        .route(UPDATE, any(handle))
        .route(ENV, any(handle))
        .route(IMAGES, any(handle))
        .route(RUN, any(handle))
        .with_state(Shared::default())
}

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type EnvLabelResolver = Arc<dyn Fn(&HeaderMap) -> EnvLabels + Send + Sync>;

#[derive(Clone)]
struct EnvInfoState {
    lookup: EnvLookup,
    labels: EnvLabelResolver,
}

/// Real `GET /api/env-info` route matching 3.x `app/main.py:14991-15067`.
pub fn env_info_routes<F, L>(lookup: F, labels: L) -> Router
where
    F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    L: Fn(&HeaderMap) -> EnvLabels + Send + Sync + 'static,
{
    Router::new()
        .route(ENV, any(handle_env_info))
        .with_state(EnvInfoState {
            lookup: Arc::new(lookup),
            labels: Arc::new(labels),
        })
}

async fn handle_env_info(
    State(state): State<EnvInfoState>,
    caller: Option<Extension<Caller>>,
    request: Request,
) -> Result<Response, Failure> {
    if request.method() != Method::GET {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail": "Method Not Allowed"})),
        )
            .into_response());
    }
    authorize(request.headers(), caller, true)?;
    let labels = (state.labels)(request.headers());
    let payload = environment::live_info(|k| (state.lookup)(k), &labels);
    Ok(Json(payload).into_response())
}

fn authorize(
    headers: &HeaderMap,
    caller: Option<Extension<Caller>>,
    owner: bool,
) -> Result<(), Failure> {
    let (status, key) = match caller.as_ref().map(|Extension(c)| c.role.as_str()) {
        None => (StatusCode::UNAUTHORIZED, "api.not_authenticated"),
        Some("reader") => (StatusCode::FORBIDDEN, "api.read_only_token"),
        Some("fleet") => (StatusCode::FORBIDDEN, "api.fleet_key_only_enrolls_workers"),
        Some(role) if owner && role != "owner" => {
            (StatusCode::FORBIDDEN, "api.owner_access_required")
        }
        _ => return Ok(()),
    };
    let messages = cashpilot_server_auth::request_messages(headers);
    Err(Failure(status, json!(messages.t(key, &Value::Null))))
}

async fn handle(
    State(memory): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let save = path == IMAGES && parts.method == Method::PUT;
    let expected = if matches!(path, UPDATE | RUN) {
        Method::POST
    } else {
        Method::GET
    };
    if !save && parts.method != expected {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, expected.as_str())],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response());
    }
    let worker_id = if matches!(path, UPDATE | INFO) {
        validation::worker_id(parts.uri.query().unwrap_or_default())?
    } else {
        None
    };
    authorize(&parts.headers, caller, path != STATUS)?;
    let Extension(Fixture(f)) = fixture.unwrap_or_else(|| Extension(Fixture::default()));
    match path {
        STATUS => Ok(Json(release::status(&f["release"])).into_response()),
        ENV => Ok(Json(environment::info(&f["env"])).into_response()),
        UPDATE | INFO => worker::handle(&memory, &f, worker_id, path == UPDATE).await,
        IMAGES if save => {
            let bytes = to_bytes(body, usize::MAX).await.map_err(|_| {
                Failure(
                    StatusCode::BAD_REQUEST,
                    json!("There was an error parsing the body"),
                )
            })?;
            let mut settings = validation::settings(&parts.headers, &bytes)?;
            let mut state = memory.lock().unwrap_or_else(|e| e.into_inner());
            settings.last_run = state.settings(&f).last_run;
            state.saved = Some(settings.clone());
            Ok(Json(json!({"settings":settings})).into_response())
        }
        IMAGES | RUN => {
            let workers = workers(&f);
            let (settings, running) = {
                let mut state = memory.lock().unwrap_or_else(|e| e.into_inner());
                let running = state.checking || f["running"] == true;
                if path == RUN {
                    if running {
                        return Err(Failure(
                            StatusCode::CONFLICT,
                            json!("A check is already running."),
                        ));
                    }
                    state.checking = true;
                }
                (state.settings(&f), running)
            };
            if path == RUN {
                let intent = Intent::CheckImages(images::targets(&workers, &settings));
                Ok((Extension(intent), Json(json!({"status":"started"}))).into_response())
            } else {
                Ok((
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(images::page(&f, &workers, settings, running)),
                )
                    .into_response())
            }
        }
        _ => unreachable!("only registered paths reach this handler"),
    }
}
