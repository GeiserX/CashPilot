//! Live `ServerStore`-backed custom services routes (3.x `app/custom_services.py` + `app/main.py:5190-5312`).
//!
//! - `GET /api/custom-services`
//! - `POST /api/custom-services`
//! - `PUT /api/custom-services/{slug}`
//! - `DELETE /api/custom-services/{slug}`
//!
//! A definition is kept as the JSON object 3.x stores. Every database error is a
//! 500: a failed read never lets a delete through as "deployed nowhere".
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use cashpilot_server_auth::{Principal, Role};
use cashpilot_store_server::ServerStore;
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::action_routes::ActionState;
use crate::s6a_support::{
    Tr, detail, internal_error, list_workers, model_body, or_500, py_display, py_isprintable,
    py_str, runs_on, str_field, truthy, validation, worker_apps,
};

pub const SLUG_PREFIX: &str = "custom-";
const IMAGE_MAX_LEN: usize = 255;
const MAX_NAME_LEN: usize = 60;
const MAX_ENV: usize = 50;
const MAX_ENV_VALUE: usize = 4096;
const MAX_COMMAND: usize = 1024;
const DEFAULT_MEM_LIMIT: &str = "512m";
const MEM_MIN_MB: u128 = 32;
const MEM_MAX_MB: u128 = 16 * 1024;
/// `gpu.ENV_PREFIX`.
const GPU_ENV_PREFIX: &str = "NVIDIA_";
const UNPINNED_WARNING: &str =
    "No version tag: every redeploy pulls whatever the publisher pushed last. Pin a tag or digest.";

#[derive(Clone)]
struct CustomSvcState {
    store: Arc<ServerStore>,
    /// The deploy routes' own state, so a delete and a deploy share one lock per service.
    actions: ActionState,
}

pub fn is_custom_slug(slug: &str) -> bool {
    slug.starts_with(SLUG_PREFIX)
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap_or_else(|_| unreachable!()))
}

/// `custom_services.IMAGE_REF`, matched whole.
fn image_ref() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    re(
        &CELL,
        r"^(?:(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[a-f0-9]{64})?)$",
    )
}

/// `custom_services.split_image(ref)`: (repository, tag, digest).
fn split_image(r: &str) -> (String, String, String) {
    let (rest, digest) = match r.split_once('@') {
        Some((a, d)) => (a, d.to_owned()),
        None => (r, String::new()),
    };
    let last_colon = rest.rfind(':');
    let last_slash = rest.rfind('/');
    match last_colon {
        Some(c) if last_slash.is_none_or(|s| c > s) => {
            (rest[..c].to_owned(), rest[c + 1..].to_owned(), digest)
        }
        _ => (rest.to_owned(), String::new(), digest),
    }
}

fn image_warnings(image: &str) -> Vec<String> {
    let (_, tag, digest) = split_image(image);
    if digest.is_empty() && (tag.is_empty() || tag == "latest") {
        vec![UNPINNED_WARNING.to_owned()]
    } else {
        Vec::new()
    }
}

/// `custom_services.make_slug(name, taken)`.
fn make_slug(name: &str, taken: &BTreeSet<String>) -> String {
    let lower = name.to_lowercase();
    let mut base = String::new();
    let mut in_run = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            base.push(c);
            in_run = false;
        } else if !in_run {
            base.push('-');
            in_run = true;
        }
    }
    let base: String = base.trim_matches('-').chars().take(40).collect();
    let mut base = base.trim_matches('-').to_owned();
    if base.is_empty() {
        "service".clone_into(&mut base);
    }
    static TAIL: OnceLock<Regex> = OnceLock::new();
    let tail = re(&TAIL, r"-(\d+|next|moving)$");
    base = tail.replace(&base, "$1").into_owned();
    static WHOLE: OnceLock<Regex> = OnceLock::new();
    if re(&WHOLE, r"^(?:\d+|next|moving)$").is_match(&base) {
        base = format!("service{base}");
    }
    let mut slug = format!("{SLUG_PREFIX}{base}");
    let mut n = 2;
    while taken.contains(&slug) {
        slug = format!("{SLUG_PREFIX}{base}-v{n}");
        n += 1;
    }
    slug
}

