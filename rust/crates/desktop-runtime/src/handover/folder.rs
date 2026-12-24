//! Is the data folder made of real files and folders?
//!
//! A takeover locks, copies and replaces files by path. A link in one of these places would
//! send it somewhere else, so it refuses before its first write. The data folder itself may
//! be reached through a link: it is resolved once, and everything below it must be real.

use super::texts;
use crate::client_id::CLIENT_ID_FILE;
use crate::config::{CONFIG_FILE, CONFIG_LOCK_FILE};
use crate::helper::HELPER_RECORD_FILE;
use crate::takeover::{TAKEOVER_LOCK_FILE, TAKEOVER_RUN_DIR, TAKEOVER_STATE_REL};
use crate::uninstall::path_is_same_or_ancestor;
use crate::vm_roles::{MACVM_ROOT_DIR, WINVM_PRODUCT_DATA_DIR};
use cashpilot_backup::MIGRATE_LOCK_FILENAME;
use cashpilot_store_desktop::DATABASE_NAME;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// A path that is not what a takeover may use, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderProblem {
    pub path: PathBuf,
    pub cause: String,
    /// What the user does about it.
    pub next: String,
}

impl std::fmt::Display for FolderProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = format!("{} {}. {}", self.path.display(), self.cause, self.next);
        f.write_str(&texts::with_plain_paths(&text))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
    /// Only what leads somewhere else is refused: a link, or a file with a second name.
    /// Without a log the program works all the same.
    Log,
}

/// May this version write here at all? Every mode asks before its first write. A missing
/// data folder is fine.
pub fn check_data_folder(app_dir: &Path) -> Result<(), FolderProblem> {
    check_not_secure_vm(app_dir)?;
    match fs::symlink_metadata(app_dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => check_folder(app_dir),
    }
}

/// The folder of a Secure VM belongs to the system. The data folder is not it, not in it,
/// and not above it.
pub(crate) fn check_not_secure_vm(app_dir: &Path) -> Result<(), FolderProblem> {
    for vm in [MACVM_ROOT_DIR, WINVM_PRODUCT_DATA_DIR] {
        let vm = Path::new(vm);
        if [
            (app_dir.to_path_buf(), vm.to_path_buf()),
            (real_path(app_dir), real_path(vm)),
        ]
        .iter()
        .any(|(app, vm)| path_is_same_or_ancestor(app, vm) || path_is_same_or_ancestor(vm, app))
        {
            return Err(FolderProblem {
                path: app_dir.to_path_buf(),
                cause: format!("shares its place with the Secure VM ({})", vm.display()),
                next: texts::another_data_folder(),
            });
        }
    }
    Ok(())
}

/// Where `path` leads. What does not exist yet is placed below the longest part that does, so
/// a new folder below a link is seen where it would be made.
fn real_path(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|part| {
            let rest = path.strip_prefix(part).ok()?;
            let real = fs::canonicalize(part).ok()?;
            Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Check every path a takeover opens, replaces or removes. What is missing is fine.
/// It reads names and attributes only.
pub fn check_folder(app_dir: &Path) -> Result<(), FolderProblem> {
    let root = fs::canonicalize(app_dir).map_err(|e| unreadable(app_dir, &e))?;
    for name in ["data", "backups", TAKEOVER_RUN_DIR] {
        check(&root.join(name), Kind::Folder)?;
    }
    // The window writes the first two files, the service manager the others.
    for name in [
        "logs",
        "logs/desktop.log",
        "logs/desktop.log.1",
        "logs/helper.out.log",
        "logs/helper.err.log",
    ] {
        check(&root.join(name), Kind::Log)?;
    }
    let database = format!("data/{DATABASE_NAME}");
    let files = [
        TAKEOVER_LOCK_FILE.to_owned(),
        MIGRATE_LOCK_FILENAME.to_owned(),
        CONFIG_LOCK_FILE.to_owned(),
        CONFIG_FILE.to_owned(),
        HELPER_RECORD_FILE.to_owned(),
        TAKEOVER_STATE_REL.to_owned(),
        format!("data/{CLIENT_ID_FILE}"),
        format!("data/{CLIENT_ID_FILE}.lock"),
        format!("{database}-wal"),
        format!("{database}-shm"),
        format!("{database}-journal"),
    ];
    for name in files {
        check(&root.join(name), Kind::File)?;
    }
    check_run_folder(&root.join(TAKEOVER_RUN_DIR))?;

    let database = root.join(database);
    if check(&database, Kind::File)?
        && link_count(&database).map_err(|e| unreadable(&database, &e))? > 1
    {
        // SQLite finds the WAL by the name it was opened with: a second name for the same
        // file has another WAL, and the copy would miss what is in it.
        return Err(two_names(&database));
    }
    Ok(())
}

/// Our own run folder holds plain files, and folders whose content is checked before they
/// are removed. Nothing in it is a link.
fn check_run_folder(run: &Path) -> Result<(), FolderProblem> {
    let entries = match fs::read_dir(run) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unreadable(run, &e)),
    };
    for entry in entries {
        let path = entry.map_err(|e| unreadable(run, &e))?.path();
        match fs::symlink_metadata(&path) {
            Ok(meta) if is_link(&meta) => return Err(linked(&path)),
            Ok(_) => {}
            // Another CashPilot process removed its temporary file since the listing.
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(unreadable(&path, &e)),
        }
    }
    Ok(())
}

