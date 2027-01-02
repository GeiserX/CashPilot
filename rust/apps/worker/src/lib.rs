//! Real authenticated 8081 HTTP listener for `cashpilot-worker`, mounting all
//! 45 Python 3.x worker routes behind constant-time per-worker Bearer auth.
#![forbid(unsafe_code)]

pub mod activity;
pub mod catalog;
pub mod container_routes;
pub mod deploy;
pub mod desktops;
pub mod docs;
pub mod fence_helper;
pub mod gpu;
pub mod guards;
mod gvisor;
pub mod health;
pub mod heartbeat;
pub mod i18n;
pub mod identity;
pub mod isolation_check;
pub mod isolation_probe;
pub mod isolation_routes;
pub mod lan_fence;
pub mod layers;
pub mod lenient;
pub mod lifecycle;
pub mod loops;
pub mod miner_read;
pub mod node_reads;
pub mod procnet;
pub mod proxied_routes;
pub mod proxy_tunnel;
pub mod read_routes;
pub mod restore;
pub mod retire;
pub mod secret_env;
pub mod self_update;
pub mod state;
pub mod state_backup;
pub mod status;
pub mod step_up;
pub mod stun_ports;
pub mod tar;
pub mod wallet_seed;

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use cashpilot_config::{
    Env, WorkerSettings,
    secrets::{FileError, Secret, read_key_file},
};
use cashpilot_server_auth::bearer::matches_header_value;
use cashpilot_worker_runtime::{DEFAULT_DOCKER_HOST, DockerClient, DockerEndpoint};
use serde_json::json;
use tokio::net::TcpListener;

pub use state::{HealthTracker, IsolationState, WorkerState, classify_outside_earners};

pub const DEFAULT_WORKER_PORT: u16 = 8081;

/// Keys accepted by the worker HTTP listener (per-worker `.worker_key` and/or shared fleet key).
#[derive(Clone)]
pub struct WorkerAuthConfig {
    pub worker_key: Option<Secret>,
    pub fleet_key: Option<Secret>,
    /// True while the worker has adopted its own key and has not yet confirmed it
    /// with a heartbeat (`app/worker_api.py:_key_pending`). A worker accepts the
    /// shared fleet key for enrollment only.
    pub key_pending: bool,
    pub worker_name: String,
    pub worker_url: String,
}