/// `posixpath.normpath(path)`.
fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let mut initial = usize::from(path.starts_with('/'));
    if path.starts_with("//") && !path.starts_with("///") {
        initial = 2;
    }
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (initial == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let joined = format!("{}{}", "/".repeat(initial), comps.join("/"));
    if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

/// `str(raw or "").strip()`.
fn py_text(raw: Option<&Value>) -> String {
    py_str(raw).trim().to_owned()
}

/// `custom_services.validate(payload, previous)`: the stored definition and its warnings.
fn validate(
    tr: Tr,
    payload: &Map<String, Value>,
    previous: Option<&Value>,
) -> Result<(Value, Vec<String>), String> {
    let image = py_text(payload.get("image"));
    if image.is_empty() || image.chars().count() > IMAGE_MAX_LEN || !image_ref().is_match(&image) {
        return Err(tr.s("err.custom_services.image_not_valid_image_reference"));
    }
    let name = py_text(payload.get("name"));
    if !(1..=MAX_NAME_LEN).contains(&name.chars().count()) || !name.chars().all(py_isprintable) {
        return Err(tr.t(
            "err.custom_services.name_must_1_printable_characters",
            json!({ "max_name_len": MAX_NAME_LEN }),
        ));
    }
    let env = validate_env(tr, payload.get("env"), previous)?;
    let command = py_text(payload.get("command"));
    if command.chars().count() > MAX_COMMAND || command.contains(['\0', '\n', '\r']) {
        return Err(tr.t(
            "err.custom_services.command_must_one_line_most",
            json!({ "max_command": MAX_COMMAND }),
        ));
    }
    let data_path = py_text(payload.get("data_path"));
    if !data_path.is_empty() {
        static DATA: OnceLock<Regex> = OnceLock::new();
        let ok = re(&DATA, r"^/[A-Za-z0-9._/-]{1,200}$").is_match(&data_path)
            && posix_normpath(&data_path) == data_path
            && !data_path.split('/').any(|p| p == "..")
            && data_path != "/";
        if !ok {
            return Err(tr.s("err.custom_services.data_path_must_absolute_path"));
        }
    }
    let mem = py_text(payload.get("mem_limit")).to_lowercase();
    let mem = if mem.is_empty() {
        DEFAULT_MEM_LIMIT.to_owned()
    } else {
        mem
    };
    static MEM: OnceLock<Regex> = OnceLock::new();
    let Some(caps) = re(&MEM, r"^([0-9]+)([mg])$").captures(&mem) else {
        return Err(tr.s("err.custom_services.memory_limit_must_look_like"));
    };
    let n = caps[1].parse::<u128>().unwrap_or(u128::MAX);
    let mb = n.saturating_mul(if &caps[2] == "g" { 1024 } else { 1 });
    if !(MEM_MIN_MB..=MEM_MAX_MB).contains(&mb) {
        return Err(tr.s("err.custom_services.memory_limit_must_between_32m"));
    }
    let definition = json!({
        "name": name,
        "image": image,
        "env": env,
        "command": command,
        "data_path": data_path,
        "mem_limit": mem,
    });
    let warnings = image_warnings(&image);
    Ok((definition, warnings))
}

fn validate_env(
    tr: Tr,
    raw: Option<&Value>,
    previous: Option<&Value>,
) -> Result<Vec<Value>, String> {
    let items: &[Value] = match raw {
        None | Some(Value::Null) => &[],
        Some(Value::Array(a)) => a,
        Some(_) => return Err(tr.s("err.custom_services.environment_variables_must_list")),
    };
    if items.len() > MAX_ENV {
        return Err(tr.t(
            "err.custom_services.most_environment_variables",
            json!({ "max_env": MAX_ENV }),
        ));
    }
    let mut stored: BTreeMap<String, Value> = BTreeMap::new();
    for e in previous
        .and_then(|p| p.get("env"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if e.is_object() && truthy(e.get("secret")) {
            stored.insert(
                py_display(e.get("key").unwrap_or(&Value::Null)),
                e.get("value").cloned().unwrap_or(Value::Null),
            );
        }
    }
    static KEY: OnceLock<Regex> = OnceLock::new();
    let key_re = re(&KEY, r"^[A-Za-z_][A-Za-z0-9_]{0,127}$");
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(tr.s("err.custom_services.each_environment_variable_needs_key"));
        };
        let key = py_text(obj.get("key"));
        if !key_re.is_match(&key) {
            return Err(tr.s("err.custom_services.variable_names_start_letter_then"));
        }
        if seen.contains(&key) {
            return Err(tr.t("err.custom_services.set_twice", json!({ "key": key })));
        }
        if key.to_uppercase().starts_with(GPU_ENV_PREFIX) {
            return Err(tr.t(
                "err.custom_services.cashpilot_sets_variables_itself_worker",
                json!({ "env_prefix": GPU_ENV_PREFIX, "key": key }),
            ));
        }
        seen.insert(key.clone());
        let secret = truthy(obj.get("secret"));
        let mut value = match obj.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(v) => py_display(v),
        };
        if value.is_empty()
            && let Some(kept) = stored.get(&key)
        {
            value = match kept {
                Value::String(s) => s.clone(),
                other => py_display(other),
            };
        }
        if value.chars().count() > MAX_ENV_VALUE || value.contains('\0') {
            return Err(tr.t(
                "err.custom_services.value_too_long_holds_nul",
                json!({ "key": key }),
            ));
        }
        out.push(json!({ "key": key, "value": value, "secret": secret }));
    }
    Ok(out)
}

