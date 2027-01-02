//! Import files are data only. Never evaluate expansions, echo a secret or persist an upload.
use crate::live_routes::load_catalog;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use cashpilot_server_auth::request_messages;
use cashpilot_store_server::ServerStore;
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};

static SOURCES: LazyLock<Value> = LazyLock::new(|| {
    serde_norway::from_str(include_str!("../../../../app/importers/sources.yml"))
        .expect("import definitions")
});
static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^<>]*>|your[A-Z]{3,}").unwrap());
static EARN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https://earnapp\.com/r/(\S+)").unwrap());
static ENV_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static PROXY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+://\S+$").unwrap());
type Problem = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Problem>;
fn err(code: StatusCode, msg: impl Into<String>) -> Problem {
    (code, Json(json!({"detail":msg.into()})))
}
fn bad(msg: impl Into<String>) -> Problem {
    err(StatusCode::BAD_REQUEST, msg)
}
fn internal<T>(_: T) -> Problem {
    err(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn fields(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn placeholder(v: &str) -> bool {
    v.trim().is_empty() || PLACEHOLDER.is_match(v)
}
fn uncomment(raw: &str) -> &str {
    raw.match_indices('#')
        .filter_map(|(index, _)| raw.get(..index))
        .find(|prefix| prefix.ends_with(char::is_whitespace))
        .unwrap_or(raw)
        .trim()
}
// Null represents a value the user must retype.
fn env_value(raw: &str, shell: bool) -> Value {
    let raw = raw.trim();
    let mut chars = raw.chars();
    let text = if let Some(q @ ('\'' | '"')) = chars.next() {
        let Some((inner, tail)) = chars.as_str().split_once(q) else {
            return Value::Null;
        };
        if !uncomment(tail).is_empty() || (q == '"' && inner.contains(['$', '`', '\\'])) {
            return Value::Null;
        }
        inner
    } else {
        let v = uncomment(raw);
        if v.contains(['$', '`'])
            || shell && v.chars().any(|ch| "\\\"'*?[]{}()<>|&;~!# \t".contains(ch))
        {
            return Value::Null;
        }
        v
    };
    if text.len() > 4096 {
        Value::Null
    } else {
        json!(text)
    }
}
fn parse_env(text: &str, shell: bool, env: &mut Map<String, Value>) {
    for line in text.lines().map(str::trim) {
        if let Some((k, v)) = line.strip_prefix("export ").unwrap_or(line).split_once('=')
            && ENV_KEY.is_match(k.trim())
        {
            env.insert(k.trim().into(), env_value(v, shell));
        }
    }
}
fn glob(p: &str, k: &str) -> bool {
    Regex::new(&format!(
        "^{}$",
        regex::escape(p).replace("\\*", ".*").replace("\\?", ".")
    ))
    .is_ok_and(|r| r.is_match(k))
}
fn skipped(spec: &Value, key: &str) -> Value {
    let reason = fields(&spec["not_carried"])
        .find(|(p, _)| glob(p, key))
        .map(|(_, r)| s(r))
        .unwrap_or("CashPilotClub does not read this setting.");
    json!({"key":key,"reason":reason})
}
fn dimensions(v: &Value) -> (usize, usize) {
    let mut total = fields(v).count();
    let mut depth = 0;
    for child in fields(v).map(|(_, c)| c).chain(items(v)) {
        let (n, d) = dimensions(child);
        total += n;
        depth = depth.max(d + 1)
    }
    (total, depth)
}
#[derive(Default)]
struct Upload {
    source: String,
    env: Map<String, Value>,
    json: Vec<Value>,
    skip: Vec<Value>,
    notices: Vec<String>,
}
fn read(body: &Value, msgs: &cashpilot_i18n::Catalog<'_>) -> Result<Upload> {
    let tools = &SOURCES["tools"];
    let is_falsy = |v: &Value| match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    };
    let source = match body.get("source") {
        None => "auto",
        Some(v) if is_falsy(v) => "auto",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err(bad(msgs.t("api.unknown_tool", &Value::Null))),
    };
    if source != "auto" && tools.get(source).is_none() {
        return Err(bad(msgs.t("api.unknown_tool", &Value::Null)));
    }
    let files = body["files"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad(msgs.t("err.importers_parse.add_least_one_file", &Value::Null)))?;
    if files.len() > 4 {
        return Err(bad(msgs.t(
            "err.importers_parse.most_files_time",
            &json!({"max_files": 4}),
        )));
    }
    let mut out = Upload::default();
    let mut seen = BTreeSet::new();
    let mut texts = vec![];
    let mut total = 0;
    for (i, f) in files.iter().enumerate() {
        let text = f["content"].as_str().ok_or_else(|| {
            bad(msgs.t(
                "err.importers_parse.each_file_needs_name_content",
                &Value::Null,
            ))
        })?;
        total += text.len();
        if total > 65536 {
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                msgs.t(
                    "err.importers_parse.files_add_up_more_than",
                    &json!({"value": 64}),
                ),
            ));
        }
        let mut name: String = s(&f["name"])
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        if name.trim().is_empty() {
            name = format!("file {}", i + 1)
        }
        let text = text.trim_start_matches('\u{feff}');
        if text.contains('\0') {
            return Err(bad(
                msgs.t("err.importers_parse.not_text_file", &json!({"name": name}))
            ));
        }
        if text.trim_start().starts_with("M4B_ENCRYPTED:") {
            return Err(bad(msgs.t(
                "err.importers_parse.encrypted_money4band",
                &json!({"name": name}),
            )));
        }
        if text.lines().count() > 5000 {
            return Err(bad(msgs.t(
                "err.importers_parse.has_more_than_lines_not",
                &json!({"name": name, "max_lines": 5000}),
            )));
        }
        if text.lines().any(|l| l.len() > 8192) {
            return Err(bad(msgs.t(
                "err.importers_parse.has_line_longer_than_kib",
                &json!({"name": name, "value": 8}),
            )));
        }
        if text.trim_start().starts_with('{') {
            let data: Value = serde_json::from_str(text).map_err(|e| {
                bad(msgs.t(
                    "err.importers_parse.not_valid_json_at",
                    &json!({"name": name, "line": e.line(), "column": e.column() + usize::from(e.is_eof())}),
                ))
            })?;
            let (keys, depth) = dimensions(&data);
            if keys > 1000 {
                return Err(bad(msgs.t(
                    "err.importers_parse.has_more_than_keys_not",
                    &json!({"name": name, "max_json_keys": 1000}),
                )));
            }
            if depth > 20 {
                return Err(bad(msgs.t(
                    "err.importers_parse.nested_too_deeply_not_config",
                    &json!({"name": name}),
                )));
            }
            if data["apps"].is_object() {
                seen.insert("money4band");
            }
            out.json.push(data);
            continue;
        }
        let lines: Vec<_> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        if lines.is_empty() {
            continue;
        }
        if lines.iter().all(|l| EARN.is_match(l)) {
            out.env.insert(
                "earnapp.txt".into(),
                json!(&EARN.captures(lines[0]).unwrap()[1]),
            );
        } else if lines
            .iter()
            .all(|l| l.len() == 64 && l.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            out.env.insert("proxyrack.txt".into(), json!(lines[0]));
        } else if lines.iter().all(|l| PROXY.is_match(l)) {
            out.skip
                .push(json!({"key":name,"reason":"Proxies are not imported."}));
            continue;
        } else {
            let mut env = Map::new();
            parse_env(text, source == "internetincome", &mut env);
            let mut hits = 0;
            for (tool, spec) in fields(tools) {
                let markers = &spec["markers"];
                if items(&markers["keys"]).any(|k| env.contains_key(s(k)))
                    || fields(&markers["values"]).any(|(k, v)| {
                        env.get(k)
                            .is_some_and(|x| s(x).trim().eq_ignore_ascii_case(s(v)))
                    })
                {
                    seen.insert(tool);
                    hits += 1;
                }
            }
            if hits > 1 {
                return Err(bad(msgs.t(
                    "err.importers_parse.these_files_could_come_more",
                    &Value::Null,
                )));
            }
            texts.push(text);
            continue;
        }
        seen.insert("internetincome");
        if lines.len() > 1 {
            out.notices.push(format!("{name} lists {} more device(s) after the first. They belonged to proxy copies and are not imported; only the first, your main device, is.",lines.len()-1))
        }
    }
    if source == "auto" {
        if seen.len() > 1 {
            return Err(bad(msgs.t(
                "err.importers_parse.these_files_come_different_tools",
                &Value::Null,
            )));
        }
        out.source = seen
            .first()
            .ok_or_else(|| {
                bad(msgs.t(
                    "err.importers_parse.could_not_tell_which_tool",
                    &Value::Null,
                ))
            })?
            .to_string();
    } else {
        if let Some(other) = seen.into_iter().find(|v| *v != source) {
            return Err(bad(msgs.t(
                "err.importers_parse.these_files_look_like_s",
                &json!({"name": s(&tools[other]["name"]), "name2": s(&tools[source]["name"])}),
            )));
        }
        out.source = source.to_owned();
    }
    for t in texts {
        parse_env(t, out.source == "internetincome", &mut out.env)
    }
    Ok(out)
}

