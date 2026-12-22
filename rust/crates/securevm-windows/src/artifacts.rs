//! Artifact file-identity journal, directory verification, and mutation lock
//! (`internal/winvm/artifacts.go`, `internal/winvm/mutation_*.go`).

use crate::types::{PLAN_FILE, read_capped};
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::gojson::write_atomic;
#[cfg(unix)]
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
pub const ARTIFACT_LOG_NAME: &str = ".cashpilot-files.jsonl";
/// Mutation lock file in the data directory.
pub const MUTATION_LOCK_FILE: &str = ".mutation.lock";
/// Prefix written inside `.cashpilot-directory`.
pub const DIR_MARKER_PREFIX: &str = "cashpilot-data:";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ArtifactEntry {
    root: String,
    path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    id: String,
}

#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "windows_file.rs"]
pub(crate) mod win;
#[cfg(windows)]
pub use win::MutationLock;

#[cfg(any(windows, test))]
fn file_id([volume, low, high]: [u64; 3]) -> String {
    format!("{volume:016x}{high:016x}{low:016x}")
}

pub fn artifact_id(path: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        win::open(
            path,
            windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES,
        )
        .and_then(|f| win::id(&f))
        .map_err(|e| e.to_string())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.is_file() && !m.is_dir() {
            return Err("not a regular file or directory".into());
        }
        Ok(format!("{:x}:{:x}", m.dev(), m.ino()))
    }
}

pub(crate) fn setup_access(path: &Path) -> Result<(), String> {
    verify_no_links(path)?;
    #[cfg(windows)]
    win::open(
        path,
        windows_sys::Win32::Storage::FileSystem::READ_CONTROL
            | windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES,
    )
    .and_then(|f| win::trusted(&f, true))
    .map_err(|e| e.to_string())?;
    Ok(())
}
fn protect(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(windows)]
    win::protect(path, mode).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o644))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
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
        #[cfg(windows)]
        if !matches!(comp, std::path::Component::Prefix(_)) {
            artifact_id(&cur)?;
        }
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
    let marker = dir.join(DIR_MARKER_FILE);
    write_atomic(&marker, content.as_bytes(), 0o600)?;
    protect(&marker, 0o600)
}

/// artifacts.go:381 `CheckCreatedDirectory`: verifies `dir` exists without
/// symlinks/junctions and matches its recorded `.cashpilot-directory` marker.
pub fn check_created_directory(dir: &Path) -> Result<(), String> {
    setup_access(dir)?;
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

type Records = BTreeMap<String, Vec<String>>;
static JOURNAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn local(s: &str) -> Result<String, String> {
    let rel = s.replace('\\', "/");
    if rel.contains([':', '\0'])
        || rel
            .split('/')
            .any(|c| matches!(c, "" | "." | "..") || c.ends_with([' ', '.']))
    {
        return Err("unverified journal path".into());
    }
    Ok(rel)
}
fn append(f: &mut File, root: &str, rel: &str, id: &str) -> Result<(), String> {
    let entry = ArtifactEntry {
        root: root.into(),
        path: local(rel)?.replace('/', std::path::MAIN_SEPARATOR_STR),
        id: id.into(),
    };
    let mut bytes = serde_json::to_vec(&entry).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    f.write_all(&bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())
}

fn create(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.append(true).create_new(true).open(path)
}

struct Journal<'a> {
    dir: &'a Path,
    root: String,
    records: Records,
    file: File,
}
impl<'a> Journal<'a> {
    fn open(dir: &'a Path) -> Result<Self, String> {
        verify_no_links(dir)?;
        let path = dir.join(ARTIFACT_LOG_NAME);
        let root = artifact_id(dir)?;
        let (file, records) = match create(&path) {
            Ok(mut f) => {
                let id = artifact_id(&path)?;
                protect(&path, 0o600)?;
                append(&mut f, &root, ARTIFACT_LOG_NAME, &id)?;
                (f, Records::from([(ARTIFACT_LOG_NAME.into(), vec![id])]))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let records = read_artifact_records(dir)?.ok_or("missing file journal")?;
                (
                    OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .map_err(|e| e.to_string())?,
                    records,
                )
            }
            Err(e) => return Err(e.to_string()),
        };
        Ok(Self {
            dir,
            root,
            records,
            file,
        })
    }
    fn record(&mut self, rel: &str, id: &str) -> Result<(), String> {
        if artifact_id(self.dir)? != self.root
            || artifact_id(&self.dir.join(ARTIFACT_LOG_NAME))? != self.records[ARTIFACT_LOG_NAME][0]
        {
            return Err("journal identity changed".into());
        }
        append(&mut self.file, &self.root, rel, id)
    }
    fn verify(&self, rel: &str) -> Result<bool, String> {
        let path = self.dir.join(local(rel)?);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.to_string()),
            Ok(m) if !m.is_file() => return Err(format!("{rel} is not a regular file")),
            _ => {}
        }
        verify_no_links(&path)?;
        let id = artifact_id(&path)?;
        if !self.records.get(rel).is_some_and(|ids| ids.contains(&id)) {
            return Err(format!("unrecorded file: {rel}"));
        }
        Ok(true)
    }
}

