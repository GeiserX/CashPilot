//! Live `ServerStore`-backed device identities and restore-upload routes.
//!
//! - `GET /api/identities` (`app/main.py:17902`)
//! - `POST /api/identities` (`app/main.py:17919`)
//! - `POST /api/identities/export` (`app/main.py:17966`)
//! - `POST /api/identities/{identity_id}/reveal` (`app/main.py:18015`)
//! - `DELETE /api/identities/{identity_id}` (`app/main.py:18094`)
//! - `GET /api/identities/reuse/{slug}` (`app/main.py:18237`)
//! - `POST /api/restore/upload` (`app/main.py:18539`)
//!
//! Every database read propagates its error as 3.x's 500: a failed read never
//! counts as an empty ledger.
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    pin::Pin,
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::Engine;
use cashpilot_server_auth::{AuthState, GuardDeferred, Principal, client_ip, verify_password};
use cashpilot_store_server::{ServerStore, WorkerRow};
use chrono::{DateTime, Utc};
use hyper::body::Body as _;
use ring::{
    digest::{Context as DigestContext, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    custom_services_routes::load_custom_service,
    live_routes,
    net_earnings_routes::add_audit_event,
    restore_uploads::RESTORE_HEADER_MAX,
    s6a_support::{
        Tr, detail, heartbeat_partial, internal_error, is_android, is_desktop, list_workers,
        or_500, query_int, query_last, runs_on, sqlite_time, system_info, worker_apps,
        worker_features, worker_label,
    },
};

/// `database.NODE_IDENTITY_MAX_COPY`.
const NODE_IDENTITY_MAX_COPY: i64 = 32;
/// `database.IDENTITY_VALUE_MAX`.
const IDENTITY_VALUE_MAX: usize = 256;
/// `database.PENDING_IDENTITY_SECONDS`.
const PENDING_IDENTITY_SECONDS: i64 = 6 * 3600;
/// `database.PENDING_COPY_PREFIX`.
const PENDING_COPY_PREFIX: &str = "u";
/// `step_up.ACTION_EXPORT_IDENTITIES`.
const ACTION_EXPORT_IDENTITIES: &str = "export-device-ids";
/// `constants.UNDEPLOYABLE_STATUSES`.
const UNDEPLOYABLE_STATUSES: [&str; 3] = ["broken", "dead", "dropped"];

#[derive(Clone)]
struct IdentitiesState {
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
    uploads: Arc<crate::restore_uploads::RestoreUploads>,
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn sql_now(fixed_now: Option<DateTime<Utc>>) -> String {
    now_utc(fixed_now).format("%Y-%m-%d %H:%M:%S").to_string()
}

/// `catalog.identity_keys(svc)`: per-device or identifier keys, never a secret one.
pub(crate) fn catalog_identity_keys(svc: &Value) -> Vec<(String, String)> {
    let env: Vec<&Value> = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|v| v.is_object()).collect())
        .unwrap_or_default();
    let secrets: BTreeSet<String> = env
        .iter()
        .filter(|v| crate::s6a_support::truthy(v.get("secret")))
        .map(|v| crate::s6a_support::py_str(v.get("key")))
        .collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for v in env {
        let key = crate::s6a_support::py_str(v.get("key"));
        if secrets.contains(&key) {
            continue;
        }
        let is_id = v.get("per_device") == Some(&Value::Bool(true))
            || v.get("identifier") == Some(&Value::Bool(true));
        if is_id && !key.is_empty() {
            let label = crate::s6a_support::py_str(v.get("label"));
            let label = if label.is_empty() { key.clone() } else { label };
            if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = label;
            } else {
                out.push((key, label));
            }
        }
    }
    out
}

fn is_manual_label(label: &str) -> bool {
    // `[A-Za-z0-9][A-Za-z0-9 _.:-]{0,63}`
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && label.chars().count() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || " _.:-".contains(c))
}

fn is_manual_value(value: &str) -> bool {
    // `[A-Za-z0-9][A-Za-z0-9_.:@+=/-]*`
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || "_.:@+=/-".contains(c))
}

/// `database.manual_identity_error(label, value)`.
fn manual_identity_error(tr: Tr, label: &str, value: &str) -> Option<String> {
    if !is_manual_label(label) {
        return Some(tr.s("api.field_name_must_1_64"));
    }
    if value.chars().count() > IDENTITY_VALUE_MAX || !is_manual_value(value) {
        return Some(tr.t(
            "api.id_must_one_word_up",
            json!({ "identity_value_max": IDENTITY_VALUE_MAX }),
        ));
    }
    None
}

/// `notify.mask_device_id`: the last four characters, only past eight.
pub(crate) fn mask_device_id(value: &str) -> String {
    let v = value.trim();
    let chars: Vec<char> = v.chars().collect();
    if chars.len() > 8 {
        format!("...{}", chars[chars.len() - 4..].iter().collect::<String>())
    } else {
        "...".to_owned()
    }
}

/// `database.pending_copy_number(instance)`.
fn pending_copy_number(instance: &str) -> Option<i64> {
    let rest = instance.strip_prefix(PENDING_COPY_PREFIX)?;
    let n = rest.split('.').next().unwrap_or("");
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .then(|| n.parse::<i64>().ok())
        .flatten()
}

#[derive(Clone, Debug)]
struct IdentityRow {
    id: i64,
    slug: String,
    worker_id: i64,
    instance: String,
    kind: Option<String>,
    name: String,
    value: String,
    source: Option<String>,
    status: Option<String>,
    first_seen: Option<String>,
    last_seen: Option<String>,
    retired_at: Option<String>,
}

impl IdentityRow {
    fn kind(&self) -> &str {
        self.kind.as_deref().unwrap_or("")
    }
    fn source(&self) -> &str {
        self.source.as_deref().unwrap_or("")
    }
    fn status(&self) -> &str {
        self.status.as_deref().unwrap_or("")
    }
    /// `(julianday('now') - julianday(last_seen)) * 86400`, 0 when unknown.
    fn age(&self, now: DateTime<Utc>) -> i64 {
        sqlite_time(self.last_seen.as_deref()).map_or(0, |seen| (now - seen).num_seconds())
    }
}

/// `database.list_identities()`: every row, in 3.x's order, value decrypted
/// (`""` when it cannot be).
fn load_identities(store: &ServerStore) -> Result<Vec<IdentityRow>, rusqlite::Error> {
    let raw = store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, slug, worker_id, COALESCE(instance, ''), kind, name, value_encrypted, \
             source, status, first_seen, last_seen, retired_at FROM device_identities \
             ORDER BY status, slug, worker_id, instance, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                IdentityRow {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    worker_id: r.get(2)?,
                    instance: r.get(3)?,
                    kind: r.get(4)?,
                    name: r.get(5)?,
                    value: String::new(),
                    source: r.get(7)?,
                    status: r.get(8)?,
                    first_seen: r.get(9)?,
                    last_seen: r.get(10)?,
                    retired_at: r.get(11)?,
                },
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()
    })?;
    Ok(raw
        .into_iter()
        .map(|(mut row, enc)| {
            row.value = store
                .fernet()
                .decrypt_value(enc.as_deref().unwrap_or(""))
                .unwrap_or_default();
            row
        })
        .collect())
}

