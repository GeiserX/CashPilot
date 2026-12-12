use super::{
    Error, Messages, Op, error, integer, invalid, list, name, present, slug_of, text, worker,
};
use axum::http::StatusCode as Code;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

mod copies;
mod rules;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Request {
    env: HashMap<String, String>,
    replace_existing: bool,
    expected_containers: Option<HashMap<String, String>>,
    hostname: Option<String>,
    instances: Option<i64>,
    image: Option<String>,
    rename_devices: bool,
    allow_shared_identity: bool,
    route: Option<i64>,
    route_acknowledged: Option<Vec<String>>,
}
pub(super) fn request(op: Op, bytes: &[u8]) -> Result<Request, Error> {
    if op == Op::Ignore {
        return Ok(Request::default());
    }
    let mut raw: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(bytes).map_err(|_| {
            invalid(
                json!(["body", 0]),
                "json_invalid",
                "JSON decode error",
                json!({}),
            )
        })?
    };
    if raw.is_null() {
        return if op == Op::Copies {
            Ok(Request::default())
        } else {
            Err(invalid(
                json!(["body"]),
                "missing",
                "Field required",
                Value::Null,
            ))
        };
    }
    if !raw.is_object() {
        return Err(invalid(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
            Value::Null,
        ));
    }
    if let Some(b) = raw.get("replace_existing")
        && !b.is_boolean()
    {
        return Err(invalid(
            json!(["body", "replace_existing"]),
            "bool_type",
            "Input should be a valid boolean",
            if b.is_number() {
                b.clone()
            } else {
                Value::Null
            },
        ));
    }
    for key in ["instances", "route"] {
        if let Some(v) = raw.get(key).filter(|v| !v.is_null()) {
            let n = integer(v).ok_or_else(|| {
                invalid(
                    json!(["body", key]),
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                    Value::Null,
                )
            })?;
            raw[key] = n.into();
        }
    }
    if let Some(obj) = raw.as_object_mut() {
        // No secret-bearing choices are part of this simulation.
        obj.retain(|k, _| {
            matches!(
                k.as_str(),
                "env"
                    | "replace_existing"
                    | "expected_containers"
                    | "hostname"
                    | "instances"
                    | "image"
                    | "rename_devices"
                    | "allow_shared_identity"
                    | "route"
                    | "route_acknowledged"
            )
        });
    }
    serde_json::from_value(raw).map_err(|_| {
        invalid(
            json!(["body"]),
            "value_error",
            "Invalid deploy request",
            Value::Null,
        )
    })
}

pub(super) struct Input<'a> {
    pub op: Op,
    pub slug: &'a str,
    pub id: Option<i64>,
    pub service: Option<&'a Value>,
    pub fixture: &'a Value,
    pub m: &'a Messages<'a>,
    pub body: Request,
}

#[derive(Default)]
pub(super) struct Plans {
    records: HashMap<(String, i64), Value>,
    ignored: HashMap<String, String>,
    pending: HashMap<(String, i64, i64), bool>,
}
fn fixture_record<'a>(f: &'a Value, slug: &str, id: i64) -> &'a Value {
    list(&f["deployments"])
        .iter()
        .find(|d| d["slug"] == slug && d["worker_id"] == id)
        .map(|d| d.get("spec").unwrap_or(d))
        .unwrap_or(&Value::Null)
}
fn route_of(rec: &Value) -> Option<i64> {
    rec["route"]["proxy_id"].as_i64().filter(|&v| v > 0)
}
fn choose_worker(f: &Value, id: Option<i64>, m: &Messages<'_>) -> Result<i64, Error> {
    if let Some(id) = id {
        return Ok(id);
    }
    let mut candidates = list(&f["workers"])
        .iter()
        .filter(|w| {
            w["status"] == "online"
                && present(&w["url"])
                && w["system_info"]["device_type"] != "desktop"
        })
        .filter_map(|w| w["id"].as_i64());
    match (candidates.next(), candidates.next()) {
        (Some(id), None) => Ok(id),
        (None, _) => Err(error(
            Code::SERVICE_UNAVAILABLE,
            m.t("api.no_workers_online_can_receive", &Value::Null),
        )),
        _ => Err(error(
            Code::BAD_REQUEST,
            m.t("api.worker_id_required_multiple_workers", &Value::Null),
        )),
    }
}

