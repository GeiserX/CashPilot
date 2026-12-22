//! Regression & red-proof tests for:
//! - R5-1 (Finding 6 + daemon restriction): `backup_missing` user-confirmed recovery,
//!   crash-safe private consent log validation, torn-tail/symlink refusal, and Window-only gate.
//! - D12 (Findings 1, 2, 3): durable snapshot invalidation on post-manifest failure,
//!   prior launch authority capture & preservation (plistless, unreadable, loaded/disk mismatch,
//!   stopped service), and incomplete rollback error/marker retention.
//! - A takeover killed at every point it passes, or with a full disk at every write: the old
//!   helper never gets data this version may have changed, never runs beside this version's
//!   helper, and a later launch always finishes the takeover.

use cashpilot_desktop_runtime::{
    crypto::MasterKey,
    fault,
    keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret},
    paths::TargetOs,
    takeover::{
        self, BACKUP_MISSING_CONSENT_TOKEN, BackupMissingConsent, CallerRole, Clock,
        FENCE_ROLLBACK_FILE, FENCED_FROM_FILE, FenceRollbackState, HelperRegistrar,
        ObservedProcessRole, ProcIdentity, ProcProbe, ProcessTable, RegistrationStatus,
        RewriteResult, StopSignal, TAKEOVER_LOG_REL, TAKEOVER_RUN_DIR, TakeoverContext,
        TakeoverFault, TakeoverState, read_takeover_consent_log, read_takeover_record,
        verify_loaded_executable_matches_registration,
    },
    upgrade::{
        BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE, BACKUP_VERIFICATION_MARKER, BackupState,
        inspect_pre_300_backup,
    },
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tempfile::TempDir;

#[derive(Default)]
struct FakeKeychain {
    entries: Mutex<BTreeMap<(String, String), String>>,
}

impl FakeKeychain {
    fn with_master_key(key: &MasterKey) -> Self {
        let kc = Self::default();
        kc.entries.lock().unwrap().insert(
            (KEYRING_SERVICE.to_owned(), ACCOUNT_MASTER_KEY.to_owned()),
            key.to_base64(),
        );
        kc
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        self.entries
            .lock()
            .unwrap()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .map(Secret::new)
            .ok_or(KeychainError::NotFound)
    }

    fn set(&self, service: &str, account: &str, secret: &Secret) -> Result<(), KeychainError> {
        self.entries.lock().unwrap().insert(
            (service.to_owned(), account.to_owned()),
            secret.expose().to_owned(),
        );
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        self.entries
            .lock()
            .unwrap()
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }

    fn is_always_present(&self) -> bool {
        true
    }
}

struct FakeClock {
    now_ms: AtomicU64,
}

impl FakeClock {
    fn new(start_ms: u64) -> Self {
        Self {
            now_ms: AtomicU64::new(start_ms),
        }
    }
}

impl Clock for FakeClock {
    fn now_rfc3339(&self) -> String {
        "2026-12-20T19:00:00Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
    fn sleep(&self, dur: Duration) {
        self.now_ms
            .fetch_add(dur.as_millis().max(1) as u64, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FakeProcessTable {
    procs: Mutex<BTreeMap<u32, ProcIdentity>>,
    signaled: Mutex<Vec<u32>>,
}

impl FakeProcessTable {
    fn add_daemon(&self, pid: u32, exe: &str, start_ms: i64, data_dir: &std::path::Path) {
        self.procs.lock().unwrap().insert(
            pid,
            ProcIdentity {
                exe_path: exe.to_owned(),
                start_time_ms: start_ms,
                role: ObservedProcessRole::Daemon,
                argv_known: true,
                data_dir: Some(data_dir.to_string_lossy().into_owned()),
                env_known: true,
                env_vars: BTreeMap::new(),
            },
        );
    }

    fn signaled_pids(&self) -> Vec<u32> {
        self.signaled.lock().unwrap().clone()
    }
}

impl ProcessTable for FakeProcessTable {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.procs.lock().unwrap().keys().copied().collect())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
            .map(ProcProbe::Alive)
            .unwrap_or(ProcProbe::Gone)
    }
    fn signal(&self, pid: u32, _sig: StopSignal) -> Result<(), String> {
        self.signaled.lock().unwrap().push(pid);
        self.procs.lock().unwrap().remove(&pid);
        Ok(())
    }
}

struct FakeRegistrar {
    exe: Mutex<Option<String>>,
    content: Mutex<Option<String>>,
    fence_calls: Mutex<usize>,
    unregistered_fences: Mutex<usize>,
    rollback_calls: Mutex<Vec<FenceRollbackState>>,
    service_running: Mutex<bool>,
    fail_capture: Mutex<Option<String>>,
    fail_rollback: Mutex<Option<String>>,
    captured_exe_override: Mutex<Option<String>>,
    /// Simulate disk plist already current (`Unchanged`) while an older loaded job was unloaded.
    disk_already_current_loaded_old: Mutex<bool>,
    fail_fence_once: Mutex<Option<String>>,
    prior_job_loaded_override: Mutex<Option<bool>>,
}

impl FakeRegistrar {
    fn registered(exe: &str, content: &str, active: bool) -> Self {
        Self {
            exe: Mutex::new(Some(exe.to_owned())),
            content: Mutex::new(Some(content.to_owned())),
            fence_calls: Mutex::new(0),
            unregistered_fences: Mutex::new(0),
            rollback_calls: Mutex::new(Vec::new()),
            service_running: Mutex::new(active),
            fail_capture: Mutex::new(None),
            fail_rollback: Mutex::new(None),
            captured_exe_override: Mutex::new(None),
            disk_already_current_loaded_old: Mutex::new(false),
            fail_fence_once: Mutex::new(None),
            prior_job_loaded_override: Mutex::new(None),
        }
    }

    fn empty(loaded_without_plist: bool) -> Self {
        Self {
            exe: Mutex::new(None),
            content: Mutex::new(None),
            fence_calls: Mutex::new(0),
            unregistered_fences: Mutex::new(0),
            rollback_calls: Mutex::new(Vec::new()),
            service_running: Mutex::new(loaded_without_plist),
            fail_capture: Mutex::new(None),
            fail_rollback: Mutex::new(None),
            captured_exe_override: Mutex::new(None),
            disk_already_current_loaded_old: Mutex::new(false),
            fail_fence_once: Mutex::new(None),
            prior_job_loaded_override: Mutex::new(None),
        }
    }
}

impl HelperRegistrar for FakeRegistrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(self.exe.lock().unwrap().clone())
    }

    fn registration_content(&self) -> Result<Option<String>, String> {
        Ok(self.content.lock().unwrap().clone())
    }

    fn capture_rollback_state(&self) -> Result<FenceRollbackState, String> {
        if let Some(err) = self.fail_capture.lock().unwrap().clone() {
            return Err(err);
        }
        let prior_exe = self.exe.lock().unwrap().clone();
        if let (Some(actual), Some(expected)) = (
            self.captured_exe_override.lock().unwrap().clone(),
            prior_exe.as_deref(),
        ) {
            verify_loaded_executable_matches_registration(&actual, expected)?;
        }
        let had_registration = prior_exe.is_some();
        let prior_content = self.content.lock().unwrap().clone();
        let prior_service_active = *self.service_running.lock().unwrap();
        Ok(FenceRollbackState {
            prior_exe,
            prior_content,
            had_registration,
            prior_service_active,
            prior_job_loaded: self
                .prior_job_loaded_override
                .lock()
                .unwrap()
                .unwrap_or(prior_service_active),
            fence_pending: false,
        })
    }

