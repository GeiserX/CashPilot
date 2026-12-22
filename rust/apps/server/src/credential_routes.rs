//! Credential storage metadata and audited owner step-up (routers/credential_storage.py).
use crate::{live_routes::load_catalog, net_earnings_routes::add_audit_event};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_server_auth::{
    AuthMethod, AuthState, Principal, client_ip, request_messages, verify_password,
};
use cashpilot_store_server::{
    DataKeyCopy, FernetError, encryption_key_status, remove_data_folder_key,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc};

const TARGET: &str = "credential encryption key";
const ONLY_COPY: &str = "The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted.";
type Answer = Result<Response, Response>;

fn failure(code: StatusCode, detail: Value) -> Response {
    (code, Json(json!({"detail":detail}))).into_response()
}
fn unavailable() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
fn conflict() -> Response {
    failure(StatusCode::CONFLICT, json!(ONLY_COPY))
}

async fn status(State(auth): State<Arc<AuthState>>) -> Answer {
    let resolved = auth.store.resolved_key().ok_or_else(unavailable)?;
    let s = encryption_key_status(resolved);
    let copy = match s.data_copy {
        DataKeyCopy::Same => "same",
        DataKeyCopy::Different => "different",
        DataKeyCopy::Unreadable => "unreadable",
        DataKeyCopy::None => "none",
    };
    Ok(Json(json!({
        "source":s.source.as_str(), "file":s.file, "file_inside":s.file_inside,
        "data_file":s.data_file, "data_copy":copy, "env_same":s.env_same,
        "outside":s.outside, "removable":s.removable && s.data_copy==DataKeyCopy::Same
    }))
    .into_response())
}

async fn confirm(
    auth: &Arc<AuthState>,
    user: &Principal,
    req: Request,
    action: &str,
    prompt: &str,
) -> Result<(), Response> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|v| v.0);
    let msgs = request_messages(req.headers());
    let ip = client_ip(req.headers(), peer, auth.trusted_proxy).unwrap_or_else(|| "unknown".into());
    let denied = |error: &str, message: &str| {
        failure(
            StatusCode::FORBIDDEN,
            json!({"error":error,"message":message}),
        )
    };
    let required = || denied("step_up_required", prompt);
    let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| required())?;
    let body = serde_json::from_slice::<Value>(&bytes).map_err(|_| required())?;
    let Some(password) = body["step_up_password"].as_str().filter(|p| !p.is_empty()) else {
        return Err(required());
    };
    let audit = |outcome: &str, detail: &str| {
        add_audit_event(
            &auth.store,
            action,
            TARGET,
            outcome,
            Some(user),
            None,
            detail,
        )
        .map_err(|_| unavailable())
    };
    if user.method == AuthMethod::Bearer || user.uid == 0 {
        audit("refused", "an API key cannot confirm with a password")?;
        return Err(denied(
            "step_up_api_key",
            &msgs.t("api.needs_owner_s_password_cannot", &Value::Null),
        ));
    }
    let bucket = format!("step-up:{}", user.username);
    if let Err(wait) = auth.rate_limiter.reserve_attempt(&ip, &bucket) {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, wait.to_string())],
            Json(json!({"detail":"Too many login attempts. Try again in a few minutes."})),
        )
            .into_response());
    }
    let hash: Option<String> = auth
        .store
        .with_connection(|db| {
            db.query_row("SELECT password FROM users WHERE id=?", [user.uid], |r| {
                r.get(0)
            })
            .optional()
        })
        .map_err(|_| unavailable())?;
    let password = password.to_owned();
    let auth_bg = auth.clone();
    let user_bg = user.clone();
    let action_bg = action.to_owned();
    let ip_bg = ip.clone();
    let bucket_bg = bucket.clone();
    let wrong_msg = msgs.t("api.password_not_correct", &Value::Null);
    crate::detached::spawn(async move {
        let verified = tokio::task::spawn_blocking(move || {
            hash.is_some_and(|h| verify_password(&password, &h))
        })
        .await
        .map_err(|_| unavailable())?;
        if !verified {
            add_audit_event(
                &auth_bg.store,
                &action_bg,
                TARGET,
                "failed",
                Some(&user_bg),
                None,
                "wrong password",
            )
            .map_err(|_| unavailable())?;
            return Err(failure(
                StatusCode::FORBIDDEN,
                json!({"error":"step_up_failed","message":wrong_msg}),
            ));
        }
        auth_bg.rate_limiter.clear(&ip_bg, &bucket_bg);
        add_audit_event(
            &auth_bg.store,
            &action_bg,
            TARGET,
            "confirmed",
            Some(&user_bg),
            None,
            "",
        )
        .map_err(|_| unavailable())
    })
    .await
    .map_err(|_| unavailable())?
}

