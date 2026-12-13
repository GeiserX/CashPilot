//! Offline, owner-only directory of synthetic public labels and observed outcomes.
#![forbid(unsafe_code)]

mod copies;
mod inventory;
mod metadata;
mod model;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        FromRequestParts, Path, Query,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
};
pub use copies::Request as CopyRequest;
pub use model::{Directory, Label, Observations};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

#[derive(Debug)]
pub struct Error(pub StatusCode, pub Value);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}

type Result<T> = std::result::Result<T, Error>;

fn message(key: &str, params: Value) -> String {
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    cashpilot_i18n::format_message("en", EN[key].as_str().unwrap_or(key), &params)
}

fn error(status: StatusCode, key: &str) -> Error {
    Error(status, json!(message(key, Value::Null)))
}

fn bad(key: &str) -> Error {
    error(StatusCode::BAD_REQUEST, key)
}
fn conflict(key: &str) -> Error {
    error(StatusCode::CONFLICT, key)
}
fn unsupported() -> Error {
    Error(
        StatusCode::NOT_IMPLEMENTED,
        json!("Only synthetic public metadata and explicitly observed outcomes are supported"),
    )
}

fn invalid(field: &str) -> Error {
    Error(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{"loc":[field],"type":"value_error","msg":"Invalid or missing field"}]),
    )
}

pub fn require_owner(caller: Option<&Caller>) -> Result<()> {
    let key = match caller.map(|c| c.role.as_str()) {
        Some("owner") => return Ok(()),
        None => return Err(error(StatusCode::UNAUTHORIZED, "api.not_authenticated")),
        Some("reader") => "api.read_only_token",
        Some("fleet") => "api.fleet_key_only_enrolls_workers",
        Some(_) => "api.owner_access_required",
    };
    Err(error(StatusCode::FORBIDDEN, key))
}

type Shared = Arc<Mutex<Option<Directory>>>;
struct Context {
    shared: Shared,
    observations: Observations,
}

impl FromRequestParts<Shared> for Context {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self> {
        require_owner(parts.extensions.get::<Caller>())?;
        let value = parts
            .extensions
            .get::<Fixture>()
            .map(|f| f.0.clone())
            .unwrap_or_default();
        let observations = Observations::parse(value)?;
        Ok(Self {
            shared: state.clone(),
            observations,
        })
    }
}

impl Context {
    fn apply(
        self,
        op: impl FnOnce(&mut Directory, &Observations) -> Result<Value>,
    ) -> Result<Json<Value>> {
        let mut guard = self.shared.lock().map_err(|_| {
            Error(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!("Directory unavailable"),
            )
        })?;
        if guard.is_none() {
            *guard = Some(Directory::new(&self.observations)?);
        }
        op(guard.as_mut().unwrap(), &self.observations).map(Json)
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/proxies", get(list).post(create))
        .route("/api/proxies/import", post(import))
        .route("/api/proxies/{proxy_id}", patch(update).delete(remove))
        .route("/api/proxies/{proxy_id}/test", post(observed_test))
        .route("/api/proxies/{proxy_id}/copies/needs", get(needs))
        .route("/api/proxies/{proxy_id}/copies", post(add))
        .route(
            "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}/{command}",
            post(command),
        )
        .route(
            "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}",
            delete(remove_copy),
        )
        .route("/api/proxies/{proxy_id}/reset-usage", post(reset))
        .with_state(Shared::default())
}

type Body = std::result::Result<Json<Value>, JsonRejection>;
type Params = std::result::Result<Query<ParamsData>, QueryRejection>;
// The test route reads only worker_id; like the Python handler it ignores any other parameter.
type TestParams = std::result::Result<Query<TestParamsData>, QueryRejection>;
#[derive(Deserialize)]
struct TestParamsData {
    worker_id: Option<i64>,
}
#[derive(Deserialize)]
struct ParamsData {
    worker_id: Option<i64>,
    slug: Option<model::Label>,
}

fn id(value: &str) -> Result<i64> {
    value.parse().map_err(|_| invalid("path"))
}
fn body(input: Body) -> Result<Value> {
    input
        .map(|Json(v)| v)
        .map_err(|_| bad("api.send_proxy_json_object"))
}

async fn list(ctx: Context) -> Result<Json<Value>> {
    ctx.apply(|dir, obs| Ok(dir.inventory(obs)))
}
async fn create(ctx: Context, input: Body) -> Result<Json<Value>> {
    ctx.apply(|dir, obs| dir.create(&body(input)?, obs))
}
async fn import(ctx: Context, input: Body) -> Result<Json<Value>> {
    ctx.apply(|dir, obs| dir.import(&body(input)?, obs))
}
async fn update(ctx: Context, Path(pid): Path<String>, input: Body) -> Result<Json<Value>> {
    ctx.apply(|dir, obs| {
        let pid = id(&pid)?;
        dir.get(pid)?;
        dir.update(pid, &body(input)?, obs)
    })
}
async fn remove(ctx: Context, Path(pid): Path<String>) -> Result<Json<Value>> {
    ctx.apply(|dir, _| dir.remove(id(&pid)?))
}
async fn reset(ctx: Context, Path(pid): Path<String>) -> Result<Json<Value>> {
    ctx.apply(|dir, obs| dir.reset(id(&pid)?, obs))
}
async fn observed_test(
    ctx: Context,
    Path(pid): Path<String>,
    params: TestParams,
) -> Result<Json<Value>> {
    let Query(params) = params.map_err(|_| invalid("query"))?;
    ctx.apply(|dir, obs| dir.test_observation(id(&pid)?, params.worker_id, obs))
}
async fn needs(ctx: Context, Path(pid): Path<String>, params: Params) -> Result<Json<Value>> {
    let Query(params) = params.map_err(|_| invalid("query"))?;
    let slug = params.slug.ok_or_else(|| invalid("slug"))?;
    ctx.apply(|dir, obs| dir.needs(id(&pid)?, params.worker_id, &slug, obs))
}
async fn add(ctx: Context, Path(pid): Path<String>, input: Body) -> Result<Json<Value>> {
    let Json(v) = input.map_err(|_| invalid("body"))?;
    let request = serde_json::from_value(v).map_err(|_| invalid("body"))?;
    ctx.apply(|dir, obs| dir.add_copy(id(&pid)?, request, obs))
}
async fn command(
    ctx: Context,
    Path((pid, wid, slug, action)): Path<(String, String, String, String)>,
    input: Bytes,
) -> Result<Json<Value>> {
    if !input.is_empty() {
        let v: Value = serde_json::from_slice(&input).map_err(|_| invalid("body"))?;
        if !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()) {
            return Err(unsupported());
        }
    }
    ctx.apply(|dir, obs| dir.command(id(&pid)?, id(&wid)?, slug.try_into()?, &action, obs))
}
async fn remove_copy(
    ctx: Context,
    Path((pid, wid, slug)): Path<(String, String, String)>,
) -> Result<Response> {
    let out = ctx.apply(|dir, obs| dir.remove_copy(id(&pid)?, id(&wid)?, slug.try_into()?, obs))?;
    let status = if out.0["status"] == "removing" {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, out).into_response())
}
