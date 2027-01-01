//! Live `ServerStore` + `Catalog`-backed metadata, disclosure, import drafts,
//! state-backup confirmation, image-update settings, and activity toggle/delete routes.
//!
//! - `GET /api/collectors/meta` (`app/main.py:15075`)
//! - `GET /api/services/{slug}/disclosure` (`app/main.py:13055`)
//! - `GET /api/disclosure/coverage` (`app/main.py:13950`)
//! - `GET /api/services/{slug}/deploy-risk` (`app/main.py:13903`)
//! - `GET /api/import/drafts` (`app/routers/importers.py:210`)
//! - `DELETE /api/import/drafts/{slug}` (`app/routers/importers.py:219`)
//! - `POST /api/payout-registry/{slug}/backup-confirm` (`app/main.py:14007`)
//! - `DELETE /api/payout-registry/{slug}/backup-confirm` (`app/main.py:14022`)
//! - `GET /api/image-updates` (`app/main.py:17233`)
//! - `PUT /api/image-updates` (`app/main.py:17282`)
//! - `POST /api/activity/settings` (`app/routers/activity.py:142`)
//! - `POST /api/activity/delete` (`app/routers/activity.py:166`)
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::pycompat::internal_server_error;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_server_auth::request_messages;
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};

use cashpilot_server_auth::GuardDeferred;

use crate::live_routes;

/// Exact collector argument table from `app/collectors/__init__.py:_COLLECTOR_ARGS`.
const COLLECTOR_ARGS: &[(&str, &[&str])] = &[
    ("2miners-etc", &["address"]),
    ("anyone-protocol", &["fingerprints"]),
    ("bitping", &["email", "password"]),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("earnapp", &["oauth_token"]),
    ("earnfm", &["email", "password"]),
    ("grass", &["access_token"]),
    ("herominers-kas", &["address"]),
    ("herominers-prl", &["address"]),
    ("herominers-quantus", &["address"]),
    ("honeygain", &["email", "password"]),
    ("idlepay", &["email", "password"]),
    ("iproyal", &["email", "password"]),
    ("mysterium", &["email", "password"]),
    ("ocean", &["address"]),
    ("packetstream", &["auth_token"]),
    ("proxyrack", &["api_key"]),
    ("repocket", &["email", "password"]),
    ("salad", &["auth_cookie"]),
    ("storj", &["?api_url"]),
    ("supportxmr", &["address"]),
    ("traffmonetizer", &["token"]),
    ("unmineable", &["address", "coin"]),
];

/// Secret argument suffixes matching `app/database.py:SECRET_CONFIG_KEYS`.
const SECRET_ARGS: &[&str] = &[
    "password",
    "oauth_token",
    "token",
    "api_key",
    "auth_token",
    "access_token",
    "session_cookie",
    "remember_web",
    "xsrf_token",
    "auth_cookie",
];

/// 3.x `constants.UNDEPLOYABLE_STATUSES` (app/constants.py:54).
const UNDEPLOYABLE_STATUSES: &[&str] = &["broken", "dead", "dropped"];
const IMAGE_UPDATES_KEY: &str = "image_updates";
const IMAGE_UPDATES_DEFAULT_HOUR: i64 = 4;
const IMAGE_UPDATES_SETTLE_SECONDS: i64 = 120;

