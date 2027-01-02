//! B04 `ChooseRestoreFile`, B06 `UnfinishedRestores`, B07 `DiscardPartialRestore`.
//! Port of Go `restore_binding.go` (CashPilot-Desktop 9aeb83bc).
//!
//! Settings > Restore from a backup puts a node identity or wallet back on this machine
//! from a `.cpbackup` file. The rules are the web's: it only creates, it takes
//! passphrase files only, a file this app did not export needs the service's name
//! typed, and one identity runs on one machine. `ChooseRestoreFile` reads the file and
//! says what a restore would do; `RestoreStateBackup` (B05, B17c) then redeems the
//! single-use token it returns.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use cashpilot_backup::{BackupError, BundleHeader, MODE_PASSPHRASE};
use cashpilot_desktop_app::i18n::t;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::host::{AppContext, BackupServices, Dialogs, FileFilter, OpenDialog};
use crate::split::MAX_STATE_BYTES;
use crate::state::BindingError;
use crate::status::{hex, rfc3339};
use crate::store;

/// How long a chosen file stays usable: 15 minutes (Go `restoreFileTTL`).
pub const RESTORE_FILE_TTL_SECS: i64 = 15 * 60;

/// The largest file a restore reads (Go `MaxBundleBytes`).
pub const MAX_BUNDLE_BYTES: u64 = MAX_STATE_BYTES as u64 + (1 << 20);

/// One volume a restore creates (Go `RestoreVolume`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreVolume {
    pub target: String,
    pub volume: String,
}

/// What restoring the chosen file would do on this machine (Go `RestorePreview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreview {
    pub token: String,
    pub file: String,
    pub slug: String,
    pub service: String,
    pub bytes: usize,
    #[serde(rename = "sha256")]
    pub sha256: String,
    pub known: bool,
    pub made_on: String,
    pub container: String,
    /// `null` when the restore creates no volume, as Go's nil slice.
    pub creates: Option<Vec<RestoreVolume>>,
    pub ok: bool,
    pub why: String,
    /// `null` when the fleet list could not be read, as Go's nil slice.
    pub runs_on: Option<Vec<String>>,
    pub needs_name: bool,
}

/// A restore that is running or did not finish (Go `UnfinishedRestore`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnfinishedRestore {
    pub slug: String,
    pub service: String,
    pub volumes: Vec<String>,
    pub started_at: String,
}

/// A file the user chose and the preview checked: only its path and SHA-256 are
/// kept, and the restore reads it again (Go `restoreFile`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenFile {
    pub path: String,
    pub sha256: String,
    pub slug: String,
    pub chosen: i64,
}

/// The chosen files by single-use token (Go `a.restoreFiles` under `a.restoreMu`).
#[derive(Debug, Default)]
pub struct RestoreFiles {
    files: Mutex<BTreeMap<String, ChosenFile>>,
}

impl RestoreFiles {
    fn drop_expired(files: &mut BTreeMap<String, ChosenFile>, now: i64) {
        files.retain(|_, f| now - f.chosen <= RESTORE_FILE_TTL_SECS);
    }

    fn insert(&self, token: String, file: ChosenFile, now: i64) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        Self::drop_expired(&mut files, now);
        files.insert(token, file);
    }

    /// Redeem `token` once (Go `RestoreStateBackup`'s lookup): a second press, or a
    /// retry after a failure, chooses the file again.
    pub fn take(&self, token: &str, now: i64) -> Option<ChosenFile> {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        Self::drop_expired(&mut files, now);
        files.remove(token)
    }
}

/// Go's wording when a header does not read (Go `splitBundle`, bundle.go:193). Go
/// checks the length prefix, the JSON and the magic, then the version, so a header
/// with the right magic and another version is "unsupported" even when the shared
/// crate refused it for a field a newer version may lack.
pub fn header_error(bundle: &[u8], e: &BackupError) -> String {
    if let BackupError::UnsupportedVersion(v) = e {
        return format!("backup: unsupported backup version {v}");
    }
    let version = bundle
        .get(..4)
        .map(|n| u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize)
        .filter(|&n| n > 0)
        .and_then(|n| bundle.get(4..4usize.checked_add(n)?))
        .and_then(|h| serde_json::from_slice::<Value>(h).ok())
        .filter(|h| h.get("magic").and_then(Value::as_str) == Some("CASHPILOT-BACKUP"))
        // Go leaves a missing or null version at 0; any other non-integer fails to decode.
        .and_then(|h| match h.get("version") {
            None | Some(Value::Null) => Some(0),
            Some(v) => v.as_i64(),
        });
    match version {
        Some(v) if v != 1 => format!("backup: unsupported backup version {v}"),
        _ => "backup: not a CashPilot Club backup file".to_owned(),
    }
}

