//! Read-only snapshots of the CashPilot services directory.
//!
//! Load a new snapshot to reload the catalog. Service data and computed ratings
//! are separate, so consumers can use the original document shape. Nothing in
//! the catalog is interpolated, executed or fetched.

mod arch;
mod docker;
mod locale;
mod ratings;
mod validate;

pub use arch::{arch_family, image_override};
use indexmap::IndexMap;
pub use locale::{LOCALES, Overlay, match_locale, negotiate_locale};
use ratings::Rules;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub struct Service {
    path: PathBuf,
    source: Vec<u8>,
    data: Value,
    rating: Value,
}

impl Service {
    /// Path relative to the services directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Exact file bytes, including comments, line endings and quoted scalars.
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// Validated service in English, including fields unknown to this crate.
    pub fn data(&self) -> &Value {
        &self.data
    }

    /// Computed provider grade and evidence, in app.ratings.for_service shape.
    pub fn rating(&self) -> &Value {
        &self.rating
    }

    pub fn slug(&self) -> &str {
        self.data["slug"].as_str().unwrap()
    }

    pub fn category(&self) -> &str {
        self.data["category"].as_str().unwrap()
    }

    pub fn status(&self) -> &str {
        self.data["status"].as_str().unwrap()
    }

    pub fn visible(&self) -> bool {
        matches!(self.status(), "active" | "beta")
    }

    /// True when the catalog marks this service as discontinued (`status: dead`).
    pub fn is_discontinued(&self) -> bool {
        self.status() == "dead"
    }

    /// For a collector with a known account key, can it identify a stream?
    /// Pass only key presence, including when the stored setting is empty.
    pub fn account_stream_eligible(&self, key_present: bool) -> bool {
        key_present || self.data["collector"]["account_setting_optional"] == true
    }
}

/// A rejected document or an optional field dropped during loading.
/// No input values are included in diagnostics.
#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub reason: &'static str,
}

#[derive(Default)]
pub struct Catalog {
    services: Vec<Service>,
    by_slug: HashMap<String, usize>,
    diagnostics: Vec<Diagnostic>,
}

impl Catalog {
    /// Load a services directory. Invalid documents are skipped with diagnostics.
    /// Missing directories give an empty catalog. I/O failures and unusable
    /// shared grading rules for rated services fail the load.
    pub fn load(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref();
        if !root.try_exists()? || !root.is_dir() {
            return Ok(Self::default());
        }
        let mut paths = Vec::new();
        discover(root, Path::new(""), &mut paths)?;
        let mut entries = Vec::with_capacity(paths.len());
        for path in paths {
            let source = fs::read(root.join(&path))?;
            entries.push((path, source));
        }
        Self::build(entries, || Rules::load(root))
    }

