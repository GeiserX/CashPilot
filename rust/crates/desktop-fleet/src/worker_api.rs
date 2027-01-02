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
use cashpilot_desktop_runtime::config::Pairing;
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
    /// `docker.image_by_arch`: architecture family (`amd64`, `arm64`, `arm`) to image.
    pub image_by_arch: BTreeMap<String, String>,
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
    /// `DesktopApp::proxied_only`, the answer the start check takes; one that cannot be read
    /// counts as on.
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

/// The canonical form of an image reference, for an exact comparison: the repository
/// as [`image_repository`] gives it, then the tag (`latest` when neither a tag nor a
/// digest is given), then the digest. Tags and digests keep their case.
pub fn canonical_image(ref_str: &str) -> String {
    let trimmed = ref_str.trim();
    let (name, digest) = match trimmed.split_once('@') {
        Some((n, d)) => (n, Some(d)),
        None => (trimmed, None),
    };
    let tag = match (name.rfind(':'), name.rfind('/')) {
        (Some(colon), slash) if slash.is_none_or(|sl| colon > sl) => Some(&name[colon + 1..]),
        _ => None,
    };
    let repo = image_repository(name);
    if repo.is_empty() {
        return String::new();
    }
    let mut out = repo;
    match (tag, digest) {
        (Some(t), _) => {
            out.push(':');
            out.push_str(t);
        }
        (None, None) => out.push_str(":latest"),
        (None, Some(_)) => {}
    }
    if let Some(d) = digest {
        out.push('@');
        out.push_str(d);
    }
    out
}

/// Reports whether `image` is exactly the image this computer runs for `entry`: the
/// catalog's image for this machine's architecture ([`worker_catalog_image`]), same
/// repository, same tag and same digest. The backend deploys only that image, so a
/// request for any other tag or digest, or another architecture's pin, is refused
/// instead of being answered `deployed` for an image that was never run. Go
/// `catalogImage` (`worker_api.go:544-558`) compares the repository only.
pub fn catalog_image_matches(entry: &WorkerCatalogEntry, image: &str) -> bool {
    catalog_image_matches_on(entry, image, std::env::consts::ARCH)
}

/// [`catalog_image_matches`] on a machine whose architecture is `machine`.
pub fn catalog_image_matches_on(entry: &WorkerCatalogEntry, image: &str, machine: &str) -> bool {
    let want = canonical_image(image);
    !want.is_empty() && canonical_image(&worker_catalog_image(entry, machine)) == want
}

/// The image `entry` runs on a machine whose architecture is `machine`: the catalog's
/// image for its architecture family, else the default image (Go
/// `runtime.ImageForArch`, `arch.go:191-199`).
pub fn worker_catalog_image(entry: &WorkerCatalogEntry, machine: &str) -> String {
    let family = crate::catalog_spec::arch_family(machine);
    match entry.image_by_arch.get(family).map(|s| s.trim()) {
        Some(img) if !family.is_empty() && !img.is_empty() => img.to_owned(),
        _ => entry.image.clone(),
    }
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
            self.test_remote_addr.clone()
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
            json!("This computer does not take commands from a CashPilot Club right now"),
        ));
    }
    let key = state.backend.current_worker_key();
    if key.trim().is_empty() {
        return Err(detail_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("This computer has no key from your CashPilot Club yet"),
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
                "{} keeps its wallet seed phrase in a file on the machine that runs it. Open CashPilot Club Desktop on that computer to deploy it. Nothing was deployed",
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
                "CashPilot Club Desktop takes one copy per deploy from your CashPilot Club; add more copies on this computer"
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
                "{} keeps its wallet seed phrase in a file on the machine that runs it. Open CashPilot Club Desktop on that computer to deploy it. Nothing was deployed",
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
                    "Update CashPilot Club Desktop to confirm the exact container before replacing it."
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
            "CashPilot Club Desktop takes one copy per deploy from your CashPilot Club; add more copies on this computer".to_owned(),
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
                "{} has no container, so it cannot be deployed from your CashPilot Club",
                entry.name
            ),
            None,
        ));
    }
    if !catalog_image_matches(&entry, &spec.image) {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "'{slug}' runs only the image this computer's catalog pins ({}), not {}; update CashPilot Club on the computer whose catalog is older",
                one_line(&worker_catalog_image(&entry, std::env::consts::ARCH)),
                one_line(&spec.image)
            ),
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
                "CashPilot Club sets the NVIDIA_ variables itself; refused: {}",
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
        let msg = "Deleting data that cannot be recovered is done on this computer, not from your CashPilot Club. Nothing was removed.";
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

