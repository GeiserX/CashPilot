//! Synthetic service control. No network, runtime or credential access.
#![forbid(unsafe_code)]

mod fleet;
mod worker;

use std::{collections::HashMap, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_notifications::DeviceMasks;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use fleet::rows;
pub use fleet::{Records, decode_workers, resolve_worker_id, statuses};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone)]
pub struct Fixture(pub Value);

#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub detail: Value,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (
            StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(json!({"detail":self.detail})),
        )
            .into_response()
    }
}

fn error(status: u16, detail: impl Into<Value>) -> Refusal {
    Refusal {
        status,
        detail: detail.into(),
    }
}

type Result<T> = std::result::Result<T, Refusal>;
type Reply = Result<Json<Value>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Start,
    Stop,
    Restart,
    Logs,
    Remove,
    Forget,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Logs => "logs",
            Self::Remove => "remove",
            Self::Forget => "forget",
        }
    }
}

#[derive(Clone, Copy)]
struct Endpoint {
    action: Action,
    scoped: bool,
}

#[derive(Default)]
struct Memory {
    records: Option<Records>,
    workers: HashMap<i64, Router>,
}

/// In-memory harness. Inspect the records to assert bookkeeping without
/// exposing them over any of the service routes.
#[derive(Clone, Default)]
pub struct Replay(Arc<Mutex<Memory>>);

impl Replay {
    pub async fn records(&self) -> Option<Records> {
        self.0.lock().await.records.clone()
    }

    pub fn routes(&self) -> Router {
        use Action::*;
        let mut router = Router::new().route("/api/status", get(status));
        for (path, action) in [
            ("/api/services/{slug}/logs", Logs),
            ("/api/services/{slug}/restart", Restart),
            ("/api/services/{slug}/stop", Stop),
            ("/api/services/{slug}/start", Start),
            ("/api/services/{slug}", Remove),
            ("/api/stop/{slug}", Stop),
            ("/api/restart/{slug}", Restart),
            ("/api/remove/{slug}", Remove),
            ("/api/deployments/{slug}", Forget),
        ] {
            let route = match action {
                Logs => get(control),
                Remove | Forget => delete(control),
                _ => post(control),
            };
            router = router.route(
                path,
                route.layer(Extension(Endpoint {
                    action,
                    scoped: path.starts_with("/api/services/"),
                })),
            );
        }
        router.with_state(self.0.clone())
    }
}

/// All clones of the returned router share one synthetic database.
pub fn routes() -> Router {
    Replay::default().routes()
}

fn authenticate(caller: Option<Extension<Caller>>, writer: bool) -> Result<Caller> {
    let Extension(user) = caller.ok_or_else(|| error(401, "Not authenticated"))?;
    match user.role.as_str() {
        "reader" => Err(error(403, "Read-only token")),
        "fleet" => Err(error(403, "The fleet key only enrolls workers")),
        "owner" | "writer" => Ok(user),
        _ if writer => Err(error(403, "Insufficient permissions")),
        _ => Ok(user),
    }
}

async fn status(
    State(memory): State<Arc<Mutex<Memory>>>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
) -> Reply {
    authenticate(caller, false)?;
    let input = fixture.map(|f| f.0.0).unwrap_or_default();
    let mut workers = decode_workers(&input);
    if let Some(records) = &mut memory.lock().await.records {
        records.apply_removals(&mut workers);
    }
    Ok(Json(Value::Array(statuses(&workers))))
}

#[derive(Default)]
struct Options {
    worker: Option<i64>,
    instance: i64,
    lines: i64,
    volumes: bool,
    allow: bool,
    partial_only: bool,
    reviewed: Option<String>,
}

