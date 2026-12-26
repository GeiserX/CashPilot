//! B01 `ConfirmStateBackup`, B02 `UndoStateBackup`, B03 `ExportStateBackup`, and the
//! card rows they feed. Port of Go `state_backup_binding.go` (CashPilot-Desktop 9aeb83bc).
//!
//! Some services keep a node identity, a keystore or a wallet on this machine's disk
//! and nowhere else. These bindings let the user say they keep a copy, take that back,
//! or save an encrypted copy (`.cpbackup`) where they choose.

use std::fs;
use std::io::Write;
use std::path::Path;

use cashpilot_backup::{MIN_PASSPHRASE_LENGTH, SealTarget};
use cashpilot_desktop_app::i18n::t;
use cashpilot_desktop_runtime::crypto::create_private_file;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::host::{AppContext, BackupServices, Dialogs, FileFilter, SaveDialog};
use crate::split::split_archives;
use crate::status::{Row, hex, judge, rfc3339, yyyymmdd};
use crate::store;

/// A binding's error: the message the window shows, and the path of a file the
/// binding did write before it failed (Go returns both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingError {
    pub message: String,
    pub path: Option<String>,
}

impl BindingError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            path: None,
        }
    }

    fn at(path: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            path: Some(path.to_owned()),
        }
    }
}

impl std::fmt::Display for BindingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BindingError {}

#[derive(Debug)]
pub(crate) struct WriteStateBackupError {
    pub(crate) source: std::io::Error,
    /// The file has its name already.
    pub(crate) committed: bool,
}

impl std::fmt::Display for WriteStateBackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for WriteStateBackupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn written(result: Result<(), String>) -> Result<(), BindingError> {
    result.map_err(BindingError::msg)
}

/// The card's rows: every deployed service (`slugs`) whose catalog entry has critical
/// volumes, with whether its backup is confirmed (Go `stateBackups`).
pub fn state_backup_rows(
    app: &impl AppContext,
    services: &dyn BackupServices,
    slugs: &[String],
) -> Vec<Row> {
    let now = app.now();
    let mut rows = Vec::new();
    for slug in slugs {
        let volumes = services.critical_volumes(slug);
        if volumes.is_empty() {
            continue;
        }
        let live = services.state_fingerprint(slug).unwrap_or_default();
        // Unknown means "not confirmed", never "confirmed".
        let found = app
            .with_conn(|c| store::state_backup(c, slug))
            .ok()
            .and_then(Result::ok)
            .flatten();
        let mut row = Row {
            slug: slug.clone(),
            name: services.service_name(slug),
            volumes,
            state: judge(found.as_ref(), &live, now).to_owned(),
            confirmed_at: String::new(),
            method: String::new(),
            tracks_changes: !live.is_empty(),
        };
        if let Some(found) = found {
            row.confirmed_at = found
                .confirmed_at
                .map(rfc3339)
                .unwrap_or_else(|| "0001-01-01T00:00:00Z".to_owned());
            row.method = found.method;
        }
        rows.push(row);
    }
    rows
}

/// Refuse a service that is not deployed here or keeps nothing irreplaceable: a
/// confirmation of either would be a confirmation of nothing (Go `backupTarget`).
fn backup_target(
    app: &impl AppContext,
    services: &dyn BackupServices,
    slug: &str,
) -> Result<(), BindingError> {
    let locale = app.locale();
    if services.critical_volumes(slug).is_empty() {
        return Err(BindingError::msg(t(
            &locale,
            "go.app.backup.error.nothingToBackUp",
            &[("slug", slug)],
        )));
    }
    match app.with_conn(|c| store::is_deployed(c, slug)) {
        Ok(Ok(true)) => Ok(()),
        _ => Err(BindingError::msg(t(
            &locale,
            "go.app.backup.error.notDeployed",
            &[("slug", slug)],
        ))),
    }
}