impl std::fmt::Debug for WorkerAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerAuthConfig")
            .field(
                "worker_key",
                &self.worker_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("fleet_key", &self.fleet_key.as_ref().map(|_| "[REDACTED]"))
            .field("key_pending", &self.key_pending)
            .field("worker_name", &self.worker_name)
            .field(
                "worker_url",
                &if self.worker_url.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerAuthKind {
    OwnKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerAuthError {
    NotConfigured,
    Unauthorized,
}

impl WorkerAuthConfig {
    /// Authenticate an inbound HTTP request. A worker accepts the shared fleet key
    /// for enrollment only.
    pub(crate) fn authenticate(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> Result<WorkerAuthKind, WorkerAuthError> {
        let active = self.worker_key.as_ref().or(self.fleet_key.as_ref());
        if active.is_none() {
            return Err(WorkerAuthError::NotConfigured);
        }
        let mut iter = headers.get_all(header::AUTHORIZATION).iter();
        let Some(first) = iter.next() else {
            return Err(WorkerAuthError::Unauthorized);
        };
        if iter.next().is_some() {
            return Err(WorkerAuthError::Unauthorized);
        }
        if let Some(wk) = self.worker_key.as_ref()
            && matches_header_value(first, wk.expose())
        {
            return Ok(WorkerAuthKind::OwnKey);
        }
        Err(WorkerAuthError::Unauthorized)
    }
}

#[cfg(test)]
mod bearer_matrix_tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn worker_auth_matches_3x_bearer_matrix_350_pairs() {
        let keys = [
            "plain-key",
            "key with space",
            " leading-space",
            "trailing-space ",
            " both-spaces ",
            "caf\u{00e9}-key",
            "two  spaces",
            "UPPER-Case-9",
            "a",
            "k_1.2-3",
        ];
        let mut header_bytes: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"Bearer".to_vec(),
            b"Bearer ".to_vec(),
            b"Bearer   ".to_vec(),
            b"Basic plain-key".to_vec(),
            b"Token plain-key".to_vec(),
            b"Bearer wrong".to_vec(),
        ];
        for k in &keys {
            let kb: Vec<u8> = k.chars().map(|c| c as u8).collect();
            for prefix in [
                b"Bearer ".as_slice(),
                b"bearer ",
                b"BEARER ",
                b"Bearer  ",
                b"  Bearer ",
                b"\tBearer ",
                b"\xa0Bearer ",
                b"\x85Bearer ",
            ] {
                let mut v = prefix.to_vec();
                v.extend_from_slice(&kb);
                header_bytes.push(v);
            }
            let mut trailing_nbsp = b"Bearer ".to_vec();
            trailing_nbsp.extend_from_slice(&kb);
            trailing_nbsp.push(0xa0);
            header_bytes.push(trailing_nbsp);
        }
        // Fixed accepted header indices per key, computed from 3.x `app/bearer.py:matches`
        // over the 97 valid HeaderValue entries generated below (10 x 97 = 970 pairs).
        const ACCEPTED_BY_KEY: [&[usize]; 10] = [
            &[7, 8, 9, 10, 11, 12, 13, 14, 15],
            &[16, 17, 18, 19, 20, 21, 22, 23, 24],
            &[25, 26, 27, 29, 30, 31, 32],
            &[34, 35, 36, 38, 39, 40, 41],
            &[43, 44, 45, 47, 48, 49, 50],
            &[52, 53, 54, 55, 56, 57, 58, 59, 60],
            &[61, 62, 63, 64, 65, 66, 67, 68, 69],
            &[70, 71, 72, 73, 74, 75, 76, 77, 78],
            &[79, 80, 81, 82, 83, 84, 85, 86, 87],
            &[88, 89, 90, 91, 92, 93, 94, 95, 96],
        ];
        let valid_headers: Vec<(Vec<u8>, HeaderValue)> = header_bytes
            .into_iter()
            .filter_map(|raw| HeaderValue::from_bytes(&raw).ok().map(|hv| (raw, hv)))
            .collect();
        assert_eq!(valid_headers.len(), 97);

        let mut pairs = 0usize;
        for (ki, key) in keys.iter().enumerate() {
            let auth = WorkerAuthConfig {
                worker_key: Some(Secret::new((*key).to_owned())),
                fleet_key: None,
                key_pending: false,
                worker_name: String::new(),
                worker_url: String::new(),
            };
            for (hi, (raw, hv)) in valid_headers.iter().enumerate() {
                let mut map = HeaderMap::new();
                map.insert(header::AUTHORIZATION, hv.clone());
                let expected = ACCEPTED_BY_KEY[ki].contains(&hi);
                let actual = auth.authenticate(&map).is_ok();
                assert_eq!(
                    actual, expected,
                    "mismatch for key={key:?} header_idx={hi} header={raw:?} (expected={expected}, actual={actual})"
                );
                pairs += 1;
            }
        }
        assert!(pairs >= 350, "expected at least 350 pairs, checked {pairs}");
    }
}

fn is_public_worker_route(method: &Method, path: &str) -> bool {
    if *method == Method::GET && path == "/api/health" {
        return true;
    }
    matches!(*method, Method::GET | Method::HEAD)
        && matches!(
            path,
            "/docs" | "/docs/oauth2-redirect" | "/openapi.json" | "/redoc"
        )
}

fn is_docs_path(path: &str) -> bool {
    matches!(
        path,
        "/docs" | "/docs/oauth2-redirect" | "/openapi.json" | "/redoc"
    )
}

/// Build the real authenticated 8081 worker router with an explicit [`WorkerState`],
/// mounting all 45 Python 3.x worker routes against the live `DockerClient`.
pub fn build_worker_router_with_state(state: Arc<WorkerState>) -> Router {
    let auth_state = state.clone();
    Router::new()
        .merge(health::routes())
        .merge(docs::routes())
        .merge(read_routes::routes())
        .merge(container_routes::routes())
        .merge(proxied_routes::routes())
        .merge(isolation_routes::routes())
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))) })
        .with_state(state.clone())
        // Before the key check, which covers every route above it.
        .merge(desktops::routes(state))
        .layer(middleware::from_fn_with_state(
            auth_state,
            authenticate_worker,
        ))
        .layer(middleware::from_fn(apply_request_locale))
}