fn load_identity_by_id(
    store: &ServerStore,
    id: i64,
) -> Result<Option<IdentityRow>, rusqlite::Error> {
    Ok(load_identities(store)?.into_iter().find(|r| r.id == id))
}

/// `_identity_context()`: worker names and the catalog's identity labels.
struct IdentityContext {
    names: BTreeMap<i64, String>,
    labels: BTreeMap<String, Vec<(String, String)>>,
}

fn identity_context(store: &ServerStore) -> Result<IdentityContext, Response> {
    let workers = or_500(list_workers(store))?;
    let names = workers.iter().map(|w| (w.id, worker_label(w))).collect();
    let cat = live_routes::load_catalog();
    let labels = cat
        .services()
        .iter()
        .map(|svc| (svc.slug().to_owned(), catalog_identity_keys(svc.data())))
        .collect();
    Ok(IdentityContext { names, labels })
}

fn removed_worker(worker_id: i64) -> String {
    format!("a removed worker (#{worker_id})")
}

fn label_of(labels: &[(String, String)], key: &str) -> Option<String> {
    labels
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, l)| l.clone())
}

/// `_identity_forgettable(row, pending)`.
fn identity_forgettable(row: &IdentityRow, pending: bool, now: DateTime<Utc>) -> bool {
    if row.status() == "retired" || matches!(row.kind(), "node" | "manual") {
        return true;
    }
    if row.kind() == "backup" && row.source() != "pending" {
        return true;
    }
    let held = pending || row.kind() == "backup";
    held && row.age(now) >= PENDING_IDENTITY_SECONDS
}

/// `_identity_changeable(row, labels)`.
fn identity_changeable(row: &IdentityRow, ctx: &IdentityContext) -> bool {
    if (
        row.kind(),
        row.source(),
        row.status(),
        row.instance.as_str(),
    ) != ("env", "deploy", "active", "1")
    {
        return false;
    }
    let Some(keys) = ctx.labels.get(&row.slug) else {
        return false;
    };
    if label_of(keys, &row.name).is_none() {
        return false;
    }
    let cat = live_routes::load_catalog();
    let status = cat.get(&row.slug).and_then(|s| {
        s.data()
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    !status.is_some_and(|s| UNDEPLOYABLE_STATUSES.contains(&s.as_str()))
}

/// `_identity_view(row, names, labels)`.
fn identity_view(row: &IdentityRow, ctx: &IdentityContext, now: DateTime<Utc>) -> Value {
    let cat = live_routes::load_catalog();
    let service = cat
        .get(&row.slug)
        .and_then(|s| {
            s.data()
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| row.slug.clone());
    let instance = if row.instance.is_empty() {
        "1".to_owned()
    } else {
        row.instance.clone()
    };
    let pending = pending_copy_number(&instance);
    let copy = if let Some(rest) = instance.strip_prefix('p') {
        format!("through proxy {rest}")
    } else if let Some(n) = pending {
        if n == 1 {
            "deploy not confirmed".to_owned()
        } else {
            format!("copy {n}, deploy not confirmed")
        }
    } else if instance != "1" {
        format!("copy {instance}")
    } else {
        String::new()
    };
    let label = match row.kind() {
        "node" => "Node identity".to_owned(),
        "backup" => "Backup file (SHA-256)".to_owned(),
        _ => ctx
            .labels
            .get(&row.slug)
            .and_then(|keys| label_of(keys, &row.name))
            .unwrap_or_else(|| row.name.clone()),
    };
    let kind = if row.kind().is_empty() {
        "env"
    } else {
        row.kind()
    };
    let source = if row.source().is_empty() {
        "deploy"
    } else {
        row.source()
    };
    let status = if row.status().is_empty() {
        "active"
    } else {
        row.status()
    };
    json!({
        "id": row.id,
        "slug": row.slug,
        "service": service,
        "worker_id": row.worker_id,
        "worker": ctx.names.get(&row.worker_id).cloned().unwrap_or_else(|| removed_worker(row.worker_id)),
        "copy": copy,
        "kind": kind,
        "key": row.name,
        "label": label,
        "masked": mask_device_id(&row.value),
        "readable": !row.value.is_empty(),
        "source": source,
        "status": status,
        "pending": pending.is_some(),
        "forgettable": identity_forgettable(row, pending.is_some(), now),
        "changeable": identity_changeable(row, ctx),
        "first_seen": row.first_seen,
        "last_seen": row.last_seen,
        "retired_at": row.retired_at,
    })
}

/// `_json_body(request)`: the JSON object a request carries, `{}` for anything else.
fn json_body(body: &[u8]) -> serde_json::Map<String, Value> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    }
}

/// `deps.require_step_up(request, password, action=..., target=...)`.
///
/// The owner's password, counted against the login limiter first (5 tries per
/// 300 s for this user, inside the login's per-IP budget): a refused attempt
/// costs nothing and answers 429 even for the right password. Every outcome but
/// the rate limit is an audit row, and a failed audit write is a 500.
fn require_step_up(
    state: &IdentitiesState,
    tr: Tr,
    principal: &Principal,
    ip: &str,
    password: &str,
    action: &str,
    target: &str,
) -> Result<(), Response> {
    if principal.uid <= 0 {
        or_500(add_audit_event(
            &state.store,
            action,
            target,
            "refused",
            Some(principal),
            None,
            "an API key cannot confirm with a password",
        ))?;
        return Err(detail(
            StatusCode::FORBIDDEN,
            json!({ "error": "step_up_api_key", "message": tr.s("api.needs_owner_s_password_cannot") }),
        ));
    }
    let who = if principal.username.is_empty() {
        principal.uid.to_string()
    } else {
        principal.username.clone()
    };
    let rate_key = format!("step-up:{who}");
    if let Err(wait) = state.auth.rate_limiter.reserve_attempt(ip, &rate_key) {
        let mut resp = detail(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts. Try again in a few minutes.",
        );
        if let Ok(val) = HeaderValue::from_str(&wait.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return Err(resp);
    }
    let stored: Option<String> = or_500(state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT password FROM users WHERE id = ?1",
            params![principal.uid],
            |r| r.get::<_, String>(0),
        )
        .optional()
    }))?;
    let ok = !password.is_empty()
        && stored
            .as_deref()
            .is_some_and(|h| verify_password(password, h));
    if !ok {
        or_500(add_audit_event(
            &state.store,
            action,
            target,
            "failed",
            Some(principal),
            None,
            "wrong password",
        ))?;
        return Err(detail(
            StatusCode::FORBIDDEN,
            json!({ "error": "step_up_failed", "message": tr.s("api.password_not_correct") }),
        ));
    }
    state.auth.rate_limiter.clear(ip, &rate_key);
    or_500(add_audit_event(
        &state.store,
        action,
        target,
        "confirmed",
        Some(principal),
        None,
        "",
    ))?;
    Ok(())
}

