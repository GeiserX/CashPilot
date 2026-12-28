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
//!   and revokes the credential if persisting a suspension fails: the revision is
//!   recorded as revoked, so no source hands its credential out again, and this
//!   folder's copy is removed.
//! - Retires `server-commands-firewall.json` (writing `{}` before deletion) on first publish.
//!
//! Two rules go beyond Go, to fail closed:
//! - The OS keychain entries are shared by every data folder of one OS account. So this
//!   store never replaces or deletes a shared pairing entry. (Go's two pre-revision
//!   accounts are the exception: every publication deletes them, as Go does, once the new
//!   `pairing.json` reads back.) A credential it publishes
//!   goes to this folder's own fallback file, tagged with this folder's owner ID
//!   (`<client ID>@<folder path>`, the desktop app's format), and cleanup removes only
//!   this folder's files.
//! - A credential is used only when it is this pairing's revision and is proven to be
//!   this folder's: its owner tag is this folder's, or names this folder at a path it
//!   has left. An explicitly foreign tag is never used. An untagged credential (Go
//!   writes none) is taken once, by a migration that rewrites it into this folder's own
//!   file with the tag; after that the folder no longer depends on the shared entry.
//!   When the untagged credential is the shared entry, the migration runs under the
//!   account-wide keychain lock (after the folder locks, the desktop app's order) and
//!   re-reads the entry under it. It only copies: the untagged entry is never tagged,
//!   replaced or deleted, so a copied data folder with the same revision cannot take
//!   or remove another folder's credential.
//! - Every transaction holds `pairing.json.lock` and then this folder's
//!   `config.json.lock` (Go's order). The desktop app publishes while it holds the
//!   config lock, so holding it here too keeps the two writers from both accepting the
//!   same predecessor. Async callers take both locks on the async timer.

use base64::Engine;
use cashpilot_desktop_app::{BoxFuture, Keychain};
use cashpilot_desktop_firewall::fs_atomic::write_private_atomic;
use cashpilot_desktop_firewall::{PAIRING_LOCK_WAIT, file_lock};
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, InterruptedPublication, PAIRING_FILE, Pairing,
    PairingCredential, PendingCarryOver, StagedKeychainEntry, UNTAGGED_CREDENTIAL_ORIGIN,
    decide_interrupted_publication, interrupted_carry_over, pairing_json, remove_old_pairing_files,
    staged_by_go, staged_keychain_entry,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT,
    FALLBACK_PAIRING, FALLBACK_PAIRING_ALT, KEYRING_SERVICE,
};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub const MODE_LEAD: &str = "lead";
pub const MODE_FOLLOWER: &str = "follower";
const FIREWALL_PROMPT_FILE: &str = "server-commands-firewall.json";
/// The revision whose credential this folder revoked because its suspension could not
/// be saved. No credential is handed out for that revision from any source.
const REVOKED_FILE: &str = ".pairing-revoked";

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
    stop_after_marker: std::sync::atomic::AtomicBool,
}

impl<'a> PairingStore<'a> {
    pub fn new(app_dir: impl Into<PathBuf>, keychain: &'a dyn Keychain) -> Self {
        Self {
            app_dir: app_dir.into(),
            keychain,
            superseded_seen: Mutex::new(String::new()),
            fail_pairing_writes: Mutex::new(None),
            stop_after_marker: std::sync::atomic::AtomicBool::new(false),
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
    /// Compiled only for tests (the `test-hooks` feature), never into a release build.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_fail_pairing_writes(&self, err: Option<String>) {
        if let Ok(mut g) = self.fail_pairing_writes.lock() {
            *g = err;
        }
    }

    /// Test hook: end a publication right after it marks `config.json`, with no
    /// `pairing.json` write and no rollback, as a process killed between the two writes.
    /// Compiled only for tests (the `test-hooks` feature), never into a release build.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_stop_after_marker(&self, stop: bool) {
        self.stop_after_marker
            .store(stop, std::sync::atomic::Ordering::SeqCst);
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

    /// Stage `cred` in `p`'s slot: this folder's own fallback file only. The shared
    /// keychain entry may hold another data folder's credential, so it is never written
    /// here (see the module notes). With no owner ID to tag it with, the credential
    /// carries this build's origin instead, so a startup repair never takes it for a
    /// Go 2.x carry-over ([`staged_by_go`]).
    fn save_credential(
        &self,
        p: &Pairing,
        cred: &PairingCredential,
    ) -> Result<(), PairingStoreError> {
        let (_account, _fallback_name, fallback) = self.credential_slot(p);
        let owner = self.owner_id();
        let origin = if owner.is_empty() {
            UNTAGGED_CREDENTIAL_ORIGIN.to_owned()
        } else {
            String::new()
        };
        let raw = serde_json::to_string(&StoredCredential {
            revision: cred.revision.clone(),
            worker: cred.worker.clone(),
            enrolment: cred.enrolment.clone(),
            owner,
            origin,
        })
        .map_err(|e| PairingStoreError::Io(format!("encode pairing credential: {e}")))?;
        write_private_atomic(&fallback, raw.as_bytes())
            .map_err(|e| PairingStoreError::Io(format!("write pairing credential: {e}")))
    }

    /// This folder's owner ID for credential tags, `<client ID>@<folder path>`, the
    /// string `cashpilot_desktop_app::pairing_slot_owner_id` makes for an existing
    /// client ID. Empty when it cannot be proven: no `data/.client_id` yet, an
    /// unreadable one, or a folder path that is not UTF-8.
    ///
    /// Read-only, like the desktop app's own credential readers: it never creates the
    /// client ID and never takes `data/.client_id.lock`. The desktop app's lookup
    /// waits on that lock, with no bound, to sync an identity this process has not
    /// synced yet, and the callers here hold the pairing locks and may run on the async
    /// executor, where such a wait would outlast any cancel.
    fn owner_id(&self) -> String {
        self.checked_owner_id().unwrap_or_default()
    }

    /// [`Self::owner_id`], but an unreadable or invalid `data/.client_id` is an error
    /// rather than an unknown owner, for a caller that must change nothing then.
    fn checked_owner_id(&self) -> Result<String, PairingStoreError> {
        let id = match cashpilot_desktop_runtime::client_id::ClientIdentity::validate_existing(
            &self.app_dir,
        ) {
            Ok(Some(identity)) => identity.id,
            Ok(None) => return Ok(String::new()),
            Err(e) => {
                return Err(PairingStoreError::Io(format!(
                    "cannot check this folder's owner ID: {e}"
                )));
            }
        };
        // The desktop app's folder path: canonical, or absolute when it cannot be
        // resolved, and never a lossy conversion (two folders must not share a tag).
        let folder = fs::canonicalize(&self.app_dir)
            .or_else(|_| std::path::absolute(&self.app_dir))
            .ok()
            .and_then(|path| path.to_str().map(str::to_owned));
        Ok(match folder {
            Some(folder) if !id.is_empty() => format!("{id}@{folder}"),
            _ => String::new(),
        })
    }

    /// Remove `p`'s credential from this folder's own fallback file. The shared keychain
    /// entry is left alone: it may be another data folder's.
    fn clear_credential(&self, p: &Pairing) -> Result<(), PairingStoreError> {
        let (_account, _fallback_name, fallback) = self.credential_slot(p);
        match fs::remove_file(&fallback) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(PairingStoreError::Io(format!(
                "could not remove the pairing key: {e}"
            ))),
        }
    }