struct Target<'a> {
    slug: &'a str,
    id: i64,
    svc: &'a Value,
    d: &'a Value,
    w: &'a Value,
    f: &'a Value,
    record: &'a Value,
    m: &'a Messages<'a>,
    body: &'a Request,
}
impl Plans {
    pub(super) fn instances(&self, f: &Value, slug: &str, id: i64) -> Option<i64> {
        integer(
            &self
                .records
                .get(&(slug.to_owned(), id))
                .unwrap_or_else(|| fixture_record(f, slug, id))["instances"],
        )
        .filter(|&n| n != 0)
    }
    pub(super) fn has_slug(&self, slug: &str) -> bool {
        self.records.keys().any(|(s, _)| s == slug)
    }
    pub(super) fn apply(&mut self, input: Input<'_>) -> Result<Value, Error> {
        let Input {
            op,
            slug,
            id,
            service,
            fixture: f,
            m,
            body,
        } = input;
        let missing = || {
            error(
                Code::NOT_FOUND,
                m.t("api.service_not_found", &json!({"slug":slug})),
            )
        };
        if op == Op::Ignore {
            let id = id.ok_or_else(|| {
                invalid(
                    json!(["query", "worker_id"]),
                    "missing",
                    "Field required",
                    Value::Null,
                )
            })?;
            self.ignored.insert(
                format!("{slug}|{id}"),
                catalog_fingerprint(service.ok_or_else(missing)?),
            );
            return Ok(json!({"status":"ignored"}));
        }
        let mut id = id;
        if op != Op::Deploy {
            id = Some(choose_worker(f, id, m)?)
        }
        let custom = slug.starts_with("custom-");
        if op == Op::Deploy && custom && list(&f["deleting"]).iter().any(|v| v == slug) {
            return Err(error(
                Code::CONFLICT,
                m.t("api.being_deleted", &json!({"slug":slug})),
            ));
        }
        let svc = service
            .or_else(|| {
                list(&f["custom_services"])
                    .iter()
                    .find(|s| custom && s["slug"] == slug)
            })
            .ok_or_else(missing)?;
        if op == Op::Deploy {
            if custom && body.image.as_deref().is_some_and(|i| !i.trim().is_empty()) {
                return Err(error(
                    Code::BAD_REQUEST,
                    m.t("api.change_image_editing_custom_service", &Value::Null),
                ));
            }
            if custom && body.env.values().any(|v| !v.trim().is_empty()) {
                return Err(error(
                    Code::BAD_REQUEST,
                    m.t("api.edit_custom_service_change_variables", &Value::Null),
                ));
            }
            let status = text(&svc["status"]);
            if matches!(status, "broken" | "dead" | "dropped") {
                return Err(error(
                    if status == "broken" {
                        Code::CONFLICT
                    } else {
                        Code::GONE
                    },
                    m.t(
                        "api.service_no_longer_available_deployment",
                        &json!({"slug":slug,"status":status}),
                    ),
                ));
            }
        }
        let id = choose_worker(f, id, m)?;
        let key = (slug.to_owned(), id);
        // Own the previous plan while calculating a replacement. No write occurs on refusal.
        let saved = self.records.get(&key).cloned();
        let record = saved
            .as_ref()
            .unwrap_or_else(|| fixture_record(f, slug, id));
        let target = Target {
            slug,
            id,
            svc,
            d: &svc["docker"],
            w: worker(f, id),
            f,
            record,
            m,
            body: &body,
        };
        let copies = target.copies(self, route_of(record), true);
        if op == Op::Copies {
            if !present(record) {
                return Err(target.fail(Code::CONFLICT, "api.not_deployed_worker"));
            }
            target.confirm(copies::keys(&copies), false)?;
            target.step_up(present(&record["custom_image"]))?;
            let notes = target.refresh(self, &copies);
            return Ok(json!({"status":"renamed","kept_from_previous_deployment":notes}));
        }
        let renames = target.renames();
        if op == Op::Names {
            let worker = target.w["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("node {id}"));
            let missing = if renames.is_empty() {
                vec![]
            } else {
                target.missing()
            };
            let copies: Vec<_> = copies
                .iter()
                .filter(|c| !present(&c["removing_since"]))
                .map(|c| format!("proxied copy p{}", c["proxy_id"]))
                .collect();
            return Ok(
                json!({"worker":worker,"renames":renames,"missing":missing,"copies":copies}),
            );
        }
        let (next, mut notes) = target.validate(&renames)?;
        if body.rename_devices && !renames.is_empty() {
            let all = target.copies(self, route_of(&next), false);
            notes.extend(target.refresh(self, &all));
        }
        self.records.insert(key, next);
        let observation = &target.w["observations"][slug];
        let mut response = json!({"status":"deployed","container_id":observation["container_id"].as_str().unwrap_or("remote")});
        let failed: Vec<_> = list(&observation["failed_volumes"])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if !failed.is_empty() {
            notes.push(format!(
                "volumes: Docker kept {} of the copies removed; delete it by hand",
                failed.join(", ")
            ));
            response["failed_volumes"] = json!(failed);
        }
        if !notes.is_empty() {
            response["kept_from_previous_deployment"] = json!(notes)
        }
        Ok(response)
    }
}

/// Deterministic device name using only the synthetic worker identity.
pub fn device_hostname(prefix: &str, client_id: &str, id: i64) -> String {
    static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9-]+").unwrap());
    let clean = UNSAFE.replace_all(&prefix.to_lowercase(), "-").into_owned();
    let clean = clean.trim_matches('-');
    let clean = clean[..clean.len().min(32)].trim_matches('-');
    let prefix = if clean.is_empty() { "cashpilot" } else { clean };
    let identity = if client_id.is_empty() {
        format!("worker-id:{id}")
    } else {
        client_id.to_owned()
    };
    let digest = Sha256::digest(format!("cashpilot-device-name:{identity}"));
    format!("{prefix}-{}", &format!("{digest:x}")[..8])
}
fn default_value(var: &Value) -> String {
    match &var["default"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        v => v.to_string(),
    }
}
fn label(var: &Value) -> &str {
    var["label"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| text(&var["key"]))
}
impl Target<'_> {
    fn fail(&self, code: Code, key: &str) -> Error {
        error(
            code,
            self.m.t(
                key,
                &json!({"name":name(self.svc),"slug":self.slug,"max_instances":10}),
            ),
        )
    }
    fn has(&self, feature: &str) -> bool {
        list(&self.w["system_info"]["features"])
            .iter()
            .any(|x| x == feature)
    }
    fn posted(&self, key: &str) -> &str {
        self.body.env.get(key).map_or("", |s| s.trim())
    }
    fn prefix(&self) -> &str {
        self.f["hostname_prefix"].as_str().unwrap_or("cashpilot")
    }
    fn hostname(&self) -> String {
        self.body
            .hostname
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| device_hostname(self.prefix(), text(&self.w["client_id"]), self.id))
    }
    fn renames(&self) -> Vec<Value> {
        if self.body.hostname.as_deref().is_some_and(|v| !v.is_empty()) {
            return vec![];
        }
        let host = self.hostname();
        let unrecorded = self.record.is_null()
            && list(&self.w["containers"])
                .iter()
                .any(|c| c["slug"] == self.slug);
        let mut result = vec![];
        for var in list(&self.d["env"]) {
            let key = text(&var["key"]);
            let template = text(&var["default"]);
            if var["secret"] == true || !template.contains("{hostname}") {
                continue;
            }
            let posted = self.posted(key);
            if !posted.is_empty() && posted != template {
                continue;
            }
            let legacy = template.replace("{hostname}", self.prefix());
            let old = if unrecorded {
                legacy.as_str()
            } else {
                text(&self.record["env"][key])
            };
            if old != legacy && old != template {
                continue;
            }
            let new = template.replace("{hostname}", &host);
            if old != new {
                result.push(json!({"key":key,"label":label(var),"old":old,"new":new}))
            }
        }
        result
    }
    fn provided(&self, key: &str) -> bool {
        list(&self.record["present"])
            .iter()
            .chain(list(&self.w["observations"][self.slug]["present"]))
            .any(|v| v == key)
            || !text(&self.record["env"][key]).trim().is_empty()
    }
    fn missing(&self) -> Vec<&str> {
        list(&self.d["env"])
            .iter()
            .filter(|v| {
                let key = text(&v["key"]);
                v["required"] == true
                    && default_value(v).trim().is_empty()
                    && self.posted(key).is_empty()
                    && !self.provided(key)
            })
            .map(label)
            .collect()
    }
}

