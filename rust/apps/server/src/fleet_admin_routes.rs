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
use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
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
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{fleet_bridge::enrollment_state, net_earnings_routes::add_audit_event};

#[derive(Clone)]
struct FleetAdminState {
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: Value) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

/// Port of `app/main.py:api_fleet_api_key` (`GET /api/fleet/api-key`).
async fn get_fleet_api_key(State(state): State<FleetAdminState>) -> Response {
    let is_set = state.auth.bearer.fleet.is_some();
    let env_set = std::env::var_os("CASHPILOT_FLEET_API_KEY").is_some_and(|v| !v.is_empty());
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

#[derive(Deserialize)]
struct EnrollmentTokenCreate {
    name: String,
    ui_url: String,
    address: String,
    #[serde(default)]
    hostname: String,
    #[serde(default = "default_upgrade_mode")]
    upgrade_mode: String,
}

fn default_upgrade_mode() -> String {
    "announce".to_owned()
}

/// Port of `app/main.py:api_create_enrollment_token` (`POST /api/fleet/enrollment-tokens`).
async fn create_enrollment_token(
    State(state): State<FleetAdminState>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<EnrollmentTokenCreate>,
) -> Response {
    if state.auth.bearer.fleet.is_none() {
        return error_json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Fleet key is not configured. Set CASHPILOT_FLEET_API_KEY first."),
        );
    }
    if !matches!(body.upgrade_mode.as_str(), "announce" | "managed" | "off") {
        return error_json(
            StatusCode::BAD_REQUEST,
            json!("upgrade_mode must be 'announce', 'managed', or 'off'."),
        );
    }
    let name = match check_name(&body.name) {
        Ok(v) => v,
        Err(e) => {
            return error_json(
                StatusCode::BAD_REQUEST,
                json!({
                    "field": e.field,
                    "message": "Server name must be 1 to 64 letters, digits, dots, dashes or underscores."
                }),
            );
        }
    };
    let ui_url = match check_ui_url(&body.ui_url) {
        Ok(v) => v,
        Err(e) => {
            return error_json(
                StatusCode::BAD_REQUEST,
                json!({
                    "field": e.field,
                    "message": "Dashboard URL must be an http:// or https:// address reachable from the new server."
                }),
            );
        }
    };
    let bind_ip = match check_bind_ip(&body.address) {
        Ok(v) => v,
        Err(e) => {
            return error_json(
                StatusCode::BAD_REQUEST,
                json!({
                    "field": e.field,
                    "message": "Address must be a private IPv4 address (10.x, 172.16-31.x, 192.168.x, or 100.64-127.x)."
                }),
            );
        }
    };
    let worker_host = match check_worker_host(&body.hostname, &bind_ip) {
        Ok(v) => v,
        Err(e) => {
            return error_json(
                StatusCode::BAD_REQUEST,
                json!({
                    "field": e.field,
                    "message": "Hostname must be a valid private hostname."
                }),
            );
        }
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

    let inserted: Result<Option<TokenRow>, String> = state.store.with_connection(|conn| {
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
            rusqlite::params![hash, name, body.upgrade_mode, created_by],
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
        Ok(Some(row))
    });

    let row = match inserted {
        Ok(Some(r)) => r,
        Ok(None) => {
            return error_json(
                StatusCode::CONFLICT,
                json!(format!(
                    "At most {MAX_LIVE} unused enrollment tokens can be live at once. Revoke one first."
                )),
            );
        }
        Err(e) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, json!(e)),
    };

    if let Err(e) = add_audit_event(
        &state.store,
        "enroll_token_create",
        &name,
        "created",
        actor,
        None,
        &format!("token {}", row.id),
    ) {
        let _ = state.store.with_connection(|conn| {
            conn.execute(
                "UPDATE enrollment_tokens SET revoked_at = datetime('now') WHERE id = ?1",
                rusqlite::params![row.id],
            )
        });
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, json!(e));
    }

    let git_ref = compose_ref(Some(env!("CARGO_PKG_VERSION")));
    let Ok(command) = build_command(&CommandSpec {
        token: &token,
        name: &name,
        ui_url: &ui_url,
        bind_ip: &bind_ip,
        worker_host: &worker_host,
        managed: body.upgrade_mode == "managed",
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
        let mut stmt = conn
            .prepare(
                "SELECT id, name, upgrade_mode, created_at, expires_at, used_at, client_id, revoked_at \
                 FROM enrollment_tokens ORDER BY id DESC LIMIT 100",
            )
            .ok()?;
        let items = stmt
            .query_map([], |r| {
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
            })
            .ok()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .ok()?;
        Some(items)
    });
    match rows {
        Some(items) => {
            let views: Vec<Value> = items.iter().map(|r| token_view(r, now)).collect();
            (StatusCode::OK, Json(Value::Array(views))).into_response()
        }
        None => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to list enrollment tokens"),
        ),
    }
}

