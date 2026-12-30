//! Live `ServerStore`-backed user directory and password management routes.
//!
//! - `GET /api/users` (`app/routers/users.py:29`)
//! - `PATCH /api/users/{user_id}` (`app/routers/users.py:39`)
//! - `DELETE /api/users/{user_id}` (`app/routers/users.py:71`)
//! - `POST /api/users/me/password` (`app/main.py:15499`)
//! - `POST /api/users/{user_id}/password` (`app/main.py:15527`)
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use cashpilot_server_auth::{
    AuthMethod, AuthState, GuardDeferred, Principal, RequestBasePath, Role, client_ip,
    hash_password, verify_password,
};
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use crate::{
    metadata_routes::t_detail,
    pycompat::{Body, Dict, Errors, Model, PyVal, internal_server_error, json_body, path_int},
    worker_proxy::{ACTION_MAKE_OWNER, ACTION_SET_OWNER_PASSWORD},
};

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

type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

fn request_ip(auth: &AuthState, headers: &HeaderMap, peer: Peer) -> String {
    client_ip(headers, peer.map(|p| p.0.0), auth.trusted_proxy).unwrap_or_else(|| "unknown".into())
}

fn is_signed_in_user(principal: Option<&Principal>) -> bool {
    principal.is_some_and(|p| p.method == AuthMethod::Session && p.uid > 0)
}

/// Called with the store connection locked, after checking the password. A
/// concurrent demotion or deletion either precedes this read or revokes the
/// resulting cookie. Binding the hash also rejects an intervening reset.
pub(crate) fn issue_session(
    conn: &rusqlite::Transaction<'_>,
    auth: &AuthState,
    uid: i64,
    verified_hash: &str,
) -> rusqlite::Result<Option<String>> {
    let row = conn
        .query_row(
            "SELECT username, role FROM users WHERE id=?1 AND password=?2",
            rusqlite::params![uid, verified_hash],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(name, role)| {
        Role::parse(&role).map(|role| auth.sessions.create_token(uid, &name, role))
    }))
}

/// Serialize the owner check, the durable cutoff and the write. A refusal
/// rolls back the cutoff and does not sign the target out.
fn change_account(
    state: &UsersState,
    headers: &HeaderMap,
    prefix: &str,
    user_id: i64,
    current: Option<&Principal>,
    role: Option<&str>,
) -> Response {
    let session = (headers, prefix);
    let result = state.store.with_connection_mut(|conn| {
        write_account(conn, &state.auth, user_id, current, role, session)
    });

    match result {
        Ok(Ok(status)) => Json(json!({"status":status})).into_response(),
        Ok(Err((status, key))) => refused(headers, status, key),
        Err(_) => internal_server_error(),
    }
}

/// Prompt of a request that needs the signed-in owner's password (`step_up_password`).
const CONFIRM_PROMPT: &str = "app.stepup.default";

fn step_up_required(headers: &HeaderMap) -> Response {
    let message = crate::metadata_routes::tr(headers, CONFIRM_PROMPT, &json!({}));
    let detail = json!({"error": "step_up_required", "message": message});
    (StatusCode::FORBIDDEN, Json(json!({ "detail": detail }))).into_response()
}

/// The signed-in owner confirms, with their own current password, a change that gives
/// somebody an owner's access. The web page asks for it and sends the request again.
async fn confirm_owner(
    state: &UsersState,
    headers: &HeaderMap,
    peer: Peer,
    actor: Option<&Principal>,
    body: Option<&Dict>,
    action: &str,
    user_id: i64,
) -> Result<(), Response> {
    let password = body
        .into_iter()
        .flatten()
        .find_map(|(name, value)| match value {
            PyVal::Str(s) if name == "step_up_password" && !s.is_empty() => Some(s.as_str()),
            _ => None,
        })
        .ok_or_else(|| step_up_required(headers))?;
    let ip = request_ip(&state.auth, headers, peer);
    crate::worker_proxy::verify_owner_step_up_password(
        &state.auth,
        actor,
        password,
        action,
        &format!("user {user_id}"),
        &ip,
        cashpilot_server_auth::resolve_locale(headers),
    )
    .await
    .map_err(IntoResponse::into_response)
}