    fn fence_launch_authority(
        &self,
        exec_path: &str,
        _args: &[String],
    ) -> Result<RewriteResult, String> {
        *self.fence_calls.lock().unwrap() += 1;
        if let Some(err) = self.fail_fence_once.lock().unwrap().take() {
            *self.exe.lock().unwrap() = Some(exec_path.to_owned());
            *self.content.lock().unwrap() = Some(format!("fenced:{exec_path}"));
            return Err(err);
        }
        if *self.disk_already_current_loaded_old.lock().unwrap() {
            *self.service_running.lock().unwrap() = false;
            return Ok(RewriteResult::Unchanged);
        }
        *self.exe.lock().unwrap() = Some(exec_path.to_owned());
        *self.content.lock().unwrap() = Some(format!("fenced:{exec_path}"));
        *self.service_running.lock().unwrap() = false;
        Ok(RewriteResult::Rewritten)
    }

    fn fence_unregistered_launch_authority(
        &self,
        _exec_path: &str,
        before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        if *self.service_running.lock().unwrap() {
            before_unload()?;
            *self.unregistered_fences.lock().unwrap() += 1;
            *self.service_running.lock().unwrap() = false;
            return Ok(true);
        }
        Ok(false)
    }

    fn rollback_fence(&self, state: &FenceRollbackState) -> Result<bool, String> {
        self.rollback_calls.lock().unwrap().push(state.clone());
        if let Some(err) = self.fail_rollback.lock().unwrap().clone() {
            return Err(err);
        }
        if !state.had_registration {
            return Ok(false);
        }
        let Some(raw) = state.prior_content.as_deref() else {
            return Err("missing prior content".to_owned());
        };
        let restored_exe = state
            .prior_exe
            .clone()
            .unwrap_or_else(|| raw.strip_prefix("legacy:").unwrap_or(raw).to_owned());
        *self.exe.lock().unwrap() = Some(restored_exe);
        *self.content.lock().unwrap() = Some(raw.to_owned());
        // Preserve stopped services as stopped!
        *self.service_running.lock().unwrap() = state.prior_service_active;
        Ok(true)
    }

    fn rewrite_in_place(
        &self,
        exec_path: &str,
        _args: &[String],
        _force_reload: bool,
    ) -> Result<RewriteResult, String> {
        let mut guard = self.exe.lock().unwrap();
        let changed = guard.as_deref() != Some(exec_path);
        *guard = Some(exec_path.to_owned());
        *self.content.lock().unwrap() = Some(format!("rewritten:{exec_path}"));
        *self.service_running.lock().unwrap() = true;
        Ok(if changed {
            RewriteResult::Rewritten
        } else {
            RewriteResult::Unchanged
        })
    }
}

fn seed_fresh_install_done(app_dir: &std::path::Path, own_exe: &str) {
    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty(false);
    let clock = FakeClock::new(1_000_000);
    let env = BTreeMap::new();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        app_dir,
        None,
        &env,
        100,
        None,
        own_exe,
        1_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert_eq!(out.reason, "fresh_install");
}

fn seed_legacy_2x(dir: &TempDir) -> std::path::PathBuf {
    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(data_dir.join("config.json"), r#"{"currency":"USD"}"#).unwrap();
    let db_path = data_dir.join(DATABASE_NAME);
    {
        let store = Store::open(&data_dir).unwrap();
        drop(store);
    }
    assert!(db_path.is_file());
    db_path
}

#[test]
fn r5_1_automatic_refusal_preserved_and_user_confirmed_recovery_writes_consent_log() {
    let dir = TempDir::new().unwrap();
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";

    seed_fresh_install_done(dir.path(), own_exe);

    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    procs.add_daemon(4242, legacy_exe, 500_000, dir.path());
    let reg = FakeRegistrar::registered(legacy_exe, &format!("legacy:{legacy_exe}"), true);
    let clock = FakeClock::new(2_000_000);
    let env = BTreeMap::new();

    // 1. Automatic launch (no consent): MUST refuse with backup_missing and stop NOTHING.
    let ctx_auto = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        200,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let auto_out = takeover::run(&ctx_auto).unwrap();
    assert_eq!(auto_out.state, TakeoverState::Refused);
    assert_eq!(auto_out.reason, "backup_missing");
    assert!(auto_out.stopped_pids.is_empty());
    assert!(procs.signaled_pids().is_empty());
    assert_eq!(
        read_takeover_record(dir.path()).unwrap().state,
        TakeoverState::Done
    );
    assert!(read_takeover_consent_log(dir.path()).unwrap().is_empty());

    // 2. Daemon role CANNOT authorize continuing without a backup even with a valid consent.
    let ctx_daemon = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        205,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_backup_missing_consent(BackupMissingConsent::new("rollback lost"));
    let daemon_out = takeover::run(&ctx_daemon).unwrap();
    assert_eq!(daemon_out.state, TakeoverState::Refused);
    assert_eq!(daemon_out.reason, "backup_missing");
    assert!(procs.signaled_pids().is_empty());

    // 3. Invalid consent (wrong token or blank acknowledged_loss): STILL refused, stops NOTHING.
    let ctx_bad_token = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        201,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_backup_missing_consent(BackupMissingConsent {
        token: "wrong-token".to_owned(),
        acknowledged_loss: "rollback snapshot will not exist".to_owned(),
    });
    assert_eq!(
        takeover::run(&ctx_bad_token).unwrap().reason,
        "backup_missing"
    );
    assert!(procs.signaled_pids().is_empty());

    let ctx_blank_loss = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        202,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_backup_missing_consent(BackupMissingConsent::new("   "));
    assert_eq!(
        takeover::run(&ctx_blank_loss).unwrap().reason,
        "backup_missing"
    );
    assert!(procs.signaled_pids().is_empty());

    // 4. Valid explicit user-confirmed Window consent: stops old helper, completes demotion, logs consent.
    let loss_note = "Pre-3.0.0 rollback snapshot of config and database will not be created.";
    let ctx_confirmed = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        203,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_backup_missing_consent(BackupMissingConsent::new(loss_note));

    let confirmed_out = takeover::run(&ctx_confirmed).unwrap();
    assert_eq!(
        confirmed_out.state,
        TakeoverState::Done,
        "confirmed_out: {confirmed_out:?}"
    );
    assert_eq!(confirmed_out.stopped_pids, vec![4242]);
    assert_eq!(procs.signaled_pids(), vec![4242]);
    assert_eq!(reg.registered_exe().unwrap().as_deref(), Some(own_exe));

    let log = read_takeover_consent_log(dir.path()).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].event, "backup_missing_continue_without_backup");
    assert_eq!(log[0].token, BACKUP_MISSING_CONSENT_TOKEN);
    assert_eq!(log[0].acknowledged_loss, loss_note);
    assert_eq!(log[0].role, "window");
    assert_eq!(log[0].own_pid, 203);
    assert_eq!(log[0].own_exe, own_exe);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(dir.path().join(TAKEOVER_LOG_REL))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "consent log must be private 0600");
    }
}

#[test]
fn r5_1_finding6_refuses_torn_tail_and_symlink_consent_log_before_stopping_helpers() {
    let dir = TempDir::new().unwrap();
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    seed_fresh_install_done(dir.path(), own_exe);

    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    procs.add_daemon(4343, legacy_exe, 500_000, dir.path());
    let reg = FakeRegistrar::registered(legacy_exe, &format!("legacy:{legacy_exe}"), true);
    let clock = FakeClock::new(2_000_000);
    let env = BTreeMap::new();

    // 1. Torn trailing line (no newline / partial JSON): MUST fail closed before stopping helpers.
    let log_path = dir.path().join(TAKEOVER_LOG_REL);
    fs::write(&log_path, r#"{"event":"truncated"#).unwrap();
    let ctx_torn = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        210,
        None,
        own_exe,
        2_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_backup_missing_consent(BackupMissingConsent::new("loss acknowledged"));
    let torn_out = takeover::run(&ctx_torn).unwrap();
    assert_eq!(torn_out.state, TakeoverState::Refused);
    assert_eq!(torn_out.reason, "consent_log_error");
    assert!(procs.signaled_pids().is_empty());

    // 2. Non-regular file (symlink on unix): MUST fail closed before stopping helpers.
    #[cfg(unix)]
    {
        fs::remove_file(&log_path).unwrap();
        let target = dir.path().join("decoy.log");
        fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, &log_path).unwrap();
        let sym_out = takeover::run(&ctx_torn).unwrap();
        assert_eq!(sym_out.state, TakeoverState::Refused);
        assert_eq!(sym_out.reason, "consent_log_error");
        assert!(procs.signaled_pids().is_empty());
    }
}

