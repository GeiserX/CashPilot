//! Regression & red-proof tests for:
//! - R5-1 (Finding 6 + daemon restriction): `backup_missing` user-confirmed recovery,
//!   crash-safe private consent log validation, torn-tail/symlink refusal, and Window-only gate.
//! - D12 (Findings 1, 2, 3): durable snapshot invalidation on post-manifest failure,
//!   prior launch authority capture & preservation (plistless, unreadable, loaded/disk mismatch,
//!   stopped service), and incomplete rollback error/marker retention.

use cashpilot_desktop_runtime::{
    crypto::MasterKey,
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
    upgrade::{BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE},
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use std::collections::BTreeMap;
use std::fs;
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
    detailed_unloaded_override: Mutex<Option<bool>>,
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
            detailed_unloaded_override: Mutex::new(None),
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
            detailed_unloaded_override: Mutex::new(None),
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
            unloaded_job: false,
            fence_pending: false,
        })
    }

    fn fence_launch_authority(
        &self,
        exec_path: &str,
        _args: &[String],
    ) -> Result<RewriteResult, String> {
        *self.fence_calls.lock().unwrap() += 1;
        if *self.disk_already_current_loaded_old.lock().unwrap() {
            *self.service_running.lock().unwrap() = false;
            return Ok(RewriteResult::Unchanged);
        }
        *self.exe.lock().unwrap() = Some(exec_path.to_owned());
        *self.content.lock().unwrap() = Some(format!("fenced:{exec_path}"));
        *self.service_running.lock().unwrap() = false;
        Ok(RewriteResult::Rewritten)
    }

    fn fence_launch_authority_detailed(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<(RewriteResult, bool), String> {
        if let Some(err) = self.fail_fence_once.lock().unwrap().take() {
            *self.exe.lock().unwrap() = Some(exec_path.to_owned());
            *self.content.lock().unwrap() = Some(format!("fenced:{exec_path}"));
            return Err(err);
        }
        let loaded_old = *self.disk_already_current_loaded_old.lock().unwrap();
        let res = self.fence_launch_authority(exec_path, args)?;
        let unloaded = self
            .detailed_unloaded_override
            .lock()
            .unwrap()
            .unwrap_or(res == RewriteResult::Rewritten || loaded_old);
        Ok((res, unloaded))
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
    *reg.detailed_unloaded_override.lock().unwrap() = Some(false);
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
