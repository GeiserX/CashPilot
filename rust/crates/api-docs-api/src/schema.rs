//! The host supplies the public OpenAPI document FastAPI normally computes.
//! Preserve metadata outside the renderer's projection, including responses.
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, sync::LazyLock};

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
const REF_PREFIX: &str = "#/components/schemas/";
static DEV_NOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\((?:app/[\w/]+\.py|CashPilot-\w+(?:,[^()]*)?)\)").unwrap());

#[derive(Deserialize, Serialize)]
pub struct OpenApi {
    pub openapi: String,
    pub info: Info,
    paths: IndexMap<String, Map<String, Value>>,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

#[derive(Deserialize, Serialize)]
pub struct Info {
    pub title: String,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

impl OpenApi {
    pub fn from_fixture(schema: &Value) -> Option<Self> {
        let mut doc = Self::deserialize(schema).ok()?;
        if !doc.openapi.starts_with("3.") || doc.info.title.is_empty() {
            return None;
        }
        // Both endpoints have include_in_schema=False.
        doc.paths.shift_remove(crate::DOCS);
        doc.paths.shift_remove(crate::SCHEMA);
        Some(doc)
    }

    pub fn groups(&self) -> Result<Vec<Group<'_>>, serde_json::Error> {
        let components = self
            .metadata
            .get("components")
            .and_then(|c| c.get("schemas"))
            .map(Models::deserialize)
            .transpose()?
            .unwrap_or_default();
        let mut groups = BTreeMap::new();
        let mut paths: Vec<_> = self.paths.iter().collect();
        paths.sort_unstable_by_key(|(path, _)| *path);
        for (path, item) in paths {
            let key = path
                .trim_matches('/')
                .strip_prefix("api/")
                .and_then(|tail| tail.split('/').next())
                .unwrap_or("");
            for method in METHODS {
                let Some(raw) = item.get(method).filter(|v| !v.is_null()) else {
                    continue;
                };
                let operation = Operation::deserialize(raw)?;
                groups
                    .entry(key)
                    .or_insert_with(Vec::new)
                    .push(operation.describe(method, path, &components));
            }
        }
        let pages = groups.remove("");
        Ok(groups
            .into_iter()
            .map(|(key, ops)| Group { key, ops })
            .chain(pages.map(|ops| Group { key: "", ops }))
            .collect())
    }
}

type Models = IndexMap<String, Model>;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Model {
    #[serde(rename = "$ref")]
    reference: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    items: Option<Box<Model>>,
    any_of: Vec<Model>,
    one_of: Vec<Model>,
    properties: Models,
    required: Vec<String>,
}

impl Model {
    fn component(&self) -> Option<&str> {
        self.reference.as_deref()?.strip_prefix(REF_PREFIX)
    }

    fn options(&self) -> &[Self] {
        if self.any_of.is_empty() {
            &self.one_of
        } else {
            &self.any_of
        }
    }

    fn name(&self) -> String {
        if let Some(name) = self.component() {
            name.to_owned()
        } else if self.kind == "array" {
            format!(
                "{}[]",
                self.items.as_deref().map(Model::name).unwrap_or_default()
            )
        } else if !self.options().is_empty() {
            self.options()
                .iter()
                .map(Model::name)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" | ")
        } else {
            self.kind.clone()
        }
    }

    // A nullable model displays its whole union but lists the model's fields.
    fn nullable_target<'a>(&self, components: &'a Models) -> Option<&'a Model> {
        let mut refs = self.options().iter().filter_map(Model::component);
        let name = refs.next()?;
        if refs.next().is_some()
            || self
                .options()
                .iter()
                .any(|m| m.reference.is_none() && m.kind != "null")
        {
            return None;
        }
        components.get(name)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Operation {
    description: Option<String>,
    summary: String,
    parameters: Vec<Parameter>,
    request_body: Option<RequestBody>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Parameter {
    name: String,
    #[serde(rename = "in")]
    location: String,
    required: bool,
    schema: Model,
}

#[derive(Deserialize)]
struct RequestBody {
    #[serde(default)]
    content: IndexMap<String, Media>,
}

#[derive(Deserialize)]
struct Media {
    #[serde(default)]
    schema: Model,
}

#[derive(Serialize)]
pub struct Group<'a> {
    pub key: &'a str,
    pub ops: Vec<Endpoint<'a>>,
}

#[derive(Serialize)]
pub struct Endpoint<'a> {
    pub method: String,
    pub path: &'a str,
    pub summary: String,
    pub description: String,
    pub params: Vec<Field>,
    pub body: Option<Body>,
}

#[derive(Serialize)]
pub struct Body {
    pub name: String,
    pub media: String,
    pub fields: Vec<Field>,
}

#[derive(Serialize)]
pub struct Field {
    pub name: String,
    #[serde(rename = "in")]
    pub location: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub required: bool,
}

impl Operation {
    fn describe<'a>(
        self,
        method: &'static str,
        path: &'a str,
        components: &Models,
    ) -> Endpoint<'a> {
        let text = self.description.unwrap_or_default().replace("``", "");
        let clean = DEV_NOTE.replace_all(&text, "");
        let (first, rest) = clean
            .trim()
            .split_once("\n\n")
            .unwrap_or((clean.trim(), ""));
        let mut summary = first.split_whitespace().collect::<Vec<_>>().join(" ");
        if summary.is_empty() {
            summary = self
                .summary
                .strip_prefix("Api ")
                .unwrap_or(&self.summary)
                .to_owned();
        }
        let params = self
            .parameters
            .into_iter()
            .map(|p| Field {
                name: p.name,
                location: Some(p.location),
                kind: p.schema.name(),
                required: p.required,
            })
            .collect();
        let body = self
            .request_body
            .and_then(|b| b.content.into_iter().next())
            .map(|(media, spec)| {
                let schema = spec.schema;
                let name = schema.name();
                let target = components
                    .get(&name)
                    .or_else(|| schema.nullable_target(components))
                    .unwrap_or(&schema);
                let fields = target
                    .properties
                    .iter()
                    .map(|(key, model)| Field {
                        name: key.clone(),
                        location: None,
                        kind: model.name(),
                        required: target.required.contains(key),
                    })
                    .collect();
                Body {
                    name,
                    media,
                    fields,
                }
            });
        Endpoint {
            method: method.to_ascii_uppercase(),
            path,
            summary,
            description: rest.trim().to_owned(),
            params,
            body,
        }
    }
}
