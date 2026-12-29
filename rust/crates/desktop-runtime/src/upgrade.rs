//! Reading the Desktop database without changing it or its folder.

use cashpilot_store_desktop::DATABASE_NAME;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// Number of hard links to an open file on Windows (`nNumberOfLinks`), so a backup
/// entry that shares its data with another path is refused as on Unix.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_link_count(file: &fs::File) -> Result<u32, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: a zeroed plain-data struct filled by the call on a handle we own.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(info.nNumberOfLinks)
}

pub(crate) struct ReadOnlyDbGuard {
    conn: Option<Connection>,
    temp_dir: Option<PathBuf>,
}

impl ReadOnlyDbGuard {
    pub(crate) fn connection(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("SQLite connection is open until ReadOnlyDbGuard is dropped")
    }
}

impl Drop for ReadOnlyDbGuard {
    fn drop(&mut self) {
        // Close SQLite before deleting staging files (prevents Windows sharing violations).
        let _ = self.conn.take();
        if let Some(dir) = self.temp_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Open `db_path` read-only without creating `-wal` or `-shm` sidecar files in the live
/// database directory. The check always reads ONE consistent snapshot staged in a new
/// owner-only directory, so a WAL that appears after the check cannot hide a commit:
///
/// 1. While a connection holds the WAL open (its `-shm` exists), SQLite itself takes the
///    snapshot: the live file is opened `mode=ro&readonly_shm=1`, which writes nothing in
///    the live directory, and `VACUUM INTO` copies one read transaction into the staging
///    directory. A checkpoint cannot split it. See [`with_database_in_place`] for the one
///    file that SQLite can create.
/// 2. Otherwise no connection has the WAL open, so the database (and its WAL, if any) is
///    copied, and the copy is accepted only if neither changed, the WAL neither appeared
///    nor vanished, and no `-shm` or hot `-journal` appeared across the whole copy;
///    otherwise the snapshot is retried. Each attempt looks at the WAL afresh.
pub(crate) fn open_db_readonly_without_sidecars(
    db_path: &Path,
) -> Result<ReadOnlyDbGuard, ReadError> {
    const SNAPSHOT_ATTEMPTS: usize = 4;
    let wal_path = beside(db_path, "wal");
    let shm_path = beside(db_path, "shm");
    let journal_path = beside(db_path, "journal");
    let mut last_err = String::new();
    for _ in 0..SNAPSHOT_ATTEMPTS {
        let stage_dir = create_private_staging_dir()?;
        let mut guard = ReadOnlyDbGuard {
            conn: None,
            temp_dir: Some(stage_dir.clone()),
        };
        let staged_db = stage_dir.join(DATABASE_NAME);
        let wal_present = wal_path.exists();
        // Without `-shm` no connection has the database open, so copy the files and
        // prove nothing changed. Opening through SQLite here is not safe: Windows
        // SQLite creates the missing `-shm` in the live directory even read-only.
        let staged = if wal_present && shm_path.exists() {
            snapshot_via_sqlite(db_path, &staged_db)
        } else {
            copy_quiescent_snapshot(
                db_path,
                &wal_path,
                wal_present,
                &shm_path,
                &journal_path,
                &stage_dir,
            )
        };
        match staged {
            Ok(()) => {
                // A copied hot journal is rolled back by the first read, which needs write
                // access to the copy. The live files are not touched.
                let staged_journal = stage_dir.join(format!("{DATABASE_NAME}-journal"));
                let flags = if staged_journal.exists() {
                    OpenFlags::SQLITE_OPEN_READ_WRITE
                } else {
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                };
                let conn = Connection::open_with_flags(&staged_db, flags)
                    .map_err(|e| ReadError::Failed(e.to_string()))?;
                // The first read replays the journal, and that writes to the copy.
                crate::fault::reached("replay", &staged_db)
                    .map_err(|_| no_room_error())
                    .and_then(|()| {
                        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                            r.get::<_, i64>(0)
                        })
                    })
                    .map_err(|e| match is_no_room(&e) {
                        true => ReadError::Scratch(format!("{}: {e}", staged_db.display())),
                        false => ReadError::Failed(format!(
                            "the copy of the database does not open: {e}"
                        )),
                    })?;
                guard.conn = Some(conn);
                return Ok(guard);
            }
            Err(ReadError::Failed(e)) => last_err = e,
            Err(e) => return Err(e),
        }
        drop(guard);
    }
    Err(ReadError::Failed(format!(
        "could not take a consistent read-only snapshot of the database: {last_err}"
    )))
}

