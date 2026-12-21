//! Live `ServerStore`-backed custom services routes (3.x `app/custom_services.py` + `app/main.py:5226-5312`).
//!
//! - `GET /api/custom-services`
//! - `POST /api/custom-services`
//! - `PUT /api/custom-services/{slug}`
//! - `DELETE /api/custom-services/{slug}`
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use cashpilot_server_auth::{Principal, Role};
use cashpilot_store_server::ServerStore;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SLUG_PREFIX: &str = "custom-";
const IMAGE_MAX_LEN: usize = 255;
const MAX_NAME_LEN: usize = 60;
const MAX_ENV: usize = 50;
const MAX_ENV_VALUE: usize = 4096;
const MAX_COMMAND: usize = 1024;
const DEFAULT_MEM_LIMIT: &str = "512m";
const MEM_MIN_MB: u64 = 32;
const MEM_MAX_MB: u64 = 16 * 1024;
const UNPINNED_WARNING: &str =
    "No version tag: every redeploy pulls whatever the publisher pushed last. Pin a tag or digest.";

#[derive(Clone)]
struct CustomSvcState {
    store: Arc<ServerStore>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomEnvVar {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomDefinition {
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub env: Vec<CustomEnvVar>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub data_path: String,
    #[serde(default = "default_mem_limit")]
    pub mem_limit: String,
}

fn default_mem_limit() -> String {
    DEFAULT_MEM_LIMIT.to_owned()
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

pub fn is_custom_slug(slug: &str) -> bool {
    slug.starts_with(SLUG_PREFIX)
}

fn split_image(ref_str: &str) -> (&str, &str, &str) {
    let (without_digest, digest) = match ref_str.split_once('@') {
        Some((r, d)) => (r, d),
        None => (ref_str, ""),
    };
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo, tag) = match (last_colon, last_slash) {
        (Some(c), Some(s)) if c > s => (&without_digest[..c], &without_digest[c + 1..]),
        (Some(c), None) => (&without_digest[..c], &without_digest[c + 1..]),
        _ => (without_digest, ""),
    };
    (repo, tag, digest)
}

fn is_valid_image_ref(image: &str) -> bool {
    if image.is_empty() || image.len() > IMAGE_MAX_LEN {
        return false;
    }
    if image.chars().any(|c| c.is_whitespace() || c.is_control()) || image.contains("://") {
        return false;
    }
    let (repo, tag, digest) = split_image(image);
    if repo.is_empty() {
        return false;
    }
    if !digest.is_empty() {
        let Some(hex_part) = digest.strip_prefix("sha256:") else {
            return false;
        };
        if hex_part.len() != 64
            || !hex_part
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return false;
        }
    }
    if !tag.is_empty() {
        let mut chars = tag.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if tag.len() > 128
            || !(first.is_ascii_alphanumeric() || first == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return false;
        }
    }
    let segments: Vec<&str> = repo.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return false;
    }
    for (idx, seg) in segments.iter().enumerate() {
        if idx == 0 && segments.len() > 1 && (seg.contains('.') || seg.contains(':')) {
            let (host, port) = match seg.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (*seg, None),
            };
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-'))
                || host.starts_with('.')
                || host.ends_with('.')
                || host.starts_with('-')
                || host.ends_with('-')
            {
                return false;
            }
            if let Some(p) = port
                && (p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()))
            {
                return false;
            }
        } else if !seg
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
            || !seg
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            || !seg
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return false;
        }
    }
    true
}

fn is_valid_env_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 128 {
        return false;
    }
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_valid_data_path(path: &str) -> bool {
    if !path.starts_with('/') || path == "/" || path.len() > 201 {
        return false;
    }
    if !path[1..]
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        return false;
    }
    if path.contains("//") || path.ends_with('/') {
        return false;
    }
    !path.split('/').any(|seg| seg == "." || seg == "..")
}

fn validate_mem_limit(raw: &str) -> Result<String, String> {
    let val = raw.trim().to_ascii_lowercase();
    let val = if val.is_empty() {
        DEFAULT_MEM_LIMIT.to_owned()
    } else {
        val
    };
    let (num_str, unit) = if let Some(n) = val.strip_suffix('m') {
        (n, 'm')
    } else if let Some(n) = val.strip_suffix('g') {
        (n, 'g')
    } else {
        return Err("Memory limit must look like 256m or 1g.".to_owned());
    };
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Memory limit must look like 256m or 1g.".to_owned());
    }
    let n: u64 = num_str
        .parse()
        .map_err(|_| "Memory limit must be between 32m and 16g.".to_owned())?;
    let mb = if unit == 'g' {
        n.saturating_mul(1024)
    } else {
        n
    };
    if !(MEM_MIN_MB..=MEM_MAX_MB).contains(&mb) {
        return Err("Memory limit must be between 32m and 16g.".to_owned());
    }
    Ok(val)
}