#[derive(Clone)]
struct MetaState {
    store: Arc<ServerStore>,
    actions: crate::action_routes::ActionState,
    activity: crate::activity::Rounds,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

/// 3.x `t(key, **params)` in the request's language.
pub(crate) fn tr(headers: &HeaderMap, key: &str, params: &Value) -> String {
    request_messages(headers).t(key, params)
}

/// `HTTPException(status, detail=t(key, **params))`.
pub(crate) fn t_detail(
    headers: &HeaderMap,
    status: StatusCode,
    key: &str,
    params: &Value,
) -> Response {
    (status, Json(json!({ "detail": tr(headers, key, params) }))).into_response()
}

fn title_case_arg(arg_name: &str) -> String {
    arg_name
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Port of `app/main.py:api_collectors_meta` (`GET /api/collectors/meta`).
async fn get_collectors_meta(State(state): State<MetaState>) -> Response {
    let cat = live_routes::load_catalog();
    let Ok((waiting, deployed)) = state.store.with_connection(|conn| -> rusqlite::Result<_> {
        let mut waiting = BTreeSet::new();
        let mut stmt = conn
            .prepare("SELECT key FROM config WHERE key LIKE '\\_import\\_waiting:%' ESCAPE '\\'")?;
        for key in stmt.query_map([], |r| r.get::<_, String>(0))? {
            if let Some(slug) = key?.strip_prefix("_import_waiting:") {
                waiting.insert(slug.to_owned());
            }
        }
        let mut stmt =
            conn.prepare("SELECT slug FROM deployments WHERE status IS NOT 'external'")?;
        let mut deployed = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let workers = crate::placement::list_workers_read(conn)?;
        deployed.extend(
            crate::placement::worker_containers(&workers)
                .into_iter()
                .map(|c| c.slug),
        );
        Ok((waiting, deployed))
    }) else {
        return internal_server_error();
    };

    let mut meta = Vec::new();
    for &(slug, args) in COLLECTOR_ARGS {
        let svc = cat.get(slug);
        if let Some(s) = svc
            && s.data()
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|st| UNDEPLOYABLE_STATUSES.contains(&st))
        {
            // 3.x `get_config()`: secret values decrypted; a saved value is a non-empty one.
            let mut has_saved = false;
            for arg in args {
                let key = format!("{slug}_{}", arg.trim_start_matches('?'));
                let Ok(value) = state.store.get_config(&key) else {
                    return internal_server_error();
                };
                has_saved |= value.is_some_and(|v| !v.is_empty());
            }
            if !deployed.contains(slug) && !has_saved {
                continue;
            }
        }
        let name = svc
            .and_then(|s| s.data().get("name").and_then(Value::as_str))
            .unwrap_or(slug);
        let fields: Vec<Value> = args
            .iter()
            .map(|arg| {
                let optional = arg.starts_with('?');
                let arg_name = arg.trim_start_matches('?');
                json!({
                    "key": format!("{slug}_{arg_name}"),
                    "label": title_case_arg(arg_name),
                    "secret": SECRET_ARGS.contains(&arg_name),
                    "required": !optional,
                })
            })
            .collect();
        let currency = svc
            .and_then(|s| s.data().get("payment"))
            .and_then(|p| p.get("currency"))
            .and_then(Value::as_str)
            .unwrap_or("USD");
        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(slug));
        entry.insert("name".to_owned(), json!(name));
        entry.insert("fields".to_owned(), Value::Array(fields));
        entry.insert("currency".to_owned(), json!(currency));
        if let Some(hint) = svc
            .and_then(|s| s.data().get("collector"))
            .and_then(|c| c.get("credential_hint"))
            .and_then(Value::as_str)
            .filter(|h| !h.is_empty())
        {
            entry.insert("hint".to_owned(), json!(hint));
        }
        if waiting.contains(slug) {
            entry.insert("waiting".to_owned(), json!(true));
        }
        meta.push(Value::Object(entry));
    }
    (StatusCode::OK, Json(Value::Array(meta))).into_response()
}

/// Port of `app/main.py:api_service_disclosure` (`GET /api/services/{slug}/disclosure`).
async fn get_service_disclosure(Path(slug): Path<String>, headers: HeaderMap) -> Response {
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.unknown_service",
            &json!({ "slug": slug }),
        );
    };
    let messages = request_messages(&headers);
    let body = cashpilot_deployment_api::disclosure(svc.data(), messages);
    (StatusCode::OK, Json(body)).into_response()
}

/// Port of `app/main.py:api_disclosure_coverage` (`GET /api/disclosure/coverage`).
async fn get_disclosure_coverage() -> Response {
    let cat = live_routes::load_catalog();
    let body = cashpilot_deployment_api::coverage(cat.services().iter().map(|s| s.data()));
    (StatusCode::OK, Json(body)).into_response()
}

/// Port of `app/main.py:api_deploy_risk` (`GET /api/services/{slug}/deploy-risk`).
async fn get_service_deploy_risk(Path(slug): Path<String>, headers: HeaderMap) -> Response {
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.unknown_service",
            &json!({ "slug": slug }),
        );
    };
    let messages = request_messages(&headers);
    let body = cashpilot_deployment_api::deploy_risk(svc.data(), messages);
    (StatusCode::OK, Json(body)).into_response()
}

