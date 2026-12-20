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
    sync::{Arc, OnceLock},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_i18n::Catalog as Messages;
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{fleet_bridge::is_phone_system_info, live_routes};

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

const UNDEPLOYABLE_STATUSES: &[&str] = &["shutdown", "deprecated", "scam"];
const IMAGE_UPDATES_KEY: &str = "image_updates";
const IMAGE_UPDATES_DEFAULT_HOUR: i64 = 4;
const IMAGE_UPDATES_SETTLE_SECONDS: i64 = 120;

#[derive(Clone)]
struct MetaState {
    store: Arc<ServerStore>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn en_messages_json() -> &'static Value {
    static EN: OnceLock<Value> = OnceLock::new();
    EN.get_or_init(|| {
        cashpilot_bundled_assets::locale_json("en")
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_else(|| json!({}))
    })
}

fn messages_for(headers: &HeaderMap) -> (String, Value) {
    let locale = live_routes::resolve_locale(headers);
    let trans = if locale == "en" {
        Value::Null
    } else {
        cashpilot_bundled_assets::locale_json(locale)
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or(Value::Null)
    };
    (locale.to_owned(), trans)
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
    let (waiting, saved, deployed) = state.store.with_connection(|conn| {
        let mut waiting = BTreeSet::new();
        if let Ok(mut stmt) = conn
            .prepare("SELECT key FROM config WHERE key LIKE '\\_import\\_waiting:%' ESCAPE '\\'")
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for k in rows.flatten() {
                if let Some(slug) = k.strip_prefix("_import_waiting:") {
                    waiting.insert(slug.to_owned());
                }
            }
        }
        let mut saved = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM config")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in rows.flatten() {
                if !v.is_empty() {
                    saved.insert(k, v);
                }
            }
        }
        let mut deployed = BTreeSet::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT slug FROM deployments WHERE status != 'external'")
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for slug in rows.flatten() {
                deployed.insert(slug);
            }
        }
        if let Ok(mut stmt) = conn.prepare("SELECT COALESCE(containers, '[]') FROM workers")
            && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for raw in rows.flatten() {
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) {
                    for c in items {
                        if let Some(slug) = c.get("slug").and_then(Value::as_str) {
                            deployed.insert(slug.to_owned());
                        }
                    }
                }
            }
        }
        (waiting, saved, deployed)
    });

    let mut meta = Vec::new();
    for &(slug, args) in COLLECTOR_ARGS {
        let svc = cat.get(slug);
        if let Some(s) = svc
            && s.data()
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|st| UNDEPLOYABLE_STATUSES.contains(&st))
        {
            let has_saved = args.iter().any(|arg| {
                let key = format!("{slug}_{}", arg.trim_start_matches('?'));
                saved.contains_key(&key)
            });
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
        return error_json(StatusCode::NOT_FOUND, &format!("Unknown service: {slug}"));
    };
    let (locale, trans) = messages_for(&headers);
    let messages = Messages::web(&locale, en_messages_json(), &trans);
    let body = cashpilot_deployment_api::disclosure(svc.data(), &messages);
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
        return error_json(StatusCode::NOT_FOUND, &format!("Unknown service: {slug}"));
    };
    let (locale, trans) = messages_for(&headers);
    let messages = Messages::web(&locale, en_messages_json(), &trans);
    let body = cashpilot_deployment_api::deploy_risk(svc.data(), &messages);
    (StatusCode::OK, Json(body)).into_response()
}