/// Port of `app/main.py:api_get_enrollment_token` (`GET /api/fleet/enrollment-tokens/{token_id}`).
async fn get_enrollment_token(
    State(state): State<FleetAdminState>,
    Path(token_id): Path<i64>,
) -> Response {
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let loaded = state.store.with_connection(|conn| {
        let row = conn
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
            .optional()
            .ok()??;
        let worker = row.client_id.as_deref().and_then(|cid| {
            conn.query_row(
                "SELECT id, name, COALESCE(status, 'offline'), key_issued_at, COALESCE(key_confirmed, 0) \
                 FROM workers WHERE client_id = ?1",
                rusqlite::params![cid],
                |r| {
                    let id: i64 = r.get(0)?;
                    let name: String = r.get(1)?;
                    let status: String = r.get(2)?;
                    let issued_at: Option<String> = r.get(3)?;
                    let confirmed: bool = r.get::<_, i64>(4)? != 0;
                    Ok(json!({
                        "id": id,
                        "name": name,
                        "status": status,
                        "enrollment": enrollment_state(issued_at.as_deref(), confirmed, now),
                    }))
                },
            )
            .optional()
            .ok()
            .flatten()
        });
        Some((row, worker))
    });
    let Some((row, worker)) = loaded else {
        return error_json(StatusCode::NOT_FOUND, json!("Enrollment token not found."));
    };
    let mut view = token_view(&row, now);
    if let Some(obj) = view.as_object_mut() {
        obj.insert("worker".to_owned(), worker.unwrap_or(Value::Null));
    }
    (StatusCode::OK, Json(view)).into_response()
}

/// Port of `app/main.py:api_revoke_enrollment_token` (`DELETE /api/fleet/enrollment-tokens/{token_id}`).
async fn revoke_enrollment_token(
    State(state): State<FleetAdminState>,
    Path(token_id): Path<i64>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let name: Option<String> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT name FROM enrollment_tokens WHERE id = ?1",
            rusqlite::params![token_id],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None)
    });
    let Some(name) = name else {
        return error_json(StatusCode::NOT_FOUND, json!("Enrollment token not found."));
    };
    let updated = state.store.with_connection(|conn| {
        conn.execute(
            "UPDATE enrollment_tokens SET revoked_at = datetime('now') \
             WHERE id = ?1 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > datetime('now')",
            rusqlite::params![token_id],
        )
    });
    match updated {
        Ok(0) => {
            return error_json(
                StatusCode::CONFLICT,
                json!("This token can no longer be revoked."),
            );
        }
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!(format!("revoke enrollment token: {e}")),
            );
        }
        Ok(_) => {}
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    let _ = add_audit_event(
        &state.store,
        "enroll_token_revoke",
        &name,
        "revoked",
        actor,
        None,
        &format!("token {token_id}"),
    );
    (StatusCode::OK, Json(json!({ "status": "revoked" }))).into_response()
}

#[derive(Deserialize)]
struct AuditQuery {
    #[serde(default = "default_audit_limit")]
    limit: i64,
}

fn default_audit_limit() -> i64 {
    100
}