/// `true` when `path` exists and is a real file or folder, as asked.
fn check(path: &Path, kind: Kind) -> Result<bool, FolderProblem> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        // The log folder is a file: there is nothing below it.
        Err(e) if kind == Kind::Log && e.kind() == ErrorKind::NotADirectory => return Ok(false),
        Err(e) => return Err(unreadable(path, &e)),
    };
    if is_link(&meta) {
        return Err(linked(path));
    }
    let (right, wanted) = match kind {
        Kind::File => (meta.is_file(), "a file"),
        Kind::Folder => (meta.is_dir(), "a folder"),
        // A line for the log would go into the other file too. A log that cannot be opened to
        // count its names is not written either.
        Kind::Log if meta.is_file() && link_count(path).is_ok_and(|names| names > 1) => {
            return Err(FolderProblem {
                next: texts::log_with_two_names(),
                ..two_names(path)
            });
        }
        Kind::Log => return Ok(true),
    };
    if right {
        return Ok(true);
    }
    Err(FolderProblem {
        path: path.to_path_buf(),
        cause: format!("is not {wanted}"),
        next: texts::not_the_right_kind(),
    })
}

fn two_names(path: &Path) -> FolderProblem {
    FolderProblem {
        path: path.to_path_buf(),
        cause: "has a second name on this disk (a hard link)".to_owned(),
        next: texts::file_with_two_names(),
    }
}

fn linked(path: &Path) -> FolderProblem {
    FolderProblem {
        path: path.to_path_buf(),
        cause: "is a link to another place".to_owned(),
        next: texts::link_in_the_folder(),
    }
}

fn unreadable(path: &Path, err: &io::Error) -> FolderProblem {
    FolderProblem {
        path: path.to_path_buf(),
        cause: format!("cannot be read ({err})"),
        next: texts::path_unreadable(),
    }
}

/// A symlink, or on Windows any reparse point: junctions and mounted folders are not
/// symlinks for the standard library.
pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// How many names the file at `path` has.
pub(crate) fn link_count(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(fs::symlink_metadata(path)?.nlink())
    }
    #[cfg(not(unix))]
    link_count_of(&fs::File::open(path)?)
}

