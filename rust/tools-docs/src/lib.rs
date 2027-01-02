//! Reads the repository's documentation for the checks in `tests/docs`. Never part of an image.
use regex::Regex;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// A file of the repository. Git on Windows may check it out with CRLF.
pub fn read(path: &str) -> String {
    fs::read_to_string(root().join(path))
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .replace("\r\n", "\n")
}

/// Every file below `folder` whose name ends with one of `endings`, relative to the root.
pub fn files(folder: &str, endings: &[&str]) -> Vec<String> {
    fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display())) {
            let path = entry.expect("a folder entry").path();
            let name = path.file_name().unwrap_or_default();
            if path.is_dir() && name != "node_modules" && name != "target" {
                walk(&path, found);
            } else if path.is_file() {
                found.push(path);
            }
        }
    }
    let (root, mut found) = (root(), Vec::new());
    walk(&root.join(folder), &mut found);
    let mut names: Vec<_> = found
        .iter()
        .filter_map(|path| path.strip_prefix(&root).ok()?.to_str())
        .map(|path| path.replace('\\', "/"))
        .filter(|path| endings.iter().any(|ending| path.ends_with(ending)))
        .collect();
    names.sort();
    names
}

/// `text` with each run of blanks and line breaks as one space: Markdown wraps its lines.
pub fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A pattern that is part of a check, so a bad one is a bug in the check.
pub fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("{e}"))
}

pub fn toml(path: &str) -> toml::Table {
    read(path).parse().unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The `[project]` table of zensical.toml.
pub fn site() -> toml::Table {
    toml("zensical.toml")["project"]
        .as_table()
        .expect("zensical.toml has a [project] table")
        .clone()
}

/// What `git` prints in the repository, or None when it fails (no checkout, no such ref).
pub fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(root())
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reports a check that this machine cannot run. The CI job that owns these checks sets
/// `CASHPILOT_DOCS_CHECKS=all`, and there nothing may be skipped.
pub fn skip(why: &str) {
    assert!(
        std::env::var("CASHPILOT_DOCS_CHECKS").as_deref() != Ok("all"),
        "a check cannot run: {why}"
    );
    eprintln!("skipped: {why}");
}
