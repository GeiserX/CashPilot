//! `migrate-copy`: the digest is byte for byte 3.x's `COPY_SCRIPT` digest, so a backup a 3.x run
//! recorded still verifies after the upgrade, and the copy keeps contents, links, modes and the
//! owner of the root.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use cashpilot_worker_runtime::owner_migrate::copy::{self, Stat};

/// The tree the fixed vector was taken on: a nested file, an empty folder, a link, a name that
/// sorts after ASCII and one that sorts before lower case.
fn tree(root: &Path) {
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("a.txt"), "alpha\n").unwrap();
    fs::write(root.join("Z"), "upper").unwrap();
    fs::write(root.join("\u{e9}.txt"), "x").unwrap();
    fs::write(root.join("sub/b.bin"), (0u8..=255).collect::<Vec<_>>()).unwrap();
    symlink("a.txt", root.join("link")).unwrap();
}

/// Modes and owners pinned, as the vector was taken: uid 1000, gid 0, 0755 folders, 0644 files,
/// 0777 links (Linux and macOS give links different modes).
fn pinned(_: &Path, meta: &fs::Metadata) -> Stat {
    let kind = meta.mode() & 0o170_000;
    let perm = match kind {
        0o040_000 => 0o755,
        0o120_000 => 0o777,
        _ => 0o644,
    };
    (kind | perm, 1000, 0)
}

fn owner_migrate_py() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/owner_migrate.py")
}

#[test]
fn the_digest_matches_the_vector_3x_writes_for_the_same_tree() {
    // Taken with 3.x `COPY_SCRIPT`'s `digest` on this tree, `os.lstat` pinned as in `pinned`.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("from");
    tree(&root);
    let got = copy::digest_with(root.to_str().unwrap(), pinned).unwrap();
    assert_eq!(
        got,
        serde_json::json!({
            "digest": "ed21774eec83764626e615f1c0eb0e17d81393649bb8f03e0814e1f2c192a7d9",
            "files": 4,
            "bytes": 268,
        })
    );
}

#[test]
fn the_digest_changes_with_a_mode_an_owner_a_link_or_a_byte() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("from");
    tree(&root);
    let r = root.to_str().unwrap();
    let base = copy::digest_with(r, pinned).unwrap()["digest"].clone();
    let owner = copy::digest_with(r, |p, m| {
        let (mode, _, gid) = pinned(p, m);
        (mode, 1001, gid)
    })
    .unwrap();
    assert_ne!(owner["digest"], base);
    fs::remove_file(root.join("link")).unwrap();
    symlink("Z", root.join("link")).unwrap();
    assert_ne!(copy::digest_with(r, pinned).unwrap()["digest"], base);
    fs::remove_file(root.join("link")).unwrap();
    symlink("a.txt", root.join("link")).unwrap();
    assert_eq!(copy::digest_with(r, pinned).unwrap()["digest"], base);
    fs::write(root.join("sub/b.bin"), [0u8; 256]).unwrap();
    assert_ne!(copy::digest_with(r, pinned).unwrap()["digest"], base);
}

#[test]
fn the_digest_equals_what_the_3x_code_computes_on_the_live_tree() {
    // The 3.x function itself, taken from `app/owner_migrate.py` and run on the same tree with
    // the real modes and owners, so the Rust `lstat` path is compared too.
    let source = fs::read_to_string(owner_migrate_py()).expect("app/owner_migrate.py");
    let start = source.find("def digest(root):").expect("3.x digest");
    let end = start + source[start..].find("\n\n").expect("end of digest");
    let script = format!(
        "import hashlib, json, os, sys\n{}\nprint(json.dumps(digest(sys.argv[1])))\n",
        &source[start..end]
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("from");
    tree(&root);
    fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o750)).unwrap();
    let out = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(&script)
        .arg(&root)
        .output()
        .expect("python3");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let python: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(copy::digest(root.to_str().unwrap()).unwrap(), python);
}

#[test]
fn the_copy_replaces_the_target_and_both_digests_agree() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("from");
    let dst = dir.path().join("to");
    tree(&src);
    fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
    fs::create_dir_all(dst.join("stale")).unwrap();
    fs::write(dst.join("stale/old"), "left from a killed run").unwrap();
    fs::write(dst.join("half"), "copied").unwrap();
    let line = copy::run(src.to_str().unwrap(), dst.to_str().unwrap()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["from"], v["to"]);
    assert_eq!(v["from"]["files"], 4);
    assert!(!dst.join("stale").exists() && !dst.join("half").exists());
    assert_eq!(fs::read_link(dst.join("link")).unwrap(), Path::new("a.txt"));
    assert_eq!(
        fs::read(dst.join("sub/b.bin")).unwrap(),
        (0u8..=255).collect::<Vec<_>>()
    );
    assert_eq!(fs::metadata(&dst).unwrap().mode() & 0o7777, 0o750);
}

#[test]
fn a_copy_that_cannot_read_the_source_fails() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("to");
    fs::create_dir_all(&dst).unwrap();
    let missing = dir.path().join("not-there");
    assert!(copy::run(missing.to_str().unwrap(), dst.to_str().unwrap()).is_err());
}

#[test]
fn the_digest_mode_reads_the_tree_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("from");
    tree(&src);
    let src = src.to_str().unwrap();
    let before = copy::digest(src).unwrap();
    let line = copy::run_digest(src).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v, serde_json::json!({"from": before}));
    assert_eq!(copy::digest(src).unwrap(), before);
}
