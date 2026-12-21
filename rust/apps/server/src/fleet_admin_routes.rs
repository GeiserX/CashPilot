//! Live `ServerStore`-backed fleet administration, enrollment tokens, audit log,
//! and deployment-forget routes.
//!
//! - `GET /api/fleet/api-key` (`app/main.py:17593`)
//! - `POST /api/fleet/api-key/reveal` (`app/main.py:17604`)
//! - `POST /api/fleet/enrollment-tokens` (`app/main.py:17647`)
//! - `GET /api/fleet/enrollment-tokens` (`app/main.py:17703`)
//! - `GET /api/fleet/enrollment-tokens/{token_id}` (`app/main.py:17710`)
//! - `DELETE /api/fleet/enrollment-tokens/{token_id}` (`app/main.py:17755`)
//! - `GET /api/audit` (`app/main.py:17769`)
//! - `DELETE /api/deployments/{slug}` (`app/main.py:8425`)
use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_collectors_live::HttpClient;
use cashpilot_enrollment_api::{
    command::{
        CommandSpec, build_command, check_bind_ip, check_name, check_ui_url, check_worker_host,
        compose_ref, new_token, token_hash,
    },
    model::MAX_LIVE,
};
use cashpilot_server_auth::{AuthState, Principal, parse_utc_timestamp};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use crate::{
    deployment_forget::{self, Refusal, WorkerArg},
    fleet_bridge::enrollment_state,
    metadata_routes::{t_detail, tr},
    net_earnings_routes::add_audit_event,
    pycompat::{
        Body, Errors, Model, PyInt, internal_server_error, json_body, path_int, query_bool,
        query_int,
    },
};
use cashpilot_server_auth::GuardDeferred;

#[derive(Clone)]
struct FleetAdminState {
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
    worker_client: HttpClient,
}

fn error_json(status: StatusCode, detail: Value) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn worker_failure_text(status: u16) -> String {
    if status == 404 {
        "The worker does not know this request (HTTP 404); it may be older than the UI, so update it".to_owned()
    } else {
        format!("Worker request failed (HTTP {status}); the worker's log has the reason")
    }
}

/// Port of `app/main.py:api_fleet_api_key` (`GET /api/fleet/api-key`).
async fn get_fleet_api_key(State(state): State<FleetAdminState>) -> Response {
    let is_set = state.auth.bearer.fleet.is_some();
    // 3.x `fleet_key.env_key()`: CASHPILOT_API_KEY unless unset or only blank.
    let env_set = std::env::var("CASHPILOT_API_KEY")
        .is_ok_and(|v| !v.trim_matches(crate::pycompat::py_space).is_empty());
    let source = if env_set {
        "env"
    } else if is_set {
        "file"
    } else {
        "none"
    };
    (
        StatusCode::OK,
        Json(json!({ "is_set": is_set, "source": source })),
    )
        .into_response()
}

/// Port of `app/main.py:api_fleet_api_key_reveal` (`POST /api/fleet/api-key/reveal`).
async fn post_fleet_api_key_reveal(
    State(state): State<FleetAdminState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let actor = principal.as_ref().map(|Extension(p)| p);
    // Fail closed: no audit row means no key revealed.
    if let Err(e) = add_audit_event(
        &state.store,
        "fleet_key_reveal",
        "",
        "revealed",
        actor,
        None,
        "",
    ) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, json!(e));
    }
    let key = state
        .auth
        .bearer
        .fleet
        .as_ref()
        .map(|s| s.expose().to_owned())
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "api_key": key }))).into_response()
}

struct TokenRow {
    id: i64,
    name: String,
    upgrade_mode: String,
    created_at: String,
    expires_at: String,
    used_at: Option<String>,
    client_id: Option<String>,
    revoked_at: Option<String>,
}