fn image_warnings(image: &str) -> Vec<String> {
    let (_, tag, digest) = split_image(image);
    if digest.is_empty() && (tag.is_empty() || tag == "latest") {
        vec![UNPINNED_WARNING.to_owned()]
    } else {
        Vec::new()
    }
}

fn validate_payload(
    payload: &Value,
    previous: Option<&CustomDefinition>,
) -> Result<(CustomDefinition, Vec<String>), String> {
    let Some(obj) = payload.as_object() else {
        return Err("Expected a JSON object.".to_owned());
    };
    let image = obj
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if !is_valid_image_ref(&image) {
        return Err("Image is not a valid image reference (repository[:tag][@digest])".to_owned());
    }
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_LEN
        || name.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "Name must be 1 to {MAX_NAME_LEN} printable characters."
        ));
    }

    let raw_env = match obj.get("env") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => return Err("Environment variables must be a list.".to_owned()),
    };
    if raw_env.len() > MAX_ENV {
        return Err(format!("At most {MAX_ENV} environment variables."));
    }
    let mut stored_secrets: BTreeMap<String, String> = BTreeMap::new();
    if let Some(prev) = previous {
        for e in &prev.env {
            if e.secret {
                stored_secrets.insert(e.key.clone(), e.value.clone());
            }
        }
    }
    let mut env_out = Vec::with_capacity(raw_env.len());
    let mut seen = BTreeSet::new();
    for item in raw_env {
        let Some(eobj) = item.as_object() else {
            return Err("Each environment variable needs a key.".to_owned());
        };
        let key = eobj
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !is_valid_env_key(&key) {
            return Err(
                "Variable names must start with a letter or underscore, then letters, digits or underscores."
                    .to_owned(),
            );
        }
        if !seen.insert(key.clone()) {
            return Err(format!("Variable '{key}' is set twice."));
        }
        if key.to_ascii_uppercase().starts_with("NVIDIA_") {
            return Err(format!(
                "CashPilot sets NVIDIA_ variables itself on the worker (got '{key}')."
            ));
        }
        let secret = eobj.get("secret").and_then(Value::as_bool).unwrap_or(false);
        let mut value = match eobj.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        if value.is_empty()
            && let Some(prev_val) = stored_secrets.get(&key)
        {
            value = prev_val.clone();
        }
        if value.len() > MAX_ENV_VALUE || value.contains('\0') {
            return Err(format!(
                "Value for '{key}' is too long or holds a NUL byte."
            ));
        }
        env_out.push(CustomEnvVar { key, value, secret });
    }

    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if command.len() > MAX_COMMAND || command.chars().any(|c| matches!(c, '\0' | '\n' | '\r')) {
        return Err(format!(
            "Command must be one line of at most {MAX_COMMAND} characters."
        ));
    }
    let data_path = obj
        .get("data_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if !data_path.is_empty() && !is_valid_data_path(&data_path) {
        return Err("Data path must be an absolute path without '..'.".to_owned());
    }
    let mem_limit = validate_mem_limit(obj.get("mem_limit").and_then(Value::as_str).unwrap_or(""))?;

    let warnings = image_warnings(&image);
    Ok((
        CustomDefinition {
            name,
            image,
            env: env_out,
            command,
            data_path,
            mem_limit,
        },
        warnings,
    ))
}

fn make_slug(name: &str, taken: &BTreeSet<String>) -> String {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in name.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch);
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
    }
    let mut base = base.trim_matches('-').chars().take(40).collect::<String>();
    base = base.trim_matches('-').to_owned();
    if base.is_empty() {
        base = "service".to_owned();
    }
    if let Some((head, tail)) = base.rsplit_once('-')
        && (!tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit())
            || matches!(tail, "next" | "moving"))
    {
        base = format!("{head}{tail}");
    }
    if base.bytes().all(|b| b.is_ascii_digit()) || matches!(base.as_str(), "next" | "moving") {
        base = format!("service{base}");
    }
    let mut slug = format!("{SLUG_PREFIX}{base}");
    let mut n = 2u32;
    while taken.contains(&slug) {
        slug = format!("{SLUG_PREFIX}{base}-v{n}");
        n += 1;
    }
    slug
}

fn masked_definition(def: &CustomDefinition) -> Value {
    let env_rows: Vec<Value> = def
        .env
        .iter()
        .map(|e| {
            json!({
                "key": e.key,
                "value": if e.secret { "" } else { e.value.as_str() },
                "secret": e.secret,
                "is_set": !e.value.is_empty(),
            })
        })
        .collect();
    json!({
        "name": def.name,
        "image": def.image,
        "command": def.command,
        "data_path": def.data_path,
        "mem_limit": def.mem_limit,
        "env": env_rows,
    })
}