/// SQLite could not write. Every question here only reads the live database, so this is about
/// the private copy or SQLite's own temporary files, and says nothing about the database.
pub(crate) fn is_no_room(err: &rusqlite::Error) -> bool {
    use rusqlite::ffi;
    matches!(
        err.sqlite_error().map(|err| err.extended_code),
        Some(
            ffi::SQLITE_FULL
                | ffi::SQLITE_IOERR_WRITE
                | ffi::SQLITE_IOERR_FSYNC
                | ffi::SQLITE_IOERR_TRUNCATE
        )
    )
}

/// What SQLite says when the disk is full, for the point where a test makes it so.
pub(crate) fn no_room_error() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None)
}

/// The file SQLite keeps beside a database.
fn beside(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.file_name().unwrap_or_default().to_os_string();
    name.push(format!("-{suffix}"));
    db_path.with_file_name(name)
}

/// Why a question to a database has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// It can be read, and it is not a database this version knows.
    Unsupported(String),
    /// It cannot be read now.
    Failed(String),
    /// The temporary folder has no place for the private copy. The database may be fine.
    Scratch(String),
}

/// Ask a database a question without changing anything beside it. It is read in place when
/// no recovery is due: `immutable=1` without a WAL, `readonly_shm=1` while `-wal` and `-shm`
/// both exist. What a crash left behind (a `-wal` alone, a hot journal) is recovered in a
/// private copy. The caller has checked that the file is a regular one and not empty.
///
/// The last writer can close between the look at the files and the open. SQLite then finds no
/// `-shm` and gives up, and it has created an empty `-wal` before that, which no option
/// prevents. The empty file holds no data and the next open uses it or removes it. We leave it,
/// because it can also belong to a program that opens the database right now. But the database
/// is fine, so an answer that failed while these files came or went is asked again in a private
/// copy.
pub(crate) fn with_database_in_place<T>(
    db_path: &Path,
    ask: &dyn Fn(&Connection) -> cashpilot_store_desktop::Result<T>,
) -> Result<T, ReadError> {
    let answer = |conn: &Connection| {
        ask(conn).map_err(|e| match e {
            cashpilot_store_desktop::Error::Unsupported(why) => ReadError::Unsupported(why),
            cashpilot_store_desktop::Error::Sqlite(err) if is_no_room(&err) => {
                ReadError::Scratch(err.to_string())
            }
            cashpilot_store_desktop::Error::Sqlite(rusqlite::Error::SqliteFailure(err, why))
                if matches!(
                    err.code,
                    rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt
                ) =>
            {
                ReadError::Unsupported(why.unwrap_or_else(|| err.to_string()))
            }
            e => ReadError::Failed(format!("cannot read {}: {e}", db_path.display())),
        })
    };
    let in_private_copy = || answer(open_db_readonly_without_sidecars(db_path)?.connection());
    let files = || -> Result<_, ReadError> {
        let hot_journal = is_hot_journal(&beside(db_path, "journal")).map_err(ReadError::Failed)?;
        let there = |suffix| beside(db_path, suffix).exists();
        let main = fs::metadata(db_path)
            .and_then(|meta| Ok((meta.len(), meta.modified()?)))
            .ok();
        Ok(((hot_journal, there("wal"), there("shm")), main))
    };
    let before = files()?;
    let in_place = match before.0 {
        (false, false, _) => "mode=ro&immutable=1",
        (false, true, true) => "mode=ro&readonly_shm=1",
        _ => return in_private_copy(),
    };
    crate::fault::reached("in place", db_path).map_err(|e| ReadError::Failed(e.to_string()))?;
    let found = Connection::open_with_flags(
        sqlite_uri(db_path, in_place),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| ReadError::Failed(format!("cannot open {}: {e}", db_path.display())))
    .and_then(|conn| answer(&conn));
    // Nothing locks a database that is read as immutable, so an answer can be old, or mixed
    // from two states, when a writer came meanwhile.
    if files()? != before {
        return in_private_copy();
    }
    found
}