type AccountResult = Result<&'static str, (StatusCode, &'static str)>;

fn write_account(
    conn: &mut rusqlite::Connection,
    auth: &AuthState,
    user_id: i64,
    current: Option<&Principal>,
    role: Option<&str>,
    session: (&HeaderMap, &str),
) -> rusqlite::Result<AccountResult> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Checking the password took time: the caller must still be a signed-in owner.
    if role == Some("owner")
        && let Some(actor) = current.filter(|p| is_signed_in_user(Some(p)))
        && !session_holds(&tx, auth, actor, session.0, session.1)?
    {
        return Ok(Err((StatusCode::UNAUTHORIZED, "api.not_authenticated")));
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)",
        [user_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Err((StatusCode::NOT_FOUND, "api.user_not_found")));
    }
    if role == Some("owner") && !is_signed_in_user(current) {
        return Ok(Err((
            StatusCode::FORBIDDEN,
            "api.sign_dashboard_owner_make_someone",
        )));
    }
    if role.is_some_and(|r| r != "owner") && current.is_some_and(|p| p.uid == user_id) {
        return Ok(Err((StatusCode::BAD_REQUEST, "api.cannot_demote_yourself")));
    }
    let revoked_at = now_unix_f64();
    tx.execute(
        "INSERT INTO session_revocations (user_id, revoked_before) VALUES (?1, ?2)
             ON CONFLICT(user_id) DO UPDATE SET revoked_before = excluded.revoked_before
             WHERE excluded.revoked_before > session_revocations.revoked_before",
        rusqlite::params![user_id, revoked_at],
    )?;
    tx.execute(
        "DELETE FROM session_revocations WHERE revoked_before < ?1",
        [revoked_at - SESSION_MAX_AGE_SECONDS],
    )?;

    if role != Some("owner") {
        let last_owner: bool = tx.query_row(
            "SELECT role='owner' AND NOT EXISTS(SELECT 1 FROM users WHERE role='owner' AND id!=?1)
                 FROM users WHERE id=?1",
            [user_id],
            |r| r.get(0),
        )?;
        if last_owner {
            return Ok(Err((
                StatusCode::BAD_REQUEST,
                "api.cannot_remove_last_owner",
            )));
        }
    }
    let status = if let Some(role) = role {
        tx.execute(
            "UPDATE users SET role=?1 WHERE id=?2",
            rusqlite::params![role, user_id],
        )?;
        "updated"
    } else {
        tx.execute("DELETE FROM users WHERE id=?1", [user_id])?;
        "deleted"
    };
    // Publish before commit so even a concurrent cookie-only check sees
    // the cutoff by the time the mutation becomes visible.
    auth.sessions.set_user_pwd_epoch(user_id, revoked_at);
    tx.commit()?;
    Ok(Ok(status))
}

/// Port of `app/routers/users.py:api_list_users` (`GET /api/users`).
async fn list_users(State(state): State<UsersState>) -> Response {
    let rows = state.store.with_connection(|conn| {
        let mut stmt =
            conn.prepare("SELECT id, username, role, created_at FROM users ORDER BY id")?;
        stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "username": r.get::<_, String>(1)?,
                "role": r.get::<_, String>(2)?,
                "created_at": r.get::<_, String>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<Value>>>()
    });
    match rows {
        Ok(items) => (StatusCode::OK, Json(Value::Array(items))).into_response(),
        Err(_) => error_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to list users"),
    }
}

/// `HTTPException(status, t(key))` in the request's language.
fn t_err(headers: &HeaderMap, status: StatusCode, key: &str) -> Response {
    t_detail(headers, status, key, &json!({}))
}