pub fn record_artifact(dir: &Path, rel: &str) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    let path = dir.join(local(rel)?);
    verify_no_links(&path)?;
    Journal::open(dir)?.record(rel, &artifact_id(&path)?)
}

pub fn write_journaled_atomic(dir: &Path, rel: &str, data: &[u8], mode: u32) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    let mut j = Journal::open(dir)?;
    if local(rel)?.contains('/') || rel == ARTIFACT_LOG_NAME {
        return Err("invalid destination".into());
    }
    j.verify(rel)?;

    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let tmp = format!(".{rel}.{}.tmp", hex::encode(bytes));
    let path = dir.join(&tmp);
    j.record(&tmp, "")?;
    let mut f = create(&path).map_err(|e| e.to_string())?;
    let id = artifact_id(&path)?;
    let result = (|| {
        j.record(&tmp, &id)?;
        protect(&path, mode)?;
        f.write_all(data)
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        drop(f);
        j.record(rel, &id)?;
        for attempt in 0..5 {
            j.verify(rel)?;
            match std::fs::rename(&path, dir.join(rel)) {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 4 => return Err(e.to_string()),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        unreachable!()
    })();
    if result.is_err() {
        let _ = remove_recorded(dir, &tmp, &[id]);
    }
    result
}

pub(crate) fn open_log(path: &Path) -> Result<File, String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    let dir = path.parent().ok_or("log directory")?;
    let rel = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("log name")?;
    let mut j = Journal::open(dir)?;
    if j.verify(rel)? {
        return OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|e| e.to_string());
    }
    j.record(rel, "")?;
    let file = create(path).map_err(|e| e.to_string())?;
    j.record(rel, &artifact_id(path)?)?;
    protect(path, 0o644)?;
    Ok(file)
}

pub fn read_artifact_records(dir: &Path) -> Result<Option<Records>, String> {
    use std::io::{BufRead, BufReader};
    let log = dir.join(ARTIFACT_LOG_NAME);
    match std::fs::symlink_metadata(&log) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(m) if !m.is_file() => return Err("invalid journal".into()),
        _ => {}
    }
    verify_no_links(&log)?;
    let root = artifact_id(dir)?;
    let id = artifact_id(&log)?;
    let f = File::open(&log).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    win::trusted(&f, false).map_err(|e| e.to_string())?;
    let mut records = Records::new();
    for (i, line) in BufReader::new(f).lines().enumerate() {
        let entry: ArtifactEntry =
            serde_json::from_str(&line.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if entry.root != root || (i == 0 && (entry.path != ARTIFACT_LOG_NAME || entry.id != id)) {
            return Err("file journal identity does not match".into());
        }
        let rel = local(&entry.path)?;
        if !entry.id.is_empty() {
            records.entry(rel).or_default().push(entry.id)
        }
    }
    if records.is_empty() {
        return Err("empty journal".into());
    }
    Ok(Some(records))
}