pub fn as_service_view(slug: &str, def: &CustomDefinition, reveal: bool) -> Value {
    let volumes: Vec<String> = if def.data_path.is_empty() {
        Vec::new()
    } else {
        vec![format!("cashpilot-{slug}-data:{}", def.data_path)]
    };
    let env_for_docker: Vec<Value> = if reveal {
        def.env
            .iter()
            .map(|e| {
                json!({
                    "key": e.key,
                    "label": e.key,
                    "default": e.value,
                    "secret": e.secret,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut docker = json!({
        "image": def.image,
        "volumes": volumes,
        "resources": { "mem_limit": if def.mem_limit.is_empty() { DEFAULT_MEM_LIMIT } else { def.mem_limit.as_str() } },
        "env": env_for_docker,
    });
    if !def.command.is_empty()
        && let Some(obj) = docker.as_object_mut()
    {
        obj.insert("command".to_owned(), json!(def.command));
    }
    let mut svc = json!({
        "slug": slug,
        "name": def.name,
        "category": "custom",
        "status": "custom",
        "custom": true,
        "description": format!("Added by you from {}. CashPilotClub has not reviewed this image.", def.image),
        "short_description": format!("Your image: {}", def.image),
        "docker": docker,
    });
    if !reveal && let Some(obj) = svc.as_object_mut() {
        obj.insert("definition".to_owned(), masked_definition(def));
        obj.insert("warnings".to_owned(), json!(image_warnings(&def.image)));
    }
    svc
}

fn redacted_service(mut svc: Value) -> Value {
    if let Some(def) = svc.get_mut("definition").and_then(Value::as_object_mut) {
        let cmd_set = def
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        def.insert("command_set".to_owned(), json!(cmd_set));
        def.insert("command".to_owned(), json!(""));
        if let Some(env) = def.get_mut("env").and_then(Value::as_array_mut) {
            for item in env {
                if let Some(eobj) = item.as_object_mut() {
                    eobj.insert("value".to_owned(), json!(""));
                }
            }
        }
    }
    if let Some(docker) = svc.get_mut("docker").and_then(Value::as_object_mut) {
        docker.remove("command");
    }
    svc
}

pub fn load_custom_service(store: &ServerStore, slug: &str) -> Option<CustomDefinition> {
    if !is_custom_slug(slug) {
        return None;
    }
    let encrypted: Option<String> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT definition_encrypted FROM custom_services WHERE slug = ?1",
            params![slug],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    });
    let enc = encrypted?;
    let plain = store.fernet().decrypt_value(&enc).ok()?;
    serde_json::from_str(&plain).ok()
}

fn custom_deployed_on(store: &ServerStore, slug: &str) -> Vec<String> {
    store.with_connection(|conn| {
        let mut names = BTreeMap::<i64, String>::new();
        let mut where_list = BTreeSet::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT id, name, COALESCE(containers, '[]') FROM workers")
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
        {
            for (wid, wname, containers_raw) in rows.flatten() {
                let label = if wname.is_empty() {
                    format!("worker {wid}")
                } else {
                    wname
                };
                names.insert(wid, label.clone());
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&containers_raw) {
                    for c in items {
                        if c.get("slug").and_then(Value::as_str) == Some(slug) {
                            where_list.insert(label.clone());
                        }
                    }
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare("SELECT worker_id FROM deployment_specs WHERE slug = ?1")
            && let Ok(rows) = stmt.query_map(params![slug], |r| r.get::<_, i64>(0))
        {
            for wid in rows.flatten() {
                where_list.insert(
                    names
                        .get(&wid)
                        .cloned()
                        .unwrap_or_else(|| format!("worker {wid}")),
                );
            }
        }
        where_list.into_iter().collect()
    })
}

/// Port of `app/main.py:api_list_custom_services` (`GET /api/custom-services`).
async fn list_custom_services(
    State(state): State<CustomSvcState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let is_owner = principal
        .as_ref()
        .is_some_and(|Extension(p)| p.role == Role::Owner);
    let rows: Vec<(String, String)> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT slug, definition_encrypted FROM custom_services ORDER BY slug")
            && let Ok(mapped) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for row in mapped.flatten() {
                out.push(row);
            }
        }
        out
    });
    let mut out = Vec::with_capacity(rows.len());
    for (slug, enc) in rows {
        let Ok(plain) = state.store.fernet().decrypt_value(&enc) else {
            continue;
        };
        let Ok(def) = serde_json::from_str::<CustomDefinition>(&plain) else {
            continue;
        };
        let svc = as_service_view(&slug, &def, false);
        out.push(if is_owner { svc } else { redacted_service(svc) });
    }
    (StatusCode::OK, Json(Value::Array(out))).into_response()
}

/// Port of `app/main.py:api_create_custom_service` (`POST /api/custom-services`).
async fn create_custom_service(
    State(state): State<CustomSvcState>,
    Json(payload): Json<Value>,
) -> Response {
    let (def, warnings) = match validate_payload(&payload, None) {
        Ok(v) => v,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, &msg),
    };
    let taken: BTreeSet<String> = state.store.with_connection(|conn| {
        let mut set = BTreeSet::new();
        for sql in [
            "SELECT slug FROM custom_services",
            "SELECT slug FROM custom_service_tombstones",
        ] {
            if let Ok(mut stmt) = conn.prepare(sql)
                && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
            {
                for s in rows.flatten() {
                    set.insert(s);
                }
            }
        }
        set
    });
    let slug = make_slug(&def.name, &taken);
    let Ok(plain) = serde_json::to_string(&def) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Serialization failed");
    };
    let Ok(enc) = state.store.fernet().encrypt_value(&plain) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Encryption failed");
    };
    let res = state.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO custom_services (slug, definition_encrypted, updated_at) \
             VALUES (?1, ?2, datetime('now')) \
             ON CONFLICT(slug) DO UPDATE SET definition_encrypted = excluded.definition_encrypted, updated_at = datetime('now')",
            params![slug, enc],
        )
    });
    if let Err(e) = res {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Database error: {e}"),
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "slug": slug, "warnings": warnings })),
    )
        .into_response()
}