    /// Record that `revision`'s credential is revoked (see [`REVOKED_FILE`]).
    fn record_revoked(&self, revision: &str) -> Result<(), PairingStoreError> {
        write_private_atomic(&self.app_dir.join(REVOKED_FILE), revision.as_bytes())
            .map_err(|e| PairingStoreError::Io(format!("could not revoke the pairing key: {e}")))
    }

    /// Whether `revision`'s credential was revoked. A record that cannot be read hands
    /// out nothing: the next read tries again.
    fn is_revoked(&self, revision: &str) -> Result<bool, PairingStoreError> {
        match fs::read_to_string(self.app_dir.join(REVOKED_FILE)) {
            Ok(raw) => Ok(raw.trim() == revision),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(PairingStoreError::Io(format!(
                "could not read the pairing key's revocation: {e}"
            ))),
        }
    }

    fn lock_paths(&self) -> Result<(PathBuf, PathBuf), PairingStoreError> {
        fs::create_dir_all(&self.app_dir)
            .map_err(|e| PairingStoreError::Io(format!("create app_dir: {e}")))?;
        Ok((
            self.app_dir.join(format!("{PAIRING_FILE}.lock")),
            self.app_dir.join(CONFIG_LOCK_FILE),
        ))
    }

    /// Go `lockPairing` (`pairing.go:43-50`) and then the config lock: wait up to 10 s
    /// for each, polling, and fail rather than wait forever. For synchronous callers.
    fn lock_both(&self) -> Result<Locks, PairingStoreError> {
        let (pairing, config) = self.lock_paths()?;
        let pairing = file_lock::acquire_blocking(&pairing, file_lock::LOCK_WAIT)
            .map_err(|e| PairingStoreError::Io(format!("could not lock the pairing: {e}")))?;
        let config = file_lock::acquire_blocking(&config, file_lock::LOCK_WAIT)
            .map_err(|e| PairingStoreError::Io(format!("lock config: {e}")))?;
        Ok(Locks { pairing, config })
    }

    /// [`Self::lock_both`] on the async timer, for callers on a Tokio runtime: a wait
    /// never blocks the thread another lock holder needs, and it stops on `cancel`. It
    /// waits longer for the pairing: a firewall probe holds that lock while it reads.
    async fn lock_both_async(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Locks, PairingStoreError> {
        let (pairing, config) = self.lock_paths()?;
        let pairing = file_lock::acquire(&pairing, PAIRING_LOCK_WAIT, cancel)
            .await
            .map_err(|e| PairingStoreError::Io(format!("could not lock the pairing: {e}")))?;
        let config = file_lock::acquire(&config, file_lock::LOCK_WAIT, cancel)
            .await
            .map_err(|e| PairingStoreError::Io(format!("lock config: {e}")))?;
        Ok(Locks { pairing, config })
    }

    fn write_pairing_atomic(&self, p: &Pairing) -> Result<(), PairingStoreError> {
        #[cfg(test)]
        if let Some(before) = tests::BEFORE_PAIRING.take() {
            before(&self.app_dir);
        }
        if let Ok(g) = self.fail_pairing_writes.lock()
            && let Some(ref msg) = *g
        {
            return Err(PairingStoreError::Io(msg.clone()));
        }
        let raw = pairing_json(p);
        write_private_atomic(&self.pairing_path(), &raw)
            .map_err(|e| PairingStoreError::Io(format!("write pairing.json: {e}")))
    }

    /// The caller holds both locks ([`Locks`]). `replaced` is the pairing that `p` follows, and
    /// `None` when `p` only stays.
    fn mark_config(
        &self,
        _locks: &Locks,
        replaced: Option<&Pairing>,
        p: &Pairing,
    ) -> Result<PreviousMarker, PairingStoreError> {
        (|| {
            let mut cfg = load_or_default_config(&self.config_path())?;
            let prev = (
                cfg.pairing_revision.clone(),
                cfg.upstream_url.clone(),
                cfg.mode.clone(),
                cfg.fleet_server_enabled,
                cfg.hub_note(),
                cfg.upstream_history_pushed_to.clone(),
            );
            // A computer that joins stops being a hub. In this same write, so that a crash never
            // leaves it both. Like Go, a pairing of 1.x that is carried over keeps its hub.
            let was_joined = cfg.mode == MODE_FOLLOWER;
            if p.server_url.is_empty() {
                cfg.set_hub_note(None);
            } else if let Some(old) = replaced {
                let joins = !old.revision.is_empty() || !was_joined;
                cfg.hub_off_for_join(&old.revision, &p.revision, joins);
                if joins {
                    // What was recorded since the last leave goes to the server too, also when it
                    // is the same one. In this same write, so that a crash never forgets it.
                    cfg.upstream_history_pushed_to.clear();
                }
            }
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
        })()
    }

    /// The caller holds both locks ([`Locks`]).
    fn rollback_config_marker(&self, _locks: &Locks, prev: PreviousMarker) {
        if let Ok(mut cfg) = load_or_default_config(&self.config_path()) {
            cfg.pairing_revision = prev.0;
            cfg.upstream_url = prev.1;
            cfg.mode = prev.2;
            cfg.fleet_server_enabled = prev.3;
            cfg.set_hub_note(prev.4);
            cfg.upstream_history_pushed_to = prev.5;
            let _ = save_config(&self.config_path(), &cfg);
        }
    }

    fn firewall_prompt_lock_path(&self) -> PathBuf {
        self.app_dir.join(format!("{FIREWALL_PROMPT_FILE}.lock"))
    }

    /// `held` is the prompt lock an async caller already took on the async timer
    /// ([`Self::publish_pairing_async`]); without it the lock is waited for here.
    fn retire_firewall_prompt(&self, held: Option<fs::File>) -> Result<bool, PairingStoreError> {
        let path = self.app_dir.join(FIREWALL_PROMPT_FILE);
        if !path.exists() {
            return Ok(false);
        }
        let lock_file = match held {
            Some(file) => file,
            None => {
                file_lock::acquire_blocking(&self.firewall_prompt_lock_path(), file_lock::LOCK_WAIT)
                    .map_err(|e| PairingStoreError::Io(format!("lock firewall prompt: {e}")))?
            }
        };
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
        cred: PairingCredential,
    ) -> Result<Pairing, PairingStoreError> {
        let locks = self.lock_both()?;
        let (next, previous) = self.publish_locked(
            &locks,
            previous_revision,
            server_url,
            remove_firewall,
            cred,
            None,
        )?;
        // No account lock, no change to a shared entry: the publication stands, and
        // the next one retries the cleanup.
        if let Ok(account) = self.lock_account() {
            self.retire_shared(&previous, &next, &account);
        }
        Ok(next)
    }

    /// [`Self::publish_pairing`] with the lock waits on the async timer.
    pub async fn publish_pairing_async(
        &self,
        previous_revision: &str,
        server_url: &str,
        remove_firewall: bool,
        cred: PairingCredential,
        cancel: &CancellationToken,
    ) -> Result<Pairing, PairingStoreError> {
        let locks = self.lock_both_async(cancel).await?;
        // A first publication retires the legacy prompt record under its lock. Take that
        // lock here on the async timer, in the same order (both folder locks first), so a
        // holder on this executor can release it and `cancel` ends the wait. With no
        // record there is nothing to retire and no lock to take.
        let prompt_lock =
            if previous_revision.is_empty() && self.app_dir.join(FIREWALL_PROMPT_FILE).exists() {
                Some(
                    file_lock::acquire(
                        &self.firewall_prompt_lock_path(),
                        file_lock::LOCK_WAIT,
                        cancel,
                    )
                    .await
                    .map_err(|e| PairingStoreError::Io(format!("lock firewall prompt: {e}")))?,
                )
            } else {
                None
            };
        let (next, previous) = self.publish_locked(
            &locks,
            previous_revision,
            server_url,
            remove_firewall,
            cred,
            prompt_lock,
        )?;
        // A lock error or a cancelled wait changes no shared entry, as in the sync path.
        if let Ok(account) = self.lock_account_async(cancel).await {
            self.retire_shared(&previous, &next, &account);
        }
        Ok(next)
    }

    /// The shared keychain cleanup after a publication, all of it under `account`.
    /// Without the account lock nothing shared is changed ([`Keychain::account_lock_path`]):
    /// the caller then skips this, which Go's best-effort deletion allows, and the next
    /// publication retries it.
    fn retire_shared(&self, previous: &Pairing, next: &Pairing, account: &AccountLock) {
        self.retire_owned_shared(previous, account);
        self.retire_legacy_shared(next, account);
    }

    /// After a publication, remove the replaced revision's shared keychain entry when it
    /// is positively this folder's: its owner tag is exactly this folder's, and it holds
    /// that revision. The desktop app wrote it; its own publication retires it the same
    /// way. An untagged (Go) entry, another folder's, or one for another revision stays.
    /// Best effort: the publication already stands, and a revision that was replaced is
    /// never handed out again anyway. The caller holds the folder locks and `_account`.
    fn retire_owned_shared(&self, previous: &Pairing, _account: &AccountLock) {
        if previous.revision.is_empty() {
            return;
        }
        let owner = self.owner_id();
        if owner.is_empty() {
            return;
        }
        let (account, _, _) = self.credential_slot(previous);
        let ours = self
            .keychain
            .get(KEYRING_SERVICE, account)
            .ok()
            .and_then(|secret| serde_json::from_str::<StoredCredential>(secret.expose()).ok())
            .is_some_and(|c| c.revision == previous.revision && c.owner == owner);
        if ours {
            let _ = self.keychain.delete(KEYRING_SERVICE, account);
        }
    }

    /// Go `pairing.go:118-123`: after every publication, delete the two pre-revision
    /// keychain accounts (`upstream-enrolment-key`, `upstream-worker-key`). They are
    /// shared by every data folder of the OS account, so leaving them would let a folder
    /// with no `pairing.json` take another folder's 1.x credential for a carry-over.
    /// Only once `pairing.json` was written (fsync, then rename) and reads back as
    /// `next`: a publication that did not land never loses them. A failed deletion is
    /// ignored, as in Go: the marker in `config.json` already records this revision, so
    /// it cannot repeat a carry-over. The caller holds both folder locks and `_account`
    /// (Go takes no account lock; without it the deletion is skipped, never unlocked).
    fn retire_legacy_shared(&self, next: &Pairing, _account: &AccountLock) {
        if !matches!(self.read_pairing(), Ok(Some(ref on_disk)) if on_disk == next) {
            return;
        }
        for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
            let _ = self.keychain.delete(KEYRING_SERVICE, account);
        }
    }