/// Port of `app/routers/importers.py:api_import_drafts` (`GET /api/import/drafts`).
async fn get_import_drafts(State(state): State<MetaState>) -> Response {
    let cat = live_routes::load_catalog();
    let drafts = state.store.with_connection(|conn| {
        let mut stmt = match conn.prepare(
            "SELECT slug, source, env_encrypted, imported_at FROM import_drafts ORDER BY slug",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for (slug, source, enc, imported_at) in rows.flatten() {
            let Ok(plain) = state.store.fernet().decrypt_value(&enc) else {
                continue;
            };
            let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&plain) else {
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
        out
    });
    (StatusCode::OK, Json(Value::Array(drafts))).into_response()
}

/// Port of `app/routers/importers.py:api_import_draft_forget` (`DELETE /api/import/drafts/{slug}`).
async fn delete_import_draft(State(state): State<MetaState>, Path(slug): Path<String>) -> Response {
    let deleted = state.store.with_connection(|conn| {
        conn.execute(
            "DELETE FROM import_drafts WHERE slug = ?1",
            rusqlite::params![slug],
        )
    });
    match deleted {
        Ok(0) => error_json(
            StatusCode::NOT_FOUND,
            "Nothing was imported for this service.",
        ),
        Ok(_) => (StatusCode::OK, Json(json!({ "status": "forgotten" }))).into_response(),
        Err(e) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("delete import draft: {e}"),
        ),
    }
}

fn has_critical_state(svc: &cashpilot_catalog::Service) -> bool {
    let docker = svc.data().get("docker");
    let has_vols = docker
        .and_then(|d| d.get("critical_volumes"))
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_wallet = svc
        .data()
        .get("wallet")
        .and_then(Value::as_object)
        .is_some_and(|w| !w.is_empty());
    has_vols || has_wallet
}

/// Port of `app/main.py:api_backup_confirm` (`POST /api/payout-registry/{slug}/backup-confirm`).
async fn post_backup_confirm(
    State(state): State<MetaState>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let Some(Value::Object(obj)) = parsed else {
        return error_json(StatusCode::BAD_REQUEST, "Expected a JSON object");
    };
    let cat = live_routes::load_catalog();
    let Some(svc) = cat.get(&slug).filter(|s| has_critical_state(s)) else {
        return error_json(
            StatusCode::NOT_FOUND,
            "This service keeps no irreplaceable state.",
        );
    };
    let _ = svc;
    let Some(worker_id) = obj
        .get("worker_id")
        .and_then(|v| if v.is_boolean() { None } else { v.as_i64() })
    else {
        return error_json(StatusCode::BAD_REQUEST, "worker_id must be a number");
    };

    let found: Option<Option<String>> = state.store.with_connection(|conn| {
        let row = conn
            .query_row(
                "SELECT COALESCE(containers, '[]'), COALESCE(system_info, '{}') \
                 FROM workers WHERE id = ?1",
                rusqlite::params![worker_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .ok()??;
        let si: Value = serde_json::from_str(&row.1).unwrap_or(json!({}));
        if is_phone_system_info(Some(&si)) {
            return None;
        }
        let containers: Value = serde_json::from_str(&row.0).unwrap_or(json!([]));
        let runs = containers.as_array().is_some_and(|arr| {
            arr.iter().any(|c| {
                c.get("slug").and_then(Value::as_str) == Some(slug.as_str())
                    || c.get("service").and_then(Value::as_str) == Some(slug.as_str())
            })
        });
        if !runs {
            return None;
        }
        let state_id = si
            .get("state_ids")
            .and_then(|m| m.get(&slug))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(state_id)
    });

    let Some(state_id) = found else {
        return error_json(StatusCode::NOT_FOUND, "That box does not run this service.");
    };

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
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to record state backup confirmation",
        );
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

#[derive(Deserialize)]
struct BackupUnconfirmQuery {
    worker_id: Option<String>,
}

/// Port of `app/main.py:api_backup_unconfirm` (`DELETE /api/payout-registry/{slug}/backup-confirm`).
async fn delete_backup_confirm(
    State(state): State<MetaState>,
    Path(slug): Path<String>,
    Query(query): Query<BackupUnconfirmQuery>,
) -> Response {
    let Ok(worker_id) = query.worker_id.unwrap_or_default().parse::<i64>() else {
        return error_json(StatusCode::BAD_REQUEST, "worker_id must be a number");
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

fn parse_image_update_settings(raw: Option<&str>) -> Value {
    let data: Value = raw
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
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

/// Port of `app/main.py:api_image_updates` (`GET /api/image-updates`).
async fn get_image_updates(State(state): State<MetaState>) -> Response {
    let cat = live_routes::load_catalog();
    let raw_settings = state.store.get_config(IMAGE_UPDATES_KEY).ok().flatten();
    let settings = parse_image_update_settings(raw_settings.as_deref());

    let (workers, services, history) = state.store.with_connection(|conn| {
        let mut workers = Vec::new();
        let mut worker_names = BTreeMap::new();
        let mut services_map: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
             COALESCE(system_info, '{}') FROM workers ORDER BY id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        }) {
            for (id, name, status, c_raw, si_raw) in rows.flatten() {
                let display_name = if name.is_empty() {
                    id.to_string()
                } else {
                    name
                };
                worker_names.insert(id, display_name.clone());
                let si: Value = serde_json::from_str(&si_raw).unwrap_or(json!({}));
                let desktop = si.get("device_type").and_then(Value::as_str) == Some("desktop");
                let features = si
                    .get("features")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                let supported = features.contains(&"image_updates");
                let docker = si.get("docker_available") != Some(&Value::Bool(false));
                workers.push(json!({
                    "id": id,
                    "name": display_name,
                    "online": status == "online",
                    "desktop": desktop,
                    "supported": supported,
                    "docker": docker,
                }));
                if supported && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&c_raw)
                {
                    for c in items {
                        if let Some(slug) = c.get("slug").and_then(Value::as_str) {
                            let sname = cat
                                .get(slug)
                                .and_then(|s| s.data().get("name").and_then(Value::as_str))
                                .unwrap_or(slug)
                                .to_owned();
                            services_map.insert(slug.to_owned(), sname);
                        }
                    }
                }
            }
        }
        let mut services: Vec<Value> = services_map
            .into_iter()
            .map(|(slug, name)| json!({ "slug": slug, "name": name }))
            .collect();
        services.sort_by(|a, b| {
            let an = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_ascii_lowercase();
            an.cmp(&bn)
        });

        let mut history = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT created_at, worker_id, slug, result, old_digest, new_digest, detail \
             FROM image_updates ORDER BY id DESC LIMIT 200",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        }) {
            for (created_at, worker_id, slug, result, old_digest, new_digest, detail) in
                rows.flatten()
            {
                let worker = worker_names
                    .get(&worker_id)
                    .cloned()
                    .unwrap_or_else(|| worker_id.to_string());
                let service = cat
                    .get(&slug)
                    .and_then(|s| s.data().get("name").and_then(Value::as_str))
                    .unwrap_or(&slug)
                    .to_owned();
                history.push(json!({
                    "created_at": created_at,
                    "worker_id": worker_id,
                    "slug": slug,
                    "result": result,
                    "old_digest": old_digest,
                    "new_digest": new_digest,
                    "detail": detail,
                    "worker": worker,
                    "service": service,
                }));
            }
        }
        (workers, services, history)
    });

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "settings": settings,
            "settle_seconds": IMAGE_UPDATES_SETTLE_SECONDS,
            "workers": workers,
            "services": services,
            "history": history,
            "running": false,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ImageUpdateSettingsBody {
    mode: String,
    #[serde(default = "default_image_update_hour")]
    hour: i64,
    #[serde(default)]
    workers: BTreeMap<String, Option<String>>,
    #[serde(default)]
    services: BTreeMap<String, Option<String>>,
}

fn default_image_update_hour() -> i64 {
    IMAGE_UPDATES_DEFAULT_HOUR
}

/// Port of `app/main.py:api_set_image_updates` (`PUT /api/image-updates`).
async fn put_image_updates(
    State(state): State<MetaState>,
    Json(body): Json<ImageUpdateSettingsBody>,
) -> Response {
    if !matches!(body.mode.as_str(), "off" | "notify" | "auto") {
        return error_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "mode must be 'off', 'notify', or 'auto'",
        );
    }
    if !(0..=23).contains(&body.hour) {
        return error_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "hour must be between 0 and 23",
        );
    }
    let clean_map = |m: BTreeMap<String, Option<String>>| -> Result<Map<String, Value>, Response> {
        let mut out = Map::new();
        for (k, v) in m {
            if let Some(mode) = v {
                if !matches!(mode.as_str(), "off" | "notify" | "auto") {
                    return Err(error_json(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "override mode must be 'off', 'notify', or 'auto'",
                    ));
                }
                out.insert(k, json!(mode));
            }
        }
        Ok(out)
    };
    let workers = match clean_map(body.workers) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let services = match clean_map(body.services) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let current = parse_image_update_settings(
        state
            .store
            .get_config(IMAGE_UPDATES_KEY)
            .ok()
            .flatten()
            .as_deref(),
    );
    let mut settings = Map::new();
    settings.insert("mode".to_owned(), json!(body.mode));
    settings.insert("hour".to_owned(), json!(body.hour));
    settings.insert("workers".to_owned(), Value::Object(workers));
    settings.insert("services".to_owned(), Value::Object(services));
    if let Some(last_run) = current.get("last_run").and_then(Value::as_str) {
        settings.insert("last_run".to_owned(), json!(last_run));
    }
    let serialized = Value::Object(settings).to_string();
    if let Err(e) = state.store.set_config(IMAGE_UPDATES_KEY, &serialized) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("save image updates: {e}"),
        );
    }
    let parsed = parse_image_update_settings(Some(&serialized));
    (StatusCode::OK, Json(json!({ "settings": parsed }))).into_response()
}