#[test]
fn d12_finding1_post_manifest_failure_invalidates_snapshot_and_retry_captures_writer_commit() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_legacy_2x(&dir);

    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    let legacy_content = format!("legacy:{legacy_exe}");

    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    procs.add_daemon(5151, legacy_exe, 500_000, dir.path());
    let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, true);
    let clock = FakeClock::new(3_000_000);
    let env = BTreeMap::new();

    // 1. Simulate post-manifest failure (e.g. dir sync fails AFTER manifest.json is published).
    let ctx_fail = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        300,
        None,
        own_exe,
        3_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
    .with_fault(TakeoverFault::SnapshotPostManifestFailure);

    let fail_out = takeover::run(&ctx_fail).unwrap();
    assert_eq!(fail_out.state, TakeoverState::Refused);
    assert_eq!(fail_out.registration, RegistrationStatus::Unchanged);
    assert_eq!(reg.registered_exe().unwrap().as_deref(), Some(legacy_exe));
    assert!(*reg.service_running.lock().unwrap());

    // Manifest MUST be durably removed before resuming the writer!
    let manifest_path = dir
        .path()
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join(BACKUP_MANIFEST_FILE);
    assert!(
        !manifest_path.exists(),
        "stale manifest.json must be removed before resuming old helper"
    );

    // 2. Restored old helper commits a new row into the SAME DB file before retry.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO runtime_events(slug, event, detail, created_at) \
             VALUES ('d12', 'post_rollback_commit', 'written-after-rollback', '2026-12-20T19:01:00Z')",
            [],
        )
        .unwrap();
    }

    // 3. Retry takeover (also testing a concurrent commit at the fence/stop boundary):
    //    MUST take a fresh snapshot after quiescence capturing BOTH commits!
    procs.add_daemon(5252, legacy_exe, 3_000_500, dir.path());
    let ctx_retry = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        301,
        None,
        own_exe,
        3_001_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
    .with_fault(TakeoverFault::CommitAtFenceBoundary);

    let retry_out = takeover::run(&ctx_retry).unwrap();
    assert_eq!(retry_out.state, TakeoverState::Done, "{retry_out:?}");
    assert_eq!(retry_out.registration, RegistrationStatus::Rewritten);
    assert_eq!(retry_out.stopped_pids, vec![5252]);

    let snap_db = dir
        .path()
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join("data")
        .join(DATABASE_NAME);
    let conn = rusqlite::Connection::open(&snap_db).unwrap();
    let post_rb: String = conn
        .query_row(
            "SELECT detail FROM runtime_events WHERE event = 'post_rollback_commit' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("fresh retry snapshot must contain row committed by restored writer");
    assert_eq!(post_rb, "written-after-rollback");
    let boundary: String = conn
        .query_row(
            "SELECT detail FROM runtime_events WHERE event = 'boundary_commit' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("fresh retry snapshot must contain row committed at fence/stop boundary");
    assert_eq!(boundary, "committed-at-fence-boundary");
}

#[test]
fn d12_finding2_and_3_plistless_unreadable_mismatch_stopped_and_failed_rollback() {
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    let legacy_content = format!("legacy:{legacy_exe}");
    let env = BTreeMap::new();

    // Case A (Finding 2): Plistless loaded job when snapshot is needed -> refuse BEFORE unloading.
    {
        let dir = TempDir::new().unwrap();
        let _ = seed_legacy_2x(&dir);
        let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::empty(true); // loaded but idle job, no plist on disk
        *reg.service_running.lock().unwrap() = false;
        *reg.prior_job_loaded_override.lock().unwrap() = Some(true);
        let clock = FakeClock::new(4_000_000);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            dir.path(),
            None,
            &env,
            400,
            None,
            own_exe,
            4_000_000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024));
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "registration_failed");
        assert_eq!(*reg.unregistered_fences.lock().unwrap(), 0);
        assert!(!*reg.service_running.lock().unwrap());
    }

    // Case B (Finding 2): Unreadable prior registration -> refuse BEFORE fencing.
    {
        let dir = TempDir::new().unwrap();
        let _ = seed_legacy_2x(&dir);
        let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, true);
        *reg.fail_capture.lock().unwrap() = Some("permission denied reading plist".to_owned());
        let clock = FakeClock::new(4_000_000);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            dir.path(),
            None,
            &env,
            401,
            None,
            own_exe,
            4_000_000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024));
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "registration_failed");
        assert_eq!(*reg.fence_calls.lock().unwrap(), 0);
    }

    // Case C (Finding 2): Disk plist already current (Unchanged) while older job unloaded ->
    // rollback STILL runs, AND a previously stopped service stays stopped (prior_service_active=false).
    {
        let dir = TempDir::new().unwrap();
        let _ = seed_legacy_2x(&dir);
        let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, false); // stopped!
        *reg.disk_already_current_loaded_old.lock().unwrap() = true;
        let clock = FakeClock::new(4_000_000);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            dir.path(),
            None,
            &env,
            402,
            None,
            own_exe,
            4_000_000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
        .with_fault(TakeoverFault::SnapshotDamagedAfterWrite);
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.registration, RegistrationStatus::Unchanged);
        assert_eq!(reg.rollback_calls.lock().unwrap().len(), 1);
        assert!(
            !*reg.service_running.lock().unwrap(),
            "previously stopped service must remain stopped after rollback"
        );
    }

    // Case C2 (Finding 2): loaded executable differs from the registration on disk ->
    // refuse before unloading the loaded job.
    {
        let dir = TempDir::new().unwrap();
        let _ = seed_legacy_2x(&dir);
        let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, true);
        *reg.captured_exe_override.lock().unwrap() =
            Some("/Applications/Other.app/Contents/MacOS/CashPilot".to_owned());
        let clock = FakeClock::new(4_000_000);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            dir.path(),
            None,
            &env,
            404,
            None,
            own_exe,
            4_000_000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024));
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "registration_failed");
        assert_eq!(*reg.fence_calls.lock().unwrap(), 0);
        assert!(*reg.service_running.lock().unwrap());
    }

    // Case D (Finding 3): Rollback restart failure surfaces error, keeps recovery markers,
    // and preserves original authority for subsequent retry.
    {
        let dir = TempDir::new().unwrap();
        let _ = seed_legacy_2x(&dir);
        let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, true);
        *reg.fail_rollback.lock().unwrap() = Some("systemctl --user start exited 1".to_owned());
        let clock = FakeClock::new(4_000_000);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            dir.path(),
            None,
            &env,
            403,
            None,
            own_exe,
            4_000_000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
        .with_fault(TakeoverFault::SnapshotDamagedAfterWrite);
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.registration, RegistrationStatus::Rewritten);
        assert!(out.detail.contains("systemctl --user start exited 1"));
        assert!(
            dir.path()
                .join(TAKEOVER_RUN_DIR)
                .join(FENCED_FROM_FILE)
                .exists(),
            "fenced-from.json must be retained when rollback fails"
        );
        assert!(
            dir.path()
                .join(TAKEOVER_RUN_DIR)
                .join(FENCE_ROLLBACK_FILE)
                .exists(),
            "fence-rollback.json must be retained when rollback fails"
        );
    }
}