/// How many names an open file has.
pub fn link_count_of(file: &fs::File) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink())
    }
    #[cfg(windows)]
    {
        crate::upgrade::windows_link_count(file)
            .map(u64::from)
            .map_err(io::Error::other)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(1)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn folder() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["data", "backups", "logs", TAKEOVER_RUN_DIR] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        tmp
    }

    #[test]
    fn a_link_in_any_place_we_write_to_is_refused_by_name() {
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("file"), b"").unwrap();
        for (name, is_dir) in [
            ("data", true),
            ("backups", true),
            (TAKEOVER_RUN_DIR, true),
            (".takeover.lock", false),
            (".migrate.lock", false),
            ("config.json.lock", false),
            ("config.json", false),
            ("helper-version", false),
            ("data/takeover.json", false),
            ("data/.client_id", false),
            ("data/.client_id.lock", false),
            ("data/cashpilot-desktop.db", false),
            ("data/cashpilot-desktop.db-wal", false),
            ("data/cashpilot-desktop.db-shm", false),
            ("data/cashpilot-desktop.db-journal", false),
            ("logs", true),
            ("logs/desktop.log", false),
            ("logs/desktop.log.1", false),
            ("logs/helper.out.log", false),
            ("logs/helper.err.log", false),
            (".takeover.run/copy-7", true),
            (".takeover.run/fenced-from.json", false),
        ] {
            let tmp = folder();
            assert_eq!(check_folder(tmp.path()), Ok(()));
            let path = tmp.path().join(name);
            let _ = fs::remove_dir(&path);
            // Also a link that leads nowhere: the file it names could appear later.
            for target in [
                elsewhere.path().join(if is_dir { "" } else { "file" }),
                elsewhere.path().join("nowhere"),
            ] {
                symlink(&target, &path).unwrap();
                let found = check_folder(tmp.path()).expect_err(name);
                assert!(found.path.ends_with(name), "{name}: {found}");
                assert!(found.cause.contains("link"), "{name}: {found}");
                fs::remove_file(&path).unwrap();
            }
        }
    }

    #[test]
    fn a_folder_reached_through_a_link_is_fine() {
        let tmp = folder();
        let other = tempfile::tempdir().unwrap();
        let alias = other.path().join("alias");
        symlink(tmp.path(), &alias).unwrap();
        assert_eq!(check_folder(&alias), Ok(()));
    }

    #[test]
    fn a_database_with_a_second_name_is_refused() {
        let tmp = folder();
        let database = tmp.path().join("data").join(DATABASE_NAME);
        fs::write(&database, b"").unwrap();
        assert_eq!(check_folder(tmp.path()), Ok(()));
        fs::hard_link(&database, tmp.path().join("second")).unwrap();
        let found = check_folder(tmp.path()).unwrap_err();
        assert!(found.path.ends_with(DATABASE_NAME) && found.cause.contains("hard link"));
    }

    /// Whoever writes the log writes into the other file, too.
    #[test]
    fn a_log_with_a_second_name_is_refused() {
        for name in [
            "logs/desktop.log",
            "logs/desktop.log.1",
            "logs/helper.out.log",
            "logs/helper.err.log",
        ] {
            let tmp = folder();
            let config = tmp.path().join("config.json");
            fs::write(&config, "{}").unwrap();
            assert_eq!(check_folder(tmp.path()), Ok(()));
            fs::hard_link(&config, tmp.path().join(name)).unwrap();
            let found = check_folder(tmp.path()).unwrap_err();
            assert!(found.path.ends_with(name), "{found}");
            assert!(found.cause.contains("hard link"), "{found}");
            // The other name may be the settings, so nothing tells the user to remove it.
            assert!(found.next.contains("Delete this log file"), "{found}");
            assert!(!found.next.contains("Remove the other name"), "{found}");
        }
    }

    #[test]
    fn the_folder_of_a_secure_vm_is_never_the_data_folder() {
        for dir in [
            "/Library/Application Support/CashPilot/SecureVM",
            "/Library/Application Support/CashPilot/SecureVM/state",
            "/Library/Application Support/CashPilot",
            r"C:\ProgramData\CashPilot",
            r"c:\programdata\cashpilot\lab\cpd-svm-1",
            r"C:\ProgramData",
        ] {
            let found = check_data_folder(Path::new(dir)).expect_err(dir);
            assert!(found.cause.contains("Secure VM"), "{dir}: {found}");
        }
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(check_data_folder(&tmp.path().join("missing")), Ok(()));
        assert_eq!(check_data_folder(tmp.path()), Ok(()));
        symlink(tmp.path().join("missing"), tmp.path().join("nowhere")).unwrap();
        assert!(check_data_folder(&tmp.path().join("nowhere")).is_err());
    }

    /// The link is above the folder that is still missing.
    #[test]
    fn a_missing_folder_is_seen_where_it_would_be_made() {
        let tmp = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(tmp.path()).unwrap();
        let alias = real.join("alias");
        symlink(real.join("."), &alias).unwrap();
        assert_eq!(real_path(&alias.join("new/data")), real.join("new/data"));
        assert_eq!(real_path(&alias), real);
        assert_eq!(real_path(&real.join("new")), real.join("new"));
        // The parent of both folders of a Secure VM exists on this system.
        let parent = Path::new(MACVM_ROOT_DIR)
            .ancestors()
            .skip(1)
            .find(|dir| dir.is_dir())
            .unwrap();
        let rest = Path::new(MACVM_ROOT_DIR).strip_prefix(parent).unwrap();
        let vm = real.join("vm");
        symlink(parent, &vm).unwrap();
        let found = check_data_folder(&vm.join(rest).join("lab")).unwrap_err();
        assert!(found.cause.contains("Secure VM"), "{found}");
    }

    #[test]
    fn a_folder_where_a_file_belongs_is_refused() {
        let tmp = folder();
        fs::create_dir(tmp.path().join("config.json")).unwrap();
        let found = check_folder(tmp.path()).unwrap_err();
        assert_eq!(found.cause, "is not a file");
    }
}
