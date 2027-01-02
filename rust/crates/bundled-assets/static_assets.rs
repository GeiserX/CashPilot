use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

type Entries = BTreeMap<String, Vec<u8>>;

#[allow(dead_code)] // The build script calls the other one.
pub fn bundle(root: &Path) -> (Entries, Entries) {
    let mut files = Entries::new();
    collect_static(root, Path::new(""), &mut files);
    with_tags(files)
}

/// The dashboard's files and the viewer of the browsers. noVNC's modules import each other by
/// path, without a `?v=`, so the release is in the folder name: a browser's cache can then never
/// mix the modules of two releases.
#[allow(dead_code)] // The tests call the other one.
pub fn bundle_with_novnc(root: &Path, novnc: &Path) -> (Entries, Entries) {
    let mut files = Entries::new();
    collect_static(root, Path::new(""), &mut files);
    for part in ["core", "vendor", "LICENSE.txt", "AUTHORS"] {
        let mut found = Entries::new();
        let path = novnc.join(part);
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            found.insert(String::new(), fs::read(&path).expect("read noVNC"));
        } else {
            collect_static(&path, Path::new(""), &mut found);
        }
        assert!(!found.is_empty(), "no noVNC in {}", path.display());
        for (rel, bytes) in found {
            let rel = format!("vendor/novnc-1.7.0/{part}/{rel}");
            files.insert(rel.trim_end_matches('/').to_owned(), bytes);
        }
    }
    with_tags(files)
}

fn with_tags(files: Entries) -> (Entries, Entries) {
    let tags = files
        .iter()
        .map(|(path, bytes)| {
            let tag = format!(r#""{:x}""#, Sha256::digest(bytes));
            (path.clone(), tag.into_bytes())
        })
        .collect();
    (files, tags)
}

pub fn posix_rel(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_static(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let dir = root.join(rel);
    if !dir.is_dir() {
        return;
    }
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .collect::<Result<_, _>>()
        .unwrap();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let child_rel = rel.join(entry.file_name());
        let child_abs = root.join(&child_rel);
        let ft = entry
            .file_type()
            .unwrap_or_else(|e| panic!("file_type {}: {e}", child_abs.display()));
        if ft.is_dir() {
            collect_static(root, &child_rel, out);
        } else if child_abs.is_file() {
            println!("cargo:rerun-if-changed={}", child_abs.display());
            let bytes = fs::read(&child_abs)
                .unwrap_or_else(|e| panic!("read {}: {e}", child_abs.display()));
            out.insert(posix_rel(&child_rel), bytes);
        }
    }
}
