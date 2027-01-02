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
        "outside":s.outside, "removable":s.removable
    }))
    .into_response())
}

struct StepUpInput {
    ip: String,
    password: String,
    wrong_msg: String,
    api_key_msg: String,
}

async fn parse_step_up(
    auth: &AuthState,
    req: Request,
    prompt: &str,
) -> Result<StepUpInput, Response> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|v| v.0);
    let msgs = request_messages(req.headers());
    let ip = client_ip(req.headers(), peer, auth.trusted_proxy).unwrap_or_else(|| "unknown".into());
    let required = || {
        failure(
            StatusCode::FORBIDDEN,
            json!({"error":"step_up_required","message":prompt}),
        )
    };
    let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| required())?;
    let body = serde_json::from_slice::<Value>(&bytes).map_err(|_| required())?;
    let Some(password) = body["step_up_password"].as_str().filter(|p| !p.is_empty()) else {
        return Err(required());
    };
    Ok(StepUpInput {
        ip,
        password: password.to_owned(),
        wrong_msg: msgs.t("api.password_not_correct", &Value::Null),
        api_key_msg: msgs.t("api.needs_owner_s_password_cannot", &Value::Null),
    })
}

async fn verify_step_up(
    auth: &AuthState,
    user: &Principal,
    input: StepUpInput,
    action: &str,
) -> Result<(), Response> {
    let denied = |error: &str, message: &str| {
        failure(
            StatusCode::FORBIDDEN,
            json!({"error":error,"message":message}),
        )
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
        return Err(denied("step_up_api_key", &input.api_key_msg));
    }
    let bucket = format!("step-up:{}", user.username);
    if let Err(wait) = auth.rate_limiter.reserve_attempt(&input.ip, &bucket) {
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
    let password = input.password;
    let verified =
        tokio::task::spawn_blocking(move || hash.is_some_and(|h| verify_password(&password, &h)))
            .await
            .map_err(|_| unavailable())?;
    if !verified {
        audit("failed", "wrong password")?;
        return Err(denied("step_up_failed", &input.wrong_msg));
    }
    auth.rate_limiter.clear(&input.ip, &bucket);
    audit("confirmed", "")
}

async fn reveal(
    State(auth): State<Arc<AuthState>>,
    Extension(user): Extension<Principal>,
    req: Request,
) -> Answer {
    let input = parse_step_up(
        &auth,
        req,
        "The key decrypts every credential CashPilotClub stores. Enter your password to show it.",
    )
    .await?;
    // Run verification and the reveal audit in one detached task so an early
    // disconnect after a valid or invalid password never leaves half the audit.
    crate::detached::spawn(async move {
        verify_step_up(&auth, &user, input, "reveal-encryption-key").await?;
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
    })
    .await
    .map_err(|_| unavailable())?
}

async fn remove(
    State(auth): State<Arc<AuthState>>,
    Extension(user): Extension<Principal>,
    req: Request,
) -> Answer {
    let key = auth.store.resolved_key().ok_or_else(unavailable)?;
    if !encryption_key_status(key).removable {
        return Err(conflict());
    }
    let input = parse_step_up(
        &auth,
        req,
        "After this, the data folder alone can no longer decrypt your credentials. Enter your password to delete the copy.",
    )
    .await?;
    // Run verification, the second file check, key deletion, and both audit
    // rows in one detached task so an early disconnect cannot abort deletion.
    crate::detached::spawn(async move {
        verify_step_up(&auth, &user, input, "remove-key-copy").await?;
        let key = auth.store.resolved_key().ok_or_else(unavailable)?;
        // Password verification can take hundreds of milliseconds. Re-read both files.
        if !encryption_key_status(key).removable {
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
    })
    .await
    .map_err(|_| unavailable())?
}

fn secret_keys_for(slug: &str) -> Vec<String> {
    load_catalog()
        .get(slug)
        .and_then(|s| s.data()["docker"]["env"].as_array())
        .into_iter()
        .flatten()
        .filter(|v| v["secret"] == true)
        .filter_map(|v| v["key"].as_str())
        .filter(|k| !k.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn covered(slug: &str) -> bool {
    !slug.starts_with("custom-")
        && load_catalog().get(slug).is_some_and(|s| {
            s.data()["docker"]["secrets_in_file"] != false && !secret_keys_for(slug).is_empty()
        })
}

/// Whether the worker would move this container's credential into a file.
/// Uses `shape.secrets_in_config` when reported by the worker; for an older worker
/// that sends only variable names, counts the container when it has one of the secret keys.
fn secret_in_config(shape: &Value, slug: &str) -> bool {
    if let Some(said) = shape.get("secrets_in_config").and_then(Value::as_bool) {
        return said;
    }
    let keys = secret_keys_for(slug);
    shape["env_keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|k| keys.iter().any(|secret| secret == k))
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
                } else if secret_in_config(&c["shape"], slug) {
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
        let source = info["earner_secrets_source"]
            .as_str()
            .filter(|v| matches!(*v, "setting" | "default"));
        let can_switch = kind == "docker"
            && info["features"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|f| f.as_str() == Some("earner_secrets_switch"))
            });
        result.push(json!({
            "worker_id": w.id,
            "worker": w.name,
            "kind": kind,
            "mode": mode,
            "status": w.status,
            "source": source,
            "can_switch": can_switch,
            "in_file": known.then_some(file),
            "in_config": known.then_some(config),
        }));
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