fn request_ip(
    state: &IdentitiesState,
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
) -> String {
    client_ip(headers, peer.map(|ci| ci.0.0), state.auth.trusted_proxy)
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Port of `app/main.py:api_identities` (`GET /api/identities`).
async fn list_identities(State(state): State<IdentitiesState>) -> Response {
    let ctx = match identity_context(&state.store) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let rows = match or_500(load_identities(&state.store)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let now = now_utc(state.fixed_now);
    let views: Vec<Value> = rows.iter().map(|r| identity_view(r, &ctx, now)).collect();
    Json(Value::Array(views)).into_response()
}

/// A JSON number that is an `int` in Python (never a float, never a bool).
fn py_int(v: Option<&Value>) -> Option<Result<i64, ()>> {
    match v {
        Some(Value::Number(n)) if n.is_i64() => n.as_i64().map(Ok),
        Some(Value::Number(n)) if n.is_u64() => Some(Err(())),
        _ => None,
    }
}

/// Port of `app/main.py:api_identity_add` (`POST /api/identities`).
async fn add_identity(
    State(state): State<IdentitiesState>,
    tr: Tr,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let (Some(Value::String(slug)), Some(Value::String(label_raw)), Some(Value::String(value_raw))) =
        (body.get("slug"), body.get("label"), body.get("value"))
    else {
        return detail(
            StatusCode::BAD_REQUEST,
            tr.s("api.give_service_field_name_id"),
        );
    };
    let worker_id = match py_int(body.get("worker_id")) {
        Some(Ok(w)) => Some(w),
        // An int too large for SQLite names no box.
        Some(Err(())) => None,
        None => return detail(StatusCode::BAD_REQUEST, tr.s("api.pick_box")),
    };
    let copy_err = || {
        detail(
            StatusCode::BAD_REQUEST,
            tr.t(
                "api.copy_must_1",
                json!({ "node_identity_max_copy": NODE_IDENTITY_MAX_COPY }),
            ),
        )
    };
    let copy = match body.get("copy") {
        None | Some(Value::Null) => 1,
        Some(Value::String(s)) if s.is_empty() => 1,
        other => match py_int(other) {
            Some(Ok(c)) if (1..=NODE_IDENTITY_MAX_COPY).contains(&c) => c,
            _ => return copy_err(),
        },
    };
    let mut label = label_raw.trim().to_owned();
    let value = value_raw.trim().to_owned();
    if let Some(problem) = manual_identity_error(tr, &label, &value) {
        return detail(StatusCode::BAD_REQUEST, problem);
    }
    let cat = live_routes::load_catalog();
    let svc = cat.get(slug).map(|s| s.data().clone());
    if svc.is_none() {
        match load_custom_service(&state.store, slug) {
            Ok(Some(_)) => {}
            Ok(None) => return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_service")),
            Err(r) => return r,
        }
    }
    let wanted = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    for (key, key_label) in catalog_identity_keys(svc.as_ref().unwrap_or(&Value::Null)) {
        let norm = key_label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if wanted == key.to_lowercase() || wanted == norm {
            label = key;
            break;
        }
    }
    let Some(worker_id) = worker_id else {
        return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_box"));
    };
    let exists = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT 1 FROM workers WHERE id = ?1",
            params![worker_id],
            |_| Ok(()),
        )
        .optional()
    });
    match exists {
        Ok(Some(())) => {}
        Ok(None) => return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_box")),
        Err(_) => return internal_error(),
    }
    let instance = copy.to_string();
    let Ok(enc) = state.store.fernet().encrypt_value(&value) else {
        return internal_error();
    };
    let fernet = state.store.fernet().clone();
    // One step, as 3.x's BEGIN IMMEDIATE: two clicks at once must not both insert.
    let inserted = state.store.with_connection_mut(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Vec<Option<String>> = {
            let mut stmt = tx.prepare(
                "SELECT value_encrypted FROM device_identities WHERE slug = ?1 AND worker_id = ?2 \
                 AND instance = ?3 AND name = ?4 AND kind IN ('env', 'manual')",
            )?;
            let rows = stmt.query_map(params![slug, worker_id, instance, label], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let folded = value.to_lowercase();
        if existing.iter().any(|e| {
            fernet
                .decrypt_value(e.as_deref().unwrap_or(""))
                .unwrap_or_default()
                .to_lowercase()
                == folded
        }) {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status) \
             VALUES (?1, ?2, ?3, 'manual', ?4, ?5, 'manual', 'manual')",
            params![slug, worker_id, instance, label, enc],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok::<_, rusqlite::Error>(Some(id))
    });
    let row_id = match inserted {
        Ok(Some(id)) => id,
        Ok(None) => {
            return detail(
                StatusCode::CONFLICT,
                tr.s("api.id_already_list_service_box"),
            );
        }
        Err(_) => return internal_error(),
    };
    // `_audit` is best effort in 3.x: a failed write is logged, never the answer.
    let _ = add_audit_event(
        &state.store,
        "identity_add",
        &format!("{slug}|{label}|copy {copy}"),
        "added",
        principal.as_ref().map(|Extension(p)| p),
        Some(worker_id),
        "",
    );
    Json(json!({ "id": row_id })).into_response()
}