#[test]
fn d12_loaded_but_idle_job_keeps_loaded_state_separate_from_running() {
    let dir = TempDir::new().unwrap();
    let _ = seed_legacy_2x(&dir);
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    let legacy_content = format!("legacy:{legacy_exe}");
    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, false);
    *reg.prior_job_loaded_override.lock().unwrap() = Some(true);
    let env = BTreeMap::new();
    let clock = FakeClock::new(4_500_000);
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        407,
        None,
        own_exe,
        4_500_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
    .with_fault(TakeoverFault::SnapshotDamagedAfterWrite);
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    let rollback = reg.rollback_calls.lock().unwrap();
    assert_eq!(rollback.len(), 1);
    assert!(rollback[0].prior_job_loaded);
    assert!(!rollback[0].prior_service_active);
    assert!(rollback[0].fence_pending);
}

#[test]
fn d12_failed_reload_identical_retry_rolls_back_durable_fence() {
    let dir = TempDir::new().unwrap();
    let _ = seed_legacy_2x(&dir);
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    let legacy_content = format!("legacy:{legacy_exe}");
    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::registered(legacy_exe, &legacy_content, true);
    *reg.fail_fence_once.lock().unwrap() = Some("daemon-reload failed".to_owned());
    let env = BTreeMap::new();
    let clock = FakeClock::new(5_000_000);
    let first = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        405,
        None,
        own_exe,
        5_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024));
    let first_out = takeover::run(&first).unwrap();
    assert_eq!(first_out.state, TakeoverState::Refused);
    assert!(
        dir.path()
            .join(TAKEOVER_RUN_DIR)
            .join(FENCE_ROLLBACK_FILE)
            .exists()
    );

    *reg.disk_already_current_loaded_old.lock().unwrap() = true;
    let second = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        dir.path(),
        None,
        &env,
        406,
        None,
        own_exe,
        5_000_000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024))
    .with_fault(TakeoverFault::SnapshotDamagedAfterWrite);
    let second_out = takeover::run(&second).unwrap();
    assert_eq!(second_out.state, TakeoverState::Refused);
    assert_eq!(second_out.registration, RegistrationStatus::Unchanged);
    assert_eq!(reg.rollback_calls.lock().unwrap().len(), 1);
    assert_eq!(reg.registered_exe().unwrap().as_deref(), Some(legacy_exe));
    assert_eq!(
        reg.registration_content().unwrap().as_deref(),
        Some(legacy_content.as_str())
    );
}

const OWN_EXE: &str = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
const OLD_EXE: &str = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
/// Files whose absence would mean that this version has not touched the folder.
#[cfg(unix)]
const CONTROL_FILES: [&str; 3] = [
    "data/takeover.json",
    ".takeover.run/fence-rollback.json",
    ".takeover.run/fenced-from.json",
];
const RECORD: &str = "data/takeover.json";

/// One computer between two launches: the data folder, the helper registration, and whether
/// the old helper runs.
struct Machine {
    dir: TempDir,
    exe: Option<String>,
    content: Option<String>,
    service_running: bool,
    old_helper_alive: bool,
}

struct Launch {
    out: Result<takeover::TakeoverOutcome, String>,
    /// The first point where the trouble really happened.
    hit: Option<String>,
    /// How often control went back to the old helper.
    rollbacks: usize,
    /// The computer as a kill at each point leaves it.
    kills: Vec<(String, Machine)>,
}

/// What goes wrong in a launch.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Trouble {
    None,
    Fault(TakeoverFault),
    /// The disk is full from the nth private write on.
    DiskFullFrom(usize),
    /// Only the nth private write fails.
    WriteFails(usize),
    /// The nth private write lands, but its folder is not synced.
    SyncFails(usize),
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        // Windows does not let another handle read a locked file. A kill frees the locks, and
        // neither file says anything after it.
        let name = entry.file_name().to_string_lossy().into_owned();
        if cfg!(windows) && (name.ends_with(".lock") || name.ends_with("-shm")) {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Machine {
    /// A 2.x install whose config Step 7 rewrites, with its helper running.
    fn with_2x() -> Self {
        let dir = TempDir::new().unwrap();
        seed_legacy_2x(&dir);
        fs::write(
            dir.path().join("config.json"),
            r#"{"currency":"USD","timezone":"Europe/Madrid"}"#,
        )
        .unwrap();
        Self::old_helper_in(dir)
    }

    /// This version used the folder first, then the old version's helper took it.
    fn done_then_2x_helper() -> Self {
        let dir = TempDir::new().unwrap();
        seed_fresh_install_done(dir.path(), OWN_EXE);
        drop(Store::open(dir.path().join("data")).unwrap());
        Self::old_helper_in(dir)
    }

    /// A finished takeover, after which the old version ran again and wrote its config.
    fn done_then_2x_config() -> Self {
        let mut machine = Self::with_2x();
        assert_done(&machine.launch(Trouble::None, false));
        fs::remove_dir_all(machine.path("backups")).unwrap();
        fs::write(
            machine.path("config.json"),
            r#"{"currency":"USD","timezone":"Europe/Madrid"}"#,
        )
        .unwrap();
        Self::old_helper_in(machine.dir)
    }

    fn old_helper_in(dir: TempDir) -> Self {
        Self {
            dir,
            exe: Some(OLD_EXE.to_owned()),
            content: Some(format!("legacy:{OLD_EXE}")),
            service_running: true,
            old_helper_alive: true,
        }
    }

    fn path(&self, rel: &str) -> std::path::PathBuf {
        self.dir.path().join(rel)
    }

    fn copy(&self) -> Self {
        let dir = TempDir::new().unwrap();
        copy_tree(self.dir.path(), dir.path());
        Self {
            dir,
            exe: self.exe.clone(),
            content: self.content.clone(),
            service_running: self.service_running,
            old_helper_alive: self.old_helper_alive,
        }
    }

    fn launch(&mut self, trouble: Trouble, consent: bool) -> Launch {
        self.launch_with(trouble, consent, false)
    }

    fn launch_with(&mut self, trouble: Trouble, consent: bool, record: bool) -> Launch {
        const OLD_PID: u32 = 9001;
        let reg = Rc::new(FakeRegistrar::empty(self.service_running));
        *reg.exe.lock().unwrap() = self.exe.clone();
        *reg.content.lock().unwrap() = self.content.clone();
        let procs = Rc::new(FakeProcessTable::default());
        if self.old_helper_alive {
            procs.add_daemon(OLD_PID, OLD_EXE, 500_000, self.dir.path());
        }
        let kills = Rc::new(std::cell::RefCell::new(Vec::new()));
        let hit = Rc::new(std::cell::RefCell::new(None));
        let hook = {
            let (reg, procs, kills) = (reg.clone(), procs.clone(), kills.clone());
            let hit = hit.clone();
            let app = self.dir.path().to_path_buf();
            let mut writes = 0;
            let mut synced = 0;
            move |point: &str| {
                let is_write = point.starts_with("write ");
                let is_sync = point.starts_with("renamed ");
                writes += usize::from(is_write);
                synced += usize::from(is_sync);
                let fails = match trouble {
                    Trouble::DiskFullFrom(n) => is_write && writes >= n,
                    Trouble::WriteFails(n) => is_write && writes == n,
                    Trouble::SyncFails(n) => is_sync && synced == n,
                    Trouble::None | Trouble::Fault(_) => false,
                };
                let ours_runs = *reg.service_running.lock().unwrap()
                    && reg.exe.lock().unwrap().as_deref() == Some(OWN_EXE);
                assert!(
                    !(ours_runs && procs.procs.lock().unwrap().contains_key(&OLD_PID)),
                    "two helpers run at '{point}'"
                );
                if fails {
                    hit.borrow_mut().get_or_insert_with(|| point.to_owned());
                    return Err(std::io::ErrorKind::StorageFull.into());
                }
                if record && !is_write {
                    let dir = TempDir::new().unwrap();
                    copy_tree(&app, dir.path());
                    let exe = reg.exe.lock().unwrap().clone();
                    let service_running = *reg.service_running.lock().unwrap();
                    let old_helper_alive = procs.procs.lock().unwrap().contains_key(&OLD_PID)
                        || (service_running && exe.as_deref() == Some(OLD_EXE));
                    kills.borrow_mut().push((
                        point.to_owned(),
                        Machine {
                            dir,
                            exe,
                            content: reg.content.lock().unwrap().clone(),
                            service_running,
                            old_helper_alive,
                        },
                    ));
                }
                Ok(())
            }
        };
        let kc = FakeKeychain::with_master_key(&MasterKey::from_bytes(&[7; 32]).unwrap());
        let clock = FakeClock::new(2_000_000);
        let env = BTreeMap::new();
        let mut ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            self.dir.path(),
            None,
            &env,
            300,
            None,
            OWN_EXE,
            2_000_000,
            &*procs,
            &*reg,
            &kc,
            &clock,
        )
        .with_free_disk_bytes(Ok(10 * 1024 * 1024 * 1024));
        if consent {
            ctx = ctx.with_backup_missing_consent(BackupMissingConsent::new("no way back"));
        }
        if let Trouble::Fault(fault) = trouble {
            ctx = ctx.with_fault(fault);
        }
        fault::set_hook(Some(Box::new(hook)));
        let out = takeover::run(&ctx);
        fault::set_hook(None);
        self.exe = reg.exe.lock().unwrap().clone();
        self.content = reg.content.lock().unwrap().clone();
        self.service_running = *reg.service_running.lock().unwrap();
        self.old_helper_alive = procs.procs.lock().unwrap().contains_key(&OLD_PID)
            || (self.service_running && self.exe.as_deref() == Some(OLD_EXE));
        let rollbacks = reg.rollback_calls.lock().unwrap().len();
        drop(ctx);
        Launch {
            out,
            hit: hit.take(),
            rollbacks,
            kills: kills.take(),
        }
    }

    /// Whether this version may have written to the user's data: it was `Done` here once,
    /// or Step 7 wrote at least one file.
    fn data_changed(&self, used_before: bool) -> bool {
        let config = fs::read_to_string(self.path("config.json")).unwrap_or_default();
        used_before || !config.contains("timezone") || self.path("data/.client_id").exists()
    }

    fn old_helper_writes(&self, detail: &str) {
        let db = rusqlite::Connection::open(self.path("data").join(DATABASE_NAME)).unwrap();
        db.execute(
            "INSERT INTO runtime_events(slug, event, detail, created_at) \
             VALUES ('old', 'old_helper', ?1, '2026-12-20T19:01:00Z')",
            [detail],
        )
        .unwrap();
    }

    fn snapshot_has(&self, detail: &str) -> bool {
        let db = self
            .path("backups")
            .join(BACKUP_DIR_NAME)
            .join("data")
            .join(DATABASE_NAME);
        rusqlite::Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_events WHERE detail = ?1)",
                [detail],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn marker(&self) -> std::path::PathBuf {
        self.path("backups").join(BACKUP_VERIFICATION_MARKER)
    }

    fn snapshot(&self) -> std::path::PathBuf {
        self.path("backups").join(BACKUP_DIR_NAME)
    }

    /// The finished copies this version made under its own name.
    fn own_copies(&self) -> Vec<std::path::PathBuf> {
        let Ok(entries) = fs::read_dir(self.path("backups")) else {
            return Vec::new();
        };
        entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.starts_with("before-takeover-") && path.join(BACKUP_MANIFEST_FILE).is_file()
            })
            .collect()
    }
}