    /// Returns the published pairing and the one it replaced.
    fn publish_locked(
        &self,
        locks: &Locks,
        previous_revision: &str,
        server_url: &str,
        remove_firewall: bool,
        mut cred: PairingCredential,
        prompt_lock: Option<fs::File>,
    ) -> Result<(Pairing, Pairing), PairingStoreError> {
        (|| {
            let current = self.read_pairing()?.unwrap_or_default();
            if current.revision != previous_revision {
                return Err(PairingStoreError::Changed);
            }
            // A first pairing keeps them until it is complete: they can be its source.
            if !previous_revision.is_empty() {
                remove_old_pairing_files(&self.app_dir).map_err(PairingStoreError::Io)?;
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
            let staged = !next.server_url.is_empty() || !cred.enrolment.is_empty();
            let mut carry_over = None;
            if previous_revision.is_empty() {
                // A config.json that cannot be read stops the publication at the
                // marker below; check it first, so it also leaves the legacy prompt
                // record as it is.
                let cfg = load_or_default_config(&self.config_path())?;
                let retired = self.retire_firewall_prompt(prompt_lock)?;
                next.remove_firewall = next.remove_firewall || retired;
                if staged {
                    carry_over = PendingCarryOver::preserve(&self.app_dir, &cfg, &next.revision)
                        .map_err(PairingStoreError::Io)?;
                }
            }
            // Both a marker write and its rollback can fail after rename.
            // Re-read the marker before deciding which credential must survive.
            let reconcile = |err| {
                if carry_over.is_some()
                    && let Err(restore) =
                        load_or_default_config(&self.config_path()).and_then(|cfg| {
                            PendingCarryOver::recover(&self.app_dir, &cfg, "")
                                .map_err(PairingStoreError::Io)
                        })
                {
                    return Err(PairingStoreError::Io(format!("{err}; {restore}")));
                }
                Err(err)
            };
            cred.revision = next.revision.clone();
            if staged && let Err(err) = self.save_credential(&next, &cred) {
                return reconcile(err);
            }
            let prev_marker = match self.mark_config(locks, Some(&current), &next) {
                Ok(marker) => marker,
                Err(err) => return reconcile(err),
            };
            if self
                .stop_after_marker
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(PairingStoreError::Io("stopped after the marker".to_owned()));
            }
            if let Err(err) = self.write_pairing_atomic(&next) {
                self.rollback_config_marker(locks, prev_marker);
                return reconcile(err);
            }
            self.finish_publication(&current, &next, staged, previous_revision.is_empty());
            PendingCarryOver::committed(&self.app_dir, &next.revision);
            Ok((next, current))
        })()
    }

    /// The cleanup after `pairing.json` holds `next`. Go `pairing.go:114-127`: the
    /// previous slot is cleared every time (an empty pairing's slot too), then this
    /// folder's pre-revision files are retired. The shared pre-revision keychain
    /// accounts go in [`Self::retire_legacy_shared`], under the account lock.
    fn finish_publication(&self, current: &Pairing, next: &Pairing, staged: bool, first: bool) {
        let _ = self.clear_credential(current);
        if !staged {
            let _ = self.clear_credential(next);
        }
        for name in [
            ".upstream_worker_key",
            ".upstream_worker_key.generation",
            ".upstream_enrolment_key",
        ] {
            let _ = fs::remove_file(self.app_dir.join(name));
        }
        if first {
            let _ = fs::remove_file(self.app_dir.join(FIREWALL_PROMPT_FILE));
        }
        // A revocation names a revision that can no longer be the current one.
        let _ = fs::remove_file(self.app_dir.join(REVOKED_FILE));
    }

