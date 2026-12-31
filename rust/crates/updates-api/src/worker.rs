//! Keep all worker decisions inside the workspace's synthetic Tower service.
use axum::{
    Extension, Json,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{Failure, Intent, Shared, release, workers};

/// Shown when the owner triggers a server-side update against a Desktop worker (§7 #30).
pub const DESKTOP_UPDATE_REFUSAL: &str = "CashPilotClub Desktop is updated from its own installer, not from the dashboard. Pick a Docker worker here.";

pub fn upgrade_mode(config: &Value, client_id: &str) -> &'static str {
    if !client_id.is_empty()
        && config[format!("worker_{client_id}_upgrade_mode")]
            .as_str()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("managed"))
    {
        "managed"
    } else {
        "announce"
    }
}

fn unavailable() -> Failure {
    Failure(
        StatusCode::SERVICE_UNAVAILABLE,
        json!("Worker request failed (HTTP 503); the worker's log has the reason"),
    )
}

async fn simulate(observations: &Value, update: bool) -> Result<Value, Failure> {
    let (method, path) = if update {
        (Method::POST, "/api/update/self")
    } else {
        (Method::GET, "/api/update/info")
    };
    let request = Request::builder()
        .method(method)
        .uri(path)
        .extension(cashpilot_worker_api::Authorized)
        .extension(cashpilot_worker_api::Fixture(
            json!({"updates":observations}),
        ))
        .body(Body::empty())
        .expect("static simulation request");
    let response = cashpilot_worker_api::routes()
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(|_| unavailable())?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if status == StatusCode::CONFLICT && body["detail"]["error"] == "self_update_unavailable" {
        return Err(Failure(
            status,
            json!({"error":"self_update_unavailable",
            "message":body["detail"]["message"].as_str().unwrap_or_default()}),
        ));
    }
    if !status.is_success() || !body.is_object() {
        return Err(unavailable());
    }
    Ok(body)
}

pub(super) async fn handle(
    memory: &Shared,
    f: &Value,
    requested: Option<i64>,
    update: bool,
) -> Result<Response, Failure> {
    let list = workers(f);
    let worker = if let Some(id) = requested {
        list.iter().find(|w| w.id == id)
    } else {
        let mut eligible = list
            .iter()
            .filter(|w| w.online() && w.commands() && !w.desktop());
        let first = eligible.next().ok_or_else(|| {
            Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                json!("No workers online that can receive commands"),
            )
        })?;
        if eligible.next().is_some() {
            return Err(Failure(
                StatusCode::BAD_REQUEST,
                json!("worker_id is required (multiple workers online)"),
            ));
        }
        Some(first)
    };
    if worker.is_some_and(|w| w.desktop()) {
        return Err(Failure(StatusCode::CONFLICT, json!(DESKTOP_UPDATE_REFUSAL)));
    }
    let client_id = worker
        .and_then(|w| w.row["client_id"].as_str())
        .unwrap_or_default();
    let mode = upgrade_mode(&f["config"], client_id);
    // The server checks management even before looking up a command URL.
    if update && mode != "managed" {
        return Err(Failure(
            StatusCode::CONFLICT,
            json!(
                "This server only announces new releases. In Settings, About and updates, set Updates from CashPilot Club to Allowed for it, then try again."
            ),
        ));
    }
    let worker = worker.ok_or_else(|| Failure(StatusCode::NOT_FOUND, json!("Worker not found")))?;
    if !worker.commands() {
        return Err(Failure(
            StatusCode::SERVICE_UNAVAILABLE,
            json!(
                "This device only reports to CashPilot Club, so the server cannot deploy to it or control it. Add services in the CashPilot Club app on that device, or pick a Docker worker."
            ),
        ));
    }
    if !worker.online() {
        return Err(Failure(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Worker is offline"),
        ));
    }
    let mut body = simulate(&worker.row["updates"], update).await?;
    let mut state = memory.lock().unwrap_or_else(|e| e.into_inner());
    if update {
        if !state.updating.insert(worker.id) {
            return Err(Failure(
                StatusCode::CONFLICT,
                json!({"error":"self_update_unavailable","message":"An update is already running."}),
            ));
        }
        let intent = Intent::Update {
            worker_id: worker.id,
            timeout_seconds: 120,
        };
        return Ok((Extension(intent), Json(body)).into_response());
    }
    if state.updating.contains(&worker.id) {
        body["updater_running"] = json!(true);
    }
    body["client_id"] = json!(client_id);
    body["upgrade_mode"] = json!(mode);
    let card = release::worker_card(&worker.info["version"], &f["release"]["latest"]);
    body.as_object_mut()
        .unwrap()
        .extend(card.as_object().unwrap().clone());
    Ok(Json(body).into_response())
}
