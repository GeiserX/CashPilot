//! Isolation, gVisor check, Secure-VM selftest, and self-update mutating routes
//! backed by `DockerClient`, `lenient_json`, and `earners_outside_restarting` (item 10 / #1414).
//!
//! Matches 3.x `app/worker_api.py`:
//! - `POST /api/isolation` (line 4016)
//! - `POST /api/isolation-check` (line 3964)
//! - `POST /api/layers/gvisor-check` (line 3992)
//! - `POST /api/secure-vm/selftest` (line 3075)
//! - `POST /api/update/self` (line 4132)

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use cashpilot_server_auth::bearer::matches_header_value;
use serde_json::{Value, json};

use crate::{guards::detail, i18n::t, lenient, state::WorkerState};

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route("/api/isolation", post(api_isolation))
        .route("/api/earner-secrets", post(api_earner_secrets))
        .route("/api/isolation-check", post(api_isolation_check))
        .route("/api/layers/gvisor-check", post(api_gvisor_check))
        .route("/api/secure-vm/selftest", post(api_secure_vm_selftest))
        .route("/api/update/self", post(api_update_self))
}

async fn api_isolation(State(state): State<Arc<WorkerState>>, body: Bytes) -> Response {
    // 3.x `app/worker_api.py:4028-4036`: parse body with Python json.loads (lenient_json);
    // invalid JSON falls back to None and triggers the 400 below. A body too deep to parse is
    // 3.x's `RecursionError`, which `except ValueError` does not catch: its 500.
    let parsed_val = match lenient::parse_body_checked(&body) {
        Ok(node) => Some(lenient::pyjson_to_value_lossy(&node)),
        Err(lenient::BodyError::TooDeep) => return crate::guards::internal_server_error(),
        Err(lenient::BodyError::Invalid(_)) => None,
    };
    let enabled = parsed_val
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("enable"))
        == Some(&Value::Bool(true));
    if !enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "Isolation is turned off with CASHPILOT_ISOLATION=off on the worker, not from the dashboard."
            })),
        )
            .into_response();
    }

    // Run in a detached task so a disconnected caller cannot abort fence apply or cleanup.
    let task = spawn_with_request_locale(async move { crate::lan_fence::enable(&state).await });
    match task.await {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(crate::lan_fence::FenceError::Conflict(msg)))
        | Ok(Err(crate::lan_fence::FenceError::Runtime(msg))) => {
            (StatusCode::CONFLICT, Json(json!({ "detail": msg }))).into_response()
        }
        Ok(Err(crate::lan_fence::FenceError::Docker(
            err @ (cashpilot_worker_runtime::DockerError::Api { .. }
            | cashpilot_worker_runtime::DockerError::NotFound(_)),
        ))) => (
            StatusCode::CONFLICT,
            Json(json!({ "detail": err.to_string() })),
        )
            .into_response(),
        Ok(Err(
            crate::lan_fence::FenceError::Docker(_)
            | crate::lan_fence::FenceError::StartWaitTimeout,
        ))
        | Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "detail": t("worker.worker_s_docker_daemon_did_2", json!({})) })),
        )
            .into_response(),
    }
}

async fn api_isolation_check(State(state): State<Arc<WorkerState>>) -> Response {
    if !state.try_acquire_isolation_check() {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error":"isolation_check_busy",
                "message": t("err.isolation_check.isolation_check_already_running_worker", json!({}))
            }),
        );
    }
    // A disconnected caller must not cancel probe cleanup or leak the busy flag.
    let task = spawn_with_request_locale(async move {
        struct Check(Arc<WorkerState>);
        impl Drop for Check {
            fn drop(&mut self) {
                self.0.release_isolation_check();
            }
        }
        let guard = Check(state);
        crate::isolation_check::run(&guard.0).await
    });
    match task.await {
        Ok(Ok(report)) => Json(report).into_response(),
        _ => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error":"isolation_check_unavailable",
                "message":t("worker.worker_s_docker_daemon_did",json!({}))
            }),
        ),
    }
}