fn text_of(def: &Value, key: &str) -> String {
    match def.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => py_display(other),
    }
}

/// `custom_services.masked(definition)`.
fn masked(def: &Value) -> Value {
    let mut out = Map::new();
    for k in ["name", "image", "command", "data_path", "mem_limit"] {
        out.insert(k.to_owned(), def.get(k).cloned().unwrap_or(json!("")));
    }
    let env: Vec<Value> = def
        .get("env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|e| {
            let secret = truthy(e.get("secret"));
            json!({
                "key": e.get("key").cloned().unwrap_or(Value::Null),
                "value": if secret { json!("") } else { e.get("value").cloned().unwrap_or(json!("")) },
                "secret": secret,
                "is_set": truthy(e.get("value")),
            })
        })
        .collect();
    out.insert("env".to_owned(), Value::Array(env));
    Value::Object(out)
}

/// `custom_services.as_service(slug, definition, reveal=...)`.
pub(crate) fn as_service(slug: &str, def: &Value, reveal: bool) -> Value {
    let image = text_of(def, "image");
    let data_path = text_of(def, "data_path");
    let mem = text_of(def, "mem_limit");
    let env: Vec<Value> = if reveal {
        def.get("env")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|e| {
                json!({
                    "key": e.get("key").cloned().unwrap_or(Value::Null),
                    "label": e.get("key").cloned().unwrap_or(Value::Null),
                    "default": e.get("value").cloned().unwrap_or(json!("")),
                    "secret": truthy(e.get("secret")),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut docker = json!({
        "image": def.get("image").cloned().unwrap_or(Value::Null),
        "volumes": if data_path.is_empty() { json!([]) } else { json!([format!("cashpilot-{slug}-data:{data_path}")]) },
        "resources": { "mem_limit": if mem.is_empty() { DEFAULT_MEM_LIMIT.to_owned() } else { mem } },
        "env": env,
    });
    if truthy(def.get("command")) {
        docker["command"] = def["command"].clone();
    }
    let mut svc = json!({
        "slug": slug,
        "name": def.get("name").cloned().unwrap_or(Value::Null),
        "category": "custom",
        "status": "custom",
        "custom": true,
        "description": format!("Added by you from {image}. CashPilotClub has not reviewed this image."),
        "short_description": format!("Your image: {image}"),
        "docker": docker,
    });
    if !reveal {
        svc["definition"] = masked(def);
        svc["warnings"] = json!(image_warnings(&image));
    }
    svc
}

/// `custom_services.redacted(svc)`: names only for a caller who is not the owner.
fn redacted(mut svc: Value) -> Value {
    if let Some(def) = svc.get_mut("definition").and_then(Value::as_object_mut) {
        let set = truthy(def.get("command"));
        def.insert("command_set".to_owned(), json!(set));
        def.insert("command".to_owned(), json!(""));
        if let Some(env) = def.get_mut("env").and_then(Value::as_array_mut) {
            for e in env.iter_mut().filter_map(Value::as_object_mut) {
                e.insert("value".to_owned(), json!(""));
            }
        }
    }
    if let Some(docker) = svc.get_mut("docker").and_then(Value::as_object_mut) {
        docker.remove("command");
    }
    svc
}

/// `database._decode_custom`: the stored JSON object, or `None` when unreadable.
fn decode_custom(store: &ServerStore, blob: Option<&str>) -> Option<Value> {
    let plain = store
        .fernet()
        .decrypt_value(blob.unwrap_or(""))
        .unwrap_or_default();
    match serde_json::from_str::<Value>(&plain) {
        Ok(v @ Value::Object(_)) => Some(v),
        _ => None,
    }
}

/// `database.get_custom_service(slug)` behind `is_custom_slug` (`_custom_service`).
/// `Ok(None)` for no such or no readable definition; a database error is a 500.
pub(crate) fn load_custom_service(
    store: &ServerStore,
    slug: &str,
) -> Result<Option<Value>, Response> {
    if !is_custom_slug(slug) {
        return Ok(None);
    }
    let blob: Option<Option<String>> = or_500(store.with_connection(|conn| {
        conn.query_row(
            "SELECT definition_encrypted FROM custom_services WHERE slug = ?1",
            params![slug],
            |r| r.get(0),
        )
        .optional()
    }))?;
    Ok(blob.and_then(|b| decode_custom(store, b.as_deref())))
}

/// `_custom_deployed_on(slug)`: where a custom service still runs or is recorded.
fn custom_deployed_on(store: &ServerStore, slug: &str) -> Result<Vec<String>, rusqlite::Error> {
    let workers = list_workers(store)?;
    let apps = worker_apps(store)?;
    let mut names: BTreeSet<String> = runs_on(&workers, &apps)
        .get(slug)
        .map(|rows| rows.iter().map(|r| r.worker.clone()).collect())
        .unwrap_or_default();
    let by_id: BTreeMap<i64, String> = workers
        .iter()
        .map(|w| {
            (
                w.id,
                if w.name.is_empty() {
                    w.id.to_string()
                } else {
                    w.name.clone()
                },
            )
        })
        .collect();
    let (placements, deployment): (Vec<i64>, Option<i64>) = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT worker_id FROM deployment_specs WHERE slug = ?1 ORDER BY worker_id")?;
        let rows = stmt
            .query_map([slug], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let dep = conn
            .query_row("SELECT 1 FROM deployments WHERE slug = ?1", [slug], |r| {
                r.get(0)
            })
            .optional()?;
        Ok::<_, rusqlite::Error>((rows, dep))
    })?;
    for wid in placements {
        names.insert(
            by_id
                .get(&wid)
                .cloned()
                .unwrap_or_else(|| format!("worker {wid}")),
        );
    }
    if names.is_empty() && deployment.is_some() {
        names.insert("a box CashPilotClub has a record for".to_owned());
    }
    Ok(names.into_iter().collect())
}

/// Every slug ever used, deleted ones too (`database.custom_service_slugs`).
fn custom_service_slugs(store: &ServerStore) -> Result<BTreeSet<String>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug FROM custom_services UNION SELECT slug FROM custom_service_tombstones",
        )?;
        stmt.query_map([], |r| r.get::<_, String>(0))?.collect()
    })
}

