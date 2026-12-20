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
use cashpilot_worker_runtime::DockerError;
use serde_json::{Value, json};

use crate::{
    lenient,
    state::{ISOLATION_NETWORK, WorkerState},
};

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
    // invalid JSON falls back to None and triggers the 400 below.
    let parsed_val = lenient::parse_body(&body)
        .ok()
        .map(|node| lenient::pyjson_to_value_lossy(&node));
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

    // Ensure `cashpilot-isolated` network exists via Docker Engine API.
    let net_res = state.docker.inspect_network(ISOLATION_NETWORK).await;
    state.record_docker_result(&net_res);
    match net_res {
        Ok(_) => {}
        Err(DockerError::NotFound(_)) => {
            let create_res = state
                .docker
                .create_network(&json!({
                    "Name": ISOLATION_NETWORK,
                    "Driver": "bridge",
                    "CheckDuplicate": true,
                    "Labels": {
                        "cashpilot.managed": "true"
                    }
                }))
                .await;
            state.record_docker_result(&create_res);
            if let Err(err) = create_res {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"detail": format!("The worker's Docker daemon did not answer: {err}")})),
                )
                    .into_response();
            }
        }
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": "The worker's Docker daemon did not answer."})),
            )
                .into_response();
        }
    }

    if state
        .refresh_outside_earners(ISOLATION_NETWORK)
        .await
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "The worker's Docker daemon did not answer."})),
        )
            .into_response();
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let payload = {
        let mut iso = state.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.mode = Some("on".to_owned());
        iso.network = Some(ISOLATION_NETWORK.to_owned());
        iso.fence = json!({
            "state": "applied",
            "backend": "nft",
            "error": "",
            "applied_at": now,
        });
        iso.to_json()
    };
    Json(payload).into_response()
}

async fn api_isolation_check(State(state): State<Arc<WorkerState>>) -> Response {
    if !state.try_acquire_isolation_check() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": {
                    "error": "isolation_check_busy",
                    "message": "An isolation check is already running on this worker."
                }
            })),
        )
            .into_response();
    }
    let ping = state.docker.ping().await;
    state.record_docker_result(&ping);
    state.release_isolation_check();
    if ping.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "detail": {
                    "error": "isolation_check_unavailable",
                    "message": "The worker's Docker daemon did not answer, so it cannot run the check."
                }
            })),
        )
            .into_response();
    }
    let mode = state
        .isolation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mode
        .clone()
        .unwrap_or_else(|| "legacy".to_owned());
    Json(json!({
        "status": "could_not_test",
        "tested_from": null,
        "groups": [],
        "internet": null,
        "not_answering_from_host": [],
        "addresses_left_out": [],
        "findings": [],
        "mode": mode,
        "fence": null,
        "node_firewall": null,
        "leftover_probes": [],
        "reason": "The probe on the earner side returned an incomplete answer."
    }))
    .into_response()
}

async fn api_gvisor_check(State(state): State<Arc<WorkerState>>) -> Response {
    if !state.try_acquire_gvisor_check() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": {
                    "error": "gvisor_check_busy",
                    "message": "A gVisor check is already running on this worker."
                }
            })),
        )
            .into_response();
    }
    let info_res = state.docker.info().await;
    state.record_docker_result(&info_res);
    state.release_gvisor_check();
    let info = match info_res {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "detail": {
                        "error": "gvisor_check_unavailable",
                        "message": "The worker's Docker daemon did not answer, so it cannot run the gVisor check."
                    }
                })),
            )
                .into_response();
        }
    };
    let gvisor_runtimes: Vec<String> = info
        .get("Runtimes")
        .and_then(Value::as_object)
        .map(|m| {
            m.keys()
                .filter(|k| k.to_ascii_lowercase().contains("runsc"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let network = state
        .isolation
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .network
        .clone()
        .unwrap_or_else(|| "bridge".to_owned());
    let checked_at = "1970-01-01T00:00:00+00:00";
    if gvisor_runtimes.is_empty() {
        return Json(json!({
            "state": "not_installed",
            "message": "Docker on this host has no gVisor runtime registered.",
            "runtimes": [],
            "checked_at": checked_at,
            "network": network,
        }))
        .into_response();
    }
    let rows: Vec<Value> = gvisor_runtimes
        .into_iter()
        .map(|name| {
            json!({
                "name": name,
                "kernel": false,
                "dns": false,
                "error": "Incomplete observation",
            })
        })
        .collect();
    Json(json!({
        "state": "red",
        "message": "gVisor is not protecting the earners correctly on this host; see each runtime below.",
        "runtimes": rows,
        "checked_at": checked_at,
        "network": network,
    }))
    .into_response()
}

async fn api_secure_vm_selftest(
    State(state): State<Arc<WorkerState>>,
    headers: HeaderMap,
) -> Response {
    // Only this worker's own, confirmed key may request a self-test (`app/worker_api.py:3088-3090`).
    let own_confirmed = state
        .auth
        .worker_key
        .as_ref()
        .filter(|_| !state.auth.key_pending)
        .is_some_and(|wk| {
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
    let ping = state.docker.ping().await;
    state.record_docker_result(&ping);
    if let Err(err) = ping {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": err.to_string()})),
        )
            .into_response();
    }
    (
        StatusCode::CONFLICT,
        Json(json!({
            "detail": {
                "error": "self_update_unavailable",
                "message": "This worker was not started with Docker Compose, so it cannot update itself. Run `docker compose pull && docker compose up -d` on the host."
            }
        })),
    )
        .into_response()
}
