//! Artifact file-identity journal, directory verification, and mutation lock
//! (`internal/winvm/artifacts.go`, `internal/winvm/mutation_*.go`).

use crate::types::{PLAN_FILE, read_capped};
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::gojson::write_atomic;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// artifacts.go: directory marker file.
pub const DIR_MARKER_FILE: &str = ".cashpilot-directory";
/// artifacts.go: artifact journal file.
pub const ARTIFACT_LOG_NAME: &str = ".cashpilot-artifacts.jsonl";
/// Mutation lock file in the data directory.
pub const MUTATION_LOCK_FILE: &str = ".mutation.lock";
/// Prefix written inside `.cashpilot-directory`.
pub const DIR_MARKER_PREFIX: &str = "cashpilot-data:";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ArtifactEntry {
    rel: String,
    id: String,
}

/// Deterministic file identity for `path` (does not follow symlinks).
pub fn artifact_id(path: &Path) -> Result<String, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} is a symbolic link", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{:016x}:{:016x}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(path.to_string_lossy().as_bytes());
        h.update(meta.len().to_le_bytes());
        if let Ok(m) = meta.modified()
            && let Ok(d) = m.duration_since(std::time::UNIX_EPOCH)
        {
            h.update(d.as_nanos().to_le_bytes());
        }
        Ok(hex::encode(h.finalize()))
    }
}

/// Canonicalize `path` and reject any symlink/junction anywhere in its ancestry.
pub fn verify_no_links(path: &Path) -> Result<PathBuf, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("lstat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} must not be a link or junction", path.display()));
    }
    let canon =
        std::fs::canonicalize(path).map_err(|e| format!("resolve {}: {e}", path.display()))?;
    // On macOS `/var` -> `/private/var`; compare after canonicalizing the nearest existing ancestor
    // only for symlink components we check explicitly by walking components.
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if let Ok(m) = std::fs::symlink_metadata(&cur)
            && m.file_type().is_symlink()
        {
            // Allow OS root alias `/var` -> `/private/var` on macOS only when path starts with `/var`.
            #[cfg(target_os = "macos")]
            if cur == Path::new("/var") || cur == Path::new("/tmp") {
                continue;
            }
            return Err(format!(
                "{} traverses a symbolic link at {}",
                path.display(),
                cur.display()
            ));
        }
    }
    Ok(canon)
}

/// Provision `dir` by writing `.cashpilot-directory` with its identity (`artifacts.go`).
pub fn provision_directory(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let id = artifact_id(dir)?;
    let content = format!("{DIR_MARKER_PREFIX}{id}");
    write_atomic(&dir.join(DIR_MARKER_FILE), content.as_bytes(), 0o600)
}

/// artifacts.go:381 `CheckCreatedDirectory`: verifies `dir` exists without
/// symlinks/junctions and matches its recorded `.cashpilot-directory` marker.
pub fn check_created_directory(dir: &Path) -> Result<(), String> {
    verify_no_links(dir)?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let id = artifact_id(dir)?;
    let marker_path = dir.join(DIR_MARKER_FILE);
    verify_no_links(&marker_path)?;
    let raw = read_capped(&marker_path, 200).map_err(|e| e.to_string())?;
    let expected = format!("{DIR_MARKER_PREFIX}{id}");
    if raw != expected.as_bytes() {
        return Err(format!(
            "{} is not a verified CashPilot Secure VM directory",
            dir.display()
        ));
    }
    Ok(())
}

/// Record `rel` (relative to `dir`) with its current file identity in `.cashpilot-artifacts.jsonl`.
pub fn record_artifact(dir: &Path, rel: &str) -> Result<(), String> {
    let full = dir.join(rel);
    let id = artifact_id(&full)?;
    let entry = ArtifactEntry {
        rel: normalize_rel(rel),
        id,
    };
    let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
    let log_path = dir.join(ARTIFACT_LOG_NAME);
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&log_path)
        .map_err(|e| format!("open artifact log: {e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("write artifact log: {e}"))?;
    Ok(())
}

/// Write `data` atomically to `dir/rel` and record its identity in the artifact journal.
pub fn write_journaled_atomic(dir: &Path, rel: &str, data: &[u8], mode: u32) -> Result<(), String> {
    let full = dir.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    write_atomic(&full, data, mode)?;
    record_artifact(dir, rel)
}

/// Read all recorded artifact IDs by relative path. Returns `Ok(None)` if no journal exists.
pub fn read_artifact_records(dir: &Path) -> Result<Option<BTreeMap<String, Vec<String>>>, String> {
    let log_path = dir.join(ARTIFACT_LOG_NAME);
    let raw = match read_capped(&log_path, 2 << 20) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read artifact log: {e}")),
    };
    let text = String::from_utf8(raw).map_err(|e| format!("artifact log utf8: {e}"))?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: ArtifactEntry =
            serde_json::from_str(trimmed).map_err(|e| format!("artifact log parse: {e}"))?;
        let ids = out.entry(normalize_rel(&entry.rel)).or_default();
        if !ids.contains(&entry.id) {
            ids.push(entry.id);
        }
    }
    Ok(Some(out))
}

