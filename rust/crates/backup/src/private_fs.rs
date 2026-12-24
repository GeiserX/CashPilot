//! Private file and directory creation shared by server, worker, and Desktop.
//!
//! - On Unix: files are created with `O_CREAT | O_EXCL` (`create_new(true)`) and mode `0o600`,
//!   and directories with mode `0o700` (refusing symlinks and tightening an existing directory).
//! - On Windows: files are created with `CreateFileW` (`CREATE_NEW`) and a protected owner-only
//!   DACL `D:P(A;;FA;;;<SID>)` read back and verified before returning; directories are created
//!   with a protected owner-only DACL `D:P(A;OICI;FA;;;<SID>)` and reparse points are refused.

use std::fs::{self, File};
use std::io;
use std::path::Path;

#[cfg(windows)]
#[path = "private_fs_windows.rs"]
mod windows;

/// The new private file's access rules could not be confirmed private.
#[derive(Debug)]
pub struct ArchivePermissionsError(pub String);

impl std::fmt::Display for ArchivePermissionsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ArchivePermissionsError {}

/// Create a private file without overwriting an existing one:
/// mode `0o600` on Unix, or a verified protected owner-only DACL on Windows.
#[cfg(not(windows))]
pub fn create_private_file(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Create a private file without overwriting an existing one:
/// a protected DACL for the current user only, set at creation and read back before returning.
#[cfg(windows)]
pub fn create_private_file(path: &Path) -> io::Result<File> {
    windows::create_archive(path)
}

/// Ensure `dir` exists as a private directory (never following a symlink/reparse point at `dir`):
/// mode `0o700` on Unix. On Windows a new directory gets a protected owner-only DACL; one that
/// already exists keeps its own rules, and each file in it is private by itself
/// ([`create_private_file`]).
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if is_link_or_reparse(&meta) || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "private directory path is not a plain directory",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            return Ok(());
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    #[cfg(windows)]
    {
        if let Some(parent) = dir.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        windows::create_private_dir(dir)
    }

    #[cfg(not(windows))]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        let meta = fs::symlink_metadata(dir)?;
        if is_link_or_reparse(&meta) || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private directory path is not a plain directory",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}

fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn create_private_dir_and_file_enforce_modes_and_refuse_symlink() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("restore-uploads");
        create_private_dir(&dir).unwrap();
        assert_eq!(
            fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let file_path = dir.join("upload-1");
        let _f = create_private_file(&file_path).unwrap();
        assert_eq!(
            fs::symlink_metadata(&file_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // O_EXCL refuses to overwrite an existing file.
        assert_eq!(
            create_private_file(&file_path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );

        // Symlink at dir path is refused.
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let link = root.path().join("link-dir");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert_eq!(
            create_private_dir(&link).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
