//! Pairing credential storage with revisions, alternate slots, and the superseded marker (**K07**).
//!
//! Matches Go `internal/config/pairing.go`:
//! - `PublishPairing` stages the credential in the unused alternate slot (`upstream-pairing`
//!   vs `upstream-pairing-alt`) BEFORE updating `config.json` and `pairing.json`.
//! - Marks `config.json` (`pairingRevision`, `upstreamUrl`, `mode`) BEFORE writing
//!   `pairing.json`; if writing `pairing.json` fails, rolls back `config.json` (best effort)
//!   so a superseded revision stays superseded.
//! - `ReadPairingCredential(promote)` checks `config.json`'s `pairingRevision` marker and
//!   returns [`PairingStoreError::Superseded`] when it does not match `pairing.json`'s revision.
//! - `UpdatePairing(revision, f)` rejects stale revisions with [`PairingStoreError::Changed`]
//!   and revokes the credential if persisting a suspension fails.
//! - Retires `server-commands-firewall.json` (writing `{}` before deletion) on first publish.

use base64::Engine;
use cashpilot_desktop_app::{Keychain, KeychainBackendAdapter};
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, PAIRING_FILE, Pairing, PairingCredential,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT,
    FALLBACK_PAIRING, FALLBACK_PAIRING_ALT, KEYRING_SERVICE, Secret, write_secret,
};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MODE_LEAD: &str = "lead";
pub const MODE_FOLLOWER: &str = "follower";
const FIREWALL_PROMPT_FILE: &str = "server-commands-firewall.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingStoreError {
    /// Another writer published a newer revision concurrently.
    Changed,
    /// `config.json`'s `pairingRevision` marker does not match `pairing.json`'s revision.
    Superseded(Pairing),
    /// Keychain / fallback credential for the active revision is unavailable.
    CredentialUnavailable,
    /// Underlying I/O or serialization error.
    Io(String),
}

impl fmt::Display for PairingStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed => f.write_str("the pairing changed"),
            Self::Superseded(_) => f.write_str("an older version changed the pairing"),
            Self::CredentialUnavailable => {
                f.write_str("the key for the current pairing is unavailable")
            }
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PairingStoreError {}

/// Durable pairing and credential manager backed by `pairing.json`, `config.json`, and
/// B19a's [`Keychain`] trait (K07).
pub struct PairingStore<'a> {
    app_dir: PathBuf,
    keychain: &'a dyn Keychain,
    superseded_seen: Mutex<String>,
    fail_pairing_writes: Mutex<Option<String>>,
}

