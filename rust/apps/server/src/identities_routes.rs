//! Live `ServerStore`-backed device identities and restore-upload routes.
//!
//! - `GET /api/identities` (`app/main.py:17902`)
//! - `POST /api/identities` (`app/main.py:17919`)
//! - `POST /api/identities/export` (`app/main.py:17966`)
//! - `POST /api/identities/{identity_id}/reveal` (`app/main.py:18015`)
//! - `DELETE /api/identities/{identity_id}` (`app/main.py:18094`)
//! - `GET /api/identities/reuse/{slug}` (`app/main.py:18237`)
//! - `POST /api/restore/upload` (`app/main.py:18539`)
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_backup::read_header;
use cashpilot_server_auth::{Principal, verify_password};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use ring::digest::{SHA256, digest};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    custom_services_routes::load_custom_service, live_routes, net_earnings_routes::add_audit_event,
};

const NODE_IDENTITY_MAX_COPY: i64 = 32;
const RESTORE_UPLOAD_MAX: usize = 65 * 1024 * 1024;
const RESTORE_UPLOAD_MAX_PENDING: usize = 4;

#[derive(Clone)]
struct IdentitiesState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
    pending_uploads: Arc<Mutex<BTreeMap<String, i64>>>,
}

fn error_json(status: StatusCode, detail: Value) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn catalog_identity_keys(svc: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(env) = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    let secrets: BTreeSet<&str> = env
        .iter()
        .filter(|v| v.get("secret").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|v| v.get("key").and_then(Value::as_str))
        .collect();
    for v in env {
        let Some(key) = v.get("key").and_then(Value::as_str) else {
            continue;
        };
        if key.is_empty() || secrets.contains(key) {
            continue;
        }
        let is_id = v
            .get("per_device")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || v.get("identifier")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if is_id {
            let label = v.get("label").and_then(Value::as_str).unwrap_or(key);
            out.insert(key.to_owned(), label.to_owned());
        }
    }
    out
}

fn manual_identity_error(label: &str, value: &str) -> Option<&'static str> {
    if label.is_empty() || label.len() > 80 || label.chars().any(|c| c.is_control()) {
        return Some("Field name must be 1 to 80 printable characters.");
    }
    if value.is_empty()
        || value.len() > 512
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Some("Value must be 1 to 512 non-whitespace printable characters.");
    }
    None
}

fn mask_value(val: &str) -> String {
    let chars: Vec<char> = val.chars().collect();
    if chars.len() <= 6 {
        return "*".repeat(chars.len().max(4));
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 3..].iter().collect();
    format!("{prefix}...{suffix}")
}

struct IdentityRow {
    id: i64,
    slug: String,
    worker_id: i64,
    instance: String,
    kind: String,
    name: String,
    value: String,
    source: String,
    status: String,
    first_seen: String,
    last_seen: String,
    retired_at: Option<String>,
}

type RawIdentityTuple = (
    i64,
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
);

fn load_identities(store: &ServerStore) -> Vec<IdentityRow> {
    let raw: Vec<RawIdentityTuple> = store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, slug, worker_id, instance, kind, name, value_encrypted, source, status, \
                 first_seen, last_seen, retired_at FROM device_identities ORDER BY id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ))
        }) {
            for row in rows.flatten() {
                out.push(row);
            }
        }
        out
    });
    raw.into_iter()
        .filter_map(
            |(
                id,
                slug,
                worker_id,
                instance,
                kind,
                name,
                enc,
                source,
                status,
                first_seen,
                last_seen,
                retired_at,
            )| {
                let value = store.fernet().decrypt_value(&enc).ok()?;
                Some(IdentityRow {
                    id,
                    slug,
                    worker_id,
                    instance,
                    kind,
                    name,
                    value,
                    source,
                    status,
                    first_seen,
                    last_seen,
                    retired_at,
                })
            },
        )
        .collect()
}