struct Row {
    public: Value,
    env: Value,
    keys: BTreeMap<String, String>,
}
fn row(app: &str, spec: &Value, values: &Value, enabled: bool, extra: &Value) -> Option<Row> {
    let slug = s(&spec["slug"]);
    let svc = load_catalog().get(slug)?.data();
    let mut r = Row {
        public: json!({"slug":slug,"name":svc["name"],"app":app,"selected":false,"off_in_source":!enabled,"fields":[]}),
        env: json!({}),
        keys: BTreeMap::new(),
    };
    let mut state = "ready";
    let mut reason = "";
    if let Some(msg) = spec["unusable"].as_str() {
        state = "unusable";
        reason = msg
    } else if matches!(s(&svc["status"]), "broken" | "dead" | "dropped") {
        state = "not_deployable";
        reason = "This service is no longer available."
    } else if s(&svc["docker"]["image"]).is_empty() {
        state = "not_deployable";
        reason = "CashPilotClub tracks this service, but there is nothing to deploy for it."
    } else {
        let vars = &svc["docker"]["env"];
        let mut keys: Vec<_> = fields(&spec["fields"]).map(|(k, _)| k.as_str()).collect();
        for v in items(vars) {
            let k = s(&v["key"]);
            if v["required"] == true && s(&v["default"]).is_empty() && !keys.contains(&k) {
                keys.push(k)
            }
        }
        let mut entries = vec![];
        for k in keys {
            let v = items(vars).find(|v| v["key"] == k)?;
            let secret = v["secret"] == true;
            let required = v["required"] == true;
            let pattern = s(&v["pattern"]);
            let typed = s(&extra[slug][k]).trim();
            let (mut status, text) = if !typed.is_empty() {
                if typed.len() > 4096 {
                    ("invalid", None)
                } else {
                    ("imported", Some(typed))
                }
            } else {
                match values.get(k) {
                    None => ("missing", None),
                    Some(v) if v.is_null() || s(v).len() > 4096 => ("retype", None),
                    Some(v) if placeholder(s(v)) => ("placeholder", None),
                    Some(v) => ("imported", Some(s(v).trim())),
                }
            };
            let mut field = json!({"key":k,"label":v["label"].as_str().unwrap_or(k),"secret":secret,"required":required,"pattern":pattern});
            if let Some(text) = text {
                if text.contains('\0')
                    || !pattern.is_empty()
                        && !Regex::new(&format!(r"\A(?:{pattern})\z"))
                            .is_ok_and(|re| re.is_match(text))
                {
                    status = "invalid"
                } else {
                    r.env[k] = json!(text)
                }
                if !secret {
                    field["value"] = json!(text)
                }
            }
            if status == "invalid" {
                state = "invalid";
                reason = "A value does not have the format this service needs."
            } else if required && status != "imported" && state == "ready" {
                state = "missing_fields";
                reason = spec["missing_note"]
                    .as_str()
                    .unwrap_or("Fill in the fields marked below.")
            }
            field["state"] = json!(status);
            entries.push(field);
        }
        reason = spec["note"].as_str().unwrap_or(reason);
        if !enabled && state == "ready" {
            reason = "Turned off in the old tool. Tick it to bring it over anyway."
        }
        r.public["fields"] = Value::Array(entries);
    }
    r.public["state"] = json!(state);
    r.public["reason"] = json!(reason);
    r.public["selected"] = json!(enabled && state == "ready");
    let mapping = &SOURCES["collector_links"][slug];
    if fields(mapping).all(|(k, _)| !s(&r.env[k]).is_empty()) {
        for (k, arg) in fields(mapping) {
            r.keys
                .insert(format!("{slug}_{}", s(arg)), s(&r.env[k]).to_string());
        }
    }
    Some(r)
}
fn rows(u: &mut Upload, extra: &Value, msgs: &cashpilot_i18n::Catalog<'_>) -> Result<Vec<Row>> {
    let tool = &SOURCES["tools"][&u.source];
    let apps = &tool["apps"];
    let mut result = vec![];
    let mut seen = BTreeSet::new();
    let mut add = |app: &str, spec: &Value, values: &Value, on| {
        if seen.insert(s(&spec["slug"]).to_string())
            && let Some(r) = row(app, spec, values, on, extra)
        {
            result.push(r)
        }
    };
    for doc in &u.json {
        for (k, v) in fields(doc) {
            if k != "apps"
                && !items(&tool["ignore_json"]).any(|x| x == k)
                && (!matches!(k.as_str(), "proxies" | "notifications") || v["enabled"] == true)
            {
                u.skip.push(skipped(tool, k))
            }
        }
        let apps_truthy = match &doc["apps"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
        };
        if apps_truthy && !doc["apps"].is_object() {
            return Err(bad(
                msgs.t("err.importers_parse.apps_setting_not_object", &Value::Null)
            ));
        }
        for (app, conf) in fields(&doc["apps"]) {
            if !conf.is_object() {
                continue;
            }
            let Some(spec) = apps.get(app) else {
                u.skip.push(json!({"key":app.chars().take(80).collect::<String>(),"reason":"CashPilotClub has no such service."}));
                continue;
            };
            let enabled = conf["enabled"] == true;
            let mut values = json!({});
            for (k, src) in fields(&spec["fields"]) {
                let v = &conf[s(&src["json"])];
                if v.is_string() {
                    values[k] = v.clone()
                } else if v.is_i64() || v.is_u64() {
                    values[k] = json!(v.to_string())
                }
            }
            if enabled
                || fields(conf).any(|(k, v)| {
                    k != "enabled" && (v.is_i64() || v.as_str().is_some_and(|t| !placeholder(t)))
                })
            {
                add(app, spec, &values, enabled)
            }
        }
    }
    let mut claimed = BTreeSet::new();
    for (app, spec) in fields(apps) {
        let mut values = json!({});
        let mut on = false;
        for (k, src) in fields(&spec["fields"]) {
            for alias in items(&src["env"]).map(s) {
                claimed.insert(alias);
                if let Some(v) = u.env.get(alias) {
                    on |= v.is_null() || !placeholder(s(v));
                    if values.get(k).is_none() {
                        values[k] = v.clone()
                    }
                }
            }
        }
        for k in items(&spec["other_env"]).map(s) {
            claimed.insert(k);
            on |= u
                .env
                .get(k)
                .is_some_and(|v| v.is_null() || !placeholder(s(v)))
        }
        for (k, want) in fields(&spec["on_env"]) {
            claimed.insert(k);
            on |= u
                .env
                .get(k)
                .is_some_and(|v| want == "*" || s(v).trim().eq_ignore_ascii_case(s(want)))
        }
        if on {
            add(app, spec, &values, true)
        }
    }
    for (k, v) in &u.env {
        if !claimed.contains(k.as_str())
            && !items(&tool["ignore_env"]).any(|p| glob(s(p), k))
            && (v.is_null() || !matches!(s(v).trim().to_lowercase().as_str(), "" | "false"))
        {
            u.skip.push(skipped(tool, k))
        }
    }
    u.notices.insert(0, s(&tool["stop"]).to_owned());
    if u.skip.iter().any(|v| s(&v["reason"]).contains("Proxies")) {
        u.notices.insert(1,"Proxy settings were found and left out. CashPilotClub deploys each service on the worker's own connection first; a proxied copy then runs beside it, and you can stop the original if you want the service on the proxy only. Add each proxy in the Proxies section of the Fleet page, then run copies of your services through it.".into())
    }
    result.sort_by_key(|r| s(&r.public["name"]).to_lowercase());
    Ok(result)
}
#[derive(Clone)]
struct Imports {
    store: Arc<ServerStore>,
    lock: Arc<tokio::sync::Mutex<()>>,
}
async fn handle(State(state): State<Imports>, req: Request) -> Result<Response> {
    let msgs = request_messages(req.headers());
    let apply = req.uri().path().ends_with("/apply");
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| {
            err(
                StatusCode::PAYLOAD_TOO_LARGE,
                msgs.t("api.upload_larger_than_kib", &json!({"value": 256})),
            )
        })?;
    let body = serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| bad(msgs.t("api.expected_json_object", &Value::Null)))?;
    if !body.is_object() {
        return Err(bad(msgs.t("api.expected_json_object", &Value::Null)));
    }
    let mut selected = vec![];
    if apply {
        for v in items(&body["slugs"]) {
            let slug = v
                .as_str()
                .ok_or_else(|| bad(msgs.t("api.choose_least_one_service", &Value::Null)))?;
            if !selected.contains(&slug) {
                selected.push(slug)
            }
        }
        if selected.is_empty() {
            return Err(bad(msgs.t("api.choose_least_one_service", &Value::Null)));
        }
        if !body["extra"].is_null() && !body["extra"].is_object() {
            return Err(bad(msgs.t("api.extra_must_object", &Value::Null)));
        }
        if fields(&body["extra"]).any(|(_, v)| !v.is_object()) {
            return Err(bad(msgs.t("api.extra_must_map_each_service", &Value::Null)));
        }
    }
    let mut u = read(&body, msgs)?;
    let rows = rows(
        &mut u,
        if apply { &body["extra"] } else { &Value::Null },
        msgs,
    )?;
    if !apply {
        let _guard = state.lock.lock().await;
        let db = &state.store;
        let config = db.get_all_config().map_err(internal)?;
        let is_set = |k: &String| config.get(k).is_some_and(|v| !v.is_empty());
        let mut public = vec![];
        for mut r in rows {
            let slug = s(&r.public["slug"]);
            let (deployed, draft) = db
                .with_connection(|c| -> rusqlite::Result<_> {
                    let deployed = c
                        .query_row(
                            "SELECT status!='external' FROM deployments WHERE slug=?",
                            [slug],
                            |row| row.get::<_, bool>(0),
                        )
                        .optional()?
                        .unwrap_or(false);
                    let draft = c
                        .query_row(
                            "SELECT env_encrypted FROM import_drafts WHERE slug=?",
                            [slug],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()?
                        .is_some_and(|text| {
                            let readable =
                                crate::stored_json::encrypted_object(db, &text).is_some();
                            if !readable {
                                eprintln!("Skipping unreadable import draft for {slug}");
                            }
                            readable
                        });
                    Ok((deployed, draft))
                })
                .map_err(internal)?;
            r.public["existing"] = json!({"deployed":deployed,"draft":draft});
            r.public["collector"] = json!(if r.keys.is_empty() {
                "none"
            } else if r.keys.keys().all(is_set) {
                "already_set"
            } else if r.keys.keys().any(is_set) {
                "partly_set"
            } else {
                "will_set"
            });
            public.push(r.public);
        }
        return Ok(Json(json!({"rows":public,"source":u.source,"source_name":SOURCES["tools"][&u.source]["name"],"not_imported":u.skip,"notices":u.notices})).into_response());
    }
    let selected: Vec<String> = selected.into_iter().map(str::to_owned).collect();
    let job = crate::detached::spawn(async move {
        let _guard = state.lock.lock().await;
        let db = &state.store;
        let config = db.get_all_config().map_err(internal)?;
        let is_set = |k: &String| config.get(k).is_some_and(|v| !v.is_empty());
        let mut chosen = vec![];
        for slug in &selected {
            let r = rows
                .iter()
                .find(|r| r.public["slug"] == slug.as_str())
                .ok_or_else(|| {
                    bad(msgs.t(
                        "api.not_these_files",
                        &json!({"slug": slug.chars().take(60).collect::<String>()}),
                    ))
                })?;
            if r.public["state"] != "ready" {
                return Err(bad(msgs.t(
                    "api.cannot_imported_yet",
                    &json!({"name": s(&r.public["name"]), "reason": s(&r.public["reason"])}),
                )));
            }
            chosen.push((slug.as_str(), r));
        }
        let mut saved = vec![];
        let mut collectors = vec![];
        for (slug, r) in chosen {
            let failure = |done: &Vec<&str>| {
                let prev = if done.is_empty() {
                    msgs.t("api.import_nothing_saved", &Value::Null)
                } else {
                    msgs.t(
                        "api.import_already_saved",
                        &json!({"saved": done.join(", "), "n": done.len()}),
                    )
                };
                if db.is_ephemeral_key() {
                    err(
                        StatusCode::CONFLICT,
                        format!(
                            "{} {prev}",
                            msgs.t("api.cashpilot_s_encryption_key_temporary", &Value::Null)
                        ),
                    )
                } else {
                    err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "{} {prev}",
                            msgs.t("api.saving_failed", &json!({"name": s(&r.public["name"])}))
                        ),
                    )
                }
            };
            if db.is_ephemeral_key() {
                return Err(failure(&saved));
            }
            let blob = db
                .fernet()
                .encrypt_value(&r.env.to_string())
                .map_err(|_| failure(&saved))?;
            let set_login = !r.keys.is_empty() && !r.keys.keys().any(is_set);
            let login_available = |tx: &rusqlite::Transaction<'_>| -> std::result::Result<
                bool,
                cashpilot_store_server::StoreError,
            > {
                for key in r.keys.keys() {
                    if db
                        .get_config_checked_in(tx, key)?
                        .is_some_and(|v| !v.is_empty())
                    {
                        return Ok(false);
                    }
                }
                Ok(true)
            };
            // Validate only documents this service would overwrite. Prior services
            // keep their own commits, as in the 3.x partial-save contract.
            let save_login = db
                .with_connection_mut(
                    |c| -> std::result::Result<bool, cashpilot_store_server::StoreError> {
                        let tx =
                            c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        let previous = tx
                            .query_row(
                                "SELECT env_encrypted FROM import_drafts WHERE slug=?",
                                [slug],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()?;
                        if previous.is_some_and(|text| {
                            crate::stored_json::encrypted_object(db, &text).is_none()
                        }) {
                            return Err(cashpilot_store_server::StoreError::ConfigWriteSkipped);
                        }
                        let save_login = set_login && login_available(&tx)?;
                        tx.execute(
                            "INSERT INTO import_drafts(slug,source,env_encrypted) VALUES (?,?,?)
             ON CONFLICT(slug) DO UPDATE SET source=excluded.source,
             env_encrypted=excluded.env_encrypted,imported_at=datetime('now')",
                            rusqlite::params![slug, u.source, blob],
                        )?;
                        tx.commit()?;
                        Ok(save_login)
                    },
                )
                .map_err(|_| failure(&saved))?;
            saved.push(slug);
            if save_login {
                let mut merged = config.clone();
                merged.extend(r.keys.clone());
                let complete =
                    cashpilot_collectors_live::fully_configured_slugs(&merged).contains(slug);
                // Drafts commit independently. A collector login and its wait marker
                // must commit together so a retry can never start collection early.
                let wrote_login = db
                    .with_connection_mut(
                        |c| -> std::result::Result<bool, cashpilot_store_server::StoreError> {
                            let tx = c.transaction_with_behavior(
                                rusqlite::TransactionBehavior::Immediate,
                            )?;
                            // Settings may have changed after the independent draft commit.
                            if !login_available(&tx)? {
                                return Ok(false);
                            }
                            for (k, v) in &r.keys {
                                db.set_config_with_scope_in(&tx, k, v, false)?
                            }
                            if complete {
                                tx.execute(
                                    "INSERT OR REPLACE INTO config(key,value,updated_at)
                        SELECT ?,datetime('now'),datetime('now')
                        WHERE NOT EXISTS (SELECT 1 FROM deployments WHERE slug=?)",
                                    rusqlite::params![format!("_import_waiting:{slug}"), slug],
                                )?;
                            }
                            tx.commit()?;
                            Ok(true)
                        },
                    )
                    .map_err(|_| failure(&saved))?;
                if wrote_login {
                    collectors.push(slug)
                }
            }
        }
        Ok(Json(json!({"saved":saved,"collectors_set":collectors})).into_response())
    });
    job.await
        .map_err(|_| internal("import apply task panicked"))?
}
pub fn routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route("/api/import/preview", post(handle))
        .route("/api/import/apply", post(handle))
        .with_state(Imports {
            store,
            lock: Default::default(),
        })
}