/// Port of `app/main.py:api_audit` (`GET /api/audit`).
async fn get_audit(
    State(state): State<FleetAdminState>,
    Query(query): Query<AuditQuery>,
) -> Response {
    let limit = query.limit.clamp(1, 1000);
    let rows = state.store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, created_at, action, target, outcome, actor, actor_uid, worker_id, detail \
                 FROM audit_events ORDER BY id DESC LIMIT ?1",
            )
            .ok()?;
        let items = stmt
            .query_map(rusqlite::params![limit], |r| {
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
            })
            .ok()?
            .collect::<rusqlite::Result<Vec<Value>>>()
            .ok()?;
        Some(items)
    });
    match rows {
        Some(items) => (StatusCode::OK, Json(Value::Array(items))).into_response(),
        None => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Failed to read audit events"),
        ),
    }
}

#[derive(Deserialize)]
struct ForgetDeploymentQuery {
    worker_id: Option<i64>,
}

/// Port of `app/main.py:api_forget_deployment` (`DELETE /api/deployments/{slug}`).
async fn delete_deployment(
    State(state): State<FleetAdminState>,
    Path(slug): Path<String>,
    Query(query): Query<ForgetDeploymentQuery>,
) -> Response {
    let worker_id = query.worker_id;
    let running_on: Vec<(i64, String)> = state.store.with_connection(|conn| {
        let mut stmt =
            match conn.prepare("SELECT id, name, COALESCE(containers, '[]') FROM workers") {
                Ok(s) => s,
                Err(_) => return Vec::new(),
            };
        let rows = match stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let mut found = Vec::new();
        for (wid, wname, c_raw) in rows.flatten() {
            if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&c_raw) {
                let has_slug = items.iter().any(|c| {
                    c.get("slug").and_then(Value::as_str) == Some(slug.as_str())
                        || c.get("service").and_then(Value::as_str) == Some(slug.as_str())
                });
                if has_slug {
                    found.push((wid, wname));
                }
            }
        }
        found
    });

    if worker_id.is_none() && !running_on.is_empty() {
        let names = running_on
            .iter()
            .map(|(_, n)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return error_json(
            StatusCode::CONFLICT,
            json!(format!(
                "{slug} still runs on {names}. Remove it there instead."
            )),
        );
    }
    if let Some(wid) = worker_id
        && running_on.iter().any(|(id, _)| *id == wid)
    {
        return error_json(
            StatusCode::CONFLICT,
            json!(format!(
                "{slug} still runs on that box. Remove it there instead."
            )),
        );
    }

    let result = state.store.with_connection(|conn| -> rusqlite::Result<()> {
        if let Some(wid) = worker_id {
            conn.execute(
                "DELETE FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                rusqlite::params![slug, wid],
            )?;
            let remaining: i64 = conn.query_row(
                "SELECT COUNT(*) FROM deployment_specs WHERE slug = ?1",
                rusqlite::params![slug],
                |r| r.get(0),
            )?;
            if remaining == 0 {
                conn.execute(
                    "DELETE FROM deployments WHERE slug = ?1",
                    rusqlite::params![slug],
                )?;
            }
        } else {
            conn.execute(
                "DELETE FROM deployment_specs WHERE slug = ?1",
                rusqlite::params![slug],
            )?;
            conn.execute(
                "DELETE FROM deployments WHERE slug = ?1",
                rusqlite::params![slug],
            )?;
        }
        let still_recorded: i64 = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM deployments WHERE slug = ?1) + \
             (SELECT COUNT(*) FROM deployment_specs WHERE slug = ?1)",
            rusqlite::params![slug],
            |r| r.get(0),
        )?;
        if still_recorded == 0 {
            let _ = conn.execute(
                "DELETE FROM alerts WHERE kind = 'missing' AND subject = ?1",
                rusqlite::params![slug],
            );
        }
        Ok(())
    });

    if let Err(e) = result {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!(format!("forget deployment: {e}")),
        );
    }
    (StatusCode::OK, Json(json!({ "status": "forgotten" }))).into_response()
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
        })
}
