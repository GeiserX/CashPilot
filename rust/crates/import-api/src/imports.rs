//! Compute row eligibility from source mappings and catalog constraints. Only
//! names of configured keys cross the boundary into the draft store.
use crate::{
    Error,
    files::{self, App, CATALOG, SOURCES},
    list, pairs, string,
};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};

fn required(field: &Value) -> bool {
    field["required"] == true && field["has_default"] != true
}

fn field(key: &str, var: &Value, observed: Option<&Value>, extra: &Value) -> Value {
    let secret = var["secret"] == true;
    let pattern = string(&var["pattern"]);
    // Secret observations carry presence or a validation outcome only.
    // The scratch API never consumes a typed secret.
    let typed = if secret {
        ""
    } else {
        string(&extra[key]).trim()
    };
    let mut value = None;
    let mut state = if !typed.is_empty() {
        if typed.len() > 4096 {
            "invalid"
        } else {
            value = Some(typed);
            "imported"
        }
    } else {
        match observed {
            None => "missing",
            Some(v) if v["retype"] == true => "retype",
            Some(v) if v["invalid"] == true => "invalid",
            Some(v) if secret && (v.as_bool() == Some(true) || v["is_set"] == true) => "imported",
            Some(_) if secret => "placeholder",
            Some(v) if string(v).len() > 4096 => "retype",
            Some(v) if files::placeholder(string(v)) => "placeholder",
            Some(v) => {
                value = Some(string(v).trim());
                "imported"
            }
        }
    };
    if let Some(text) = value
        && (text.contains('\0')
            || !pattern.is_empty()
                && !Regex::new(&format!(r"\A(?:{pattern})\z")).is_ok_and(|p| p.is_match(text)))
    {
        state = "invalid";
    }
    let mut out = json!({"key":key,"label":var["label"].as_str().unwrap_or(key),
        "secret":secret,"required":var["required"]==true,"state":state,"pattern":pattern});
    if !secret && let Some(text) = value {
        out["value"] = text.into();
    }
    out
}

