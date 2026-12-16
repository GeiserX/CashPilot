//! Server-commands worker API listener and switch (**F08**, **F15–F23**).
//!
//! Matches Go `worker_api.go`:
//! - **F08**: `SetServerCommands(on)` persists `serverCommandsOff` / `serverCommandsChosen`
//!   and reports [`ServerCommandsState`].
//! - **F15–F23**: All 9 local HTTP routes:
//!   - `GET /api/health` (F15)
//!   - `GET /api/status` (F16)
//!   - `GET /api/containers` (F17)
//!   - `POST /api/containers/{slug}/deploy` (F18)
//!   - `GET /api/containers/{slug}/deploy-checked` (F19)
//!   - `POST /api/containers/{slug}/deploy-checked` (F20)
//!   - `POST /api/containers/{slug}/{action}` (F21)
//!   - `DELETE /api/containers/{slug}` (F22)
//!   - `GET /api/containers/{slug}/logs` (F23)
//! - Guard enforces: private source only (403), rate limit 120/min (429), wanted (503),
//!   per-worker key present (503), constant-time `Bearer <worker_key>` (401).

use crate::hub::FleetRateLimiter;
use crate::worker_net::{listen_addrs, machine_addrs, pick_url_addr, source_allowed};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use chrono::Utc;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn null_to_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

pub const NO_CONTAINER: &str = "none";
pub const MAX_INSTANCES: i32 = 32;
const MAX_BODY_LIMIT: usize = 1 << 20;
const LAST_COMMAND_FILE: &str = "server_commands_last.json";

/// One container entry returned by `GET /api/containers` (F17).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerApiContainer {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub container_id: String,
    pub image: String,
    pub instance: i32,
}

/// Catalog entry metadata needed by the worker API for deploy validation (F18–F20).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerCatalogEntry {
    pub slug: String,
    pub name: String,
    pub custom: bool,
    pub manual_only: bool,
    pub wallet_managed: bool,
    pub image: String,
    pub image_by_arch: Vec<String>,
}

