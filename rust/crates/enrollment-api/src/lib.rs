//! In-memory public enrollment metadata for synthetic scenarios only.
#![forbid(unsafe_code)]

pub mod cleartext;
pub mod command;
pub mod model;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, State, rejection::JsonRejection},
    http::{StatusCode, Uri, request::Parts},
    routing::get,
};
use chrono::{DateTime, Utc};
use model::{MAX_LIVE, Mode, Record, Worker, key_status, valid_name};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;

fn error(status: StatusCode, detail: &str) -> Error {
    (status, Json(json!({"detail":detail})))
}

fn unsupported() -> Error {
    error(
        StatusCode::NOT_IMPLEMENTED,
        "Only synthetic enrollment metadata is supported.",
    )
}

fn invalid() -> Error {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "Invalid enrollment metadata.",
    )
}

fn missing() -> Error {
    error(StatusCode::NOT_FOUND, "Enrollment token not found.")
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Observations {
    configured: bool,
    from_env: bool,
    metadata_only: bool,
    audit_ok: Option<bool>,
    now: Option<i64>,
    records: Vec<Record>,
    workers: Vec<Worker>,
}

// Run the owner check before extracting path parameters or reading a body.
impl<S: Send + Sync> FromRequestParts<S> for Observations {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        let role = parts.extensions.get::<Caller>().map(|c| c.role.as_str());
        let denied = match role {
            None => return Err(error(StatusCode::UNAUTHORIZED, "Not authenticated")),
            Some("reader") => Some("Read-only token"),
            Some("fleet") => Some("The fleet key only enrolls workers"),
            Some("owner") => None,
            _ => Some("Owner access required"),
        };
        if let Some(message) = denied {
            return Err(error(StatusCode::FORBIDDEN, message));
        }
        match parts.extensions.remove::<Fixture>() {
            None | Some(Fixture(Value::Null)) => Ok(Self::default()),
            Some(Fixture(value)) => serde_json::from_value(value).map_err(|_| invalid()),
        }
    }
}

type Records = BTreeMap<i64, Record>;

#[derive(Clone, Default)]
struct Store(Arc<Mutex<Option<Records>>>);

impl Store {
    // Seed once. Cap checks, ID selection, insertion and revocation share a single lock.
    fn with_records(
        &self,
        f: Observations,
        op: impl FnOnce(&mut Records, i64, &[Worker]) -> Reply,
    ) -> Reply {
        let now = f
            .now
            .filter(|&t| DateTime::<Utc>::from_timestamp(t, 0).is_some())
            .ok_or_else(invalid)?;
        let mut store = self
            .0
            .lock()
            .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Metadata unavailable."))?;
        if let Some(records) = store.as_mut() {
            return op(records, now, &f.workers);
        }
        let mut records = Records::new();
        for record in f.records {
            if !record.valid() || records.insert(record.id, record).is_some() {
                return Err(invalid());
            }
        }
        op(store.insert(records), now, &f.workers)
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/fleet/api-key", get(status).head(unsupported_method))
        .route(
            "/api/fleet/enrollment-tokens",
            get(list).post(create).head(unsupported_method),
        )
        .route(
            "/api/fleet/enrollment-tokens/{token_id}",
            get(detail).delete(revoke).head(unsupported_method),
        )
        .with_state(Store::default())
}

async fn unsupported_method() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn status(f: Observations) -> Json<Value> {
    Json(key_status(f.configured, f.from_env))
}

async fn list(f: Observations, State(store): State<Store>) -> Reply {
    store.with_records(f, |records, now, _| {
        Ok(Json(Value::Array(
            records
                .values()
                .rev()
                .take(50)
                .map(|r| r.view(now))
                .collect(),
        )))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    #[serde(default = "announce")]
    upgrade_mode: String,
    #[serde(default)]
    ui_url: String,
    #[serde(default)]
    address: String,
}

fn announce() -> String {
    "announce".into()
}

async fn create(
    f: Observations,
    State(store): State<Store>,
    body: Result<Json<Create>, JsonRejection>,
) -> Reply {
    if !f.configured {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume",
        ));
    }
    if !f.metadata_only {
        return Err(unsupported());
    }
    let Json(body) = body.map_err(|_| invalid())?;
    if !body.ui_url.is_empty() || !body.address.is_empty() {
        return Err(invalid());
    }
    let mode = match body.upgrade_mode.as_str() {
        "announce" => Mode::Announce,
        "managed" => Mode::Managed,
        _ => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "The update mode must be announce or managed.",
            ));
        }
    };
    let name = body.name.trim();
    if !valid_name(name) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":{
                "field":"name", "message":"Use 1 to 64 Latin letters (A–Z), digits, dots, hyphens or underscores for the name."
            }})),
        ));
    }
    let audit_ok = f.audit_ok.ok_or_else(unsupported)?;
    store.with_records(f, |records, now, _| {
        let live = records.values().filter(|r| r.state(now) == "live");
        if live.take(MAX_LIVE).count() == MAX_LIVE {
            let message = format!(
                "There are already {MAX_LIVE} unused enrollment tokens. Revoke one or wait for one to expire."
            );
            return Err(error(StatusCode::CONFLICT, &message));
        }
        let id = records.keys().next_back().copied().unwrap_or(0).checked_add(1).ok_or_else(invalid)?;
        let mut record = Record::new(id, name.to_owned(), mode, now).ok_or_else(invalid)?;
        record.revoked = !audit_ok;
        let row = records.entry(id).or_insert(record);
        if !audit_ok {
            return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"));
        }
        Ok(Json(row.view(now)))
    })
}