/// Port of `app/routers/importers.py:api_import_drafts` (`GET /api/import/drafts`).
async fn get_import_drafts(State(state): State<MetaState>) -> Response {
    let cat = live_routes::load_catalog();
    let Ok(drafts) = state.store.with_connection(|conn| -> rusqlite::Result<_> {
        let mut stmt = conn.prepare(
            "SELECT slug, source, env_encrypted, imported_at FROM import_drafts ORDER BY slug",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (slug, source, enc, imported_at) = row?;
            let Some(map) = decrypted_object(&state.store, &enc) else {
                continue;
            };
            let mut keys: Vec<String> = map.keys().cloned().collect();
            keys.sort();
            let name = cat
                .get(&slug)
                .and_then(|s| s.data().get("name").and_then(Value::as_str))
                .unwrap_or(&slug)
                .to_owned();
            out.push(json!({
                "slug": slug,
                "source": source,
                "imported_at": imported_at,
                "keys": keys,
                "name": name,
            }));
        }
        Ok(out)
    }) else {
        return internal_server_error();
    };
    (StatusCode::OK, Json(Value::Array(drafts))).into_response()
}

/// Port of `app/routers/importers.py:api_import_draft_forget` (`DELETE /api/import/drafts/{slug}`).
async fn delete_import_draft(
    State(state): State<MetaState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Response {
    let deleted = state.store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM import_drafts WHERE slug = ?1",
            rusqlite::params![slug],
        )
    });
    match deleted {
        Ok(0) => t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.nothing_imported_service",
            &json!({}),
        ),
        Ok(_) => (StatusCode::OK, Json(json!({ "status": "forgotten" }))).into_response(),
        Err(e) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("delete import draft: {e}"),
        ),
    }
}

/// 3.x `payout_registry.critical_state(svc)` is non-empty: a critical volume
/// (a dict) with a truthy `target`.
fn has_critical_state(svc: &cashpilot_catalog::Service) -> bool {
    svc.data()
        .get("docker")
        .and_then(|d| d.get("critical_volumes"))
        .and_then(Value::as_array)
        .is_some_and(|vols| {
            vols.iter()
                .any(|v| v.is_object() && crate::placement::truthy(v.get("target")))
        })
}

/// 3.x `payout_registry.state_ids(workers)[(worker_id, slug)]`: the last
/// non-empty string `state_id` among that worker's containers of `slug`.
fn reported_state_id(
    workers: &[crate::placement::Worker],
    worker_id: i64,
    slug: &str,
) -> Option<String> {
    let w = workers.iter().find(|w| w.id == worker_id)?;
    w.listed
        .iter()
        .filter(|c| {
            c.get("slug")
                .is_some_and(|s| crate::placement::truthy(Some(s)))
        })
        .filter(|c| c.get("slug").and_then(Value::as_str) == Some(slug))
        .filter_map(|c| c.get("state_id").and_then(Value::as_str))
        .rfind(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Port of `app/main.py:api_backup_confirm` (`POST /api/payout-registry/{slug}/backup-confirm`).
async fn post_backup_confirm(
    State(state): State<MetaState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let t = |status, key| t_detail(&headers, status, key, &json!({}));
    // 3.x `_json_object`: `request.json()`, anything but an object is refused.
    let Some(text) = crate::pycompat::py_decode_json_bytes(&body) else {
        return t(StatusCode::BAD_REQUEST, "api.expected_json_object");
    };
    // _json_object catches ValueError, but RecursionError reaches Starlette.
    let obj = match crate::pycompat::py_json_loads(&text) {
        Ok(crate::pycompat::PyVal::Dict(obj)) => obj,
        Err(crate::pycompat::JsonError::RecursionLimit) => {
            return crate::pycompat::internal_server_error();
        }
        _ => return t(StatusCode::BAD_REQUEST, "api.expected_json_object"),
    };
    // 3.x `_backup_box`.
    let cat = live_routes::load_catalog();
    if !cat.get(&slug).is_some_and(has_critical_state) {
        return t(
            StatusCode::NOT_FOUND,
            "api.service_keeps_no_irreplaceable_state",
        );
    }
    let Some(crate::pycompat::PyVal::Int(worker_id)) = crate::pycompat::dict_get(&obj, "worker_id")
    else {
        return t(StatusCode::BAD_REQUEST, "api.worker_id_must_number");
    };
    let Ok(workers) = state
        .store
        .with_connection(crate::placement::list_workers_read)
    else {
        return crate::pycompat::internal_server_error();
    };
    let Some(worker_id) = worker_id.small.filter(|id| {
        crate::placement::runs_on(&workers, &slug)
            .iter()
            .any(|r| r.worker_id == *id && !r.android)
    }) else {
        return t(StatusCode::NOT_FOUND, "api.box_does_not_run_service");
    };
    let state_id = reported_state_id(&workers, worker_id, &slug);
    let saved = state.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO state_backups (slug, worker_id, state_id, method, confirmed_at) \
             VALUES (?1, ?2, ?3, 'manual', datetime('now')) \
             ON CONFLICT (slug, worker_id) DO UPDATE SET state_id = excluded.state_id, \
             method = excluded.method, confirmed_at = excluded.confirmed_at",
            rusqlite::params![slug, worker_id, state_id],
        )
    });
    if saved.is_err() {
        return crate::pycompat::internal_server_error();
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

/// Port of `app/main.py:api_backup_unconfirm` (`DELETE /api/payout-registry/{slug}/backup-confirm`).
async fn delete_backup_confirm(
    State(state): State<MetaState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    // 3.x: `int(request.query_params.get("worker_id", ""))`, Python's builtin int().
    let raw = crate::pycompat::query_value(query.as_deref(), "worker_id").unwrap_or_default();
    let Some(worker_id) = crate::pycompat::py_int_builtin(&raw) else {
        return t_detail(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.worker_id_must_number",
            &json!({}),
        );
    };
    let Some(worker_id) = worker_id.small else {
        return crate::pycompat::internal_server_error();
    };
    let cleared = state.store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM state_backups WHERE slug = ?1 AND worker_id = ?2",
            rusqlite::params![slug, worker_id],
        )
    });
    if cleared.is_err() {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to clear state backup confirmation",
        );
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