pub(crate) fn remove_journaled(dir: &Path, rel: &str) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    let records = read_artifact_records(dir)?.unwrap_or_default();
    remove_recorded(
        dir,
        rel,
        records.get(rel).map(Vec::as_slice).unwrap_or_default(),
    )
    .map(|_| ())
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
    let rel_str = local(&rel.to_string_lossy())?;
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
    let full = dir.join(local(rel)?);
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
    verify_no_links(&full)?;
    #[cfg(windows)]
    {
        win::delete(&full, recorded_ids).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        let cur = artifact_id(&full)?;
        if !recorded_ids.contains(&cur) {
            return Err(format!(
                "{} is not the recorded file and was left in place",
                full.display()
            ));
        }
        if full.is_dir() {
            std::fs::remove_dir(&full)
                .map_err(|e| format!("remove dir {}: {e}", full.display()))?;
        } else {
            std::fs::remove_file(&full).map_err(|e| format!("remove {}: {e}", full.display()))?;
        }
    }
    Ok(true)
}

/// Clean up all tracked artifacts except `desired.json`, `.cashpilot-files.jsonl`,
/// and (when `unverified_capture` is true) anything under `proof/`.
pub fn cleanup_artifacts(dir: &Path, unverified_capture: bool) -> (Vec<String>, Vec<String>) {
    let root = artifact_id(dir);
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
    let exe = std::env::current_exe().ok();
    for (rel, ids) in records.iter().rev() {
        let path = dir.join(rel);
        if exe.as_ref().is_some_and(|x| {
            x.to_string_lossy()
                .eq_ignore_ascii_case(&path.to_string_lossy())
        }) {
            continue;
        }
        if root.is_err() || artifact_id(dir) != root {
            errors.push("directory changed".into());
            break;
        }
        if path.is_dir() && std::fs::read_dir(&path).is_ok_and(|mut it| it.next().is_some()) {
            continue;
        }
        if rel == PLAN_FILE || rel == ARTIFACT_LOG_NAME || rel == DIR_MARKER_FILE {
            continue;
        }
        if unverified_capture && (rel == "proof" || rel.starts_with("proof/")) {
            continue;
        }
        // Another file took the recorded one's place. It is not ours to delete,
        // and `unknown_data` lists it (remove.go:290).
        if artifact_id(&path).is_ok_and(|id| !ids.contains(&id)) {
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
    if removed_plan {
        remove_recorded(dir, ARTIFACT_LOG_NAME, &records[ARTIFACT_LOG_NAME][..1])?;
    }
    Ok(removed_plan)
}

/// artifacts.go:355 `RotateJournaledLog`: rotates `dir/rel` to `dir/rel.1`
/// only after verifying its journaled identity and recording the rotated copy.
pub fn rotate_journaled_log(dir: &Path, rel: &str) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    let mut j = Journal::open(dir)?;
    if !j.verify(rel)? {
        return Err("missing log".into());
    }
    let old = format!("{rel}.1");
    j.verify(&old)?;
    j.record(&old, &artifact_id(&dir.join(rel))?)?;
    std::fs::rename(dir.join(rel), dir.join(old)).map_err(|e| e.to_string())
}

type Listing = std::io::Result<Vec<std::io::Result<PathBuf>>>;

/// remove.go:317 `unknownData`: lists unrecognized files left on disk in `dir`,
/// and every folder it could not list to the end.
pub fn unknown_data(dir: &Path) -> Vec<String> {
    unknown_data_in(dir, &|d| {
        Ok(std::fs::read_dir(d)?
            .map(|entry| entry.map(|e| e.path()))
            .collect())
    })
}

fn unknown_data_in(dir: &Path, list: &dyn Fn(&Path) -> Listing) -> Vec<String> {
    let mut out = Vec::new();
    let exe = std::env::current_exe().ok();
    fn walk(
        dir: &Path,
        exe: Option<&Path>,
        list: &dyn Fn(&Path) -> Listing,
        out: &mut Vec<String>,
    ) {
        let mut failed = |e: std::io::Error| {
            // Only a folder that is gone has nothing left in it.
            if e.kind() != std::io::ErrorKind::NotFound {
                out.push(format!("could not list {}: {e}", dir.display()));
            }
        };
        let mut paths = Vec::new();
        match list(dir) {
            Err(e) => failed(e),
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(p) => paths.push(p),
                        Err(e) => failed(e),
                    }
                }
            }
        }
        for p in paths {
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && matches!(name, DIR_MARKER_FILE | MUTATION_LOCK_FILE)
            {
                continue;
            }
            if exe.is_some_and(|e| e == p) {
                continue;
            }
            if p.is_dir() && !p.is_symlink() {
                walk(&p, exe, list, out);
            } else {
                out.push(format!("{} (left on disk)", p.display()));
            }
        }
    }
    walk(dir, exe.as_deref(), list, &mut out);
    out.sort();
    out
}

