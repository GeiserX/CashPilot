//! Real authenticated 8081 HTTP listener for `cashpilot-worker`, mounting all
//! 45 Python 3.x worker routes behind constant-time worker/fleet Bearer auth.
#![forbid(unsafe_code)]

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
use cashpilot_server_auth::{ct_eq_secret, parse_bearer};
use serde_json::json;
use tokio::net::TcpListener;

pub const DEFAULT_WORKER_PORT: u16 = 8081;

/// Keys accepted by the worker HTTP listener (per-worker `.worker_key` and/or shared fleet key).
#[derive(Clone)]
pub struct WorkerAuthConfig {
    pub worker_key: Option<Secret>,
    pub fleet_key: Option<Secret>,
    /// True while the worker has rotated to its own key but the UI has not yet
    /// confirmed it (`app/worker_api.py:_key_pending`). Only in this window (or
    /// before enrollment when `worker_key` is `None`) is `fleet_key` accepted.
    pub key_pending: bool,
    pub worker_name: String,
    pub worker_url: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerAuthKind {
    OwnKey,
    FleetKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerAuthError {
    NotConfigured,
    Unauthorized,
}

impl WorkerAuthConfig {
    fn authenticate(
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
        let Ok(raw) = first.to_str() else {
            return Err(WorkerAuthError::Unauthorized);
        };
        let Some(token) = parse_bearer(raw) else {
            return Err(WorkerAuthError::Unauthorized);
        };
        if let Some(wk) = self.worker_key.as_ref() {
            if ct_eq_secret(token, wk.expose()) {
                return Ok(WorkerAuthKind::OwnKey);
            }
            if self.key_pending
                && self
                    .fleet_key
                    .as_ref()
                    .is_some_and(|fk| ct_eq_secret(token, fk.expose()))
            {
                return Ok(WorkerAuthKind::FleetKey);
            }
            return Err(WorkerAuthError::Unauthorized);
        }
        if self
            .fleet_key
            .as_ref()
            .is_some_and(|fk| ct_eq_secret(token, fk.expose()))
        {
            return Ok(WorkerAuthKind::FleetKey);
        }
        Err(WorkerAuthError::Unauthorized)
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

/// Build the real authenticated 8081 worker router:
/// - `GET /api/health` (public, honest worker health status)
/// - All remaining 44 worker routes behind real worker/fleet Bearer auth, returning
///   explicit `501 {"detail":"not_implemented_in_rust_yet"}` until B17b part3 wires
///   the live Docker/collector/isolation runtime (never fake fixture success).
pub fn build_worker_router(config: WorkerAuthConfig) -> Router {
    let state = Arc::new(config);
    let health_state = state.clone();
    Router::new()
        .route(
            "/api/health",
            axum::routing::get(move || {
                let cfg = health_state.clone();
                async move {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({
                            "status": "degraded",
                            "worker": cfg.worker_name,
                            "problems": ["docker runtime not wired in rust worker yet"]
                        })),
                    )
                }
            }),
        )
        .fallback(|| async {
            (
                StatusCode::NOT_IMPLEMENTED,
                Json(json!({ "detail": "not_implemented_in_rust_yet" })),
            )
        })
        .layer(middleware::from_fn_with_state(state, authenticate_worker))
}

async fn authenticate_worker(
    State(cfg): State<Arc<WorkerAuthConfig>>,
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

    let public = is_public_worker_route(request.method(), request.uri().path());
    if !public {
        match cfg.authenticate(request.headers()) {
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
fn load_worker_key(data_dir: &Path) -> Option<Secret> {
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
    let env_fleet_key = explicit_file(env, "CASHPILOT_API_KEY_FILE")?.or_else(|| {
        env.raw("CASHPILOT_API_KEY")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let fleet_key = if has_enroll_token && env_fleet_key.is_none() {
        None
    } else {
        env_fleet_key
            .or_else(|| {
                read_key_file(&fleet_dir.join(".fleet_key"))
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            })
            .map(Secret::new)
    };
    Ok(WorkerAuthConfig {
        worker_key,
        fleet_key,
        key_pending: false,
        worker_name: settings.name.clone(),
        worker_url: settings
            .worker_url
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{DEFAULT_WORKER_PORT}")),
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
}

impl BoundWorker {
    /// Serve until `shutdown` resolves, then drain the open connections.
    pub async fn serve<S>(self, shutdown: S) -> Result<(), String>
    where
        S: std::future::Future<Output = ()> + Send + 'static,
    {
        axum::serve(self.tcp, self.router)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(|e| format!("worker server error: {e}"))
    }
}

/// Resolve the worker credentials and bind the 8081 socket.
pub async fn bind(
    env: &Env,
    settings: WorkerSettings,
    bind_ip: IpAddr,
    port: u16,
) -> Result<BoundWorker, String> {
    let data_dir = settings.common.data_dir.clone();
    let fleet_dir = settings.common.fleet_dir.clone();
    let auth_cfg = resolve_worker_auth(env, &settings, &data_dir, &fleet_dir)?;
    let router = build_worker_router(auth_cfg);
    let addr = SocketAddr::new(bind_ip, port);
    let tcp = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    Ok(BoundWorker { tcp, router })
}
