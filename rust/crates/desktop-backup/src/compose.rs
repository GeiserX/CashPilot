//! `ExportCompose`: save a Compose file where the user chooses (Go `app.go`).

use std::fs;
use std::path::Path;

use cashpilot_desktop_app::i18n::t;
use cashpilot_desktop_runtime::crypto::create_private_file;

use crate::host::{AppContext, Dialogs, FileFilter, SaveDialog};
use crate::income::write_whole;
use crate::state::sync_dir;

/// Save `body`, which `ServiceManager::export_compose` made: what it refuses is refused before a
/// dialog opens. It holds no login, only the names of the variables. Answers the path of the file,
/// or "" when the user closed the dialog.
pub fn export_compose(
    app: &impl AppContext,
    dialogs: &dyn Dialogs,
    body: &str,
) -> Result<String, String> {
    app.ready()?;
    let locale = app.locale();
    let patterns = [("patterns", "*.yml, *.yaml")];
    let path = dialogs.save(&SaveDialog {
        title: t(&locale, "go.app.compose.saveTitle", &[]),
        default_filename: "docker-compose.yml".to_owned(),
        can_create_directories: true,
        filters: vec![FileFilter {
            display_name: t(&locale, "go.app.compose.filter", &patterns),
            pattern: "*.yml;*.yaml".to_owned(),
        }],
    })?;
    if path.trim().is_empty() {
        return Ok(String::new());
    }
    // Only this, because the dialog can be open for as long as the user likes.
    app.change(|| write(Path::new(&path), body.as_bytes()))?
        .map_err(|e| format!("{}: {e}", t(&locale, "go.app.compose.saveFailed", &[])))?;
    Ok(path)
}

/// Go `os.WriteFile` empties the file first, so a failed write there loses an earlier one. Here
/// the earlier one stays until the new one is whole. Who may read it stays too: another program
/// can run this file, so the new one has its rights before it takes its place.
fn write(path: &Path, body: &[u8]) -> std::io::Result<()> {
    write_whole(path, body, create, sync_dir)
}

/// The file `new`, to replace `old`. Without an earlier one it gets the rights that Go gives it,
/// 0644 less the umask, as it holds no secret.
#[cfg(unix)]
fn create(old: &Path, new: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let rights = match fs::metadata(old) {
        Ok(old) => old.permissions(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut made = fs::OpenOptions::new();
            return made.write(true).create_new(true).mode(0o644).open(new);
        }
        Err(e) => return Err(e),
    };
    let made = create_private_file(new)?;
    with_rights(&made, rights, fs::File::set_permissions)?;
    Ok(made)
}

/// A disk that knows no rights shows the same ones for each file, and may refuse to set any.
#[cfg(unix)]
fn with_rights(
    made: &fs::File,
    rights: fs::Permissions,
    set: impl FnOnce(&fs::File, fs::Permissions) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if made.metadata()?.permissions() == rights {
        return Ok(());
    }
    set(made, rights)
}

/// Windows has no such rights: the file is for the user, as each one that the app writes.
#[cfg(not(unix))]
fn create(_old: &Path, new: &Path) -> std::io::Result<fs::File> {
    create_private_file(new)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Before the new file has its name it has the rights of the earlier one, and a disk that
    /// refuses them keeps the earlier one.
    #[test]
    fn the_new_file_has_its_rights_before_it_takes_the_place_of_the_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.yml");
        fs::write(&path, "earlier").unwrap();
        for mode in [0o644, 0o600, 0o664] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let new = dir.path().join("new");
            let made = create(&path, &new).unwrap();
            let got = made.metadata().unwrap().permissions().mode();
            assert_eq!(got & 0o777, mode, "{got:o}");
            fs::remove_file(new).unwrap();
        }
        let refused = |old: &Path, new: &Path| {
            let made = create_private_file(new)?;
            let rights = fs::metadata(old)?.permissions();
            with_rights(&made, rights, |_, _| {
                Err(std::io::ErrorKind::Unsupported.into())
            })?;
            Ok(made)
        };
        let error = write_whole(&path, b"new", refused, sync_dir).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(fs::read(&path).unwrap(), b"earlier");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_export_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let full = |old: &Path, new: &Path| {
            create(old, new)?;
            // Not open for writing, so it takes no byte.
            fs::File::open(new)
        };
        let (new, link) = (dir.path().join("mine.yml"), dir.path().join("link.yml"));
        std::os::unix::fs::symlink("behind.yml", &link).unwrap();
        write_whole(&new, b"new", full, sync_dir).unwrap_err();
        write_whole(&link, b"new", full, sync_dir).unwrap_err();
        assert!(!new.exists() && !dir.path().join("behind.yml").exists());
        assert!(link.is_symlink());

        // One that was there stays, also when it is empty.
        fs::write(&new, "").unwrap();
        write_whole(&new, b"new", full, sync_dir).unwrap_err();
        assert!(new.exists());
    }
}