async fn apply_request_locale(request: Request, next: Next) -> Response {
    let locale = i18n::resolve_from_headers(request.headers());
    i18n::with_locale(locale, next.run(request)).await
}

/// Build the real authenticated 8081 worker router with the default Docker endpoint.
pub fn build_worker_router(config: WorkerAuthConfig) -> Router {
    build_worker_router_with_state(Arc::new(WorkerState::with_default_docker(config)))
}

async fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail": "Method Not Allowed"})),
    )
        .into_response()
}

async fn authenticate_worker(
    State(state): State<Arc<WorkerState>>,
    mut request: Request,
    next: Next,
) -> Response {
    // Strip any pre-injected extensions so no caller can forge authorization.
    request
        .extensions_mut()
        .remove::<cashpilot_worker_api::Authorized>();
    request
        .extensions_mut()
        .remove::<cashpilot_worker_api::Fixture>();

    let path = request.uri().path();
    // Axum automatically dispatches HEAD to GET; FastAPI only enables HEAD on generated docs routes.
    if request.method() == Method::HEAD && !is_docs_path(path) {
        return method_not_allowed().await;
    }

    let public = is_public_worker_route(request.method(), path);
    if !public {
        match state.authenticate_headers(request.headers()) {
            Ok(_kind) => {
                request
                    .extensions_mut()
                    .insert(cashpilot_worker_api::Authorized);
            }
            Err(WorkerAuthError::NotConfigured) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"detail": "Fleet key not configured"})),
                )
                    .into_response();
            }
            Err(WorkerAuthError::Unauthorized) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
                    Json(json!({"detail": "Invalid API key"})),
                )
                    .into_response();
            }
        }
    }

    next.run(request).await
}

/// Read `<data_dir>/.worker_key` the way 3.x did (`app/worker_api.py:216-222`): only a
/// regular file is read, so a FIFO or a folder there means "not enrolled yet" instead of a
/// read that blocks startup. A missing file is the normal pre-enrolment state. Any other read
/// failure is reported and the worker runs as not enrolled, as 3.x logged
/// "Could not read per-worker key" and returned `None`. The shared reader also caps the size.
pub(crate) fn load_worker_key(data_dir: &Path) -> Option<Secret> {
    match read_key_file(&data_dir.join(".worker_key")) {
        Ok(text) => {
            let text = text.trim();
            (!text.is_empty()).then(|| Secret::new(text))
        }
        Err(FileError::NotRegular | FileError::Io(std::io::ErrorKind::NotFound)) => None,
        Err(error) => {
            eprintln!("Could not read per-worker key: {error}");
            None
        }
    }
}

