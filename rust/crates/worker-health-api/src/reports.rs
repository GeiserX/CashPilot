//! The only downstream service is the sibling in-memory worker replay.
use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{Request, StatusCode},
    routing::post,
};
use cashpilot_worker_api as worker;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{Fixture, Reply, error, layers::decoded, missing_worker, worker_id, workers};

#[derive(Clone, Copy)]
struct Report {
    path: &'static str,
    observation: &'static str,
    seconds: u16,
}

pub(super) fn routes() -> Router {
    let mut router = Router::new();
    for (suffix, path, observation, seconds) in [
        ("isolation-check", "/api/isolation-check", "check", 120),
        (
            "secure-vm/selftest",
            "/api/secure-vm/selftest",
            "selftest",
            15,
        ),
        ("gvisor-check", "/api/layers/gvisor-check", "gvisor", 180),
        ("isolation", "/api/isolation", "enable", 60),
    ] {
        let report = Report {
            path,
            observation,
            seconds,
        };
        router = router.route(
            &format!("/api/workers/{{worker_id}}/{suffix}"),
            post(replay).layer(Extension(report)),
        );
    }
    router.with_state(worker::routes())
}

const REFUSED: &str = "The worker refused the key this server uses for it. Nothing was done there. If it joined in the last minute, try again shortly; otherwise its log says why.";
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

fn unavailable() -> Reply {
    error(UNAVAILABLE, "Worker communication failed")
}

fn readiness(row: &Value, report: Report) -> Result<(), Reply> {
    let desktop = decoded(&row["system_info"])["device_type"] == "desktop";
    if desktop && report.observation == "enable" {
        return Err(error(
            StatusCode::CONFLICT,
            "CashPilot Desktop cannot take this request from the dashboard.",
        ));
    }
    if row["has_url"] != true {
        return Err(error(
            UNAVAILABLE,
            "This device only reports to CashPilot, so the server cannot deploy to it or control it. Add services in the CashPilot app on that device, or pick a Docker worker.",
        ));
    }
    if row["status"] != "online" {
        return Err(error(UNAVAILABLE, "Worker is offline"));
    }
    if row["joining"] == true {
        return Err(error(
            UNAVAILABLE,
            if desktop {
                "This Desktop has not finished joining your fleet, so it has no key of its own yet. Wait for its next heartbeat and try again."
            } else {
                "This server has not finished joining your fleet, so it has no confirmed key yet. Wait for its next heartbeat and try again."
            },
        ));
    }
    match row["transport"].as_str() {
        Some("lost") => Err(error(
            StatusCode::GATEWAY_TIMEOUT,
            "The connection to the worker dropped before it answered. It may still be working on it; check the worker.",
        )),
        Some("timeout") => Err(error(
            StatusCode::GATEWAY_TIMEOUT,
            format!(
                "The worker did not answer within {} s. It may still be working on it; check the worker.",
                report.seconds
            ),
        )),
        Some("unreachable") => Err(unavailable()),
        Some("refused") => Err(error(UNAVAILABLE, REFUSED)),
        _ => Ok(()),
    }
}

fn worker_error(status: StatusCode, detail: &Value) -> Reply {
    if status == StatusCode::UNAUTHORIZED {
        return error(UNAVAILABLE, REFUSED);
    }
    if let Some(
        code @ ("isolation_check_busy"
        | "isolation_check_unavailable"
        | "gvisor_check_busy"
        | "gvisor_check_unavailable"),
    ) = detail["error"].as_str()
    {
        return error(
            status,
            json!({"error":code, "message":detail["message"].as_str().unwrap_or_default()}),
        );
    }
    if matches!(status.as_u16(), 400 | 403 | 404 | 409 | 503)
        && let Some(raw) = detail.as_str().filter(|s| *s != "Not Found")
    {
        let mut text: String = raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        if text.chars().count() > 400 {
            text = format!("{}…", text.chars().take(399).collect::<String>().trim_end());
        }
        if !text.is_empty() {
            return error(status, text);
        }
    }
    if status == StatusCode::NOT_FOUND {
        return error(
            status,
            "The worker does not know this request (HTTP 404); it may be older than the UI, so update it",
        );
    }
    error(
        status,
        format!(
            "Worker request failed (HTTP {}); the worker's log has the reason",
            status.as_u16()
        ),
    )
}

async fn replay(
    State(router): State<Router>,
    Extension(report): Extension<Report>,
    Path(raw): Path<String>,
    fixture: Option<Extension<Fixture>>,
) -> Result<Json<Value>, Reply> {
    let id = worker_id(&raw)?;
    let Fixture(input) = fixture.map(|Extension(f)| f).unwrap_or_default();
    let row = workers(&input)
        .find(|w| w["id"] == id)
        .ok_or_else(missing_worker)?;
    readiness(row, report)?;

    // Never forward the server request, its body, or the worker record.
    let mut observations = json!({"isolation":{}});
    observations["isolation"][report.observation] = row["isolation"][report.observation].clone();
    let body = if report.observation == "enable" {
        Body::from(r#"{"enable":true}"#)
    } else {
        Body::empty()
    };
    let request = Request::post(report.path)
        .extension(worker::Authorized)
        .extension(worker::Fixture(observations))
        .body(body)
        .expect("fixed replay request");
    let response = router
        .oneshot(request)
        .await
        .expect("infallible worker router");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .map_err(|_| unavailable())?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if status.is_success() {
        Ok(Json(value))
    } else {
        Err(worker_error(status, &value["detail"]))
    }
}