fn assert_done(launch: &Launch) {
    let out = launch.out.as_ref().expect("the launch reports an outcome");
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
}

/// A later launch without trouble finishes, and only this version's helper is left.
fn assert_way_out(machine: &mut Machine, what: &str) {
    let last = machine.launch(Trouble::None, false);
    let out = last.out.as_ref().unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(out.state, TakeoverState::Done, "{what}: {out:?}");
    assert_eq!(last.rollbacks, 0, "{what}");
    assert!(!machine.old_helper_alive, "{what}: two helpers");
    assert_eq!(machine.exe.as_deref(), Some(OWN_EXE), "{what}");
}

/// Launch `machine` with `trouble`, then again without. `used_before`: this version was
/// `Done` in the folder before the takeover under test.
fn check_next_launches(mut machine: Machine, used_before: bool, trouble: Trouble, what: &str) {
    let what = format!("{what}, then {trouble:?}");
    let changed = machine.data_changed(used_before);
    let next = machine.launch(trouble, false);
    if next.rollbacks > 0 {
        assert!(!changed, "{what}: the old helper got changed data");
        assert!(!machine.data_changed(used_before), "{what}");
        assert!(
            inspect_pre_300_backup(machine.dir.path()) != BackupState::Complete,
            "{what}: a rejected snapshot is trusted"
        );
    }
    let written_after = next.rollbacks > 0 && machine.old_helper_alive;
    if written_after {
        machine.old_helper_writes("after the rollback");
    }
    assert_way_out(&mut machine, &what);
    if written_after {
        assert!(machine.snapshot_has("after the rollback"), "{what}");
    }
}

fn check_every_kill_point(mut machine: Machine, used_before: bool, consent: bool, must: &[&str]) {
    let launch = machine.launch_with(Trouble::None, consent, true);
    assert_done(&launch);
    let points: Vec<&str> = launch.kills.iter().map(|(p, _)| p.as_str()).collect();
    for point in must {
        assert!(points.contains(point), "{point} is not in {points:?}");
    }
    for (index, (point, killed)) in launch.kills.iter().enumerate() {
        for trouble in [
            Trouble::None,
            Trouble::Fault(TakeoverFault::SnapshotMarkerWriteFailure),
            Trouble::Fault(TakeoverFault::SnapshotDamagedAfterWrite),
            Trouble::Fault(TakeoverFault::SnapshotCleanupFailure),
            Trouble::DiskFullFrom(1),
        ] {
            let what = format!("killed at {index} '{point}'");
            // A demoted Done record still waits for the user's decision.
            let asks_first = consent
                && read_takeover_record(killed.dir.path())
                    .is_some_and(|rec| rec.state == TakeoverState::Done)
                && killed.exe.as_deref() == Some(OLD_EXE);
            if asks_first {
                let mut next = killed.copy();
                let refused = next.launch(trouble, false);
                assert_eq!(refused.rollbacks, 0, "{what}");
                assert!(
                    refused
                        .out
                        .is_ok_and(|out| out.state == TakeoverState::Refused),
                    "{what}"
                );
                assert!(next.old_helper_alive, "{what}: nothing was stopped");
                assert_done(&next.launch(Trouble::None, true));
            } else {
                check_next_launches(killed.copy(), used_before, trouble, &what);
            }
        }
    }
}

#[test]
fn a_kill_at_any_point_of_an_upgrade_from_2x_is_safe() {
    check_every_kill_point(
        Machine::with_2x(),
        false,
        false,
        &[
            "written takeover.json",
            "written fence-rollback.json",
            "fenced",
            "helpers stopped",
            "written pre-3.0.0.unverified",
            "snapshot written",
            "snapshot checked",
            "rename takeover.json",
            "renamed takeover.json",
            "written config.json",
            "config saved",
            "database migrated",
            "migrated",
            "registration rewritten",
            "done",
        ],
    );
}

#[test]
fn a_kill_at_any_point_after_consent_without_a_backup_is_safe() {
    let must = [
        "written takeover.log",
        "snapshot written",
        "helpers stopped",
        "database migrated",
        "registration rewritten",
    ];
    check_every_kill_point(Machine::done_then_2x_helper(), true, true, &must);
}