/// An explicit `<NAME>_FILE`, read as startup validation reads it
/// (`cashpilot_config::secrets::Reader::direct`): unset is `Ok(None)`, and an
/// unreadable or empty file is an error, never "unset". Treating it as unset would
/// let the listener pick a different key than the one validation accepted.
fn explicit_file(env: &Env, name: &str) -> Result<Option<String>, String> {
    let Some(path) = env.raw(name).map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    match read_key_file(Path::new(path)) {
        Ok(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
        Ok(_) => Err(format!("{name}: the file holds no value")),
        Err(error) => Err(format!("{name}: the file cannot be read ({error})")),
    }
}

/// `CASHPILOT_API_KEY_FILE`, else `CASHPILOT_API_KEY`: the shared key this worker was given
/// directly. `None` means that only `<fleet_dir>/.fleet_key` can supply one.
fn explicit_fleet_key(env: &Env) -> Result<Option<String>, String> {
    Ok(explicit_file(env, "CASHPILOT_API_KEY_FILE")?.or_else(|| {
        env.raw("CASHPILOT_API_KEY")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }))
}

/// Read the shared key the server keeps in `<fleet_dir>/.fleet_key`. An empty file is one the
/// server has created and not filled yet, so it is `Ok(None)`, like a missing file.
pub(crate) fn read_shared_key(path: &Path) -> Result<Option<Secret>, FileError> {
    match read_key_file(path) {
        Ok(text) => {
            let text = text.trim();
            Ok((!text.is_empty()).then(|| Secret::new(text)))
        }
        Err(FileError::Io(std::io::ErrorKind::NotFound)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Resolve worker credentials from `<data_dir>/.worker_key` and `CASHPILOT_API_KEY` / `<fleet_dir>/.fleet_key`.
///
/// Honours `CASHPILOT_ENROLL_TOKEN` matching `app/worker_api.py:107-111`: when an enrollment
/// token is set and no `CASHPILOT_API_KEY` / `CASHPILOT_API_KEY_FILE` env key is provided,
/// never fall back to `<fleet_dir>/.fleet_key`. A key loaded from disk is never pending
/// (`app/worker_api.py:290`).
///
/// An explicit `CASHPILOT_API_KEY_FILE` or `CASHPILOT_ENROLL_TOKEN_FILE` that cannot be read
/// fails closed with an error. Startup validation refused the same file
/// (`cashpilot_config::check::worker`), so the listener never falls back to another key when
/// the file goes away between validation and bind.
pub fn resolve_worker_auth(
    env: &Env,
    settings: &WorkerSettings,
    data_dir: &Path,
    fleet_dir: &Path,
) -> Result<WorkerAuthConfig, String> {
    let worker_key = load_worker_key(data_dir);
    let has_enroll_token = explicit_file(env, "CASHPILOT_ENROLL_TOKEN_FILE")?.is_some()
        || env
            .raw("CASHPILOT_ENROLL_TOKEN")
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
    let env_fleet_key = explicit_fleet_key(env)?.map(Secret::new);
    let fleet_key = if has_enroll_token && env_fleet_key.is_none() {
        None
    } else {
        env_fleet_key.or_else(|| {
            read_shared_key(&fleet_dir.join(".fleet_key"))
                .ok()
                .flatten()
        })
    };
    Ok(WorkerAuthConfig {
        worker_key,
        fleet_key,
        key_pending: false,
        worker_name: settings.name.clone(),
        worker_url: settings.worker_url.clone().unwrap_or_default(),
    })
}

pub fn default_bind_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

/// The worker HTTP listener with its socket bound and its credentials resolved, not yet
/// serving. Binding first lets the caller announce readiness only once the port is really
/// open, and refuse to start listening when shutdown was already requested.
pub struct BoundWorker {
    tcp: TcpListener,
    router: Router,
    state: Arc<WorkerState>,
}

/// Seconds between two looks at Docker while serving (`lan_fence.GUARD_SECONDS`, the cadence of
/// 3.x's wait-for-Docker and guard loops).
pub const DOCKER_OBSERVE_INTERVAL: std::time::Duration = loops::GUARD_INTERVAL;

impl BoundWorker {
    /// The state the routes serve, shared with the background loops.
    pub fn state(&self) -> Arc<WorkerState> {
        self.state.clone()
    }

    /// Serve until `shutdown` resolves, then drain the open connections and stop all background
    /// loops cleanly.
    pub async fn serve<S>(self, shutdown: S) -> Result<(), String>
    where
        S: std::future::Future<Output = ()> + Send + 'static,
    {
        let state = self.state.clone();
        // Do not claim Docker is reachable until the background observer completes the first ping.
        {
            let mut tracker = state.health.lock().unwrap_or_else(|e| e.into_inner());
            tracker.docker_ping_failed = true;
            tracker
                .docker_unreachable_since
                .get_or_insert_with(std::time::Instant::now);
        }
        let loop_handles = loops::spawn_background_loops(
            state.clone(),
            loops::LoopConfig {
                heartbeat_interval: heartbeat::HEARTBEAT_INTERVAL,
                guard_interval: DOCKER_OBSERVE_INTERVAL,
                fence_interval: loops::FENCE_RECHECK_INTERVAL,
                initial_docker_available: false,
            },
        );
        let result = heartbeat::link::serve(self.tcp, self.router, state.clone(), shutdown).await;
        state.request_shutdown();
        loop_handles
            .shutdown(std::time::Duration::from_secs(5))
            .await;
        result
    }
}

/// Resolve the worker credentials, wire the live Docker client and settings into [`WorkerState`],
/// and bind the 8081 socket.
pub async fn bind(
    env: &Env,
    settings: WorkerSettings,
    bind_ip: IpAddr,
    port: u16,
) -> Result<BoundWorker, String> {
    let data_dir = settings.common.data_dir.clone();
    let fleet_dir = settings.common.fleet_dir.clone();
    let auth_cfg = resolve_worker_auth(env, &settings, &data_dir, &fleet_dir)?;
    let enroll_token = explicit_file(env, "CASHPILOT_ENROLL_TOKEN_FILE")?
        .or_else(|| {
            env.raw("CASHPILOT_ENROLL_TOKEN")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .map(Secret::new);
    // Only a worker without a key of its own choice may take the stored shared key, now or later.
    let shared_key_file = (enroll_token.is_none() && explicit_fleet_key(env)?.is_none())
        .then(|| fleet_dir.join(".fleet_key"));
    let docker_host = env
        .raw("DOCKER_HOST")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_DOCKER_HOST);
    let docker = DockerClient::from_host(docker_host).unwrap_or_else(|_| {
        DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port: 2375,
        })
    });
    let http_client = heartbeat::build_http_client()?;
    let has_worker_key = auth_cfg.worker_key.is_some();
    let worker_name = auth_cfg.worker_name.clone();
    let mut state = WorkerState::new(auth_cfg, docker);
    state.http_client = http_client;
    state.enroll_token = enroll_token;
    state.shared_key_file = shared_key_file;
    state.docker_host = docker_host.to_owned();
    state.worker_port = u16::try_from(settings.advertised_port()).unwrap_or(port);
    state.data_dir = data_dir.clone();
    state.helper_image = settings.helper_image(None, false);
    state.container_dns = settings
        .containers
        .dns(Some(state::ISOLATION_NETWORK))
        .map(|servers| servers.map(<[String]>::to_vec))
        .map_err(|_| ());
    let services_dir = env
        .raw("CASHPILOT_SERVICES_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    state.catalog = catalog::load(services_dir.as_deref());
    state.client_id = heartbeat::load_or_create_client_id(
        &data_dir,
        &worker_name,
        has_worker_key,
        Path::new("/.dockerenv").exists(),
    );
    if let Some(ui_url) = env.raw("CASHPILOT_UI_URL").map(str::trim) {
        state.ui_url = ui_url.to_owned();
        if !state.ui_url.is_empty() {
            *state
                .fence
                .fleet_exits
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    heartbeat::link::configure(&mut state, &settings);
    if let Some(exits) = env.raw("CASHPILOT_FENCE_EXITS").map(str::trim) {
        state.fence.fence_exits_env = exits.to_owned();
    }
    if let Some(backend) = env
        .raw("CASHPILOT_FENCE_BACKEND")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.fence.fence_backend = backend.to_ascii_lowercase();
    }
    if let Some(raw) = env.raw("CASHPILOT_EGRESS_DETECT") {
        let lower = raw.trim().to_ascii_lowercase();
        state.egress_detect_off = matches!(lower.as_str(), "0" | "off" | "false" | "no");
    }
    if let Some(raw) = env
        .raw("CASHPILOT_EGRESS_IP")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.egress_ip_override = Some(raw.to_owned());
    }
    if let Some(raw) = env
        .raw("CASHPILOT_EGRESS_IP_URL")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.egress_ip_url = Some(raw.to_owned());
    }
    state.proxied.own_ip_check_interval =
        std::time::Duration::from_secs(settings.own_ip_check_seconds);
    if let Some(raw) = env
        .raw("CASHPILOT_WORKER_NETWORK")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.worker_network_env = Some(raw.to_owned());
    }
    // `orchestrator.upgrade_locked` reads it as it is: set to anything but `managed`, it locks.
    state.upgrade_mode = env.raw("CASHPILOT_UPGRADE_MODE").map(ToOwned::to_owned);
    if let Some(path) = env.raw("CP_PROXY_DIGEST_PATH").filter(|s| !s.is_empty()) {
        state.proxy_digest_path = std::path::PathBuf::from(path);
    }
    if let Some(raw) = env.raw("CASHPILOT_PROXIED_ONLY") {
        let lower = raw.trim().to_ascii_lowercase();
        state.proxied_only = matches!(lower.as_str(), "1" | "true" | "yes" | "on");
    }
    if let Some(raw) = env.raw("CASHPILOT_DRIFT_WARNINGS") {
        let lower = raw.trim().to_ascii_lowercase();
        state.drift_warnings_enabled = !matches!(lower.as_str(), "0" | "off" | "false" | "no");
    }
    if let Some(rt) = env
        .raw("CASHPILOT_CONTAINER_RUNTIME")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.container_runtime = Some(rt.to_owned());
    }
    if let Some(raw) = env
        .raw("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.container_runtime_overrides_raw = raw.to_owned();
        let mut parsed = std::collections::BTreeMap::new();
        let mut bad_entry: Option<String> = None;
        for item in raw.split(',') {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.split_once('=') {
                Some((slug, runtime)) if !slug.trim().is_empty() && !runtime.trim().is_empty() => {
                    parsed.insert(slug.trim().to_owned(), runtime.trim().to_owned());
                }
                _ => {
                    bad_entry = Some(trimmed.to_owned());
                    break;
                }
            }
        }
        if let Some(bad) = bad_entry {
            let quoted = format!("'{}'", bad.replace('\\', "\\\\").replace('\'', "\\'"));
            state.container_runtime_overrides_error = Some(crate::i18n::t(
                "err.orchestrator.cashpilot_container_runtime_overrides_has",
                serde_json::json!({ "entry": quoted }),
            ));
        } else {
            state.container_runtime_overrides = parsed;
        }
    }
    if let Some(net) = env
        .raw("CASHPILOT_CONTAINER_NETWORK")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.container_network = Some(net.to_owned());
    }
    if let Some(iso) = env
        .raw("CASHPILOT_ISOLATION")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.isolation_env = iso.to_owned();
    }
    if let Some(vm) = env
        .raw("CASHPILOT_SECURE_VM_OF")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.secure_vm_of = Some(vm.chars().take(64).collect());
    }
    state.earner_secrets_setting = env
        .raw(secret_env::MODE_ENV)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    state.earner_secrets_mode = String::new();
    // Explicit CASHPILOT_EARNER_SECRETS=env removes any earlier .earner_secrets_file marker.
    let _ = secret_env::decided(&state);
    if let Some(shim) = env
        .raw("CASHPILOT_SHIM_BINARY")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.shim_binary = std::path::PathBuf::from(shim);
    }
    if let Some(raw_pids) = env.raw("CASHPILOT_PIDS_LIMIT").map(str::trim)
        && let Ok(v) = raw_pids.parse::<i64>()
        && v > 0
    {
        state.pids_limit = v;
    }
    if let Some(raw) = env.raw("CASHPILOT_ALLOWED_VOLUME_ROOTS") {
        state.allowed_volume_roots_env = raw.to_owned();
    }
    if let Some(raw) = env.raw("CASHPILOT_PROXY_BIND_MOUNTS") {
        state.proxy_bind_mounts_env = raw.to_owned();
    }
    if let Some(raw) = env.raw("CASHPILOT_COMPOSE_DIR") {
        state.compose_dir_env = raw.to_owned();
    }
    if let Some(raw) = env.raw("CASHPILOT_MINERS") {
        let (targets, errors) = miner_read::parse_targets(raw);
        state.miner_targets = targets;
        state.miner_errors = errors;
    }
    let state = Arc::new(state);
    let router = build_worker_router_with_state(state.clone());
    let addr = SocketAddr::new(bind_ip, port);
    let tcp = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    Ok(BoundWorker { tcp, router, state })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worker whose Docker never answers reports the outage through `/api/health`'s state
    /// even when no request calls Docker, as 3.x's start and loops record it.
    #[tokio::test]
    async fn serving_records_a_docker_outage_without_any_request() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let docker = DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port,
        });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box-1".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        };
        let state = Arc::new(WorkerState::new(auth, docker));
        let bound = BoundWorker {
            tcp: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            router: build_worker_router_with_state(state.clone()),
            state: state.clone(),
        };
        assert!(
            state
                .health
                .lock()
                .unwrap()
                .docker_unreachable_since
                .is_none()
        );
        let serving = tokio::spawn(bound.serve(std::future::pending()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_none()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "no outage recorded while serving"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        serving.abort();
        let _ = serving.await;
        // The serve future is gone: its observer must be too, or it would keep calling Docker.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&state) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the observer outlived the cancelled serve"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn serve_starts_http_before_docker_ping_and_does_not_claim_docker_ok() {
        use axum::{Json, http::StatusCode, routing::get};
        use cashpilot_health::Docker as HealthDocker;
        use serde_json::json;

        let (ping_tx, ping_rx) = tokio::sync::watch::channel(false);
        let fake_app = Router::new()
            .route(
                "/_ping",
                get(move || {
                    let mut rx = ping_rx.clone();
                    async move {
                        let _ = rx.wait_for(|open| *open).await;
                        (StatusCode::OK, "OK")
                    }
                }),
            )
            .route("/containers/json", get(|| async { Json(json!([])) }));
        let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let docker_addr = docker_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(docker_listener, fake_app).await;
        });

        let docker = DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port: docker_addr.port(),
        });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box-1".to_owned(),
            worker_url: String::new(),
        };
        let mut ws = WorkerState::new(auth, docker);
        ws.isolation_env = "off".to_owned();
        ws.egress_detect_off = true;
        let state = Arc::new(ws);
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let bound = BoundWorker {
            tcp,
            router: build_worker_router_with_state(state.clone()),
            state: state.clone(),
        };
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let serve_task = tokio::spawn(async move {
            let _ = bound
                .serve(async move {
                    let _ = stop_rx.wait_for(|v| *v).await;
                })
                .await;
        });

        let client = heartbeat::build_http_client().unwrap();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client
                .get(format!("http://127.0.0.1:{port}/api/health"))
                .send(),
        )
        .await
        .expect("HTTP server blocked on Docker /_ping before serving /api/health")
        .expect("GET /api/health failed");
        assert_eq!(resp.status(), StatusCode::OK);

        // Another call that works must not stand in for the first ping.
        state.record_listing_result(&Ok::<(), cashpilot_worker_runtime::DockerError>(()));
        assert!(
            matches!(
                state.health_snapshot().docker,
                HealthDocker::Unreachable { .. }
            ),
            "health_snapshot must not claim Docker is Reachable before first ping succeeds: {:?}",
            state.health_snapshot().docker
        );

        let _ = ping_tx.send(true);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while !matches!(state.health_snapshot().docker, HealthDocker::Reachable) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "Docker did not become Reachable after /_ping answered"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let _ = stop_tx.send(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), serve_task).await;
    }

    #[tokio::test]
    async fn bound_worker_serve_marks_shutdown_before_it_returns() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;

        let fake_app = Router::new()
            .route("/_ping", get(|| async { "OK" }))
            .route("/containers/json", get(|| async { Json(json!([])) }));
        let docker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let docker_addr = docker_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(docker_listener, fake_app).await;
        });

        let docker = DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port: docker_addr.port(),
        });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box-shutdown".to_owned(),
            worker_url: String::new(),
        };
        let mut ws = WorkerState::new(auth, docker);
        ws.isolation_env = "off".to_owned();
        ws.egress_detect_off = true;
        let state = Arc::new(ws);
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bound = BoundWorker {
            tcp,
            router: build_worker_router_with_state(state.clone()),
            state: state.clone(),
        };
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let serve_task = tokio::spawn(async move {
            bound
                .serve(async move {
                    let _ = stop_rx.await;
                })
                .await
        });

        assert!(!state.is_shutting_down());
        let _ = stop_tx.send(());
        let res = tokio::time::timeout(std::time::Duration::from_secs(5), serve_task)
            .await
            .expect("BoundWorker::serve did not finish after shutdown signal")
            .unwrap();
        assert!(res.is_ok(), "BoundWorker::serve returned error: {res:?}");
        assert!(
            state.is_shutting_down(),
            "BoundWorker::serve must mark the shutdown before it returns"
        );
    }
}
