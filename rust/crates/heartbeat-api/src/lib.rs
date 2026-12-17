//! In-process synthetic heartbeat fixture. Never mount this on a server.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::{FromRequest, Request, State},
    http::{StatusCode, header},
    routing::post,
};
use cashpilot_fleet::{
    Rejection,
    desktop::FleetEarnings,
    worker::{Account, ActivitySetting, Heartbeat, Registry, Reply as FleetReply},
};
use cashpilot_heartbeat::{Attempt, DeliveryFailed, Reply};
use serde::Deserialize;
use serde_json::Value;
use tower::ServiceExt;

const PATH: &str = "/api/workers/heartbeat";

/// Which kind of credential authenticated the worker heartbeat.
/// `new_client_id` merges are allowed ONLY with `OwnKey`, never `SharedFleetKey`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthKeyKind {
    #[default]
    OwnKey,
    SharedFleetKey,
}

/// Injected independently of the report by the in-process harness.
#[derive(Clone)]
pub struct Caller {
    pub client_id: String,
    pub activity: ActivityMode,
    pub key_kind: AuthKeyKind,
}

/// Simulated outcome for a submitted activity window. No window is persisted.
#[derive(Clone, Copy)]
pub enum ActivityMode {
    Disabled,
    Accept,
    Retry,
}

/// Registry observations for Tower callers only. These stay out of the JSON reply.
#[derive(Clone, Debug)]
pub struct Receipt {
    pub client_id: String,
    pub complete: bool,
    pub reference_version: Option<String>,
    pub version_skew: bool,
}

struct Fixture {
    registry: Mutex<Registry>,
    ui_version: String,
    account: Account,
}

/// Router clones share IDs for the lifetime of this disposable scenario.
pub fn routes(registry: Registry, ui_version: String, account: Account) -> Router {
    Router::new()
        .route(PATH, post(receive))
        .with_state(Arc::new(Fixture {
            registry: Mutex::new(registry),
            ui_version,
            account,
        }))
}

/// 4.0 heartbeat router supporting top-level `protocol` and `new_client_id` merges
/// (Android phones and Desktop 3.0, including idempotent lost-reply retries).
///
/// Not for a live listener yet: nothing mounts this router, and nothing may until the durable
/// SQLite worker move, the worker-bound move acknowledgment and the store-backed token
/// lifecycle land. Until then it serves tests and the staged rollout only.
pub fn routes_v4(registry: Registry, account: Account) -> Router {
    Router::new()
        .route(PATH, post(receive_v4))
        .with_state(Arc::new(Fixture {
            registry: Mutex::new(registry),
            ui_version: String::new(),
            account,
        }))
}

async fn receive_v4(
    State(fixture): State<Arc<Fixture>>,
    request: Request,
) -> Result<(Extension<Receipt>, Json<FleetReply>), StatusCode> {
    let caller = request
        .extensions()
        .get::<Caller>()
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if caller.client_id.trim().is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }

    let Json(value) =
        Json::<Value>::from_request(request, &())
            .await
            .map_err(|error| match error.status() {
                StatusCode::BAD_REQUEST => StatusCode::UNPROCESSABLE_ENTITY,
                status => status,
            })?;
    if !value.is_object() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let report: Heartbeat =
        serde_json::from_value(value).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let identity = report.identity().map_err(rejected)?;
    let mut registry = fixture
        .registry
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // Match 3.x _authenticate_worker_heartbeat / _phone_move_start / _move_phone:
    // - Without new_client_id: caller must match identity.
    // - With new_client_id:
    //   1. Must be authenticated with that row's OwnKey, never SharedFleetKey.
    //   2. While old row exists: caller MUST be signed in as the old id (never new_client_id).
    //   3. Lost-reply branch (old missing, new exists): caller MUST be signed in as new_client_id.
    //   4. Fresh row (neither exists): caller must match identity or new_client_id.
    let caller_matches = if report.new_client_id.is_empty() {
        identity == caller.client_id
    } else {
        if caller.key_kind != AuthKeyKind::OwnKey {
            return Err(StatusCode::FORBIDDEN);
        }
        let old_exists = registry.has_worker(identity);
        let new_exists = registry.has_worker(&report.new_client_id);
        match (old_exists, new_exists) {
            (true, _) => caller.client_id == identity,
            (false, true) => caller.client_id == report.new_client_id,
            (false, false) => {
                caller.client_id == identity || caller.client_id == report.new_client_id
            }
        }
    };
    if !caller_matches {
        return Err(StatusCode::FORBIDDEN);
    }

    let registration = registry
        .receive_v4(&report, &fixture.account)
        .map_err(rejected)?;
    drop(registry);
    let mut body = registration.body;
    if !matches!(caller.activity, ActivityMode::Disabled) {
        body.activity = ActivitySetting {
            enabled: true,
            stored: report
                .activity
                .as_ref()
                .map(|_| matches!(caller.activity, ActivityMode::Accept)),
        };
    }
    let receipt = Receipt {
        client_id: registration.client_id,
        complete: registration.complete,
        reference_version: registration.reference_version,
        version_skew: registration.version_skew,
    };
    Ok((Extension(receipt), Json(body)))
}

