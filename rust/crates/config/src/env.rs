//! A snapshot of the variables a binary reads. Taken once at start.
use crate::{
    grammar::{shown_name, shown_path},
    schema,
};
use std::collections::{BTreeMap, BTreeSet};

/// Where an effective value came from.
#[derive(Clone, Eq, PartialEq)]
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
    /// The environment's value was rejected; the start uses the key's fallback.
    Fallback,
    /// Not read, because another setting makes it moot.
    Unused,
    Unset,
}

/// A path from the environment shows through `Redacted`, as everywhere else.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => write!(f, "File({:?})", shown_path(path)),
            Self::Stored(path) => write!(f, "Stored({:?})", shown_path(path)),
            Self::Generated(path) => write!(f, "Generated({:?})", shown_path(path)),
            other => f.write_str(other.kind()),
        }
    }
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Self::Environment => "environment".into(),
            Self::File(path) => format!("file {}", shown_path(path)),
            Self::Stored(path) => format!("stored in {}", shown_path(path)),
            Self::Generated(path) => format!("generated at start into {}", shown_path(path)),
            Self::Dashboard => "dashboard, else default".into(),
            Self::Default => "default".into(),
            Self::Derived => "derived at start".into(),
            Self::Off => "environment, empty, so off".into(),
            Self::Fallback => "fallback for a rejected value".into(),
            Self::Unused => "not read, because another setting decides".into(),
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
            Self::Fallback => "fallback",
            Self::Unused => "unused",
            Self::Unset => "unset",
        }
    }
}

#[derive(Clone, Default)]
pub struct Env {
    values: BTreeMap<String, String>,
    /// Names whose value was not UTF-8. Their value reads as a placeholder
    /// that never holds the original bytes.
    not_utf8: BTreeSet<String>,
}

/// Names only: a value can be a secret or carry one. A name goes through
/// the same gate as in a finding, since any text can be a variable name.
impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<_> = self.values.keys().map(|name| shown_name(name)).collect();
        f.debug_struct("Env")
            .field("names", &names)
            .finish_non_exhaustive()
    }
}

impl Env {
    /// The process environment, limited to names the schema knows and the
    /// `CASHPILOT_` prefix. A value that is not UTF-8 reads as an invalid value.
    pub fn from_process() -> Self {
        Self::from_os_pairs(std::env::vars_os())
    }

    /// Like [`Self::from_process`], from any name and value pairs.
    pub fn from_os_pairs(
        pairs: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    ) -> Self {
        let mut env = Self::default();
        for (name, value) in pairs {
            let Ok(name) = name.into_string() else {
                continue;
            };
            if relevant(&name) {
                // The marker follows the last value given for the name.
                env.not_utf8.remove(&name);
                let value = value.into_string().unwrap_or_else(|raw| {
                    env.not_utf8.insert(name.clone());
                    format!("\u{FFFD}{}", raw.len())
                });
                env.values.insert(name, value);
            }
        }
        env
    }

    pub fn from_pairs<K: Into<String>, V: Into<String>>(
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            values: pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            not_utf8: BTreeSet::new(),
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
        Self {
            values,
            not_utf8: BTreeSet::new(),
        }
    }

    /// Whether the value, if set, was UTF-8. One that was not is an invalid value.
    pub fn utf8(&self, name: &str) -> bool {
        !self.not_utf8.contains(name)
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
