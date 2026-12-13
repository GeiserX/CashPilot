//! Validation and catalog projections for inert custom definitions.
use crate::{Error, list, pairs, string};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::LazyLock,
};

static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
        r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*",
        r"(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
        r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[a-f0-9]{64})?\z"
    ))
    .unwrap()
});
static KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z_][A-Za-z0-9_]{0,127}\z").unwrap());
static PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A/[A-Za-z0-9._/-]{1,200}\z").unwrap());
static PRINTABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(?:[^\p{C}\p{Z}]| )+\z").unwrap());

pub fn make_slug(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let lowered = name.to_lowercase();
    let base = lowered
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let mut base = base[..base.len().min(40)].trim_end_matches('-').to_owned();
    let reserved =
        |s: &str| matches!(s, "next" | "moving") || s.bytes().all(|b| b.is_ascii_digit());
    if let Some((prefix, tail)) = base.rsplit_once('-')
        && reserved(tail)
    {
        base = format!("{prefix}{tail}");
    }
    if reserved(&base) {
        base.insert_str(0, "service");
    }
    let mut slug = format!("custom-{base}");
    let mut n = 2;
    while taken(&slug) {
        slug = format!("custom-{base}-v{n}");
        n += 1;
    }
    slug
}

pub fn image_warnings(image: &str) -> Vec<&'static str> {
    let last = image.rsplit('/').next().unwrap_or_default();
    if !image.contains('@') && (!last.contains(':') || last.ends_with(":latest")) {
        vec![
            "No version tag: every redeploy pulls whatever the publisher pushed last. Pin a tag or digest.",
        ]
    } else {
        vec![]
    }
}

fn env_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn model(body: &Value) -> Result<(), Error> {
    if !body.is_object() {
        return Err(Error::model(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ));
    }
    let mut errors = vec![];
    for key in ["name", "image", "env", "command", "data_path", "mem_limit"] {
        let loc = json!(["body", key]);
        match body.get(key) {
            None if matches!(key, "name" | "image") => {
                // A missing field normally includes the whole parent object. Keep
                // the object shape without reflecting env, command or extra keys.
                errors.push(json!({"loc":loc,"type":"missing","msg":"Field required","input":{}}))
            }
            Some(v) if key == "env" => {
                if !v.is_array() {
                    errors.push(
                        json!({"loc":loc,"type":"list_type","msg":"Input should be a valid list"}),
                    );
                }
                for (i, item) in list(v).iter().enumerate() {
                    if !item.is_object() {
                        errors.push(json!({"loc":["body",key,i],"type":"dict_type","msg":"Input should be a valid dictionary"}));
                    }
                }
            }
            Some(v) if !v.is_string() => errors.push(
                json!({"loc":loc,"type":"string_type","msg":"Input should be a valid string"}),
            ),
            _ => {}
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::new(422, errors))
    }
}

#[derive(Clone)]
pub struct Definition(Value);

impl Definition {
    pub fn validate(body: &Value, previous: Option<&Self>) -> Result<Self, Error> {
        model(body)?;
        Self::from_fields(body, previous)
    }