/// Port of `app/main.py:api_update_custom_service` (`PUT /api/custom-services/{slug}`).
async fn update_custom_service(
    State(state): State<CustomSvcState>,
    Path(slug): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(previous) = load_custom_service(&state.store, &slug) else {
        return error_json(
            StatusCode::NOT_FOUND,
            &format!("Custom service '{slug}' not found"),
        );
    };
    let (def, warnings) = match validate_payload(&payload, Some(&previous)) {
        Ok(v) => v,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, &msg),
    };
    if !def.data_path.is_empty() {
        let multi_copy = state.store.with_connection(|conn| {
            let mut stmt =
                match conn.prepare("SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1") {
                    Ok(s) => s,
                    Err(_) => return false,
                };
            let Ok(rows) = stmt.query_map(params![slug], |r| r.get::<_, String>(0)) else {
                return false;
            };
            for enc in rows.flatten() {
                if let Ok(plain) = state.store.fernet().decrypt_value(&enc)
                    && let Ok(spec) = serde_json::from_str::<Value>(&plain)
                    && spec.get("instances").and_then(Value::as_i64).unwrap_or(1) > 1
                {
                    return true;
                }
            }
            false
        });
        if multi_copy {
            return error_json(
                StatusCode::CONFLICT,
                &format!(
                    "{} runs several copies on a box; a service with a data path allows one copy per box.",
                    def.name
                ),
            );
        }
    }
    let Ok(plain) = serde_json::to_string(&def) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Serialization failed");
    };
    let Ok(enc) = state.store.fernet().encrypt_value(&plain) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Encryption failed");
    };
    if let Err(e) = state.store.with_connection(|conn| {
        conn.execute(
            "UPDATE custom_services SET definition_encrypted = ?1, updated_at = datetime('now') WHERE slug = ?2",
            params![enc, slug],
        )
    }) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Database error: {e}"),
        );
    }
    let deployed = !custom_deployed_on(&state.store, &slug).is_empty();
    (
        StatusCode::OK,
        Json(json!({ "warnings": warnings, "deployed": deployed })),
    )
        .into_response()
}

/// Port of `app/main.py:api_delete_custom_service` (`DELETE /api/custom-services/{slug}`).
async fn delete_custom_service(
    State(state): State<CustomSvcState>,
    Path(slug): Path<String>,
) -> Response {
    if load_custom_service(&state.store, &slug).is_none() {
        return error_json(
            StatusCode::NOT_FOUND,
            &format!("Custom service '{slug}' not found"),
        );
    }
    let where_list = custom_deployed_on(&state.store, &slug);
    if !where_list.is_empty() {
        return error_json(
            StatusCode::CONFLICT,
            &format!(
                "{slug} is still deployed on {}. Remove it from every box first.",
                where_list.join(", ")
            ),
        );
    }
    let res = state.store.with_connection_mut(|conn| {
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM custom_services WHERE slug = ?1", params![slug])?;
        tx.execute(
            "INSERT OR IGNORE INTO custom_service_tombstones (slug, deleted_at) VALUES (?1, datetime('now'))",
            params![slug],
        )?;
        tx.commit()
    });
    if let Err(e) = res {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Database error: {e}"),
        );
    }
    (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
}

pub fn routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route(
            "/api/custom-services",
            get(list_custom_services).post(create_custom_service),
        )
        .route(
            "/api/custom-services/{slug}",
            put(update_custom_service).delete(delete_custom_service),
        )
        .with_state(CustomSvcState { store })
}