#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod tests {
    use super::routes;
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode, header},
    };
    use cashpilot_store_server::{KeySource, ServerStore};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    #[tokio::test]
    async fn d3_n3_import_409_ephemeral_key_space_en_and_es() {
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let conn = rusqlite::Connection::open_in_memory().unwrap();
            conn.execute_batch(include_str!("../../../crates/store-server/src/schema.sql"))
                .unwrap();
            conn.pragma_update(None, "user_version", cashpilot_store_server::SCHEMA_VERSION)
                .unwrap();
            let store = Arc::new(
                ServerStore::from_connection(
                    conn,
                    cashpilot_store_server::FernetKey::generate().unwrap(),
                    KeySource::Generated,
                    true,
                )
                .unwrap(),
            );
            assert!(store.is_ephemeral_key());
            let app = routes(store);
            let body = json!({
                "source": "money4band",
                "slugs": ["honeygain"],
                "files": [{"name": ".env", "content": "HONEYGAIN_EMAIL=a@b.invalid\nHONEYGAIN_PASSWD=sample"}]
            });

            for (lang, expected_suffix) in [
                ("en", ". Nothing was saved."),
                ("es", ". No se guardó nada."),
            ] {
                let req = Request::builder()
                    .method(Method::POST)
                    .uri("/api/import/apply")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, format!("cp-lang={lang}"))
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap();
                let resp = app.clone().oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::CONFLICT);
                let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
                let parsed: Value = serde_json::from_slice(&bytes).unwrap();
                let detail = parsed["detail"].as_str().unwrap_or_default();
                assert!(
                    detail.ends_with(expected_suffix),
                    "D3 NIT 3 ({lang}): 409 ephemeral-key import error must have a space before nothing-saved suffix, got: {detail:?}"
                );
            }
        })
        .await
        .expect("d3_n3_import_409_ephemeral_key_space_en_and_es timed out");
    }
}