#[test]
fn a_kill_at_any_point_when_a_finished_install_is_upgraded_again_is_safe() {
    let must = ["written takeover.json", "snapshot written", "migrated"];
    check_every_kill_point(Machine::done_then_2x_config(), true, false, &must);
}

/// The snapshot is rejected, and the process dies during the discard or the rollback.
#[test]
fn a_kill_while_a_rejected_snapshot_is_undone_is_safe() {
    let mut machine = Machine::with_2x();
    let trouble = Trouble::Fault(TakeoverFault::SnapshotDamagedAfterWrite);
    let launch = machine.launch_with(trouble, false, true);
    assert_eq!(launch.rollbacks, 1, "{:?}", launch.out);
    let after = launch
        .kills
        .iter()
        .position(|(point, _)| point == "snapshot written")
        .unwrap();
    let kills = &launch.kills[after..];
    // On Windows a durable write stages its file with a private write of its own first.
    let points: Vec<&str> = kills
        .iter()
        .map(|(p, _)| p.as_str())
        .filter(|p| !p.ends_with(".durable"))
        .collect();
    assert_eq!(
        points,
        [
            "snapshot written",
            "snapshot checked",
            "snapshot removed",
            "rolled back",
            "rename takeover.json",
            "renamed takeover.json",
            "written takeover.json",
        ]
    );
    let check = |killed: &Machine, what: &str| {
        for next in [Trouble::None, trouble, Trouble::DiskFullFrom(1)] {
            check_next_launches(killed.copy(), false, next, what);
        }
    };
    for (point, killed) in kills {
        check(killed, point);
        if point == "rolled back" {
            // Half a rollback: the old registration is back, its helper is not started.
            let mut half = killed.copy();
            half.service_running = false;
            half.old_helper_alive = false;
            check(&half, "half rolled back");
        }
    }
}

/// The kill leaves Pending; a launch that saw the error leaves Refused. Neither may forget
/// that Step 7 has started, with consent and no backup.
#[test]
fn a_retry_after_step_7_started_without_a_backup_never_restores_the_old_helper() {
    for step in [
        TakeoverFault::AfterConfigWrite,
        TakeoverFault::AfterDbCommit,
        TakeoverFault::AfterMigrate,
    ] {
        for killed in [false, true] {
            let mut machine = Machine::done_then_2x_helper();
            let first = machine.launch(Trouble::Fault(step), true);
            assert!(first.out.is_err() || first.out.unwrap().state == TakeoverState::Refused);
            if killed {
                let record = machine.path("data/takeover.json");
                let mut json: serde_json::Value =
                    serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
                json["state"] = "pending".into();
                fs::write(&record, json.to_string()).unwrap();
            }
            let what = format!("{step:?}, killed {killed}");
            let trouble = Trouble::Fault(TakeoverFault::SnapshotMarkerWriteFailure);
            let retry = machine.launch(trouble, false);
            assert_eq!(
                retry.rollbacks, 0,
                "{what}: the old helper got changed data"
            );
            assert_eq!(machine.exe.as_deref(), Some(OWN_EXE), "{what}");
            assert_way_out(&mut machine, &what);
            assert!(
                !machine.snapshot().exists(),
                "{what}: changed data is no 2.x backup"
            );
        }
    }
}

fn check_a_full_disk(trouble: fn(usize) -> Trouble) {
    for (used_before, start) in [
        (false, Machine::with_2x()),
        (true, done_then_2x_config_with_backup()),
    ] {
        let config = fs::read(start.path("config.json")).unwrap();
        let writes = start
            .copy()
            .launch_with(Trouble::None, false, true)
            .kills
            .iter()
            .filter(|(point, _)| point.starts_with("written "))
            .count();
        assert!(writes >= 6, "{writes} writes");
        for nth in 1..=writes {
            let mut machine = start.copy();
            let launch = machine.launch(trouble(nth), false);
            // Nothing before the nth write went wrong, so it was reached.
            let hit = launch.hit.expect("the trouble never happened");
            let what = format!("used {used_before}, {:?} at '{hit}'", trouble(nth));
            if hit.ends_with("takeover.json") || hit.ends_with(BACKUP_VERIFICATION_MARKER) {
                let done = launch.out.is_ok_and(|out| out.state == TakeoverState::Done);
                assert!(!done, "{what}: went on without what must be on disk");
            }
            let mut old_wrote = false;
            if launch.rollbacks > 0 {
                assert!(!machine.data_changed(used_before), "{what}");
                old_wrote = machine.old_helper_alive;
                if old_wrote {
                    machine.old_helper_writes("after the rollback");
                }
            }
            assert_way_out(&mut machine, &what);
            assert!(
                !old_wrote || machine.snapshot_has("after the rollback"),
                "{what}"
            );
            let mut copies = machine.own_copies();
            if !used_before {
                copies = vec![machine.snapshot()];
            }
            let kept = |copy: &std::path::PathBuf| {
                fs::read(copy.join("config.json")).is_ok_and(|bytes| bytes == config)
            };
            assert!(copies.iter().any(kept), "{what}: migrated without a copy");
        }
    }
}

#[test]
fn a_disk_that_fills_up_at_any_write_is_safe() {
    check_a_full_disk(Trouble::DiskFullFrom);
}

#[test]
fn one_failed_write_anywhere_is_safe() {
    check_a_full_disk(Trouble::WriteFails);
}

#[test]
fn one_failed_folder_sync_anywhere_is_safe() {
    check_a_full_disk(Trouble::SyncFails);
}

/// Where a folder cannot be synced (Windows), a removed snapshot can come back after a power
/// loss. The old helper wrote in between, so the snapshot must never be trusted.
#[test]
fn a_rejected_snapshot_that_a_power_loss_brings_back_is_never_trusted() {
    for trouble in [
        TakeoverFault::SnapshotPostManifestFailure,
        TakeoverFault::SnapshotDamagedAfterWrite,
    ] {
        let mut machine = Machine::with_2x();
        let mut first = machine.launch_with(Trouble::Fault(trouble), false, true);
        assert_eq!(first.rollbacks, 1, "{trouble:?}: {:?}", first.out);
        assert!(machine.old_helper_alive);
        machine.old_helper_writes("after the rollback");
        let at = first
            .kills
            .iter()
            .position(|(point, _)| point == "snapshot checked")
            .unwrap();
        let before_removal = first.kills.swap_remove(at).1;
        assert!(!machine.snapshot().exists());
        copy_tree(&before_removal.snapshot(), &machine.snapshot());

        assert_way_out(&mut machine, "the snapshot came back");
        assert!(machine.snapshot_has("after the rollback"), "{trouble:?}");
    }
}

/// The other direction: the removal of the marker is lost, beside a snapshot that was
/// verified. Before Step 7 the snapshot is only written again. After its start it is the
/// one backup there is, and it is kept, marker or not.
#[test]
fn a_marker_that_a_power_loss_brings_back_blocks_nothing() {
    let mut machine = Machine::with_2x();
    let launch = machine.launch_with(Trouble::None, false, true);
    let mut seen = 0;
    for (point, killed) in &launch.kills {
        let started = match point.as_str() {
            "snapshot checked" => false,
            "config saved"
            | "database migrated"
            | "migrated"
            | "registration rewritten"
            | "done" => true,
            _ => continue,
        };
        seen += 1;
        let mut next = killed.copy();
        fs::write(next.marker(), "pending").unwrap();
        fs::write(next.snapshot().join("same-snapshot"), "x").unwrap();
        assert_way_out(&mut next, point);
        fs::remove_file(next.marker())
            .or_else(|e| if started { Err(e) } else { Ok(()) })
            .unwrap();
        assert_eq!(
            inspect_pre_300_backup(next.dir.path()),
            BackupState::Complete,
            "{point}"
        );
        assert_eq!(
            next.snapshot().join("same-snapshot").exists(),
            started,
            "{point}"
        );
    }
    assert_eq!(seen, 6);
}

