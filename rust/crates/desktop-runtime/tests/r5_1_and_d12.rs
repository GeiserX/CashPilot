//! Regression & red-proof tests for:
//! - R5-1: `backup_missing` user-confirmed recovery ("Continue without a backup")
//! - D12: Takeover fence rollback on snapshot failure (strictly after writer quiescence)

use cashpilot_desktop_runtime::{
    crypto::MasterKey,
    keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret},
    paths::TargetOs,
    takeover::{
        self, BACKUP_MISSING_CONSENT_TOKEN, BackupMissingConsent, CallerRole, Clock,
        FENCED_FROM_FILE, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe,
        ProcessTable, RegistrationStatus, RewriteResult, StopSignal, TAKEOVER_RUN_DIR,
        TakeoverContext, TakeoverFault, TakeoverState, read_takeover_consent_log,
        read_takeover_record,
    },
    upgrade::BACKUP_DIR_NAME,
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
    rollback_calls: Mutex<Vec<Option<String>>>,
    service_running: Mutex<bool>,
}

impl FakeRegistrar {
    fn registered(exe: &str, content: &str) -> Self {
        Self {
            exe: Mutex::new(Some(exe.to_owned())),
            content: Mutex::new(Some(content.to_owned())),
            fence_calls: Mutex::new(0),
            rollback_calls: Mutex::new(Vec::new()),
            service_running: Mutex::new(true),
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

    fn fence_launch_authority(
        &self,
        exec_path: &str,
        _args: &[String],
    ) -> Result<RewriteResult, String> {
        *self.fence_calls.lock().unwrap() += 1;
        *self.exe.lock().unwrap() = Some(exec_path.to_owned());
        *self.content.lock().unwrap() = Some(format!("fenced:{exec_path}"));
        *self.service_running.lock().unwrap() = false;
        Ok(RewriteResult::Rewritten)
    }

    fn rollback_fence(
        &self,
        prior_content: Option<&str>,
        had_registration: bool,
        _unregistered_unloaded: bool,
    ) -> Result<bool, String> {
        self.rollback_calls
            .lock()
            .unwrap()
            .push(prior_content.map(ToOwned::to_owned));
        if !had_registration {
            return Ok(false);
        }
        let Some(raw) = prior_content else {
            return Ok(false);
        };
        let restored_exe = raw.strip_prefix("legacy:").unwrap_or(raw).to_owned();
        *self.exe.lock().unwrap() = Some(restored_exe);
        *self.content.lock().unwrap() = Some(raw.to_owned());
        *self.service_running.lock().unwrap() = true;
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
    let reg = FakeRegistrar {
        exe: Mutex::new(None),
        content: Mutex::new(None),
        fence_calls: Mutex::new(0),
        rollback_calls: Mutex::new(Vec::new()),
        service_running: Mutex::new(false),
    };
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

#[test]
fn r5_1_automatic_refusal_preserved_and_user_confirmed_recovery_writes_consent_log() {
    let dir = TempDir::new().unwrap();
    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";

    // Start from a completed fresh_install Done record with NO pre-3.0.0 backup.
    seed_fresh_install_done(dir.path(), own_exe);

    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    procs.add_daemon(4242, legacy_exe, 500_000, dir.path());
    let reg = FakeRegistrar::registered(legacy_exe, &format!("legacy:{legacy_exe}"));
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
        TakeoverState::Done,
        "automatic refusal must not overwrite existing Done record"
    );
    assert!(read_takeover_consent_log(dir.path()).unwrap().is_empty());

    // 2. Invalid consent (wrong token or blank acknowledged_loss): STILL refused, stops NOTHING.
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

    // 3. Valid explicit user-confirmed consent: stops old helper, completes demotion, logs consent.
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
}

#[test]
fn d12_snapshot_after_quiescence_captures_fence_boundary_commit_and_rolls_back_on_failure() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    // Seed a legacy 2.x install (config.json + SQLite DB) with no pre-3.0.0 backup yet.
    fs::write(data_dir.join("config.json"), r#"{"currency":"USD"}"#).unwrap();
    let db_path = data_dir.join(DATABASE_NAME);
    {
        let store = Store::open(&data_dir).unwrap();
        drop(store);
    }
    assert!(db_path.is_file(), "Store::open must create regular DB file");

    let own_exe = "/Applications/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let legacy_exe = "/Applications/CashPilot2.app/Contents/MacOS/CashPilot";
    let legacy_content = format!("legacy:{legacy_exe}");

    let kc = FakeKeychain::with_master_key(&MasterKey::generate().unwrap());
    let procs = FakeProcessTable::default();
    procs.add_daemon(5151, legacy_exe, 500_000, dir.path());
    let reg = FakeRegistrar::registered(legacy_exe, &legacy_content);
    let clock = FakeClock::new(3_000_000);
    let env = BTreeMap::new();

    // (b) Snapshot failure after Step 5c fence + Step 6 stop MUST roll back the fence
    //     and restore the old registration and service cleanly.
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
    .with_fault(TakeoverFault::SnapshotDamagedAfterWrite);

    let fail_out = takeover::run(&ctx_fail).unwrap();
    assert_eq!(fail_out.state, TakeoverState::Refused);
    assert_eq!(fail_out.registration, RegistrationStatus::Unchanged);
    assert_eq!(
        reg.registered_exe().unwrap().as_deref(),
        Some(legacy_exe),
        "old launch authority must be restored after snapshot failure"
    );
    assert_eq!(
        reg.registration_content().unwrap().as_deref(),
        Some(legacy_content.as_str())
    );
    assert!(
        *reg.service_running.lock().unwrap(),
        "prior helper service must be restarted after rollback"
    );
    assert_eq!(
        reg.rollback_calls.lock().unwrap().len(),
        1,
        "fail_out: {fail_out:?}"
    );
    assert!(
        !dir.path()
            .join(TAKEOVER_RUN_DIR)
            .join(FENCED_FROM_FILE)
            .exists(),
        "fenced-from.json must be cleaned up after successful rollback"
    );

    // (a) + (c) Retry after the failed fence succeeds cleanly AND a concurrent writer
    //     committing at the fence/stop boundary (between Step 5c and Step 6) IS captured
    //     in the verified pre-3.0.0 snapshot because Step 6b runs strictly AFTER quiescence.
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
    assert_eq!(
        retry_out.state,
        TakeoverState::Done,
        "retry_out: {retry_out:?}"
    );
    assert_eq!(retry_out.registration, RegistrationStatus::Rewritten);
    assert_eq!(retry_out.stopped_pids, vec![5252]);
    assert_eq!(reg.registered_exe().unwrap().as_deref(), Some(own_exe));

    // Verify the snapshot DB on disk contains the row committed at the fence/stop boundary!
    let snap_db = dir
        .path()
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join("data")
        .join(DATABASE_NAME);
    assert!(snap_db.exists(), "pre-3.0.0 snapshot DB must exist");
    let conn = rusqlite::Connection::open(&snap_db).unwrap();
    let note: String = conn
        .query_row(
            "SELECT detail FROM runtime_events WHERE slug = 'd12' AND event = 'boundary_commit' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("commit at fence/stop boundary must be captured in snapshot under quiescence");
    assert_eq!(note, "committed-at-fence-boundary");
}