    /// Read the active pairing and its matching credential.
    ///
    /// The credential must carry this pairing's revision and be this folder's by its
    /// owner tag (module notes). `promote` is kept for Go's signature only: this store
    /// never writes a shared keychain entry. Go's untagged shared entry is copied once
    /// into this folder's file under the account lock (folder locks first).
    pub fn read_pairing_credential(
        &self,
        promote: bool,
    ) -> Result<(Pairing, PairingCredential), PairingStoreError> {
        let _ = promote;
        let locks = self.lock_both()?;
        match self.read_credential_locked(&locks, None)? {
            CredentialRead::Ready(p, cred) => Ok((p, cred)),
            CredentialRead::NeedsAccountLock => {
                let account_lock = self.lock_account()?;
                self.read_credential_locked(&locks, Some(&account_lock))?
                    .ready()
            }
        }
    }

    /// [`Self::read_pairing_credential`] with the lock waits on the async timer.
    pub async fn read_pairing_credential_async(
        &self,
        promote: bool,
        cancel: &CancellationToken,
    ) -> Result<(Pairing, PairingCredential), PairingStoreError> {
        let _ = promote;
        let locks = self.lock_both_async(cancel).await?;
        self.read_credential_locked_async(&locks, cancel).await
    }

    /// [`Self::read_credential_locked`], taking the account lock on the async timer
    /// when a Go migration needs it. The caller holds both folder locks.
    async fn read_credential_locked_async(
        &self,
        locks: &Locks,
        cancel: &CancellationToken,
    ) -> Result<(Pairing, PairingCredential), PairingStoreError> {
        match self.read_credential_locked(locks, None)? {
            CredentialRead::Ready(p, cred) => Ok((p, cred)),
            CredentialRead::NeedsAccountLock => {
                let account_lock = self.lock_account_async(cancel).await?;
                self.read_credential_locked(locks, Some(&account_lock))?
                    .ready()
            }
        }
    }

    /// The account-wide keychain lock the desktop app takes for the shared entries
    /// ([`Keychain::account_lock_path`]). Taken only after both folder locks.
    /// `Ok(None)` from the keychain is a keychain private to this process; `Err`
    /// means the lock cannot be located, and nothing shared is then changed.
    fn account_lock_path(&self) -> Result<Option<PathBuf>, PairingStoreError> {
        self.keychain.account_lock_path().map_err(|e| {
            PairingStoreError::Io(format!(
                "cannot lock the keychain entries shared by every data folder: {e}"
            ))
        })
    }

    fn lock_account(&self) -> Result<AccountLock, PairingStoreError> {
        let Some(path) = self.account_lock_path()? else {
            return Ok(AccountLock(None));
        };
        file_lock::acquire_blocking(&path, file_lock::LOCK_WAIT)
            .map(|f| AccountLock(Some(f)))
            .map_err(|e| {
                PairingStoreError::Io(format!("could not lock the shared keychain entries: {e}"))
            })
    }

    async fn lock_account_async(
        &self,
        cancel: &CancellationToken,
    ) -> Result<AccountLock, PairingStoreError> {
        let Some(path) = self.account_lock_path()? else {
            return Ok(AccountLock(None));
        };
        file_lock::acquire(&path, file_lock::LOCK_WAIT, cancel)
            .await
            .map(|f| AccountLock(Some(f)))
            .map_err(|e| {
                PairingStoreError::Io(format!("could not lock the shared keychain entries: {e}"))
            })
    }