/// `database.save_custom_service(slug, definition)`: the JSON with sorted keys, encrypted.
fn save_custom_service(store: &ServerStore, slug: &str, def: &Value) -> Result<(), Response> {
    // serde_json's map is ordered, so this is `json.dumps(..., sort_keys=True)`'s key order.
    let text = def.to_string();
    let Ok(blob) = store.fernet().encrypt_value(&text) else {
        return Err(internal_error());
    };
    or_500(store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO custom_services (slug, definition_encrypted) VALUES (?1, ?2) \
             ON CONFLICT(slug) DO UPDATE SET definition_encrypted = excluded.definition_encrypted, \
             updated_at = datetime('now')",
            params![slug, blob],
        )
    }))?;
    Ok(())
}

/// `CustomServiceBody`: FastAPI's model check before the handler runs.
fn custom_body(
    headers: &axum::http::HeaderMap,
    bytes: &[u8],
) -> Result<Map<String, Value>, Response> {
    let body = model_body(headers, bytes, true)?;
    let mut errors = Vec::new();
    let mut out = Map::new();
    for (name, default) in [("name", None), ("image", None)] {
        out.insert(
            name.to_owned(),
            json!(str_field(&body, name, default, true, &mut errors)),
        );
    }
    match body.get("env") {
        None => {
            out.insert("env".to_owned(), json!([]));
        }
        Some(Value::Array(items)) => {
            for (i, item) in items.iter().enumerate() {
                if !item.is_object() {
                    errors.push(crate::s6a_support::issue(
                        json!(["body", "env", i]),
                        "dict_type",
                        "Input should be a valid dictionary",
                        Some(item.clone()),
                    ));
                }
            }
            out.insert("env".to_owned(), Value::Array(items.clone()));
        }
        Some(other) => errors.push(crate::s6a_support::issue(
            json!(["body", "env"]),
            "list_type",
            "Input should be a valid list",
            Some(other.clone()),
        )),
    }
    for name in ["command", "data_path", "mem_limit"] {
        out.insert(
            name.to_owned(),
            json!(str_field(&body, name, Some(""), true, &mut errors)),
        );
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(validation(errors))
    }
}