/// One volume entry in a removal plan (F22).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalVolumeInfo {
    pub source: String,
    pub target: String,
    pub holds: String,
    pub critical: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerRemovalPlan {
    pub catalog_known: bool,
    pub volumes: Vec<RemovalVolumeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerActionError {
    Route { code: String, message: String },
    SecureVmRefusal(String),
    DockerUnavailable(String),
    NotFound(String),
    Conflict(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployTargetError {
    Conflict(String),
    NativeProcess(String),
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerDeployError {
    TargetChanged { actual: String, message: String },
    Validation(String),
    Conflict(String),
}

/// Narrow seam for B19b container/service operations backing the worker API routes.
pub trait WorkerApiBackend: Send + Sync {
    fn worker_name(&self) -> String;
    fn client_id(&self) -> String;
    fn docker_available(&self) -> bool;
    fn ui_connected(&self) -> bool;
    fn proxied_only(&self) -> bool;
    fn worker_api_wanted(&self) -> bool;
    fn current_worker_key(&self) -> String;
    fn catalog_entry(&self, slug: &str) -> Option<WorkerCatalogEntry>;
    fn is_deployed(&self, slug: &str) -> bool;

    fn list_containers(&self) -> BoxFuture<'_, Result<Vec<WorkerApiContainer>, String>>;

    fn deploy_target<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<String, DeployTargetError>>;

    fn deploy<'a>(
        &'a self,
        slug: &'a str,
        env: &'a BTreeMap<String, String>,
        expected_container: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, WorkerDeployError>>;

    fn action<'a>(
        &'a self,
        slug: &'a str,
        action: &'a str,
        instance: i32,
    ) -> BoxFuture<'a, Result<(), WorkerActionError>>;

    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<WorkerRemovalPlan, String>>;

    fn remove<'a>(
        &'a self,
        slug: &'a str,
        delete_volumes: bool,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn logs<'a>(
        &'a self,
        slug: &'a str,
        instance: i32,
        lines: usize,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// Last server command persisted to `<dataDir>/server_commands_last.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCommand {
    pub at: String,
    pub action: String,
    pub slug: String,
    pub ok: bool,
    pub detail: String,
}

/// Dashboard state for Server Commands (F08, matches Go `ServerCommandsState`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCommandsState {
    pub server: String,
    pub on: bool,
    pub listening: bool,
    pub url: String,
    pub problem: String,
    pub firewall_needed: bool,
    pub firewall_rule: bool,
    pub firewall_status: String,
    pub opens: String,
    pub last: Option<ServerCommand>,
    pub server_too_old: bool,
}

/// Compute the unauthenticated `/api/health` identity digest of `worker_key`
/// (matches Go `workerAPIIdentity`: first 16 bytes of SHA-256 hex).
pub fn worker_api_identity(worker_key: &str) -> String {
    let trimmed = worker_key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut hasher = Sha256::new();
    hasher.update(b"cashpilot-desktop server commands\0");
    hasher.update(trimmed.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

/// Constant-time check for `Authorization: Bearer <worker_key>`.
pub fn key_matches(header: Option<&str>, key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(hdr) = header else {
        return false;
    };
    let expected = format!("Bearer {trimmed}");
    hdr.len() == expected.len() && bool::from(hdr.as_bytes().ct_eq(expected.as_bytes()))
}

/// Normalize a Docker image reference to its lowercase repository without tag, digest, or
/// Docker Hub default prefixes (matches Go `imageRepository`).
pub fn image_repository(ref_str: &str) -> String {
    let mut s = ref_str.trim().to_ascii_lowercase();
    if let Some((before_at, _)) = s.split_once('@') {
        s = before_at.to_owned();
    }
    if let Some(colon) = s.rfind(':') {
        let slash = s.rfind('/');
        if slash.is_none_or(|sl| colon > sl) {
            s.truncate(colon);
        }
    }
    for prefix in ["docker.io/", "index.docker.io/", "registry-1.docker.io/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_owned();
            break;
        }
    }
    s.strip_prefix("library/").unwrap_or(&s).to_owned()
}

/// Reports whether `image` names a repository pinned by `entry` (matches Go `catalogImage`).
pub fn catalog_image_matches(entry: &WorkerCatalogEntry, image: &str) -> bool {
    let want = image_repository(image);
    if want.is_empty() {
        return false;
    }
    if image_repository(&entry.image) == want {
        return true;
    }
    entry
        .image_by_arch
        .iter()
        .any(|alt| image_repository(alt) == want)
}

pub fn record_last_command(data_dir: &StdPath, action: &str, slug: &str, ok: bool, answer: &str) {
    let detail = if ok && action == "deploy" {
        "deployed".to_owned()
    } else {
        answer.to_owned()
    };
    let entry = ServerCommand {
        at: Utc::now().to_rfc3339(),
        action: action.to_owned(),
        slug: slug.to_owned(),
        ok,
        detail,
    };
    if let Ok(raw) = serde_json::to_vec(&entry) {
        let _ = write_private_atomic(&data_dir.join(LAST_COMMAND_FILE), &raw);
    }
}

pub fn read_last_command(data_dir: &StdPath) -> Option<ServerCommand> {
    let raw = std::fs::read_to_string(data_dir.join(LAST_COMMAND_FILE)).ok()?;
    let entry: ServerCommand = serde_json::from_str(&raw).ok()?;
    if entry.action.is_empty() {
        None
    } else {
        Some(entry)
    }
}

/// Shared state for the worker API router.
pub struct WorkerApiState {
    pub backend: Arc<dyn WorkerApiBackend>,
    pub data_dir: PathBuf,
    pub limiter: FleetRateLimiter,
    /// Optional override for tests (when `ConnectInfo` is not injected by a TCP socket).
    #[cfg(any(test, feature = "fakes"))]
    pub test_remote_addr: Option<String>,
}

impl WorkerApiState {
    pub fn new(backend: Arc<dyn WorkerApiBackend>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            backend,
            data_dir: data_dir.into(),
            limiter: FleetRateLimiter::new(120, Duration::from_secs(60)),
            #[cfg(any(test, feature = "fakes"))]
            test_remote_addr: None,
        }
    }

    #[cfg(any(test, feature = "fakes"))]
    pub fn with_test_remote_addr(mut self, addr: impl Into<String>) -> Self {
        self.test_remote_addr = Some(addr.into());
        self
    }

    /// Resolve the client's socket address. Fails closed (`None` -> 403) when
    /// `ConnectInfo<SocketAddr>` is absent in production.
    fn remote_addr(&self, extensions: &axum::http::Extensions) -> Option<String> {
        if let Some(ci) = extensions.get::<ConnectInfo<SocketAddr>>() {
            return Some(ci.0.to_string());
        }
        #[cfg(any(test, feature = "fakes"))]
        {
            return self.test_remote_addr.clone();
        }
        #[cfg(not(any(test, feature = "fakes")))]
        {
            None
        }
    }
}

/// Middleware that enforces the worker API guard (private source, rate limit, wanted,
/// key present, constant-time bearer match) BEFORE Axum extracts any request body.
async fn worker_api_guard_middleware(
    State(state): State<Arc<WorkerApiState>>,
    req: Request,
    next: Next,
) -> Response {
    if let Err(resp) = guard_check(&state, req.extensions(), req.headers()) {
        return resp;
    }
    next.run(req).await
}

async fn handle_not_found() -> Response {
    detail_resp(StatusCode::NOT_FOUND, json!("Not Found"))
}

/// Assemble the 9-route worker API Axum [`Router`] (F15–F23).
///
/// Guard middleware runs before any body extractor, and body size is capped at 1 MiB.
pub fn worker_api_router(state: Arc<WorkerApiState>) -> Router {
    let guarded = Router::new()
        .route("/api/status", get(handle_status))
        .route("/api/containers", get(handle_containers))
        .route("/api/containers/{slug}/deploy", post(handle_deploy))
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(handle_deploy_target).post(handle_deploy_checked),
        )
        .route(
            "/api/containers/{slug}/logs",
            get(handle_logs).post(handle_not_found),
        )
        .route("/api/containers/{slug}/{action}", post(handle_action))
        .route("/api/containers/{slug}", delete(handle_remove))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            worker_api_guard_middleware,
        ));

    Router::new()
        .route("/api/health", get(handle_health))
        .merge(guarded)
        .layer(DefaultBodyLimit::max(MAX_BODY_LIMIT))
        .with_state(state)
}