// Deserialize as Value first: serde_json::Map also accepts JSON null as an empty map.
fn stored_object(raw: &str) -> rusqlite::Result<Map<String, Value>> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(crate) fn image_settings(store: &ServerStore) -> rusqlite::Result<Value> {
    let raw: Option<String> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT value FROM config WHERE key=?1",
            [IMAGE_UPDATES_KEY],
            |r| r.get(0),
        )
        .optional()
    })?;
    let data = raw
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    Ok(parse_image_update_settings(&data))
}

fn parse_image_update_settings(data: &Value) -> Value {
    let obj = data.as_object();
    let mode = obj
        .and_then(|o| o.get("mode"))
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "off" | "notify" | "auto"))
        .unwrap_or("off");
    let hour = obj
        .and_then(|o| o.get("hour"))
        .and_then(|v| if v.is_boolean() { None } else { v.as_i64() })
        .filter(|h| (0..=23).contains(h))
        .unwrap_or(IMAGE_UPDATES_DEFAULT_HOUR);
    let filter_overrides = |v: Option<&Value>| -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(Value::Object(m)) = v {
            for (k, val) in m {
                if let Some(s) = val.as_str()
                    && matches!(s, "off" | "notify" | "auto")
                {
                    out.insert(k.clone(), json!(s));
                }
            }
        }
        out
    };
    let workers = filter_overrides(obj.and_then(|o| o.get("workers")));
    let services = filter_overrides(obj.and_then(|o| o.get("services")));
    let mut out = Map::new();
    out.insert("mode".to_owned(), json!(mode));
    out.insert("hour".to_owned(), json!(hour));
    out.insert("workers".to_owned(), Value::Object(workers));
    out.insert("services".to_owned(), Value::Object(services));
    if obj.and_then(|o| o.get("offer")) == Some(&Value::Bool(true)) {
        out.insert("offer".to_owned(), json!(true));
    }
    if let Some(last_run) = obj.and_then(|o| o.get("last_run")).and_then(Value::as_str) {
        out.insert("last_run".to_owned(), json!(last_run));
    }
    Value::Object(out)
}

const IMAGE_UPDATE_FEATURE: &str = "image_updates";

fn decrypted_object(store: &ServerStore, blob: &str) -> Option<Map<String, Value>> {
    let plain = store.fernet().decrypt_value(blob).ok()?;
    stored_object(&plain).ok()
}

pub(crate) fn custom_service_names(
    store: &ServerStore,
    conn: &rusqlite::Connection,
) -> rusqlite::Result<BTreeMap<String, Value>> {
    let mut stmt =
        conn.prepare("SELECT slug, definition_encrypted FROM custom_services ORDER BY slug")?;
    let mut names = BTreeMap::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let slug: String = row.get(0)?;
        if let Some(mut definition) = decrypted_object(store, &row.get::<_, String>(1)?) {
            names.insert(slug, definition.remove("name").unwrap_or(Value::Null));
        }
    }
    Ok(names)
}