fn token_view(row: &TokenRow, now: DateTime<Utc>) -> Value {
    let state = if row.revoked_at.is_some() {
        "revoked"
    } else if row.used_at.is_some() {
        "used"
    } else if parse_utc_timestamp(&row.expires_at).is_some_and(|exp| exp > now) {
        "live"
    } else {
        "expired"
    };
    json!({
        "id": row.id,
        "name": row.name,
        "upgrade_mode": row.upgrade_mode,
        "created_at": row.created_at,
        "expires_at": row.expires_at,
        "used_at": row.used_at,
        "client_id": row.client_id,
        "state": state,
    })
}

/// 3.x `UPGRADE_MODES` (app/main.py:15231).
const UPGRADE_MODES: [&str; 2] = ["announce", "managed"];

/// Port of `app/main.py:api_create_enrollment_token` (`POST /api/fleet/enrollment-tokens`).
async fn create_enrollment_token(
    State(state): State<FleetAdminState>,
    deferred: Option<Extension<GuardDeferred>>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let mut errs = Errors::new();
    let body = match json_body(&headers, &bytes, &mut errs) {
        Body::Object(d) => Some(d),
        Body::Invalid => None,
        Body::Reject(resp) => return resp,
    };
    let fields = body.as_ref().map(|d| {
        let m = Model::new(d);
        (
            m.str("name", &mut errs),
            m.str("ui_url", &mut errs),
            m.str("address", &mut errs),
            m.str_or("hostname", "", &mut errs),
            m.str_or("upgrade_mode", "announce", &mut errs),
        )
    });
    let (Some((Some(name), Some(ui_url), Some(address), Some(hostname), Some(upgrade_mode))), true) =
        (fields, errs.is_empty())
    else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if state.auth.bearer.fleet.is_none() {
        return t_detail(
            &headers,
            StatusCode::SERVICE_UNAVAILABLE,
            "api.fleet_key_not_configured_set",
            &json!({}),
        );
    }
    if !UPGRADE_MODES.contains(&upgrade_mode.as_str()) {
        return t_detail(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.upgrade_mode_invalid",
            &json!({}),
        );
    }
    let invalid = |field: &str| {
        let key = match field {
            "name" => "api.enroll_invalid_name",
            "ui_url" => "api.enroll_invalid_ui_url",
            "address" => "api.enroll_invalid_address",
            _ => "api.enroll_invalid_hostname",
        };
        error_json(
            StatusCode::BAD_REQUEST,
            json!({ "field": field, "message": tr(&headers, key, &json!({})) }),
        )
    };
    let name = match check_name(&name) {
        Ok(v) => v,
        Err(e) => return invalid(e.field),
    };
    let ui_url = match check_ui_url(&ui_url) {
        Ok(v) => v,
        Err(e) => return invalid(e.field),
    };
    let bind_ip = match check_bind_ip(&address) {
        Ok(v) => v,
        Err(e) => return invalid(e.field),
    };
    let worker_host = match check_worker_host(&hostname, &bind_ip) {
        Ok(v) => v,
        Err(e) => return invalid(e.field),
    };

    let Ok(token) = new_token() else {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to generate enrollment token"),
        );
    };
    let hash = token_hash(&token);
    let actor = principal.as_ref().map(|Extension(p)| p);
    let created_by = actor.map(|p| p.uid);

    // 3.x `database.create_enrollment_token`: the count and the insert share one
    // BEGIN IMMEDIATE write transaction.
    let inserted: Result<Option<TokenRow>, String> = state.store.with_connection_mut(|conn| {
        let conn = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("begin: {e}"))?;
        let live: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM enrollment_tokens \
                 WHERE used_at IS NULL AND revoked_at IS NULL AND expires_at > datetime('now')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| format!("count live tokens: {e}"))?;
        if live as usize >= MAX_LIVE {
            return Ok(None);
        }
        conn.execute(
            "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, created_by, expires_at) \
             VALUES (?1, ?2, ?3, ?4, datetime('now', '+3600 seconds'))",
            rusqlite::params![hash, name, upgrade_mode, created_by],
        )
        .map_err(|e| format!("insert enrollment token: {e}"))?;
        let id = conn.last_insert_rowid();
        let row = conn
            .query_row(
                "SELECT id, name, upgrade_mode, created_at, expires_at, used_at, client_id, revoked_at \
                 FROM enrollment_tokens WHERE id = ?1",
                rusqlite::params![id],
                |r| {
                    Ok(TokenRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        upgrade_mode: r.get(2)?,
                        created_at: r.get(3)?,
                        expires_at: r.get(4)?,
                        used_at: r.get(5)?,
                        client_id: r.get(6)?,
                        revoked_at: r.get(7)?,
                    })
                },
            )
            .map_err(|e| format!("load enrollment token: {e}"))?;
        conn.commit().map_err(|e| format!("commit: {e}"))?;
        Ok(Some(row))
    });

    let row = match inserted {
        Ok(Some(r)) => r,
        Ok(None) => {
            return t_detail(
                &headers,
                StatusCode::CONFLICT,
                "api.enroll_too_many_tokens",
                &json!({ "count": MAX_LIVE }),
            );
        }
        Err(_) => return internal_server_error(),
    };

    if add_audit_event(
        &state.store,
        "enroll_token_create",
        &name,
        "created",
        actor,
        None,
        &format!("token {}", row.id),
    )
    .is_err()
    {
        if !matches!(
            state.store.with_connection(|conn| {
                conn.execute(
                    "UPDATE enrollment_tokens SET revoked_at = datetime('now') WHERE id = ?1",
                    rusqlite::params![row.id],
                )
            }),
            Ok(1)
        ) {
            eprintln!("Could not revoke unaudited enrollment token {}", row.id);
        }
        return internal_server_error();
    }

    // 3.x `enrollment.compose_ref()`: the running release (CASHPILOT_VERSION), else main.
    let git_ref = compose_ref(Some(&crate::store_bridge::release().current));
    let Ok(command) = build_command(&CommandSpec {
        token: &token,
        name: &name,
        ui_url: &ui_url,
        bind_ip: &bind_ip,
        worker_host: &worker_host,
        managed: upgrade_mode == "managed",
        git_ref: &git_ref,
    }) else {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to build enrollment command"),
        );
    };

    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let mut view = token_view(&row, now);
    if let Some(obj) = view.as_object_mut() {
        obj.insert("token".to_owned(), json!(token));
        obj.insert("command".to_owned(), json!(command));
    }
    (StatusCode::OK, Json(view)).into_response()
}

