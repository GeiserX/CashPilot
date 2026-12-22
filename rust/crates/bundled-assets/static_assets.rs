use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

type Entries = BTreeMap<String, Vec<u8>>;

pub fn bundle(root: &Path) -> (Entries, Entries) {
    let mut files = Entries::new();
    collect_static(root, Path::new(""), &mut files);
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