/// `custom_names.get(slug) or catalog name or slug`.
pub(crate) fn image_service_name(custom: &BTreeMap<String, Value>, slug: &str) -> String {
    if let Some(v) = custom
        .get(slug)
        .filter(|v| crate::placement::truthy(Some(v)))
    {
        return crate::placement::py_str(v);
    }
    live_routes::load_catalog()
        .get(slug)
        .and_then(|s| s.data().get("name"))
        .filter(|v| crate::placement::truthy(Some(v)))
        .map_or_else(|| slug.to_owned(), crate::placement::py_str)
}

pub(crate) struct ImageWorker {
    pub id: i64,
    name: String,
    pub online: bool,
    info: Value,
    pub targets: Option<Vec<String>>,
}

/// A malformed JSON inventory contributes no targets, just as _safe_json
/// does in 3.x. A failure to enumerate the workers aborts the whole read.
pub(crate) fn image_workers(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<ImageWorker>> {
    let mut stmt = conn.prepare(
        "SELECT id, COALESCE(NULLIF(name,''), CAST(id AS TEXT)), status IS 'online',
         system_info, containers FROM workers ORDER BY name",
    )?;
    stmt.query_map([], |row| {
        let decode = |i: usize| -> rusqlite::Result<Value> {
            Ok(row
                .get::<_, Option<String>>(i)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default())
        };
        let info = decode(3)?;
        let listed = decode(4)?;
        Ok(ImageWorker {
            id: row.get(0)?,
            name: row.get(1)?,
            online: row.get(2)?,
            targets: image_update_targets(&info, listed.as_array().map_or(&[], Vec::as_slice)),
            info,
        })
    })?
    .collect()
}

/// 3.x `_image_update_targets({**w, "status": "online"})`: the services a box
/// lists as CashPilot's own copies, or `None` when it cannot update.
fn image_update_targets(info: &Value, listed: &[Value]) -> Option<Vec<String>> {
    if crate::placement::is_desktop(info) {
        return None;
    }
    let features = info.get("features").and_then(Value::as_array);
    if !features.is_some_and(|f| f.iter().any(|v| v.as_str() == Some(IMAGE_UPDATE_FEATURE))) {
        return None;
    }
    let cat = crate::live_routes::load_catalog();
    let mut slugs: BTreeSet<String> = BTreeSet::new();
    for entry in listed.iter().filter_map(Value::as_object) {
        // constants.CASHPILOT_DEPLOYED
        if matches!(
            entry.get("deployed_by").and_then(Value::as_str),
            Some("worker" | "direct")
        ) {
            let slug = crate::placement::container_slug(entry);
            if !slug.is_empty() && !cat.is_discontinued(&slug) {
                slugs.insert(slug);
            }
        }
    }
    Some(slugs.into_iter().collect())
}

/// Port of `app/main.py:api_image_updates` (`GET /api/image-updates`).
async fn get_image_updates(State(state): State<MetaState>) -> Response {
    let Ok(settings) = image_settings(&state.store) else {
        return internal_server_error();
    };

    let loaded = state.store.with_connection(|conn| -> rusqlite::Result<_> {
        let custom = custom_service_names(&state.store, conn)?;
        let mut workers = Vec::new();
        let mut names: BTreeMap<i64, String> = BTreeMap::new();
        let mut services: BTreeMap<String, String> = BTreeMap::new();
        for w in image_workers(conn)? {
            let info = &w.info;
            let targets = w.targets;
            names.insert(w.id, w.name.clone());
            workers.push(json!({
                "id": w.id,
                "name": w.name,
                "online": w.online,
                "desktop": crate::placement::is_desktop(info),
                "supported": targets.is_some(),
                "docker": info.get("docker_available") != Some(&Value::Bool(false)),
            }));
            for slug in targets.unwrap_or_default() {
                let name = image_service_name(&custom, &slug);
                services.insert(slug, name);
            }
        }
        let mut services: Vec<(String, String)> = services.into_iter().collect();
        services.sort_by_key(|(_, name)| name.to_lowercase());
        let services: Vec<Value> = services
            .into_iter()
            .map(|(slug, name)| json!({ "slug": slug, "name": name }))
            .collect();

        let mut stmt = conn.prepare(
            "SELECT created_at, worker_id, slug, result, old_digest, new_digest, detail \
             FROM image_updates ORDER BY id DESC LIMIT 200",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?;
        let mut history = Vec::new();
        for row in rows {
            let (created_at, worker_id, slug, result, old_digest, new_digest, detail) = row?;
            history.push(json!({
                "created_at": created_at,
                "worker_id": worker_id,
                "slug": slug,
                "result": result,
                "old_digest": old_digest,
                "new_digest": new_digest,
                "detail": detail,
                "worker": names.get(&worker_id).cloned().unwrap_or_else(|| worker_id.to_string()),
                "service": image_service_name(&custom, &slug),
            }));
        }
        Ok((workers, services, history))
    });
    let Ok((workers, services, history)) = loaded else {
        return crate::pycompat::internal_server_error();
    };

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "settings": settings,
            "settle_seconds": IMAGE_UPDATES_SETTLE_SECONDS,
            "workers": workers,
            "services": services,
            "history": history,
            "running": state.actions.images.running(),
        })),
    )
        .into_response()
}