/// Go `otherProcessServes` reads at most this much of the `/api/health` reply
/// (`io.LimitReader(resp.Body, 4096)`, worker_api.go:313).
pub const HEALTH_PROBE_MAX_BODY: usize = 4096;

/// Probe `GET http://{addr}/api/health` to check whether another CashPilot Desktop
/// process is already serving the worker API with the same key identity digest
/// (Go `otherProcessServes`, worker_api.go:299-316).
///
/// The probe goes straight to `addr`, never through a proxy from `HTTP_PROXY` or the
/// system settings: the answer must come from this computer's own port. It never
/// follows a redirect, and it reads at most [`HEALTH_PROBE_MAX_BODY`] bytes.
pub async fn other_process_serves(addr: SocketAddr, expected_worker_key: &str) -> bool {
    let expected = worker_api_identity(expected_worker_key);
    if expected.is_empty() {
        return false;
    }
    let Ok(client) = crate::protocol::http_client_builder()
        .no_proxy()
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
    let Ok(mut resp) = client.get(&url).send().await else {
        return false;
    };
    // Go decodes whatever came back, whatever the status (worker_api.go:305-316). Go's
    // decoder returns as soon as the first JSON value is complete, without waiting for
    // the end of the body; a value still incomplete at the cap fails.
    let mut body = Vec::new();
    while body.len() < HEALTH_PROBE_MAX_BODY {
        if first_json_value_complete(&body) {
            break;
        }
        let Ok(Some(chunk)) = resp.chunk().await else {
            break;
        };
        let room = HEALTH_PROBE_MAX_BODY - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    health_body_matches(&body, &expected)
}

/// Whether `body` starts with one complete JSON value (anything may follow it).
fn first_json_value_complete(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    let mut values = serde_json::Deserializer::from_str(&text).into_iter::<serde::de::IgnoredAny>();
    match values.next() {
        Some(Ok(_)) => true,
        Some(Err(e)) => !e.is_eof(),
        None => false,
    }
}

/// Go's check of an `/api/health` reply in `otherProcessServes` (worker_api.go:309-316):
/// decode the first JSON value of at most [`HEALTH_PROBE_MAX_BODY`] bytes into
/// a struct whose one field `ID` carries the tag `json:"id"`, and compare `ID` with
/// `want` in constant time.
///
/// It keeps Go's `encoding/json` rules: anything after the first value is ignored, the
/// key matches without regard to case, the last `id` wins, a `null` keeps the earlier
/// value, any other non-string `id` fails, and invalid UTF-8 is read as U+FFFD.
pub fn health_body_matches(body: &[u8], want: &str) -> bool {
    struct GoHealth(Option<String>);
    impl<'de> Deserialize<'de> for GoHealth {
        fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = GoHealth;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object or null")
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<GoHealth, E> {
                    Ok(GoHealth(Some(String::new())))
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<GoHealth, A::Error> {
                    let mut id = String::new();
                    let mut bad = false;
                    while let Some(key) = map.next_key::<String>()? {
                        let value: Value = map.next_value()?;
                        if !key.eq_ignore_ascii_case("id") {
                            continue;
                        }
                        match value {
                            Value::String(s) => id = s,
                            Value::Null => {}
                            _ => bad = true,
                        }
                    }
                    Ok(GoHealth((!bad).then_some(id)))
                }
            }
            de.deserialize_any(V)
        }
    }

    let text = String::from_utf8_lossy(&body[..body.len().min(HEALTH_PROBE_MAX_BODY)]);
    let mut values = serde_json::Deserializer::from_str(&text).into_iter::<GoHealth>();
    match values.next() {
        Some(Ok(GoHealth(Some(id)))) => bool::from(id.as_bytes().ct_eq(want.as_bytes())),
        _ => false,
    }
}