fn probe_requested(query: &str) -> Result<bool, Error> {
    let value = form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "probe")
        .last();
    match value.map(|(_, v)| v.to_ascii_lowercase()).as_deref() {
        None | Some("0" | "off" | "f" | "false" | "n" | "no") => Ok(false),
        Some("1" | "on" | "t" | "true" | "y" | "yes") => Ok(true),
        _ => Err(invalid()),
    }
}

async fn detail(
    f: Observations,
    State(store): State<Store>,
    Path(id): Path<String>,
    uri: Uri,
) -> Reply {
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    let probe = probe_requested(uri.query().unwrap_or_default())?;
    store.with_records(f, |records, now, workers| {
        let row = records.get(&id).ok_or_else(missing)?;
        let mut view = row.view(now);
        view["worker"] = match workers.iter().find(|w| Some(w.client_id) == row.client_id) {
            Some(w) if w.id > 0 => w.view(now, probe).ok_or_else(unsupported)?,
            Some(_) => return Err(invalid()),
            None => Value::Null,
        };
        Ok(Json(view))
    })
}

async fn revoke(f: Observations, State(store): State<Store>, Path(id): Path<String>) -> Reply {
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    store.with_records(f, |records, _, _| {
        let row = records.get_mut(&id).ok_or_else(missing)?;
        if row.used_at.is_some() || row.revoked {
            return Err(error(
                StatusCode::CONFLICT,
                "This token has already been used or revoked. To undo an enrollment, remove the server on the fleet page.",
            ));
        }
        row.revoked = true;
        Ok(Json(json!({"status":"revoked"})))
    })
}

/// Optional audit hook invoked by 4.0 enrollment routes (`action`, `subject`).
/// Returning `Err(_)` causes `create_v4` to fail closed and revoke the minted token.
pub type AuditHook = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

/// Configuration for the 4.0 Add-a-box enrollment command builder.
#[derive(Clone, Default)]
pub struct EnrollmentConfig {
    /// Server `CASHPILOT_BASE_URL` used when the caller omits `ui_url`.
    pub base_url: Option<String>,
    /// Running server version for `docker-compose.worker.yml` git ref (`vX.Y.Z` or `main`).
    pub running_version: Option<String>,
    /// Whether the fleet key is configured (tokens cannot be claimed without it).
    pub fleet_key_configured: bool,
    /// Audit callback (fail-closed on create and revoke).
    pub audit: Option<AuditHook>,
}