/// Open a database nobody writes, such as the one in a published copy. It creates no file.
pub(crate) fn open_unchanging_database(db_path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        sqlite_uri(db_path, "mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| e.to_string())
}

/// Copy `src` to a new file `dst`, like `fs::copy`, but open `src` without waiting for
/// a writer (`O_NONBLOCK` on Unix) and check on that same handle that it is a regular
/// file, so a FIFO at a database or sidecar path fails at once instead of blocking.
fn copy_regular_nonblocking(src: &Path, dst: &Path) -> Result<(), ReadError> {
    use std::io::{Read, Write};
    let failed = |what: &str, e: std::io::Error| {
        ReadError::Failed(format!("cannot {what} {}: {e}", src.display()))
    };
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut from = opts.open(src).map_err(|e| failed("open", e))?;
    let meta = from.metadata().map_err(|e| failed("stat", e))?;
    if !meta.is_file() {
        return Err(ReadError::Failed(format!(
            "{} is not a regular file",
            src.display()
        )));
    }
    let scratch = |e: std::io::Error| ReadError::Scratch(format!("{}: {e}", dst.display()));
    let mut to = crate::fault::reached("stage", dst)
        .and_then(|()| fs::File::create(dst))
        .map_err(scratch)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match from.read(&mut buf).map_err(|e| failed("copy", e))? {
            0 => return Ok(()),
            n => to.write_all(&buf[..n]).map_err(scratch)?,
        }
    }
}

/// Whether `journal_path` is a rollback journal a reader must replay (hot), by
/// SQLite's own test: the file is non-empty and its first byte is not zero. A missing
/// file, the 0-byte journal `journal_mode=TRUNCATE` leaves, and the journal with a
/// zeroed header that `journal_mode=PERSIST` leaves after a commit are not hot. The
/// file is opened without waiting for a writer, and anything but a regular file is an
/// error rather than a guess.
fn is_hot_journal(journal_path: &Path) -> Result<bool, String> {
    use std::io::Read;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = match opts.open(journal_path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot open {}: {e}", journal_path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", journal_path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", journal_path.display()));
    }
    let mut first = [0u8; 1];
    match file.read(&mut first) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(first[0] != 0),
        Err(e) => Err(format!("cannot read {}: {e}", journal_path.display())),
    }
}

fn sqlite_uri(path: &Path, params: &str) -> String {
    format!(
        "file:{}?{params}",
        path.to_string_lossy()
            .replace('%', "%25")
            .replace('?', "%3f")
            .replace('#', "%23")
    )
}

/// Snapshot the live WAL database through SQLite in one read transaction.
fn snapshot_via_sqlite(db_path: &Path, staged_db: &Path) -> Result<(), ReadError> {
    let live = Connection::open_with_flags(
        sqlite_uri(db_path, "mode=ro&readonly_shm=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| {
        ReadError::Failed(format!(
            "cannot read the live database without writing: {e}"
        ))
    })?;
    let scratch =
        |why: &dyn std::fmt::Display| ReadError::Scratch(format!("{}: {why}", staged_db.display()));
    let target = staged_db
        .to_str()
        .ok_or_else(|| scratch(&"the path is not valid UTF-8"))?;
    crate::fault::reached("stage", staged_db).map_err(|e| scratch(&e))?;
    live.execute("VACUUM INTO ?1", [target])
        .map_err(|e| match is_no_room(&e) {
            true => scratch(&e),
            false => ReadError::Failed(format!("cannot snapshot the live database: {e}")),
        })?;
    Ok(())
}