fn spawn_with_request_locale<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let locale = crate::i18n::current_locale();
    tokio::spawn(crate::i18n::with_locale(locale, fut))
}

async fn api_gvisor_check(State(state): State<Arc<WorkerState>>) -> Response {
    if !state.try_acquire_gvisor_check() {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error":"gvisor_check_busy",
                "message":"A gVisor check is already running on this worker."
            }),
        );
    }
    // A disconnected caller must not cancel cleanup or admit a second probe.
    let task = spawn_with_request_locale(async move {
        struct Check(Arc<WorkerState>);
        impl Drop for Check {
            fn drop(&mut self) {
                self.0.release_gvisor_check();
            }
        }
        let guard = Check(state);
        let res = crate::gvisor::run(&guard.0).await;
        if let Ok(ref result) = res {
            guard.0.layers.set_last_check(result.clone());
        }
        res
    });
    match task.await {
        Ok(Ok(result)) => Json(result).into_response(),
        _ => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error":"gvisor_check_unavailable",
                "message":"The worker's Docker daemon did not answer, so it cannot run the gVisor check."
            }),
        ),
    }
}

async fn api_secure_vm_selftest(
    State(state): State<Arc<WorkerState>>,
    headers: HeaderMap,
) -> Response {
    // Only this worker's own, confirmed key may request a self-test (`app/worker_api.py:3088-3090`).
    let own_confirmed = state.own_confirmed_worker_key().is_some_and(|wk| {
        headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| matches_header_value(v, wk.expose()))
    });
    if !own_confirmed {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            Json(json!({"detail": "Only this worker's own key can ask for a self-test"})),
        )
            .into_response();
    }
    if state
        .secure_vm_of
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "This worker is not a Secure VM"})),
        )
            .into_response();
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string();
    let ask_file = state.secure_vm_ask_dir.join("selftest");
    if let Err(err) = std::fs::write(&ask_file, stamp) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": format!("Could not ask the host: {err}")})),
        )
            .into_response();
    }
    Json(json!({"status": "asked"})).into_response()
}

async fn api_earner_secrets(State(state): State<Arc<WorkerState>>, body: Bytes) -> Response {
    let parsed_val = match lenient::parse_body_checked(&body) {
        Ok(node) => Some(lenient::pyjson_to_value_lossy(&node)),
        Err(lenient::BodyError::TooDeep) => return crate::guards::internal_server_error(),
        Err(lenient::BodyError::Invalid(_)) => None,
    };
    let enabled = parsed_val
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("enable"))
        == Some(&Value::Bool(true));
    if !enabled {
        return detail(
            StatusCode::BAD_REQUEST,
            "Send {\"enable\": true}. CASHPILOT_EARNER_SECRETS=env turns it off.",
        );
    }

    let marker = crate::secret_env::marker_path(&state.data_dir);
    let task = spawn_with_request_locale(async move {
        if let Err(err) = crate::secret_env::switch_to_file(&state) {
            return Err(err);
        }
        crate::secret_env::report(&state)
            .await
            .map_err(crate::secret_env::SwitchError::Docker)
    });
    match task.await {
        Ok(Ok(report)) => Json(report).into_response(),
        Ok(Err(crate::secret_env::SwitchError::Refused(msg))) => detail(StatusCode::CONFLICT, msg),
        Ok(Err(crate::secret_env::SwitchError::Io(err))) => detail(
            StatusCode::CONFLICT,
            format!(
                "Could not record the choice in {} ({err}). Make /data writable.",
                marker.display()
            ),
        ),
        Ok(Err(crate::secret_env::SwitchError::Docker(_))) | Err(_) => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            t("worker.worker_s_docker_daemon_did_2", json!({})),
        ),
    }
}

async fn api_update_self(State(state): State<Arc<WorkerState>>) -> Response {
    crate::self_update::api_update_self(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gvisor_check_spawn_preserves_request_locale() {
        let seen = crate::i18n::with_locale("es", async {
            spawn_with_request_locale(async { crate::i18n::current_locale() })
                .await
                .unwrap()
        })
        .await;
        assert_eq!(seen, "es");
    }
}
