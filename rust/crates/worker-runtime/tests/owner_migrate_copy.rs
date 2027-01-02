//! `migrate-copy`: the digest is byte for byte 3.x's `COPY_SCRIPT` digest, so a backup a 3.x run
//! recorded still verifies after the upgrade, and the copy keeps contents, links, modes and the
//! owner of the root.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use cashpilot_worker_runtime::owner_migrate::copy::{self, Stat};
use sha2::{Digest, Sha256};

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

/// The digest of `tree` as the format describes it, from the modes and owners on disk: for each
/// path in order `"{path}\0{mode}\0{uid}\0{gid}\0"`, the target or contents, and a line end.
fn expected_live_digest(root: &Path) -> serde_json::Value {
    let bytes: Vec<u8> = (0u8..=255).collect();
    let mut hash = Sha256::new();
    for (name, contents) in [
        (".", &b""[..]),
        ("Z", b"upper"),
        ("a.txt", b"alpha\n"),
        ("empty", b""),
        ("link", b"a.txt"),
        ("sub", b""),
        ("sub/b.bin", &bytes),
        ("\u{e9}.txt", b"x"),
    ] {
        let meta = fs::symlink_metadata(root.join(name)).unwrap();
        let (mode, uid, gid) = (meta.mode(), meta.uid(), meta.gid());
        hash.update(format!("{name}\0{mode}\0{uid}\0{gid}\0"));
        hash.update(contents);
        hash.update(b"\n");
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    serde_json::json!({"digest": hex, "files": 4, "bytes": 268})
}

/// Compare a candidate digest against the real `symlink_metadata` `(mode, uid, gid)` of `root`.
fn check_live_lstat_digest(root: &Path, actual: &serde_json::Value) -> Result<(), String> {
    let expected = expected_live_digest(root);
    if actual == &expected {
        Ok(())
    } else {
        Err(format!(
            "digest mismatch: got {actual}, expected {expected}"
        ))
    }
}

fn live_tree() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("from");
    tree(&root);
    fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o750)).unwrap();
    (dir, root)
}

#[test]
fn the_live_lstat_digest_includes_real_uid_gid_and_mode() {
    // Compare `copy::digest` directly against real `symlink_metadata` uid, gid and mode so the
    // live `lstat` path is checked without reading `app/owner_migrate.py`.
    let (_dir, root) = live_tree();
    let r = root.to_str().unwrap();
    let live = copy::digest(r).unwrap();
    check_live_lstat_digest(&root, &live).unwrap();

    // A real chmod on disk must change `copy::digest`.
    fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    let after_chmod = copy::digest(r).unwrap();
    assert_ne!(after_chmod["digest"], live["digest"]);
    check_live_lstat_digest(&root, &after_chmod).unwrap();
}

#[test]
fn live_lstat_digest_check_rejects_omitted_mode() {
    let (_dir, root) = live_tree();
    let r = root.to_str().unwrap();
    let without_mode = copy::digest_with(r, |_, meta| (0, meta.uid(), meta.gid())).unwrap();
    assert!(check_live_lstat_digest(&root, &without_mode).is_err());
}

#[test]
fn live_lstat_digest_check_rejects_omitted_uid() {
    let (_dir, root) = live_tree();
    let r = root.to_str().unwrap();
    let root_meta = fs::symlink_metadata(&root).unwrap();
    if root_meta.uid() != 0 {
        let without_uid = copy::digest_with(r, |_, meta| (meta.mode(), 0, meta.gid())).unwrap();
        assert!(check_live_lstat_digest(&root, &without_uid).is_err());
    }
    let shifted_uid = copy::digest_with(r, |_, meta| {
        (meta.mode(), meta.uid().wrapping_add(1), meta.gid())
    })
    .unwrap();
    assert!(check_live_lstat_digest(&root, &shifted_uid).is_err());
}

#[test]
fn live_lstat_digest_check_rejects_omitted_gid() {
    let (_dir, root) = live_tree();
    let r = root.to_str().unwrap();
    let root_meta = fs::symlink_metadata(&root).unwrap();
    if root_meta.gid() != 0 {
        let without_gid = copy::digest_with(r, |_, meta| (meta.mode(), meta.uid(), 0)).unwrap();
        assert!(check_live_lstat_digest(&root, &without_gid).is_err());
    }
    let shifted_gid = copy::digest_with(r, |_, meta| {
        (meta.mode(), meta.uid(), meta.gid().wrapping_add(1))
    })
    .unwrap();
    assert!(check_live_lstat_digest(&root, &shifted_gid).is_err());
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