/// One `dict[str, Literal["off", "notify", "auto"] | None] = {}` field.
fn override_field(
    model: &crate::pycompat::Model<'_>,
    name: &str,
    errs: &mut crate::pycompat::Errors,
) -> Option<Vec<(String, Option<String>)>> {
    use crate::pycompat::PyVal;
    let Some(v) = model.raw(name) else {
        return Some(Vec::new());
    };
    let PyVal::Dict(pairs) = v else {
        crate::pycompat::dict_type_at(v, &["body", name], errs);
        return None;
    };
    let mut out = Vec::new();
    let mut ok = true;
    for (key, val) in pairs {
        if *val == PyVal::Null {
            out.push((key.clone(), None));
            continue;
        }
        match crate::pycompat::literal_at(
            val,
            &["body", name, key],
            &["off", "notify", "auto"],
            errs,
        ) {
            Some(mode) => out.push((key.clone(), Some(mode))),
            None => ok = false,
        }
    }
    ok.then_some(out)
}

/// Port of `app/main.py:api_set_image_updates` (`PUT /api/image-updates`).
/// The owner guard is a dependency: the middleware refuses before validation.
async fn put_image_updates(
    State(state): State<MetaState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    use crate::pycompat::{Body, Dumps, Errors, Model, PyVal, json_body, py_dumps};
    let mut errs = Errors::new();
    let body = match json_body(&headers, &bytes, &mut errs) {
        Body::Object(d) => Some(d),
        Body::Invalid => None,
        Body::Reject(resp) => return resp,
    };
    let parsed = body.as_ref().map(|d| {
        let m = Model::new(d);
        let mode = m.required("mode", &mut errs).and_then(|v| {
            crate::pycompat::literal_at(v, &["body", "mode"], &["off", "notify", "auto"], &mut errs)
        });
        let hour = m
            .int("hour", &mut errs)
            .filter(|h| crate::pycompat::bounds_at(h, &["body", "hour"], 0, 23, &mut errs));
        let workers = override_field(&m, "workers", &mut errs);
        let services = override_field(&m, "services", &mut errs);
        (mode, hour, workers, services)
    });
    let (Some((Some(mode), Some(hour), Some(workers), Some(services))), true) =
        (parsed, errs.is_empty())
    else {
        return errs.into_response();
    };
    let keep = |pairs: Vec<(String, Option<String>)>| -> PyVal {
        PyVal::Dict(
            pairs
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k, PyVal::Str(v))))
                .collect(),
        )
    };
    let mut settings: Vec<(String, PyVal)> = vec![
        ("mode".into(), PyVal::Str(mode)),
        ("hour".into(), PyVal::Int(hour.clone())),
        ("workers".into(), keep(workers)),
        ("services".into(), keep(services)),
    ];
    let parsed = {
        let _guard = state.actions.images.settings.lock().unwrap();
        let Ok(current) = image_settings(&state.store) else {
            return internal_server_error();
        };
        if let Some(last_run) = current.get("last_run").and_then(Value::as_str) {
            settings.push(("last_run".into(), PyVal::Str(last_run.to_owned())));
        }
        let serialized = py_dumps(&PyVal::Dict(settings), Dumps::SortedStorage);
        let Ok(data) = serde_json::from_str(&serialized) else {
            return internal_server_error();
        };
        if state
            .store
            .set_config(IMAGE_UPDATES_KEY, &serialized)
            .is_err()
        {
            return internal_server_error();
        }
        parse_image_update_settings(&data)
    };
    // Settings have committed. The bell can retry without losing either map.
    crate::action_routes::images::refresh(&state.actions, Default::default());
    (StatusCode::OK, Json(json!({ "settings": parsed }))).into_response()
}