/// Port of `app/main.py:api_identity_export` (`POST /api/identities/export`).
async fn export_identities(
    State(state): State<IdentitiesState>,
    tr: Tr,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return internal_error();
    };
    let password = match json_body(&body).get("step_up_password") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => {
            return detail(
                StatusCode::FORBIDDEN,
                json!({ "error": "step_up_required", "message": tr.s("api.download_holds_every_device_id") }),
            );
        }
    };
    let ip = request_ip(&state, &headers, peer);
    if let Err(resp) = require_step_up(
        &state,
        tr,
        &principal,
        &ip,
        &password,
        ACTION_EXPORT_IDENTITIES,
        "device ids",
    ) {
        return resp;
    }
    let ctx = match identity_context(&state.store) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let rows_raw = match or_500(load_identities(&state.store)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let now = now_utc(state.fixed_now);
    let rows: Vec<Value> = rows_raw
        .iter()
        .map(|row| {
            let view = identity_view(row, &ctx, now);
            json!({
                "service": view["service"],
                "slug": view["slug"],
                "field": view["label"],
                "key": view["key"],
                "value": row.value,
                "worker": view["worker"],
                "worker_id": view["worker_id"],
                "copy": view["copy"],
                "kind": view["kind"],
                "source": view["source"],
                "status": view["status"],
                "first_seen": view["first_seen"],
                "last_seen": view["last_seen"],
                "retired_at": view["retired_at"],
            })
        })
        .collect();
    // Before the body leaves, and not best effort: a failed write answers 500.
    if add_audit_event(
        &state.store,
        "identity_export",
        "device ids",
        "exported",
        Some(&principal),
        None,
        &format!("{} rows", rows.len()),
    )
    .is_err()
    {
        return internal_error();
    }
    let mut resp = Json(json!({
        "exported_at": sql_now(state.fixed_now),
        "identities": rows,
    }))
    .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Port of `app/main.py:api_identity_reveal` (`POST /api/identities/{identity_id}/reveal`).
async fn reveal_identity(
    State(state): State<IdentitiesState>,
    tr: Tr,
    principal: Option<Extension<Principal>>,
    deferred: Option<Extension<GuardDeferred>>,
    Path(raw_id): Path<String>,
) -> Response {
    let mut errs = crate::pycompat::Errors::new();
    let parsed = crate::pycompat::path_int(&raw_id, "identity_id", &mut errs);
    if !errs.is_empty() {
        return errs.into_response();
    }
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let Some(identity_id) = parsed.and_then(|v| v.small) else {
        return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_device_id"));
    };
    let row = match or_500(load_identity_by_id(&state.store, identity_id)) {
        Ok(Some(r)) if !r.value.is_empty() => r,
        Ok(_) => return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_device_id")),
        Err(r) => return r,
    };
    // Fail closed: no audit row, no value.
    if add_audit_event(
        &state.store,
        "identity_reveal",
        &format!("{}|{}|copy {}", row.slug, row.name, row.instance),
        "revealed",
        principal.as_ref().map(|Extension(p)| p),
        Some(row.worker_id),
        "",
    )
    .is_err()
    {
        return internal_error();
    }
    Json(json!({ "value": row.value })).into_response()
}

/// `database.delete_identity(identity_id)`: only a row the owner may forget.
fn delete_identity(
    store: &ServerStore,
    identity_id: i64,
    now: &str,
) -> Result<bool, rusqlite::Error> {
    store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM device_identities WHERE id = ?1 AND (status = 'retired' OR kind IN ('node', 'manual') \
             OR (kind = 'backup' AND COALESCE(source, '') != 'pending') \
             OR ((instance LIKE 'u%' OR kind = 'backup') AND last_seen <= datetime(?2, ?3)))",
            params![identity_id, now, format!("-{PENDING_IDENTITY_SECONDS} seconds")],
        )
        .map(|n| n > 0)
    })
}

/// Port of `app/main.py:api_identity_forget` (`DELETE /api/identities/{identity_id}`).
async fn forget_identity(
    State(state): State<IdentitiesState>,
    tr: Tr,
    principal: Option<Extension<Principal>>,
    deferred: Option<Extension<GuardDeferred>>,
    Path(raw_id): Path<String>,
) -> Response {
    let mut errs = crate::pycompat::Errors::new();
    let parsed = crate::pycompat::path_int(&raw_id, "identity_id", &mut errs);
    if !errs.is_empty() {
        return errs.into_response();
    }
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let Some(identity_id) = parsed.and_then(|v| v.small) else {
        return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_device_id"));
    };
    let row = match or_500(load_identity_by_id(&state.store, identity_id)) {
        Ok(Some(r)) => r,
        Ok(None) => return detail(StatusCode::NOT_FOUND, tr.s("api.no_such_device_id")),
        Err(r) => return r,
    };
    match delete_identity(&state.store, identity_id, &sql_now(state.fixed_now)) {
        Ok(true) => {}
        Ok(false) => {
            let hours = PENDING_IDENTITY_SECONDS / 3600;
            if row.kind() == "backup" && row.source() == "pending" {
                return detail(
                    StatusCode::CONFLICT,
                    tr.t(
                        "api.worker_did_not_answer_restore",
                        json!({ "hours": hours }),
                    ),
                );
            }
            if pending_copy_number(&row.instance).is_some() {
                return detail(
                    StatusCode::CONFLICT,
                    tr.t(
                        "api.worker_did_not_confirm_deploy",
                        json!({ "hours": hours }),
                    ),
                );
            }
            return detail(StatusCode::CONFLICT, tr.s("api.box_still_runs_id_remove"));
        }
        Err(_) => return internal_error(),
    }
    let _ = add_audit_event(
        &state.store,
        "identity_forget",
        &format!("{}|{}|copy {}", row.slug, row.name, row.instance),
        "deleted",
        principal.as_ref().map(|Extension(p)| p),
        Some(row.worker_id),
        "",
    );
    Json(json!({ "status": "deleted" })).into_response()
}

/// `database._deploy_records(slug)`: each existing worker's deploy spec of `slug`,
/// plus the fleet-wide row's spec for the box that runs its recorded container.
pub(crate) fn deploy_records(
    store: &ServerStore,
    slug: &str,
) -> Result<Vec<(i64, Value)>, rusqlite::Error> {
    let fernet = store.fernet().clone();
    let decode = |blob: Option<String>| -> Value {
        let plain = fernet
            .decrypt_value(blob.as_deref().unwrap_or(""))
            .unwrap_or_default();
        match serde_json::from_str::<Value>(&plain) {
            Ok(v @ Value::Object(_)) => v,
            _ => json!({}),
        }
    };
    let (own, legacy, workers) = store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT worker_id, spec_encrypted FROM deployment_specs WHERE slug = ?1 \
             AND worker_id IN (SELECT id FROM workers)",
        )?;
        let own: Vec<(i64, Option<String>)> = stmt
            .query_map([slug], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let legacy: Option<(Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
                [slug],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut stmt = conn.prepare("SELECT id, containers FROM workers")?;
        let workers: Vec<(i64, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok::<_, rusqlite::Error>((own, legacy, workers))
    })?;
    let mut records: Vec<(i64, Value)> = own.into_iter().map(|(w, b)| (w, decode(b))).collect();
    if let Some((Some(recorded), blob)) = legacy
        && !recorded.is_empty()
    {
        for (wid, containers) in workers {
            let runs = crate::s6a_support::parse_json_list(containers.as_deref().unwrap_or("[]"))
                .iter()
                .any(|c| {
                    c.get("slug").and_then(Value::as_str) == Some(slug) && {
                        let short = crate::s6a_support::py_str(c.get("container_id"));
                        short.chars().count() >= 12 && recorded.starts_with(&short)
                    }
                });
            if runs {
                let spec = decode(blob);
                if spec.as_object().is_some_and(|m| !m.is_empty())
                    && !records.iter().any(|(w, _)| *w == wid)
                {
                    records.push((wid, spec));
                }
                break;
            }
        }
    }
    Ok(records)
}