fn row(app: &App<'_>, extra: &Value) -> Value {
    let spec = app.spec;
    let slug = string(&spec["slug"]);
    let service = &CATALOG[slug];
    let mut out = json!({"slug":slug,"name":service["name"],"app":app.name,
        "selected":app.enabled,"off_in_source":!app.enabled,"fields":[]});
    let blocked = if let Some(reason) = spec["unusable"].as_str() {
        Some(("unusable", reason))
    } else if matches!(string(&service["status"]), "broken" | "dead" | "dropped") {
        Some(("not_deployable", "This service is no longer available."))
    } else if service["has_image"] != true {
        Some((
            "not_deployable",
            "CashPilot tracks this service, but there is nothing to deploy for it.",
        ))
    } else {
        None
    };
    if let Some((state, reason)) = blocked {
        out["state"] = state.into();
        out["reason"] = reason.into();
        out["selected"] = false.into();
        return out;
    }

    let vars = list(&service["fields"]);
    let mut keys: Vec<_> = pairs(&spec["fields"]).map(|(key, _)| key).collect();
    for var in vars.iter().filter(|v| required(v)) {
        let key = string(&var["key"]);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let fields: Vec<_> = keys
        .iter()
        .filter_map(|&key| {
            let var = vars.iter().find(|var| var["key"] == key)?;
            Some(field(key, var, app.fields.get(key).copied(), &extra[slug]))
        })
        .collect();
    let (state, mut reason) = if fields.iter().any(|item| item["state"] == "invalid") {
        (
            "invalid",
            "A value does not have the format this service needs.",
        )
    } else if fields
        .iter()
        .any(|item| item["required"] == true && item["state"] != "imported")
    {
        ("missing_fields", "Fill in the fields marked below.")
    } else {
        ("ready", "")
    };
    if let Some(note) = spec["note"].as_str() {
        reason = note;
    } else if state == "missing_fields" {
        reason = spec["missing_note"].as_str().unwrap_or(reason);
    }
    if !app.enabled && state == "ready" {
        reason = "Turned off in the old tool. Tick it to bring it over anyway.";
    }
    out["fields"] = Value::Array(fields);
    out["state"] = state.into();
    out["reason"] = reason.into();
    out
}

fn keys(row: &Value) -> BTreeSet<String> {
    list(&row["fields"])
        .iter()
        .filter(|f| f["state"] == "imported")
        .map(|f| string(&f["key"]).to_owned())
        .collect()
}

fn collector_keys(row: &Value) -> Vec<String> {
    let slug = string(&row["slug"]);
    let mapping = &SOURCES["collector_links"][slug];
    let available = keys(row);
    if !pairs(mapping).all(|(k, _)| available.contains(k)) {
        return vec![];
    }
    pairs(mapping)
        .map(|(_, suffix)| format!("{slug}_{}", string(suffix)))
        .collect()
}

struct Draft {
    source: String,
    imported_at: String,
    keys: BTreeSet<String>,
}

#[derive(Default)]
pub struct Drafts {
    saved: BTreeMap<String, Draft>,
    forgotten: HashSet<String>,
    configured: HashSet<String>,
}

impl Drafts {
    fn existing(&self, f: &Value, slug: &str) -> bool {
        self.saved.contains_key(slug)
            || !self.forgotten.contains(slug)
                && list(&f["import_drafts"]).iter().any(|d| d["slug"] == slug)
    }

    fn configured(&self, f: &Value, key: &str) -> bool {
        self.configured.contains(key) || list(&f["configured_keys"]).iter().any(|k| k == key)
    }

    pub fn preview(&self, f: &Value, body: &Value) -> Result<Value, Error> {
        let input = files::read(body, f)?;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        for app in input.apps {
            let slug = string(&app.spec["slug"]);
            if !seen.insert(slug) {
                continue;
            }
            let mut public = row(&app, &Value::Null);
            let links = collector_keys(&public);
            let populated = links.iter().filter(|k| self.configured(f, k)).count();
            public["collector"] = match populated {
                _ if links.is_empty() => "none",
                0 => "will_set",
                n if n == links.len() => "already_set",
                _ => "partly_set",
            }
            .into();
            let deployed = list(&f["deployments"])
                .iter()
                .any(|d| d["slug"] == slug && d["status"] != "external");
            public["existing"] = json!({"deployed":deployed,"draft":self.existing(f,slug)});
            rows.push(public);
        }
        rows.sort_by_cached_key(|r| string(&r["name"]).to_lowercase());
        Ok(
            json!({"source":input.source,"source_name":SOURCES["tools"][input.source]["name"],
            "rows":rows,"not_imported":input.skipped,"notices":input.notices}),
        )
    }

    pub fn apply(&mut self, f: &Value, body: &Value) -> Result<Value, Error> {
        let slugs = list(&body["slugs"]);
        if slugs.is_empty() || !slugs.iter().all(Value::is_string) {
            return Err(Error::bad("Choose at least one service."));
        }
        let extra = &body["extra"];
        if !extra.is_null() && !extra.is_object() {
            return Err(Error::bad("extra must be an object."));
        }
        if pairs(extra).any(|(_, v)| !v.is_object()) {
            return Err(Error::bad("extra must map each service to its fields."));
        }
        let input = files::read(body, f)?;
        let mut seen = HashSet::new();
        let mut chosen = Vec::new();
        for slug in slugs.iter().map(string) {
            if !seen.insert(slug) {
                continue;
            }
            let app = input
                .apps
                .iter()
                .find(|app| app.spec["slug"] == slug)
                .ok_or_else(|| {
                    Error::bad(format!(
                        "{} is not in these files.",
                        slug.chars().take(60).collect::<String>()
                    ))
                })?;
            let checked = row(app, extra);
            if checked["state"] != "ready" {
                return Err(Error::bad(format!(
                    "{} cannot be imported yet: {}",
                    string(&checked["name"]),
                    string(&checked["reason"])
                )));
            }
            chosen.push((slug, checked));
        }
        let mut saved: Vec<&str> = Vec::new();
        let mut collectors = Vec::new();
        for (slug, item) in chosen {
            if f["ephemeral_key"] == true || f["fail_save"] == slug {
                let (code, problem) = if f["ephemeral_key"] == true {
                    (409,"CashPilot's encryption key is temporary, so it will not store credentials. Set CASHPILOT_ENCRYPTION_KEY or fix the data directory, then restart.".to_owned())
                } else {
                    (500, format!("Saving {} failed.", string(&item["name"])))
                };
                let message = match saved.len() {
                    0 => "Nothing was saved.".to_owned(),
                    1 => format!("1 service is already saved: {}.", saved[0]),
                    n => format!("{n} services are already saved: {}.", saved.join(", ")),
                };
                return Err(Error::new(code, format!("{problem} {message}")));
            }
            let draft = Draft {
                source: input.source.to_owned(),
                imported_at: f["imported_at"]
                    .as_str()
                    .unwrap_or("1970-01-01 00:00:00")
                    .to_owned(),
                keys: keys(&item),
            };
            self.forgotten.remove(slug);
            self.saved.insert(slug.to_owned(), draft);
            saved.push(slug);
            let links = collector_keys(&item);
            if !links.is_empty() && !links.iter().any(|k| self.configured(f, k)) {
                self.configured.extend(links);
                collectors.push(slug);
            }
        }
        Ok(json!({"saved":saved,"collectors_set":collectors}))
    }

    pub fn list(&self, f: &Value) -> Value {
        let mut out = BTreeMap::new();
        for d in list(&f["import_drafts"]) {
            let Some(slug) = d["slug"].as_str() else {
                continue;
            };
            if self.forgotten.contains(slug) {
                continue;
            }
            let keys: BTreeSet<_> = list(&d["keys"]).iter().filter_map(Value::as_str).collect();
            out.insert(
                slug,
                json!({"slug":slug,"name":CATALOG[slug]["name"].as_str().unwrap_or(slug),
                "keys":keys,"source":string(&d["source"]),"imported_at":string(&d["imported_at"])}),
            );
        }
        for (slug, d) in &self.saved {
            out.insert(slug.as_str(),json!({"slug":slug,"name":CATALOG[slug.as_str()]["name"],"source":d.source,"imported_at":d.imported_at,"keys":d.keys}));
        }
        Value::Array(out.into_values().collect())
    }

    pub fn forget(&mut self, f: &Value, slug: &str) -> Result<Value, Error> {
        if !self.existing(f, slug) {
            return Err(no_draft());
        }
        self.saved.remove(slug);
        self.forgotten.insert(slug.to_owned());
        Ok(json!({"status":"forgotten"}))
    }

    /// Validate only the checks that can be answered without any worker or stored values.
    pub fn preflight(
        &self,
        f: &Value,
        slug: &str,
        worker_id: Option<i64>,
        body: &Value,
    ) -> Result<Value, Error> {
        if !body.is_null() && !body.is_object() {
            return Err(Error::model(
                json!(["body"]),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            ));
        }
        let expected = &body["expected_containers"];
        if !expected.is_null() && !expected.is_object() {
            return Err(Error::model(
                json!(["body", "expected_containers"]),
                "dict_type",
                "Input should be a valid dictionary",
            ));
        }
        if pairs(expected).any(|(_, v)| !v.is_string()) {
            return Err(Error::model(
                json!(["body", "expected_containers"]),
                "string_type",
                "Input should be a valid string",
            ));
        }
        if body
            .get("allow_shared_identity")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err(Error::model(
                json!(["body", "allow_shared_identity"]),
                "bool_type",
                "Input should be a valid boolean",
            ));
        }
        let drafts = self.list(f);
        let draft = list(&drafts)
            .iter()
            .find(|d| d["slug"] == slug)
            .ok_or_else(no_draft)?;
        let service = CATALOG
            .get(slug)
            .ok_or_else(|| Error::new(404, format!("Service '{slug}' not found")))?;
        let status = string(&service["status"]);
        if matches!(status, "broken" | "dead" | "dropped") {
            return Err(Error::new(
                if status == "broken" { 409 } else { 410 },
                format!("Service '{slug}' is no longer available for deployment ({status})"),
            ));
        }
        let id = match worker_id {
            Some(id) => id,
            None => {
                let mut available = list(&f["workers"])
                    .iter()
                    .filter(|w| {
                        w["status"] == "online" && w["can_command"] == true && w["desktop"] != true
                    })
                    .filter_map(|w| w["id"].as_i64());
                let id = available.next().ok_or_else(|| {
                    Error::new(503, "No workers online that can receive commands")
                })?;
                if available.next().is_some() {
                    return Err(Error::bad(
                        "worker_id is required (multiple workers online)",
                    ));
                }
                id
            }
        };
        if service["has_image"] != true {
            return Err(Error::bad(format!("Service '{slug}' has no Docker image")));
        }
        let missing: Vec<_> = list(&service["fields"])
            .iter()
            .filter(|v| required(v) && !list(&draft["keys"]).contains(&v["key"]))
            .map(|v| string(&v["label"]))
            .collect();
        if !missing.is_empty() {
            return Err(Error::bad(format!(
                "Missing required fields: {}",
                missing.join(", ")
            )));
        }
        // A matching synthetic observation permits a dry-run projection.
        // Never manufacture a successful worker reply for an unobserved target.
        if let Some(container) = list(&f["deploy_observations"])
            .iter()
            .find(|o| o["slug"] == slug && o["worker_id"] == id)
            .and_then(|o| o["container_id"].as_str())
            .filter(|s| !s.is_empty())
        {
            return Ok(json!({"status":"deployed","container_id":container}));
        }
        Err(Error::new(
            501,
            "Deployment is unavailable in synthetic replay.",
        ))
    }
}

fn no_draft() -> Error {
    Error::new(404, "Nothing imported for this service.")
}