    fn from_fields(body: &Value, previous: Option<&Self>) -> Result<Self, Error> {
        let image = string(&body["image"]).trim();
        if image.len() > 255 || !IMAGE.is_match(image) {
            return Err(Error::bad(
                "Image is not a valid image reference (repository[:tag][@digest])",
            ));
        }
        let name = string(&body["name"]).trim();
        if name.chars().count() > 60 || !PRINTABLE.is_match(name) {
            return Err(Error::bad("Name must be 1 to 60 printable characters"));
        }
        let fields = list(&body["env"]);
        if fields.len() > 50 {
            return Err(Error::bad("At most 50 environment variables"));
        }
        let mut seen = HashSet::new();
        let mut env = Vec::new();
        for field in fields {
            let key = string(&field["key"]).trim();
            if !KEY.is_match(key) {
                return Err(Error::bad(
                    "Variable names start with a letter or _, then letters, digits or _ (at most 128 characters)",
                ));
            }
            if !seen.insert(key) {
                return Err(Error::bad(format!("{key} is set twice")));
            }
            if key.to_ascii_uppercase().starts_with("NVIDIA_") {
                return Err(Error::bad(format!(
                    "CashPilot sets the NVIDIA_ variables itself, so the worker refuses {key}"
                )));
            }
            let secret = match &field["secret"] {
                Value::Null | Value::Bool(false) => false,
                Value::String(s) => !s.is_empty(),
                Value::Number(n) => n.as_f64() != Some(0.0),
                _ => true,
            };
            let keep = previous.is_some_and(|p| {
                list(&p.0["env"])
                    .iter()
                    .any(|f| f["key"] == key && f["secret"] == true && f["is_set"] == true)
            });
            let value = env_value(&field["value"]);
            if value.chars().count() > 4096 || value.contains('\0') {
                return Err(Error::bad(format!(
                    "The value of {key} is too long or holds a NUL character"
                )));
            }
            let raw = if secret { "" } else { value.as_str() };
            let is_set = !value.is_empty() || keep || (secret && field["is_set"] == true);
            env.push(json!({"key":key,"secret":secret,"is_set":is_set,"value":raw}));
        }
        let command = string(&body["command"]).trim();
        if command.chars().count() > 1024 || command.contains(['\0', '\n', '\r']) {
            return Err(Error::bad(
                "Command must be one line of at most 1024 characters",
            ));
        }
        let path = string(&body["data_path"]).trim();
        if !path.is_empty()
            && (!PATH.is_match(path)
                || path
                    .split('/')
                    .skip(1)
                    .any(|s| matches!(s, "" | "." | "..")))
        {
            return Err(Error::bad(
                "Data path must be an absolute path inside the container, like /data, with no '..'",
            ));
        }
        let mut memory = string(&body["mem_limit"]).trim().to_ascii_lowercase();
        if memory.is_empty() {
            memory = "512m".into();
        }
        let Some(digits) = memory
            .strip_suffix(['g', 'm'])
            .filter(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
        else {
            return Err(Error::bad("Memory limit must look like 512m or 2g"));
        };
        let mb = digits
            .parse::<u32>()
            .unwrap_or(u32::MAX)
            .saturating_mul(if memory.ends_with('g') { 1024 } else { 1 });
        if !(32..=16384).contains(&mb) {
            return Err(Error::bad("Memory limit must be between 32m and 16g"));
        }
        Ok(Self(
            json!({"name":name,"image":image,"env":env,"command":command,"data_path":path,"mem_limit":memory}),
        ))
    }

    pub fn display(&self, slug: &str, owner: bool) -> Value {
        let mut definition = self.0.clone();
        let image = string(&self.0["image"]);
        let path = string(&self.0["data_path"]);
        let command = string(&self.0["command"]);
        let volumes: Vec<_> = (!path.is_empty())
            .then(|| format!("cashpilot-{slug}-data:{path}"))
            .into_iter()
            .collect();
        let mut docker = json!({"image":image,"volumes":volumes,"resources":{"mem_limit":self.0["mem_limit"]},"env":[]});
        if !owner {
            definition["command_set"] = (!command.is_empty()).into();
            definition["command"] = "".into();
            for item in definition["env"].as_array_mut().unwrap() {
                item["value"] = "".into();
            }
        } else if !command.is_empty() {
            docker["command"] = command.into();
        }
        json!({"slug":slug,"name":self.0["name"],"category":"custom","status":"custom","custom":true,
        "description":format!("Added by you from {image}. CashPilot has not reviewed this image."),
        "short_description":format!("Your image: {image}"),"docker":docker,"definition":definition,
        "warnings":image_warnings(image)})
    }
}

fn deployed_on(f: &Value, slug: &str) -> Vec<String> {
    let mut names = BTreeSet::new();
    for c in list(&f["containers"]).iter().filter(|c| c["slug"] == slug) {
        names.insert(c["_node"].as_str().unwrap_or("unknown").to_owned());
    }
    for row in list(&f["placements"]).iter().filter(|p| p["slug"] == slug) {
        let id = &row["worker_id"];
        let worker = list(&f["workers"]).iter().find(|w| w["id"] == *id);
        names.insert(match worker {
            Some(w) => w["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map_or_else(|| id.to_string(), str::to_owned),
            None => format!("worker {id}"),
        });
    }
    if names.is_empty() && list(&f["deployments"]).iter().any(|d| d["slug"] == slug) {
        names.insert("a box CashPilot has a record for".into());
    }
    names.into_iter().collect()
}

fn missing(slug: &str) -> Error {
    Error::new(404, format!("Custom service '{slug}' not found"))
}

// A tombstone suppresses a seed row on subsequent requests and reserves its slug.
#[derive(Default)]
pub struct Services(BTreeMap<String, Option<Definition>>);

impl Services {
    fn get(&self, f: &Value, slug: &str) -> Option<Definition> {
        if !slug.starts_with("custom-") {
            return None;
        }
        self.0
            .get(slug)
            .cloned()
            .unwrap_or_else(|| Definition::validate(&f["custom_services"][slug], None).ok())
    }

    pub fn list(&self, f: &Value, owner: bool) -> Value {
        let keys: BTreeSet<_> = pairs(&f["custom_services"])
            .map(|(k, _)| k)
            .chain(self.0.keys().map(String::as_str))
            .collect();
        Value::Array(
            keys.into_iter()
                .filter_map(|k| self.get(f, k).map(|svc| svc.display(k, owner)))
                .collect(),
        )
    }

    pub fn save(&mut self, f: &Value, slug: Option<&str>, body: &Value) -> Result<Value, Error> {
        model(body)?;
        let previous = slug
            .map(|s| self.get(f, s).ok_or_else(|| missing(s)))
            .transpose()?;
        let definition = Definition::from_fields(body, previous.as_ref())?;
        let name = string(&definition.0["name"]);
        let warnings = image_warnings(string(&definition.0["image"]));
        let (key, result) = if let Some(s) = slug {
            if definition.0["data_path"] != ""
                && list(&f["placements"]).iter().any(|p| {
                    p["slug"] == s
                        && list(&f["worker_specs"]).iter().any(|w| {
                            w["slug"] == s
                                && w["worker_id"] == p["worker_id"]
                                && w["spec"]["instances"].as_i64().unwrap_or(1) > 1
                        })
                })
            {
                return Err(Error::new(
                    409,
                    format!(
                        "{name} runs several copies on a box, and a service with a data path runs one per box. Scale it to one copy on every box first, then add the data path."
                    ),
                ));
            }
            (
                s.to_owned(),
                json!({"warnings":warnings,"deployed":!deployed_on(f,s).is_empty()}),
            )
        } else {
            let s = make_slug(name, |k| {
                self.0.contains_key(k)
                    || f["custom_services"].get(k).is_some()
                    || list(&f["custom_service_tombstones"]).iter().any(|v| v == k)
            });
            let reply = json!({"slug":s,"warnings":warnings});
            (s, reply)
        };
        self.0.insert(key, Some(definition));
        Ok(result)
    }

    pub fn delete(&mut self, f: &Value, slug: &str) -> Result<Value, Error> {
        if list(&f["custom_deploying"]).iter().any(|s| s == slug) {
            return Err(Error::new(
                409,
                format!("{slug} is being deployed right now. Try again when it is done."),
            ));
        }
        self.get(f, slug).ok_or_else(|| missing(slug))?;
        let names = deployed_on(f, slug);
        if !names.is_empty() {
            return Err(Error::new(
                409,
                format!(
                    "{slug} is still deployed on {}. Remove it from every box first.",
                    names.join(", ")
                ),
            ));
        }
        self.0.insert(slug.to_owned(), None);
        Ok(json!({"status":"deleted"}))
    }
}