fn load_identity_by_id(store: &ServerStore, id: i64) -> Option<IdentityRow> {
    let row: Option<RawIdentityTuple> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT id, slug, worker_id, instance, kind, name, value_encrypted, source, status, \
                 first_seen, last_seen, retired_at FROM device_identities WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    });
    let (
        id,
        slug,
        worker_id,
        instance,
        kind,
        name,
        enc,
        source,
        status,
        first_seen,
        last_seen,
        retired_at,
    ) = row?;
    let value = store.fernet().decrypt_value(&enc).ok()?;
    Some(IdentityRow {
        id,
        slug,
        worker_id,
        instance,
        kind,
        name,
        value,
        source,
        status,
        first_seen,
        last_seen,
        retired_at,
    })
}

fn worker_name_map(store: &ServerStore) -> BTreeMap<i64, String> {
    store.with_connection(|conn| {
        let mut out = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT id, name FROM workers")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        {
            for (wid, name) in rows.flatten() {
                out.insert(
                    wid,
                    if name.is_empty() {
                        format!("worker {wid}")
                    } else {
                        name
                    },
                );
            }
        }
        out
    })
}

fn identity_view(row: &IdentityRow, worker_names: &BTreeMap<i64, String>) -> Value {
    let cat = live_routes::load_catalog();
    let svc_data = cat.get(&row.slug).map(|s| s.data());
    let service = svc_data
        .and_then(|d| d.get("name").and_then(Value::as_str))
        .unwrap_or(row.slug.as_str());
    let label = svc_data
        .and_then(|d| catalog_identity_keys(d).remove(&row.name))
        .unwrap_or_else(|| row.name.clone());
    let worker = worker_names
        .get(&row.worker_id)
        .cloned()
        .unwrap_or_else(|| format!("worker {}", row.worker_id));
    json!({
        "id": row.id,
        "slug": row.slug,
        "service": service,
        "worker_id": row.worker_id,
        "worker": worker,
        "copy": row.instance,
        "kind": row.kind,
        "key": row.name,
        "label": label,
        "masked": mask_value(&row.value),
        "source": row.source,
        "status": row.status,
        "first_seen": row.first_seen,
        "last_seen": row.last_seen,
        "retired_at": row.retired_at,
    })
}

fn verify_step_up(
    store: &ServerStore,
    principal: Option<&Principal>,
    password: &str,
    action: &str,
    target: &str,
) -> Result<(), Response> {
    let Some(p) = principal else {
        return Err(error_json(
            StatusCode::FORBIDDEN,
            json!({ "error": "step_up_failed", "message": "Authentication required." }),
        ));
    };
    let uid = p.uid;
    let stored_hash: Option<String> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT password FROM users WHERE id = ?1",
            params![uid],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    });
    let ok = stored_hash
        .as_deref()
        .is_some_and(|h| verify_password(password, h));
    if !ok {
        let _ = add_audit_event(store, action, target, "step_up_failed", Some(p), None, "");
        return Err(error_json(
            StatusCode::FORBIDDEN,
            json!({ "error": "step_up_failed", "message": "Incorrect password." }),
        ));
    }
    Ok(())
}

/// Port of `app/main.py:api_identities` (`GET /api/identities`).
async fn list_identities(State(state): State<IdentitiesState>) -> Response {
    let wnames = worker_name_map(&state.store);
    let views: Vec<Value> = load_identities(&state.store)
        .iter()
        .map(|r| identity_view(r, &wnames))
        .collect();
    (StatusCode::OK, Json(Value::Array(views))).into_response()
}