/// Length and modification time of a file, used to prove a copy saw no writer. An
/// unreadable modification time is an error, never a wildcard that always matches.
fn file_stamp(path: &Path) -> Result<(u64, std::time::SystemTime), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    let modified = meta.modified().map_err(|e| {
        format!(
            "cannot read the modification time of {}: {e}",
            path.display()
        )
    })?;
    Ok((meta.len(), modified))
}

/// Copy the database with its WAL and its hot journal, when present, and accept the copy
/// only if none of the files changed while copying. SQLite recovers the copy as it would
/// recover the live files. A `-shm` alone holds no data: a crash leaves it behind, so only
/// one that appears during the copy counts, because then a program opened the database.
fn copy_quiescent_snapshot(
    db_path: &Path,
    wal_path: &Path,
    wal_present: bool,
    shm_path: &Path,
    journal_path: &Path,
    stage_dir: &Path,
) -> Result<(), ReadError> {
    let stamps = |wal: bool, journal: bool| -> Result<_, String> {
        Ok((
            file_stamp(db_path)?,
            wal.then(|| file_stamp(wal_path)).transpose()?,
            journal.then(|| file_stamp(journal_path)).transpose()?,
        ))
    };
    let hot = is_hot_journal(journal_path).map_err(ReadError::Failed)?;
    let shm_present = shm_path.exists();
    let before = stamps(wal_present, hot).map_err(ReadError::Failed)?;
    copy_regular_nonblocking(db_path, &stage_dir.join(DATABASE_NAME))?;
    #[cfg(test)]
    tests::run_between_copies_hook();
    for (present, live, suffix) in [
        (wal_present, wal_path, "wal"),
        (hot, journal_path, "journal"),
    ] {
        if present {
            copy_regular_nonblocking(live, &stage_dir.join(format!("{DATABASE_NAME}-{suffix}")))?;
        }
    }
    if wal_path.exists() != wal_present
        || (shm_path.exists() && !shm_present)
        || is_hot_journal(journal_path).map_err(ReadError::Failed)? != hot
        || before != stamps(wal_present, hot).map_err(ReadError::Failed)?
    {
        return Err(ReadError::Failed(
            "the database changed while it was being copied".to_owned(),
        ));
    }
    Ok(())
}

/// The start of the name of a staging directory. The process ID and a random number follow.
const STAGING_PREFIX: &str = "cashpilot-preflight-";

/// Remove the staging directories in the temporary folder whose process was killed. What
/// belongs to a process that lives, or to another account, stays. It needs no free room.
pub(crate) fn remove_abandoned_staging() {
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix(STAGING_PREFIX)?.split_once('-'))
            .filter(|(_, number)| {
                number.len() == 16 && number.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|(pid, _)| pid.parse::<i32>().ok());
        if let Some(pid) = owner
            && matches!(
                crate::process_probe::look_at_pid(pid),
                crate::process_probe::LiveProcessProbe::NotFound
            )
            && is_own_directory(&entry.path())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn is_own_directory(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: the call has no arguments and cannot fail.
        if meta.uid() != unsafe { libc::getuid() } {
            return false;
        }
    }
    meta.is_dir() && !crate::handover::folder::is_link(&meta)
}

