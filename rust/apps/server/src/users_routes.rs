//! Live `ServerStore`-backed user directory and password management routes.
//!
//! - `GET /api/users` (`app/routers/users.py:29`)
//! - `PATCH /api/users/{user_id}` (`app/routers/users.py:39`)
//! - `DELETE /api/users/{user_id}` (`app/routers/users.py:71`)
//! - `POST /api/users/me/password` (`app/main.py:15499`)
//! - `POST /api/users/{user_id}/password` (`app/main.py:15527`)
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use cashpilot_server_auth::{
    AuthMethod, AuthState, Principal, RequestBasePath, hash_password, verify_password,
};
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};

const SESSION_MAX_AGE_SECONDS: f64 = 60.0 * 60.0 * 24.0 * 30.0;

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Clone)]
struct UsersState {
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn is_signed_in_user(principal: Option<&Principal>) -> bool {
    principal.is_some_and(|p| p.method == AuthMethod::Session && p.uid > 0)
}

fn persist_session_revocation(
    store: &ServerStore,
    auth: &AuthState,
    user_id: i64,
    revoked_at: f64,
) -> Result<(), String> {
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO session_revocations (user_id, revoked_before) \
             VALUES (?1, ?2) \
             ON CONFLICT(user_id) DO UPDATE SET revoked_before = excluded.revoked_before \
             WHERE excluded.revoked_before > session_revocations.revoked_before",
            rusqlite::params![user_id, revoked_at],
        )
        .map_err(|e| format!("revoke sessions: {e}"))?;
        conn.execute(
            "DELETE FROM session_revocations WHERE revoked_before < ?1",
            rusqlite::params![revoked_at - SESSION_MAX_AGE_SECONDS],
        )
        .map_err(|e| format!("prune revocations: {e}"))?;
        Ok::<(), String>(())
    })?;
    auth.sessions.set_user_pwd_epoch(user_id, revoked_at);
    Ok(())
}

/// Port of `app/routers/users.py:api_list_users` (`GET /api/users`).
async fn list_users(State(state): State<UsersState>) -> Response {
    let rows = state.store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT id, username, role, created_at FROM users ORDER BY id")
            .ok()?;
        let items = stmt
            .query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "username": r.get::<_, String>(1)?,
                    "role": r.get::<_, String>(2)?,
                    "created_at": r.get::<_, String>(3)?,
                }))
            })
            .ok()?
            .collect::<rusqlite::Result<Vec<Value>>>()
            .ok()?;
        Some(items)
    });
    match rows {
        Some(items) => (StatusCode::OK, Json(Value::Array(items))).into_response(),
        None => error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to list users"),
    }
}

#[derive(Deserialize)]
struct UserRoleUpdate {
    role: String,
}

/// Port of `app/routers/users.py:api_update_user_role` (`PATCH /api/users/{user_id}`).
async fn update_user_role(
    State(state): State<UsersState>,
    Path(user_id): Path<i64>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<UserRoleUpdate>,
) -> Response {
    if !matches!(body.role.as_str(), "viewer" | "writer" | "owner") {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Role must be 'viewer', 'writer', or 'owner'",
        );
    }

    let current = principal.as_ref().map(|Extension(p)| p);
    let target_role: Option<String> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT role FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None)
    });
    let Some(existing_role) = target_role else {
        return error_json(StatusCode::NOT_FOUND, "User not found");
    };

    if body.role == "owner" && !is_signed_in_user(current) {
        return error_json(
            StatusCode::FORBIDDEN,
            "Sign in to the dashboard as an owner to make someone an owner",
        );
    }
    if current.is_some_and(|p| p.uid == user_id) && body.role != "owner" {
        return error_json(StatusCode::BAD_REQUEST, "Cannot demote yourself");
    }
    if existing_role == "owner" && body.role != "owner" {
        let owner_count: i64 = state.store.with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM users WHERE role = 'owner'", [], |r| {
                r.get(0)
            })
            .unwrap_or(0)
        });
        if owner_count <= 1 {
            return error_json(StatusCode::BAD_REQUEST, "Cannot remove the last owner");
        }
    }

    let revoked_at = now_unix_f64();
    if let Err(e) = persist_session_revocation(&state.store, &state.auth, user_id, revoked_at) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let updated = state.store.with_connection(|conn| {
        conn.execute(
            "UPDATE users SET role = ?1 WHERE id = ?2",
            rusqlite::params![body.role, user_id],
        )
    });
    if updated.is_err() {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update role");
    }
    (StatusCode::OK, Json(json!({ "status": "updated" }))).into_response()
}

/// Port of `app/routers/users.py:api_delete_user` (`DELETE /api/users/{user_id}`).
async fn delete_user(
    State(state): State<UsersState>,
    Path(user_id): Path<i64>,
    principal: Option<Extension<Principal>>,
) -> Response {
    if principal
        .as_ref()
        .is_some_and(|Extension(p)| p.uid == user_id)
    {
        return error_json(StatusCode::BAD_REQUEST, "Cannot delete yourself");
    }
    let exists: bool = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1)",
            rusqlite::params![user_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            != 0
    });
    if !exists {
        return error_json(StatusCode::NOT_FOUND, "User not found");
    }

    let revoked_at = now_unix_f64();
    if let Err(e) = persist_session_revocation(&state.store, &state.auth, user_id, revoked_at) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let deleted = state.store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM users WHERE id = ?1",
            rusqlite::params![user_id],
        )
    });
    if deleted.is_err() {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to delete user");
    }
    (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
}