/// Port of `app/main.py:api_identity_add` (`POST /api/identities`).
async fn add_identity(
    State(state): State<IdentitiesState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let val: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(obj) = val.as_object() else {
        return error_json(
            StatusCode::BAD_REQUEST,
            json!("Give the service, field name, and ID."),
        );
    };
    let (Some(slug), Some(label_raw), Some(value_raw)) = (
        obj.get("slug").and_then(Value::as_str),
        obj.get("label").and_then(Value::as_str),
        obj.get("value").and_then(Value::as_str),
    ) else {
        return error_json(
            StatusCode::BAD_REQUEST,
            json!("Give the service, field name, and ID."),
        );
    };
    let Some(worker_id) = obj.get("worker_id").and_then(Value::as_i64) else {
        return error_json(StatusCode::BAD_REQUEST, json!("Pick a box."));
    };
    let copy = match obj.get("copy") {
        None | Some(Value::Null) => 1i64,
        Some(Value::String(s)) if s.is_empty() => 1i64,
        Some(Value::Number(n)) => match n.as_i64() {
            Some(c) if (1..=NODE_IDENTITY_MAX_COPY).contains(&c) => c,
            _ => {
                return error_json(
                    StatusCode::BAD_REQUEST,
                    json!(format!("Copy must be 1 to {NODE_IDENTITY_MAX_COPY}.")),
                );
            }
        },
        _ => {
            return error_json(
                StatusCode::BAD_REQUEST,
                json!(format!("Copy must be 1 to {NODE_IDENTITY_MAX_COPY}.")),
            );
        }
    };

    let mut label = label_raw.trim().to_owned();
    let value = value_raw.trim().to_owned();
    if let Some(msg) = manual_identity_error(&label, &value) {
        return error_json(StatusCode::BAD_REQUEST, json!(msg));
    }

    let cat = live_routes::load_catalog();
    let svc_data = cat.get(slug).map(|s| s.data());
    if svc_data.is_none() && load_custom_service(&state.store, slug).is_none() {
        return error_json(StatusCode::NOT_FOUND, json!("No such service."));
    }
    if let Some(data) = svc_data {
        let wanted = label
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        for (k, klabel) in catalog_identity_keys(data) {
            let norm_label = klabel
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if wanted == k.to_ascii_lowercase() || wanted == norm_label {
                label = k;
                break;
            }
        }
    }

    let worker_exists: bool = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT 1 FROM workers WHERE id = ?1",
            params![worker_id],
            |_| Ok(()),
        )
        .is_ok()
    });
    if !worker_exists {
        return error_json(StatusCode::NOT_FOUND, json!("No such box."));
    }

    let copy_str = copy.to_string();
    let existing = load_identities(&state.store);
    if existing.iter().any(|r| {
        r.slug == slug
            && r.worker_id == worker_id
            && r.instance == copy_str
            && r.name == label
            && r.value == value
    }) {
        return error_json(
            StatusCode::CONFLICT,
            json!("That ID is already listed for this service and box."),
        );
    }

    let Ok(enc) = state.store.fernet().encrypt_value(&value) else {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Encryption failed"),
        );
    };
    let row_id = match state.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status) \
             VALUES (?1, ?2, ?3, 'manual', ?4, ?5, 'manual', 'manual')",
            params![slug, worker_id, copy_str, label, enc],
        )?;
        Ok::<i64, rusqlite::Error>(conn.last_insert_rowid())
    }) {
        Ok(id) => id,
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!(format!("Database error: {e}")),
            );
        }
    };

    let actor = principal.as_ref().map(|Extension(p)| p);
    let _ = add_audit_event(
        &state.store,
        "identity_add",
        &format!("{slug}|{label}|copy {copy}"),
        "added",
        actor,
        Some(worker_id),
        "",
    );
    (StatusCode::OK, Json(json!({ "id": row_id }))).into_response()
}