/// [`t_err`], with the challenge header a 401 carries.
fn refused(headers: &HeaderMap, status: StatusCode, key: &str) -> Response {
    let mut response = t_err(headers, status, key);
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            axum::http::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

fn target_role(store: &ServerStore, user_id: i64) -> rusqlite::Result<Option<String>> {
    store.with_connection(|conn| {
        conn.query_row("SELECT role FROM users WHERE id = ?1", [user_id], |r| {
            r.get(0)
        })
        .optional()
    })
}

/// The JSON body of a single-model 3.x route, or the response FastAPI gives.
fn read_model(
    headers: &HeaderMap,
    bytes: &[u8],
    errs: &mut Errors,
) -> Result<Option<Dict>, Response> {
    match json_body(headers, bytes, errs) {
        Body::Object(d) => Ok(Some(d)),
        Body::Invalid => Ok(None),
        Body::Reject(resp) => Err(resp),
    }
}

/// Port of `app/routers/users.py:api_update_user_role` (`PATCH /api/users/{user_id}`).
/// FastAPI validates the path and body before the in-handler owner guard.
#[allow(clippy::too_many_arguments)]
async fn update_user_role(
    State(state): State<UsersState>,
    deferred: Option<Extension<GuardDeferred>>,
    principal: Option<Extension<Principal>>,
    base_path: Option<Extension<RequestBasePath>>,
    peer: Peer,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    bytes: Bytes,
) -> Response {
    let mut errs = Errors::new();
    let user_id = path_int(&raw_id, "user_id", &mut errs);
    let body = match read_model(&headers, &bytes, &mut errs) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let role = body
        .as_ref()
        .and_then(|d| Model::new(d).str("role", &mut errs));
    let (Some(user_id), Some(role), true) = (user_id, role, errs.is_empty()) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !matches!(role.as_str(), "viewer" | "writer" | "owner") {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.role_must_viewer_writer_owner",
        );
    }
    let Some(user_id) = user_id.small else {
        return internal_server_error();
    };

    let current = principal.as_ref().map(|Extension(p)| p);
    if role == "owner" && is_signed_in_user(current) {
        match target_role(&state.store, user_id) {
            Ok(Some(_)) => {}
            Ok(None) => return t_err(&headers, StatusCode::NOT_FOUND, "api.user_not_found"),
            Err(_) => return internal_server_error(),
        }
        if let Err(resp) = confirm_owner(
            &state,
            &headers,
            peer,
            current,
            body.as_ref(),
            ACTION_MAKE_OWNER,
            user_id,
        )
        .await
        {
            return resp;
        }
    }
    let prefix = base_path.map(|Extension(p)| p.0).unwrap_or_default();
    change_account(&state, &headers, &prefix, user_id, current, Some(&role))
}

/// Port of `app/routers/users.py:api_delete_user` (`DELETE /api/users/{user_id}`).
async fn delete_user(
    State(state): State<UsersState>,
    deferred: Option<Extension<GuardDeferred>>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Response {
    let mut errs = Errors::new();
    let Some(user_id) = path_int(&raw_id, "user_id", &mut errs) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if principal
        .as_ref()
        .is_some_and(|Extension(p)| Some(p.uid) == user_id.small)
    {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.cannot_delete_yourself",
        );
    }
    let Some(user_id) = user_id.small else {
        return internal_server_error();
    };
    change_account(&state, &headers, "", user_id, None, None)
}