/// Go's `net.Listen` error text for a failed bind on `sock` (`listen tcp <addr>: bind:
/// <errno text>`), which `syncWorkerAPI` puts in `go.app.commands.listenFailed`
/// (`worker_api.go:228,233`). Go's Unix errno texts are the C library's with a lower-case
/// first letter; on Windows Go keeps the system message as it is.
pub fn go_listen_error(sock: SocketAddr, err: &std::io::Error) -> String {
    let mut text = err.to_string();
    if let Some(at) = text.rfind(" (os error ") {
        text.truncate(at);
    }
    if cfg!(unix) {
        let mut chars = text.chars();
        if let Some(first) = chars.next() {
            text = first.to_lowercase().chain(chars).collect();
        }
    }
    format!("listen tcp {sock}: bind: {text}")
}

/// Bind a listening socket the way Go's `net.Listen("tcp", addr)` does (the seam Go's
/// tests replace through `listenTCP`, `worker_api.go:63`).
pub type WorkerApiBindFn =
    dyn Fn(SocketAddr) -> std::io::Result<std::net::TcpListener> + Send + Sync;

fn bind_tcp(sock: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    let l = std::net::TcpListener::bind(sock)?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// What one [`WorkerApiListener::sync`] reads besides the machine's addresses (Go
/// `syncWorkerAPI`'s `a.cfg`, `workerAPIWanted`, `firewallStatusFor`, `i18n.T`).
pub struct WorkerApiSyncContext<'a> {
    /// The saved pairing and its credential (Go `a.cfg`).
    pub store: &'a crate::pairing::PairingStore<'a>,
    /// Go `workerAPIWanted`: joined and the server-commands switch on. Read again
    /// under the pairing lock before each bind.
    pub wanted: &'a (dyn Fn() -> bool + Send + Sync),
    /// Go `firewallStatusFor(p)` where a firewall rule is needed (Windows,
    /// `firewallRuleNeeded`); `None` where none is.
    pub firewall_status: Option<&'a (dyn Fn(&Pairing) -> String + Send + Sync)>,
    /// Go `a.window`: the window promotes a fallback credential when it reads the key.
    pub window: bool,
    /// The locale Go's `i18n.T` renders the problem text in.
    pub locale: &'a str,
}