/// A marker without a snapshot is no backup. What cannot be read still refuses, and
/// names the way out.
#[test]
fn a_marker_without_a_snapshot_heals_and_an_unclear_one_refuses() {
    let mut machine = Machine::with_2x();
    fs::create_dir_all(machine.path("backups")).unwrap();
    fs::write(machine.marker(), "pending").unwrap();
    assert_eq!(
        inspect_pre_300_backup(machine.dir.path()),
        BackupState::Absent
    );
    assert_way_out(&mut machine, "marker alone");
    assert!(!machine.marker().exists());
    assert_eq!(
        inspect_pre_300_backup(machine.dir.path()),
        BackupState::Complete
    );

    // In a folder this version has used it decides nothing.
    let mut machine = Machine::done_then_2x_helper();
    fs::create_dir_all(machine.path("backups")).unwrap();
    fs::write(machine.marker(), "pending").unwrap();
    assert_done(&machine.launch(Trouble::None, true));
    assert!(!machine.snapshot().exists());

    // A snapshot cut off before its manifest.
    let mut machine = Machine::with_2x();
    fs::create_dir_all(machine.snapshot().join("data")).unwrap();
    fs::write(machine.snapshot().join("data/half"), "x").unwrap();
    fs::write(machine.marker(), "pending").unwrap();
    assert_way_out(&mut machine, "half a snapshot");
    assert!(!machine.snapshot().join("data/half").exists());

    // Unclear: a marker that is a folder, a snapshot that is a file.
    for unclear in ["marker", "snapshot"] {
        let mut machine = Machine::with_2x();
        fs::create_dir_all(machine.path("backups")).unwrap();
        if unclear == "marker" {
            fs::create_dir(machine.marker()).unwrap();
        } else {
            fs::write(machine.marker(), "pending").unwrap();
            fs::write(machine.snapshot(), "x").unwrap();
        }
        let refused = machine.launch(Trouble::None, false).out.unwrap();
        assert_eq!(refused.reason, "corrupt_backup", "{unclear}: {refused:?}");
        assert!(refused.detail.contains("move the folder"), "{refused:?}");
        assert!(refused.stopped_pids.is_empty() && machine.old_helper_alive);
        // The user does what the text says.
        fs::rename(machine.path("backups"), machine.path("data/aside")).unwrap();
        assert_way_out(&mut machine, unclear);
    }
}

/// After Step 7 started, the 2.x backup decides nothing: deleted or damaged, it is left as it
/// is, and no copy of changed data takes its name.
#[test]
fn a_started_migration_goes_on_whatever_happened_to_its_backup() {
    let started = killed_at(Machine::with_2x(), "config saved");

    let mut deleted = started.copy();
    fs::remove_dir_all(deleted.path("backups")).unwrap();
    assert_way_out(&mut deleted, "backup deleted");
    assert!(!deleted.path("backups").exists());

    let mut damaged = started.copy();
    fs::write(damaged.snapshot().join("config.json"), "x").unwrap();
    let before = tree(&damaged.path("backups"));
    assert_way_out(&mut damaged, "backup damaged");
    assert_eq!(tree(&damaged.path("backups")), before);

    // A record nobody can read trusts nothing: a copy first, and never a rollback.
    for garbage in [&b""[..], b"{", b"\"somethingNewer\"", b"\xff\xfe"] {
        let mut unknown = started.copy();
        fs::write(unknown.path(RECORD), garbage).unwrap();
        fs::remove_dir_all(unknown.path("backups")).unwrap();
        let trouble = Trouble::Fault(TakeoverFault::SnapshotDamagedAfterWrite);
        let failed = unknown.launch(trouble, false);
        assert_eq!(failed.rollbacks, 0);
        assert_eq!(failed.out.unwrap().state, TakeoverState::Refused);
        assert_way_out(&mut unknown, "unknown record");
        assert!(!unknown.snapshot().exists());
        assert_eq!(unknown.own_copies().len(), 1);
    }
}

/// A copy of used data that cannot be made stops the takeover before Step 7. Once Step 7 has
/// started its copy is there, and no retry makes another.
#[test]
fn a_used_folder_is_copied_once_and_nothing_is_migrated_without_the_copy() {
    let mut machine = done_then_2x_config_with_backup();
    let config = fs::read(machine.path("config.json")).unwrap();
    let before = tree(&machine.path("backups"));
    for fault in [
        TakeoverFault::SnapshotCrashBeforeManifest,
        TakeoverFault::SnapshotPostManifestFailure,
        TakeoverFault::SnapshotDamagedAfterWrite,
    ] {
        let failed = machine.launch(Trouble::Fault(fault), false);
        assert_eq!(failed.rollbacks, 0, "{fault:?}");
        let out = failed.out.unwrap();
        assert_eq!(out.state, TakeoverState::Refused, "{fault:?}: {out:?}");
        assert!(out.detail.contains("open CashPilot again"), "{out:?}");
        assert_eq!(fs::read(machine.path("config.json")).unwrap(), config);
        assert_eq!(tree(&machine.path("backups")), before, "{fault:?}");
    }
    for fault in [
        TakeoverFault::AfterConfigWrite,
        TakeoverFault::AfterDbCommit,
    ] {
        let stopped = machine.launch(Trouble::Fault(fault), false);
        assert!(
            stopped
                .out
                .map_or(true, |out| out.state == TakeoverState::Refused)
        );
        assert_eq!(machine.own_copies().len(), 1, "{fault:?}");
    }
    assert_way_out(&mut machine, "after the failures");
    let copies = machine.own_copies();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(fs::read(copies[0].join("config.json")).unwrap(), config);
}

/// A finished install that the old version's config makes this version take over again,
/// with the 2.x backup of the first takeover still there.
fn done_then_2x_config_with_backup() -> Machine {
    let mut machine = Machine::with_2x();
    assert_done(&machine.launch(Trouble::None, false));
    fs::write(
        machine.path("config.json"),
        r#"{"currency":"EUR","timezone":"Europe/Madrid"}"#,
    )
    .unwrap();
    Machine::old_helper_in(machine.dir)
}

