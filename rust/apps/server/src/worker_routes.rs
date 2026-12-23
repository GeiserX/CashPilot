//! Dashboard actions that use the authenticated worker proxy.
use crate::{
    live_routes::{load_catalog, resolve_locale},
    worker_proxy::{ApiError, WorkerRecord, list_workers, load_worker, proxy_to_worker, tr},
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{MatchedPath, Path, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_server_auth::{AuthMethod, AuthState, Principal};
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) mod chains;
pub(crate) mod proxy;
mod proxy_edit;
mod readings;
mod secrets;
mod wireguard;

type Shared = Arc<WorkerApi>;
type Reply = Result<Json<Value>, ApiError>;

struct WorkerApi {
    auth: Arc<AuthState>,
    reveals: Mutex<HashMap<String, Vec<Instant>>>,
    attempts: Mutex<HashMap<String, Instant>>,
    baselines: Mutex<cashpilot_readings_api::Baselines>,
    proxies: Arc<proxy::Locks>,
    chains: chains::Chains,
}

impl WorkerApi {
    fn store(&self) -> &ServerStore {
        &self.auth.store
    }
    async fn call(
        &self,
        id: i64,
        method: Method,
        path: &str,
        body: Option<&Value>,
        lang: &str,
        timeout: u64,
    ) -> Result<Value, ApiError> {
        proxy_to_worker(
            self.store(),
            self.auth.bearer.fleet.as_ref(),
            id,
            method,
            path,
            None,
            body,
            None,
            lang,
            Duration::from_secs(timeout),
        )
        .await
    }
}

pub(crate) fn routes(
    auth: Arc<AuthState>,
    proxies: Arc<proxy::Locks>,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Router {
    let state = Arc::new(WorkerApi {
        auth,
        reveals: Mutex::default(),
        attempts: Mutex::default(),
        baselines: Mutex::default(),
        proxies,
        chains: chains::Chains::new(now),
    });
    Router::new()
        .route("/api/workers/{worker_id}/isolation-check", post(check))
        .route("/api/workers/{worker_id}/secure-vm/selftest", post(check))
        .route("/api/workers/{worker_id}/gvisor-check", post(check))
        .route("/api/workers/{worker_id}/isolation", post(check))
        .route("/api/update-info", get(update_info))
        .route("/api/update", post(update))
        .route("/api/restore", post(secrets::restore))
        .route(
            "/api/services/{slug}/wallet-seed/reveal",
            post(secrets::reveal),
        )
        .route(
            "/api/payout-registry/{slug}/backup-export",
            post(secrets::export),
        )
        .route("/api/payout-balances", get(chains::balances))
        .route("/api/payout-receipts", get(chains::receipts))
        .route("/api/payout-registry", get(readings::registry))
        .route(
            "/api/services/{slug}/producer-state",
            get(readings::producer),
        )
        .route(
            "/api/services/{slug}/test-credentials",
            post(readings::credentials),
        )
        .merge(proxy::routes())
        .with_state(state)
}

fn error(status: StatusCode, lang: &str, key: &str) -> ApiError {
    ApiError::new(status, tr(lang, key, Value::Null))
}
fn internal(_: impl std::fmt::Display) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}
fn invalid_opt(kind: &str, loc: Value, msg: &str, input: Option<&Value>) -> ApiError {
    let mut item = serde_json::Map::new();
    item.insert("type".to_owned(), json!(kind));
    item.insert("loc".to_owned(), loc);
    item.insert("msg".to_owned(), json!(msg));
    if let Some(v) = input {
        item.insert("input".to_owned(), v.clone());
    }
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        Value::Array(vec![Value::Object(item)]),
    )
}
fn invalid(kind: &str, loc: Value, msg: &str, input: &Value) -> ApiError {
    invalid_opt(kind, loc, msg, Some(input))
}
pub(crate) fn collect_422<T>(
    res: Result<T, ApiError>,
    errs: &mut Vec<Value>,
) -> Result<Option<T>, ApiError> {
    match res {
        Ok(v) => Ok(Some(v)),
        Err(err) => {
            if let Some(items) = err.detail.as_array() {
                let is_json_invalid = items
                    .first()
                    .and_then(|v| v.get("type"))
                    .and_then(Value::as_str)
                    == Some("json_invalid");
                if is_json_invalid {
                    return Err(err);
                }
                errs.extend(items.iter().cloned());
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

pub(crate) fn integer(raw: &str, source: &str, name: &str) -> Result<i64, ApiError> {
    let include_input = !(source == "path" && name == "proxy_id");
    let raw_val = json!(raw);
    let input = include_input.then_some(&raw_val);
    match crate::s6a_support::parse_query_int_checked(raw) {
        crate::s6a_support::QueryInt::InRange(n) => Ok(n),
        crate::s6a_support::QueryInt::Overflow => Err(invalid_opt(
            "int_parsing_size",
            json!([source, name]),
            "Unable to parse input string as an integer, exceeded maximum size",
            input,
        )),
        crate::s6a_support::QueryInt::Invalid(kind, msg) => {
            Err(invalid_opt(kind, json!([source, name]), msg, input))
        }
    }
}
pub(crate) fn query_id(uri: &Uri) -> Result<Option<i64>, ApiError> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == "worker_id")
        .last()
        .map(|(_, v)| integer(&v, "query", "worker_id"))
        .transpose()
}
fn object(bytes: &Bytes, lang: &str) -> Result<Value, ApiError> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, lang, "api.expected_json_object"))
}
pub(crate) enum Field {
    RequiredInteger(&'static str),
    OptionalInteger(&'static str),
    RequiredString(&'static str),
    NonNullString(&'static str),
    Strings(&'static str),
    OptionalStrings(&'static str),
    String(&'static str),
    StringMap(&'static str),
    NonNullStringMap(&'static str),
    Object(&'static str),
    Bool(&'static str),
    StrictBool(&'static str),
    WalletSeed(&'static str),
}

fn model_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_f64()? {
            0.0 => Some(false),
            1.0 => Some(true),
            _ => None,
        },
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "0" | "false" | "f" | "n" | "no" | "off" => Some(false),
            "1" | "true" | "t" | "y" | "yes" | "on" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn json_error(bytes: &[u8], err: serde_json::Error) -> ApiError {
    let offset = bytes
        .split(|b| *b == b'\n')
        .take(err.line().saturating_sub(1))
        .map(|l| l.len() + 1)
        .sum::<usize>();
    let end = if err.is_eof() {
        bytes.len()
    } else {
        offset + err.column().saturating_sub(1)
    };
    let pos = String::from_utf8_lossy(&bytes[..end.min(bytes.len())])
        .chars()
        .count();
    let msg = err.to_string();
    let reason = if msg.contains("key must be a string")
        || msg.contains("parsing an object") && bytes.trim_ascii_end().ends_with(b"{")
    {
        "Expecting property name enclosed in double quotes"
    } else if msg.contains("expected `:`") {
        "Expecting ':' delimiter"
    } else if msg.contains("trailing characters") {
        "Extra data"
    } else if msg.contains("expected `,`")
        || msg.contains("parsing an object")
        || msg.contains("parsing a list")
    {
        "Expecting ',' delimiter"
    } else {
        "Expecting value"
    };
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{
            "type":"json_invalid","loc":["body",pos],"msg":"JSON decode error",
            "input":{},"ctx":{"error":reason}
        }]),
    )
}

// Pydantic collects all field errors in declaration order. Unknown properties
// (notably env supplied to the draft route) never become deploy inputs.
pub(crate) fn model(bytes: &Bytes, required: bool, fields: &[Field]) -> Result<Value, ApiError> {
    let mut body: Value = if bytes.is_empty() {
        if required {
            return Err(invalid(
                "missing",
                json!(["body"]),
                "Field required",
                &Value::Null,
            ));
        }
        json!({})
    } else {
        serde_json::from_slice(bytes).map_err(|e| json_error(bytes, e))?
    };
    if body.is_null() && !required {
        body = json!({});
    }
    if !body.is_object() {
        return Err(invalid(
            "model_attributes_type",
            json!(["body"]),
            "Input should be a valid dictionary or object to extract fields from",
            &body,
        ));
    }
    let mut failures = Vec::new();
    let mut push = |kind: &str, loc: Value, msg: &str, input: &Value| {
        failures.push(json!({"type":kind,"loc":loc,"msg":msg,"input":input}));
    };
    for field in fields {
        match *field {
            Field::RequiredInteger(k) | Field::RequiredString(k) if body.get(k).is_none() => {
                push("missing", json!(["body", k]), "Field required", &body)
            }
            Field::RequiredInteger(k) => {
                let v = &body[k];
                if let Some(n) = v
                    .as_i64()
                    .or_else(|| v.as_bool().map(i64::from))
                    .or_else(|| {
                        v.as_f64()
                            .filter(|f| {
                                f.is_finite()
                                    && f.fract() == 0.0
                                    && *f >= -9_223_372_036_854_775_808.0
                                    && *f < 9_223_372_036_854_775_808.0
                            })
                            .map(|f| f as i64)
                    })
                {
                    body[k] = json!(n)
                } else if let Some(s) = v.as_str() {
                    match crate::s6a_support::parse_query_int_checked(s) {
                        crate::s6a_support::QueryInt::InRange(n) => body[k] = json!(n),
                        crate::s6a_support::QueryInt::Overflow => push(
                            "int_parsing_size",
                            json!(["body", k]),
                            "Unable to parse input string as an integer, exceeded maximum size",
                            v,
                        ),
                        crate::s6a_support::QueryInt::Invalid(kind, msg) => {
                            push(kind, json!(["body", k]), msg, v)
                        }
                    }
                } else if v.is_number() {
                    if v.as_u64().is_some()
                        || v.as_f64()
                            .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
                    {
                        push(
                            "int_parsing_size",
                            json!(["body", k]),
                            "Unable to parse input string as an integer, exceeded maximum size",
                            v,
                        )
                    } else {
                        push(
                            "int_from_float",
                            json!(["body", k]),
                            "Input should be a valid integer, got a number with a fractional part",
                            v,
                        )
                    }
                } else {
                    push(
                        "int_type",
                        json!(["body", k]),
                        "Input should be a valid integer",
                        v,
                    )
                }
            }
            Field::OptionalInteger(k) if body.get(k).is_some() && !body[k].is_null() => {
                let v = &body[k];
                if let Some(n) = v
                    .as_i64()
                    .or_else(|| v.as_bool().map(i64::from))
                    .or_else(|| {
                        v.as_f64()
                            .filter(|f| {
                                f.is_finite()
                                    && f.fract() == 0.0
                                    && *f >= -9_223_372_036_854_775_808.0
                                    && *f < 9_223_372_036_854_775_808.0
                            })
                            .map(|f| f as i64)
                    })
                {
                    body[k] = json!(n)
                } else if let Some(s) = v.as_str() {
                    match crate::s6a_support::parse_query_int_checked(s) {
                        crate::s6a_support::QueryInt::InRange(n) => body[k] = json!(n),
                        crate::s6a_support::QueryInt::Overflow => push(
                            "int_parsing_size",
                            json!(["body", k]),
                            "Unable to parse input string as an integer, exceeded maximum size",
                            v,
                        ),
                        crate::s6a_support::QueryInt::Invalid(kind, msg) => {
                            push(kind, json!(["body", k]), msg, v)
                        }
                    }
                } else if v.is_number() {
                    if v.as_u64().is_some()
                        || v.as_f64()
                            .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
                    {
                        push(
                            "int_parsing_size",
                            json!(["body", k]),
                            "Unable to parse input string as an integer, exceeded maximum size",
                            v,
                        )
                    } else {
                        push(
                            "int_from_float",
                            json!(["body", k]),
                            "Input should be a valid integer, got a number with a fractional part",
                            v,
                        )
                    }
                } else {
                    push(
                        "int_type",
                        json!(["body", k]),
                        "Input should be a valid integer",
                        v,
                    )
                }
            }
            Field::RequiredString(k) if !body[k].is_string() => push(
                "string_type",
                json!(["body", k]),
                "Input should be a valid string",
                &body[k],
            ),
            Field::Strings(k) if body.get(k).is_some() => {
                if let Some(values) = body[k].as_array() {
                    for (i, v) in values.iter().enumerate() {
                        if !v.is_string() {
                            push(
                                "string_type",
                                json!(["body", k, i]),
                                "Input should be a valid string",
                                v,
                            )
                        }
                    }
                } else {
                    push(
                        "list_type",
                        json!(["body", k]),
                        "Input should be a valid list",
                        &body[k],
                    )
                }
            }
            Field::OptionalStrings(k) if body.get(k).is_some() && !body[k].is_null() => {
                if let Some(values) = body[k].as_array() {
                    for (i, v) in values.iter().enumerate() {
                        if !v.is_string() {
                            push(
                                "string_type",
                                json!(["body", k, i]),
                                "Input should be a valid string",
                                v,
                            )
                        }
                    }
                } else {
                    push(
                        "list_type",
                        json!(["body", k]),
                        "Input should be a valid list",
                        &body[k],
                    )
                }
            }
            Field::StrictBool(k) if body.get(k).is_some() => {
                if !body[k].is_boolean() {
                    push(
                        "bool_type",
                        json!(["body", k]),
                        "Input should be a valid boolean",
                        &body[k],
                    );
                }
            }
            Field::WalletSeed(k) if body.get(k).is_some() && !body[k].is_null() => {
                if let Some(obj) = body[k].as_object() {
                    match obj.get("mode") {
                        None => push(
                            "missing",
                            json!(["body", k, "mode"]),
                            "Field required",
                            &body[k],
                        ),
                        Some(v) if matches!(v.as_str(), Some("generate" | "import")) => {}
                        Some(v) => push(
                            "literal_error",
                            json!(["body", k, "mode"]),
                            "Input should be 'generate' or 'import'",
                            v,
                        ),
                    }
                    if let Some(phrase) = obj.get("phrase")
                        && !phrase.is_null()
                        && !phrase.is_string()
                    {
                        push(
                            "string_type",
                            json!(["body", k, "phrase"]),
                            "Input should be a valid string",
                            phrase,
                        );
                    }
                } else {
                    push(
                        "model_attributes_type",
                        json!(["body", k]),
                        "Input should be a valid dictionary or object to extract fields from",
                        &body[k],
                    );
                }
            }
            Field::Bool(k) if body.get(k).is_some() => {
                let v = &body[k];
                if let Some(b) = model_bool(v) {
                    body[k] = json!(b)
                } else if v.is_string()
                    || v.as_i64().is_some()
                    || v.as_f64().is_some_and(|f| f.fract() == 0.0)
                {
                    push(
                        "bool_parsing",
                        json!(["body", k]),
                        "Input should be a valid boolean, unable to interpret input",
                        v,
                    );
                } else {
                    push(
                        "bool_type",
                        json!(["body", k]),
                        "Input should be a valid boolean",
                        v,
                    );
                }
            }
            Field::String(k) if !body[k].is_null() && !body[k].is_string() => {
                push(
                    "string_type",
                    json!(["body", k]),
                    "Input should be a valid string",
                    &body[k],
                );
            }
            Field::NonNullString(k) if body.get(k).is_some() && !body[k].is_string() => {
                push(
                    "string_type",
                    json!(["body", k]),
                    "Input should be a valid string",
                    &body[k],
                );
            }
            Field::Object(k) if body.get(k).is_some() && !body[k].is_object() => {
                push(
                    "dict_type",
                    json!(["body", k]),
                    "Input should be a valid dictionary",
                    &body[k],
                );
            }
            Field::StringMap(k) if !body[k].is_null() => {
                if let Some(map) = body[k].as_object() {
                    for (id, val) in map {
                        if !val.is_string() {
                            push(
                                "string_type",
                                json!(["body", k, id]),
                                "Input should be a valid string",
                                val,
                            );
                        }
                    }
                } else {
                    push(
                        "dict_type",
                        json!(["body", k]),
                        "Input should be a valid dictionary",
                        &body[k],
                    );
                }
            }
            Field::NonNullStringMap(k) if body.get(k).is_some() => {
                if let Some(map) = body[k].as_object() {
                    for (id, val) in map {
                        if !val.is_string() {
                            push(
                                "string_type",
                                json!(["body", k, id]),
                                "Input should be a valid string",
                                val,
                            );
                        }
                    }
                } else {
                    push(
                        "dict_type",
                        json!(["body", k]),
                        "Input should be a valid dictionary",
                        &body[k],
                    );
                }
            }
            _ => {}
        }
    }
    if failures.is_empty() {
        Ok(body)
    } else {
        Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(failures),
        ))
    }
}

// FastAPI resolves path/query parameters before a guard called inside the handler.
// Dependency-guarded proxy routes instead validate in the handler, after auth.
pub(crate) async fn validate(mut req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or("");
    if req.method() == Method::POST && route == "/api/identities/{identity_id}/change" {
        let id = req.uri().path().split('/').nth(3).unwrap_or_default();
        let decoded = url::form_urlencoded::parse(format!("id={id}").as_bytes())
            .next()
            .unwrap()
            .1
            .into_owned();
        if let Err(e) = integer(&decoded, "path", "identity_id") {
            return e.into_response();
        }
    }
    let valid = match (req.method(), route) {
        (
            &Method::POST,
            "/api/workers/{worker_id}/isolation-check"
            | "/api/workers/{worker_id}/gvisor-check"
            | "/api/workers/{worker_id}/isolation"
            | "/api/workers/{worker_id}/secure-vm/selftest",
        ) => {
            let id = req.uri().path().split('/').nth(3).unwrap_or_default();
            integer(
                &url::form_urlencoded::parse(format!("id={id}").as_bytes())
                    .next()
                    .unwrap()
                    .1,
                "path",
                "worker_id",
            )
            .map(Some)
        }
        (&Method::GET, "/api/update-info" | "/api/services/{slug}/producer-state")
        | (&Method::POST, "/api/update" | "/api/services/{slug}/wallet-seed/reveal") => {
            query_id(req.uri())
        }
        _ => return next.run(req).await,
    };
    match valid {
        Err(e) => e.into_response(),
        Ok(id) => {
            req.extensions_mut().insert(WorkerId(id));
            next.run(req).await
        }
    }
}
#[derive(Clone, Copy)]
struct WorkerId(Option<i64>);

async fn check(
    State(api): State<Shared>,
    route: MatchedPath,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Reply {
    let id = integer(&raw, "path", "worker_id")?;
    let (path, timeout, body) = match route.as_str() {
        "/api/workers/{worker_id}/isolation-check" => ("/api/isolation-check", 120, None),
        "/api/workers/{worker_id}/gvisor-check" => ("/api/layers/gvisor-check", 180, None),
        "/api/workers/{worker_id}/secure-vm/selftest" => ("/api/secure-vm/selftest", 15, None),
        _ => ("/api/isolation", 60, Some(json!({"enable":true}))),
    };
    api.call(
        id,
        Method::POST,
        path,
        body.as_ref(),
        resolve_locale(&headers),
        timeout,
    )
    .await
    .map(Json)
}

fn update_worker(api: &WorkerApi, wid: Option<i64>, lang: &str) -> Result<i64, ApiError> {
    let id = crate::worker_proxy::resolve_worker_id_for(api.store(), wid, lang)?;
    if load_worker(api.store(), id).is_some_and(|w| w.is_desktop()) {
        return Err(error(
            StatusCode::CONFLICT,
            lang,
            "api.cashpilot_desktop_updates_itself_own",
        ));
    }
    Ok(id)
}
fn managed(store: &ServerStore, cid: &str) -> Result<bool, ApiError> {
    Ok(!cid.is_empty()
        && store
            .get_config(&format!("worker_{cid}_upgrade_mode"))
            .map_err(internal)?
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("managed")))
}
async fn update(
    State(api): State<Shared>,
    Extension(WorkerId(wid)): Extension<WorkerId>,
    headers: HeaderMap,
) -> Reply {
    let lang = resolve_locale(&headers);
    let id = update_worker(&api, wid, lang)?;
    let cid = load_worker(api.store(), id)
        .map(|w| w.client_id)
        .unwrap_or_default();
    if !managed(api.store(), &cid)? {
        return Err(error(
            StatusCode::CONFLICT,
            lang,
            "api.update_announce_only",
        ));
    }
    api.call(id, Method::POST, "/api/update/self", None, lang, 120)
        .await
        .map(Json)
}
async fn update_info(
    State(api): State<Shared>,
    Extension(WorkerId(wid)): Extension<WorkerId>,
    headers: HeaderMap,
) -> Reply {
    let lang = resolve_locale(&headers);
    let id = update_worker(&api, wid, lang)?;
    let mut info = api
        .call(id, Method::GET, "/api/update/info", None, lang, 30)
        .await?;
    if !info.is_object() {
        return Err(internal("invalid update info"));
    }
    let worker = load_worker(api.store(), id);
    let cid = worker
        .as_ref()
        .map(|w| w.client_id.as_str())
        .unwrap_or_default();
    let current = worker
        .as_ref()
        .and_then(|w| w.system_info["version"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("dev");
    let version = current.strip_prefix('v').unwrap_or(current);
    let mut parts = version.split('.');
    let series = (0..2).all(|_| {
        parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    });
    info["upgrade_mode"] = json!(if managed(api.store(), cid)? {
        "managed"
    } else {
        "announce"
    });
    info["client_id"] = json!(cid);
    info["current"] = json!(current);
    info["current_display"] = json!(if series {
        format!("v{version}")
    } else {
        current.to_owned()
    });
    // update_check.state before the scheduler has supplied a release.
    info["latest"] = Value::Null;
    for field in ["known", "behind", "patch_available"] {
        info[field] = json!(false);
    }
    Ok(Json(info))
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}
fn rows(data: &Value) -> &[Value] {
    data.as_array().map_or(&[], Vec::as_slice)
}
fn decoded(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_default()
}
fn inventory(worker: &WorkerRecord) -> Vec<Value> {
    let mut result = Vec::new();
    if worker.is_android() {
        for app in rows(&decoded(&worker.apps_raw)) {
            if let Some(slug) = text(&app["slug"]) {
                result.push(json!({"slug":slug,"status":match app["running"].as_bool(){Some(true)=>"running",Some(false)=>"stopped",None=>"unknown"}}));
            }
        }
    } else {
        result.extend(
            rows(&decoded(&worker.containers_raw))
                .iter()
                .filter(|c| text(&c["slug"]).is_some())
                .cloned(),
        );
        result.extend(
            rows(&worker.system_info["proxied"])
                .iter()
                .filter(|c| c["routed"] == true && text(&c["slug"]).is_some())
                .cloned(),
        );
    }
    for c in &mut result {
        c["_worker_id"] = json!(worker.id);
        c["_node"] = json!(worker.name);
    }
    result
}