/// Port of `app/main.py:api_list_custom_services` (`GET /api/custom-services`).
async fn list_custom_services(
    State(state): State<CustomSvcState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let owner = principal
        .as_ref()
        .is_some_and(|Extension(p)| p.role == Role::Owner);
    let rows: Vec<(String, Option<String>)> = match state.store.with_connection(|conn| {
        let mut stmt =
            conn.prepare("SELECT slug, definition_encrypted FROM custom_services ORDER BY slug")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()
    }) {
        Ok(r) => r,
        Err(_) => return internal_error(),
    };
    let out: Vec<Value> = rows
        .into_iter()
        .filter_map(|(slug, blob)| {
            let def = decode_custom(&state.store, blob.as_deref())?;
            let svc = as_service(&slug, &def, false);
            Some(if owner { svc } else { redacted(svc) })
        })
        .collect();
    Json(Value::Array(out)).into_response()
}

/// Port of `app/main.py:api_create_custom_service` (`POST /api/custom-services`).
async fn create_custom_service(
    State(state): State<CustomSvcState>,
    tr: Tr,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match custom_body(&headers, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (def, warnings) = match validate(tr, &payload, None) {
        Ok(v) => v,
        Err(msg) => return detail(StatusCode::BAD_REQUEST, msg),
    };
    let taken = match or_500(custom_service_slugs(&state.store)) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let slug = make_slug(&text_of(&def, "name"), &taken);
    if let Err(r) = save_custom_service(&state.store, &slug, &def) {
        return r;
    }
    Json(json!({ "slug": slug, "warnings": warnings })).into_response()
}

/// Port of `app/main.py:api_update_custom_service` (`PUT /api/custom-services/{slug}`).
async fn update_custom_service(
    State(state): State<CustomSvcState>,
    tr: Tr,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match custom_body(&headers, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // Held until the new definition is saved. An edit that overlaps a delete would bring the
    // service back, and a first deploy records its copies only when it is done.
    let claim = state.actions.try_claim(&slug);
    let previous = match load_custom_service(&state.store, &slug) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return detail(
                StatusCode::NOT_FOUND,
                tr.t("api.custom_service_not_found", json!({ "slug": slug })),
            );
        }
        Err(r) => return r,
    };
    if claim.is_none() {
        return being_deployed(tr, &slug);
    }
    let (def, warnings) = match validate(tr, &payload, Some(&previous)) {
        Ok(v) => v,
        Err(msg) => return detail(StatusCode::BAD_REQUEST, msg),
    };
    if !text_of(&def, "data_path").is_empty() {
        let placements: Vec<i64> = match state.store.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT worker_id FROM deployment_specs WHERE slug = ?1 ORDER BY worker_id",
            )?;
            stmt.query_map([&slug], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()
        }) {
            Ok(p) => p,
            Err(_) => return internal_error(),
        };
        for wid in placements {
            let recorded = match or_500(state.store.get_deployment_spec(&slug, wid)) {
                Ok(r) => r,
                Err(r) => return r,
            };
            let instances = recorded
                .as_ref()
                .and_then(|r| r.get("instances"))
                .filter(|v| truthy(Some(v)))
                .map_or(1, |v| match v {
                    Value::Number(n) => n.as_f64().map_or(1, |f| f.trunc() as i64),
                    Value::String(s) => s.trim().parse::<i64>().unwrap_or(1),
                    Value::Bool(true) => 1,
                    _ => 1,
                });
            if instances > 1 {
                return detail(
                    StatusCode::CONFLICT,
                    tr.t(
                        "api.runs_several_copies_box_service",
                        json!({ "name": def["name"] }),
                    ),
                );
            }
        }
    }
    if let Err(r) = save_custom_service(&state.store, &slug, &def) {
        return r;
    }
    let deployed = match or_500(custom_deployed_on(&state.store, &slug)) {
        Ok(d) => !d.is_empty(),
        Err(r) => return r,
    };
    Json(json!({ "warnings": warnings, "deployed": deployed })).into_response()
}