fn find_activity_worker(
    store: &ServerStore,
    worker_id: &crate::pycompat::PyInt,
) -> rusqlite::Result<Option<(i64, String)>> {
    let Some(id) = worker_id.small else {
        return Ok(None);
    };
    let workers = store.with_connection(crate::placement::list_workers_read)?;
    let Some(w) = workers
        .into_iter()
        .find(|w| w.id == id && !crate::placement::is_android(&w.info))
    else {
        return Ok(None);
    };
    let owner = match w.client_id.as_deref() {
        Some(cid) if !cid.is_empty() => cid.to_owned(),
        _ if w.id != 0 => w.id.to_string(),
        _ => String::new(),
    };
    Ok(Some((w.id, format!("worker_{owner}_activity"))))
}

/// 3.x `database.delete_activity`: its own connection with `secure_delete`, one
/// `BEGIN IMMEDIATE` transaction over the tables (a failure deletes nothing),
/// then a WAL checkpoint.
fn delete_activity(store: &ServerStore, worker_id: i64, raw_only: bool) -> rusqlite::Result<usize> {
    let tables: &[&str] = if raw_only {
        &["activity_dest_raw"]
    } else {
        &["activity_dest_raw", "activity_samples", "activity_hourly"]
    };
    let run = |conn: &mut rusqlite::Connection| -> rusqlite::Result<usize> {
        conn.pragma_update(None, "secure_delete", "ON")?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut total = 0usize;
        for table in tables {
            total += tx.execute(
                &format!("DELETE FROM {table} WHERE worker_id = ?1"),
                rusqlite::params![worker_id],
            )?;
        }
        tx.commit()?;
        // A busy or failed checkpoint is only logged in 3.x.
        if conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        }) != Ok(0)
        {
            eprintln!("Activity purge committed with WAL checkpoint pending");
        }
        Ok(total)
    };
    match store.db_path() {
        Some(path) => {
            let mut conn = rusqlite::Connection::open(path)?;
            conn.busy_timeout(std::time::Duration::from_secs(30))?;
            run(&mut conn)
        }
        None => store.with_connection_mut(|conn| {
            let result = run(conn);
            conn.pragma_update(None, "secure_delete", "OFF")?;
            result
        }),
    }
}

/// Port of `app/routers/activity.py:api_activity_settings` (`POST /api/activity/settings`).
/// FastAPI validates the body before the in-handler owner guard.
async fn post_activity_settings(
    State(state): State<MetaState>,
    deferred: Option<axum::Extension<GuardDeferred>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    use crate::pycompat::{Body, Errors, Model, json_body};
    let mut errs = Errors::new();
    let body = match json_body(&headers, &bytes, &mut errs) {
        Body::Object(d) => Some(d),
        Body::Invalid => None,
        Body::Reject(resp) => return resp,
    };
    let fields = body.as_ref().map(|d| {
        let m = Model::new(d);
        (m.int("worker_id", &mut errs), m.bool("enabled", &mut errs))
    });
    let (Some((Some(worker_id), Some(enabled))), true) = (fields, errs.is_empty()) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(worker) = find_activity_worker(&state.store, &worker_id) else {
        return internal_server_error();
    };
    let Some((wid, key)) = worker else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.worker_not_found",
            &json!({}),
        );
    };
    if state
        .store
        .set_config(&key, if enabled { "true" } else { "false" })
        .is_err()
    {
        return crate::pycompat::internal_server_error();
    }
    // Off deletes the raw addresses; a failed delete is reported as null, the
    // switch stays off. 3.x `activity_ui.LAST_STATUS` is in-process only.
    let deleted_raw: Value = if enabled {
        json!(0)
    } else {
        let store = state.store.clone();
        state
            .activity
            .purge(wid, true, move || delete_activity(&store, wid, true))
            .await
            .map_or(Value::Null, |n| json!(n))
    };
    (
        StatusCode::OK,
        Json(json!({
            "worker_id": wid,
            "enabled": enabled,
            "deleted_raw": deleted_raw,
        })),
    )
        .into_response()
}

/// Port of `app/routers/activity.py:api_activity_delete` (`POST /api/activity/delete`).
async fn post_activity_delete(
    State(state): State<MetaState>,
    deferred: Option<axum::Extension<GuardDeferred>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    use crate::pycompat::{Body, Errors, Model, json_body};
    let mut errs = Errors::new();
    let body = match json_body(&headers, &bytes, &mut errs) {
        Body::Object(d) => Some(d),
        Body::Invalid => None,
        Body::Reject(resp) => return resp,
    };
    let worker_id = body
        .as_ref()
        .and_then(|d| Model::new(d).int("worker_id", &mut errs));
    let (Some(worker_id), true) = (worker_id, errs.is_empty()) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(worker) = find_activity_worker(&state.store, &worker_id) else {
        return internal_server_error();
    };
    let Some((wid, _)) = worker else {
        return t_detail(
            &headers,
            StatusCode::NOT_FOUND,
            "api.worker_not_found",
            &json!({}),
        );
    };
    let store = state.store.clone();
    match state
        .activity
        .purge(wid, false, move || delete_activity(&store, wid, false))
        .await
    {
        Ok(n) => Json(json!({ "worker_id": wid, "deleted": n })).into_response(),
        Err(_) => crate::pycompat::internal_server_error(),
    }
}

