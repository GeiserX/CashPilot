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
    let mut found = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let sidecar = ["-wal", "-shm", "-journal", "{suffix}"]
                .iter()
                .any(|s| line.contains(&format!("\"{{}}{s}\"")));
            if sidecar && line.contains("format!") {
                found.push(format!("{}:{}", file.display(), n + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "sidecar paths built from display text: {found:?}"
    );
}