fn detail_resp(status: StatusCode, detail: Value) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn guard_check(
    state: &WorkerApiState,
    extensions: &axum::http::Extensions,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let Some(remote) = state.remote_addr(extensions) else {
        return Err(detail_resp(
            StatusCode::FORBIDDEN,
            json!("Requests are accepted from private networks and Tailscale only"),
        ));
    };
    if !source_allowed(&remote) {
        return Err(detail_resp(
            StatusCode::FORBIDDEN,
            json!("Requests are accepted from private networks and Tailscale only"),
        ));
    }
    let host = remote
        .parse::<SocketAddr>()
        .map(|s| s.ip().to_string())
        .unwrap_or(remote);
    if !state.limiter.allow(&host, Instant::now()) {
        return Err(detail_resp(
            StatusCode::TOO_MANY_REQUESTS,
            json!("Too many requests"),
        ));
    }
    if !state.backend.worker_api_wanted() {
        return Err(detail_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("This computer does not take commands from a CashPilotClub right now"),
        ));
    }
    let key = state.backend.current_worker_key();
    if key.trim().is_empty() {
        return Err(detail_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("This computer has no key from your CashPilotClub yet"),
        ));
    }
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if !key_matches(auth, &key) {
        return Err(detail_resp(
            StatusCode::UNAUTHORIZED,
            json!("Invalid API key"),
        ));
    }
    Ok(())
}

/// F15: `GET /api/health`
async fn handle_health(
    State(state): State<Arc<WorkerApiState>>,
    extensions: axum::http::Extensions,
) -> Response {
    let Some(remote) = state.remote_addr(&extensions) else {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!("Requests are accepted from private networks and Tailscale only"),
        );
    };
    if !source_allowed(&remote) {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!("Requests are accepted from private networks and Tailscale only"),
        );
    }
    let id = worker_api_identity(&state.backend.current_worker_key());
    (StatusCode::OK, Json(json!({ "status": "ok", "id": id }))).into_response()
}

