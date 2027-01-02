//! The routes that manage browser desktops. The worker serves them over its own Docker, and
//! the server serves the same ones for each worker, to people who may change things.
#![forbid(unsafe_code)]

use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{FromRequestParts, Query, RawPathParams, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use cashpilot_desktop_instances::{DesktopInstance, InstanceId, Route, SecurityScorecard};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

/// The longest name of a browser, in letters.
pub const MAX_NAME: usize = 64;
/// The browsers of one worker.
pub const MAX_BROWSERS: usize = 20;

/// A name as the worker keeps it. `None` when it may not be used.
pub fn browser_name(raw: &str) -> Option<&str> {
    let name = raw.trim();
    let ok = (1..=MAX_NAME).contains(&name.chars().count()) && !name.chars().any(char::is_control);
    ok.then_some(name)
}

/// The server's answers when a provider's limits refuse a request, as keys of `app/i18n`. Each
/// takes `name`, the provider's name.
pub const PROXY_REFUSED: &str = "desktops.terms.proxy_refused";
pub const HOUSEHOLD_REFUSED: &str = "desktops.terms.household_refused";
/// What follows [`HOUSEHOLD_REFUSED`]: who has it already, with `worker` and `browser`.
pub const HOUSEHOLD_BROWSER: &str = "desktops.terms.household_browser";
/// With `worker`.
pub const HOUSEHOLD_CONTAINER: &str = "desktops.terms.household_container";
/// With `worker`, which does not answer.
pub const HOUSEHOLD_SILENT: &str = "desktops.terms.household_silent";
/// And then why two workers count as one household.
pub const HOUSEHOLD_SAME_ADDRESS: &str = "desktops.terms.household_same_address";
/// With `worker`, the one without an IPv4 address.
pub const HOUSEHOLD_ADDRESS_UNKNOWN: &str = "desktops.terms.household_address_unknown";
/// With `worker` and `other`, both without an IPv4 address.
pub const HOUSEHOLD_ADDRESSES_UNKNOWN: &str = "desktops.terms.household_addresses_unknown";

/// What an error says to the owner. A worker also gives the `{"code", "params"}` of its words, and
/// the server puts them into the language of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    pub text: String,
    pub reason: Option<Value>,
}

impl std::fmt::Display for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl<T: Into<String>> From<T> for Words {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            reason: None,
        }
    }
}

/// The `error` of a worker's refusal that has a reason.
pub const REFUSAL: &str = "browser";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    #[error("{0}")]
    InvalidInput(Words),
    #[error("{0}")]
    NotFound(Words),
    #[error("{0}")]
    Conflict(Words),
    /// There is no proven fence and no tunnel, so the browser was not started.
    #[error("{0}")]
    NotFenced(Words),
    /// The worker or its Docker does not answer.
    #[error("{0}")]
    Unavailable(Words),
    #[error("{0}")]
    Internal(Words),
}

impl RuntimeError {
    pub fn words(&self) -> &Words {
        match self {
            Self::InvalidInput(words)
            | Self::NotFound(words)
            | Self::Conflict(words)
            | Self::NotFenced(words)
            | Self::Unavailable(words)
            | Self::Internal(words) => words,
        }
    }
}

impl IntoResponse for RuntimeError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::InvalidInput(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) | Self::NotFenced(_) => StatusCode::CONFLICT,
            Self::Unavailable(_) => StatusCode::BAD_GATEWAY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let words = self.words();
        let detail = match &words.reason {
            Some(reason) => json!({
                "error": REFUSAL,
                "message": words.text,
                "code": reason["code"],
                "params": reason["params"],
            }),
            None => json!(words.text),
        };
        (status, Json(json!({ "detail": detail }))).into_response()
    }
}

// The requests refuse a field or a route that this version does not know. The server can be newer
// than the worker, and a clear refusal is better than a browser that quietly runs without an
// option the owner asked for. So a later server must leave out a new optional field when it is not
// set, or a 4.1.0 worker refuses every request. Answers do the opposite: see `DesktopInstance`.

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDesktop {
    /// Without one the worker takes `default`, or picks a free one.
    #[serde(default)]
    pub id: Option<InstanceId>,
    pub name: String,
    #[serde(default, deserialize_with = "known_route")]
    pub route: Route,
    /// Catalog services. The worker takes the extension ids from its own catalog.
    #[serde(default)]
    pub extensions: Vec<String>,
}

