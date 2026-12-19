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
    secrets::{Secret, read_key_file},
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

/// Resolve worker credentials from `<data_dir>/.worker_key` and `CASHPILOT_API_KEY` / `<fleet_dir>/.fleet_key`.
///
/// Honours `CASHPILOT_ENROLL_TOKEN` matching `app/worker_api.py:107-111`: when an enrollment
/// token is set and no `CASHPILOT_API_KEY` / `CASHPILOT_API_KEY_FILE` env key is provided,
/// never fall back to `<fleet_dir>/.fleet_key`. A key loaded from disk is never pending
/// (`app/worker_api.py:290`).
pub fn resolve_worker_auth(
    env: &Env,
    settings: &WorkerSettings,
    data_dir: &Path,
    fleet_dir: &Path,
) -> WorkerAuthConfig {
    let worker_key = std::fs::read_to_string(data_dir.join(".worker_key"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(Secret::new);
    let has_enroll_token = env
        .raw("CASHPILOT_ENROLL_TOKEN_FILE")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(|p| read_key_file(Path::new(p)).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .is_some()
        || env
            .raw("CASHPILOT_ENROLL_TOKEN")
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
    let env_fleet_key = env
        .raw("CASHPILOT_API_KEY_FILE")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(|p| read_key_file(Path::new(p)).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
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
    WorkerAuthConfig {
        worker_key,
        fleet_key,
        key_pending: false,
        worker_name: settings.name.clone(),
        worker_url: settings
            .worker_url
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{DEFAULT_WORKER_PORT}")),
    }
}

pub fn default_bind_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Start the real authenticated 8081 worker HTTP listener.
pub async fn serve(
    env: &Env,
    settings: WorkerSettings,
    bind_ip: IpAddr,
    port: u16,
) -> Result<(), String> {
    let data_dir = settings.common.data_dir.clone();
    let fleet_dir = settings.common.fleet_dir.clone();
    let auth_cfg = resolve_worker_auth(env, &settings, &data_dir, &fleet_dir);
    let router = build_worker_router(auth_cfg);
    let addr = SocketAddr::new(bind_ip, port);
    let tcp = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    axum::serve(tcp, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("worker server error: {e}"))
}