/// `database.identity_in_use(slug, name, value, except_worker=...)`.
fn identity_in_use(
    store: &ServerStore,
    rows: &[IdentityRow],
    slug: &str,
    name: &str,
    value: &str,
    except_worker: Option<i64>,
) -> Result<Vec<i64>, rusqlite::Error> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > IDENTITY_VALUE_MAX {
        return Ok(Vec::new());
    }
    let folded = value.to_lowercase();
    let existing: BTreeSet<i64> =
        store.with_connection(|conn| -> rusqlite::Result<BTreeSet<i64>> {
            let mut stmt = conn.prepare("SELECT id FROM workers")?;
            stmt.query_map([], |r| r.get::<_, i64>(0))?.collect()
        })?;
    let mut found = BTreeSet::new();
    for r in rows {
        if r.slug == slug
            && r.name == name
            && r.kind() == "env"
            && r.status() == "active"
            && existing.contains(&r.worker_id)
            && r.value.to_lowercase() == folded
        {
            found.insert(r.worker_id);
        }
    }
    for (wid, spec) in deploy_records(store, slug)? {
        let v = spec.get("env").and_then(|e| e.get(name));
        let text = match v {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_owned(),
            Some(other) => other.to_string(),
        };
        if !text.is_empty()
            && text.chars().count() <= IDENTITY_VALUE_MAX
            && text.to_lowercase() == folded
        {
            found.insert(wid);
        }
    }
    found.remove(&except_worker.unwrap_or(-1));
    Ok(found.into_iter().collect())
}

/// Port of `app/main.py:api_identity_reuse` (`GET /api/identities/reuse/{slug}`).
async fn reuse_identities(
    State(state): State<IdentitiesState>,
    tr: Tr,
    deferred: Option<Extension<GuardDeferred>>,
    Path(slug): Path<String>,
    uri: Uri,
) -> Response {
    let key = query_last(uri.query(), "key").unwrap_or_default();
    let worker_id = match query_int(uri.query(), "worker_id", true) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let cat = live_routes::load_catalog();
    let known = cat.get(&slug).is_some_and(|svc| {
        catalog_identity_keys(svc.data())
            .iter()
            .any(|(k, _)| *k == key)
    });
    if !known {
        return detail(StatusCode::NOT_FOUND, tr.s("api.field_keeps_no_device_ids"));
    }
    let ctx = match identity_context(&state.store) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let all = match or_500(load_identities(&state.store)) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let now = now_utc(state.fixed_now);
    let mut seen = BTreeSet::new();
    let mut offers = Vec::new();
    for row in &all {
        if row.slug != slug || row.name != key {
            continue;
        }
        let shape = (row.kind(), row.source(), row.status());
        if shape != ("env", "deploy", "retired") && shape != ("manual", "manual", "manual") {
            continue;
        }
        if row.value.is_empty() || !seen.insert(row.value.clone()) {
            continue;
        }
        let mut view = identity_view(row, &ctx, now);
        let in_use = match or_500(identity_in_use(
            &state.store,
            &all,
            &slug,
            &key,
            &row.value,
            worker_id,
        )) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let names: Vec<String> = in_use
            .iter()
            .map(|w| {
                ctx.names
                    .get(w)
                    .cloned()
                    .unwrap_or_else(|| removed_worker(*w))
            })
            .collect();
        view["in_use_on"] = json!(names);
        offers.push(view);
    }
    Json(Value::Array(offers)).into_response()
}

/// `state_backup.restore_volumes(docker_conf)`: critical target -> named volume.
fn restore_volumes(docker: &Value) -> Option<BTreeMap<String, String>> {
    let strip = |t: &str| {
        let s = t.trim_end_matches('/');
        if s.is_empty() {
            "/".to_owned()
        } else {
            s.to_owned()
        }
    };
    let critical: Vec<String> = docker
        .get("critical_volumes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|e| e.is_object() && crate::s6a_support::truthy(e.get("target")))
                .map(|e| strip(&crate::s6a_support::py_str(e.get("target"))))
                .collect()
        })
        .unwrap_or_default();
    if critical.is_empty() {
        return None;
    }
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    for mapping in docker
        .get("volumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = match mapping {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let parts: Vec<&str> = text.split(':').collect();
        if parts.len() >= 2 {
            sources.insert(strip(parts[1]), parts[0].to_owned());
        }
    }
    let mut found = BTreeMap::new();
    for target in critical {
        let source = sources.get(&target).cloned().unwrap_or_default();
        let ok = source.chars().next().is_some_and(char::is_alphanumeric)
            && source.is_ascii()
            && source
                .chars()
                .all(|c| c.is_alphanumeric() || "_.-".contains(c));
        if !ok {
            return None;
        }
        found.insert(target, source);
    }
    Some(found)
}

/// `_restore_service(slug)`: the catalog service a backup is for, and its volumes.
fn restore_service(
    tr: Tr,
    slug: Option<&str>,
) -> Result<(Value, BTreeMap<String, String>), Response> {
    let cat = live_routes::load_catalog();
    let svc = slug
        .and_then(|s| cat.get(s))
        .map(|s| s.data().clone())
        .filter(|s| !crate::s6a_support::truthy(s.get("custom")));
    let Some(svc) = svc else {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            tr.s("api.backup_not_service_cashpilot_s"),
        ));
    };
    let docker = svc.get("docker").cloned().unwrap_or(json!({}));
    match restore_volumes(&docker) {
        Some(t) => Ok((svc, t)),
        None => {
            let name = crate::s6a_support::py_str(svc.get("name"));
            let name = if name.is_empty() {
                slug.unwrap_or("").to_owned()
            } else {
                name
            };
            let key = if crate::s6a_support::truthy(docker.get("critical_volumes")) {
                "api.keeps_state_host_folder_more"
            } else {
                "api.keeps_nothing_backup_restores"
            };
            Err(detail(
                StatusCode::BAD_REQUEST,
                tr.t(key, json!({ "name": name })),
            ))
        }
    }
}

/// `_read_bundle_header` + `state_backup.read_header`.
fn read_bundle_header(tr: Tr, bundle: &[u8]) -> Result<Value, Response> {
    let bad = || {
        detail(
            StatusCode::BAD_REQUEST,
            tr.s("api.not_cashpilot_backup_bundle"),
        )
    };
    let len = if bundle.len() >= 4 {
        u32::from_be_bytes([bundle[0], bundle[1], bundle[2], bundle[3]]) as usize
    } else {
        0
    };
    if !(1..=RESTORE_HEADER_MAX).contains(&len) {
        return Err(bad());
    }
    let static_bad = || {
        detail(
            StatusCode::BAD_REQUEST,
            "Not a CashPilotClub backup bundle.",
        )
    };
    if bundle.len() < 4 + len {
        return Err(static_bad());
    }
    let Ok(text) = std::str::from_utf8(&bundle[4..4 + len]) else {
        return Err(static_bad());
    };
    let Ok(header) = serde_json::from_str::<Value>(text) else {
        return Err(static_bad());
    };
    if !header.is_object() {
        return Err(internal_error());
    }
    if header.get("magic").and_then(Value::as_str) != Some("CASHPILOT-BACKUP") {
        return Err(static_bad());
    }
    if header.get("version") != Some(&json!(1)) {
        let shown = match header.get("version") {
            None | Some(Value::Null) => "None".to_owned(),
            Some(Value::String(s)) => format!("'{s}'"),
            Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
            Some(other) => other.to_string(),
        };
        return Err(detail(
            StatusCode::BAD_REQUEST,
            format!("Unsupported bundle version {shown}."),
        ));
    }
    Ok(header)
}

