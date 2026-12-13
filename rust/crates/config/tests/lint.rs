//! Every product variable named in a shipped file is a schema key, a
//! `<secret>_FILE` form, a prefix, or a listed exclusion. Every exclusion is
//! still in use. A new or renamed variable therefore fails here until the
//! schema knows it.
use cashpilot_config::schema;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Files that name variables to owners or to the processes that read them.
fn scanned() -> Vec<PathBuf> {
    let root = root();
    let mut files = Vec::new();
    for entry in fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let top = (name.starts_with("docker-compose") && name.ends_with(".yml"))
            || name.starts_with("Dockerfile")
            || ["entrypoint.sh", "README.md", "UPGRADING.md"].contains(&name.as_str());
        if top && path.is_file() {
            files.push(path);
        }
    }
    for dir in ["unraid", "contrib", "docs", "rust/packaging"] {
        walk(&root.join(dir), &mut files);
    }
    for script in ["scripts/cashpilot-vm", "scripts/cashpilot-gvisor"] {
        files.push(root.join(script));
    }
    files
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        panic!("{} is missing", dir.display())
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_none_or(|ext| {
            !["png", "jpg", "jpeg", "gif", "svg", "ico", "webp", "json"]
                .contains(&ext.to_str().unwrap_or_default())
        }) {
            out.push(path);
        }
    }
}

/// Each name and the files it appears in.
fn names() -> BTreeMap<String, BTreeSet<String>> {
    let pattern = Regex::new(r"\bCASHPILOT(?:CLUB)?_[A-Z0-9_]*").unwrap();
    let root = root();
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in scanned() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let shown = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for hit in pattern.find_iter(&text) {
            found
                .entry(hit.as_str().to_owned())
                .or_default()
                .insert(shown.clone());
        }
    }
    found
}

fn known(name: &str) -> bool {
    // A prefix such as CASHPILOT_ONCHAIN_URL_ names a family of keys.
    let family = name.ends_with('_') && schema::keys().iter().any(|key| key.name.starts_with(name));
    family || schema::lookup(name).is_some() || schema::exclusions().any(|n| n == name)
}

#[test]
fn every_variable_in_a_shipped_file_is_in_the_schema() {
    let found = names();
    assert!(
        found.len() > 50,
        "the scan found only {} names",
        found.len()
    );
    let unknown: Vec<_> = found
        .iter()
        .filter(|(name, _)| !known(name))
        .map(|(name, files)| format!("{name} in {files:?}"))
        .collect();
    assert!(
        unknown.is_empty(),
        "names missing from rust/crates/config/src/schema.rs (or lint-exclusions.txt):\n{}",
        unknown.join("\n")
    );
}

#[test]
fn every_exclusion_is_still_used() {
    let found = names();
    let stale: Vec<_> = schema::exclusions()
        .filter(|name| !found.contains_key(*name))
        .collect();
    assert!(stale.is_empty(), "remove stale lint exclusions: {stale:?}");
    for name in schema::exclusions() {
        assert!(
            schema::lookup(name).is_none(),
            "{name} is both a key and an exclusion"
        );
    }
}

// A positive control: the check flags a name it does not know.
#[test]
fn the_lint_rejects_an_unknown_name() {
    assert!(!known("CASHPILOT_NOT_A_SETTING"));
    assert!(!known("CASHPILOT_NOPE_"));
    assert!(known("CASHPILOT_ONCHAIN_URL_"));
    assert!(known("CASHPILOT_SECRET_KEY_FILE"));
    assert!(!known("CASHPILOT_COLLECT_INTERVAL_FILE"));
}