impl<'a> PairingStore<'a> {
    pub fn new(app_dir: impl Into<PathBuf>, keychain: &'a dyn Keychain) -> Self {
        Self {
            app_dir: app_dir.into(),
            keychain,
            superseded_seen: Mutex::new(String::new()),
            fail_pairing_writes: Mutex::new(None),
        }
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    pub fn pairing_path(&self) -> PathBuf {
        self.app_dir.join(PAIRING_FILE)
    }

    pub fn config_path(&self) -> PathBuf {
        self.app_dir.join(CONFIG_FILE)
    }

    /// Test hook: inject a failure on `pairing.json` writes to prove marker rollback.
    pub fn set_fail_pairing_writes(&self, err: Option<String>) {
        if let Ok(mut g) = self.fail_pairing_writes.lock() {
            *g = err;
        }
    }

    /// Read `pairing.json`. Returns `Ok(None)` when absent.
    pub fn read_pairing(&self) -> Result<Option<Pairing>, PairingStoreError> {
        let path = self.pairing_path();
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PairingStoreError::Io(format!("read pairing.json: {e}"))),
        };
        let p: Pairing = serde_json::from_str(&raw)
            .map_err(|e| PairingStoreError::Io(format!("invalid pairing.json: {e}")))?;
        if p.revision.is_empty() {
            return Err(PairingStoreError::Io("invalid pairing revision".to_owned()));
        }
        Ok(Some(p))
    }

    /// Check whether `config.json` lacks `p.revision`'s marker (`pairingRevision`).
    pub fn is_superseded(&self, p: &Pairing) -> bool {
        let mut seen = self
            .superseded_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match self.marker_on_disk() {
            Some(marker) => {
                if marker != p.revision {
                    *seen = p.revision.clone();
                    true
                } else {
                    if *seen == p.revision {
                        seen.clear();
                    }
                    false
                }
            }
            None => *seen == p.revision,
        }
    }

    fn marker_on_disk(&self) -> Option<String> {
        let raw = fs::read_to_string(self.config_path()).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        Some(
            val.get("pairingRevision")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
        )
    }

    fn credential_slot(&self, p: &Pairing) -> (&'static str, &'static str, PathBuf) {
        if p.alternate {
            (
                ACCOUNT_PAIRING_ALT,
                FALLBACK_PAIRING_ALT,
                self.app_dir.join(FALLBACK_PAIRING_ALT),
            )
        } else {
            (
                ACCOUNT_PAIRING,
                FALLBACK_PAIRING,
                self.app_dir.join(FALLBACK_PAIRING),
            )
        }
    }

    fn save_credential(
        &self,
        p: &Pairing,
        cred: &PairingCredential,
    ) -> Result<(), PairingStoreError> {
        let (account, fallback_name, _fallback) = self.credential_slot(p);
        let raw = serde_json::to_string(cred)
            .map_err(|e| PairingStoreError::Io(format!("encode pairing credential: {e}")))?;
        let adapter = KeychainBackendAdapter(self.keychain);
        write_secret(
            &adapter,
            &self.app_dir,
            account,
            fallback_name,
            &Secret::new(raw),
        )
        .map_err(PairingStoreError::Io)
    }

    fn clear_credential(&self, p: &Pairing) {
        let (account, _fallback_name, fallback) = self.credential_slot(p);
        let _ = self.keychain.delete(KEYRING_SERVICE, account);
        let _ = fs::remove_file(&fallback);
    }

    /// Go `lockPairing` (`pairing.go:43-50`): wait up to 10 s for `pairing.json.lock`,
    /// polling, and fail rather than wait forever.
    fn lock_pairing(&self) -> Result<fs::File, PairingStoreError> {
        fs::create_dir_all(&self.app_dir)
            .map_err(|e| PairingStoreError::Io(format!("create app_dir: {e}")))?;
        let lock_path = self.app_dir.join(format!("{PAIRING_FILE}.lock"));
        file_lock::acquire_blocking(&lock_path, file_lock::LOCK_WAIT)
            .map_err(|e| PairingStoreError::Io(format!("could not lock the pairing: {e}")))
    }

    fn write_pairing_atomic(&self, p: &Pairing) -> Result<(), PairingStoreError> {
        if let Ok(g) = self.fail_pairing_writes.lock()
            && let Some(ref msg) = *g
        {
            return Err(PairingStoreError::Io(msg.clone()));
        }
        let raw = serde_json::to_vec(p)
            .map_err(|e| PairingStoreError::Io(format!("encode pairing.json: {e}")))?;
        write_private_atomic(&self.pairing_path(), &raw)
            .map_err(|e| PairingStoreError::Io(format!("write pairing.json: {e}")))
    }

    fn mark_config(&self, p: &Pairing) -> Result<(String, String, String), PairingStoreError> {
        let cfg_lock =
            file_lock::acquire_blocking(&self.app_dir.join(CONFIG_LOCK_FILE), file_lock::LOCK_WAIT)
                .map_err(|e| PairingStoreError::Io(format!("lock config: {e}")))?;

        let res = (|| {
            let mut cfg = load_or_default_config(&self.config_path())?;
            let prev = (
                cfg.pairing_revision.clone(),
                cfg.upstream_url.clone(),
                cfg.mode.clone(),
            );
            cfg.pairing_revision = p.revision.clone();
            cfg.upstream_url = p.server_url.clone();
            cfg.mode = if p.server_url.is_empty() {
                MODE_LEAD.to_owned()
            } else {
                MODE_FOLLOWER.to_owned()
            };
            save_config(&self.config_path(), &cfg)?;
            if let Ok(mut seen) = self.superseded_seen.lock()
                && *seen == p.revision
            {
                seen.clear();
            }
            Ok(prev)
        })();

        let _ = cfg_lock.unlock();
        res
    }

    fn rollback_config_marker(&self, prev: (String, String, String)) {
        let Ok(cfg_lock) =
            file_lock::acquire_blocking(&self.app_dir.join(CONFIG_LOCK_FILE), file_lock::LOCK_WAIT)
        else {
            return;
        };
        if let Ok(mut cfg) = load_or_default_config(&self.config_path()) {
            cfg.pairing_revision = prev.0;
            cfg.upstream_url = prev.1;
            cfg.mode = prev.2;
            let _ = save_config(&self.config_path(), &cfg);
        }
        let _ = cfg_lock.unlock();
    }

    fn retire_firewall_prompt(&self) -> Result<bool, PairingStoreError> {
        let path = self.app_dir.join(FIREWALL_PROMPT_FILE);
        if !path.exists() {
            return Ok(false);
        }
        let lock_file = file_lock::acquire_blocking(
            &self.app_dir.join(format!("{FIREWALL_PROMPT_FILE}.lock")),
            file_lock::LOCK_WAIT,
        )
        .map_err(|e| PairingStoreError::Io(format!("lock firewall prompt: {e}")))?;
        let res = write_private_atomic(&path, b"{}")
            .map(|()| true)
            .map_err(|e| PairingStoreError::Io(format!("retire firewall prompt: {e}")));
        let _ = lock_file.unlock();
        res
    }

    /// Stage the new credential in the unused alternate slot, mark `config.json`, write
    /// `pairing.json`, and clear the previous slot (K07).
    pub fn publish_pairing(
        &self,
        previous_revision: &str,
        server_url: &str,
        remove_firewall: bool,
        mut cred: PairingCredential,
    ) -> Result<Pairing, PairingStoreError> {
        let lock = self.lock_pairing()?;
        let res = (|| {
            let current = self.read_pairing()?.unwrap_or_default();
            if current.revision != previous_revision {
                return Err(PairingStoreError::Changed);
            }
            let mut next = Pairing {
                revision: random_revision()?,
                server_url: server_url.to_owned(),
                suspended: false,
                alternate: !current.alternate,
                firewall_program: String::new(),
                remove_firewall: remove_firewall
                    || current.remove_firewall
                    || !current.firewall_program.is_empty(),
            };
            if previous_revision.is_empty() {
                let retired = self.retire_firewall_prompt()?;
                next.remove_firewall = next.remove_firewall || retired;
            }
            cred.revision = next.revision.clone();
            if !next.server_url.is_empty() || !cred.enrolment.is_empty() {
                self.save_credential(&next, &cred)?;
            }
            let prev_marker = self.mark_config(&next)?;
            if let Err(err) = self.write_pairing_atomic(&next) {
                self.rollback_config_marker(prev_marker);
                return Err(err);
            }
            // Go `pairing.go:114-127`: the previous slot is cleared every time (an empty
            // pairing's slot too), then the pre-revision credentials are retired.
            self.clear_credential(&current);
            if next.server_url.is_empty() && cred.enrolment.is_empty() {
                self.clear_credential(&next);
            }
            for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
                let _ = self.keychain.delete(KEYRING_SERVICE, account);
            }
            for name in [
                ".upstream_worker_key",
                ".upstream_worker_key.generation",
                ".upstream_enrolment_key",
            ] {
                let _ = fs::remove_file(self.app_dir.join(name));
            }
            if previous_revision.is_empty() {
                let _ = fs::remove_file(self.app_dir.join(FIREWALL_PROMPT_FILE));
            }
            Ok(next)
        })();
        let _ = lock.unlock();
        res
    }

    /// Read the active pairing and its matching credential.
    ///
    /// If `promote` is true and the credential was read from a fallback file while the
    /// pairing is not suspended, promotes it into the OS keychain and removes the fallback.
    pub fn read_pairing_credential(
        &self,
        promote: bool,
    ) -> Result<(Pairing, PairingCredential), PairingStoreError> {
        let lock = self.lock_pairing()?;
        let res = (|| {
            let Some(p) = self.read_pairing()? else {
                return Ok((
                    Pairing::default(),
                    PairingCredential {
                        revision: String::new(),
                        worker: String::new(),
                        enrolment: String::new(),
                    },
                ));
            };
            if self.is_superseded(&p) {
                return Err(PairingStoreError::Superseded(p));
            }
            // Go keeps the marker it last read in its long-lived Manager and checks
            // that copy when config.json cannot be read (`pairing.go:215-235`). This
            // store keeps no such copy, so an unreadable marker proves nothing: the
            // credential is not handed out, and the next read retries.
            if self.marker_on_disk().is_none() {
                return Err(PairingStoreError::Io(
                    "config.json cannot be read, so the pairing's marker cannot be checked"
                        .to_owned(),
                ));
            }
            let (account, _fallback_name, fallback) = self.credential_slot(&p);
            if let Ok(secret) = self.keychain.get(KEYRING_SERVICE, account)
                && let Ok(cred) = serde_json::from_str::<PairingCredential>(secret.expose())
                && cred.revision == p.revision
            {
                return Ok((p, cred));
            }
            match fs::read_to_string(&fallback) {
                Ok(raw) => {
                    let cred = serde_json::from_str::<PairingCredential>(&raw)
                        .map_err(|_| PairingStoreError::CredentialUnavailable)?;
                    if cred.revision != p.revision {
                        return Err(PairingStoreError::CredentialUnavailable);
                    }
                    if promote
                        && !p.suspended
                        && self
                            .keychain
                            .set(KEYRING_SERVICE, account, &Secret::new(raw))
                            .is_ok()
                    {
                        let _ = fs::remove_file(&fallback);
                    }
                    Ok((p, cred))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && p.server_url.is_empty() => {
                    Ok((
                        p,
                        PairingCredential {
                            revision: String::new(),
                            worker: String::new(),
                            enrolment: String::new(),
                        },
                    ))
                }
                Err(_) => Err(PairingStoreError::CredentialUnavailable),
            }
        })();
        let _ = lock.unlock();
        res
    }

    /// Update only the named revision. If persisting a newly suspended state fails, revokes
    /// the stored credential so it cannot continue authenticating.
    pub fn update_pairing(
        &self,
        revision: &str,
        change: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, PairingStoreError> {
        let lock = self.lock_pairing()?;
        let res = (|| {
            let current = self.read_pairing()?.ok_or(PairingStoreError::Changed)?;
            if revision.is_empty() || current.revision != revision {
                return Err(PairingStoreError::Changed);
            }
            let mut next = current.clone();
            change(&mut next).map_err(PairingStoreError::Io)?;
            if next == current {
                return Ok(next);
            }
            if let Err(err) = self.write_pairing_atomic(&next) {
                if next.suspended && !current.suspended {
                    self.clear_credential(&current);
                }
                return Err(err);
            }
            Ok(next)
        })();
        let _ = lock.unlock();
        res
    }

    /// Re-mark `revision` in `config.json` after a superseded read that kept the pairing.
    pub fn keep_pairing(&self, revision: &str) -> Result<(), PairingStoreError> {
        let lock = self.lock_pairing()?;
        let res = (|| {
            let current = self.read_pairing()?.ok_or(PairingStoreError::Changed)?;
            if revision.is_empty() || current.revision != revision {
                return Err(PairingStoreError::Changed);
            }
            let _ = self.mark_config(&current)?;
            Ok(())
        })();
        let _ = lock.unlock();
        res
    }
}

fn load_or_default_config(path: &Path) -> Result<DesktopConfig, PairingStoreError> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map_err(|e| PairingStoreError::Io(format!("parse config.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DesktopConfig::default()),
        Err(e) => Err(PairingStoreError::Io(format!("read config.json: {e}"))),
    }
}

fn save_config(path: &Path, cfg: &DesktopConfig) -> Result<(), PairingStoreError> {
    let raw = serde_json::to_vec_pretty(cfg)
        .map_err(|e| PairingStoreError::Io(format!("encode config.json: {e}")))?;
    write_private_atomic(path, &raw)
        .map_err(|e| PairingStoreError::Io(format!("write config.json: {e}")))
}

fn random_revision() -> Result<String, PairingStoreError> {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes)
        .map_err(|e| PairingStoreError::Io(format!("generate pairing revision: {e}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Go `PublishPairing("", "", true, config.PairingCredential{})` for the firewall
/// removal revision (`worker_api_firewall.go:267`, `:328`).
impl cashpilot_desktop_firewall::RemovalPublisher for PairingStore<'_> {
    fn publish_removal(&self) -> Result<(), String> {
        let empty = PairingCredential {
            revision: String::new(),
            worker: String::new(),
            enrolment: String::new(),
        };
        self.publish_pairing("", "", true, empty)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
