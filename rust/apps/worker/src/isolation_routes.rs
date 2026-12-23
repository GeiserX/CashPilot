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
use cashpilot_server_auth::{ct_eq_secret, parse_bearer};
use serde_json::{Value, json};

use crate::{guards::detail, i18n::t, lenient, state::WorkerState};

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route("/api/isolation", post(api_isolation))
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

    if let Some(ref net) = state.container_network
        && !net.is_empty()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": format!(
                    "This worker uses CASHPILOT_CONTAINER_NETWORK={net}, so its firewall rules are yours to manage. Remove that setting to let CashPilotClub fence the earners."
                )
            })),
        )
            .into_response();
    }
    if state.isolation_env.eq_ignore_ascii_case("off") {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "This worker has CASHPILOT_ISOLATION=off. Remove that setting and recreate the worker's container: run docker compose up -d, or apply its template. A restart alone keeps the old value. On a worker-only host, name its compose file: docker compose -f docker-compose.worker.yml up -d. Then turn isolation on again."
            })),
        )
            .into_response();
    }

    // 3.x `lan_fence.enable` then refuses Podman and runs `apply_fence`: it creates the
    // network and writes the nftables table through a privileged helper container, and only
    // a table that reads back complete counts as applied. This worker cannot run that helper
    // yet (rust/PLAN.md, CARRIED `lan_fence`). Answered as 3.x answers a fence it could not
    // apply: `_set_fence("failed")`, then 409 "The LAN fence could not be applied on this
    // host: ...". No network is created and the mode is not switched, so nothing reports
    // the fence as present.
    let reason = "this worker cannot write the fence's firewall table yet";
    let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
    let applied_at = iso.fence.get("applied_at").cloned().unwrap_or(Value::Null);
    iso.fence = json!({
        "state": "failed",
        "backend": null,
        "error": reason,
        "applied_at": applied_at,
    });
    drop(iso);
    (
        StatusCode::CONFLICT,
        Json(json!({
            "detail": format!("The LAN fence could not be applied on this host: {reason}")
        })),
    )
        .into_response()
}

async fn api_isolation_check(State(state): State<Arc<WorkerState>>) -> Response {
    // The two network probes and the firewall observations must all belong to
    // one check. Until they can run together do not emit a synthetic report.
    if !state.try_acquire_isolation_check() {
        return detail(
            StatusCode::CONFLICT,
            json!({
                "error":"isolation_check_busy",
                "message": t("err.isolation_check.isolation_check_already_running_worker", json!({}))
            }),
        );
    }
    state.release_isolation_check();
    detail(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({
            "error":"isolation_check_unavailable",
            "message":t("worker.worker_s_docker_daemon_did",json!({}))
        }),
    )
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
            .and_then(|v| v.to_str().ok())
            .and_then(parse_bearer)
            .is_some_and(|tok| ct_eq_secret(tok, wk.expose()))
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

async fn api_update_self(State(state): State<Arc<WorkerState>>) -> Response {
    // _refuse_if_upgrade_locked precedes even Docker discovery. Without the
    // scoped Compose helper and drift checks we cannot establish an update target.
    let message = if crate::read_routes::upgrade_locked(&state) {
        t(
            "err.orchestrator.upgrade_locked",
            json!({"env":"CASHPILOT_UPGRADE_MODE"}),
        )
    } else {
        t(
            "err.orchestrator.worker_cannot_identify_own_container",
            json!({}),
        )
    };
    detail(
        StatusCode::CONFLICT,
        json!({"error":"self_update_unavailable","message":message}),
    )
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