impl Options {
    fn parse(endpoint: Endpoint, query: &HashMap<String, String>) -> Result<Self> {
        let mut errors = vec![];
        let mut invalid = |key: &str, raw: &str, kind: &str, msg: &str| {
            // Python omits input and context on every /api/services/ validation error.
            let mut detail = json!({"type":kind,"loc":["query",key],"msg":msg});
            if !endpoint.scoped {
                detail["input"] = json!(raw);
            }
            errors.push(detail);
        };
        let mut number = |key: &str| -> Option<i64> {
            let raw = query.get(key)?;
            let trimmed = raw.trim();
            let text = match trimmed.split_once('.') {
                Some((whole, frac)) if !frac.is_empty() && frac.bytes().all(|b| b == b'0') => whole,
                _ => trimmed,
            };
            text.parse()
                .map_err(|_| {
                    invalid(
                        key,
                        raw,
                        "int_parsing",
                        "Input should be a valid integer, unable to parse string as an integer",
                    )
                })
                .ok()
        };
        let mut opts = Self {
            instance: 1,
            lines: 50,
            ..Self::default()
        };
        // FastAPI reports errors in parameter declaration order, regardless of query order.
        if endpoint.action == Action::Logs {
            opts.lines = number("lines").unwrap_or(50).min(1000);
        }
        opts.worker = number("worker_id");
        if endpoint.scoped && endpoint.action != Action::Remove {
            opts.instance = number("instance").unwrap_or(1);
        }
        if endpoint.action == Action::Remove {
            let mut flag = |key: &str| {
                let Some(raw) = query.get(key) else {
                    return false;
                };
                match raw.to_ascii_lowercase().as_str() {
                    "true" | "yes" | "on" | "t" | "y" | "1" => true,
                    "false" | "no" | "off" | "f" | "n" | "0" => false,
                    _ => {
                        invalid(
                            key,
                            raw,
                            "bool_parsing",
                            "Input should be a valid boolean, unable to interpret input",
                        );
                        false
                    }
                }
            };
            opts.volumes = flag("delete_volumes");
            opts.allow = flag("allow_delete_critical");
            opts.partial_only = flag("only_if_restore_unfinished");
            if opts.volumes && opts.allow {
                opts.reviewed = query.get("critical_set").cloned();
            }
        }
        if !errors.is_empty() {
            return Err(error(422, errors));
        }
        Ok(opts)
    }

    fn check_instance(&self) -> Result<()> {
        if !(1..=10).contains(&self.instance) {
            return Err(error(400, "instance must be between 1 and 10"));
        }
        Ok(())
    }
}

async fn control(
    State(memory): State<Arc<Mutex<Memory>>>,
    Extension(endpoint): Extension<Endpoint>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    Path(slug): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply {
    let action = endpoint.action;
    let opts = Options::parse(endpoint, &query)?;
    if matches!(action, Action::Restart | Action::Stop) {
        opts.check_instance()?
    }
    let user = authenticate(caller, true)?;
    if opts.allow && user.role != "owner" {
        return Err(error(403, "Owner access required"));
    }
    let input = fixture.map(|f| f.0.0).unwrap_or_default();
    let mut workers = decode_workers(&input);
    // The synthetic worker is local. Serialize its result and the corresponding
    // database changes together, including when the caller clones the router.
    let mut guard = memory.lock().await;
    let Memory {
        records,
        workers: routers,
    } = &mut *guard;
    let records = records.get_or_insert_with(|| Records::new(&input));
    records.apply_removals(&mut workers);
    if action == Action::Forget {
        records.forget(&input, &workers, &slug, opts.worker)?;
        return Ok(Json(json!({"status":"forgotten"})));
    }
    let id = resolve_worker_id(&workers, opts.worker)?;
    opts.check_instance()?;
    let worker = workers
        .iter()
        .find(|w| w["id"] == id)
        .unwrap_or(&Value::Null);
    if opts.allow && opts.volumes {
        confirm(&input, &user, worker, id, &slug)?;
    }
    let router = routers
        .entry(id)
        .or_insert_with(cashpilot_worker_api::routes);
    let target = worker::Target::new(router, worker, id, &slug, &input);
    let mut answer = target.run(action, &opts, records, &workers).await?;
    if action == Action::Logs
        && !(user.role == "owner" && user.uid > 0)
        && let Some(text) = answer["logs"].as_str()
    {
        let masks = DeviceMasks::from_catalog(rows(&input["services"]), Some(&slug));
        let known: Vec<_> = rows(&input["device_ids"][&slug])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        answer["logs"] = json!(masks.mask_device_ids(text, &known));
    }
    Ok(Json(answer))
}

// Presence and outcome of the confirmation are separate trusted observations.
// No body field can grant approval or introduce sensitive data into the replay.
fn confirm(input: &Value, user: &Caller, worker: &Value, id: i64, slug: &str) -> Result<()> {
    let step = input["step_up"].as_str().unwrap_or_default();
    if step.is_empty() || step == "missing" {
        let name = worker["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("worker {id}"));
        return Err(error(
            403,
            json!({"error":"step_up_required","message":format!("Deleting the data of {slug} on {name} destroys any node identity or wallet in it for good. Enter your password to continue.")}),
        ));
    }
    if user.uid == 0 {
        return Err(error(
            403,
            json!({"error":"step_up_api_key","message":"This needs the owner's password, so it cannot be done with an API key. Sign in to the dashboard and do it there."}),
        ));
    }
    if step == "limited" {
        return Err(error(
            429,
            "Too many login attempts. Try again in a few minutes.",
        ));
    }
    if step != "confirmed" {
        return Err(error(
            403,
            json!({"error":"step_up_failed","message":"The password is not correct."}),
        ));
    }
    if worker["key_confirmed"] != true {
        return Err(error(
            409,
            "This worker has not finished enrolling, so it cannot check a password confirmation. Wait for its next heartbeat and try again.",
        ));
    }
    Ok(())
}