/// F16: `GET /api/status`
async fn handle_status(State(state): State<Arc<WorkerApiState>>) -> Response {
    let list = state.backend.list_containers().await.unwrap_or_default();
    let running = list.iter().filter(|c| c.status == "running").count();
    (
        StatusCode::OK,
        Json(json!({
            "name": state.backend.worker_name(),
            "client_id": state.backend.client_id(),
            "docker_available": state.backend.docker_available(),
            "ui_connected": state.backend.ui_connected(),
            "proxied_only": state.backend.proxied_only(),
            "container_count": list.len(),
            "running_count": running,
        })),
    )
        .into_response()
}

/// F17: `GET /api/containers`
async fn handle_containers(State(state): State<Arc<WorkerApiState>>) -> Response {
    match state.backend.list_containers().await {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => detail_resp(StatusCode::SERVICE_UNAVAILABLE, json!(one_line(&e))),
    }
}

#[derive(Debug, Default, Deserialize)]
struct WorkerDeploySpec {
    #[serde(default, deserialize_with = "null_to_default")]
    image: String,
    #[serde(default, deserialize_with = "null_to_default")]
    env: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "null_to_default")]
    instance: i32,
}

/// F18: `POST /api/containers/{slug}/deploy`
async fn handle_deploy(
    State(state): State<Arc<WorkerApiState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let spec: WorkerDeploySpec = match serde_json::from_slice(&body) {
        Ok(s) => s,
        Err(_) => {
            return detail_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!("The deploy request is not valid JSON in the expected shape"),
            );
        }
    };
    if let Some(entry) = state.backend.catalog_entry(&slug)
        && entry.wallet_managed
    {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!(format!(
                "{} keeps its wallet seed phrase in a file on the machine that runs it. Open CashPilotClub Desktop on that computer to deploy it. Nothing was deployed",
                entry.name
            )),
        );
    }
    match deploy_for_server(&state, &slug, &spec, None).await {
        Ok(container_id) => {
            record_last_command(&state.data_dir, "deploy", &slug, true, &container_id);
            let short = &container_id[..container_id.len().min(12)];
            (
                StatusCode::OK,
                Json(json!({ "status": "deployed", "container_id": short })),
            )
                .into_response()
        }
        Err((status, msg, _)) => {
            record_last_command(&state.data_dir, "deploy", &slug, false, &msg);
            detail_resp(status, json!(msg))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct InstanceQuery {
    #[serde(default)]
    instance: Option<String>,
}

fn parse_instance(raw: Option<&str>) -> Result<i32, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let n: i32 = s
        .parse()
        .map_err(|_| format!("instance must be between 1 and {MAX_INSTANCES}"))?;
    if !(1..=MAX_INSTANCES).contains(&n) {
        return Err(format!("instance must be between 1 and {MAX_INSTANCES}"));
    }
    Ok(n)
}

/// F19: `GET /api/containers/{slug}/deploy-checked`
async fn handle_deploy_target(
    State(state): State<Arc<WorkerApiState>>,
    Path(slug): Path<String>,
    Query(q): Query<InstanceQuery>,
) -> Response {
    let n = match parse_instance(q.instance.as_deref()) {
        Ok(v) => v,
        Err(e) => return detail_resp(StatusCode::BAD_REQUEST, json!(e)),
    };
    if n != 1 {
        return detail_resp(
            StatusCode::BAD_REQUEST,
            json!(
                "CashPilotClub Desktop takes one copy per deploy from your CashPilotClub; add more copies on this computer"
            ),
        );
    }
    let Some(entry) = state.backend.catalog_entry(&slug) else {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!(format!(
                "'{slug}' is not in this computer's catalog, so it cannot be deployed here"
            )),
        );
    };
    if entry.custom || slug.starts_with("custom-") {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!(format!(
                "'{slug}' is not in this computer's catalog, so it cannot be deployed here"
            )),
        );
    }
    match state.backend.deploy_target(&slug).await {
        Ok(target) => (
            StatusCode::OK,
            Json(json!({
                "exists": target != NO_CONTAINER,
                "expected_container": target,
            })),
        )
            .into_response(),
        Err(DeployTargetError::Conflict(msg)) => detail_resp(StatusCode::CONFLICT, json!(msg)),
        Err(DeployTargetError::NativeProcess(msg)) => detail_resp(StatusCode::CONFLICT, json!(msg)),
        Err(DeployTargetError::Unavailable(_)) => detail_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Could not look up the deploy container in Docker."),
        ),
    }
}