/// Port of `app/main.py:api_change_own_password` (`POST /api/users/me/password`).
/// Its guard is a dependency, so the middleware's refusal comes first.
async fn change_own_password(
    State(state): State<UsersState>,
    headers: HeaderMap,
    peer: Peer,
    base_path: Option<Extension<RequestBasePath>>,
    principal: Option<Extension<Principal>>,
    bytes: Bytes,
) -> Response {
    let mut errs = Errors::new();
    let body = match read_model(&headers, &bytes, &mut errs) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let fields = body.as_ref().map(|d| {
        let m = Model::new(d);
        (
            m.str("current_password", &mut errs),
            m.str("new_password", &mut errs),
        )
    });
    let (Some((Some(current_password), Some(new_password))), true) = (fields, errs.is_empty())
    else {
        return errs.into_response();
    };
    let Some(Extension(caller)) = principal else {
        return t_err(&headers, StatusCode::UNAUTHORIZED, "api.not_authenticated");
    };
    if caller.uid == 0 || caller.method == AuthMethod::Bearer {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.api_key_sessions_cannot_change",
        );
    }
    let Ok(record): rusqlite::Result<Option<String>> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT password FROM users WHERE id = ?1",
            rusqlite::params![caller.uid],
            |r| r.get(0),
        )
        .optional()
    }) else {
        return internal_server_error();
    };
    let Some(stored_hash) = record else {
        return t_err(&headers, StatusCode::NOT_FOUND, "api.user_not_found");
    };
    let ip = request_ip(&state.auth, &headers, peer);
    let attempt = match crate::worker_proxy::reserve_step_up(&state.auth, &ip, &caller.username) {
        Ok(key) => key,
        Err(e) => return e.into_response(),
    };
    let Ok((verified, current_password, stored_hash)) = tokio::task::spawn_blocking(move || {
        (
            verify_password(&current_password, &stored_hash),
            current_password,
            stored_hash,
        )
    })
    .await
    else {
        return internal_server_error();
    };
    if !verified {
        return t_err(
            &headers,
            StatusCode::FORBIDDEN,
            "api.current_password_incorrect",
        );
    }
    state.auth.rate_limiter.clear(&ip, &attempt);
    if new_password.chars().count() < 10 {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.password_must_least_10_characters",
        );
    }
    if new_password == current_password {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.new_password_must_differ_current",
        );
    }
    let Ok(Ok(hashed)) = tokio::task::spawn_blocking(move || hash_password(&new_password)).await
    else {
        return internal_server_error();
    };
    let prefix = base_path.map(|Extension(p)| p.0).unwrap_or_default();
    let result = state
        .store
        .with_connection_mut(|conn| -> rusqlite::Result<_> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            // The password check takes time: a sign-out in the meantime ends this request too.
            if !session_holds(&tx, &state.auth, &caller, &headers, &prefix)? {
                return Ok(Err((StatusCode::UNAUTHORIZED, "api.not_authenticated")));
            }
            let refused = (StatusCode::FORBIDDEN, "api.current_password_incorrect");
            let changed_at = now_unix_f64();
            let changed = tx.execute(
                "UPDATE users SET password=?1, password_changed_at=?2 WHERE id=?3 AND password=?4",
                rusqlite::params![hashed, changed_at, caller.uid, stored_hash],
            )?;
            if changed == 0 {
                return Ok(Err(refused));
            }
            let Some(token) = issue_session(&tx, &state.auth, caller.uid, &hashed)? else {
                return Ok(Err(refused));
            };
            state
                .auth
                .sessions
                .set_user_pwd_epoch(caller.uid, changed_at);
            tx.commit()?;
            Ok(Ok(token))
        });
    let token = match result {
        Ok(Ok(token)) => token,
        Ok(Err((status, key))) => return t_err(&headers, status, key),
        Err(_) => return internal_server_error(),
    };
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