    /// Load a catalog directly from in-memory `(relative_path, yaml_bytes)` pairs
    /// and optional `_ratings.yml` bytes, with no filesystem access.
    pub fn load_entries<'a>(
        entries: impl IntoIterator<Item = (PathBuf, &'a [u8])>,
        ratings_yml: Option<&[u8]>,
    ) -> io::Result<Self> {
        let owned: Vec<(PathBuf, Vec<u8>)> = entries
            .into_iter()
            .map(|(path, bytes)| (path, bytes.to_vec()))
            .collect();
        Self::build(owned, || match ratings_yml {
            Some(bytes) => Rules::from_bytes(bytes),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "missing bundled _ratings.yml",
            )),
        })
    }

    fn build(
        mut entries: Vec<(PathBuf, Vec<u8>)>,
        load_rules: impl Fn() -> io::Result<Rules>,
    ) -> io::Result<Self> {
        // Python walks .yml and .yaml separately before a stable priority sort.
        entries.sort_by(|(a, _), (b, _)| {
            let a_yaml = a.extension().and_then(|e| e.to_str()) == Some("yaml");
            let b_yaml = b.extension().and_then(|e| e.to_str()) == Some("yaml");
            (a_yaml, a).cmp(&(b_yaml, b))
        });
        let mut catalog = Self::default();
        let mut rules = None;
        for (path, source) in entries {
            let mut warn = |reason| {
                catalog.diagnostics.push(Diagnostic {
                    path: path.clone(),
                    reason,
                })
            };
            let Ok(mut data) = serde_norway::from_slice::<Value>(&source) else {
                warn("invalid YAML");
                continue;
            };
            if let Err(reason) = validate::service(&mut data, &mut warn) {
                warn(reason);
                continue;
            }
            let mut rating = ratings::unrated();
            if let Some(block) = data.get("rating") {
                // Invalid optional blocks must not force a shared rules read.
                if block.is_object() && rules.is_none() {
                    rules = Some(load_rules()?);
                }
                if let Some(rules) = rules
                    .as_ref()
                    .filter(|r| block.is_object() && r.valid(&data))
                {
                    rating = rules.grade(&data);
                } else {
                    warn("invalid rating dropped");
                    data.as_object_mut().unwrap().shift_remove("rating");
                }
            }
            catalog.services.push(Service {
                path,
                source,
                data,
                rating,
            });
        }
        catalog.services.sort_by_key(|s| {
            let priority = s.data["priority"].as_u64();
            (priority.is_none(), priority)
        });
        catalog.by_slug = catalog
            .services
            .iter()
            .enumerate()
            .map(|(index, service)| (service.slug().to_owned(), index))
            .collect();
        Ok(catalog)
    }

    /// All statuses in catalog order, including hidden services.
    pub fn services(&self) -> &[Service] {
        &self.services
    }

    pub fn visible(&self) -> impl Iterator<Item = &Service> {
        self.services.iter().filter(|service| service.visible())
    }

    /// All statuses, retaining first-seen category order and catalog order within each group.
    pub fn by_category(&self) -> IndexMap<&str, Vec<&Service>> {
        let mut groups = IndexMap::new();
        for service in self.services() {
            groups
                .entry(service.category())
                .or_insert_with(Vec::new)
                .push(service);
        }
        groups
    }

    /// As in Python, the last service in catalog order wins a duplicate slug.
    pub fn get(&self, slug: &str) -> Option<&Service> {
        self.by_slug.get(slug).map(|&index| &self.services[index])
    }

    /// True when the catalog marks `slug` as discontinued (`status: dead`).
    pub fn is_discontinued(&self, slug: &str) -> bool {
        self.get(slug).is_some_and(Service::is_discontinued)
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Map each service slug to its non-secret `per_device`/`identifier` env keys
    /// (preserving catalog order, omitting services with no identity keys).
    pub fn all_identity_keys(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut out = std::collections::BTreeMap::new();
        for svc in &self.services {
            let keys: Vec<String> = identity_keys(svc.data())
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            if keys.is_empty() {
                // The last service of a slug wins, as in `get`.
                out.remove(svc.slug());
            } else {
                out.insert(svc.slug().to_owned(), keys);
            }
        }
        out
    }
}

fn value_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n
            .as_i64()
            .map(|x| x != 0)
            .or_else(|| n.as_u64().map(|x| x != 0))
            .or_else(|| n.as_f64().map(|x| x != 0.0))
            .unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn value_py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

/// Port of `app/catalog.py:identity_keys(svc)`: non-secret `per_device` or `identifier`
/// env keys with their display labels, in catalog order.
///
/// A key declared `secret` anywhere in `docker.env` is excluded even if declared twice.
pub fn identity_keys(svc: &Value) -> Vec<(String, String)> {
    let env: Vec<&Value> = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|v| v.is_object()).collect())
        .unwrap_or_default();
    let secrets: std::collections::BTreeSet<String> = env
        .iter()
        .filter(|v| value_truthy(v.get("secret")))
        .map(|v| value_py_str(v.get("key")))
        .collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for v in env {
        let key = value_py_str(v.get("key"));
        if secrets.contains(&key) {
            continue;
        }
        let is_id = v.get("per_device") == Some(&Value::Bool(true))
            || v.get("identifier") == Some(&Value::Bool(true));
        if is_id && !key.is_empty() {
            let label = value_py_str(v.get("label"));
            let label = if label.is_empty() { key.clone() } else { label };
            if let Some(slot) = out.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = label;
            } else {
                out.push((key, label));
            }
        }
    }
    out
}

fn discover(root: &Path, relative: &Path, paths: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"_") {
            continue;
        }
        let path = relative.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            discover(root, &path, paths)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml")
        ) && root.join(&path).is_file()
        {
            paths.push(path);
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::discover;
    use std::{
        fs,
        os::unix::fs::symlink,
        path::{Path, PathBuf},
        process::Command,
    };

    #[test]
    fn discovery_never_queues_a_pipe_or_a_link_to_a_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pipe = root.join("pipe.yml");
        assert!(
            Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        symlink(pipe, root.join("alias.yml")).unwrap();
        fs::write(root.join("_data"), "example").unwrap();
        symlink(root.join("_data"), root.join("valid.yaml")).unwrap();
        let mut paths = Vec::new();
        discover(root, Path::new(""), &mut paths).unwrap();
        assert_eq!(paths, [PathBuf::from("valid.yaml")]);
    }
}