/// Guarded mutation lock (`mutation_*.go`), preventing concurrent `--vm-setup` and `--vm-remove`.
#[cfg(unix)]
pub struct MutationLock {
    file: File,
}

#[cfg(unix)]
impl Drop for MutationLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquire the exclusive mutation lock for `dir`, respecting `ctx` cancellation.
pub fn lock_mutation(ctx: &Ctx, dir: &Path) -> Result<MutationLock, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create lock dir: {e}"))?;
    #[cfg(windows)]
    {
        win::lock(ctx)
    }
    #[cfg(unix)]
    {
        let lock_path = std::env::temp_dir().join("CashPilotVM-Mutation.lock");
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
}
#[test]
fn unlisted_folders_are_reported() {
    use std::io::{Error, ErrorKind};
    let root = Path::new("root");
    let left = unknown_data_in(root, &|d| {
        if d == root {
            return Ok(vec![
                Ok(root.join("stray")),
                Err(Error::other("entry unread")),
            ]);
        }
        panic!("listed {}", d.display())
    });
    assert_eq!(
        left,
        [
            "could not list root: entry unread",
            &format!("{} (left on disk)", root.join("stray").display())
        ]
    );
    let dir = tempfile::tempdir().unwrap();
    let (locked, gone) = (dir.path().join("locked"), dir.path().join("gone"));
    std::fs::create_dir(&locked).unwrap();
    std::fs::create_dir(&gone).unwrap();
    std::fs::write(dir.path().join("stray"), "").unwrap();
    let left = unknown_data_in(dir.path(), &|d| {
        if d == locked {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if d == gone {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(vec![
            Ok(locked.clone()),
            Ok(gone.clone()),
            Ok(dir.path().join("stray")),
        ])
    });
    assert_eq!(
        left,
        [
            format!("{} (left on disk)", dir.path().join("stray").display()),
            format!(
                "could not list {}: {}",
                locked.display(),
                Error::from(ErrorKind::PermissionDenied)
            )
        ]
    );
}
#[test]
fn a_replaced_file_is_left_without_blocking_removal() {
    let dir = tempfile::tempdir().unwrap();
    let rel = "trace.etl";
    let path = dir.path().join(rel);
    std::fs::write(&path, "ours").unwrap();
    record_artifact(dir.path(), rel).unwrap();
    std::fs::write(dir.path().join("new"), "other").unwrap();
    std::fs::rename(dir.path().join("new"), &path).unwrap();
    assert_eq!(cleanup_artifacts(dir.path(), false), (vec![], vec![]));
    assert!(path.exists());
    assert!(
        unknown_data(dir.path())
            .iter()
            .any(|l| l.contains(rel) && l.ends_with("(left on disk)"))
    );
}
#[test]
fn b2_ntfs_file_id_order() {
    assert_eq!(
        file_id([1, 0x22, 0x33]),
        "000000000000000100000000000000330000000000000022"
    );
}