pub(crate) fn routes(
    actions: crate::action_routes::ActionState,
    activity: crate::activity::Rounds,
) -> Router {
    let store = actions.store.clone();
    Router::new()
        .route("/api/collectors/meta", get(get_collectors_meta))
        .route(
            "/api/services/{slug}/disclosure",
            get(get_service_disclosure),
        )
        .route("/api/disclosure/coverage", get(get_disclosure_coverage))
        .route(
            "/api/services/{slug}/deploy-risk",
            get(get_service_deploy_risk),
        )
        .route("/api/import/drafts", get(get_import_drafts))
        .route("/api/import/drafts/{slug}", delete(delete_import_draft))
        .route(
            "/api/payout-registry/{slug}/backup-confirm",
            post(post_backup_confirm).delete(delete_backup_confirm),
        )
        .route(
            "/api/image-updates",
            get(get_image_updates).put(put_image_updates),
        )
        .route("/api/activity/settings", post(post_activity_settings))
        .route("/api/activity/delete", post(post_activity_delete))
        .with_state(MetaState {
            store: store.clone(),
            actions,
            activity: activity.clone(),
        })
        .merge(crate::activity::routes(store, activity))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fields of a login that are stored as plain text, and why each is no secret.
    const PUBLIC: &[(&str, &str)] = &[
        ("email", "the name of an account, shown to the owner"),
        ("api_url", "an address the owner pastes, no login"),
        ("fingerprints", "names of relays the network publishes"),
        ("address", "a payout address the pool publishes"),
        ("coin", "the ticker of the coin a pool pays"),
    ];

    /// Fields that the store keeps as plain text although nobody said they are public, and
    /// fields whose input in the dashboard does not hide them although the store encrypts them.
    fn unprotected(table: &[(&str, &[&str])]) -> Vec<String> {
        let mut found = Vec::new();
        for (slug, args) in table {
            for arg in *args {
                let name = arg.trim_start_matches('?');
                let key = format!("{slug}_{name}");
                let hidden = cashpilot_store_server::is_secret_config_key(&key);
                let public = PUBLIC.iter().any(|(field, _)| *field == name);
                if hidden == public || hidden != SECRET_ARGS.contains(&name) {
                    found.push(key);
                }
            }
        }
        found
    }

    /// The store knows a secret by its name, so a login field with a new name would be
    /// written as plain text.
    #[test]
    fn every_login_field_is_encrypted_or_named_as_public() {
        for table in [COLLECTOR_ARGS, crate::store_bridge::COLLECTOR_ARGS] {
            assert!(table.len() > 20);
            assert_eq!(unprotected(table), [""; 0]);
        }
        assert_eq!(unprotected(&[("new", &["email", "pin"])]), ["new_pin"]);
        assert_eq!(
            unprotected(&[("new", &["?passphrase"])]),
            ["new_passphrase"]
        );
    }

    #[test]
    fn every_usual_name_of_a_secret_is_encrypted() {
        for name in [
            "cookie",
            "seed",
            "mnemonic",
            "private_key",
            "passphrase",
            "jwt",
            "bearer",
            "credential",
            "api_key",
            "password",
            "keyfile",
            "refresh_token",
        ] {
            let key = format!("someservice_{name}");
            assert!(cashpilot_store_server::is_secret_config_key(&key), "{key}");
        }
    }

    #[test]
    fn a_saved_login_is_not_readable_in_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        for (key, value) in [
            ("honeygain_password", "example-pass"),
            ("honeygain_email", "a@b.example"),
        ] {
            store.set_config(key, value).unwrap();
            let sql = "SELECT value FROM config WHERE key = ?1";
            let stored: String = store
                .with_connection(|db| db.query_row(sql, [key], |row| row.get(0)))
                .unwrap();
            if key.ends_with("password") {
                assert!(
                    stored.starts_with("enc:") && !stored.contains(value),
                    "{stored}"
                );
            } else {
                assert_eq!(stored, value);
            }
        }
    }
}