fn find_non_android_worker(store: &ServerStore, worker_id: i64) -> Option<(i64, String)> {
    store.with_connection(|conn| {
        let row = conn
            .query_row(
                "SELECT id, client_id, COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
                rusqlite::params![worker_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .ok()??;
        let si: Value = serde_json::from_str(&row.2).unwrap_or(json!({}));
        if is_phone_system_info(Some(&si)) {
            return None;
        }
        Some((row.0, row.1))
    })
}

#[derive(Deserialize)]
struct ActivitySetting {
    worker_id: i64,
    enabled: bool,
}

/// Port of `app/routers/activity.py:api_activity_settings` (`POST /api/activity/settings`).
async fn post_activity_settings(
    State(state): State<MetaState>,
    Json(body): Json<ActivitySetting>,
) -> Response {
    let Some((wid, cid)) = find_non_android_worker(&state.store, body.worker_id) else {
        return error_json(StatusCode::NOT_FOUND, "Worker not found");
    };
    let key = if cid.is_empty() {
        format!("worker_{wid}_activity")
    } else {
        format!("worker_{cid}_activity")
    };
    let val = if body.enabled { "true" } else { "false" };
    if let Err(e) = state.store.set_config(&key, val) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("save activity setting: {e}"),
        );
    }
    let deleted_raw: Value = if body.enabled {
        json!(0)
    } else {
        match state.store.with_connection(|conn| {
            conn.execute(
                "DELETE FROM activity_dest_raw WHERE worker_id = ?1",
                rusqlite::params![wid],
            )
        }) {
            Ok(n) => json!(n),
            Err(_) => Value::Null,
        }
    };
    (
        StatusCode::OK,
        Json(json!({
            "worker_id": wid,
            "enabled": body.enabled,
            "deleted_raw": deleted_raw,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ActivityDelete {
    worker_id: i64,
}

/// Port of `app/routers/activity.py:api_activity_delete` (`POST /api/activity/delete`).
async fn post_activity_delete(
    State(state): State<MetaState>,
    Json(body): Json<ActivityDelete>,
) -> Response {
    let Some((wid, _)) = find_non_android_worker(&state.store, body.worker_id) else {
        return error_json(StatusCode::NOT_FOUND, "Worker not found");
    };
    let deleted = state
        .store
        .with_connection(|conn| -> rusqlite::Result<usize> {
            let mut total = 0usize;
            for table in ["activity_dest_raw", "activity_samples", "activity_hourly"] {
                let sql = format!("DELETE FROM {table} WHERE worker_id = ?1");
                total += conn.execute(&sql, rusqlite::params![wid])?;
            }
            Ok(total)
        });
    match deleted {
        Ok(n) => (
            StatusCode::OK,
            Json(json!({ "worker_id": wid, "deleted": n })),
        )
            .into_response(),
        Err(e) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("delete activity: {e}"),
        ),
    }
}

pub(crate) fn routes(store: Arc<ServerStore>) -> Router {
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
        .with_state(MetaState { store })
}
