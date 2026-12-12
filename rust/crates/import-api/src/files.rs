//! File bodies identify synthetic observations. Never parse pasted settings or
//! use a filename as a filesystem path.
use crate::{Error, list, pairs, string};
use regex::Regex;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

pub(crate) static SOURCES: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("sources.json")).unwrap());
pub(crate) static CATALOG: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("catalog.json")).unwrap());
static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^<>]*>|your[A-Z]{3,}").unwrap());

fn file_error(key: &str, name: &str) -> Error {
    static EN: LazyLock<HashMap<String, String>> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    Error::bad(EN[key].replace("{name}", name))
}

pub(crate) fn placeholder(text: &str) -> bool {
    text.trim().is_empty() || TEMPLATE.is_match(text)
}

pub(crate) struct App<'a> {
    pub name: &'a str,
    pub spec: &'a Value,
    pub enabled: bool,
    pub fields: HashMap<&'a str, &'a Value>,
}

pub(crate) struct Input<'a> {
    pub source: &'a str,
    pub apps: Vec<App<'a>>,
    pub skipped: Vec<Value>,
    pub notices: Vec<String>,
}

fn file_tool(file: &Value) -> Result<Option<&'static str>, Error> {
    if file["apps"].is_object() {
        return Ok(Some("money4band"));
    }
    let env = &file["env"];
    let mut hits = pairs(&SOURCES["tools"])
        .filter(|(_, tool)| {
            let markers = &tool["markers"];
            list(&markers["keys"])
                .iter()
                .any(|k| env.get(string(k)).is_some())
                || pairs(&markers["values"])
                    .any(|(k, want)| string(&env[k]).trim().eq_ignore_ascii_case(string(want)))
        })
        .map(|(key, _)| key);
    let first = hits.next();
    if hits.next().is_some() {
        return Err(Error::bad(
            "These files could come from more than one tool. Pick the tool you used.",
        ));
    }
    Ok(first)
}

fn checked<'a>(body: &Value, fixture: &'a Value) -> Result<Vec<&'a Value>, Error> {
    let files = list(&body["files"]);
    if files.is_empty() {
        return Err(Error::bad("Add at least one file."));
    }
    if files.len() > 4 {
        return Err(Error::bad("At most 4 files at a time."));
    }
    let mut total = 0;
    let mut checked_files = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let content = file["content"]
            .as_str()
            .ok_or_else(|| Error::bad("Each file needs a name and its content."))?;
        total += content.len();
        if total > 65536 {
            return Err(Error::new(413, "The files add up to more than 64 KiB."));
        }
        let mut name = string(&file["name"])
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect::<String>();
        if name.trim().is_empty() {
            name = format!("file {}", i + 1);
        }
        if content.contains('\0') {
            return Err(file_error("err.importers_parse.not_text_file", &name));
        }
        let text = content.trim_start_matches('\u{feff}');
        if text.trim_start().starts_with("M4B_ENCRYPTED:") {
            return Err(file_error(
                "err.importers_parse.encrypted_money4band",
                &name,
            ));
        }
        if text.lines().count() > 5000 {
            return Err(Error::bad(format!(
                "{name} has more than 5000 lines; this is not a config file."
            )));
        }
        if text.lines().any(|line| line.len() > 8192) {
            return Err(Error::bad(format!("{name} has a line longer than 8 KiB.")));
        }
        checked_files.push((name, text));
    }
    // Check syntax only after all uploads pass the size and text limits.
    // RawValue borrows the JSON without decoding settings or storing values.
    for (name, text) in &checked_files {
        if text.trim_start().starts_with('{') && serde_json::from_str::<&RawValue>(text).is_err() {
            return Err(file_error("err.importers_parse.not_valid_json", name));
        }
    }
    checked_files
        .into_iter()
        .map(|(_, text)| {
            fixture["import_files"]
                .get(text)
                .filter(|v| v.is_object())
                .ok_or_else(|| {
                    Error::bad(
                        "Could not tell which tool wrote these files. Pick the tool you used.",
                    )
                })
        })
        .collect()
}

fn matches_pattern(key: &str, pattern: &str) -> bool {
    if pattern == "*_PORT_[0-9]*" {
        return key
            .match_indices("_PORT_")
            .any(|(i, _)| key.as_bytes().get(i + 6).is_some_and(u8::is_ascii_digit));
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        key.starts_with(prefix)
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        key.ends_with(suffix)
    } else {
        key == pattern
    }
}

fn skip(spec: &Value, key: &str) -> Value {
    let reason = pairs(&spec["not_carried"])
        .find(|(p, _)| matches_pattern(key, p))
        .map_or("CashPilot does not read this setting.", |(_, reason)| {
            string(reason)
        });
    json!({"key":key,"reason":reason})
}