impl std::fmt::Debug for EnrollmentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollmentConfig")
            .field("base_url", &self.base_url.as_ref().map(|_| "<configured>"))
            .field("running_version", &self.running_version)
            .field("fleet_key_configured", &self.fleet_key_configured)
            .field("audit", &self.audit.as_ref().map(|_| "<hook>"))
            .finish()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateV4 {
    name: String,
    #[serde(default = "announce")]
    upgrade_mode: String,
    #[serde(default)]
    ui_url: String,
    address: String,
    #[serde(default)]
    hostname: String,
}

#[derive(Clone)]
struct V4State {
    config: EnrollmentConfig,
    records: Arc<Mutex<BTreeMap<i64, (Record, String)>>>,
}

/// 4.0 enrollment routes that mint one-time tokens and build the Add-a-box command.
///
/// Mounted under `/api/v4/fleet/enrollment-tokens` so mounting alongside the synthetic
/// compat `routes()` cannot panic. Part 3 wires the store-backed 4.0 routes directly at
/// `/api/fleet/enrollment-tokens` in `apps/server`.
/// Uses `EnrollmentConfig::base_url` (`CASHPILOT_BASE_URL`) when `ui_url` is omitted.
///
/// Not for a live listener yet: nothing mounts this router, and nothing may until the durable
/// SQLite worker move, the worker-bound move acknowledgment and the store-backed token
/// lifecycle land. Until then it serves tests and the staged rollout only.
pub fn routes_v4(config: EnrollmentConfig) -> Router {
    let state = V4State {
        config,
        records: Arc::new(Mutex::new(BTreeMap::new())),
    };
    Router::new()
        .route(
            "/api/v4/fleet/enrollment-tokens",
            get(list_v4).post(create_v4).head(unsupported_method),
        )
        .route(
            "/api/v4/fleet/enrollment-tokens/{token_id}",
            delete_v4_route(),
        )
        .with_state(state)
}

fn delete_v4_route() -> axum::routing::MethodRouter<V4State> {
    axum::routing::delete(revoke_v4).head(unsupported_method)
}

fn field_error(field: &str) -> Error {
    let message = match field {
        "name" => {
            "Use 1 to 64 Latin letters (A–Z), digits, dots, hyphens or underscores for the name."
        }
        "ui_url" => {
            "Enter a valid http(s) dashboard URL reachable from the new box (never localhost, and plain http only on private/LAN/Tailscale addresses)."
        }
        "address" => {
            "Enter the new box's private IPv4 address (10.x, 172.16-31.x, 192.168.x, or 100.64-127.x)."
        }
        "hostname" => "Enter a private hostname or leave blank to use the IP address.",
        _ => "Invalid enrollment field.",
    };
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"detail": {"field": field, "message": message}})),
    )
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

async fn list_v4(caller: Observations, State(state): State<V4State>) -> Reply {
    let now = caller.now.unwrap_or_else(unix_now);
    let guard = state
        .records
        .lock()
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Metadata unavailable."))?;
    Ok(Json(Value::Array(
        guard
            .values()
            .rev()
            .take(50)
            .map(|(r, _hash)| r.view(now))
            .collect(),
    )))
}

