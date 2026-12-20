//! `cashpilot-worker migrate-copy`: the copy helper the migrator starts in a throwaway container,
//! with volume `/from` read-only and volume `/to` writable. Port of 3.x `COPY_SCRIPT`
//! (`app/owner_migrate.py:60-95`): wipe `/to`, `cp -a /from/. /to/`, give `/to` the owner and mode
//! of `/from`, then print one JSON line with a digest of each tree. With the argument `digest` it
//! only prints the digest of `/from`, which is all it has mounted.
//!
//! The digest is byte for byte the 3.x one (paths, types, modes, owners, contents, link targets),
//! so a backup a 3.x run recorded still verifies when a 4.0 run restores it, and the other way.

use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const FROM: &str = "/from";
pub const TO: &str = "/to";

/// Mode, owner uid and owner gid of one entry, as `os.lstat` gives them.
pub type Stat = (u32, u32, u32);

/// Run the helper's job on `src` and `dst`; the returned line is what the helper prints.
pub fn run(src: &str, dst: &str) -> Result<String, String> {
    wipe(Path::new(dst)).map_err(|e| format!("cannot empty {dst}: {e}"))?;
    let status = std::process::Command::new("cp")
        .arg("-a")
        .arg(format!("{src}/."))
        .arg(format!("{dst}/"))
        .status()
        .map_err(|e| format!("cannot run cp: {e}"))?;
    if !status.success() {
        return Err(format!("cp -a {src}/. {dst}/ failed: {status}"));
    }
    give_root_of(Path::new(src), Path::new(dst))?;
    let from = digest(src).map_err(|e| format!("cannot read {src}: {e}"))?;
    let to = digest(dst).map_err(|e| format!("cannot read {dst}: {e}"))?;
    Ok(json!({"from": from, "to": to}).to_string())
}

/// The helper's `digest` job: the digest of `src` alone, as the `from` half of a copy's line.
/// Nothing is written; the migrator mounts `src` read-only and mounts nothing else.
pub fn run_digest(src: &str) -> Result<String, String> {
    let from = digest(src).map_err(|e| format!("cannot read {src}: {e}"))?;
    Ok(json!({"from": from}).to_string())
}

/// Remove everything inside `dir`, but not `dir` itself.
fn wipe(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn give_root_of(src: &Path, dst: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let st =
        fs::symlink_metadata(src).map_err(|e| format!("cannot stat {}: {e}", src.display()))?;
    std::os::unix::fs::chown(dst, Some(st.uid()), Some(st.gid()))
        .map_err(|e| format!("cannot chown {}: {e}", dst.display()))?;
    fs::set_permissions(dst, fs::Permissions::from_mode(st.mode() & 0o7777))
        .map_err(|e| format!("cannot chmod {}: {e}", dst.display()))
}

#[cfg(not(unix))]
fn give_root_of(_src: &Path, _dst: &Path) -> Result<(), String> {
    Err("migrate-copy runs only inside the Linux worker image".into())
}

#[cfg(unix)]
fn lstat_fields(_path: &Path, meta: &Metadata) -> Stat {
    use std::os::unix::fs::MetadataExt;
    (meta.mode(), meta.uid(), meta.gid())
}

#[cfg(not(unix))]
fn lstat_fields(_path: &Path, _meta: &Metadata) -> Stat {
    (0, 0, 0)
}

/// The 3.x digest of the tree at `root`.
pub fn digest(root: &str) -> io::Result<Value> {
    digest_with(root, lstat_fields)
}

fn utf8(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a UTF-8 name", path.display()),
        )
    })
}

/// Every path under `dir`, not following symbolic links, like `os.walk`.
fn walk(dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        out.push(utf8(&path)?.to_owned());
        if entry.file_type()?.is_dir() {
            walk(&path, out)?;
        }
    }
    Ok(())
}

/// [`digest`] with the mode and owner of each entry taken from `stat`, so a test can pin them.
///
/// For each path, sorted as Python sorts strings: `"{rel}\0{st_mode}\0{uid}\0{gid}\0"`, then the
/// link target of a symbolic link or the contents of a regular file, then `"\n"`. `rel` is `.`
/// for the root. Python's `os.walk` skips a folder it cannot list; this refuses instead, and so
/// does a name that is not UTF-8, which 3.x cannot encode either.
pub fn digest_with(root: &str, stat: impl Fn(&Path, &Metadata) -> Stat) -> io::Result<Value> {
    let mut paths = vec![root.to_owned()];
    let root_meta = fs::symlink_metadata(root)?;
    if root_meta.is_dir() {
        walk(Path::new(root), &mut paths)?;
    }
    paths.sort();
    let mut h = Sha256::new();
    let mut files: u64 = 0;
    let mut size: u64 = 0;
    let prefix = format!("{}/", root.trim_end_matches('/'));
    for path in &paths {
        let p = Path::new(path);
        let meta = fs::symlink_metadata(p)?;
        let rel = if path == root {
            "."
        } else {
            path.strip_prefix(&prefix).unwrap_or(path)
        };
        let (mode, uid, gid) = stat(p, &meta);
        h.update(format!("{rel}\0{mode}\0{uid}\0{gid}\0").as_bytes());
        if meta.file_type().is_symlink() {
            let target = fs::read_link(p)?;
            h.update(utf8(&target)?.as_bytes());
        } else if meta.is_file() {
            files += 1;
            size += meta.len();
            let mut fh = fs::File::open(p)?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = fh.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        }
        h.update(b"\n");
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(json!({"digest": hex, "files": files, "bytes": size}))
}
