//! SQLite sidecar paths (`-wal`, `-shm`, `-journal`) are built from the native path with
//! `path_with_suffix`, never from `display()` text, which replaces non-UTF-8 bytes and so
//! names another file. This guards every source file of the backup and store crates.
use std::path::Path;

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Byte offsets of each `format!` whose literal ends a placeholder (`{}`, `{name}`,
/// `{name:?}`, ...) with a sidecar suffix. Whitespace and line breaks are ignored, so a
/// multi-line call is caught too.
fn offenders(text: &str) -> Vec<usize> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut found = Vec::new();
    for (at, _) in compact.match_indices("format!(\"") {
        let lit_start = at + "format!(\"".len();
        let Some(len) = compact[lit_start..].find('"') else {
            continue;
        };
        let literal = &compact[lit_start..lit_start + len];
        let sidecar = ["-wal", "-shm", "-journal", "{suffix}"]
            .iter()
            .any(|s| literal.contains(&format!("}}{s}")));
        if sidecar {
            found.push(at);
        }
    }
    found
}

#[test]
fn the_guard_catches_every_form() {
    let planted = [
        "let p = PathBuf::from(format!(\"{}-journal\", path.display()));",
        "let p = PathBuf::from(format!(\n    \"{}-wal\",\n    path.display()\n));",
        "let p = format!(\"{path}-journal\");",
        "let p = format!(\"{path:?}-shm\");",
        "let p = format!(\"{}{suffix}\", dest.display());",
    ];
    for sample in planted {
        assert_eq!(offenders(sample).len(), 1, "missed: {sample}");
    }
    assert!(offenders("let p = format!(\"{}-p{pid}\", v);").is_empty());
    assert!(offenders("let p = path_with_suffix(&db, \"-wal\");").is_empty());
}

#[test]
fn no_sidecar_path_is_built_from_display_text() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for name in ["backup", "store-server", "store-worker", "store-desktop"] {
        let src = crates.join(name).join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    assert!(files.len() > 3, "the guard must scan the crate sources");
    let found: Vec<String> = files
        .iter()
        .filter(|f| !offenders(&std::fs::read_to_string(f).unwrap()).is_empty())
        .map(|f| f.display().to_string())
        .collect();
    assert!(
        found.is_empty(),
        "sidecar paths built with format!: {found:?}"
    );
}