#[derive(Deserialize)]
struct PasswordChange {
    current_password: String,
    new_password: String,
}

/// Port of `app/main.py:api_change_own_password` (`POST /api/users/me/password`).
async fn change_own_password(
    State(state): State<UsersState>,
    headers: HeaderMap,
    base_path: Option<Extension<RequestBasePath>>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<PasswordChange>,
) -> Response {
    let Some(Extension(caller)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "Not authenticated");
    };
    if caller.uid == 0 || caller.method == AuthMethod::Bearer {
        return error_json(
            StatusCode::BAD_REQUEST,
            "API-key sessions cannot change a password",
        );
    }
    let record: Option<(String, String)> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT username, password FROM users WHERE id = ?1",
            rusqlite::params![caller.uid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None)
    });
    let Some((username, stored_hash)) = record else {
        return error_json(StatusCode::NOT_FOUND, "User not found");
    };
    if !verify_password(&body.current_password, &stored_hash) {
        return error_json(StatusCode::FORBIDDEN, "Current password is incorrect");
    }
    if body.new_password.chars().count() < 10 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Password must be at least 10 characters",
        );
    }
    if body.new_password == body.current_password {
        return error_json(
            StatusCode::BAD_REQUEST,
            "New password must differ from the current password",
        );
    }
    let Ok(hashed) = hash_password(&body.new_password) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to hash password");
    };
    let changed_at = now_unix_f64();
    let updated = state.store.with_connection(|conn| {
        conn.execute(
            "UPDATE users SET password = ?1, password_changed_at = ?2 WHERE id = ?3",
            rusqlite::params![hashed, changed_at, caller.uid],
        )
    });
    if updated.is_err() {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update password",
        );
    }
    state
        .auth
        .sessions
        .set_user_pwd_epoch(caller.uid, changed_at);
    let token = state
        .auth
        .sessions
        .create_token(caller.uid, &username, caller.role);
    let prefix = base_path.map(|Extension(p)| p.0).unwrap_or_default();
    let cookie = state
        .auth
        .sessions
        .build_set_cookie_header(&token, &prefix, &headers);
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "status": "password_changed" })),
    )
        .into_response();
    resp.headers_mut().append(header::SET_COOKIE, cookie);
    resp
}

#[derive(Deserialize)]
struct AdminPasswordSet {
    new_password: String,
}

/// Port of `app/main.py:api_admin_set_password` (`POST /api/users/{user_id}/password`).
async fn admin_set_password(
    State(state): State<UsersState>,
    Path(user_id): Path<i64>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<AdminPasswordSet>,
) -> Response {
    let target_role: Option<String> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT role FROM users WHERE id = ?1",
            rusqlite::params![user_id],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None)
    });
    let Some(role) = target_role else {
        return error_json(StatusCode::NOT_FOUND, "User not found");
    };
    let admin_key = !is_signed_in_user(principal.as_ref().map(|Extension(p)| p));
    if role == "owner" && admin_key {
        return error_json(
            StatusCode::FORBIDDEN,
            "Sign in to the dashboard to set an owner's password",
        );
    }
    if body.new_password.chars().count() < 10 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Password must be at least 10 characters",
        );
    }
    let Ok(hashed) = hash_password(&body.new_password) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to hash password");
    };
    let changed_at = now_unix_f64();
    let sql = if admin_key {
        "UPDATE users SET password = ?1, password_changed_at = ?2 WHERE id = ?3 AND role != 'owner'"
    } else {
        "UPDATE users SET password = ?1, password_changed_at = ?2 WHERE id = ?3"
    };
    let rows_changed = state
        .store
        .with_connection(|conn| conn.execute(sql, rusqlite::params![hashed, changed_at, user_id]));
    match rows_changed {
        Ok(0) => {
            let still_exists: bool = state.store.with_connection(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1)",
                    rusqlite::params![user_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                    != 0
            });
            if !still_exists {
                return error_json(StatusCode::NOT_FOUND, "User not found");
            }
            return error_json(
                StatusCode::FORBIDDEN,
                "Sign in to the dashboard to set an owner's password",
            );
        }
        Err(_) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update password",
            );
        }
        Ok(_) => {}
    }
    state.auth.sessions.set_user_pwd_epoch(user_id, changed_at);
    (StatusCode::OK, Json(json!({ "status": "password_set" }))).into_response()
}

pub(crate) fn routes(store: Arc<ServerStore>, auth: Arc<AuthState>) -> Router {
    Router::new()
        .route("/api/users", get(list_users))
        .route(
            "/api/users/{user_id}",
            patch(update_user_role).delete(delete_user),
        )
        .route("/api/users/me/password", post(change_own_password))
        .route("/api/users/{user_id}/password", post(admin_set_password))
        .with_state(UsersState { store, auth })
}