/// A field that is not there stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateDesktop {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "known_route_or_none")]
    pub route: Option<Route>,
}

/// A [`Route`] in a request. `Route` itself is also read from answers, so it ignores what it does
/// not know.
#[derive(Deserialize)]
#[serde(tag = "via", rename_all = "snake_case", deny_unknown_fields)]
enum AskedRoute {
    // Without the braces serde ignores the other fields.
    Fenced {},
    Proxy { proxy_id: i64 },
}

impl From<AskedRoute> for Route {
    fn from(asked: AskedRoute) -> Self {
        match asked {
            AskedRoute::Fenced {} => Self::Fenced,
            AskedRoute::Proxy { proxy_id } => Self::Proxy { proxy_id },
        }
    }
}

fn known_route<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Route, D::Error> {
    AskedRoute::deserialize(deserializer).map(Route::from)
}

fn known_route_or_none<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Route>, D::Error> {
    Option::<AskedRoute>::deserialize(deserializer).map(|asked| asked.map(Route::from))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetExtensions {
    /// The whole list: an extension that is not in it is removed from the browser.
    pub extensions: Vec<String>,
}

/// What happens to the logins when a browser is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    #[default]
    Keep,
    Delete,
}

/// The browsers of one worker.
#[async_trait]
pub trait DesktopRuntime: Send + Sync {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError>;
    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError>;
    async fn create(&self, request: CreateDesktop) -> Result<DesktopInstance, RuntimeError>;
    async fn update(
        &self,
        id: &InstanceId,
        request: UpdateDesktop,
    ) -> Result<DesktopInstance, RuntimeError>;
    async fn start(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError>;
    async fn stop(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError>;
    /// Pulls the newest build of the image and creates the container again on its profile.
    async fn update_image(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError>;
    async fn set_extensions(
        &self,
        id: &InstanceId,
        slugs: Vec<String>,
    ) -> Result<DesktopInstance, RuntimeError>;
    /// Runs the checks now. `None` when the browser does not run.
    async fn verify(&self, id: &InstanceId) -> Result<Option<SecurityScorecard>, RuntimeError>;
    async fn delete(&self, id: &InstanceId, profile: Profile) -> Result<(), RuntimeError>;
}

/// The server's way to each worker.
#[async_trait]
pub trait DesktopFleet: Send + Sync {
    async fn worker(&self, worker_id: i64) -> Result<Arc<dyn DesktopRuntime>, RuntimeError>;
}

#[derive(Clone)]
enum Backend {
    Worker(Arc<dyn DesktopRuntime>),
    #[cfg(feature = "server")]
    Fleet(Arc<dyn DesktopFleet>),
}

/// The worker's routes, at `/api/desktops`. The worker puts its own key check in front.
pub fn worker_routes(runtime: Arc<dyn DesktopRuntime>) -> Router {
    routes("/api/desktops", Backend::Worker(runtime))
}

/// The server's routes, at `/api/workers/{worker_id}/desktops`. Each one refuses a caller who
/// is not an owner or a writer, also when no login check runs in front of it.
#[cfg(feature = "server")]
pub fn server_routes(fleet: Arc<dyn DesktopFleet>) -> Router {
    routes("/api/workers/{worker_id}/desktops", Backend::Fleet(fleet))
}

fn routes(base: &str, backend: Backend) -> Router {
    let at = |rest: &str| format!("{base}{rest}");
    Router::new()
        .route(base, get(list).post(create))
        .route(&at("/{id}"), get(read).patch(update).delete(delete))
        .route(&at("/{id}/start"), post(start))
        .route(&at("/{id}/stop"), post(stop))
        .route(&at("/{id}/update-image"), post(update_image))
        .route(&at("/{id}/extensions"), put(set_extensions))
        .route(&at("/{id}/verify"), post(verify))
        .with_state(backend)
}

/// The worker a request is for. The only way to a runtime, so no handler can skip the
/// permission check.
struct Target(Arc<dyn DesktopRuntime>);

impl FromRequestParts<Backend> for Target {
    type Rejection = Response;

    #[cfg_attr(not(feature = "server"), allow(unused_variables))]
    async fn from_request_parts(parts: &mut Parts, backend: &Backend) -> Result<Self, Response> {
        match backend {
            Backend::Worker(runtime) => Ok(Self(runtime.clone())),
            #[cfg(feature = "server")]
            Backend::Fleet(fleet) => {
                use cashpilot_server_auth::{Principal, Role};
                let refuse =
                    |status, detail| (status, Json(json!({ "detail": detail }))).into_response();
                match parts.extensions.get::<Principal>().map(|p| p.role) {
                    Some(Role::Owner | Role::Writer) => {}
                    Some(_) => {
                        return Err(refuse(
                            StatusCode::FORBIDDEN,
                            "Your account cannot manage browsers",
                        ));
                    }
                    None => return Err(refuse(StatusCode::UNAUTHORIZED, "Not signed in")),
                }
                let worker_id = param(parts, "worker_id")
                    .await
                    .and_then(|raw| raw.parse().ok())
                    .ok_or_else(|| RuntimeError::NotFound("That worker".into()).into_response())?;
                let runtime = fleet
                    .worker(worker_id)
                    .await
                    .map_err(IntoResponse::into_response)?;
                Ok(Self(runtime))
            }
        }
    }
}

struct Id(InstanceId);

impl FromRequestParts<Backend> for Id {
    type Rejection = RuntimeError;

    async fn from_request_parts(parts: &mut Parts, _: &Backend) -> Result<Self, RuntimeError> {
        let raw = param(parts, "id").await.unwrap_or_default();
        InstanceId::new(raw)
            .map(Self)
            .map_err(|err| RuntimeError::InvalidInput(err.to_string().into()))
    }
}

async fn param(parts: &mut Parts, name: &str) -> Option<String> {
    let params = RawPathParams::from_request_parts(parts, &()).await.ok()?;
    params
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_owned())
}

fn body<T>(json: Result<Json<T>, JsonRejection>) -> Result<T, RuntimeError> {
    json.map(|Json(value)| value)
        .map_err(|err| RuntimeError::InvalidInput(err.body_text().into()))
}

type One = Result<Json<DesktopInstance>, RuntimeError>;

async fn list(Target(runtime): Target) -> Result<Json<Vec<DesktopInstance>>, RuntimeError> {
    Ok(Json(runtime.list().await?))
}

async fn create(
    Target(runtime): Target,
    request: Result<Json<CreateDesktop>, JsonRejection>,
) -> Result<(StatusCode, Json<DesktopInstance>), RuntimeError> {
    let created = runtime.create(body(request)?).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn read(Target(runtime): Target, Id(id): Id) -> One {
    Ok(Json(runtime.get(&id).await?))
}

async fn update(
    Target(runtime): Target,
    Id(id): Id,
    request: Result<Json<UpdateDesktop>, JsonRejection>,
) -> One {
    Ok(Json(runtime.update(&id, body(request)?).await?))
}

async fn start(Target(runtime): Target, Id(id): Id) -> One {
    Ok(Json(runtime.start(&id).await?))
}

async fn stop(Target(runtime): Target, Id(id): Id) -> One {
    Ok(Json(runtime.stop(&id).await?))
}

async fn update_image(Target(runtime): Target, Id(id): Id) -> One {
    Ok(Json(runtime.update_image(&id).await?))
}

async fn set_extensions(
    Target(runtime): Target,
    Id(id): Id,
    request: Result<Json<SetExtensions>, JsonRejection>,
) -> One {
    let slugs = body(request)?.extensions;
    Ok(Json(runtime.set_extensions(&id, slugs).await?))
}

async fn verify(
    Target(runtime): Target,
    Id(id): Id,
) -> Result<Json<Option<SecurityScorecard>>, RuntimeError> {
    Ok(Json(runtime.verify(&id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    #[serde(default)]
    delete_profile: bool,
}

async fn delete(
    Target(runtime): Target,
    Id(id): Id,
    query: Result<Query<DeleteQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<StatusCode, RuntimeError> {
    let Query(query) = query.map_err(|err| RuntimeError::InvalidInput(err.body_text().into()))?;
    let profile = if query.delete_profile {
        Profile::Delete
    } else {
        Profile::Keep
    };
    runtime.delete(&id, profile).await?;
    Ok(StatusCode::NO_CONTENT)
}