/// Create a new staging directory under the temp root that only the current user can
/// enter. The name is random and creation fails on an existing path, so a directory
/// planted in a shared temp root is never reused.
fn create_private_staging_dir() -> Result<PathBuf, ReadError> {
    let root = std::env::temp_dir();
    let scratch = |why: String| ReadError::Scratch(format!("{}: {why}", root.display()));
    for _ in 0..16 {
        let mut rand = [0u8; 8];
        getrandom::fill(&mut rand).map_err(|e| scratch(e.to_string()))?;
        let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let dir = root.join(format!("{STAGING_PREFIX}{}-{suffix}", std::process::id()));
        match crate::crypto::create_private_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(scratch(e.to_string())),
        }
    }
    Err(scratch("no free name for a new folder".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static BETWEEN_COPIES: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Called by the copy path between copying the database and its WAL.
    pub(super) fn run_between_copies_hook() {
        BETWEEN_COPIES.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f();
            }
        });
    }

    fn set_between_copies_hook(f: Option<Box<dyn FnMut()>>) {
        BETWEEN_COPIES.with(|h| *h.borrow_mut() = f);
    }

    fn wal_db_with_rows(dir: &Path, rows: usize) -> Connection {
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let w = Connection::open(data.join(DATABASE_NAME)).unwrap();
        w.pragma_update(None, "journal_mode", "WAL").unwrap();
        w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
            .unwrap();
        for i in 0..rows {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', ?1, 'ciphertext')",
                [i.to_string()],
            )
            .unwrap();
        }
        w
    }

    fn staged_count(guard: &ReadOnlyDbGuard) -> i64 {
        guard
            .connection()
            .query_row("SELECT count(*) FROM credentials", [], |r| r.get(0))
            .unwrap()
    }

    /// A checkpoint between copying the main file and
    /// the WAL moved committed rows into the main file and truncated the WAL, so the
    /// staged copy lost them. With a live writer the snapshot is one SQLite read.
    #[test]
    fn r7_wal_snapshot_survives_a_checkpoint_during_staging() {
        let tmp = TempDir::new().unwrap();
        let writer = std::rc::Rc::new(wal_db_with_rows(tmp.path(), 2));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        assert!(
            db_path
                .with_file_name(format!("{DATABASE_NAME}-shm"))
                .exists()
        );

        let w = std::rc::Rc::clone(&writer);
        set_between_copies_hook(Some(Box::new(move || {
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            w.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        let count = staged_count(&guard);
        assert!(
            count >= 2,
            "the snapshot must contain every committed row (got {count})"
        );
        let live: Vec<_> = fs::read_dir(tmp.path().join("data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            live.iter().all(|n| n.starts_with(DATABASE_NAME)),
            "nothing new in the live directory: {live:?}"
        );
    }

    /// With no `-shm` (no open connection), the copy path stages the WAL and proves
    /// the copy saw no writer: a change during the copy is retried, and nothing is
    /// created in the live directory. Windows CI caught SQLite creating `-shm` here.
    #[test]
    fn r7_wal_snapshot_copy_path_retries_on_change_and_creates_no_sidecar() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 50);
        let crash = TempDir::new().unwrap();
        let data = crash.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);
        let shm = data.join(format!("{DATABASE_NAME}-shm"));
        assert!(!shm.exists());

        let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let c = std::rc::Rc::clone(&calls);
        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            c.set(c.get() + 1);
            if c.get() == 1 {
                // A writer touched the WAL mid-copy: this attempt must be discarded.
                let mut bytes = fs::read(&wal_hook).unwrap();
                bytes.extend_from_slice(&[0u8; 8]);
                fs::write(&wal_hook, bytes).unwrap();
            }
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after retry");
        assert_eq!(staged_count(&guard), 50);
        assert!(calls.get() >= 2, "the changed copy must be retried");
        assert!(
            !shm.exists(),
            "no -shm may be created in the live directory"
        );
    }

    /// The copy path accepts a copy only if the database and WAL did not change
    /// while they were copied.
    #[test]
    fn r7_quiescent_copy_rejects_a_wal_changed_mid_copy() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 5);
        let live = TempDir::new().unwrap();
        let db_path = live.path().join(DATABASE_NAME);
        let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
        let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
        let quiet = TempDir::new().unwrap();
        copy_quiescent_snapshot(&db_path, &wal, true, &shm, &journal, quiet.path())
            .expect("unchanged copy");

        let wal_hook = wal.clone();
        set_between_copies_hook(Some(Box::new(move || {
            let mut bytes = fs::read(&wal_hook).unwrap();
            bytes.extend_from_slice(&[0u8; 8]);
            fs::write(&wal_hook, bytes).unwrap();
        })));
        let changed = TempDir::new().unwrap();
        let res = copy_quiescent_snapshot(&db_path, &wal, true, &shm, &journal, changed.path());
        set_between_copies_hook(None);
        assert!(res.is_err(), "a WAL changed mid-copy must be rejected");
    }

    /// A database with no WAL is staged too, and a WAL
    /// that appears while it is copied is not missed: the attempt is discarded and the
    /// next one reads the new commit.
    #[test]
    fn r8_a_wal_that_appears_during_the_check_is_not_missed() {
        let tmp = TempDir::new().unwrap();
        drop(wal_db_with_rows(tmp.path(), 3));
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let wal = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
        assert!(!wal.exists(), "closing the last connection removes the WAL");

        let late: std::rc::Rc<std::cell::RefCell<Option<Connection>>> = Default::default();
        let keep = std::rc::Rc::clone(&late);
        let live = db_path.clone();
        set_between_copies_hook(Some(Box::new(move || {
            if keep.borrow().is_some() {
                return;
            }
            let w = Connection::open(&live).unwrap();
            w.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            w.execute(
                "INSERT INTO credentials VALUES ('svc', 'late', 'ciphertext')",
                [],
            )
            .unwrap();
            *keep.borrow_mut() = Some(w);
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot");
        assert_eq!(staged_count(&guard), 4, "the late commit must be read");
        assert!(guard.temp_dir.is_some(), "a database without WAL is staged");
    }

    /// NF-2: a WAL that vanishes between attempts (a writer checkpointed and closed)
    /// sends the next attempt down the no-WAL path instead of failing every attempt.
    #[test]
    fn r8_a_wal_that_vanishes_between_attempts_is_retried_without_it() {
        let src = TempDir::new().unwrap();
        let writer = wal_db_with_rows(src.path(), 7);
        let live = TempDir::new().unwrap();
        let data = live.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let wal = data.join(format!("{DATABASE_NAME}-wal"));
        fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
        fs::copy(
            src.path().join("data").join(format!("{DATABASE_NAME}-wal")),
            &wal,
        )
        .unwrap();
        drop(writer);

        let live_db = db_path.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let once = std::rc::Rc::clone(&fired);
        set_between_copies_hook(Some(Box::new(move || {
            if once.replace(true) {
                return;
            }
            // A writer opens, reads, and closes: SQLite checkpoints and removes -wal/-shm.
            let w = Connection::open(&live_db).unwrap();
            w.query_row("SELECT count(*) FROM credentials", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
            drop(w);
        })));
        let guard = open_db_readonly_without_sidecars(&db_path);
        set_between_copies_hook(None);
        let guard = guard.expect("snapshot after the WAL vanished");
        assert!(!wal.exists());
        assert_eq!(staged_count(&guard), 7);
    }

    /// The last writer closes between the look at the files and the open. The database is fine,
    /// so the question gets its answer, and the main file stays as it is.
    #[test]
    fn a_writer_that_closes_before_the_open_makes_no_unreadable_database() {
        let live = TempDir::new().unwrap();
        let mut writer = Some(wal_db_with_rows(live.path(), 3));
        let db_path = live.path().join("data").join(DATABASE_NAME);
        let closed = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (log, database) = (std::rc::Rc::clone(&closed), db_path.clone());
        crate::fault::set_hook(Some(Box::new(move |point| {
            if point.starts_with("in place ")
                && let Some(writer) = writer.take()
            {
                writer.close().unwrap();
                *log.borrow_mut() = Some(fs::read(&database).unwrap());
            }
            Ok(())
        })));
        let rows = with_database_in_place(&db_path, &|conn| {
            Ok(conn.query_row("SELECT count(*) FROM credentials", [], |r| {
                r.get::<_, i64>(0)
            })?)
        });
        crate::fault::set_hook(None);
        assert_eq!(rows, Ok(3));
        assert_eq!(fs::read(&db_path).ok(), closed.take());
        // SQLite may leave an empty WAL. It holds nothing.
        let wal = fs::metadata(beside(&db_path, "wal")).map_or(0, |meta| meta.len());
        assert_eq!(wal, 0);
        let again = with_database_in_place(&db_path, &|_| Ok(()));
        assert_eq!(again, Ok(()));
    }

    /// NF-2: an unreadable modification time is an error, never a match.
    #[test]
    fn r8_file_stamp_of_a_missing_file_is_an_error() {
        let tmp = TempDir::new().unwrap();
        assert!(file_stamp(&tmp.path().join("absent")).is_err());
    }

    /// The staged database is readable only by its owner.
    #[cfg(unix)]
    #[test]
    fn r7_wal_snapshot_staging_dir_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let _writer = wal_db_with_rows(tmp.path(), 1);
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let guard = open_db_readonly_without_sidecars(&db_path).expect("snapshot");
        let dir = guard.temp_dir.clone().expect("a WAL snapshot is staged");
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o700,
            "staging dir {} has mode {mode:o}",
            dir.display()
        );
        drop(guard);
        assert!(!dir.exists(), "the staging dir is removed with the guard");
    }
    use tempfile::TempDir;

    /// A FIFO at the database or WAL path fails the
    /// snapshot copy at once instead of blocking the open until a writer appears.
    #[cfg(unix)]
    #[test]
    fn r15_snapshot_copy_does_not_block_on_a_fifo() {
        let mkfifo = |path: &Path| {
            let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            // SAFETY: `c` is a valid NUL-terminated path.
            #[allow(unsafe_code)]
            let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
        };
        for fifo_at_wal in [true, false] {
            let src = TempDir::new().unwrap();
            let writer = wal_db_with_rows(src.path(), 2);
            let live = TempDir::new().unwrap();
            let db_path = live.path().join(DATABASE_NAME);
            let wal = live.path().join(format!("{DATABASE_NAME}-wal"));
            let shm = live.path().join(format!("{DATABASE_NAME}-shm"));
            let journal = live.path().join(format!("{DATABASE_NAME}-journal"));
            if fifo_at_wal {
                fs::copy(src.path().join("data").join(DATABASE_NAME), &db_path).unwrap();
                mkfifo(&wal);
            } else {
                mkfifo(&db_path);
            }
            drop(writer);
            let stage = TempDir::new().unwrap();
            let stage_path = stage.path().to_path_buf();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(copy_quiescent_snapshot(
                    &db_path,
                    &wal,
                    fifo_at_wal,
                    &shm,
                    &journal,
                    &stage_path,
                ));
            });
            let res = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("the copy blocked on a FIFO (at WAL: {fifo_at_wal})"));
            let err = res.expect_err("a FIFO is not a database file");
            assert!(
                matches!(&err, ReadError::Failed(why) if why.contains("not a regular file")),
                "{err:?}"
            );
        }
    }

    /// After a `journal_mode=PERSIST` commit SQLite
    /// leaves a non-empty journal with a zeroed header. That journal is not a write in
    /// progress, so the snapshot succeeds and shows the committed row. A journal whose
    /// header is set still counts as hot.
    #[test]
    fn r16_a_persist_journal_with_a_zeroed_header_is_not_a_write() {
        let dir = TempDir::new().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let db_path = data.join(DATABASE_NAME);
        let journal = data.join(format!("{DATABASE_NAME}-journal"));
        {
            let w = Connection::open(&db_path).unwrap();
            w.pragma_update(None, "journal_mode", "PERSIST").unwrap();
            w.execute_batch("CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);")
                .unwrap();
            w.execute("INSERT INTO credentials VALUES ('svc', 'k', 'v')", [])
                .unwrap();
        }
        let len = fs::metadata(&journal).unwrap().len();
        assert!(len > 0, "PERSIST left no journal");
        assert_eq!(
            fs::read(&journal).unwrap()[0],
            0,
            "the header is not zeroed"
        );
        assert!(!is_hot_journal(&journal).unwrap());
        let guard = open_db_readonly_without_sidecars(&db_path).unwrap();
        assert_eq!(staged_count(&guard), 1);
        drop(guard);
        assert_eq!(
            fs::metadata(&journal).unwrap().len(),
            len,
            "the live journal changed"
        );

        let mut bytes = fs::read(&journal).unwrap();
        bytes[0] = 0xd9;
        fs::write(&journal, &bytes).unwrap();
        assert!(is_hot_journal(&journal).unwrap());
        // A header that is only half there holds nothing to roll back.
        let guard = open_db_readonly_without_sidecars(&db_path).unwrap();
        assert_eq!(staged_count(&guard), 1);
    }

    /// The files a kill leaves in the middle of a write: pages of the new state are already
    /// in the database, and the journal holds the old ones.
    fn killed_during_a_write(dir: &Path) -> PathBuf {
        let source = dir.join("source.db");
        let w = Connection::open(&source).unwrap();
        w.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; PRAGMA cache_spill=1;
             CREATE TABLE credentials (slug TEXT, key TEXT, value TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
             INSERT INTO credentials SELECT 'old', i, hex(zeroblob(400)) FROM n;",
        )
        .unwrap();
        // All connections of a process share their free pages. With those of the other tests this
        // one would hold the whole write in memory, and nothing would be on the disk yet.
        w.execute_batch("PRAGMA shrink_memory; BEGIN; UPDATE credentials SET slug = 'new';")
            .unwrap();
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let live = data.join(DATABASE_NAME);
        fs::copy(&source, &live).unwrap();
        fs::copy(
            dir.join("source.db-journal"),
            data.join(format!("{DATABASE_NAME}-journal")),
        )
        .unwrap();
        live
    }

    #[test]
    fn a_database_killed_during_a_write_is_read_as_the_last_commit_left_it() {
        let tmp = TempDir::new().unwrap();
        let live = killed_during_a_write(tmp.path());
        let journal = live.with_file_name(format!("{DATABASE_NAME}-journal"));
        assert!(is_hot_journal(&journal).unwrap(), "no hot journal was made");
        let before = (fs::read(&live).unwrap(), fs::read(&journal).unwrap());

        let changed = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM credentials WHERE slug <> 'old'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let bare = tmp.path().join("bare.db");
        fs::copy(&live, &bare).unwrap();
        assert!(
            changed(&Connection::open(&bare).unwrap()) > 0,
            "the write never reached the database file"
        );
        let guard = open_db_readonly_without_sidecars(&live).unwrap();
        assert_eq!(staged_count(&guard), 400);
        assert_eq!(changed(guard.connection()), 0);
        assert_eq!(
            (fs::read(&live).unwrap(), fs::read(&journal).unwrap()),
            before,
            "the live files changed"
        );
    }

    #[test]
    fn a_shm_file_left_alone_does_not_block_the_read() {
        let tmp = TempDir::new().unwrap();
        drop(wal_db_with_rows(tmp.path(), 3));
        let live = tmp.path().join("data").join(DATABASE_NAME);
        let shm = live.with_file_name(format!("{DATABASE_NAME}-shm"));
        fs::write(&shm, vec![0u8; 32768]).unwrap();
        let guard = open_db_readonly_without_sidecars(&live).unwrap();
        assert_eq!(staged_count(&guard), 3);
        assert_eq!(fs::read(&shm).unwrap(), vec![0u8; 32768]);
    }
}