fn filled(v: &Value) -> bool {
    v.as_bool() == Some(true)
        || v["is_set"] == true
        || v["retype"] == true
        || v["invalid"] == true
        || v.as_str().is_some_and(|s| !placeholder(s))
}

pub(crate) fn read<'a>(body: &'a Value, f: &'a Value) -> Result<Input<'a>, Error> {
    let requested = match &body["source"] {
        Value::Null | Value::Bool(false) => "auto",
        Value::String(s) if s.is_empty() => "auto",
        Value::String(s) if s == "auto" || SOURCES["tools"].get(s.as_str()).is_some() => s.as_str(),
        _ => return Err(Error::bad("Unknown tool.")),
    };
    let files = checked(body, f)?;
    let mut seen = BTreeSet::new();
    for &file in &files {
        if let Some(tool) = file_tool(file)? {
            seen.insert(tool);
        }
    }
    let source = if requested != "auto" {
        if let Some(other) = seen.into_iter().find(|s| *s != requested) {
            let tool = |k: &str| string(&SOURCES["tools"][k]["name"]);
            return Err(Error::bad(format!(
                "These files look like {}'s, not {}'s. Check the tool.",
                tool(other),
                tool(requested)
            )));
        }
        requested
    } else if seen.len() > 1 {
        return Err(Error::bad(
            "These files come from different tools. Import one tool at a time.",
        ));
    } else {
        seen.first().copied().ok_or_else(|| {
            Error::bad("Could not tell which tool wrote these files. Pick the tool you used.")
        })?
    };
    let spec = &SOURCES["tools"][source];
    let mut apps = Vec::new();
    let mut skipped = Vec::new();
    let mut env = indexmap::IndexMap::new();
    for &file in &files {
        if !file["apps"].is_null() && !file["apps"].is_object() {
            return Err(Error::bad("The apps setting is not an object."));
        }
        for key in list(&file["settings"]).iter().filter_map(Value::as_str) {
            if !list(&spec["ignore_json"]).iter().any(|k| k == key) {
                skipped.push(skip(spec, key));
            }
        }
        for (name, app) in pairs(&file["apps"]) {
            if !app.is_object() {
                continue;
            }
            let Some(rule) = spec["apps"].get(name) else {
                skipped.push(json!({"key":name.chars().take(80).collect::<String>(),"reason":"CashPilot has no such service."}));
                continue;
            };
            let enabled = app["enabled"] == true;
            if !enabled && !pairs(app).any(|(k, v)| k != "enabled" && filled(v)) {
                continue;
            }
            let fields = pairs(&rule["fields"])
                .filter_map(|(k, m)| app.get(string(&m["json"])).map(|v| (k, v)))
                .collect();
            apps.push(App {
                name,
                spec: rule,
                enabled,
                fields,
            });
        }
        for (key, value) in pairs(&file["env"]) {
            // Retain the input order and let the last file win on duplicates.
            env.insert(key, value);
        }
    }
    let lookup = |key: &str| env.get(key).copied();
    let mut claimed = HashSet::new();
    for (name, rule) in pairs(&spec["apps"]) {
        let mut fields = HashMap::new();
        let mut present = false;
        for (key, mapping) in pairs(&rule["fields"]) {
            for alias in list(&mapping["env"]).iter().filter_map(Value::as_str) {
                claimed.insert(alias);
                if let Some(v) = lookup(alias) {
                    fields.entry(key).or_insert(v);
                    present |= filled(v);
                }
            }
        }
        for alias in list(&rule["other_env"]).iter().filter_map(Value::as_str) {
            claimed.insert(alias);
            present |= lookup(alias).is_some_and(filled);
        }
        for (key, want) in pairs(&rule["on_env"]) {
            claimed.insert(key);
            present |= lookup(key).is_some_and(|v| {
                want == "*" || string(v).trim().eq_ignore_ascii_case(string(want))
            });
        }
        if present {
            apps.push(App {
                name,
                spec: rule,
                enabled: true,
                fields,
            });
        }
    }
    for (&key, &value) in &env {
        if claimed.contains(key)
            || list(&spec["ignore_env"])
                .iter()
                .any(|p| matches_pattern(key, string(p)))
        {
            continue;
        }
        if (filled(value) || value.is_string() && !string(value).trim().is_empty())
            && !string(value).trim().eq_ignore_ascii_case("false")
        {
            skipped.push(skip(spec, key));
        }
    }
    let mut notices = vec![string(&spec["stop"]).to_owned()];
    if skipped
        .iter()
        .any(|s| string(&s["reason"]).contains("Proxies"))
    {
        notices.push("Proxy settings were found and left out. CashPilot deploys each service on the worker's own connection first; a proxied copy then runs beside it, and you can stop the original if you want the service on the proxy only. Add each proxy in the Proxies section of the Fleet page, then run copies of your services through it.".into());
    }
    Ok(Input {
        source,
        apps,
        skipped,
        notices,
    })
}