/// A backup row of the ledger (`database.backup_records`).
pub(crate) struct BackupRecord {
    pub id: i64,
    pub worker_id: i64,
    pub slug: String,
    pub source: String,
    pub origin: Option<String>,
    pub here: Option<String>,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
    pub file: bool,
}

pub(crate) fn backup_parse(name: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = name.split(' ').collect();
    let origin = parts[0].starts_with("state:").then(|| parts[0].to_owned());
    if parts.len() == 2 && parts[1].starts_with("state:") {
        return (origin, Some(parts[1].to_owned()));
    }
    (origin, None)
}

pub(crate) fn backup_records(
    store: &ServerStore,
    sha256: &str,
    slug: Option<&str>,
    origins: &BTreeSet<String>,
) -> Result<Vec<BackupRecord>, rusqlite::Error> {
    let sha = sha256.to_lowercase();
    type Raw = (
        i64,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Raw> = store.with_connection(|conn| -> rusqlite::Result<Vec<Raw>> {
        let mut stmt = conn.prepare(
            "SELECT id, slug, worker_id, source, name, first_seen, last_seen, value_encrypted \
             FROM device_identities WHERE kind = 'backup' ORDER BY id",
        )?;
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect()
    })?;
    let mut out = Vec::new();
    for (id, row_slug, worker_id, source, name, first_seen, last_seen, enc) in rows {
        let (origin, here) = backup_parse(name.as_deref().unwrap_or(""));
        let own = !sha.is_empty()
            && store
                .fernet()
                .decrypt_value(enc.as_deref().unwrap_or(""))
                .unwrap_or_default()
                == sha;
        let linked = origin
            .as_ref()
            .is_some_and(|o| origins.contains(o) && Some(row_slug.as_str()) == slug);
        if own || linked {
            out.push(BackupRecord {
                id,
                worker_id,
                slug: row_slug,
                source: source.unwrap_or_default(),
                origin,
                here,
                first_seen,
                last_seen,
                file: own,
            });
        }
    }
    Ok(out)
}

/// `database.backup_origin(worker_id, state_id)`.
pub(crate) fn backup_origin(worker_id: i64, state_id: Option<&str>) -> Option<String> {
    let s = state_id?;
    if s.is_empty() || s.contains(':') || s.chars().any(char::is_whitespace) {
        return None;
    }
    Some(format!("state:{worker_id}:{s}"))
}

/// `payout_registry.all_state_ids(workers)`.
fn all_state_ids(workers: &[WorkerRow]) -> BTreeMap<(i64, String), Vec<Option<String>>> {
    let mut out: BTreeMap<(i64, String), Vec<Option<String>>> = BTreeMap::new();
    for w in workers {
        for c in crate::s6a_support::parse_json_list(&w.containers_json) {
            if c.is_object() && crate::s6a_support::truthy(c.get("slug")) {
                let found = c
                    .get("state_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                out.entry((w.id, crate::s6a_support::py_str(c.get("slug"))))
                    .or_default()
                    .push(found);
            }
        }
    }
    out
}

/// How long after a restore a heartbeat without the service is not believed. The server knows
/// when a heartbeat arrived, not when the worker listed its containers for it.
const RESTORE_UNREPORTED: chrono::Duration = chrono::Duration::minutes(2);

/// `_restore_preview(entry)`: what a restore of this upload would create, and where.
/// Returns `(preview_json, min_origin)`.
pub(crate) fn restore_preview_with_origin(
    store: &ServerStore,
    tr: Tr,
    upload_id: &str,
    entry: &crate::restore_uploads::UploadEntry,
) -> Result<(Value, Option<String>), Response> {
    let slug = entry.slug.as_str();
    let (svc, targets) = restore_service(tr, Some(slug))?;
    let workers = or_500(list_workers(store))?;
    let apps = or_500(worker_apps(store))?;
    let names: BTreeMap<i64, String> = workers.iter().map(|w| (w.id, worker_label(w))).collect();
    let placed = runs_on(&workers, &apps);
    let mut running: Vec<i64> = Vec::new();
    for w in &workers {
        let reported = placed
            .get(slug)
            .is_some_and(|rows| rows.iter().any(|r| r.worker_id == w.id));
        if reported || or_500(store.get_deployment_spec(slug, w.id))?.is_some() {
            running.push(w.id);
        }
    }
    let own: Vec<BackupRecord> =
        or_500(backup_records(store, &entry.sha256, None, &BTreeSet::new()))?
            .into_iter()
            .filter(|r| r.slug == slug)
            .collect();
    let origins: BTreeSet<String> = own.iter().filter_map(|r| r.origin.clone()).collect();
    let min_origin = origins.iter().next().cloned();
    let linked = if origins.is_empty() {
        own.iter()
            .map(|r| BackupRecord {
                id: r.id,
                worker_id: r.worker_id,
                slug: r.slug.clone(),
                source: r.source.clone(),
                origin: r.origin.clone(),
                here: r.here.clone(),
                first_seen: r.first_seen.clone(),
                last_seen: r.last_seen.clone(),
                file: r.file,
            })
            .collect()
    } else {
        or_500(backup_records(store, &entry.sha256, Some(slug), &origins))?
    };
    let shown = |source: &str| -> String {
        match source {
            "export" => "made here".to_owned(),
            "restore" => "restored here".to_owned(),
            "pending" => "restore sent here, no answer yet".to_owned(),
            other => other.to_owned(),
        }
    };
    let history: Vec<Value> = linked
        .iter()
        .map(|r| {
            let what = if r.file {
                shown(&r.source)
            } else {
                format!("another backup of this node {}", shown(&r.source))
            };
            json!({
                "what": what,
                "worker": names.get(&r.worker_id).cloned().unwrap_or_else(|| removed_worker(r.worker_id)),
                "when": r.first_seen,
            })
        })
        .collect();
    let states = all_state_ids(&workers);
    let beats: BTreeMap<i64, Option<DateTime<Utc>>> = workers
        .iter()
        .map(|w| (w.id, sqlite_time(w.last_heartbeat.as_deref())))
        .collect();
    let partial: BTreeMap<i64, bool> = workers
        .iter()
        .map(|w| (w.id, heartbeat_partial(&system_info(w))))
        .collect();
    let mut live_ids: BTreeSet<i64> = BTreeSet::new();
    for r in &linked {
        let w = r.worker_id;
        if !names.contains_key(&w) {
            continue;
        }
        if r.source == "pending" {
            live_ids.insert(w);
        } else if running.contains(&w) || partial.get(&w).copied().unwrap_or(true) {
            let now = states.get(&(w, slug.to_owned()));
            if !partial.get(&w).copied().unwrap_or(true)
                && let (Some(here), Some(now)) = (r.here.as_ref(), now)
                && !now.is_empty()
                && !now.iter().any(Option::is_none)
                && !now
                    .iter()
                    .filter_map(|s| backup_origin(w, s.as_deref()))
                    .any(|o| &o == here)
            {
                let seen = sqlite_time(r.last_seen.as_deref());
                if let (Some(Some(beat)), Some(seen)) = (beats.get(&w), seen)
                    && *beat > seen
                {
                    continue;
                }
            }
            live_ids.insert(w);
        } else if r.source == "restore"
            && !sqlite_time(r.last_seen.as_deref())
                .zip(beats.get(&w).copied().flatten())
                .is_some_and(|(seen, beat)| beat > seen + RESTORE_UNREPORTED)
        {
            // Restored there and not reported yet: the box runs it, also when its
            // deployment could not be saved.
            live_ids.insert(w);
        }
    }
    if !own.iter().any(|r| r.source != "pending") {
        for w in &running {
            if names.get(w).map(String::as_str) == entry.made_on.as_deref() {
                live_ids.insert(*w);
            }
        }
    }
    let mut live: Vec<i64> = live_ids.into_iter().collect();
    live.sort_by(|a, b| names[a].cmp(&names[b]));
    let svc_name = {
        let n = crate::s6a_support::py_str(svc.get("name"));
        if n.is_empty() { slug.to_owned() } else { n }
    };
    let mut boxes = Vec::new();
    for w in &workers {
        let info = system_info(w);
        if is_android(&info) || is_desktop(&info) {
            continue;
        }
        let elsewhere: Vec<String> = live
            .iter()
            .filter(|x| **x != w.id)
            .map(|x| names[x].clone())
            .collect();
        let why = if w.status != "online" {
            "offline".to_owned()
        } else if !worker_features(&info).iter().any(|f| f == "state_restore") {
            "its worker is too old to restore; update it".to_owned()
        } else if running.contains(&w.id) {
            format!("it already runs {svc_name}")
        } else if !elsewhere.is_empty() {
            format!("this identity already runs on {}", elsewhere.join(", "))
        } else {
            String::new()
        };
        boxes.push(json!({
            "id": w.id,
            "name": names[&w.id],
            "ok": why.is_empty(),
            "why": why,
            "plain_http": w.url.to_lowercase().starts_with("http://"),
        }));
    }
    let mut runs_on_names: Vec<String> = running.iter().map(|w| names[w].clone()).collect();
    runs_on_names.sort();
    Ok((
        json!({
            "upload_id": upload_id,
            "slug": slug,
            "service": svc_name,
            "bytes": entry.size,
            "sha256": entry.sha256,
            "known": own.iter().any(|r| r.source != "pending"),
            "history": history,
            "live_on": live.iter().map(|w| names[w].clone()).collect::<Vec<_>>(),
            "live_ids": live,
            "runs_on": runs_on_names,
            "container": format!("cashpilot-{slug}"),
            "creates": targets.iter().map(|(t, v)| json!({ "target": t, "volume": v })).collect::<Vec<_>>(),
            "workers": boxes,
        }),
        min_origin,
    ))
}

fn upload_token() -> Option<String> {
    let mut raw = [0u8; 18];
    SystemRandom::new().fill(&mut raw).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

/// Port of `app/main.py:api_restore_upload` (`POST /api/restore/upload`).
async fn restore_upload(
    State(state): State<IdentitiesState>,
    tr: Tr,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    mut body: Body,
) -> Response {
    use crate::restore_uploads::{BeginError, RESTORE_HEADER_MAX, UploadEntry};
    use std::io::Write as _;

    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let declared_len = if !declared.is_empty() && declared.bytes().all(|b| b.is_ascii_digit()) {
        Some(declared.parse::<u128>().unwrap_or(u128::MAX))
    } else {
        None
    };
    let Some(upload_id) = upload_token() else {
        return internal_error();
    };
    let (slot_guard, mut file) = match state.uploads.begin_receiving(declared_len, &upload_id) {
        Ok(pair) => pair,
        Err(BeginError::TooManyPending) => {
            return detail(
                StatusCode::TOO_MANY_REQUESTS,
                tr.s("api.too_many_backup_files_waiting"),
            );
        }
        Err(BeginError::TooLarge) => {
            return detail(
                StatusCode::PAYLOAD_TOO_LARGE,
                tr.s("api.file_larger_than_any_backup"),
            );
        }
        Err(BeginError::Io(_)) => return internal_error(),
    };
    let max_bytes = state.uploads.max_bytes();
    let idle_timeout = state.uploads.idle_timeout();
    let mut size: usize = 0;
    let mut hasher = DigestContext::new(&SHA256);
    let header_cap = 4 + RESTORE_HEADER_MAX;
    let mut header_buf = Vec::new();
    loop {
        let next = tokio::time::timeout(
            idle_timeout,
            poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)),
        )
        .await;
        let Ok(maybe_frame) = next else {
            return detail(
                StatusCode::REQUEST_TIMEOUT,
                tr.s("api.file_stopped_arriving_not_kept"),
            );
        };
        let Some(frame) = maybe_frame else {
            break;
        };
        let Ok(frame) = frame else {
            return detail(
                StatusCode::BAD_REQUEST,
                tr.s("api.not_cashpilot_backup_bundle"),
            );
        };
        if let Ok(chunk) = frame.into_data() {
            size = size.saturating_add(chunk.len());
            if size > max_bytes {
                return detail(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    tr.s("api.file_larger_than_any_backup"),
                );
            }
            if file.write_all(&chunk).is_err() {
                return internal_error();
            }
            hasher.update(&chunk);
            if header_buf.len() < header_cap {
                let take = (header_cap - header_buf.len()).min(chunk.len());
                header_buf.extend_from_slice(&chunk[..take]);
            }
        }
    }
    if file.flush().is_err() {
        return internal_error();
    }
    drop(file);
    let header = match read_bundle_header(tr, &header_buf) {
        Ok(h) => h,
        Err(r) => return r,
    };
    if header.get("mode").and_then(Value::as_str) != Some("passphrase") {
        return detail(
            StatusCode::BAD_REQUEST,
            tr.s("api.file_sealed_key_not_passphrase"),
        );
    }
    let meta = header
        .get("metadata")
        .filter(|m| crate::s6a_support::truthy(Some(m)));
    let slug = meta.and_then(|m| m.get("slug"));
    let made_on = meta
        .and_then(|m| m.get("worker"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Err(r) = restore_service(tr, slug.and_then(Value::as_str)) {
        return r;
    }
    let slug = slug.and_then(Value::as_str).unwrap_or("").to_owned();
    let created = now_utc(state.fixed_now).timestamp();
    let entry = UploadEntry {
        id: upload_id.clone(),
        path: slot_guard.path().to_path_buf(),
        slug,
        sha256: hex::encode(hasher.finish().as_ref()),
        size,
        uid: principal.as_ref().map_or(0, |Extension(p)| p.uid),
        made_on,
        created,
    };
    state.uploads.finish_receiving(slot_guard, entry.clone());
    match restore_preview_with_origin(&state.store, tr, &upload_id, &entry) {
        Ok((v, _)) => Json(v).into_response(),
        Err(r) => r,
    }
}

pub fn routes(
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    let data_dir = store
        .db_path()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf);
    let uploads = Arc::new(crate::restore_uploads::RestoreUploads::new(
        data_dir, fixed_now,
    ));
    routes_with_uploads(store, auth, fixed_now, uploads)
}

pub fn routes_with_uploads(
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    fixed_now: Option<DateTime<Utc>>,
    uploads: Arc<crate::restore_uploads::RestoreUploads>,
) -> Router {
    let state = IdentitiesState {
        store,
        auth,
        fixed_now,
        uploads,
    };
    Router::new()
        .route("/api/identities", get(list_identities).post(add_identity))
        .route("/api/identities/export", post(export_identities))
        .route(
            "/api/identities/{identity_id}/reveal",
            post(reveal_identity),
        )
        .route("/api/identities/{identity_id}", delete(forget_identity))
        .route("/api/identities/reuse/{slug}", get(reuse_identities))
        .route("/api/restore/upload", post(restore_upload))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore_uploads::{RESTORE_UPLOAD_TTL_SECS, RestoreUploads};

    #[test]
    fn uploads_free_their_slot_after_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let uploads = Arc::new(RestoreUploads::new(
            Some(dir.path().to_path_buf()),
            Some(DateTime::from_timestamp(0, 0).unwrap()),
        ));
        let (g1, f1) = uploads.begin_receiving(None, "a").unwrap();
        // Closed first, as after a real upload: Windows does not delete an open file.
        drop(f1);
        uploads.finish_receiving(
            g1,
            crate::restore_uploads::UploadEntry {
                id: "a".to_owned(),
                path: dir.path().join("restore-uploads").join("a"),
                slug: "mysterium".to_owned(),
                sha256: "a".repeat(64),
                size: 1,
                uid: 1,
                made_on: None,
                created: 0,
            },
        );
        assert_eq!(uploads.upload_count(), 1);
        uploads.set_created_for_test("a", -RESTORE_UPLOAD_TTL_SECS);
        uploads.sweep();
        assert_eq!(uploads.upload_count(), 1);
        uploads.set_created_for_test("a", -(RESTORE_UPLOAD_TTL_SECS + 1));
        uploads.sweep();
        assert_eq!(uploads.upload_count(), 0);
        assert!(!dir.path().join("restore-uploads").join("a").exists());
    }

    #[test]
    fn manual_rules_match_3x() {
        assert!(is_manual_label("device NAME"));
        assert!(!is_manual_label("été"));
        assert!(!is_manual_label(&"a".repeat(65)));
        assert!(is_manual_value("mine-01"));
        assert!(!is_manual_value("vül"));
        assert!(!is_manual_value("has space"));
        assert_eq!(mask_device_id("cashpilot-alpha01"), "...ha01");
        assert_eq!(mask_device_id("mine-01"), "...");
        assert_eq!(pending_copy_number("u3.2"), Some(3));
        assert_eq!(pending_copy_number("p1"), None);
    }

    #[tokio::test]
    async fn restore_upload_records_created_after_body_arrives() {
        use std::task::{Context, Poll};
        use tower::ServiceExt;

        struct ChannelBody {
            rx: tokio::sync::mpsc::Receiver<
                Result<hyper::body::Frame<axum::body::Bytes>, axum::Error>,
            >,
        }

        impl hyper::body::Body for ChannelBody {
            type Data = axum::body::Bytes;
            type Error = axum::Error;

            fn poll_frame(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
                self.rx.poll_recv(cx)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let auth = Arc::new(
            AuthState::new(
                Arc::clone(&store),
                cashpilot_config::secrets::Secret::new(
                    "0123456789abcdef0123456789abcdef".to_owned(),
                ),
                cashpilot_server_auth::BearerKeys::default(),
                0.0,
                cashpilot_server_auth::SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let uploads = Arc::new(RestoreUploads::new(Some(dir.path().to_path_buf()), None));
        let state = IdentitiesState {
            store,
            auth,
            fixed_now: None,
            uploads: Arc::clone(&uploads),
        };
        let app = Router::new()
            .route("/api/restore/upload", post(restore_upload))
            .with_state(state);

        let header = serde_json::to_vec(&json!({
            "magic": "CASHPILOT-BACKUP",
            "version": 1,
            "mode": "passphrase",
            "metadata": { "slug": "mysterium" },
        }))
        .unwrap();
        let mut bundle = (header.len() as u32).to_be_bytes().to_vec();
        bundle.extend_from_slice(&header);
        bundle.extend_from_slice(b"ciphertext");

        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let req = axum::http::Request::builder()
            .method(axum::http::Method::POST)
            .uri("/api/restore/upload")
            .body(Body::new(ChannelBody { rx }))
            .unwrap();

        let before = Utc::now().timestamp();
        let handle = tokio::spawn(async move { app.oneshot(req).await.unwrap() });
        tx.send(Ok(hyper::body::Frame::data(
            axum::body::Bytes::copy_from_slice(&bundle[..4]),
        )))
        .await
        .unwrap();

        // Wait until wall-clock seconds advance past `before` while the body is still streaming.
        while Utc::now().timestamp() < before + 2 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let after_delay = Utc::now().timestamp();
        assert!(after_delay >= before + 2);

        tx.send(Ok(hyper::body::Frame::data(
            axum::body::Bytes::copy_from_slice(&bundle[4..]),
        )))
        .await
        .unwrap();
        drop(tx);

        let resp = handle.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        assert_eq!(uploads.upload_count(), 1);
        let body_bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
        let body: Value = serde_json::from_slice(&body_bytes).unwrap();
        let upload_id = body["upload_id"].as_str().unwrap();
        let (entry, _guard) = uploads.acquire_inflight(upload_id, 0).unwrap();
        assert!(
            entry.created >= after_delay,
            "expected created ({}) >= after_delay ({}) (started at {})",
            entry.created,
            after_delay,
            before
        );
        assert!(entry.path.exists());
    }
}