/// Read a backup file with Go's size cap (Go `statebackup.ReadBundleFile`).
pub fn read_bundle_file(path: &Path) -> Result<Vec<u8>, String> {
    const TOO_LARGE: &str = "backup: this file is larger than any backup CashPilot Club makes";
    let f = fs::File::open(path).map_err(|e| format!("could not open the backup file: {e}"))?;
    if f.metadata().is_ok_and(|m| m.len() > MAX_BUNDLE_BYTES) {
        return Err(TOO_LARGE.to_owned());
    }
    let mut data = Vec::new();
    f.take(MAX_BUNDLE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("could not read the backup file: {e}"))?;
    if data.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(TOO_LARGE.to_owned());
    }
    Ok(data)
}

/// A string field of the header's metadata, or "" (Go `MetadataString`).
pub fn metadata_string(header: &BundleHeader, key: &str) -> String {
    header
        .metadata
        .as_ref()
        .and_then(|m| m.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Read a backup file, refuse one that is not a passphrase file, and return it with
/// its header and SHA-256 (Go `readRestoreFile`).
pub fn read_restore_file(
    locale: &str,
    path: &Path,
) -> Result<(Vec<u8>, BundleHeader, String), String> {
    let data = read_bundle_file(path)?;
    let header = cashpilot_backup::read_header(&data).map_err(|e| header_error(&data, &e))?;
    if header.mode != MODE_PASSPHRASE {
        return Err(t(locale, "go.app.restore.error.sealedToKey", &[]));
    }
    let sum = hex(&Sha256::digest(&data));
    Ok((data, header, sum))
}

/// Whether a restore needs the service's name typed (Go `needsName`).
pub fn needs_name(known: bool, runs_on: &[String]) -> bool {
    !known || !runs_on.is_empty()
}

/// Whether this app exported this exact file, of this service (Go `exportedHere`).
fn exported_here(app: &impl AppContext, sum: &str, slug: &str) -> Result<bool, String> {
    match app.with_conn(|c| store::exported_backup(c, sum)) {
        Ok(Ok(found)) => Ok(found.as_deref() == Some(slug)),
        Ok(Err(e)) => Err(format!(
            "{}: {e}",
            t(&app.locale(), "go.app.restore.error.readExported", &[])
        )),
        Err(e) => Err(format!(
            "{}: {e}",
            t(&app.locale(), "go.app.restore.error.readExported", &[])
        )),
    }
}

/// The fleet machines that report `slug`, sorted (Go `fleetRunning`). A list that
/// cannot be read is an error, never an empty fleet.
fn fleet_running(app: &impl AppContext, slug: &str) -> Result<Vec<String>, String> {
    let devices = app.with_conn(store::fleet_devices)??;
    let mut names: Vec<String> = devices
        .into_iter()
        .filter(|d| d.services.iter().any(|s| s.trim() == slug))
        .map(|d| d.name.trim().to_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// Why `slug` cannot be restored here now ("" when it can), and which fleet machines
/// run it, `None` when the fleet list could not be read (Go `restoreCheck`).
pub fn restore_check(
    app: &impl AppContext,
    services: &dyn BackupServices,
    slug: &str,
    known: bool,
    made_on: &str,
) -> Result<(String, Option<Vec<String>>), String> {
    let locale = app.locale();
    let creds = app.credentials(slug)?;
    let fleet = fleet_running(app, slug);
    let why = services.restore_refusal(slug, &creds)?;
    if !why.is_empty() {
        return Ok((why, fleet.ok()));
    }
    let runs_on = match fleet {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                t(
                    &locale,
                    "go.app.restore.why.fleetUnread",
                    &[("name", &services.service_name(slug)), ("error", &e)],
                ),
                None,
            ));
        }
    };
    let made_on = made_on.trim();
    if known || made_on.is_empty() {
        return Ok((String::new(), Some(runs_on)));
    }
    if let Some(name) = runs_on.iter().find(|n| n.eq_ignore_ascii_case(made_on)) {
        let why = t(
            &locale,
            "go.app.restore.why.stillRuns",
            &[("machine", name), ("name", &services.service_name(slug))],
        );
        return Ok((why, Some(runs_on)));
    }
    Ok((String::new(), Some(runs_on)))
}

fn restore_token() -> Result<String, String> {
    let mut b = [0u8; 18];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(hex(&b))
}

/// B04: ask for a `.cpbackup` file and say what restoring it would do (Go
/// `ChooseRestoreFile`). `Ok(None)` when the dialog was dismissed. Nothing secret is
/// asked for yet: a file sealed to a key is refused here.
pub fn choose_restore_file(
    app: &impl AppContext,
    services: &dyn BackupServices,
    dialogs: &dyn Dialogs,
    files: &RestoreFiles,
) -> Result<Option<RestorePreview>, BindingError> {
    app.ready().map_err(BindingError::msg)?;
    let locale = app.locale();
    let path = dialogs
        .open(&OpenDialog {
            title: t(&locale, "go.app.restore.chooseTitle", &[]),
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
        return Ok(None);
    }
    let (data, header, sum) =
        read_restore_file(&locale, Path::new(&path)).map_err(BindingError::msg)?;
    let slug = metadata_string(&header, "slug");
    let targets = services.restore_volumes(&slug).map_err(BindingError::msg)?;
    let creates: Vec<RestoreVolume> = targets
        .into_iter()
        .map(|(target, volume)| RestoreVolume { target, volume })
        .collect();
    let file = Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let known = exported_here(app, &sum, &slug).map_err(BindingError::msg)?;
    let made_on = metadata_string(&header, "worker");
    let (why, runs_on) =
        restore_check(app, services, &slug, known, &made_on).map_err(BindingError::msg)?;
    let token = restore_token().map_err(BindingError::msg)?;
    let preview = RestorePreview {
        token: token.clone(),
        file,
        service: services.service_name(&slug),
        slug: slug.clone(),
        bytes: data.len(),
        sha256: sum.clone(),
        known,
        made_on,
        container: format!("cashpilot-{slug}"),
        creates: (!creates.is_empty()).then_some(creates),
        ok: why.is_empty(),
        needs_name: needs_name(known, runs_on.as_deref().unwrap_or_default()),
        why,
        runs_on,
    };
    let now = app.now();
    files.insert(
        token,
        ChosenFile {
            path,
            sha256: sum,
            slug,
            chosen: now,
        },
        now,
    );
    Ok(Some(preview))
}

/// B06: the restores that are running or did not finish (Go `UnfinishedRestores`).
/// While one is listed, Deploy and Start refuse its service.
pub fn unfinished_restores(
    app: &impl AppContext,
    services: &dyn BackupServices,
) -> Result<Vec<UnfinishedRestore>, BindingError> {
    app.ready().map_err(BindingError::msg)?;
    let holds = services.unfinished_restores().map_err(BindingError::msg)?;
    Ok(holds
        .into_iter()
        .map(|h| UnfinishedRestore {
            service: services.service_name(&h.slug),
            volumes: h.volumes.keys().cloned().collect(),
            started_at: rfc3339(h.started_at),
            slug: h.slug,
        })
        .collect())
}

/// B07: delete what an unfinished restore of `slug` left: its container and the
/// volumes the restore made, never a volume another program put under the same name
/// (Go `DiscardPartialRestore`). Deploy and Start then accept the service again.
pub fn discard_partial_restore(
    app: &impl AppContext,
    services: &dyn BackupServices,
    slug: &str,
) -> Result<(), BindingError> {
    app.ready().map_err(BindingError::msg)?;
    if let Err(err) = services.discard_restore(slug) {
        app.emit_error("restore", &err);
        return Err(BindingError::msg(err));
    }
    Ok(())
}