/// B01: record the user's word that `slug`'s state is backed up, with the fingerprint
/// it has now, so a new volume later voids it (Go `ConfirmStateBackup`).
pub fn confirm_state_backup(
    app: &impl AppContext,
    services: &dyn BackupServices,
    slug: &str,
) -> Result<(), BindingError> {
    app.ready().map_err(BindingError::msg)?;
    backup_target(app, services, slug)?;
    let live = services.state_fingerprint(slug).unwrap_or_default();
    let now = app.now();
    written(app.write(|tx| store::confirm_state_backup(tx, slug, &live, "manual", now)))
}

/// B02: take a confirmation back (Go `UndoStateBackup`).
pub fn undo_state_backup(app: &impl AppContext, slug: &str) -> Result<(), BindingError> {
    app.ready().map_err(BindingError::msg)?;
    written(app.write(|tx| store::clear_state_backup(tx, slug)))
}

/// Go `unsafeFileChars.ReplaceAllString(host, "-")` then `strings.Trim(.., "-")`,
/// and "desktop" when nothing is left.
pub fn backup_file_host(hostname: &str) -> String {
    let mut out = String::new();
    let mut in_run = false;
    for c in hostname.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "desktop".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// What an export may confirm, from the fingerprint of the container the archive was
/// read from ("" when unknown) and the one the service has once the file is saved
/// (Go `exportedStateID`). Returns the state id to record and whether to confirm.
pub fn exported_state_id(read: &str, now: Result<&str, ()>) -> (String, bool) {
    let read_known = !read.is_empty();
    let now_known = matches!(now, Ok(n) if !n.is_empty());
    match (read_known, now_known) {
        (true, true) => (read.to_owned(), Ok(read) == now),
        (false, false) => (String::new(), true),
        _ => (String::new(), false),
    }
}

/// Write beside the chosen file, so a failed write leaves an earlier backup intact.
/// The file and then its folder entry are synced before this returns (Go
/// `writeStateBackupFile`).
pub fn write_state_backup_file(path: &Path, bundle: &[u8]) -> std::io::Result<()> {
    write_state_backup_file_with(path, bundle, sync_dir)
        .map_err(|e| std::io::Error::new(e.source.kind(), e))
}

pub(crate) fn write_state_backup_file_with(
    path: &Path,
    bundle: &[u8],
    sync: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<(), WriteStateBackupError> {
    write_beside(path, bundle, create_private_file, sync)
}

/// `create` makes the new file before a byte is in it: a backup and an income export for the user
/// only. The rename keeps that access, whatever the folder hands down and whoever could read the
/// earlier file.
pub(crate) fn write_beside(
    path: &Path,
    bundle: &[u8],
    create: impl FnOnce(&Path) -> std::io::Result<fs::File>,
    sync: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<(), WriteStateBackupError> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|e| WriteStateBackupError {
        source: std::io::Error::other(e.to_string()),
        committed: false,
    })?;
    let tmp = dir.join(format!(".cashpilot-backup-{}", hex(&suffix)));
    let mut committed = false;
    let result = (|| -> std::io::Result<()> {
        let mut f = create(&tmp)?;
        f.write_all(bundle)?;
        sync_whole(&f)?;
        drop(f);
        fs::rename(&tmp, path)?;
        committed = true;
        sync(dir)
    })();
    let _ = fs::remove_file(&tmp);
    result.map_err(|source| WriteStateBackupError { source, committed })
}

/// Go `File.Sync`: some network shares do not know the full sync of macOS, and there the
/// plain one is all that can be had.
fn sync_whole(file: &fs::File) -> std::io::Result<()> {
    let full = file.sync_all();
    #[cfg(target_os = "macos")]
    let full = or_plain_sync(full, || Ok(rustix::fs::fsync(file)?));
    full
}

#[cfg(target_os = "macos")]
fn or_plain_sync(
    full: std::io::Result<()>,
    plain: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    match full {
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::NOTSUP.raw_os_error()) => plain(),
        done => done,
    }
}

#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    synced_as_far_as_possible(sync_whole(&fs::File::open(dir)?))
}

