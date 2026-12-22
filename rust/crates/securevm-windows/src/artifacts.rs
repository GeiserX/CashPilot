//! Artifact file-identity journal, directory verification, and mutation lock
//! (`internal/winvm/artifacts.go`, `internal/winvm/mutation_*.go`).

use crate::types::{PLAN_FILE, PREFS_FILE, PortAcl, read_capped};
use cashpilot_securevm_core::Ctx;
#[cfg(unix)]
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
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
/// The longest a journal gets before the next write replaces it by a shorter one.
const JOURNAL_LIMIT: u64 = 256 << 10;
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
        let m = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.is_file() && !m.is_dir() {
            return Err("not a regular file or directory".into());
        }
        Ok(unix_id(&m))
    }
}

/// The identity of the open file itself, wherever its path now points.
pub(crate) fn handle_id(f: &File) -> std::io::Result<String> {
    #[cfg(windows)]
    {
        win::id(f)
    }
    #[cfg(unix)]
    {
        f.metadata().map(|m| unix_id(&m))
    }
}
#[cfg(unix)]
fn unix_id(m: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{:x}:{:x}", m.dev(), m.ino())
}

/// Opens the regular file at `path` for reading, and also for appending with
/// `append`. A link is refused. On Windows the open file must belong to SYSTEM
/// or Administrators. Callers take the identity and the content from this handle.
pub(crate) fn open_file(path: &Path, append: bool) -> std::io::Result<File> {
    let irregular = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        )
    };
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(irregular());
    }
    #[cfg(unix)]
    {
        let f = OpenOptions::new().read(true).append(append).open(path)?;
        if handle_id(&f)? != unix_id(&meta) {
            return Err(irregular());
        }
        Ok(f)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
        let access = GENERIC_READ | if append { FILE_APPEND_DATA } else { 0 };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let f = win::open_shared(path, access, share)?;
        if !f.metadata()?.is_file() {
            return Err(irregular());
        }
        win::trusted(&f, false)?;
        Ok(f)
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
/// Lets the files that this process and its scripts create pass
/// [`setup_access`], whoever the account's own settings would make the owner.
pub fn own_as_administrators() -> Result<(), String> {
    #[cfg(windows)]
    win::own_as_administrators()
        .map_err(|e| format!("could not set the owner of new files: {e}"))?;
    Ok(())
}
/// A temporary folder whose new files have the owner that the roles require.
#[cfg(test)]
pub(crate) fn test_dir() -> tempfile::TempDir {
    own_as_administrators().unwrap();
    tempfile::tempdir().unwrap()
}
/// Who may use a file of this mode. SYSTEM and Administrators always may. Every
/// user may read a 0644 file. Only `user` may also read and write a 0666 one.
#[cfg(any(windows, test))]
fn dacl(mode: u32, user: Option<&str>) -> String {
    let more = match (mode, user) {
        (0o666, Some(sid)) => format!("(A;;FRFW;;;{sid})"),
        (0o644, _) => "(A;;FR;;;BU)".into(),
        _ => String::new(),
    };
    format!("D:P(A;;FA;;;SY)(A;;FA;;;BA){more}")
}
fn protect(path: &Path, mode: u32, user: Option<&str>) -> Result<(), String> {
    #[cfg(windows)]
    win::protect(path, &dacl(mode, user)).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        let _ = user;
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
fn line(root: &str, rel: &str, id: &str) -> Result<Vec<u8>, String> {
    let entry = ArtifactEntry {
        root: root.into(),
        path: local(rel)?.replace('/', std::path::MAIN_SEPARATOR_STR),
        id: id.into(),
    };
    let mut bytes = serde_json::to_vec(&entry).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn append(f: &mut File, root: &str, rel: &str, id: &str) -> Result<(), String> {
    f.write_all(&line(root, rel, id)?)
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

/// Opens the journal for appending. A write waits while another process puts a
/// shorter journal in its place.
fn open_journal(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    for _ in 0..100 {
        match open_file(path, true) {
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
    open_file(path, true)
}
#[cfg(windows)]
const SHARING_VIOLATION: i32 = windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32;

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
                let id = handle_id(&f).map_err(|e| e.to_string())?;
                protect(&path, 0o600, None)?;
                append(&mut f, &root, ARTIFACT_LOG_NAME, &id)?;
                (f, Records::from([(ARTIFACT_LOG_NAME.into(), vec![id])]))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let f = open_journal(&path).map_err(|e| e.to_string())?;
                let records = read_records(&f, &root)?;
                (f, records)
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
    write_journaled(dir, rel, data, mode, None)
}

/// Writes the preferences that only the account `user` may change.
pub(crate) fn write_prefs(dir: &Path, data: &[u8], user: &str) -> Result<(), String> {
    write_journaled(dir, PREFS_FILE, data, 0o666, Some(user))
}

/// Gives existing preferences the access that [`write_prefs`] gives new ones.
pub(crate) fn protect_prefs(dir: &Path, user: &str) -> Result<(), String> {
    let path = dir.join(PREFS_FILE);
    open_file(&path, false).map_err(|e| e.to_string())?;
    protect(&path, 0o666, Some(user))
}

/// Leaves a file that a script wrote to SYSTEM and Administrators only.
pub(crate) fn protect_private(path: &Path) -> Result<(), String> {
    protect(path, 0o600, None)
}

fn write_journaled(
    dir: &Path,
    rel: &str,
    data: &[u8],
    mode: u32,
    user: Option<&str>,
) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    if journal_len(dir) > JOURNAL_LIMIT {
        // The write does not need it, and the next one tries again.
        let _ = compact(dir, &[]);
    }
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
    let id = handle_id(&f).map_err(|e| e.to_string())?;
    let result = (|| {
        j.record(&tmp, &id)?;
        protect(&path, mode, user)?;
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
        let f = open_file(path, true).map_err(|e| e.to_string())?;
        let id = handle_id(&f).map_err(|e| e.to_string())?;
        if !j.records.get(rel).is_some_and(|ids| ids.contains(&id)) {
            return Err(format!("unrecorded file: {rel}"));
        }
        return Ok(f);
    }
    j.record(rel, "")?;
    let file = create(path).map_err(|e| e.to_string())?;
    j.record(rel, &handle_id(&file).map_err(|e| e.to_string())?)?;
    protect(path, 0o644, None)?;
    Ok(file)
}

pub fn read_artifact_records(dir: &Path) -> Result<Option<Records>, String> {
    let log = dir.join(ARTIFACT_LOG_NAME);
    match std::fs::symlink_metadata(&log) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(m) if !m.is_file() => return Err("invalid journal".into()),
        _ => {}
    }
    verify_no_links(&log)?;
    let f = open_file(&log, false).map_err(|e| e.to_string())?;
    read_records(&f, &artifact_id(dir)?).map(Some)
}

/// Reads the journal from its open file, whose own identity its first line names.
fn read_records(f: &File, root: &str) -> Result<Records, String> {
    let records = read_records_of(&read_entries(f, root)?);
    if records.is_empty() {
        return Err("empty journal".into());
    }
    Ok(records)
}
fn read_records_of(entries: &[(String, String)]) -> Records {
    let mut records = Records::new();
    for (rel, id) in entries {
        records.entry(rel.clone()).or_default().push(id.clone())
    }
    records
}

/// The identities in the journal, oldest first.
fn read_entries(f: &File, root: &str) -> Result<Vec<(String, String)>, String> {
    use std::io::{BufRead, BufReader};
    let id = handle_id(f).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for (i, line) in BufReader::new(f).lines().enumerate() {
        let entry: ArtifactEntry =
            serde_json::from_str(&line.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if entry.root != root || (i == 0 && (entry.path != ARTIFACT_LOG_NAME || entry.id != id)) {
            return Err("file journal identity does not match".into());
        }
        let rel = local(&entry.path)?;
        if !entry.id.is_empty() {
            entries.push((rel, entry.id))
        }
    }
    Ok(entries)
}

/// The identities recorded for the objects of `kind` that `owner` made outside the
/// folder, oldest first. The script that makes an object records it at once, so it
/// is here even when nothing that came later was saved.
pub(crate) fn made(dir: &Path, owner: &str, kind: &str) -> Result<Vec<String>, String> {
    if owner.is_empty() {
        return Ok(Vec::new());
    }
    let mut records = read_artifact_records(dir)?.unwrap_or_default();
    Ok(records
        .remove(&format!("{MADE}{owner}/{kind}"))
        .unwrap_or_default())
}
const MADE: &str = "made/";

/// Every port ACL row that `owner` made, as Hyper-V returned it.
pub(crate) fn made_acls(dir: &Path, owner: &str) -> Result<Vec<PortAcl>, String> {
    parse_acls(&made(dir, owner, "acl")?)
}
pub(crate) fn parse_acls(records: &[String]) -> Result<Vec<PortAcl>, String> {
    let mut rows = Vec::new();
    for record in records {
        let part: Vec<PortAcl> = serde_json::from_str(record).map_err(|e| e.to_string())?;
        rows.extend(part);
    }
    Ok(rows)
}

fn journal_len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join(ARTIFACT_LOG_NAME)).map_or(0, |m| m.len())
}

/// Shortens a journal that has become long, also by the records `settled`: those of
/// objects that are gone, or that a saved plan or state names as well.
pub(crate) fn settle(dir: &Path, settled: &[String]) -> Result<(), String> {
    let _g = JOURNAL.lock().map_err(|_| "journal poisoned")?;
    if journal_len(dir) <= JOURNAL_LIMIT / 2 {
        return Ok(());
    }
    compact(dir, settled)
}

/// Puts a journal in place of the current one that leaves out the identities no
/// file has any more, and `settled`. The caller holds [`JOURNAL`].
///
/// No other process can write to the journal meanwhile. A program that moves a file
/// records its identity under the new name first, and a file that exists under any
/// recorded name keeps its identity under all of them.
fn compact(dir: &Path, settled: &[String]) -> Result<(), String> {
    let path = dir.join(ARTIFACT_LOG_NAME);
    verify_no_links(&path)?;
    #[cfg(unix)]
    let file = open_file(&path, true).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let file = {
        use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
        let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
        win::open_shared(&path, GENERIC_READ | FILE_APPEND_DATA, share)
            .and_then(|f| win::trusted(&f, false).map(|_| f))
            .map_err(|e| e.to_string())?
    };
    let root = artifact_id(dir)?;
    let entries = read_entries(&file, &root)?;
    if entries.is_empty() {
        return Err("empty journal".into());
    }
    let mut old = Journal {
        dir,
        records: read_records_of(&entries),
        root,
        file,
    };
    let mut live = BTreeSet::new();
    let mut unread = BTreeSet::new();
    // Twice, so that a file that moves meanwhile is seen under one of its names.
    for _ in 0..2 {
        for rel in old.records.keys().filter(|r| !r.starts_with(MADE)) {
            match std::fs::symlink_metadata(dir.join(rel)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => continue,
                _ => {}
            }
            match artifact_id(&dir.join(rel)) {
                Ok(id) => drop(live.insert(id)),
                Err(_) => drop(unread.insert(rel.clone())),
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut text = Vec::new();
    for (rel, id) in &entries[1..] {
        let keep = if rel.starts_with(MADE) {
            !settled.contains(id)
        } else {
            live.contains(id) || unread.contains(rel)
        };
        if keep && seen.insert((rel, id)) {
            text.extend(line(&old.root, rel, id)?);
        }
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let tmp = format!(".journal.{}.tmp", hex::encode(bytes));
    old.record(&tmp, "")?;
    let mut f = create(&dir.join(&tmp)).map_err(|e| e.to_string())?;
    let id = handle_id(&f).map_err(|e| e.to_string())?;
    let result = (|| {
        old.record(&tmp, &id)?;
        protect(&dir.join(&tmp), 0o600, None)?;
        let first = line(&old.root, ARTIFACT_LOG_NAME, &id)?;
        f.write_all(&first)
            .and_then(|_| f.write_all(&text))
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(dir.join(&tmp), &path).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = remove_recorded(dir, &tmp, &[id]);
    }
    result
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
    check_journaled_id(dir, path, &artifact_id(path)?)
}

/// The same for the file that the caller holds open, whose identity is `id`.
pub(crate) fn check_journaled_id(dir: &Path, path: &Path, id: &str) -> Result<(), String> {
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
    if !ids.iter().any(|x| x == id) {
        return Err(format!(
            "{} changed after it was recorded in the artifact journal",
            path.display()
        ));
    }
    Ok(())
}

/// Reads the recorded file `path` of `dir`, of at most `max` bytes. It is opened
/// once, so the file that is checked is the file that is read.
pub(crate) fn read_journaled(dir: &Path, path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let f = open_file(path, false).map_err(|e| e.to_string())?;
    let id = handle_id(&f).map_err(|e| e.to_string())?;
    check_journaled_id(dir, path, &id)?;
    crate::types::read_open(&f, max).map_err(|e| e.to_string())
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

/// Deletes the scripts that host calls staged in `dir` after its journal held
/// `before`.
pub(crate) fn drop_new_scripts(dir: &Path, before: &Records) {
    let Ok(_g) = JOURNAL.lock() else { return };
    let Ok(Some(now)) = read_artifact_records(dir) else {
        return;
    };
    for (rel, ids) in &now {
        let old = before.get(rel).map(Vec::as_slice).unwrap_or_default();
        let new: Vec<_> = ids.iter().filter(|i| !old.contains(i)).cloned().collect();
        let staged = rel.starts_with("cashpilot-") && rel.ends_with(".ps1") && !rel.contains('/');
        if staged && !new.is_empty() {
            let _ = remove_recorded(dir, rel, &new);
        }
    }
}

/// The file identity of the program that runs this code. Its path can be spelled
/// in several ways, and Windows cannot delete it while it runs.
fn running_program() -> Result<String, String> {
    std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())
        .and_then(|exe| artifact_id(&exe))
}

/// Clean up all tracked artifacts except `desired.json`, `.cashpilot-files.jsonl`,
/// and (when `unverified_capture` is true) anything under `proof/`. The running
/// program stays too: whoever started it deletes it after it exits.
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
    let running = match running_program() {
        Ok(id) => id,
        Err(e) => {
            errors.push(format!("could not identify the running program: {e}"));
            return (removed, errors);
        }
    };
    for (rel, ids) in records.iter().rev() {
        let path = dir.join(rel);
        let live = artifact_id(&path);
        if live.as_ref() == Ok(&running) {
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
        if live.is_ok_and(|id| !ids.contains(&id)) {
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

fn is_vm_folder(name: &str) -> bool {
    name.strip_prefix("vm-")
        .is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Deletes the VM folders of `owner` in the data folder `dir` that hold no file
/// any more, each with its record, and says whether none of them stays. Only the
/// plan names the owner, so this comes before the plan goes. A removal that
/// stopped between the record and the folder leaves an empty folder without a
/// record, which goes too. Any other folder is not touched.
pub(crate) fn remove_vm_folders(dir: &Path, owner: &str) -> Result<(Vec<String>, bool), String> {
    /// Deletes what holds no file under `folder`. False when something stays.
    fn clear(folder: &Path, record: Option<&str>) -> std::io::Result<bool> {
        let mut empty = true;
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if clear(&entry.path(), None)? {
                    std::fs::remove_dir(entry.path())?;
                } else {
                    empty = false;
                }
            } else if record.is_none_or(|r| entry.file_name() != r) {
                empty = false;
            }
        }
        Ok(empty)
    }
    let (mut removed, mut all) = (Vec::new(), true);
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| is_vm_folder(n)) else {
            continue;
        };
        let why = |e: std::io::Error| format!("{}: {e}", path.display());
        if !entry.file_type().map_err(why)?.is_dir() {
            continue;
        }
        let id = artifact_id(&path)?;
        if is_own_folder(dir, &path, owner) {
            if !clear(&path, Some(DIR_MARKER_FILE)).map_err(why)? {
                all = false;
                continue;
            }
            let record = artifact_id(&path.join(DIR_MARKER_FILE))?;
            remove_recorded(dir, &format!("{name}/{DIR_MARKER_FILE}"), &[record])?;
        } else if std::fs::read_dir(&path).map_err(why)?.next().is_some() {
            continue;
        }
        remove_recorded(dir, name, &[id])?;
        removed.push(name.to_owned());
    }
    Ok((removed, all))
}

/// Whether `path`, still on disk in the data folder `dir`, is only a folder this
/// install keeps its files in, or the record in it: `guard`, or a VM folder of
/// `owner`. The record names the identity of its folder, so a folder that came
/// from elsewhere is never one of them. What such a folder holds is not judged.
pub(crate) fn is_own_folder(dir: &Path, path: &Path, owner: &str) -> bool {
    let record = path.file_name().is_some_and(|n| n == DIR_MARKER_FILE);
    let folder = if record { path.parent() } else { Some(path) };
    let Some(folder) = folder else { return false };
    let name = folder.strip_prefix(dir).ok().and_then(Path::to_str);
    let prefix = match name {
        Some("") => DIR_MARKER_PREFIX.to_owned(),
        Some("guard") => "cashpilot-guard:".to_owned(),
        Some(n) if is_vm_folder(n) && !owner.is_empty() => format!("{owner}:"),
        _ => return false,
    };
    artifact_id(folder).is_ok_and(|id| {
        read_capped(&folder.join(DIR_MARKER_FILE), 200)
            .is_ok_and(|raw| raw == format!("{prefix}{id}").as_bytes())
    })
}

/// How [`unknown_data`] marks a path that is still there.
pub(crate) const LEFT_ON_DISK: &str = " (left on disk)";
type Listing = std::io::Result<Vec<std::io::Result<PathBuf>>>;

/// remove.go:317 `unknownData`: lists every file and folder left on disk in
/// `dir`, and every folder it could not list to the end.
pub fn unknown_data(dir: &Path) -> Vec<String> {
    unknown_data_in(dir, &|d| {
        Ok(std::fs::read_dir(d)?
            .map(|entry| entry.map(|e| e.path()))
            .collect())
    })
}

fn unknown_data_in(dir: &Path, list: &dyn Fn(&Path) -> Listing) -> Vec<String> {
    let mut out = Vec::new();
    let running = running_program().ok();
    /// False when the folder is gone, so nothing is left of it.
    fn walk(
        dir: &Path,
        running: Option<&String>,
        list: &dyn Fn(&Path) -> Listing,
        out: &mut Vec<String>,
    ) -> bool {
        let entries = match list(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(e) => vec![Err(e)],
            Ok(entries) => entries,
        };
        for entry in entries {
            let p = match entry {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    out.push(format!("could not list {}: {e}", dir.display()));
                    continue;
                }
            };
            if running.is_some() && artifact_id(&p).ok().as_ref() == running {
                continue;
            }
            let folder = p.is_dir() && !p.is_symlink();
            if !folder || walk(&p, running, list, out) {
                out.push(format!("{}{LEFT_ON_DISK}", p.display()));
            }
        }
        true
    }
    walk(dir, running.as_ref(), list, &mut out);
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
/// It never creates `dir`: only setup's own checks may accept a folder there.
pub fn lock_mutation(ctx: &Ctx, _dir: &Path) -> Result<MutationLock, String> {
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
    let dir = test_dir();
    let (locked, gone) = (dir.path().join("locked"), dir.path().join("gone"));
    std::fs::create_dir(&locked).unwrap();
    std::fs::create_dir(&gone).unwrap();
    std::fs::write(dir.path().join("stray"), "").unwrap();
    std::fs::write(dir.path().join(DIR_MARKER_FILE), "").unwrap();
    let left = unknown_data(dir.path());
    for name in ["locked", "gone", "stray", DIR_MARKER_FILE] {
        let want = format!("{} (left on disk)", dir.path().join(name).display());
        assert!(left.contains(&want), "{left:?}");
    }
    assert_eq!(left.len(), 4);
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
            format!("{} (left on disk)", locked.display()),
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
    let dir = test_dir();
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
/// A real program under `guard/` cleans up the folder it runs from.
#[test]
fn removal_leaves_the_running_program_to_its_starter() {
    const DIR: &str = "CPD_TEST_CLEAN_FROM";
    if let Some(dir) = std::env::var_os(DIR) {
        let dir = Path::new(&dir);
        assert_eq!(
            cleanup_artifacts(dir, false),
            (vec!["old.log".to_owned()], vec![])
        );
        assert_eq!(finish_artifact_removal(dir), Ok(true));
        let guard = format!("{} (left on disk)", dir.join("guard").display());
        assert_eq!(unknown_data(dir), [guard]);
        return;
    }
    let name = format!(".remove-exe.{}.exe", "0".repeat(32));
    for separator in ['\\', '/'] {
        let dir = test_dir();
        let guard = dir.path().join("guard");
        std::fs::create_dir(&guard).unwrap();
        let copy = guard.join(&name);
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        for file in ["old.log", PLAN_FILE] {
            std::fs::write(dir.path().join(file), "{}").unwrap();
            record_artifact(dir.path(), file).unwrap();
        }
        let line = serde_json::to_string(&ArtifactEntry {
            root: artifact_id(dir.path()).unwrap(),
            path: format!("guard{separator}{name}"),
            id: artifact_id(&copy).unwrap(),
        })
        .unwrap();
        let mut journal = OpenOptions::new()
            .append(true)
            .open(dir.path().join(ARTIFACT_LOG_NAME))
            .unwrap();
        writeln!(journal, "{line}").unwrap();
        drop(journal);
        // Started by another spelling of the same path.
        let out = std::process::Command::new(guard.join(".").join(&name))
            .args([
                "--exact",
                "artifacts::removal_leaves_the_running_program_to_its_starter",
            ])
            .env(DIR, dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "{separator}: {text}"
        );
        assert!(copy.exists(), "{separator}");
    }
}
#[test]
fn only_the_setup_user_may_change_the_preferences() {
    let sid = "S-1-5-21-1-2-3-1001";
    let admins = "D:P(A;;FA;;;SY)(A;;FA;;;BA)";
    assert_eq!(dacl(0o600, Some(sid)), admins);
    assert_eq!(dacl(0o644, None), format!("{admins}(A;;FR;;;BU)"));
    assert_eq!(dacl(0o666, Some(sid)), format!("{admins}(A;;FRFW;;;{sid})"));
    assert_eq!(dacl(0o666, None), admins);
}
#[cfg(unix)]
#[test]
fn a_link_or_folder_is_not_opened() {
    let dir = test_dir();
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("ours"), "ours").unwrap();
    std::os::unix::fs::symlink(at("ours"), at("link")).unwrap();
    for append in [false, true] {
        assert!(open_file(&at("link"), append).is_err());
        assert!(open_file(dir.path(), append).is_err());
    }
    let missing = open_file(&at("none"), false).unwrap_err();
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
}
#[cfg(unix)]
#[test]
fn a_journaled_file_is_checked_by_its_handle() {
    use std::io::{Read, Seek};
    let dir = test_dir();
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("ours"), "ours").unwrap();
    std::fs::write(at("other"), "other").unwrap();
    record_artifact(dir.path(), "ours").unwrap();
    let other = handle_id(&open_file(&at("other"), false).unwrap()).unwrap();
    assert!(check_journaled_id(dir.path(), &at("ours"), &other).is_err());
    // The open file stays the recorded one, whatever takes its path.
    let mut f = open_file(&at("ours"), true).unwrap();
    std::fs::rename(at("other"), at("ours")).unwrap();
    assert!(check_journaled_file(dir.path(), &at("ours")).is_err());
    check_journaled_id(dir.path(), &at("ours"), &handle_id(&f).unwrap()).unwrap();
    f.write_all(b"+").unwrap();
    let mut text = String::new();
    f.rewind().unwrap();
    f.read_to_string(&mut text).unwrap();
    assert_eq!(text, "ours+");
    assert_eq!(std::fs::read(at("ours")).unwrap(), b"other");
}
#[test]
fn the_mutation_lock_creates_no_folder() {
    let dir = test_dir();
    let missing = dir.path().join("missing");
    drop(lock_mutation(&Ctx::background(), &missing).unwrap());
    assert!(!missing.exists());
}
#[test]
fn b2_ntfs_file_id_order() {
    assert_eq!(
        file_id([1, 0x22, 0x33]),
        "000000000000000100000000000000330000000000000022"
    );
}

#[test]
fn only_our_vm_folders_without_files_are_removed() {
    let root = test_dir();
    let d = root.path();
    let owner = "0a".repeat(16);
    let vm = |n: &str, owner: Option<&str>| {
        let path = d.join(format!("vm-{}", n.repeat(16)));
        std::fs::create_dir(&path).unwrap();
        if let Some(owner) = owner {
            let id = artifact_id(&path).unwrap();
            std::fs::write(path.join(DIR_MARKER_FILE), format!("{owner}:{id}")).unwrap();
        }
        path
    };
    let empty = vm("01", Some(&owner));
    let nested = vm("02", Some(&owner));
    std::fs::create_dir_all(nested.join("Snapshots/x")).unwrap();
    // What a removal that stopped halfway leaves.
    let bare = vm("03", None);
    let foreign = vm("04", Some("another"));
    let unknown = vm("05", None);
    std::fs::write(unknown.join("photo"), "").unwrap();
    let notes = d.join("vm-notes");
    std::fs::create_dir(&notes).unwrap();
    let (mut gone, all) = remove_vm_folders(d, &owner).unwrap();
    gone.sort();
    assert_eq!((gone.len(), all), (3, true), "{gone:?}");
    assert!(![empty, nested, bare].iter().any(|p| p.exists()));
    assert!(foreign.join(DIR_MARKER_FILE).exists() && unknown.join("photo").exists());
    assert!(notes.exists());
    // One with a file keeps its record, so the next removal still knows it.
    let used = vm("06", Some(&owner));
    std::fs::create_dir(used.join("sub")).unwrap();
    std::fs::write(used.join("sub/disk"), "").unwrap();
    assert_eq!(remove_vm_folders(d, &owner).unwrap(), (vec![], false));
    assert!(is_own_folder(d, &used, &owner) && used.join("sub/disk").exists());
    std::fs::remove_file(used.join("sub/disk")).unwrap();
    assert!(remove_vm_folders(d, &owner).unwrap().1 && !used.exists());
}

/// The journal stays short, whatever is written. It keeps the identity of each file
/// that exists, also one that is about to get another name, and of each object. An
/// object goes from it only when somebody says that it is saved elsewhere.
#[test]
fn a_long_journal_is_shortened_without_losing_an_identity() {
    let dir = test_dir();
    let root = dir.path();
    write_journaled_atomic(root, PLAN_FILE, b"{}", 0o600).unwrap();
    std::fs::write(root.join("staged"), "exe").unwrap();
    std::fs::write(root.join("other"), "x").unwrap();
    let (mut text, id) = (Vec::new(), artifact_id(root).unwrap());
    let staged = artifact_id(&root.join("staged")).unwrap();
    let owner = "0123456789abcdef0123456789abcdef";
    let acl = format!("made\\{owner}\\acl");
    for (rel, file) in [
        ("staged", &*staged),
        ("final", &staged),
        ("other", "an older file"),
        (&acl, "saved"),
        (&acl, "unsaved"),
        (&format!("made/{owner}/vm"), "vm"),
    ] {
        text.extend(line(&id, rel, file).unwrap());
    }
    let mut log = open_file(&root.join(ARTIFACT_LOG_NAME), true).unwrap();
    log.write_all(&text).unwrap();
    let dead = line(
        &id,
        &format!(".status.json.{}.tmp", "0".repeat(32)),
        &"f".repeat(48),
    );
    let dead = dead.unwrap();
    let full = dead.repeat(JOURNAL_LIMIT as usize / dead.len() + 1);
    log.write_all(&full).unwrap();
    // Nobody replaces a journal that somebody else is writing to.
    drop(log);
    assert!(journal_len(root) > JOURNAL_LIMIT);
    write_journaled_atomic(root, "status.json", b"{}", 0o644).unwrap();
    assert!(journal_len(root) < 4096, "{} bytes", journal_len(root));

    std::fs::rename(root.join("staged"), root.join("final")).unwrap();
    for file in [PLAN_FILE, "status.json", "final"] {
        check_journaled_file(root, &root.join(file)).unwrap();
    }
    assert!(check_journaled_file(root, &root.join("other")).is_err());
    assert_eq!(made(root, owner, "acl").unwrap(), ["saved", "unsaved"]);
    assert_eq!(made(root, owner, "vm").unwrap(), ["vm"]);

    // A short journal is left as it is.
    settle(root, &["saved".into()]).unwrap();
    assert_eq!(made(root, owner, "acl").unwrap().len(), 2);
    let mut log = open_file(&root.join(ARTIFACT_LOG_NAME), true).unwrap();
    log.write_all(&full).unwrap();
    drop(log);
    settle(root, &["saved".into()]).unwrap();
    assert!(journal_len(root) < 4096, "{} bytes", journal_len(root));
    assert_eq!(made(root, owner, "acl").unwrap(), ["unsaved"]);

    let (removed, errors) = cleanup_artifacts(root, false);
    assert_eq!((removed.len(), errors), (2, vec![]), "{removed:?}");
    assert_eq!(finish_artifact_removal(root), Ok(true));
    let left = ["other"].map(|f| format!("{} (left on disk)", root.join(f).display()));
    assert_eq!(unknown_data(root), left);
}

/// A script and this program write to one journal at the same time, while it is
/// replaced by a shorter one. Every record is there, each one whole.
#[cfg(windows)]
#[test]
fn two_writers_and_a_shorter_journal_lose_no_record() {
    let dir = test_dir();
    let root = dir.path();
    write_journaled_atomic(root, "a.json", b"{}", 0o600).unwrap();
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n{}\n{}\n{}",
        include_str!("scripts/directory.ps1"),
        include_str!("scripts/files.ps1"),
        r#"$journal = Open-CPDFileJournal $args[0]
try { New-CPDFile $journal 'part' { param($f) $f.WriteByte(1); throw 'full' } } catch { if ("$_" -cne 'full') { throw } }
if (Test-Path -LiteralPath (Join-Path $args[0] 'part')) { throw 'a part of a file stayed' }
[IO.File]::WriteAllText((Join-Path $args[0] 'ready'), '')
foreach ($i in 1..300) { Write-CPDMade $journal 'x' 'script' "$i" }"#
    );
    let file = root.join("test.ps1");
    std::fs::write(&file, script).unwrap();
    let mut child = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .arg("-File")
        .args([&file, root])
        .env_remove("PSModulePath")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while !root.join("ready").exists() && child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut count = 0;
    while child.try_wait().unwrap().is_none() || count < 300 {
        count += 1;
        let _g = JOURNAL.lock().unwrap();
        let mut j = Journal::open(root).unwrap();
        j.record("made/x/program", &count.to_string()).unwrap();
        drop(j);
        if count % 10 == 0 {
            let _ = compact(root, &[]);
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let all = |n: usize| (1..=n).map(|i| i.to_string()).collect::<Vec<_>>();
    assert_eq!(made(root, "x", "script").unwrap(), all(300));
    assert_eq!(made(root, "x", "program").unwrap(), all(count));
    let before = artifact_id(&root.join(ARTIFACT_LOG_NAME)).unwrap();
    compact(root, &[]).unwrap();
    assert_ne!(artifact_id(&root.join(ARTIFACT_LOG_NAME)).unwrap(), before);
    assert_eq!(made(root, "x", "script").unwrap(), all(300));
    check_journaled_file(root, &root.join("a.json")).unwrap();
}