/// Port of `app/main.py:api_identity_export` (`POST /api/identities/export`).
async fn export_identities(
    State(state): State<IdentitiesState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let val: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let password = val
        .get("step_up_password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if password.is_empty() {
        return error_json(
            StatusCode::FORBIDDEN,
            json!({
                "error": "step_up_required",
                "message": "The download holds every device id in full, and these ids let whoever has them claim the device. Enter your password to continue.",
            }),
        );
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    if let Err(resp) = verify_step_up(
        &state.store,
        actor,
        password,
        "export_identities",
        "device ids",
    ) {
        return resp;
    }

    let wnames = worker_name_map(&state.store);
    let rows_raw = load_identities(&state.store);
    let mut rows = Vec::with_capacity(rows_raw.len());
    for row in &rows_raw {
        let view = identity_view(row, &wnames);
        rows.push(json!({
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
        }));
    }
    if let Err(e) = add_audit_event(
        &state.store,
        "identity_export",
        "device ids",
        "exported",
        actor,
        None,
        &format!("{} rows", rows.len()),
    ) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, json!(e));
    }

    let exported_at = now_utc(state.fixed_now)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "exported_at": exported_at, "identities": rows })),
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Port of `app/main.py:api_identity_reveal` (`POST /api/identities/{identity_id}/reveal`).
async fn reveal_identity(
    State(state): State<IdentitiesState>,
    principal: Option<Extension<Principal>>,
    Path(identity_id): Path<i64>,
) -> Response {
    let Some(row) = load_identity_by_id(&state.store, identity_id) else {
        return error_json(StatusCode::NOT_FOUND, json!("No such device ID."));
    };
    if row.value.is_empty() {
        return error_json(StatusCode::NOT_FOUND, json!("No such device ID."));
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    if let Err(e) = add_audit_event(
        &state.store,
        "identity_reveal",
        &format!("{}|{}|copy {}", row.slug, row.name, row.instance),
        "revealed",
        actor,
        Some(row.worker_id),
        "",
    ) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, json!(e));
    }
    (StatusCode::OK, Json(json!({ "value": row.value }))).into_response()
}

/// Port of `app/main.py:api_identity_forget` (`DELETE /api/identities/{identity_id}`).
async fn forget_identity(
    State(state): State<IdentitiesState>,
    principal: Option<Extension<Principal>>,
    Path(identity_id): Path<i64>,
) -> Response {
    let Some(row) = load_identity_by_id(&state.store, identity_id) else {
        return error_json(StatusCode::NOT_FOUND, json!("No such device ID."));
    };
    if row.status == "active" && row.kind == "env" && row.source == "deploy" {
        return error_json(
            StatusCode::CONFLICT,
            json!("A box still runs with this ID; remove it from the box first."),
        );
    }
    if row.kind == "backup" && row.source == "pending" {
        return error_json(
            StatusCode::CONFLICT,
            json!("The worker did not answer the restore yet; wait before forgetting this hold."),
        );
    }
    if let Err(e) = state.store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM device_identities WHERE id = ?1",
            params![identity_id],
        )
    }) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!(format!("Database error: {e}")),
        );
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    let _ = add_audit_event(
        &state.store,
        "identity_forget",
        &format!("{}|{}|copy {}", row.slug, row.name, row.instance),
        "deleted",
        actor,
        Some(row.worker_id),
        "",
    );
    (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
}

#[derive(Deserialize)]
struct ReuseQuery {
    #[serde(default)]
    key: String,
    worker_id: Option<i64>,
}

/// Port of `app/main.py:api_identity_reuse` (`GET /api/identities/reuse/{slug}`).
async fn reuse_identities(
    State(state): State<IdentitiesState>,
    Path(slug): Path<String>,
    Query(q): Query<ReuseQuery>,
) -> Response {
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return error_json(
            StatusCode::NOT_FOUND,
            json!("This field keeps no device ids"),
        );
    };
    let id_keys = catalog_identity_keys(svc.data());
    if q.key.is_empty() || !id_keys.contains_key(&q.key) {
        return error_json(
            StatusCode::NOT_FOUND,
            json!("This field keeps no device ids"),
        );
    }
    let wnames = worker_name_map(&state.store);
    let all = load_identities(&state.store);
    let mut seen = BTreeSet::new();
    let mut offers = Vec::new();
    for row in &all {
        if row.slug != slug || row.name != q.key {
            continue;
        }
        let eligible = (row.kind == "env" && row.source == "deploy" && row.status == "retired")
            || (row.kind == "manual" && row.source == "manual" && row.status == "manual");
        if !eligible || row.value.is_empty() || !seen.insert(row.value.clone()) {
            continue;
        }
        let in_use_on: Vec<String> = all
            .iter()
            .filter(|other| {
                other.slug == slug
                    && other.name == q.key
                    && other.value == row.value
                    && other.status == "active"
                    && Some(other.worker_id) != q.worker_id
            })
            .map(|other| {
                wnames
                    .get(&other.worker_id)
                    .cloned()
                    .unwrap_or_else(|| format!("worker {}", other.worker_id))
            })
            .collect();
        let mut view = identity_view(row, &wnames);
        if let Some(obj) = view.as_object_mut() {
            obj.insert("in_use_on".to_owned(), json!(in_use_on));
        }
        offers.push(view);
    }
    (StatusCode::OK, Json(Value::Array(offers))).into_response()
}

