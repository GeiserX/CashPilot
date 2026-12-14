//! A snapshot of the variables a binary reads. Taken once at start.
use crate::schema;
use std::collections::BTreeMap;

/// Where an effective value came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    Environment,
    /// A `<NAME>_FILE` variable named this file.
    File(std::path::PathBuf),
    /// A key file in a data folder.
    Stored(std::path::PathBuf),
    /// Nothing is stored yet; the start writes a new key here.
    Generated(std::path::PathBuf),
    /// The dashboard's value, or the built-in default when it has none.
    Dashboard,
    Default,
    /// Worked out at run time.
    Derived,
    /// Set and empty, which turns the feature off (a named exception).
    Off,
    Unset,
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Self::Environment => "environment".into(),
            Self::File(path) => format!("file {}", path.display()),
            Self::Stored(path) => format!("stored in {}", path.display()),
            Self::Generated(path) => format!("generated at start into {}", path.display()),
            Self::Dashboard => "dashboard, else default".into(),
            Self::Default => "default".into(),
            Self::Derived => "derived at start".into(),
            Self::Off => "environment, empty, so off".into(),
            Self::Unset => "unset".into(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::File(_) => "file",
            Self::Stored(_) => "stored",
            Self::Generated(_) => "generated",
            Self::Dashboard => "dashboard",
            Self::Default => "default",
            Self::Derived => "derived",
            Self::Off => "off",
            Self::Unset => "unset",
        }
    }
}

#[derive(Clone, Default)]
pub struct Env {
    values: BTreeMap<String, String>,
}

/// Names only: a value can be a secret or carry one.
impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Env")
            .field("names", &self.values.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Env {
    /// The process environment, limited to names the schema knows and the
    /// `CASHPILOT_` prefix. A value that is not UTF-8 reads as an invalid value.
    pub fn from_process() -> Self {
        let mut values = BTreeMap::new();
        for (name, value) in std::env::vars_os() {
            let Ok(name) = name.into_string() else {
                continue;
            };
            if relevant(&name) {
                let value = value
                    .into_string()
                    .unwrap_or_else(|raw| format!("\u{FFFD}{}", raw.len()));
                values.insert(name, value);
            }
        }
        Self { values }
    }

    pub fn from_pairs<K: Into<String>, V: Into<String>>(
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            values: pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    /// Ask a lookup for every name the schema knows. `_FILE` forms are not asked.
    pub fn from_lookup<'a>(mut get: impl FnMut(&'static str) -> Option<&'a str>) -> Self {
        let mut values = BTreeMap::new();
        for key in schema::keys() {
            if let Some(value) = get(key.name) {
                values.insert(key.name.to_owned(), value.to_owned());
            }
        }
        Self { values }
    }

    /// The value exactly as set, including empty values.
    pub fn raw(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

fn relevant(name: &str) -> bool {
    name.starts_with("CASHPILOT") || schema::lookup(name).is_some()
}