async fn create_v4(
    caller: Observations,
    State(state): State<V4State>,
    body: Result<Json<CreateV4>, JsonRejection>,
) -> Reply {
    if !state.config.fleet_key_configured {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume",
        ));
    }
    let Json(body) = body.map_err(|_| invalid())?;
    let mode = match body.upgrade_mode.as_str() {
        "announce" => Mode::Announce,
        "managed" => Mode::Managed,
        _ => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "The update mode must be announce or managed.",
            ));
        }
    };
    let name = command::check_name(&body.name).map_err(|e| field_error(e.field))?;
    let from_base_url = body.ui_url.trim().is_empty();
    let raw_ui_url = if from_base_url {
        state.config.base_url.as_deref().unwrap_or("")
    } else {
        &body.ui_url
    };
    let ui_url = command::check_ui_url(raw_ui_url).map_err(|e| {
        if from_base_url {
            error(
                StatusCode::BAD_REQUEST,
                "CASHPILOT_BASE_URL is not a valid dashboard URL reachable from the new box; fix CASHPILOT_BASE_URL or pass ui_url explicitly.",
            )
        } else {
            field_error(e.field)
        }
    })?;
    let bind_ip = command::check_bind_ip(&body.address).map_err(|e| field_error(e.field))?;
    let worker_host =
        command::check_worker_host(&body.hostname, &bind_ip).map_err(|e| field_error(e.field))?;
    let git_ref = command::compose_ref(state.config.running_version.as_deref());
    let token = command::new_token().map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Token generation failed.",
        )
    })?;
    let hash = command::token_hash(&token);
    let cmd = command::build_command(&command::CommandSpec {
        token: &token,
        name: &name,
        ui_url: &ui_url,
        bind_ip: &bind_ip,
        worker_host: &worker_host,
        managed: matches!(mode, Mode::Managed),
        git_ref: &git_ref,
    })
    .map_err(|e| field_error(e.field))?;

    let now = caller.now.unwrap_or_else(unix_now);
    let mut guard = state
        .records
        .lock()
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Metadata unavailable."))?;
    let live = guard.values().filter(|(r, _)| r.state(now) == "live");
    if live.take(MAX_LIVE).count() == MAX_LIVE {
        let message = format!(
            "There are already {MAX_LIVE} unused enrollment tokens. Revoke one or wait for one to expire."
        );
        return Err(error(StatusCode::CONFLICT, &message));
    }
    let id = guard
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(invalid)?;
    let record = Record::new(id, name.clone(), mode, now).ok_or_else(invalid)?;
    let mut view = record.view(now);
    guard.insert(id, (record, hash));
    // Fail-closed audit matching 3.x: if the audit row fails, revoke/remove the token
    // immediately and never hand out the plaintext token.
    let audit_ok = caller.audit_ok != Some(false)
        && state
            .config
            .audit
            .as_ref()
            .is_none_or(|hook| hook("enrollment_token_created", &name).is_ok());
    if !audit_ok {
        guard.remove(&id);
        return Err(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not write the audit log entry; enrollment token was not issued.",
        ));
    }
    view["token"] = json!(token);
    view["command"] = json!(cmd);
    Ok(Json(view))
}

async fn revoke_v4(
    caller: Observations,
    State(state): State<V4State>,
    Path(id): Path<String>,
) -> Reply {
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    let mut guard = state
        .records
        .lock()
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Metadata unavailable."))?;
    let (row, _) = guard.get_mut(&id).ok_or_else(missing)?;
    if row.used_at.is_some() || row.revoked {
        return Err(error(
            StatusCode::CONFLICT,
            "This token has already been used or revoked. To undo an enrollment, remove the server on the fleet page.",
        ));
    }
    let audit_ok = caller.audit_ok != Some(false)
        && state
            .config
            .audit
            .as_ref()
            .is_none_or(|hook| hook("enrollment_token_revoked", &row.name).is_ok());
    if !audit_ok {
        return Err(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not write the audit log entry; enrollment token was not revoked.",
        ));
    }
    row.revoked = true;
    Ok(Json(json!({"status": "revoked"})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_config_debug_redacts_base_url() {
        let user = ["op", "user"].join("-");
        let pass = ["derived", "cred", "marker"].join("-");
        let url = format!("https://{user}:{pass}@cp.example.invalid:8443/ui?k={pass}");
        let cfg = EnrollmentConfig {
            base_url: Some(url),
            running_version: Some("4.0.0".into()),
            fleet_key_configured: true,
            audit: None,
        };
        let rendered = format!("{cfg:?}");
        assert!(rendered.contains("<configured>"), "{rendered}");
        assert!(
            !rendered.contains(&pass),
            "leaked URL query/userinfo: {rendered}"
        );
        assert!(
            !rendered.contains("cp.example.invalid"),
            "leaked raw URL: {rendered}"
        );
    }
}