/// F20: `POST /api/containers/{slug}/deploy-checked`
async fn handle_deploy_checked(
    State(state): State<Arc<WorkerApiState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let fields: serde_json::Map<String, Value> = match serde_json::from_slice(&body) {
        Ok(Value::Object(map)) => map,
        _ => {
            return detail_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!("The deploy request is not valid JSON in the expected shape"),
            );
        }
    };
    let spec: WorkerDeploySpec = match serde_json::from_slice(&body) {
        Ok(s) => s,
        Err(_) => {
            return detail_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!("The deploy request is not valid JSON in the expected shape"),
            );
        }
    };

    let mut expected = NO_CONTAINER.to_owned();
    let named = fields.contains_key("expected_container");
    if let Some(val) = fields.get("expected_container") {
        match val.as_str() {
            Some(s) => expected = s.to_owned(),
            None => {
                return detail_resp(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!("expected_container must be a container ID or \"none\""),
                );
            }
        }
    }
    let mut replace_existing = false;
    if let Some(val) = fields.get("replace_existing") {
        match val.as_bool() {
            Some(b) => replace_existing = b,
            None => {
                return detail_resp(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!("replace_existing must be true or false"),
                );
            }
        }
    }

    if let Some(entry) = state.backend.catalog_entry(&slug)
        && entry.wallet_managed
    {
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!(format!(
                "{} keeps its wallet seed phrase in a file on the machine that runs it. Open CashPilotClub Desktop on that computer to deploy it. Nothing was deployed",
                entry.name
            )),
        );
    }

    match deploy_for_server(&state, &slug, &spec, Some(&expected)).await {
        Ok(container_id) => {
            record_last_command(&state.data_dir, "deploy", &slug, true, &container_id);
            (
                StatusCode::OK,
                Json(json!({ "status": "deployed", "container_id": container_id })),
            )
                .into_response()
        }
        Err((status, msg, Some(actual))) => {
            record_last_command(&state.data_dir, "deploy", &slug, false, &msg);
            let (code, final_msg) = if replace_existing && !named {
                (
                    "replace_existing",
                    "Update CashPilotClub Desktop to confirm the exact container before replacing it."
                        .to_owned(),
                )
            } else {
                ("deploy_target_changed", msg)
            };
            detail_resp(
                status,
                json!({
                    "error": code,
                    "message": final_msg,
                    "current_container": actual,
                }),
            )
        }
        Err((status, msg, None)) => {
            record_last_command(&state.data_dir, "deploy", &slug, false, &msg);
            detail_resp(status, json!(msg))
        }
    }
}

async fn deploy_for_server(
    state: &WorkerApiState,
    slug: &str,
    spec: &WorkerDeploySpec,
    expected: Option<&str>,
) -> Result<String, (StatusCode, String, Option<String>)> {
    let instance = if spec.instance == 0 { 1 } else { spec.instance };
    if instance != 1 {
        return Err((
            StatusCode::BAD_REQUEST,
            "CashPilotClub Desktop takes one copy per deploy from your CashPilotClub; add more copies on this computer".to_owned(),
            None,
        ));
    }
    let Some(entry) = state.backend.catalog_entry(slug) else {
        return Err((
            StatusCode::FORBIDDEN,
            format!("'{slug}' is not in this computer's catalog, so it cannot be deployed here"),
            None,
        ));
    };
    if entry.custom || slug.starts_with("custom-") {
        return Err((
            StatusCode::FORBIDDEN,
            format!("'{slug}' is not in this computer's catalog, so it cannot be deployed here"),
            None,
        ));
    }
    if entry.manual_only {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "{} has no container, so it cannot be deployed from your CashPilotClub",
                entry.name
            ),
            None,
        ));
    }
    if !catalog_image_matches(&entry, &spec.image) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("'{slug}' runs only the image this computer's catalog pins"),
            None,
        ));
    }
    let mut nvidia_keys: Vec<String> = spec
        .env
        .keys()
        .filter(|k| k.to_ascii_uppercase().starts_with("NVIDIA_"))
        .cloned()
        .collect();
    if !nvidia_keys.is_empty() {
        nvidia_keys.sort();
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "CashPilotClub sets the NVIDIA_ variables itself; refused: {}",
                nvidia_keys.join(", ")
            ),
            None,
        ));
    }
    match state.backend.deploy(slug, &spec.env, expected).await {
        Ok(id) => Ok(id),
        Err(WorkerDeployError::TargetChanged { actual, message }) => {
            Err((StatusCode::CONFLICT, one_line(&message), Some(actual)))
        }
        Err(WorkerDeployError::Validation(msg)) => {
            Err((StatusCode::BAD_REQUEST, one_line(&msg), None))
        }
        Err(WorkerDeployError::Conflict(msg)) => Err((StatusCode::CONFLICT, one_line(&msg), None)),
    }
}