struct ActiveBinding {
    addr: IpAddr,
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

/// Production listener manager for the server-commands worker API (F08, matches Go
/// `syncWorkerAPI`, `listenWorkerAPI`, `closeWorkerListeners` and `workerAPIURL`,
/// `worker_api.go:164-355`).
///
/// - Binds ONLY on private/Tailscale addresses returned by [`listen_addrs`] (never `0.0.0.0`).
/// - Binds only while the pairing it read is still the saved one: each bind runs under
///   the pairing lock through [`crate::pairing::PairingStore::update_pairing`].
/// - A port the other CashPilot process of this computer already serves (same key
///   identity, [`other_process_serves`]) counts as served "elsewhere", not as a failure.
/// - Serves [`worker_api_router`] with Go's server deadlines
///   ([`crate::go_http::WORKER_API_TIMEOUTS`]) and `ConnectInfo<SocketAddr>` on every
///   request, so the fail-closed source guard receives the real peer IP.
pub struct WorkerApiListener {
    port: u16,
    bindings: Vec<ActiveBinding>,
    /// Accept loops told to stop whose sockets may still be open. A handle leaves only
    /// once its loop has returned, so a cancelled `shutdown` or sync leaves it here
    /// for the next one to wait on.
    closing: Vec<tokio::task::JoinHandle<()>>,
    elsewhere: Vec<IpAddr>,
    problem: String,
    bind: Arc<WorkerApiBindFn>,
}

impl WorkerApiListener {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            bindings: Vec::new(),
            closing: Vec::new(),
            elsewhere: Vec::new(),
            problem: String::new(),
            bind: Arc::new(bind_tcp),
        }
    }

    /// Replace how a listening socket is opened (Go tests swap `listenTCP`).
    pub fn with_bind_fn(mut self, bind: Arc<WorkerApiBindFn>) -> Self {
        self.bind = bind;
        self
    }

    /// Addresses this process serves.
    pub fn bound_addrs(&self) -> Vec<IpAddr> {
        self.bindings.iter().map(|b| b.addr).collect()
    }

    /// Addresses the other CashPilot process of this computer serves (Go
    /// `workerAPI.elsewhere`).
    pub fn elsewhere_addrs(&self) -> Vec<IpAddr> {
        self.elsewhere.clone()
    }

    /// Go `ServerCommandsState.Listening`: served here or in the other process
    /// (`worker_api.go:982`).
    pub fn listening(&self) -> bool {
        !self.bindings.is_empty() || !self.elsewhere.is_empty()
    }

    /// Go `workerAPI.problem`, already rendered in the sync's locale; empty when none.
    pub fn problem(&self) -> &str {
        &self.problem
    }

    /// Best URL to advertise in heartbeats, preferring the route to `to_server` (Go
    /// `workerAPIURL`, `worker_api.go:333-355`: addresses served here and elsewhere,
    /// sorted).
    pub fn worker_api_url(&self, to_server: Option<IpAddr>) -> Option<String> {
        let mut serving = self.bound_addrs();
        serving.extend(self.elsewhere.iter().copied());
        serving.sort();
        pick_url_addr(&serving, to_server).map(|ip| format_worker_api_url(ip, self.port))
    }

    /// Stop all active listeners and wait until each accept loop has returned, so its
    /// socket is closed and the same address can be bound again at once (Go
    /// `closeWorkerListeners` closes each listener before it returns). Open
    /// connections still finish their request.
    pub async fn shutdown(&mut self) {
        self.close_except(&[]).await;
    }

    /// Ask all active listeners to stop, without waiting. For `Drop`, which cannot
    /// await: a socket may stay open for a moment after this returns. Use
    /// [`Self::shutdown`] where the address is bound again. The stopped loops are kept
    /// with any already closing, so a later [`Self::shutdown`] or sync waits for them.
    pub fn stop(&mut self) {
        for b in self.bindings.drain(..) {
            b.cancel.cancel();
            self.closing.push(b.handle);
        }
    }

    /// Accept loops told to stop that have not been waited for yet.
    pub fn closing_count(&self) -> usize {
        self.closing.len()
    }

    /// Go `syncWorkerAPI` on this machine's private and Tailscale addresses.
    pub async fn sync(&mut self, ctx: &WorkerApiSyncContext<'_>, state: Arc<WorkerApiState>) {
        let addrs = listen_addrs(&machine_addrs());
        self.sync_with_addrs(ctx, &addrs, state).await;
    }

    /// Go `syncWorkerAPI` (`worker_api.go:164-236`) with the listen addresses given.
    pub async fn sync_with_addrs(
        &mut self,
        ctx: &WorkerApiSyncContext<'_>,
        addrs: &[IpAddr],
        state: Arc<WorkerApiState>,
    ) {
        // The pairing lock waits on the async timer, so a holder on this thread can finish.
        let never = CancellationToken::new();
        let read = ctx.store.read_pairing_credential_async(false, &never).await;
        let (p, wanted) = match read {
            Ok((p, key)) => {
                let wanted = (ctx.wanted)()
                    && !p.suspended
                    && !p.server_url.is_empty()
                    && !key.worker.is_empty();
                (p, wanted)
            }
            Err(_) => (Pairing::default(), false),
        };
        let firewall_status = match ctx.firewall_status {
            Some(status_for) if wanted => status_for(&p),
            _ => String::new(),
        };
        let waiting_for_rule =
            wanted && ctx.firewall_status.is_some() && firewall_status != "ready";
        let want: Vec<IpAddr> = if wanted && !waiting_for_rule {
            addrs.to_vec()
        } else {
            Vec::new()
        };
        self.close_except(&want).await;
        if want.is_empty() {
            self.elsewhere.clear();
            self.problem = if firewall_status == "unknown" {
                self.text(ctx, "go.app.commands.firewallUnknown", None)
            } else if waiting_for_rule {
                self.text(ctx, "go.app.commands.firewallWaiting", None)
            } else if wanted {
                self.text(ctx, "go.app.commands.noAddress", None)
            } else {
                String::new()
            };
            return;
        }

        let mut elsewhere = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for &ip in &want {
            if self.bindings.iter().any(|b| b.addr == ip) {
                continue;
            }
            let sock = SocketAddr::new(ip, self.port);
            let bind = Arc::clone(&self.bind);
            let mut bound = None;
            let mut changed = false;
            let res = ctx
                .store
                .update_pairing_async(&p.revision, &never, |current| {
                    if *current != p || !(ctx.wanted)() {
                        changed = true;
                        return Err(String::new());
                    }
                    match bind(sock) {
                        Ok(l) => {
                            bound = Some(l);
                            Ok(())
                        }
                        Err(e) => Err(go_listen_error(sock, &e)),
                    }
                })
                .await;
            if changed || matches!(res, Err(crate::pairing::PairingStoreError::Changed)) {
                // Go: the pairing changed under this sync; the next one starts over.
                return;
            }
            match (res, bound) {
                (Ok(_), Some(l)) => match TcpListener::from_std(l) {
                    Ok(listener) => self.serve(ip, listener, Arc::clone(&state)),
                    Err(e) => failures.push(go_listen_error(sock, &e)),
                },
                (Ok(_), None) => {}
                (Err(err), _) => {
                    let key = self.current_worker_key(ctx).await;
                    let serves = other_process_serves(sock, &key).await;
                    // The probe answered for the pairing and key read before it. If
                    // either changed while it ran, its answer is about the old pairing:
                    // drop it and every address published for that pairing.
                    if !self.still_current(ctx, &p, &key).await {
                        self.elsewhere.clear();
                        return;
                    }
                    // Server Commands turned off while the probe ran: nothing is served
                    // or reported, as a sync with the switch off leaves it.
                    if !(ctx.wanted)() {
                        self.close_except(&[]).await;
                        self.elsewhere.clear();
                        self.problem = String::new();
                        return;
                    }
                    if serves {
                        elsewhere.push(ip);
                        continue;
                    }
                    failures.push(match err {
                        crate::pairing::PairingStoreError::Io(msg) => msg,
                        other => other.to_string(),
                    });
                }
            }
        }
        self.elsewhere = elsewhere;
        self.problem = String::new();
        if self.bindings.is_empty()
            && self.elsewhere.is_empty()
            && let Some(first) = failures.first()
        {
            self.problem = self.text(ctx, "go.app.commands.listenFailed", Some(first));
        }
    }

    /// Go `i18n.T(key)`, or `i18n.T(key, "port", workerAPIPort, "error", err)`.
    fn text(&self, ctx: &WorkerApiSyncContext<'_>, key: &str, error: Option<&str>) -> String {
        let params = match error {
            Some(err) => json!({"port": self.port, "error": err}),
            None => json!({}),
        };
        cashpilot_desktop_app::i18n::t_params(ctx.locale, key, &params)
    }

    /// Go `currentWorkerKey` (`worker_api.go:318-329`).
    async fn current_worker_key(&self, ctx: &WorkerApiSyncContext<'_>) -> String {
        match ctx
            .store
            .read_pairing_credential_async(ctx.window, &CancellationToken::new())
            .await
        {
            Ok((p, key)) if !p.suspended && !p.server_url.is_empty() => {
                key.worker.trim().to_owned()
            }
            _ => String::new(),
        }
    }

    /// Whether the pairing is still `p` and its worker key still `key`.
    async fn still_current(&self, ctx: &WorkerApiSyncContext<'_>, p: &Pairing, key: &str) -> bool {
        matches!(ctx.store.read_pairing(), Ok(Some(now)) if now == *p)
            && self.current_worker_key(ctx).await == key
    }

    /// Go `closeWorkerListeners(keep)`: close every listener whose address is not kept.
    async fn close_except(&mut self, keep: &[IpAddr]) {
        let mut kept = Vec::new();
        for b in self.bindings.drain(..) {
            if keep.contains(&b.addr) {
                kept.push(b);
            } else {
                b.cancel.cancel();
                self.closing.push(b.handle);
            }
        }
        self.bindings = kept;
        // The accept loop returns at once on cancel, so its socket is closed before a
        // later bind of the same address. Each handle is awaited where it is kept and
        // removed only after its loop returned, so a cancelled wait loses none.
        while let Some(handle) = self.closing.first_mut() {
            let _ = handle.await;
            self.closing.remove(0);
        }
    }

    /// Go `listenWorkerAPI`'s serve half.
    fn serve(&mut self, ip: IpAddr, listener: TcpListener, state: Arc<WorkerApiState>) {
        let cancel = CancellationToken::new();
        let router = worker_api_router(state);
        let handle = tokio::spawn(crate::go_http::serve_go_style(
            listener,
            router,
            crate::go_http::WORKER_API_TIMEOUTS,
            cancel.clone(),
        ));
        self.bindings.push(ActiveBinding {
            addr: ip,
            cancel,
            handle,
        });
    }
}

impl Drop for WorkerApiListener {
    fn drop(&mut self) {
        self.stop();
    }
}