/// Verify `path` is a regular file under `dir` with no symlinks and matches the journal.
pub fn check_journaled_file(dir: &Path, path: &Path) -> Result<(), String> {
    verify_no_links(dir)?;
    verify_no_links(path)?;
    let canon_dir = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    let canon_path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let rel = canon_path
        .strip_prefix(&canon_dir)
        .map_err(|_| format!("{} is outside {}", path.display(), dir.display()))?;
    let rel_str = normalize_rel(&rel.to_string_lossy());
    let records = read_artifact_records(dir)?
        .ok_or_else(|| format!("no artifact journal in {}", dir.display()))?;
    let Some(ids) = records.get(&rel_str) else {
        return Err(format!(
            "{} is not recorded in the artifact journal",
            path.display()
        ));
    };
    let cur = artifact_id(path)?;
    if !ids.contains(&cur) {
        return Err(format!(
            "{} changed after it was recorded in the artifact journal",
            path.display()
        ));
    }
    Ok(())
}

/// Remove `dir/rel` only if its current identity is in `recorded_ids`.
pub fn remove_recorded(dir: &Path, rel: &str, recorded_ids: &[String]) -> Result<bool, String> {
    let full = dir.join(rel);
    match std::fs::symlink_metadata(&full) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("stat {}: {e}", full.display())),
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!(
                "{} is a link and was left in place",
                full.display()
            ));
        }
        Ok(_) => {}
    }
    let cur = artifact_id(&full)?;
    if !recorded_ids.contains(&cur) {
        return Err(format!(
            "{} is not the recorded file and was left in place",
            full.display()
        ));
    }
    if full.is_dir() {
        std::fs::remove_dir(&full).map_err(|e| format!("remove dir {}: {e}", full.display()))?;
    } else {
        std::fs::remove_file(&full).map_err(|e| format!("remove {}: {e}", full.display()))?;
    }
    Ok(true)
}

/// Clean up all tracked artifacts except `desired.json`, `.cashpilot-artifacts.jsonl`,
/// and (when `unverified_capture` is true) anything under `proof/`.
pub fn cleanup_artifacts(dir: &Path, unverified_capture: bool) -> (Vec<String>, Vec<String>) {
    let mut removed = Vec::new();
    let mut errors = Vec::new();
    let records = match read_artifact_records(dir) {
        Ok(Some(r)) => r,
        Ok(None) => return (removed, errors),
        Err(e) => {
            errors.push(e);
            return (removed, errors);
        }
    };
    for (rel, ids) in &records {
        if rel == PLAN_FILE || rel == ARTIFACT_LOG_NAME || rel == DIR_MARKER_FILE {
            continue;
        }
        if unverified_capture && (rel == "proof" || rel.starts_with("proof/")) {
            continue;
        }
        match remove_recorded(dir, rel, ids) {
            Ok(true) => removed.push(rel.clone()),
            Ok(false) => {}
            Err(e) => errors.push(format!("{rel}: {e}")),
        }
    }
    (removed, errors)
}

/// artifacts.go:244 `finishArtifactRemoval`: removes `desired.json` ONLY when
/// recorded in the artifact journal, then removes the journal itself.
/// Returns `Ok(false)` when no journal exists (legacy/unverified plan stays!).
pub fn finish_artifact_removal(dir: &Path) -> Result<bool, String> {
    let Some(records) = read_artifact_records(dir)? else {
        return Ok(false);
    };
    let plan_ids = records.get(PLAN_FILE).cloned().unwrap_or_default();
    if plan_ids.is_empty() {
        return Ok(false);
    }
    let removed_plan = remove_recorded(dir, PLAN_FILE, &plan_ids)?;
    let log_path = dir.join(ARTIFACT_LOG_NAME);
    if log_path.exists() {
        let log_id = artifact_id(&log_path)?;
        remove_recorded(dir, ARTIFACT_LOG_NAME, &[log_id])?;
    }
    Ok(removed_plan)
}

/// artifacts.go:355 `RotateJournaledLog`: rotates `dir/rel` to `dir/rel.1`
/// only after verifying its journaled identity and recording the rotated copy.
pub fn rotate_journaled_log(dir: &Path, rel: &str) -> Result<(), String> {
    let path = dir.join(rel);
    check_journaled_file(dir, &path)?;
    let old_rel = format!("{rel}.1");
    let old_path = dir.join(&old_rel);
    if old_path.exists() {
        check_journaled_file(dir, &old_path)?;
    }
    std::fs::rename(&path, &old_path).map_err(|e| format!("rotate {rel}: {e}"))?;
    record_artifact(dir, &old_rel)
}

/// remove.go:317 `unknownData`: lists unrecognized files left on disk in `dir`.
pub fn unknown_data(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let exe = std::env::current_exe().ok();
    fn walk(dir: &Path, exe: Option<&Path>, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && matches!(name, DIR_MARKER_FILE | MUTATION_LOCK_FILE)
            {
                continue;
            }
            if exe.is_some_and(|e| e == p) {
                continue;
            }
            if p.is_dir() && !p.is_symlink() {
                walk(&p, exe, out);
            } else {
                out.push(format!("{} (left on disk)", p.display()));
            }
        }
    }
    walk(dir, exe.as_deref(), &mut out);
    out.sort();
    out
}

/// Guarded mutation lock (`mutation_*.go`), preventing concurrent `--vm-setup` and `--vm-remove`.
pub struct MutationLock {
    file: File,
}

impl Drop for MutationLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquire the exclusive mutation lock for `dir`, respecting `ctx` cancellation.
pub fn lock_mutation(ctx: &Ctx, dir: &Path) -> Result<MutationLock, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create lock dir: {e}"))?;
    let lock_path = dir.join(MUTATION_LOCK_FILE);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("open mutation lock: {e}"))?;
    loop {
        if let Some(e) = ctx.err() {
            return Err(format!("mutation lock canceled: {e}"));
        }
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(MutationLock { file }),
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn normalize_rel(s: &str) -> String {
    s.replace('\\', "/").trim_start_matches("./").to_owned()
}