/// Go `syncDirWith`: a network share, FUSE or FAT may have no sync for a folder. Then there
/// is nothing more to persist with, as on Windows. Any other error stays one.
#[cfg(unix)]
fn synced_as_far_as_possible(synced: std::io::Result<()>) -> std::io::Result<()> {
    use rustix::io::Errno;
    let none = [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS];
    match synced {
        Err(e)
            if none
                .iter()
                .any(|n| e.raw_os_error() == Some(n.raw_os_error())) =>
        {
            Ok(())
        }
        done => done,
    }
}

/// Go `state_backup_dirsync_windows.go`: Windows has no directory sync; the rename is
/// already durable once the file was synced.
#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// B03: save an encrypted backup of `slug`'s critical volumes where the user chooses,
/// which counts as a confirmation (Go `ExportStateBackup`). Exactly one of `passphrase`
/// (12+ characters, typed twice) or `recipient_public_key` (X25519, hex) is given.
/// Neither is kept or logged. Returns the path written, or "" when the dialog was
/// dismissed.
pub fn export_state_backup(
    app: &impl AppContext,
    services: &dyn BackupServices,
    dialogs: &dyn Dialogs,
    slug: &str,
    passphrase: &str,
    passphrase_repeat: &str,
    recipient_public_key: &str,
) -> Result<String, BindingError> {
    app.ready().map_err(BindingError::msg)?;
    let locale = app.locale();
    let recipient = recipient_public_key.trim();
    if passphrase.is_empty() == recipient.is_empty() {
        return Err(BindingError::msg(t(
            &locale,
            "go.app.backup.error.oneSecret",
            &[],
        )));
    }
    if !passphrase.is_empty() {
        // A typo gives a file nobody can open. Compared, never echoed.
        if !bool::from(passphrase.as_bytes().ct_eq(passphrase_repeat.as_bytes())) {
            return Err(BindingError::msg(t(
                &locale,
                "go.app.backup.error.passphrasesDiffer",
                &[],
            )));
        }
        if passphrase.chars().count() < MIN_PASSPHRASE_LENGTH {
            return Err(BindingError::msg(cashpilot_desktop_app::i18n::t_params(
                &locale,
                "go.app.backup.error.passphraseShort",
                &serde_json::json!({ "n": MIN_PASSPHRASE_LENGTH }),
            )));
        }
    }
    backup_target(app, services, slug)?;

    let now = app.now();
    let host = backup_file_host(&app.hostname());
    let path = dialogs
        .save(&SaveDialog {
            title: t(&locale, "go.app.backup.saveTitle", &[]),
            default_filename: format!("cashpilot-{slug}-{host}-{}.cpbackup", yyyymmdd(now)),
            can_create_directories: true,
            filters: vec![FileFilter {
                display_name: t(
                    &locale,
                    "go.app.backup.filter",
                    &[("pattern", "*.cpbackup")],
                ),
                pattern: "*.cpbackup".to_owned(),
            }],
        })
        .map_err(BindingError::msg)?;
    if path.trim().is_empty() {
        return Ok(String::new());
    }

    let read = services.read_state(slug).map_err(BindingError::msg)?;
    // Run the restore's own checks now, while the user can still act.
    if let Err(err) = split_archives(&read.payload) {
        return Err(BindingError::msg(format!(
            "{}: {err}",
            t(&locale, "go.app.backup.error.wouldRefuse", &[])
        )));
    }
    let mut metadata = Map::new();
    metadata.insert("slug".to_owned(), Value::String(slug.to_owned()));
    metadata.insert("worker".to_owned(), Value::String(app.hostname()));
    metadata.insert(
        "targets".to_owned(),
        Value::Array(read.targets.iter().cloned().map(Value::String).collect()),
    );
    let target = if passphrase.is_empty() {
        SealTarget::RecipientPublicKeyHex(recipient)
    } else {
        SealTarget::Passphrase(passphrase)
    };
    let bundle = cashpilot_backup::seal(&read.payload, target, metadata)
        .map_err(|e| BindingError::msg(format!("backup: {e}")))?;
    if let Err(err) = write_state_backup_file(Path::new(&path), &bundle) {
        let path_error = err
            .get_ref()
            .and_then(|source| source.downcast_ref::<WriteStateBackupError>())
            .is_some_and(|source| source.committed);
        let error = format!(
            "{}: {err}",
            t(&locale, "go.app.backup.error.saveFailed", &[])
        );
        return Err(if path_error {
            BindingError::at(&path, error)
        } else {
            BindingError::msg(error)
        });
    }
    // A restore of this exact file needs no typed service name: this app made it.
    let sum = hex(&Sha256::digest(&bundle));
    if let Err(err) = written(app.write(|tx| store::record_exported_backup(tx, &sum, slug, now))) {
        return Err(BindingError::at(
            &path,
            format!(
                "{}: {err}",
                t(
                    &locale,
                    "go.app.backup.error.recordFailed",
                    &[("path", &path)]
                )
            ),
        ));
    }
    let now_fp = services.state_fingerprint(slug);
    let (state_id, confirmable) =
        exported_state_id(&read.fingerprint, now_fp.as_deref().map_err(|_| ()));
    if !confirmable {
        // The file is good and stays, but the service now runs on other state.
        return Err(BindingError::at(
            &path,
            t(
                &locale,
                "go.app.backup.error.confirmFailed",
                &[("path", &path)],
            ),
        ));
    }
    if let Err(err) =
        written(app.write(|tx| store::confirm_state_backup(tx, slug, &state_id, "export", now)))
    {
        return Err(BindingError::at(
            &path,
            format!(
                "{}: {err}",
                t(
                    &locale,
                    "go.app.backup.error.confirmFailed",
                    &[("path", &path)]
                )
            ),
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::write_state_backup_file_with;
    use std::io;

    #[test]
    fn post_rename_sync_failure_reports_a_committed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.cpbackup");
        let result = write_state_backup_file_with(&path, b"bundle", |_| {
            Err(io::Error::other("directory sync failed"))
        });
        let err = result.unwrap_err();
        assert!(err.committed);
        assert_eq!(std::fs::read(&path).unwrap(), b"bundle");
    }

    /// The disk is full, or the drive is gone: neither the earlier file nor the folder shows it.
    #[test]
    fn a_write_that_fails_half_way_keeps_the_earlier_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.cpbackup");
        std::fs::write(&path, "earlier").unwrap();
        let refuses_bytes = |new: &std::path::Path| {
            super::create_private_file(new)?;
            std::fs::File::open(new)
        };
        let error = super::write_beside(&path, b"bundle", refuses_bytes, |_| Ok(())).unwrap_err();
        assert!(!error.committed);
        assert_eq!(std::fs::read(&path).unwrap(), b"earlier");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_a_sync_is_no_failure_and_a_broken_disk_is_one() {
        use super::synced_as_far_as_possible;
        use rustix::io::Errno;
        let answer = |code: Errno| {
            synced_as_far_as_possible(Err(io::Error::from_raw_os_error(code.raw_os_error())))
        };
        for none in [Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS] {
            answer(none).unwrap();
        }
        for broken in [Errno::IO, Errno::NOSPC, Errno::ACCESS] {
            assert_eq!(
                answer(broken).unwrap_err().raw_os_error(),
                Some(broken.raw_os_error())
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_share_without_the_full_sync_gets_the_plain_one() {
        use super::or_plain_sync;
        let error =
            |code: rustix::io::Errno| Err(io::Error::from_raw_os_error(code.raw_os_error()));
        let mut plain = 0;
        or_plain_sync(error(rustix::io::Errno::NOTSUP), || {
            plain += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(plain, 1);
        assert!(
            or_plain_sync(error(rustix::io::Errno::NOTSUP), || error(
                rustix::io::Errno::IO
            ))
            .is_err()
        );
        assert!(or_plain_sync(error(rustix::io::Errno::IO), || Ok(())).is_err());
    }
}