fn tree(root: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                files.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn killed_at(mut machine: Machine, at: &str) -> Machine {
    let launch = machine.launch_with(Trouble::None, false, true);
    launch
        .kills
        .into_iter()
        .find(|(point, _)| point == at)
        .unwrap_or_else(|| panic!("no kill at {at}"))
        .1
}

#[test]
fn a_late_marker_never_costs_the_2x_backup_of_a_used_folder() {
    let mut machine = done_then_2x_config_with_backup();
    fs::write(machine.marker(), "pending").unwrap();
    let before = tree(&machine.path("backups"));
    assert_way_out(&mut machine, "late marker");
    for (rel, bytes) in before {
        let now = fs::read(machine.path("backups").join(&rel));
        assert_eq!(now.ok(), Some(bytes), "{} changed", rel.display());
    }
}

#[test]
fn a_used_folder_is_never_stored_as_the_2x_backup() {
    let mut machine = Machine::done_then_2x_config();
    let config = fs::read(machine.path("config.json")).unwrap();
    assert_way_out(&mut machine, "used folder");
    assert!(!machine.snapshot().exists(), "used data is no 2.x backup");
    let copies = machine.own_copies();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(fs::read(copies[0].join("config.json")).unwrap(), config);
}

#[test]
fn a_damaged_rollback_file_does_not_block_a_started_migration() {
    let mut machine = killed_at(Machine::with_2x(), "database migrated");
    let saved = machine.path(TAKEOVER_RUN_DIR).join(FENCE_ROLLBACK_FILE);
    assert!(saved.exists());
    fs::write(saved, "{").unwrap();
    assert_way_out(&mut machine, "damaged rollback file");
}

#[test]
fn a_registration_replaced_between_two_attempts_is_the_one_given_back() {
    let new_exe = "/Applications/CashPilot2 new.app/Contents/MacOS/CashPilot";
    let mut machine = killed_at(Machine::with_2x(), "written fence-rollback.json");
    machine.exe = Some(new_exe.to_owned());
    machine.content = Some(format!("legacy:{new_exe}"));
    machine.service_running = false;
    machine.old_helper_alive = false;
    let trouble = Trouble::Fault(TakeoverFault::SnapshotMarkerWriteFailure);
    assert_eq!(machine.launch(trouble, false).rollbacks, 1);
    assert_eq!(machine.exe.as_deref(), Some(new_exe));
    assert!(!machine.service_running, "it was stopped");
}

/// A job that was loaded since then, without a registration file, cannot be given back, so
/// it is not unloaded.
#[test]
fn a_saved_state_without_a_registration_hides_no_loaded_job() {
    let mut machine = Machine::with_2x();
    machine.exe = None;
    machine.content = None;
    fs::create_dir_all(machine.path(TAKEOVER_RUN_DIR)).unwrap();
    fs::write(
        machine.path(TAKEOVER_RUN_DIR).join(FENCE_ROLLBACK_FILE),
        r#"{"hadRegistration":false,"priorServiceActive":false}"#,
    )
    .unwrap();
    let out = machine.launch(Trouble::None, false).out.unwrap();
    assert_eq!(out.reason, "registration_failed", "{out:?}");
    assert!(machine.service_running, "the job was unloaded");
}

/// `.client_id` alone says that this version used the folder.
#[test]
fn a_folder_with_a_client_id_and_no_record_is_a_used_one() {
    let mut machine = Machine::done_then_2x_config();
    fs::remove_file(machine.path(RECORD)).unwrap();
    assert_way_out(&mut machine, "no record");
    assert!(!machine.snapshot().exists());
    assert_eq!(machine.own_copies().len(), 1);
}

/// A snapshot that was good when the launch died: the old version may run before the next
/// one, and what it writes must be in the backup.
#[test]
fn what_the_old_version_writes_after_a_kill_is_in_the_backup() {
    for at in ["snapshot written", "snapshot checked"] {
        let mut machine = killed_at(Machine::with_2x(), at);
        machine.old_helper_writes("after the kill");
        assert_way_out(&mut machine, at);
        assert!(machine.snapshot_has("after the kill"), "{at}");
    }
}

#[test]
fn a_failed_marker_write_leaves_the_earlier_marker() {
    let mut machine = Machine::with_2x();
    let rejected = Trouble::Fault(TakeoverFault::SnapshotPostManifestFailure);
    let mut first = machine.launch_with(rejected, false, true);
    assert_eq!(first.rollbacks, 1);
    machine.old_helper_writes("after the first rollback");
    let marker_fails = Trouble::Fault(TakeoverFault::SnapshotMarkerWriteFailure);
    assert_eq!(machine.launch(marker_fails, false).rollbacks, 1);
    // A power loss takes the removal of the first snapshot back.
    let at = first
        .kills
        .iter()
        .position(|(p, _)| p == "snapshot checked");
    let rejected = first.kills.swap_remove(at.unwrap()).1;
    copy_tree(&rejected.snapshot(), &machine.snapshot());
    assert_way_out(&mut machine, "the rejected snapshot came back");
    assert!(machine.snapshot_has("after the first rollback"));
}

fn write_helper_record(machine: &Machine, record: &str) {
    fs::write(machine.path("helper-version"), record).unwrap();
}

/// A finished fresh install where the old version ran once. Its helper is gone.
fn fresh_done_with_helper_record(record: &str) -> Machine {
    let mut machine = Machine::done_then_2x_helper();
    machine.exe = None;
    machine.content = None;
    machine.service_running = false;
    machine.old_helper_alive = false;
    write_helper_record(&machine, record);
    machine
}

const OLD_RECORD: &str = r#"{"version":"2.4.0","exe":"/Applications/CashPilot2.app/Contents/MacOS/CashPilot","pid":9001,"started":500000}"#;

#[test]
fn a_record_of_a_helper_that_is_gone_asks_for_no_backup() {
    let mut machine = fresh_done_with_helper_record(OLD_RECORD);
    assert_done(&machine.launch(Trouble::None, false));

    // The same record while that helper runs still asks.
    let mut machine = fresh_done_with_helper_record(OLD_RECORD);
    machine.old_helper_alive = true;
    let out = machine.launch(Trouble::None, false).out.unwrap();
    assert_eq!(out.reason, "backup_missing", "{out:?}");
    assert!(machine.old_helper_alive);

    // One that cannot be understood refuses, and says how to go on.
    let mut machine = fresh_done_with_helper_record("{");
    let out = machine.launch(Trouble::None, false).out.unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert!(out.detail.contains("move the file"), "{out:?}");
    fs::rename(machine.path("helper-version"), machine.path("aside")).unwrap();
    assert_done(&machine.launch(Trouble::None, false));
}

#[cfg(unix)]
#[test]
fn a_linked_run_folder_is_refused_and_nothing_behind_it_is_removed() {
    let other = TempDir::new().unwrap();
    let keep = other.path().join("restore-check/keep");
    fs::create_dir_all(keep.parent().unwrap()).unwrap();
    fs::write(&keep, "x").unwrap();
    let mut machine = Machine::with_2x();
    std::os::unix::fs::symlink(other.path(), machine.path(TAKEOVER_RUN_DIR)).unwrap();
    let out = machine.launch(Trouble::None, false).out.unwrap();
    assert!(keep.exists(), "a file outside the app folder was removed");
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert!(out.detail.contains("open CashPilot again"), "{out:?}");
    fs::remove_file(machine.path(TAKEOVER_RUN_DIR)).unwrap();
    assert_way_out(&mut machine, "link removed");
}

#[cfg(unix)]
#[test]
fn a_dangling_link_never_hides_that_the_data_was_migrated() {
    let killed = killed_at(Machine::with_2x(), "database migrated");
    fs::remove_dir_all(killed.path("backups")).unwrap();
    for control in CONTROL_FILES {
        let mut machine = killed.copy();
        // Another tool moves the file away and leaves a link that leads nowhere.
        fs::rename(machine.path(control), machine.path("moved")).unwrap();
        std::os::unix::fs::symlink("nowhere", machine.path(control)).unwrap();
        let trouble = Trouble::Fault(TakeoverFault::SnapshotMarkerWriteFailure);
        let launch = machine.launch(trouble, false);
        assert_eq!(launch.rollbacks, 0, "{control}: changed data given back");
        let refused = launch.out.map_or_else(|e| e, |out| out.detail);
        assert!(refused.contains("put the real file"), "{refused}");
        assert!(refused.contains("open CashPilot again"), "{refused}");
        fs::rename(machine.path("moved"), machine.path(control)).unwrap();
        assert_way_out(&mut machine, control);
        assert!(!machine.snapshot().exists(), "{control}");
    }
}

#[test]
fn a_record_nobody_can_read_never_means_that_no_copy_is_needed() {
    for garbage in [&b""[..], b"{", b"\"somethingNewer\"", b"\xff\xfe"] {
        let mut machine = Machine::with_2x();
        fs::write(machine.path(RECORD), garbage).unwrap();
        let config = fs::read(machine.path("config.json")).unwrap();
        assert_done(&machine.launch(Trouble::None, false));
        let copies = machine.own_copies();
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert_eq!(fs::read(copies[0].join("config.json")).unwrap(), config);
        let kept: Vec<_> = tree(&machine.path("data"))
            .into_iter()
            .filter(|(name, _)| name.to_string_lossy().starts_with("takeover.json.damaged-"))
            .map(|(_, bytes)| bytes)
            .collect();
        assert_eq!(kept, [garbage.to_vec()], "the damaged record is kept");
    }
}