fn being_deployed(tr: Tr, slug: &str) -> Response {
    detail(
        StatusCode::CONFLICT,
        tr.t("api.being_deployed_right_now_try", json!({ "slug": slug })),
    )
}

/// Port of `app/main.py:api_delete_custom_service` (`DELETE /api/custom-services/{slug}`).
async fn delete_custom_service(
    State(state): State<CustomSvcState>,
    tr: Tr,
    Path(slug): Path<String>,
) -> Response {
    match load_custom_service(&state.store, &slug) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return detail(
                StatusCode::NOT_FOUND,
                tr.t("api.custom_service_not_found", json!({ "slug": slug })),
            );
        }
        Err(r) => return r,
    }
    // Held until the definition is gone. While a first deploy pulls the image, no box
    // reports a container and nothing is recorded yet: only this claim shows the deploy.
    let claim = state.actions.try_claim(&slug);
    let where_ = match or_500(custom_deployed_on(&state.store, &slug)) {
        Ok(w) => w,
        Err(r) => return r,
    };
    if !where_.is_empty() {
        return detail(
            StatusCode::CONFLICT,
            tr.t(
                "api.still_deployed_remove_every_box",
                json!({ "slug": slug, "where": where_.join(", ") }),
            ),
        );
    }
    if claim.is_none() {
        return being_deployed(tr, &slug);
    }
    let deleted = state.store.with_connection_mut(|conn| {
        let tx = conn.transaction()?;
        let n = tx.execute("DELETE FROM custom_services WHERE slug = ?1", params![slug])?;
        if n > 0 {
            tx.execute(
                "INSERT OR IGNORE INTO custom_service_tombstones (slug) VALUES (?1)",
                params![slug],
            )?;
        }
        tx.commit()?;
        Ok::<_, rusqlite::Error>(n)
    });
    if deleted.is_err() {
        return internal_error();
    }
    Json(json!({ "status": "deleted" })).into_response()
}

