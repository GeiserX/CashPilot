//! `ExportCompose`: save a Compose file where the user chooses (Go `app.go`).

use std::fs;
use std::path::Path;

use cashpilot_desktop_app::i18n::t;

use crate::host::{AppContext, Dialogs, FileFilter, SaveDialog};
use crate::income::write_private;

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
/// can run this file. A new one gets the rights that Go gives it, as it holds no secret.
fn write(path: &Path, body: &[u8]) -> std::io::Result<()> {
    write_by(path, || write_private(path, body))
}

fn write_by(path: &Path, replace: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    let rights = fs::metadata(path).map(|m| m.permissions());
    #[cfg(unix)]
    let (rights, new) = match rights {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (rights_of_a_new_file(path), true),
        known => (known, false),
    };
    let written = replace();
    #[cfg(unix)]
    if new && written.is_err() {
        // Only the empty file, also behind a link.
        if let Ok(empty) = fs::canonicalize(path)
            && fs::metadata(&empty).is_ok_and(|m| m.len() == 0)
        {
            let _ = fs::remove_file(empty);
        }
    }
    written?;
    if let Ok(rights) = rights {
        let _ = fs::set_permissions(path, rights);
    }
    Ok(())
}

/// Go's 0644 less the umask, which only a file that is made can tell without changing it for the
/// whole program. The file stays, empty, for [`write`] to replace.
#[cfg(unix)]
fn rights_of_a_new_file(path: &Path) -> std::io::Result<fs::Permissions> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut made = fs::OpenOptions::new();
    let made = made.append(true).create(true).mode(0o644).open(path)?;
    Ok(made.metadata()?.permissions())
}

#[cfg(all(test, unix))]
mod tests {
    use super::write_by;

    #[test]
    fn a_failed_export_leaves_no_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let full = || Err(std::io::Error::other("the disk is full"));
        let (new, link) = (dir.path().join("mine.yml"), dir.path().join("link.yml"));
        std::os::unix::fs::symlink("behind.yml", &link).unwrap();
        write_by(&new, full).unwrap_err();
        write_by(&link, full).unwrap_err();
        assert!(!new.exists() && !dir.path().join("behind.yml").exists());
        assert!(link.is_symlink());

        // One that was there stays, also when it is empty.
        std::fs::write(&new, "").unwrap();
        write_by(&new, full).unwrap_err();
        assert!(new.exists());
    }
}