async fn reveal(
    State(auth): State<Arc<AuthState>>,
    Extension(user): Extension<Principal>,
    req: Request,
) -> Answer {
    confirm(
        &auth,
        &user,
        req,
        "reveal-encryption-key",
        "The key decrypts every credential CashPilotClub stores. Enter your password to show it.",
    )
    .await?;
    add_audit_event(
        &auth.store,
        "encryption_key_reveal",
        TARGET,
        "revealed",
        Some(&user),
        None,
        "",
    )
    .map_err(|_| unavailable())?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"key":auth.store.fernet().as_base64()})),
    )
        .into_response())
}

async fn remove(
    State(auth): State<Arc<AuthState>>,
    Extension(user): Extension<Principal>,
    req: Request,
) -> Answer {
    let key = auth.store.resolved_key().ok_or_else(unavailable)?;
    let can_remove = || {
        let s = encryption_key_status(key);
        s.data_copy == DataKeyCopy::Same && s.removable
    };
    if !can_remove() {
        return Err(conflict());
    }
    confirm(&auth, &user, req, "remove-key-copy",
        "After this, the data folder alone can no longer decrypt your credentials. Enter your password to delete the copy.",
    ).await?;
    // Password verification can take hundreds of milliseconds. Re-read both files.
    if !can_remove() {
        return Err(conflict());
    }
    remove_data_folder_key(key).map_err(|e| match e {
        FernetError::KeyNotRemovable => conflict(),
        FernetError::KeyRemoveFailed { reason } => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!(format!("Could not delete the key file: {reason}")),
        ),
        _ => unavailable(),
    })?;
    add_audit_event(
        &auth.store,
        "encryption_key_copy_removed",
        TARGET,
        "deleted",
        Some(&user),
        None,
        "",
    )
    .map_err(|_| unavailable())?;
    status(State(auth)).await
}

fn covered(slug: &str) -> bool {
    !slug.starts_with("custom-")
        && load_catalog().get(slug).is_some_and(|s| {
            let docker = &s.data()["docker"];
            docker["secrets_in_file"] != false
                && docker["env"].as_array().is_some_and(|fields| {
                    fields.iter().any(|v| {
                        v["secret"] == true && v["key"].as_str().is_some_and(|k| !k.is_empty())
                    })
                })
        })
}
async fn earners(State(auth): State<Arc<AuthState>>) -> Answer {
    let mut rows = auth.store.list_workers().map_err(|_| unavailable())?;
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let mut result = vec![];
    for w in rows {
        // 3.x discards both fields of this worker on a JSON syntax error.
        let decode = |text: &str, empty: Value| {
            if text.is_empty() {
                Ok(empty)
            } else {
                serde_json::from_str::<Value>(text)
            }
        };
        let (info, containers) = match (
            decode(&w.system_info_json, json!({})),
            decode(&w.containers_json, json!([])),
        ) {
            (Ok(info), Ok(containers)) => (info, containers),
            _ => (json!({}), json!([])),
        };
        let mut known = containers.as_array().is_some_and(Vec::is_empty) || containers.is_null();
        let (mut file, mut config) = (0, 0);
        for c in containers.as_array().into_iter().flatten() {
            if !c["shape"].is_object() {
                continue;
            }
            known = true;
            let slug = c["slug"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(c["service"].as_str())
                .unwrap_or_default();
            if covered(slug) {
                if c["shape"]["secrets_file"] == true {
                    file += 1
                } else {
                    config += 1
                }
            }
        }
        let kind = if info["device_type"] == "android"
            || info["os"]
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"))
        {
            "android"
        } else if info["device_type"] == "desktop" {
            "desktop"
        } else {
            "docker"
        };
        let mode = info["earner_secrets"]
            .as_str()
            .filter(|v| matches!(*v, "file" | "env" | "unavailable"));
        result.push(json!({"worker_id":w.id,"worker":w.name,"kind":kind,"mode":mode,"status":w.status,"in_file":known.then_some(file),"in_config":known.then_some(config)}));
    }
    Ok(Json(result).into_response())
}
pub fn routes(auth: Arc<AuthState>) -> Router {
    Router::new()
        .route("/api/settings/encryption-key", get(status))
        .route("/api/settings/encryption-key/reveal", post(reveal))
        .route(
            "/api/settings/encryption-key/remove-data-copy",
            post(remove),
        )
        .route("/api/settings/earner-secrets", get(earners))
        .with_state(auth)
}