pub(crate) fn routes(actions: ActionState) -> Router {
    let state = CustomSvcState {
        store: actions.store.clone(),
        actions,
    };
    Router::new()
        .route(
            "/api/custom-services",
            get(list_custom_services).post(create_custom_service),
        )
        .route(
            "/api/custom-services/{slug}",
            put(update_custom_service).delete(delete_custom_service),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A delete holds the claim of the service until the definition is gone. An edit that ran
    /// into it would write the definition again.
    #[tokio::test]
    async fn an_edit_during_a_delete_never_brings_the_service_back() {
        const SLUG: &str = "custom-held";
        let dir = tempfile::tempdir().unwrap();
        let options = cashpilot_store_server::OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        };
        let (store, _) = ServerStore::open(dir.path(), options).unwrap();
        let store = Arc::new(store);
        let auth = cashpilot_server_auth::AuthState::new(
            store.clone(),
            cashpilot_config::secrets::Secret::new("fixture-secret-key"),
            cashpilot_server_auth::BearerKeys::default(),
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let state = CustomSvcState {
            store: store.clone(),
            actions: ActionState::new(Arc::new(auth), None),
        };
        let before = json!({"name": "Held", "image": "nginx:1.27", "env": []});
        save_custom_service(&store, SLUG, &before).unwrap();
        let edit = || {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert("content-type", "application/json".parse().unwrap());
            let body = json!({"name": "Held", "image": "nginx:1.28", "env": []}).to_string();
            let path = Path(SLUG.to_owned());
            update_custom_service(
                State(state.clone()),
                Tr::EN,
                path,
                headers,
                Bytes::from(body),
            )
        };

        // Stands for a delete that is between its checks and the removal.
        let delete = state.actions.try_claim(SLUG).unwrap();
        assert_eq!(edit().await.status(), StatusCode::CONFLICT);
        let kept = load_custom_service(&store, SLUG).unwrap().unwrap();
        assert_eq!(kept["image"], "nginx:1.27");
        store
            .with_connection(|c| c.execute("DELETE FROM custom_services", []))
            .unwrap();
        drop(delete);
        assert_eq!(edit().await.status(), StatusCode::NOT_FOUND);
        assert!(load_custom_service(&store, SLUG).unwrap().is_none());
    }

    #[test]
    fn image_refs_match_3x() {
        for ok in [
            "busybox:1",
            "ghcr.io/x/foo:1.2",
            "localhost:5000/a/b",
            "a__b",
            "a--b:1",
        ] {
            assert!(image_ref().is_match(ok), "{ok}");
        }
        for bad in [
            "busybox:",
            "busybox@",
            "foo..bar:1",
            "foo_-bar:1",
            "Busybox",
            "a/:1",
        ] {
            assert!(!image_ref().is_match(bad), "{bad}");
        }
    }

    #[test]
    fn slugs_and_paths_match_3x() {
        let taken = BTreeSet::from(["custom-foo".to_owned()]);
        assert_eq!(make_slug("Kelvin", &taken), "custom-kelvin");
        assert_eq!(make_slug("Foo", &taken), "custom-foo-v2");
        assert_eq!(make_slug("Foo 2", &taken), "custom-foo2");
        assert_eq!(make_slug("Next", &taken), "custom-servicenext");
        assert_eq!(make_slug("!!!", &taken), "custom-service");
        assert_eq!(posix_normpath("//a"), "//a");
        assert_eq!(posix_normpath("/a/../b"), "/b");
        assert_eq!(posix_normpath("///a"), "/a");
    }
}