/// Revalidate the signed cookie against both durable cutoffs and the in-memory
/// session state while the reset transaction excludes concurrent account writes.
fn session_holds(
    tx: &rusqlite::Transaction<'_>,
    auth: &AuthState,
    actor: &Principal,
    headers: &HeaderMap,
    prefix: &str,
) -> rusqlite::Result<bool> {
    let cutoff: Option<f64> = tx
        .query_row(
            "SELECT MAX(COALESCE(u.password_changed_at, 0), COALESCE(r.revoked_before, 0))
             FROM users u LEFT JOIN session_revocations r ON r.user_id=u.id
             WHERE u.id=?1 AND u.role=?2",
            rusqlite::params![actor.uid, actor.role.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(cutoff) = cutoff else {
        return Ok(false);
    };
    auth.sessions.set_user_pwd_epoch(actor.uid, cutoff);
    Ok(auth.sessions.authenticate_cookie(headers, prefix).as_ref() == Some(actor))
}

/// Port of `app/main.py:api_admin_set_password` (`POST /api/users/{user_id}/password`).
async fn admin_set_password(
    State(state): State<UsersState>,
    Extension(actor): Extension<Principal>,
    base_path: Option<Extension<RequestBasePath>>,
    peer: Peer,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    bytes: Bytes,
) -> Response {
    let mut errs = Errors::new();
    let user_id = path_int(&raw_id, "user_id", &mut errs);
    let body = match read_model(&headers, &bytes, &mut errs) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let new_password = body
        .as_ref()
        .and_then(|d| Model::new(d).str("new_password", &mut errs));
    let (Some(user_id), Some(new_password), true) = (user_id, new_password, errs.is_empty()) else {
        return errs.into_response();
    };
    let Some(user_id) = user_id.small else {
        return internal_server_error();
    };
    let Ok(target_role) = target_role(&state.store, user_id) else {
        return internal_server_error();
    };
    let Some(role) = target_role else {
        return t_err(&headers, StatusCode::NOT_FOUND, "api.user_not_found");
    };
    let admin_key = !is_signed_in_user(Some(&actor));
    if role == "owner" && admin_key {
        return t_err(
            &headers,
            StatusCode::FORBIDDEN,
            "api.sign_dashboard_set_owner_s",
        );
    }
    if new_password.chars().count() < 10 {
        return t_err(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.password_must_least_10_characters",
        );
    }
    let owner_confirmed = role == "owner";
    if owner_confirmed
        && let Err(resp) = confirm_owner(
            &state,
            &headers,
            peer,
            Some(&actor),
            body.as_ref(),
            ACTION_SET_OWNER_PASSWORD,
            user_id,
        )
        .await
    {
        return resp;
    }
    let Ok(Ok(hashed)) = tokio::task::spawn_blocking(move || hash_password(&new_password)).await
    else {
        return internal_server_error();
    };
    let prefix = base_path.map(|Extension(p)| p.0).unwrap_or_default();
    let result = state.store.with_connection_mut(|conn| -> rusqlite::Result<AccountResult> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if actor.method == AuthMethod::Session
            && !session_holds(&tx, &state.auth, &actor, &headers, &prefix)?
        {
            return Ok(Err((StatusCode::UNAUTHORIZED, "api.not_authenticated")));
        }
        let changed_at = now_unix_f64();
        let changed = tx.execute(
            "UPDATE users SET password=?1, password_changed_at=?2 WHERE id=?3 AND (?4 OR role!='owner')",
            rusqlite::params![hashed, changed_at, user_id, owner_confirmed],
        )?;
        if changed == 0 {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)",
                [user_id],
                |r| r.get(0),
            )?;
            // The account became an owner after the role was read.
            return Ok(Err(match (exists, admin_key) {
                (true, true) => (StatusCode::FORBIDDEN, "api.sign_dashboard_set_owner_s"),
                (true, false) => (StatusCode::FORBIDDEN, CONFIRM_PROMPT),
                (false, _) => (StatusCode::NOT_FOUND, "api.user_not_found"),
            }));
        }
        state.auth.sessions.set_user_pwd_epoch(user_id, changed_at);
        tx.commit()?;
        Ok(Ok("password_set"))
    });
    match result {
        Ok(Ok(status)) => Json(json!({"status":status})).into_response(),
        Ok(Err((_, CONFIRM_PROMPT))) => step_up_required(&headers),
        Ok(Err((status, key))) => refused(&headers, status, key),
        Err(_) => internal_server_error(),
    }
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