/// Port of `app/main.py:api_list_enrollment_tokens` (`GET /api/fleet/enrollment-tokens`).
async fn list_enrollment_tokens(State(state): State<FleetAdminState>) -> Response {
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let rows = state.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, upgrade_mode, created_at, expires_at, used_at, client_id, revoked_at \
                 FROM enrollment_tokens ORDER BY id DESC LIMIT 50",
        )?;
        stmt.query_map([], |r| {
            Ok(TokenRow {
                id: r.get(0)?,
                name: r.get(1)?,
                upgrade_mode: r.get(2)?,
                created_at: r.get(3)?,
                expires_at: r.get(4)?,
                used_at: r.get(5)?,
                client_id: r.get(6)?,
                revoked_at: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    });
    match rows {
        Ok(items) => {
            let views: Vec<Value> = items.iter().map(|r| token_view(r, now)).collect();
            (StatusCode::OK, Json(Value::Array(views))).into_response()
        }
        Err(_) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to list enrollment tokens"),
        ),
    }
}

/// Port of `app/main.py:api_get_enrollment_token` (`GET /api/fleet/enrollment-tokens/{token_id}`).
async fn get_enrollment_token(
    State(state): State<FleetAdminState>,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let mut errs = Errors::new();
    let token_id = path_int(&raw_id, "token_id", &mut errs);
    let probe = query_bool(query.as_deref(), "probe", &mut errs);
    let (Some(token_id), Some(probe), true) = (token_id, probe, errs.is_empty()) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token_id) = token_id.small else {
        return internal_server_error();
    };
    let probe = probe.unwrap_or(false);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let loaded = state.store.with_connection(|conn| -> rusqlite::Result<_> {
        let Some(row) = conn
            .query_row(
                "SELECT id, name, upgrade_mode, created_at, expires_at, used_at, client_id, revoked_at \
                 FROM enrollment_tokens WHERE id = ?1",
                rusqlite::params![token_id],
                |r| {
                    Ok(TokenRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        upgrade_mode: r.get(2)?,
                        created_at: r.get(3)?,
                        expires_at: r.get(4)?,
                        used_at: r.get(5)?,
                        client_id: r.get(6)?,
                        revoked_at: r.get(7)?,
                    })
                },
            )
            .optional()? else { return Ok(None) };
        let worker = if let Some(cid) = row.client_id.as_deref() {
            conn.query_row(
                "SELECT id, name, COALESCE(status, 'offline'), key_issued_at, COALESCE(key_confirmed, 0), url \
                 FROM workers WHERE client_id = ?1",
                rusqlite::params![cid],
                |r| {
                    let id: i64 = r.get(0)?;
                    let name: String = r.get(1)?;
                    let status: String = r.get(2)?;
                    let issued_at: Option<String> = r.get(3)?;
                    let confirmed: bool = r.get::<_, i64>(4)? != 0;
                    let url: String = r.get(5)?;
                    Ok(json!({
                        "id": id,
                        "name": name,
                        "status": status,
                        "url": url,
                        "enrollment": enrollment_state(issued_at.as_deref(), confirmed, now),
                    }))
                },
            )
            .optional()?
        } else { None };
        Ok(Some((row, worker)))
    });
    let Ok(loaded) = loaded else {
        return internal_server_error();
    };
    let Some((row, worker)) = loaded else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.enroll_token_not_found",
            &json!({}),
        );
    };
    let mut view = token_view(&row, now);
    if let Some(obj) = view.as_object_mut() {
        let mut worker = worker.unwrap_or(Value::Null);
        if probe && worker["enrollment"] == "confirmed" {
            let url = worker["url"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned();
            let endpoint = format!("{url}/api/status");
            let client = state
                .worker_client
                .clone()
                .with_timeout(Duration::from_secs(5));
            let result = client.get(&endpoint, &[], None, false).await;
            let reachable = result.as_ref().is_ok_and(|answer| {
                answer.status == 200
                    && answer.json().get("client_id").and_then(Value::as_str)
                        == row.client_id.as_deref()
            });
            if let Some(worker_obj) = worker.as_object_mut() {
                worker_obj.insert("reachable".to_owned(), json!(reachable));
                if !reachable {
                    worker_obj.insert("url".to_owned(), json!(url));
                    let error = match result {
                        Ok(answer) => worker_failure_text(answer.status),
                        Err(_) => tr(&headers, "api.worker_communication_failed", &json!({})),
                    };
                    worker_obj.insert("error".to_owned(), json!(error));
                } else {
                    worker_obj.remove("url");
                }
            }
        } else if let Some(worker_obj) = worker.as_object_mut() {
            worker_obj.remove("url");
        }
        obj.insert("worker".to_owned(), worker);
    }
    (StatusCode::OK, Json(view)).into_response()
}