/// F21: `POST /api/containers/{slug}/{action}`
async fn handle_action(
    State(state): State<Arc<WorkerApiState>>,
    Path((slug, action)): Path<(String, String)>,
    Query(q): Query<InstanceQuery>,
) -> Response {
    let done = match action.as_str() {
        "stop" => "stopped",
        "start" => "started",
        "restart" => "restarted",
        _ => return detail_resp(StatusCode::NOT_FOUND, json!("Not Found")),
    };
    let n = match parse_instance(q.instance.as_deref()) {
        Ok(v) => v,
        Err(e) => return detail_resp(StatusCode::BAD_REQUEST, json!(e)),
    };
    if !state.backend.is_deployed(&slug) {
        let msg = format!("{slug} is not deployed on this computer");
        record_last_command(&state.data_dir, &action, &slug, false, &msg);
        return detail_resp(StatusCode::NOT_FOUND, json!(msg));
    }
    match state.backend.action(&slug, &action, n).await {
        Ok(()) => {
            record_last_command(&state.data_dir, &action, &slug, true, done);
            (StatusCode::OK, Json(json!({ "status": done }))).into_response()
        }
        Err(WorkerActionError::Route { code, message }) => {
            record_last_command(&state.data_dir, &action, &slug, false, &message);
            detail_resp(
                StatusCode::FORBIDDEN,
                json!({ "error": code, "message": message }),
            )
        }
        Err(WorkerActionError::SecureVmRefusal(msg)) => {
            record_last_command(&state.data_dir, &action, &slug, false, &msg);
            detail_resp(StatusCode::CONFLICT, json!(msg))
        }
        Err(WorkerActionError::DockerUnavailable(msg)) => {
            let text = format!(
                "Docker is not reachable on this computer: {}",
                one_line(&msg)
            );
            record_last_command(&state.data_dir, &action, &slug, false, &text);
            detail_resp(StatusCode::SERVICE_UNAVAILABLE, json!(text))
        }
        Err(WorkerActionError::NotFound(msg)) => {
            record_last_command(&state.data_dir, &action, &slug, false, &msg);
            detail_resp(StatusCode::NOT_FOUND, json!(msg))
        }
        Err(WorkerActionError::Conflict(msg)) => {
            let line = one_line(&msg);
            record_last_command(&state.data_dir, &action, &slug, false, &line);
            detail_resp(StatusCode::CONFLICT, json!(line))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RemoveQuery {
    #[serde(default)]
    delete_volumes: Option<String>,
    #[serde(default)]
    allow_delete_critical: Option<String>,
    #[serde(default)]
    only_if_restore_unfinished: Option<String>,
}

/// F22: `DELETE /api/containers/{slug}`
async fn handle_remove(
    State(state): State<Arc<WorkerApiState>>,
    Path(slug): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> Response {
    if q.allow_delete_critical.as_deref() == Some("true") {
        let msg = "Deleting data that cannot be recovered is done on this computer, not from your CashPilotClub. Nothing was removed.";
        record_last_command(&state.data_dir, "remove", &slug, false, msg);
        return detail_resp(
            StatusCode::FORBIDDEN,
            json!({ "error": "step_up_rejected", "message": msg }),
        );
    }
    if q.only_if_restore_unfinished.as_deref() == Some("true") {
        return detail_resp(
            StatusCode::CONFLICT,
            json!({
                "error": "restore_cleared",
                "message": "No restore that did not finish is on this computer. Nothing was removed."
            }),
        );
    }
    if !state.backend.is_deployed(&slug) {
        let msg = format!("{slug} is not deployed on this computer");
        record_last_command(&state.data_dir, "remove", &slug, false, &msg);
        return detail_resp(StatusCode::NOT_FOUND, json!(msg));
    }
    let delete_data = q.delete_volumes.as_deref() == Some("true");
    if delete_data {
        let plan = match state.backend.plan_removal(&slug).await {
            Ok(p) => p,
            Err(e) => {
                let line = one_line(&e);
                record_last_command(&state.data_dir, "remove", &slug, false, &line);
                return detail_resp(StatusCode::SERVICE_UNAVAILABLE, json!(line));
            }
        };
        let blocked: Vec<Value> = plan
            .volumes
            .iter()
            .filter(|v| v.critical || !plan.catalog_known)
            .map(|v| json!({ "volume": v.source, "target": v.target, "holds": v.holds }))
            .collect();
        if !blocked.is_empty() {
            let msg = format!("{slug} keeps data that cannot be recovered, so nothing was removed");
            record_last_command(&state.data_dir, "remove", &slug, false, &msg);
            return detail_resp(
                StatusCode::CONFLICT,
                json!({
                    "error": "critical_volume",
                    "message": msg,
                    "blocked": blocked,
                    "critical_set": "",
                    "hint": "Nothing was removed. Remove it without its data, or delete the data on this computer.",
                }),
            );
        }
    }
    match state.backend.remove(&slug, delete_data).await {
        Ok(()) => {
            record_last_command(&state.data_dir, "remove", &slug, true, "removed");
            (StatusCode::OK, Json(json!({ "status": "removed" }))).into_response()
        }
        Err(e) => {
            let line = one_line(&e);
            record_last_command(&state.data_dir, "remove", &slug, false, &line);
            detail_resp(StatusCode::CONFLICT, json!(line))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct LogsQuery {
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    lines: Option<String>,
}

/// F23: `GET /api/containers/{slug}/logs`
async fn handle_logs(
    State(state): State<Arc<WorkerApiState>>,
    Path(slug): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Response {
    let n = match parse_instance(q.instance.as_deref()) {
        Ok(v) => v,
        Err(e) => return detail_resp(StatusCode::BAD_REQUEST, json!(e)),
    };
    let mut lines = 50usize;
    if let Some(raw) = q.lines.as_deref()
        && let Ok(v) = raw.parse::<usize>()
        && v > 0
    {
        lines = v.min(1000);
    }
    if !state.backend.is_deployed(&slug) {
        return detail_resp(
            StatusCode::NOT_FOUND,
            json!(format!("{slug} is not deployed on this computer")),
        );
    }
    match state.backend.logs(&slug, n, lines).await {
        Ok(logs) => (StatusCode::OK, Json(json!({ "logs": logs }))).into_response(),
        Err(e) => detail_resp(StatusCode::SERVICE_UNAVAILABLE, json!(one_line(&e))),
    }
}

fn one_line(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 300 {
        let mut out: String = collapsed.chars().take(299).collect();
        out.push('…');
        out
    } else {
        collapsed
    }
}

/// Format an IP + port as `http://ip:port` (bracketing IPv6 addresses).
pub fn format_worker_api_url(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v4) => format!("http://{v4}:{port}"),
        IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
    }
}

/// Probe `GET http://{addr}/api/health` to check whether another CashPilot Desktop
/// process is already serving the worker API with the same key identity digest
/// (matches Go `otherProcessServes`).
pub async fn other_process_serves(addr: SocketAddr, expected_worker_key: &str) -> bool {
    let expected = worker_api_identity(expected_worker_key);
    if expected.is_empty() {
        return false;
    }
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let url = format!(
        "{}/api/health",
        format_worker_api_url(addr.ip(), addr.port())
    );
    let Ok(resp) = client.get(&url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(val) = resp.json::<Value>().await else {
        return false;
    };
    val.get("id")
        .and_then(|v| v.as_str())
        .is_some_and(|id| id == expected)
}

struct ActiveBinding {
    addr: IpAddr,
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

/// Production listener manager for the server-commands worker API (F08, matches Go
/// `syncWorkerAPI`, `listenWorkerAPI`, and `workerAPIURL`).
///
/// - Binds ONLY on private/Tailscale addresses returned by [`listen_addrs`] (never `0.0.0.0`).
/// - Refuses to bind on Windows unless `firewall_ready` is `true`.
/// - Serves [`worker_api_router`] with `into_make_service_with_connect_info::<SocketAddr>()`
///   so the fail-closed source guard receives the real peer IP.
pub struct WorkerApiListener {
    port: u16,
    bindings: Vec<ActiveBinding>,
}

impl WorkerApiListener {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            bindings: Vec::new(),
        }
    }

    /// Currently bound private IP addresses.
    pub fn bound_addrs(&self) -> Vec<IpAddr> {
        self.bindings.iter().map(|b| b.addr).collect()
    }

    /// Best URL to advertise in heartbeats, preferring the route to `to_server`.
    pub fn worker_api_url(&self, to_server: Option<IpAddr>) -> Option<String> {
        let addrs = self.bound_addrs();
        pick_url_addr(&addrs, to_server).map(|ip| format_worker_api_url(ip, self.port))
    }

    /// Stop all active listeners.
    pub fn stop(&mut self) {
        for b in self.bindings.drain(..) {
            b.cancel.cancel();
            b.handle.abort();
        }
    }

    /// Synchronize active listeners with the desired state (`wanted`, `firewall_ready`)
    /// and the current machine's private interfaces (matches Go `syncWorkerAPI`).
    pub async fn sync(
        &mut self,
        wanted: bool,
        firewall_ready: bool,
        state: Arc<WorkerApiState>,
    ) -> Result<Vec<IpAddr>, String> {
        let should_listen = wanted && (!cfg!(target_os = "windows") || firewall_ready);
        if !should_listen {
            self.stop();
            return Ok(Vec::new());
        }
        let desired = listen_addrs(&machine_addrs());
        self.sync_addrs(&desired, state).await
    }

    /// Bind exactly the private addresses in `desired` (testable with explicit addresses).
    pub async fn sync_addrs(
        &mut self,
        desired: &[IpAddr],
        state: Arc<WorkerApiState>,
    ) -> Result<Vec<IpAddr>, String> {
        // Stop any binding no longer in desired.
        let mut keep = Vec::new();
        for b in self.bindings.drain(..) {
            if desired.contains(&b.addr) {
                keep.push(b);
            } else {
                b.cancel.cancel();
                b.handle.abort();
            }
        }
        self.bindings = keep;

        let mut last_err = None;
        for &ip in desired {
            if self.bindings.iter().any(|b| b.addr == ip) {
                continue;
            }
            let sock = SocketAddr::new(ip, self.port);
            match TcpListener::bind(sock).await {
                Ok(listener) => {
                    let cancel = CancellationToken::new();
                    let stop_tok = cancel.clone();
                    let router = worker_api_router(Arc::clone(&state));
                    let handle = tokio::spawn(async move {
                        let _ = axum::serve(
                            listener,
                            router.into_make_service_with_connect_info::<SocketAddr>(),
                        )
                        .with_graceful_shutdown(async move {
                            stop_tok.cancelled().await;
                        })
                        .await;
                    });
                    self.bindings.push(ActiveBinding {
                        addr: ip,
                        cancel,
                        handle,
                    });
                }
                Err(e) => {
                    last_err = Some(format!("failed to bind {sock}: {e}"));
                }
            }
        }
        if self.bindings.is_empty()
            && let Some(err) = last_err
        {
            return Err(err);
        }
        Ok(self.bound_addrs())
    }
}

impl Drop for WorkerApiListener {
    fn drop(&mut self) {
        self.stop();
    }
}