fn rejected(reason: Rejection) -> StatusCode {
    StatusCode::from_u16(reason.http()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

async fn receive(
    State(fixture): State<Arc<Fixture>>,
    request: Request,
) -> Result<(Extension<Receipt>, Json<FleetReply>), StatusCode> {
    let caller = request
        .extensions()
        .get::<Caller>()
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if caller.client_id.trim().is_empty() {
        return Err(StatusCode::FORBIDDEN);
    }

    let Json(value) =
        Json::<Value>::from_request(request, &())
            .await
            .map_err(|error| match error.status() {
                StatusCode::BAD_REQUEST => StatusCode::UNPROCESSABLE_ENTITY,
                status => status,
            })?;
    // Struct deserialization also accepts positional arrays. The endpoint requires an object.
    if !value.is_object() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let report: Heartbeat =
        serde_json::from_value(value).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if report.identity().map_err(rejected)? != caller.client_id || !report.new_client_id.is_empty()
    {
        return Err(StatusCode::FORBIDDEN);
    }

    let registration = fixture
        .registry
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .receive(&report, &fixture.ui_version, &fixture.account)
        .map_err(rejected)?;
    let mut body = registration.body;
    if !matches!(caller.activity, ActivityMode::Disabled) {
        body.activity = ActivitySetting {
            enabled: true,
            stored: report
                .activity
                .as_ref()
                .map(|_| matches!(caller.activity, ActivityMode::Accept)),
        };
    }
    let receipt = Receipt {
        client_id: registration.client_id,
        complete: registration.complete,
        reference_version: registration.reference_version,
        version_skew: registration.version_skew,
    };
    Ok((Extension(receipt), Json(body)))
}

/// Drive one queued attempt through Tower. The caller is fixed by the harness,
/// never inferred from the sender's report. Skip attempts already cancelled.
pub async fn deliver(router: &Router, caller: Option<Caller>, attempt: Attempt) {
    if attempt.respond.is_closed() {
        return;
    }
    let result = exchange(router, caller, attempt.report).await;
    let _ = attempt.respond.send(result);
}

#[derive(Deserialize)]
struct ResponseBody {
    status: String,
    activity: Option<ActivitySetting>,
    earnings: Option<FleetEarnings>,
}

async fn exchange(
    router: &Router,
    caller: Option<Caller>,
    report: Heartbeat,
) -> Result<Reply, DeliveryFailed> {
    use DeliveryFailed::{Connection, Forbidden, Unauthorized};

    let payload = serde_json::to_vec(&report).map_err(|_| Connection)?;
    let mut request = Request::post(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .map_err(|_| Connection)?;
    if let Some(caller) = caller {
        request.extensions_mut().insert(caller);
    }
    let response = router.clone().oneshot(request).await.unwrap();
    match response.status() {
        StatusCode::OK => (),
        StatusCode::UNAUTHORIZED => return Err(Unauthorized),
        StatusCode::FORBIDDEN => return Err(Forbidden),
        _ => return Err(Connection),
    }
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| Connection)?;
    let body: ResponseBody = serde_json::from_slice(&bytes).map_err(|_| Connection)?;
    if body.status != "ok" {
        return Err(Connection);
    }
    Ok(Reply {
        activity: body.activity,
        earnings: body.earnings,
    })
}