/// Port of `app/main.py:api_revoke_enrollment_token` (`DELETE /api/fleet/enrollment-tokens/{token_id}`).
async fn revoke_enrollment_token(
    State(state): State<FleetAdminState>,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let mut errs = Errors::new();
    let Some(token_id) = path_int(&raw_id, "token_id", &mut errs) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token_id) = token_id.small else {
        return internal_server_error();
    };
    let Ok(name): rusqlite::Result<Option<String>> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT name FROM enrollment_tokens WHERE id = ?1",
            rusqlite::params![token_id],
            |r| r.get(0),
        )
        .optional()
    }) else {
        return internal_server_error();
    };
    let Some(name) = name else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.enroll_token_not_found",
            &json!({}),
        );
    };
    // 3.x `database.revoke_enrollment_token`: unused and unrevoked, expired or not.
    let updated = state.store.with_connection(|conn| {
        conn.execute(
            "UPDATE enrollment_tokens SET revoked_at = datetime('now') \
             WHERE id = ?1 AND used_at IS NULL AND revoked_at IS NULL",
            rusqlite::params![token_id],
        )
    });
    match updated {
        Ok(0) => {
            return t_detail(
                &headers,
                StatusCode::CONFLICT,
                "api.enroll_token_not_revocable",
                &json!({}),
            );
        }
        Err(_) => return internal_server_error(),
        Ok(_) => {}
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    if add_audit_event(
        &state.store,
        "enroll_token_revoke",
        &name,
        "revoked",
        actor,
        None,
        &format!("token {token_id}"),
    )
    .is_err()
    {
        // 3.x does not undo a successful revoke for a failed audit.
        eprintln!("Could not audit revocation of enrollment token {token_id}");
    }
    (StatusCode::OK, Json(json!({ "status": "revoked" }))).into_response()
}