/// Port of `app/main.py:api_restore_upload` (`POST /api/restore/upload`).
async fn restore_upload(
    State(state): State<IdentitiesState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Ok(guard) = state.pending_uploads.lock()
        && guard.len() >= RESTORE_UPLOAD_MAX_PENDING
    {
        return error_json(
            StatusCode::TOO_MANY_REQUESTS,
            json!("Too many backup files are waiting to be restored."),
        );
    }
    if let Some(cl) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        && cl > RESTORE_UPLOAD_MAX
    {
        return error_json(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!("File is larger than any backup CashPilot creates."),
        );
    }
    if body.len() > RESTORE_UPLOAD_MAX {
        return error_json(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!("File is larger than any backup CashPilot creates."),
        );
    }

    let hdr = match read_header(&body) {
        Ok(h) => h,
        Err(e) => return error_json(StatusCode::BAD_REQUEST, json!(e.to_string())),
    };
    if hdr.mode != "passphrase" {
        return error_json(
            StatusCode::BAD_REQUEST,
            json!(
                "This file is sealed to a key, not a passphrase. Its private key never goes through the dashboard: restore it with the command line steps in the backup guide."
            ),
        );
    }
    let slug = hdr
        .metadata
        .as_ref()
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return error_json(
            StatusCode::BAD_REQUEST,
            json!(format!("Unknown service '{slug}' in backup header.")),
        );
    };
    let service_name = svc
        .data()
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(slug.as_str());

    let sha256 = hex::encode(digest(&SHA256, &body).as_ref());
    let upload_id = format!("up-{}", &sha256[..24]);
    let now_ts = now_utc(state.fixed_now).timestamp();
    if let Ok(mut guard) = state.pending_uploads.lock() {
        guard.insert(upload_id.clone(), now_ts);
    }

    let workers_list = state.store.list_workers().unwrap_or_default();
    let workers_view: Vec<Value> = workers_list
        .iter()
        .map(|w| {
            let plain_http = w.url.starts_with("http://");
            json!({
                "id": w.id,
                "name": w.name,
                "ok": w.status == "online",
                "why": if w.status == "online" { "" } else { "offline" },
                "plain_http": plain_http,
            })
        })
        .collect();

    (
        StatusCode::OK,
        Json(json!({
            "upload_id": upload_id,
            "slug": slug,
            "service": service_name,
            "container": format!("cashpilot-{slug}"),
            "bytes": body.len(),
            "sha256": sha256,
            "known": false,
            "live_ids": [],
            "live_on": [],
            "runs_on": [],
            "creates": [],
            "history": [],
            "workers": workers_view,
        })),
    )
        .into_response()
}

pub fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    let state = IdentitiesState {
        store,
        fixed_now,
        pending_uploads: Arc::new(Mutex::new(BTreeMap::new())),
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
        .route(
            "/api/restore/upload",
            post(restore_upload).layer(DefaultBodyLimit::max(RESTORE_UPLOAD_MAX + 1024)),
        )
        .with_state(state)
}