// drift.py hashes Python's JSON representation, including ASCII escaping and spaces.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort_unstable();
            let rows = keys
                .into_iter()
                .map(|key| format!("{}: {}", canonical(&json!(key)), canonical(&map[key])))
                .collect::<Vec<_>>();
            format!("{{{}}}", rows.join(", "))
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(", ")
        ),
        Value::String(_) => {
            let mut out = String::new();
            for unit in v.to_string().encode_utf16() {
                if unit < 127 {
                    out.push(unit as u8 as char)
                } else {
                    out.push_str(&format!("\\u{unit:04x}"))
                }
            }
            out
        }
        _ => v.to_string(),
    }
}
pub fn catalog_fingerprint(svc: &Value) -> String {
    let d = &svc["docker"];
    let mut judged = json!({});
    for field in [
        "image",
        "image_by_arch",
        "cap_add",
        "devices",
        "privileged",
        "entrypoint",
        "network_mode",
        "ports",
        "volumes",
        "command",
        "fence_gated",
        "ui_port",
        "udp_port_range",
        "runtime",
    ] {
        judged[field] = d[field].clone();
    }
    judged["env"] = Value::Array(
        list(&d["env"])
            .iter()
            .filter(|v| v.is_object())
            .map(|v| json!({"key":v["key"],"required":v["required"],"default":v["default"]}))
            .collect(),
    );
    for field in ["gpu", "serial_devices"] {
        if let Some(v) = d.get(field) {
            judged[field] = v.clone()
        }
    }
    format!("{:x}", Sha256::digest(canonical(&judged)))[..16].to_owned()
}