    /// Choose this pairing's credential. The caller holds both folder locks. With
    /// `account_lock` `None`, a choice that must migrate Go's untagged shared entry
    /// returns [`CredentialRead::NeedsAccountLock`]; the caller then takes the account
    /// lock and calls again, so the whole read is redone under it.
    fn read_credential_locked(
        &self,
        _locks: &Locks,
        account_lock: Option<&AccountLock>,
    ) -> Result<CredentialRead, PairingStoreError> {
        (|| {
            let Some(p) = self.read_pairing()? else {
                return Ok(CredentialRead::Ready(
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
            // Revoked before any source is chosen: neither this folder's file nor a
            // shared entry (Go's, which would otherwise be copied again) is used.
            if self.is_revoked(&p.revision)? {
                return Err(PairingStoreError::CredentialUnavailable);
            }
            let (account, _fallback_name, fallback) = self.credential_slot(&p);
            let owner = self.owner_id();
            let own_read = fs::read_to_string(&fallback);
            let own_missing =
                matches!(&own_read, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            // This folder's own file: this revision, and not tagged for another folder.
            let own = own_read
                .ok()
                .and_then(|raw| serde_json::from_str::<StoredCredential>(&raw).ok())
                .filter(|c| c.revision == p.revision)
                .and_then(|c| match credential_owner(&c.owner, &owner) {
                    CredentialOwner::Ours { retag } => Some((c, retag)),
                    CredentialOwner::Untagged => Some((c, !owner.is_empty())),
                    CredentialOwner::Foreign => None,
                });
            // The shared entry: only with a known owner, this revision, and a tag that
            // is this folder's or none (Go's).
            let shared = if owner.is_empty() {
                None
            } else {
                self.keychain
                    .get(KEYRING_SERVICE, account)
                    .ok()
                    .and_then(|secret| {
                        serde_json::from_str::<StoredCredential>(secret.expose()).ok()
                    })
                    .filter(|c| c.revision == p.revision)
                    .and_then(|c| match credential_owner(&c.owner, &owner) {
                        CredentialOwner::Ours { .. } => Some((c, false)),
                        CredentialOwner::Untagged => Some((c, true)),
                        CredentialOwner::Foreign => None,
                    })
            };
            let has_worker = |c: &StoredCredential| !c.worker.trim().is_empty();
            // This folder's file wins when it holds a worker key (a key issued after
            // the join is saved only there). A tagged shared entry of this folder's
            // (the desktop app writes them) is used next. An untagged shared entry is
            // used only when this folder has no file for the revision, and only by
            // migrating it into that file.
            let (chosen, migrate) = match (own, shared) {
                (Some((o, retag)), _) if has_worker(&o) => (o, retag),
                (Some(_), Some((sh, false))) if has_worker(&sh) => (sh, false),
                (Some((o, retag)), _) => (o, retag),
                (None, Some((sh, false))) => (sh, false),
                (None, Some((sh, true))) => {
                    // Go's untagged shared entry: copied only under the account lock,
                    // read again under it. The entry itself is left exactly as it is.
                    if account_lock.is_none() {
                        return Ok(CredentialRead::NeedsAccountLock);
                    }
                    (sh, true)
                }
                (None, None) if own_missing && p.server_url.is_empty() => {
                    return Ok(CredentialRead::Ready(
                        p,
                        PairingCredential {
                            revision: String::new(),
                            worker: String::new(),
                            enrolment: String::new(),
                        },
                    ));
                }
                (None, None) => return Err(PairingStoreError::CredentialUnavailable),
            };
            let cred = PairingCredential {
                revision: chosen.revision,
                worker: chosen.worker,
                enrolment: chosen.enrolment,
            };
            if migrate {
                // The one-time migration: this folder's own file, with its tag. A
                // failed write hands out nothing, and the next read tries again.
                self.save_credential(&p, &cred)?;
            }
            Ok(CredentialRead::Ready(p, cred))
        })()
    }

    /// Update only the named revision. If persisting a newly suspended state fails, the
    /// revision is revoked, so no credential source hands it out again, and this
    /// folder's copy of the credential is removed; a failed revocation is reported with
    /// the write error.
    pub fn update_pairing(
        &self,
        revision: &str,
        change: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, PairingStoreError> {
        let locks = self.lock_both()?;
        self.update_locked(&locks, revision, change)
    }

    /// Save the worker key a heartbeat reply issued for `revision`, when the pairing
    /// joined without one. Go stores the key only from the join reply (`mode.go:270-274`);
    /// the server re-sends it on every heartbeat until the worker uses it
    /// (`internal/upstream/upstream.go:157-165`), so a key it issues after the join is
    /// kept here instead of being dropped.
    ///
    /// Under both locks: nothing is written unless `pairing.json` still carries
    /// `revision`, the pairing is not suspended, its credential has no worker key yet,
    /// and `key` is not the enrolment key. An existing worker key is never replaced.
    /// Returns whether the key was saved. The key goes only to this folder's own
    /// fallback file, as every credential write here does.
    pub async fn save_issued_worker_key_async(
        &self,
        revision: &str,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<bool, PairingStoreError> {
        let key = key.trim();
        if key.is_empty() || revision.is_empty() {
            return Ok(false);
        }
        let locks = self.lock_both_async(cancel).await?;
        let (p, mut cred) = self.read_credential_locked_async(&locks, cancel).await?;
        if p.revision != revision
            || p.suspended
            || p.server_url.is_empty()
            || cred.revision != revision
            || !cred.worker.trim().is_empty()
            || key == cred.enrolment.trim()
        {
            return Ok(false);
        }
        cred.worker = key.to_owned();
        self.save_credential(&p, &cred)?;
        Ok(true)
    }

    /// [`Self::update_pairing`] with the lock waits on the async timer.
    pub async fn update_pairing_async(
        &self,
        revision: &str,
        cancel: &CancellationToken,
        change: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, PairingStoreError> {
        let locks = self.lock_both_async(cancel).await?;
        self.update_locked(&locks, revision, change)
    }

    fn update_locked(
        &self,
        _locks: &Locks,
        revision: &str,
        change: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, PairingStoreError> {
        (|| {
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
                    // The revision is revoked for every credential source first; the
                    // shared entries themselves are never changed here. Then this
                    // folder's own copy goes.
                    let mut failures = vec![err.to_string()];
                    if let Err(e) = self.record_revoked(&current.revision) {
                        failures.push(e.to_string());
                    }
                    if let Err(e) = self.clear_credential(&current) {
                        failures.push(e.to_string());
                    }
                    if failures.len() > 1 {
                        return Err(PairingStoreError::Io(failures.join("; ")));
                    }
                }
                return Err(err);
            }
            Ok(next)
        })()
    }

    /// Re-mark `revision` in `config.json` after a superseded read that kept the pairing.
    pub fn keep_pairing(&self, revision: &str) -> Result<(), PairingStoreError> {
        let locks = self.lock_both()?;
        let current = self.read_pairing()?.ok_or(PairingStoreError::Changed)?;
        if revision.is_empty() || current.revision != revision {
            return Err(PairingStoreError::Changed);
        }
        let _ = self.mark_config(&locks, None, &current)?;
        Ok(())
    }

    /// Startup repair for a publication that stopped between its two writes. Go marks
    /// `config.json` before it writes `pairing.json` (`pairing.go:102-112`) and has no
    /// repair, so after a crash there the staged credential is never used. This keeps
    /// Go's order and file shapes, and makes the same decision as the desktop app's
    /// startup (`decide_interrupted_publication`):
    /// - A Leave stages no credential, so it completes: `pairing.json` gets the lead
    ///   revision it would have written, as the next start would publish it again (Go
    ///   `mode.go:411-430`).
    /// - A join completes only when its staged credential proves it: the slot the
    ///   publication used holds the marker's revision, tagged with this folder's exact
    ///   owner ID. Then the publication's cleanup runs.
    /// - Otherwise `config.json` goes back to where the publication started, as Go's
    ///   rollback does: pairing.json's revision, server and mode, or, with no
    ///   pairing.json, no marker, no server and the mode Go infers for that. While a
    ///   1.x credential file is still here the publication was the 1.x carry-over, so
    ///   only its marker goes and the 1.x server stays for the carry-over to run again.
    /// - When Go staged the credential, there is no pairing.json and no 1.x key is left
    ///   (another folder's publication deletes the shared ones), nothing changes, as in
    ///   Go: [`PublicationRepair::Unchecked`] until the user joins or leaves
    ///   (`cashpilot_desktop_runtime::config::interrupted_carry_over`).
    ///
    /// `firewall_needed` is whether this computer uses the server-commands firewall
    /// rule, as a Leave passes it (Go `mode.go:356`). Nothing changes when the marker,
    /// this folder's client ID or a credential store cannot be read, so the next start
    /// retries. A staged slot that cannot be checked now (no value in the fallback file
    /// and a keychain that may be absent reporting it unavailable) changes nothing
    /// either, with no error: [`PublicationRepair::Unchecked`], under the policy the
    /// desktop app's startup shares
    /// (`cashpilot_desktop_runtime::config::staged_keychain_entry`).
    pub fn repair_interrupted_publication(
        &self,
        firewall_needed: bool,
    ) -> Result<PublicationRepair, PairingStoreError> {
        let _locks = self.lock_both()?;
        let cfg = load_or_default_config(&self.config_path())?;
        let on_disk = self.read_pairing()?;
        let current = on_disk.clone().unwrap_or_default();
        let carry_over = PendingCarryOver::recover(&self.app_dir, &cfg, &current.revision)
            .inspect_err(|err| eprintln!("Pairing recovery deferred: {err}"));
        if cfg.pairing_revision.is_empty() || cfg.pairing_revision == current.revision {
            return Ok(PublicationRepair::Nothing);
        }
        let first = current.revision.is_empty();
        let decision = decide_interrupted_publication(
            &cfg,
            on_disk.as_ref(),
            firewall_needed,
            |next| {
                interrupted_carry_over(
                    &self.app_dir,
                    &cashpilot_desktop_app::KeychainBackendAdapter(self.keychain),
                    &cfg.upstream_url,
                    self.staged_untagged(next)?,
                )
                .map_err(PairingStoreError::Io)
            },
            |next| {
                let proof = self.staged_join_proven(&cfg, next);
                if carry_over.is_err() && !matches!(proof, Ok(Some(true))) {
                    return Ok(None);
                }
                proof
            },
        )?;
        let carry_over = carry_over.ok().flatten();
        let mut next = match decision {
            InterruptedPublication::Complete(next) => next,
            InterruptedPublication::RollBack(mut back) => {
                if let Some(previous) = &carry_over {
                    previous.restore_config(&mut back);
                }
                save_config(&self.config_path(), &back)?;
                if let Some(previous) = carry_over {
                    previous
                        .restore(&self.app_dir)
                        .map_err(PairingStoreError::Io)?;
                }
                return Ok(PublicationRepair::RolledBack);
            }
            InterruptedPublication::Unchecked => return Ok(PublicationRepair::Unchecked),
        };
        // A first publication retired the prompt record it still finds.
        next.remove_firewall =
            next.remove_firewall || (first && self.app_dir.join(FIREWALL_PROMPT_FILE).exists());
        self.write_pairing_atomic(&next)?;
        self.finish_publication(&current, &next, !next.server_url.is_empty(), first);
        if let Ok(account) = self.lock_account() {
            self.retire_shared(&current, &next, &account);
        }
        PendingCarryOver::committed(&self.app_dir, &next.revision);
        Ok(PublicationRepair::Completed(next))
    }

    /// Whether the staged credential proves the join to `next`: in the slot the
    /// publication used, this folder's fallback file or the shared entry the desktop
    /// app stages a tagged credential in, with `next`'s revision and this folder's
    /// exact owner tag. A URL-only join stages a credential with no keys (Go
    /// `pairing.go:97-101`), and it proves the join the same way. An unreadable client
    /// ID or store is an error, so the repair changes nothing; `None` when the shared
    /// entry cannot be checked now ([`Self::staged_slot_check`]).
    fn staged_join_proven(
        &self,
        cfg: &DesktopConfig,
        next: &Pairing,
    ) -> Result<Option<bool>, PairingStoreError> {
        let owner = self.checked_owner_id()?;
        if owner.is_empty() || cfg.mode != MODE_FOLLOWER || self.is_revoked(&next.revision)? {
            return Ok(Some(false));
        }
        self.staged_slot_check(next, |raw| {
            serde_json::from_str::<StoredCredential>(raw)
                .is_ok_and(|c| c.revision == next.revision && c.owner == owner)
        })
    }

    /// Check the slot `next` used with `holds`: this folder's fallback file first, then
    /// the shared keychain entry under the policy the desktop app's startup shares
    /// ([`staged_keychain_entry`]). `None` when the entry cannot be checked now; a store
    /// that cannot be read is an error.
    fn staged_slot_check(
        &self,
        next: &Pairing,
        holds: impl Fn(&str) -> bool,
    ) -> Result<Option<bool>, PairingStoreError> {
        let unreadable = |e: &dyn fmt::Display| {
            PairingStoreError::Io(format!("cannot check the staged pairing key: {e}"))
        };
        let (account, _, fallback) = self.credential_slot(next);
        // Whitespace only is no value, as the desktop app's secret reader reads it.
        let fallback_held = match fs::read_to_string(&fallback) {
            Ok(raw) if holds(&raw) => return Ok(Some(true)),
            Ok(raw) => !raw.trim().is_empty(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(unreadable(&e)),
        };
        let backend = cashpilot_desktop_app::KeychainBackendAdapter(self.keychain);
        match staged_keychain_entry(&backend, account, fallback_held) {
            Ok(StagedKeychainEntry::Entry(secret)) => Ok(Some(holds(secret.expose()))),
            Ok(StagedKeychainEntry::Absent) => Ok(Some(false)),
            Ok(StagedKeychainEntry::Unchecked) => Ok(None),
            Err(e) => Err(unreadable(&e)),
        }
    }
    /// Whether the slot `next` used holds a credential Go 2.x staged for `next`'s
    /// revision before it marked `config.json` (`pairing.go:97-106`,
    /// `savePairingCredential` at `pairing.go:297-305`): [`staged_by_go`], so not an
    /// untagged one this build wrote. Only then do the shared 1.x keychain accounts tie
    /// a carry-over to this interrupted publication. An unreadable store is an error, so
    /// the repair changes nothing; `None` when the shared entry cannot be checked now
    /// ([`Self::staged_slot_check`]).
    fn staged_untagged(&self, next: &Pairing) -> Result<Option<bool>, PairingStoreError> {
        self.staged_slot_check(next, |raw| staged_by_go(raw, &next.revision))
    }
}

/// What [`PairingStore::repair_interrupted_publication`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicationRepair {
    /// `config.json` and `pairing.json` agree, or no revision is marked.
    Nothing,
    /// The publication was finished, and `pairing.json` now holds it: a Leave, or a
    /// join its staged credential proved.
    Completed(Pairing),
    /// Nothing proved the join; `config.json` is back where the publication started.
    RolledBack,
    /// Nothing changed, and the publication stays pending and inactive. Either the staged
    /// slot cannot be checked until a later start
    /// (`cashpilot_desktop_runtime::config::staged_keychain_entry`), or Go staged it and
    /// its 1.x key is gone, so it waits for the user to join or leave
    /// (`cashpilot_desktop_runtime::config::interrupted_carry_over`).
    Unchecked,
}

/// `pairing.json.lock` and then this folder's `config.json.lock`, held for one
/// transaction and released (config first) when dropped.
struct Locks {
    pairing: fs::File,
    config: fs::File,
}

impl Drop for Locks {
    fn drop(&mut self) {
        let _ = self.config.unlock();
        let _ = self.pairing.unlock();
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
    fn publish_removal<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let empty = PairingCredential {
                revision: String::new(),
                worker: String::new(),
                enrolment: String::new(),
            };
            self.publish_pairing_async("", "", true, empty, &cancel)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }
}

/// What `config.json` said before a publication: the revision, the server, the mode, whether
/// devices report here, the note of an earlier join about that, and the server that got the
/// earnings from before the join.
type PreviousMarker = (
    String,
    String,
    String,
    bool,
    Option<serde_json::Value>,
    String,
);

/// Proof that the account-wide keychain lock is held; dropping it releases the lock.
/// `None` for a keychain private to this process.
struct AccountLock(Option<fs::File>);

impl Drop for AccountLock {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            let _ = file.unlock();
        }
    }
}

/// The outcome of one credential read under the folder locks.
enum CredentialRead {
    Ready(Pairing, PairingCredential),
    /// Go's untagged shared entry must be migrated, which needs the account lock.
    NeedsAccountLock,
}

impl CredentialRead {
    /// The credential of a read done under the account lock, which never asks for it.
    fn ready(self) -> Result<(Pairing, PairingCredential), PairingStoreError> {
        match self {
            Self::Ready(p, cred) => Ok((p, cred)),
            Self::NeedsAccountLock => Err(PairingStoreError::CredentialUnavailable),
        }
    }
}

/// A pairing credential as stored: the desktop app's owned format
/// (`revision`, `worker`, `enrolment`, `owner`). Go writes no `owner`; this build writes
/// `origin` in its place when it has no owner ID ([`UNTAGGED_CREDENTIAL_ORIGIN`]).
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCredential {
    #[serde(default)]
    revision: String,
    #[serde(default)]
    worker: String,
    #[serde(default)]
    enrolment: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    origin: String,
}

enum CredentialOwner {
    /// This folder's tag; `retag` when it names this folder at a path it has left.
    Ours { retag: bool },
    /// No tag: written by Go, or by this store with no owner ID to write (then with
    /// its origin).
    Untagged,
    /// Another folder's tag, or any tag when this folder's own ID is unknown.
    Foreign,
}

/// Whose credential `tag` is, for this folder's owner ID `owner` (empty when unknown).
fn credential_owner(tag: &str, owner: &str) -> CredentialOwner {
    if tag.is_empty() {
        CredentialOwner::Untagged
    } else if owner.is_empty() {
        CredentialOwner::Foreign
    } else if tag == owner {
        CredentialOwner::Ours { retag: false }
    } else if tag_folder_left(tag, owner) {
        CredentialOwner::Ours { retag: true }
    } else {
        CredentialOwner::Foreign
    }
}

/// The desktop app's moved-folder rule (`desktop-app` `tag_folder_left`, private there):
/// `tag` names this folder's client ID at another path, and that path no longer holds
/// the same client ID. A live copy at the old path keeps its credential.
fn tag_folder_left(tag: &str, owner: &str) -> bool {
    let (Some((tag_id, tag_dir)), Some((own_id, own_dir))) =
        (tag.split_once('@'), owner.split_once('@'))
    else {
        return false;
    };
    if tag_id.is_empty() || tag_id != own_id || tag_dir == own_dir || tag_dir.contains('\u{FFFD}') {
        return false;
    }
    match cashpilot_desktop_runtime::client_id::ClientIdentity::validate_existing(Path::new(
        tag_dir,
    )) {
        Ok(None) => true,
        Ok(Some(found)) => found.id != tag_id,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_app::{
        Firewall, FirewallError, FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
    };
    use cashpilot_desktop_firewall::windows::READ_RULE_TIMEOUT;
    use cashpilot_desktop_firewall::{FirewallCleanupStatus, ServerCommandsFirewall};
    use std::time::Duration;

    fn seed_carry_over(store: &PairingStore<'_>) -> (DesktopConfig, Vec<u8>) {
        let old = DesktopConfig {
            pairing_revision: "rev-old".to_owned(),
            upstream_url: "https://old.example.test".to_owned(),
            mode: MODE_FOLLOWER.to_owned(),
            ..DesktopConfig::default()
        };
        save_config(&store.config_path(), &old).unwrap();
        let file = store.app_dir().join(FALLBACK_PAIRING_ALT);
        let previous = serde_json::to_vec(&PairingCredential {
            revision: old.pairing_revision.clone(),
            worker: String::new(),
            enrolment: "previous".to_owned(),
        })
        .unwrap();
        write_private_atomic(&file, &previous).unwrap();
        (old, previous)
    }

    /// A firewall whose read needs almost all the time that a read may take.
    struct SlowFirewall;

    impl Firewall for SlowFirewall {
        fn rule_needed(&self) -> bool {
            true
        }
        fn read_rule<'a>(
            &'a self,
            _id: &'a str,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
            Box::pin(async {
                tokio::time::sleep(READ_RULE_TIMEOUT - Duration::from_secs(1)).await;
                Ok(FirewallRuleState::default())
            })
        }
        fn ensure_rule<'a>(
            &'a self,
            _spec: &'a FirewallRuleSpec,
            _guard: Option<&'a FirewallRuleGuard>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), FirewallError>> {
            Box::pin(async { Ok(()) })
        }
        fn remove_rule<'a>(
            &'a self,
            _id: &'a str,
            _guard: Option<&'a FirewallRuleGuard>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), FirewallError>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// A probe holds the pairing lock while it reads the firewall. Whoever needs the lock
    /// then waits for the end of that read: a second probe, or a write of the pairing. A
    /// cancel still ends the wait at once. The clock is paused, so no real time passes.
    #[tokio::test(start_paused = true)]
    async fn a_slow_firewall_read_does_not_fail_who_waits_for_the_pairing() {
        let long = READ_RULE_TIMEOUT * 10;
        for (writes, cancel_after) in [
            (false, long),
            (true, long),
            (false, Duration::from_secs(20)),
            (true, Duration::from_secs(20)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let keychain = cashpilot_desktop_app::FakeKeychain::new(true);
            let store = PairingStore::new(dir.path(), &keychain);
            let removal = store
                .publish_pairing(
                    "",
                    "",
                    true,
                    PairingCredential {
                        enrolment: String::new(),
                        ..replacement()
                    },
                )
                .unwrap();
            let firewall = ServerCommandsFirewall::new(dir.path(), &SlowFirewall, "C:\\cp.exe");
            let cancel = CancellationToken::new();
            let start = tokio::time::Instant::now();
            let waiting = async {
                // The first probe has the lock now.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let stopped = cancel.clone();
                let work = async {
                    if writes {
                        let change = |p: &mut Pairing| {
                            p.suspended = true;
                            Ok(())
                        };
                        let revision = &removal.revision;
                        let done = store.update_pairing_async(revision, &cancel, change).await;
                        done.is_ok_and(|p| p.suspended)
                    } else {
                        let status = firewall.cleanup_status(cancel.clone()).await;
                        status == FirewallCleanupStatus::None
                    }
                };
                tokio::pin!(work);
                tokio::select! {
                    done = &mut work => (done, start.elapsed()),
                    () = tokio::time::sleep(cancel_after) => {
                        stopped.cancel();
                        (work.await, start.elapsed())
                    }
                }
            };
            let first = firewall.cleanup_status(CancellationToken::new());
            let (first, (done, took)) = tokio::join!(first, waiting);
            assert_eq!(first, FirewallCleanupStatus::None);
            let cancelled = cancel_after < long;
            assert_eq!(done, !cancelled, "writes: {writes}, after {took:?}");
            assert!(
                !cancelled || took < cancel_after + Duration::from_secs(2),
                "{took:?}"
            );
        }
    }

    fn replacement() -> PairingCredential {
        PairingCredential {
            revision: String::new(),
            worker: String::new(),
            enrolment: "next".to_owned(),
        }
    }

    #[test]
    fn earlier_version_fallback_replacement_fleet_error() {
        let dir = tempfile::tempdir().unwrap();
        let kc = cashpilot_desktop_app::FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let (old, previous) = seed_carry_over(&store);
        let file = dir.path().join(FALLBACK_PAIRING_ALT);
        store.set_fail_pairing_writes(Some("injected".to_owned()));
        assert!(
            store
                .publish_pairing("", "https://new.example.test", false, replacement())
                .is_err()
        );
        assert!(!dir.path().join(".pairing-carry-over.json").exists());
        assert!(matches!(
            store.repair_interrupted_publication(false).unwrap(),
            PublicationRepair::Unchecked
        ));
        assert!(fs::read(&file).unwrap() == previous);
        let cfg = load_or_default_config(&store.config_path()).unwrap();
        assert_eq!(cfg.upstream_url, old.upstream_url);
        assert_eq!(cfg.mode, old.mode);
    }

    #[test]
    fn earlier_version_fallback_replacement_fleet_marker_crash() {
        for owner in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let kc = cashpilot_desktop_app::FakeKeychain::new(true);
            if owner {
                cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(
                    dir.path(),
                    Some("pc"),
                )
                .unwrap();
            }
            let store = PairingStore::new(dir.path(), &kc);
            let (old, previous) = seed_carry_over(&store);
            store.set_stop_after_marker(true);
            assert!(
                store
                    .publish_pairing("", "https://new.example.test", false, replacement())
                    .is_err()
            );
            let repair = PairingStore::new(dir.path(), &kc)
                .repair_interrupted_publication(false)
                .unwrap();
            let cfg = load_or_default_config(&store.config_path()).unwrap();
            assert_eq!(cfg.mode, old.mode);
            if owner {
                assert!(matches!(repair, PublicationRepair::Completed(_)));
                assert!(!dir.path().join(CARRY_FILE).exists());
                assert!(matches!(
                    store.repair_interrupted_publication(false).unwrap(),
                    PublicationRepair::Nothing
                ));
                assert_eq!(cfg.upstream_url, "https://new.example.test");
                assert!(
                    store
                        .read_pairing_credential(false)
                        .is_ok_and(|(_, c)| c.enrolment == "next")
                );
            } else {
                assert!(matches!(repair, PublicationRepair::RolledBack));
                assert_eq!(cfg.upstream_url, old.upstream_url);
                assert_eq!(cfg.pairing_revision, old.pairing_revision);
                assert!(fs::read(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap() == previous);
                assert!(matches!(
                    store.repair_interrupted_publication(false).unwrap(),
                    PublicationRepair::Unchecked
                ));
            }
            assert!(!dir.path().join(".pairing-carry-over.json").exists());
        }
    }

    const CARRY_FILE: &str = ".pairing-carry-over.json";
    thread_local! {
        pub(super) static BEFORE_PAIRING: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
    }

    /// `config.json` cannot be read after the join. The answer tells the switch that this join
    /// itself saved, and not the one from before.
    #[tokio::test]
    async fn a_join_tells_the_command_switch_that_it_saved() {
        let dir = tempfile::tempdir().unwrap();
        let kc = cashpilot_desktop_app::FakeKeychain::new(true);
        let server = "https://hub.example.test";
        let old = serde_json::json!({"mode": "follower", "upstreamUrl": server});
        fs::write(dir.path().join(CONFIG_FILE), old.to_string()).unwrap();
        BEFORE_PAIRING.set(Some(|dir| {
            fs::write(dir.join(CONFIG_FILE), "{ no settings").unwrap();
        }));
        let got = crate::mode::enrol_pairing(
            dir.path(),
            Vec::new(),
            &kc,
            &crate::FakeUpstreamTransport::default(),
            &cashpilot_desktop_app::JoinRequest::new(server, "enr"),
            &Pairing::default(),
            None,
            "my-pc",
            "cid",
            "",
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(got.ok);
        assert!(!got.server_commands_on);
    }

    #[test]
    fn carry_retry_fleet_leave_after_interrupted_join() {
        let dir = tempfile::tempdir().unwrap();
        let kc = cashpilot_desktop_app::FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        seed_carry_over(&store);
        store.set_stop_after_marker(true);
        assert!(
            store
                .publish_pairing("", "https://new.example.test", false, replacement())
                .is_err()
        );
        store.set_stop_after_marker(false);
        let left = store
            .publish_pairing(
                "",
                "",
                false,
                PairingCredential {
                    revision: String::new(),
                    worker: String::new(),
                    enrolment: String::new(),
                },
            )
            .unwrap();
        assert!(!dir.path().join(CARRY_FILE).exists());
        for _ in 0..2 {
            assert!(matches!(
                store.repair_interrupted_publication(false).unwrap(),
                PublicationRepair::Nothing
            ));
            assert_eq!(store.read_pairing().unwrap().unwrap(), left);
            assert_eq!(
                load_or_default_config(&store.config_path()).unwrap().mode,
                MODE_LEAD
            );
        }
    }

    #[test]
    fn carry_retry_fleet_join_after_marker_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let kc = cashpilot_desktop_app::FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let (mut cfg, _) = seed_carry_over(&store);
        PendingCarryOver::preserve(dir.path(), &cfg, "attempt")
            .unwrap()
            .unwrap();
        cfg.pairing_revision.clear();
        save_config(&store.config_path(), &cfg).unwrap();
        let next = store
            .publish_pairing("", "https://next.example.test", false, replacement())
            .unwrap();
        for _ in 0..2 {
            assert!(matches!(
                store.repair_interrupted_publication(false).unwrap(),
                PublicationRepair::Nothing
            ));
            assert_eq!(store.read_pairing().unwrap().unwrap(), next);
            assert!(!dir.path().join(CARRY_FILE).exists());
        }
    }

    fn block_cleanup(dir: &Path) {
        fs::rename(dir.join(CARRY_FILE), dir.join("held")).unwrap();
        fs::create_dir(dir.join(CARRY_FILE)).unwrap();
    }

    #[test]
    fn carry_retry_fleet_committed_cleanup() {
        for during_repair in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir, Some("pc"))
                .unwrap();
            let kc = cashpilot_desktop_app::FakeKeychain::new(true);
            let store = PairingStore::new(dir, &kc);
            seed_carry_over(&store);
            store.set_stop_after_marker(during_repair);
            BEFORE_PAIRING.set(Some(block_cleanup));
            let outcome =
                store.publish_pairing("", "https://next.example.test", false, replacement());
            if during_repair {
                assert!(outcome.is_err());
                assert!(matches!(
                    store.repair_interrupted_publication(false).unwrap(),
                    PublicationRepair::Completed(_)
                ));
            } else {
                assert!(outcome.is_ok());
            }
            assert!(matches!(
                store.repair_interrupted_publication(false).unwrap(),
                PublicationRepair::Nothing
            ));
            fs::remove_dir(dir.join(CARRY_FILE)).unwrap();
            fs::rename(dir.join("held"), dir.join(CARRY_FILE)).unwrap();
            for _ in 0..2 {
                assert!(matches!(
                    store.repair_interrupted_publication(false).unwrap(),
                    PublicationRepair::Nothing
                ));
                assert!(!dir.join(CARRY_FILE).exists());
                assert!(
                    store
                        .read_pairing_credential(false)
                        .is_ok_and(|(_, c)| c.enrolment == "next")
                );
            }
        }
    }

    #[test]
    fn carry_retry_fleet_reports_both_errors() {
        let dir = tempfile::tempdir().unwrap();
        let kc = cashpilot_desktop_app::FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let (_, old) = seed_carry_over(&store);
        store.set_fail_pairing_writes(Some("pairing write injected".to_owned()));
        BEFORE_PAIRING.set(Some(|dir| {
            fs::remove_file(dir.join(FALLBACK_PAIRING_ALT)).unwrap();
            fs::create_dir(dir.join(FALLBACK_PAIRING_ALT)).unwrap();
        }));
        let err = store
            .publish_pairing("", "https://new.example.test", false, replacement())
            .unwrap_err()
            .to_string();
        assert!(err.contains("pairing write injected") && err.contains(CARRY_FILE));
        fs::remove_dir(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                store.repair_interrupted_publication(false).unwrap(),
                PublicationRepair::Unchecked
            ));
            assert!(fs::read(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap() == old);
        }
    }
}