/// Port of `app/main.py:api_audit` (`GET /api/audit`).
async fn get_audit(
    State(state): State<FleetAdminState>,
    deferred: Option<Extension<GuardDeferred>>,
    RawQuery(query): RawQuery,
) -> Response {
    let mut errs = Errors::new();
    let Some(limit) = query_int(query.as_deref(), "limit", &mut errs) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    // 3.x database.get_audit_events: max(1, min(limit, 1000)), any size.
    let limit = limit.map_or(100, |l| l.clamp(1, 1000));
    let rows = state.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, created_at, action, target, outcome, actor, actor_uid, worker_id, detail \
                 FROM audit_events ORDER BY id DESC LIMIT ?1",
        )?;
        stmt.query_map(rusqlite::params![limit], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "created_at": r.get::<_, String>(1)?,
                "action": r.get::<_, String>(2)?,
                "target": r.get::<_, String>(3)?,
                "outcome": r.get::<_, String>(4)?,
                "actor": r.get::<_, Option<String>>(5)?,
                "actor_uid": r.get::<_, Option<i64>>(6)?,
                "worker_id": r.get::<_, Option<i64>>(7)?,
                "detail": r.get::<_, String>(8)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<Value>>>()
    });
    match rows {
        Ok(items) => (StatusCode::OK, Json(Value::Array(items))).into_response(),
        Err(_) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to read audit events"),
        ),
    }
}

/// Port of `app/main.py:api_forget_deployment` (`DELETE /api/deployments/{slug}`).
async fn delete_deployment(
    State(state): State<FleetAdminState>,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let mut errs = Errors::new();
    let Some(worker_id) = query_int(query.as_deref(), "worker_id", &mut errs) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let worker = match worker_id {
        None => WorkerArg::All,
        Some(PyInt {
            small: Some(id), ..
        }) => WorkerArg::One(id),
        Some(_) => WorkerArg::Overflow,
    };
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    match deployment_forget::forget(&state.store, &slug, &worker, now) {
        Ok(()) => (StatusCode::OK, Json(json!({ "status": "forgotten" }))).into_response(),
        Err(Refusal::Conflict(key, params)) => {
            error_json(StatusCode::CONFLICT, json!(tr(&headers, key, &params)))
        }
        Err(Refusal::Overflow | Refusal::Internal) => internal_server_error(),
    }
}

pub(crate) fn routes(
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    Router::new()
        .route("/api/fleet/api-key", get(get_fleet_api_key))
        .route("/api/fleet/api-key/reveal", post(post_fleet_api_key_reveal))
        .route(
            "/api/fleet/enrollment-tokens",
            get(list_enrollment_tokens).post(create_enrollment_token),
        )
        .route(
            "/api/fleet/enrollment-tokens/{token_id}",
            get(get_enrollment_token).delete(revoke_enrollment_token),
        )
        .route("/api/audit", get(get_audit))
        .route("/api/deployments/{slug}", delete(delete_deployment))
        .with_state(FleetAdminState {
            store,
            auth,
            fixed_now,
            worker_client: HttpClient::new(Duration::from_secs(5)),
        })
}
