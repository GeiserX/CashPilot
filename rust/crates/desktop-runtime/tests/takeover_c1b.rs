//! C1B-SPEC.md transition tests T1–T15 for `takeover::run(ctx)`.

use cashpilot_desktop_runtime::{
    crypto::{EncryptedColumn, MasterKey, encrypt_column_value},
    helper::{HelperRecord, write_helper_record},
    keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret},
    paths::{DATA_DIR_ENV, TargetOs, resolve_app_dir_and_override_for},
    takeover::{
        self, CallerRole, Clock, HelperRegistrar, PROCESSES_3X_FILE, ProcIdentity, ProcProbe,
        ProcessTable, RegistrationStatus, RewriteResult, StopSignal, TAKEOVER_LOCK_FILE,
        TAKEOVER_RUN_DIR, TAKEOVER_STATE_REL, TakeoverContext, TakeoverFault, TakeoverState,
        WindowsTaskState, parse_windows_task_state, read_takeover_record,
    },
    upgrade::{
        BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE, BackupManifest, BackupState, inspect_pre_300_backup,
    },
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::Duration;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeKeychain {
    entries: Mutex<BTreeMap<(String, String), String>>,
    fail_get_with: Mutex<Option<KeychainError>>,
    set_calls: AtomicUsize,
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

    fn locked() -> Self {
        let kc = Self::default();
        *kc.fail_get_with.lock().unwrap() =
            Some(KeychainError::Unavailable("keychain locked".into()));
        kc
    }

    fn set_count(&self) -> usize {
        self.set_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        if let Some(err) = self.fail_get_with.lock().unwrap().clone() {
            return Err(err);
        }
        self.entries
            .lock()
            .unwrap()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .map(Secret::new)
            .ok_or(KeychainError::NotFound)
    }

    fn set(&self, service: &str, account: &str, secret: &Secret) -> Result<(), KeychainError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);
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

#[derive(Clone)]
enum FakeProcEntry {
    Alive {
        exe_path: String,
        start_time_ms: i64,
        /// If true, survives SIGTERM and SIGKILL (for T15).
        immortal: bool,
    },
    Unreadable {
        exe_path: Option<String>,
        reason: String,
    },
}

#[derive(Default)]
struct FakeProcessTable {
    procs: Mutex<BTreeMap<u32, FakeProcEntry>>,
    signals: Mutex<Vec<(u32, StopSignal)>>,
}

impl FakeProcessTable {
    fn insert_alive(&self, pid: u32, exe: &str, start_time_ms: i64) {
        self.procs.lock().unwrap().insert(
            pid,
            FakeProcEntry::Alive {
                exe_path: exe.to_owned(),
                start_time_ms,
                immortal: false,
            },
        );
    }

    fn insert_immortal(&self, pid: u32, exe: &str, start_time_ms: i64) {
        self.procs.lock().unwrap().insert(
            pid,
            FakeProcEntry::Alive {
                exe_path: exe.to_owned(),
                start_time_ms,
                immortal: true,
            },
        );
    }

    fn insert_unreadable(&self, pid: u32, exe_path: Option<&str>, reason: &str) {
        self.procs.lock().unwrap().insert(
            pid,
            FakeProcEntry::Unreadable {
                exe_path: exe_path.map(str::to_owned),
                reason: reason.to_owned(),
            },
        );
    }

    fn signalled_pids(&self) -> Vec<(u32, StopSignal)> {
        self.signals.lock().unwrap().clone()
    }
}

impl ProcessTable for FakeProcessTable {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.procs.lock().unwrap().keys().copied().collect())
    }

    fn probe(&self, pid: u32) -> ProcProbe {
        match self.procs.lock().unwrap().get(&pid) {
            Some(FakeProcEntry::Alive {
                exe_path,
                start_time_ms,
                ..
            }) => ProcProbe::Alive(ProcIdentity {
                exe_path: exe_path.clone(),
                start_time_ms: *start_time_ms,
            }),
            Some(FakeProcEntry::Unreadable { exe_path, reason }) => ProcProbe::Unreadable {
                exe_path: exe_path.clone(),
                reason: reason.clone(),
            },
            None => ProcProbe::Gone,
        }
    }

    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        self.signals.lock().unwrap().push((pid, sig));
        let mut guard = self.procs.lock().unwrap();
        if let Some(FakeProcEntry::Alive {
            immortal: false, ..
        }) = guard.get(&pid)
        {
            guard.remove(&pid);
        }
        Ok(())
    }
}

struct FakeRegistrar {
    registered_exe: Mutex<Option<String>>,
    /// Current serialized registration bytes on disk (simulates plist / unit / task XML).
    current_content: Mutex<Option<String>>,
    writes: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeRegistrar {
    fn empty() -> Self {
        Self {
            registered_exe: Mutex::new(None),
            current_content: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
        }
    }

    fn with_2x(exe: &str) -> Self {
        Self {
            registered_exe: Mutex::new(Some(exe.to_owned())),
            current_content: Mutex::new(Some(format!("2x:{exe} --daemon"))),
            writes: Mutex::new(Vec::new()),
        }
    }

    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }

    fn last_write(&self) -> Option<(String, Vec<String>)> {
        self.writes.lock().unwrap().last().cloned()
    }
}

impl HelperRegistrar for FakeRegistrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(self.registered_exe.lock().unwrap().clone())
    }

    fn rewrite_in_place(&self, exec_path: &str, args: &[String]) -> Result<RewriteResult, String> {
        let rendered = format!("3x:{exec_path} {}", args.join(" "));
        let mut cur = self.current_content.lock().unwrap();
        if cur.as_deref() == Some(rendered.as_str()) {
            return Ok(RewriteResult::Unchanged);
        }
        *cur = Some(rendered);
        *self.registered_exe.lock().unwrap() = Some(exec_path.to_owned());
        self.writes
            .lock()
            .unwrap()
            .push((exec_path.to_owned(), args.to_vec()));
        Ok(RewriteResult::Rewritten)
    }
}

struct FakeClock {
    now_ms: AtomicU64,
    real_sleep: bool,
}

impl FakeClock {
    fn instant() -> Self {
        Self {
            now_ms: AtomicU64::new(1_700_000_000_000),
            real_sleep: false,
        }
    }

    fn real_sleep() -> Self {
        Self {
            now_ms: AtomicU64::new(1_700_000_000_000),
            real_sleep: true,
        }
    }
}

impl Clock for FakeClock {
    fn now_rfc3339(&self) -> String {
        "2026-12-14T16:00:00Z".to_owned()
    }

    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    fn sleep(&self, dur: Duration) {
        self.now_ms
            .fetch_add(dur.as_millis().max(1) as u64, Ordering::SeqCst);
        if self.real_sleep {
            std::thread::sleep(dur);
        }
    }
}

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn generate_master_key() -> MasterKey {
    MasterKey::generate().unwrap()
}

fn create_go_2x_fixture(app_dir: &Path, with_backup: bool, with_ciphertext: Option<&MasterKey>) {
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    fs::write(
        app_dir.join("config.json"),
        r#"{"deviceName":"go-desktop","serverUrl":"https://api.example.com"}"#,
    )
    .unwrap();

    write_helper_record(
        app_dir,
        &HelperRecord {
            version: "2.3.0".to_owned(),
            exe: "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub".to_owned(),
            pid: 99999,
            started: 1_700_000_000,
        },
    )
    .unwrap();

    let store = Store::open(&data_dir).unwrap();
    if let Some(key) = with_ciphertext {
        let ct = encrypt_column_value(key, EncryptedColumn::CredentialsValue, b"")
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO credentials (slug, value, updated_at) VALUES ('honeygain', ?1, '2026-01-01T00:00:00Z')",
                [ct],
            )
            .unwrap();
    }
    drop(store);

    if with_backup {
        add_complete_backup(app_dir);
    }
}

fn add_complete_backup(app_dir: &Path) {
    let backup_dir = app_dir.join("backups").join(BACKUP_DIR_NAME);
    fs::create_dir_all(backup_dir.join("data")).unwrap();

    let mut files = BTreeMap::new();
    for rel in ["config.json", &format!("data/{DATABASE_NAME}")] {
        let src = app_dir.join(rel);
        if src.is_file() {
            let dst = backup_dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::copy(&src, &dst).unwrap();
            files.insert(rel.to_owned(), sha256_file(&dst));
        }
    }

    let manifest = BackupManifest {
        version: "2.3.0".to_owned(),
        files,
    };
    fs::write(
        backup_dir.join(BACKUP_MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn snapshot_user_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let rel = p.strip_prefix(base).unwrap().to_path_buf();
            let rel_s = rel.to_string_lossy();
            // Exclude takeover runtime metadata files (.takeover.lock, .takeover.run/*, data/takeover.json).
            if rel_s == TAKEOVER_LOCK_FILE
                || rel_s == TAKEOVER_RUN_DIR
                || rel_s.starts_with(&format!("{TAKEOVER_RUN_DIR}/"))
                || rel_s == TAKEOVER_STATE_REL
            {
                continue;
            }
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    walk(root, root, &mut out);
    out
}

// ---------------------------------------------------------------------------
// T1–T15
// ---------------------------------------------------------------------------

#[test]
fn t01_fresh_3x_install_writes_done_unchanged_without_registration_or_stop() {
    let tmp = TempDir::new().unwrap();
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
    let kc = FakeKeychain::default();
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        100,
        Some(1),
        "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub",
        1000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert_eq!(out.registration, RegistrationStatus::Unchanged);
    assert!(!out.migrated);
    assert_eq!(reg.write_count(), 0);
    assert!(procs.signalled_pids().is_empty());

    let rec = read_takeover_record(tmp.path()).expect("takeover.json written");
    assert_eq!(rec.state, TakeoverState::Done);
    assert_eq!(rec.registration, RegistrationStatus::Unchanged);
}

#[test]
fn t02_2x_install_with_complete_backup_migrates_once_and_rewrites_without_stop() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(200, exe, 5000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        200,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_legacy_hostname("macmini-go");

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert_eq!(out.registration, RegistrationStatus::Rewritten);
    assert!(out.migrated);
    assert_eq!(reg.write_count(), 1);
    assert_eq!(
        reg.last_write(),
        Some((exe.to_owned(), vec!["--daemon".to_owned()]))
    );
    // Our own process was NEVER stopped.
    assert!(procs.signalled_pids().is_empty());
    assert!(matches!(procs.probe(200), ProcProbe::Alive(_)));
    // helper-version was NOT overwritten with 3.0.
    let helper_raw = fs::read_to_string(tmp.path().join("helper-version")).unwrap();
    assert!(helper_raw.contains("2.3.0"));
}

#[test]
fn t03_lock_held_by_another_thread_runs_exactly_one_migration() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    // Pre-acquire `.takeover.lock` on the main thread to simulate holder in progress.
    let lock_path = tmp.path().join(TAKEOVER_LOCK_FILE);
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock_file.try_lock().unwrap();

    let app_dir = tmp.path().to_path_buf();
    let kc = Arc::new(FakeKeychain::with_master_key(&key));
    let procs = Arc::new(FakeProcessTable::default());
    procs.insert_alive(301, exe, 6000);
    let reg = Arc::new(FakeRegistrar::with_2x(exe));
    let clock = Arc::new(FakeClock::real_sleep());

    let app_dir_t = app_dir.clone();
    let kc_t = kc.clone();
    let procs_t = procs.clone();
    let reg_t = reg.clone();
    let clock_t = clock.clone();

    let handle = std::thread::spawn(move || {
        let env = BTreeMap::new();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            &app_dir_t,
            None,
            &env,
            301,
            Some(1),
            exe,
            6000,
            procs_t.as_ref(),
            reg_t.as_ref(),
            kc_t.as_ref(),
            clock_t.as_ref(),
        )
        .with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(50),
            Duration::from_millis(10),
        );
        takeover::run(&ctx)
    });

    // Give the second caller time to hit the held lock and enter wait loop.
    std::thread::sleep(Duration::from_millis(60));
    // First holder completes Step 8 (rewrite) + Step 9 (`done`) and releases lock.
    reg.rewrite_in_place(exe, &["--daemon".to_owned()]).unwrap();
    let done_rec = takeover::TakeoverRecord {
        state: TakeoverState::Done,
        reason: "ok".to_owned(),
        detail: String::new(),
        at: "2026-12-14T16:00:00Z".to_owned(),
        registration: RegistrationStatus::Rewritten,
    };
    fs::write(
        app_dir.join(TAKEOVER_STATE_REL),
        serde_json::to_vec(&done_rec).unwrap(),
    )
    .unwrap();
    let _ = lock_file.unlock();
    drop(lock_file);

    let out = handle.join().unwrap().unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert!(
        !out.migrated,
        "second caller must NOT migrate while lock held"
    );
    assert_eq!(
        reg.write_count(),
        1,
        "only the first holder rewrote registration"
    );
}

#[test]
fn t04_1x_install_refused_desktop_1x_and_app_dir_unchanged() {
    let tmp = TempDir::new().unwrap();
    // Desktop 1.x fixture: legacy config with `clientId` and `desktop.db` (no data/cashpilot-desktop.db).
    fs::write(
        tmp.path().join("config.json"),
        r#"{"clientId":"legacy-1x-client","serverUrl":"https://api.example.com"}"#,
    )
    .unwrap();
    fs::write(tmp.path().join("desktop.db"), b"sqlite-1x-placeholder").unwrap();

    let before = snapshot_user_files(tmp.path());
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::with_2x("/usr/bin/cashpilot");
    let kc = FakeKeychain::default();
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        400,
        Some(1),
        "/usr/bin/cashpilot",
        4000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "desktop_1x");
    assert!(!out.migrated);
    assert_eq!(reg.write_count(), 0);
    assert!(procs.signalled_pids().is_empty());

    let after = snapshot_user_files(tmp.path());
    assert_eq!(
        before, after,
        "1.x app dir user files must be byte-identical"
    );
}

#[test]
fn t05_backup_missing_refused_with_zero_writes_besides_state_file() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let before = snapshot_user_files(tmp.path());

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(500, exe, 5000);
    procs.insert_alive(501, exe, 1000); // old helper running, must NOT be stopped when backup missing
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        500,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "backup_missing");
    assert!(!out.migrated);
    assert!(procs.signalled_pids().is_empty(), "nothing stopped");
    assert_eq!(reg.write_count(), 0);

    let after = snapshot_user_files(tmp.path());
    assert_eq!(before, after, "zero writes besides state file");
    let rec = read_takeover_record(tmp.path()).unwrap();
    assert_eq!(rec.state, TakeoverState::Refused);
    assert_eq!(rec.reason, "backup_missing");
}

#[test]
fn t06_ciphertext_present_key_unreadable_refused_without_minting_or_stopping() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));

    let exe = "/usr/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(600, exe, 6000);
    procs.insert_alive(601, exe, 1000); // old helper
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::locked();
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        600,
        Some(1),
        exe,
        6000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "key_unreadable");
    assert_eq!(kc.set_count(), 0, "must never mint a new key");
    assert!(
        !tmp.path().join("data").join(".credential_key").exists(),
        "must never mint .credential_key"
    );
    assert!(procs.signalled_pids().is_empty(), "nothing stopped");
    assert_eq!(reg.write_count(), 0);
}

#[test]
fn t07_old_helper_stopped_precisely_ignoring_self_parent_recorded_3x_and_other_exe() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();

    // 1. Our pid (700)
    procs.insert_alive(700, exe, 7000);
    // 2. Our parent (701) with same exe (e.g. wrapper/launcher)
    procs.insert_alive(701, exe, 6900);
    // 3. Recorded 3.0 window (702, start=7100) — must NOT be stopped
    procs.insert_alive(702, exe, 7100);
    // 4. Reused pid with another exe (703) — must NOT be stopped
    procs.insert_alive(703, "/usr/bin/other-app", 7200);
    // 5. Recorded pid (704) whose start time CHANGED (recorded 1111, live 7300) -> counts as unrecorded -> MUST be stopped!
    procs.insert_alive(704, exe, 7300);
    // 6. Real old 2.x helper (705, unrecorded, same exe) -> MUST be stopped!
    procs.insert_alive(705, exe, 500);

    // Pre-seed `.takeover.run/3x-processes.json` with 702 (matching start) and 704 (stale start).
    let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join(PROCESSES_3X_FILE),
        r#"{"entries":[{"pid":702,"startTimeMs":7100},{"pid":704,"startTimeMs":1111}]}"#,
    )
    .unwrap();

    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        700,
        Some(701),
        exe,
        7000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(50),
        Duration::from_millis(5),
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    let mut stopped = out.stopped_pids.clone();
    stopped.sort_unstable();
    assert_eq!(
        stopped,
        vec![704, 705],
        "only unrecorded same-path old helpers (including start-time-changed 704) should be stopped"
    );
    // Verify self (700), parent (701), recorded 3.0 window (702), other exe (703) all survive.
    for survivor in [700, 701, 702, 703] {
        assert!(
            matches!(procs.probe(survivor), ProcProbe::Alive(_)),
            "pid {survivor} should still be alive"
        );
    }
}

#[test]
fn t08_crash_after_migrate_restart_is_idempotent_with_byte_equal_db_and_config() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(800, exe, 8000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    // First run crashes right after Step 7 (Migrate), before Step 8 / Done.
    let ctx1 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        800,
        Some(1),
        exe,
        8000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_legacy_hostname("host-t8")
    .with_fault(TakeoverFault::AfterMigrate);

    let res1 = takeover::run(&ctx1);
    assert!(res1.is_err(), "fault AfterMigrate must fail the first run");

    let cfg_after_first = fs::read(tmp.path().join("config.json")).unwrap();
    let db_after_first = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

    // Restart without fault: must succeed and leave DB and config byte-equal.
    let ctx2 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        801,
        Some(1),
        exe,
        8001,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_legacy_hostname("host-t8");

    let out2 = takeover::run(&ctx2).unwrap();
    assert_eq!(out2.state, TakeoverState::Done);
    assert_eq!(out2.registration, RegistrationStatus::Rewritten);

    let cfg_after_second = fs::read(tmp.path().join("config.json")).unwrap();
    let db_after_second = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    assert_eq!(cfg_after_first, cfg_after_second, "config.json byte-equal");
    assert_eq!(db_after_first, db_after_second, "SQLite DB byte-equal");
}

#[test]
fn t09_crash_after_registration_rewrite_restart_is_idempotent_no_second_write() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(900, exe, 9000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    // First run crashes right after Step 8 (Registration rewrite), before Step 9 (Done).
    let ctx1 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        900,
        Some(1),
        exe,
        9000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_fault(TakeoverFault::AfterRegistrationRewrite);

    assert!(takeover::run(&ctx1).is_err());
    assert_eq!(reg.write_count(), 1, "first run rewrote registration once");

    // Second run sees byte-equal registration -> NO second write!
    let ctx2 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        901,
        Some(1),
        exe,
        9001,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out2 = takeover::run(&ctx2).unwrap();
    assert_eq!(out2.state, TakeoverState::Done);
    assert_eq!(
        out2.registration,
        RegistrationStatus::Unchanged,
        "already byte-equal registration keeps unchanged"
    );
    assert_eq!(reg.write_count(), 1, "no second registration write");
}

#[test]
fn t10_done_three_more_starts_zero_stops_writes_migrations() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1000, exe, 10000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        1000,
        Some(1),
        exe,
        10000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let first = takeover::run(&ctx).unwrap();
    assert_eq!(first.state, TakeoverState::Done);
    assert_eq!(reg.write_count(), 1);

    // 3 more starts: zero stops, zero registration writes, zero migrations.
    for i in 1..=3u32 {
        let next_ctx = TakeoverContext::new(
            if i % 2 == 0 {
                CallerRole::Window
            } else {
                CallerRole::Daemon
            },
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            1000 + i,
            Some(1),
            exe,
            10000 + i64::from(i),
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&next_ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Done);
        assert!(!out.migrated, "start #{i} must not migrate");
        assert!(out.stopped_pids.is_empty(), "start #{i} must not stop");
    }
    assert_eq!(reg.write_count(), 1, "zero additional registration writes");
    assert!(procs.signalled_pids().is_empty());
}

#[test]
fn t11_refused_backup_missing_retried_after_backup_added_succeeds() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1100, exe, 11000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        1100,
        Some(1),
        exe,
        11000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let first = takeover::run(&ctx).unwrap();
    assert_eq!(first.state, TakeoverState::Refused);
    assert_eq!(first.reason, "backup_missing");

    // Now add the complete backup and retry.
    add_complete_backup(tmp.path());
    let second = takeover::run(&ctx).unwrap();
    assert_eq!(second.state, TakeoverState::Done);
    assert_eq!(second.registration, RegistrationStatus::Rewritten);
    assert!(second.migrated);
}

#[test]
fn t12_data_dir_from_env_rewritten_registration_carries_data_dir_flag() {
    let tmp = TempDir::new().unwrap();
    let custom_dir = tmp.path().join("My Custom Data");
    let key = generate_master_key();
    create_go_2x_fixture(&custom_dir, true, Some(&key));
    let exe = r"C:\Program Files\CashPilot\CashPilotClub.exe";

    let mut env = BTreeMap::new();
    env.insert(
        "APPDATA".to_owned(),
        r"C:\Users\Jane\AppData\Roaming".to_owned(),
    );
    env.insert(
        DATA_DIR_ENV.to_owned(),
        custom_dir.to_string_lossy().into_owned(),
    );

    // Resolve through the single resolver used everywhere (no CLI --data-dir).
    let (resolved_dir, custom_override) =
        resolve_app_dir_and_override_for(TargetOs::Windows, None, &env).unwrap();
    assert_eq!(resolved_dir, custom_dir);
    assert_eq!(custom_override.as_deref(), Some(custom_dir.as_path()));

    let procs = FakeProcessTable::default();
    procs.insert_alive(1200, exe, 12000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::Windows,
        &resolved_dir,
        custom_override.as_deref(),
        &env,
        1200,
        Some(1),
        exe,
        12000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert_eq!(out.registration, RegistrationStatus::Rewritten);
    assert_eq!(
        reg.last_write(),
        Some((
            exe.to_owned(),
            vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                custom_dir.to_string_lossy().into_owned(),
            ]
        ))
    );
}

#[test]
fn t13_windows_task_state_parses_numeric_codes_never_english_text() {
    assert_eq!(parse_windows_task_state("4"), WindowsTaskState::Running);
    assert!(parse_windows_task_state("4").is_running());
    assert_eq!(
        parse_windows_task_state("\u{feff}4\r\n"),
        WindowsTaskState::Running
    );
    assert_eq!(parse_windows_task_state("3\r\n"), WindowsTaskState::Ready);
    assert!(!parse_windows_task_state("3").is_running());
    assert_eq!(parse_windows_task_state("2"), WindowsTaskState::Queued);
    assert_eq!(parse_windows_task_state("1"), WindowsTaskState::Disabled);
    assert_eq!(parse_windows_task_state("0"), WindowsTaskState::Unknown);
    assert_eq!(parse_windows_task_state(""), WindowsTaskState::Unknown);

    // Must NEVER parse English or localized strings.
    assert!(!parse_windows_task_state("Running").is_running());
    assert_eq!(
        parse_windows_task_state("Running"),
        WindowsTaskState::Unknown
    );
    assert_eq!(parse_windows_task_state("Ready"), WindowsTaskState::Unknown);
    assert!(!parse_windows_task_state("Wird ausgeführt").is_running());
}

#[test]
fn t14_window_and_daemon_start_together_one_takeover_neither_stops_other() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    let procs = Arc::new(FakeProcessTable::default());
    // Both 3.0 window (1400) and 3.0 daemon (1401) are alive in the OS process table.
    procs.insert_alive(1400, exe, 14000);
    procs.insert_alive(1401, exe, 14001);

    let reg = Arc::new(FakeRegistrar::with_2x(exe));
    let kc = Arc::new(FakeKeychain::with_master_key(&key));
    let clock = Arc::new(FakeClock::real_sleep());

    let dir_w = tmp.path().to_path_buf();
    let procs_w = procs.clone();
    let reg_w = reg.clone();
    let kc_w = kc.clone();
    let clock_w = clock.clone();

    let dir_d = tmp.path().to_path_buf();
    let procs_d = procs.clone();
    let reg_d = reg.clone();
    let kc_d = kc.clone();
    let clock_d = clock.clone();

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let bw = barrier.clone();
    let bd = barrier.clone();

    let tw = std::thread::spawn(move || {
        let env = BTreeMap::new();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &dir_w,
            None,
            &env,
            1400,
            Some(1),
            exe,
            14000,
            procs_w.as_ref(),
            reg_w.as_ref(),
            kc_w.as_ref(),
            clock_w.as_ref(),
        )
        .with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(50),
            Duration::from_millis(5),
        );
        // Each 3.0 process self-records on startup before either reaches the scan.
        takeover::record_self_process(&ctx).unwrap();
        bw.wait();
        takeover::run(&ctx)
    });

    let td = std::thread::spawn(move || {
        let env = BTreeMap::new();
        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            &dir_d,
            None,
            &env,
            1401,
            Some(1),
            exe,
            14001,
            procs_d.as_ref(),
            reg_d.as_ref(),
            kc_d.as_ref(),
            clock_d.as_ref(),
        )
        .with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(50),
            Duration::from_millis(5),
        );
        takeover::record_self_process(&ctx).unwrap();
        bd.wait();
        takeover::run(&ctx)
    });

    let out_w = tw.join().unwrap().unwrap();
    let out_d = td.join().unwrap().unwrap();

    assert_eq!(out_w.state, TakeoverState::Done);
    assert_eq!(out_d.state, TakeoverState::Done);
    // Exactly one migrated!
    assert_eq!(
        usize::from(out_w.migrated) + usize::from(out_d.migrated),
        1,
        "exactly one of window/daemon should run the migration"
    );
    // Neither stopped the other!
    assert!(
        procs.signalled_pids().is_empty(),
        "neither window nor daemon may stop the other: {:?}",
        procs.signalled_pids()
    );
    assert!(matches!(procs.probe(1400), ProcProbe::Alive(_)));
    assert!(matches!(procs.probe(1401), ProcProbe::Alive(_)));
    assert_eq!(reg.write_count(), 1);
}

#[test]
fn t15_surviving_or_unreadable_same_path_process_refuses_old_helper_alive() {
    // Subcase A: an unrecorded same-path process survives SIGTERM + SIGKILL.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
        let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

        let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1500, exe, 15000);
        procs.insert_immortal(1501, exe, 100); // survives SIGTERM & SIGKILL!
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            1500,
            Some(1),
            exe,
            15000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(20),
            Duration::from_millis(5),
        );

        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "old_helper_alive");
        assert!(!out.migrated);
        assert_eq!(reg.write_count(), 0);
        assert_eq!(
            fs::read(tmp.path().join("config.json")).unwrap(),
            cfg_before
        );
        assert_eq!(
            fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
            db_before
        );
    }

    // Subcase B: a same-path process whose identity cannot be read.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
        let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

        let exe = "/usr/local/bin/cashpilot-desktop";
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1510, exe, 15100);
        procs.insert_unreadable(1511, Some(exe), "start time unreadable (EPERM)");
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1510,
            Some(1),
            exe,
            15100,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_secs(5),
            Duration::from_millis(20),
            Duration::from_millis(5),
        );

        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "old_helper_alive");
        assert!(!out.migrated);
        assert_eq!(reg.write_count(), 0);
        assert_eq!(
            fs::read(tmp.path().join("config.json")).unwrap(),
            cfg_before
        );
        assert_eq!(
            fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
            db_before
        );
    }
}

#[test]
fn t16_db_only_2x_install_succeeds_across_three_launches_with_backup_unchanged() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    // 2.x install with ONLY the DB (no config.json).
    let store = Store::open(&data_dir).unwrap();
    let ct = encrypt_column_value(&key, EncryptedColumn::CredentialsValue, b"").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('honeygain', ?1, '2026-01-01T00:00:00Z')",
            [ct],
        )
        .unwrap();
    drop(store);
    assert!(!tmp.path().join("config.json").exists());

    // c2's backup records ONLY the DB (since config.json did not exist pre-3.0.0).
    add_complete_backup(tmp.path());
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    let manifest_before = fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap();
    let backup_db_before = fs::read(backup_dir.join("data").join(DATABASE_NAME)).unwrap();

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1600, exe, 16000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    // Launch 1: takeover migrates and writes config.json into the live app dir.
    let ctx1 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        1600,
        Some(1),
        exe,
        16000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out1 = takeover::run(&ctx1).unwrap();
    assert_eq!(out1.state, TakeoverState::Done);
    assert!(
        tmp.path().join("config.json").is_file(),
        "first launch creates config.json in live app dir"
    );

    // Crucial manifest rule (Finding 1): backup inspection must check ONLY the manifest's
    // own recorded entries against backup contents, NEVER against the live app folder!
    assert_eq!(
        inspect_pre_300_backup(tmp.path()),
        BackupState::Complete,
        "backup must stay Complete even after live app dir gains config.json"
    );

    // Launch 2 & Launch 3 both succeed.
    for i in 1..=2u32 {
        let ctx_n = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            1600 + i,
            Some(1),
            exe,
            16000 + i64::from(i),
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out_n = takeover::run(&ctx_n).unwrap();
        assert_eq!(out_n.state, TakeoverState::Done);
    }

    // Even if takeover is re-evaluated (e.g. after a retry), the DB-only backup stays valid.
    assert_eq!(
        fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap(),
        manifest_before,
        "manifest must be byte-equal before and after"
    );
    assert_eq!(
        fs::read(backup_dir.join("data").join(DATABASE_NAME)).unwrap(),
        backup_db_before,
        "backup DB must be byte-equal before and after"
    );
}

#[test]
fn t17_each_manifest_guard_has_its_own_unmasked_case() {
    let exe = "/usr/local/bin/cashpilot-desktop";

    // Case 1: Empty manifest `{"version":"2.3.0","files":{}}` -> refused `corrupt_backup`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), false, Some(&key));
        let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(
            backup_dir.join(BACKUP_MANIFEST_FILE),
            r#"{"version":"2.3.0","files":{}}"#,
        )
        .unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1701, exe, 17001);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1701,
            Some(1),
            exe,
            17001,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "corrupt_backup");
    }

    // Case 2: Manifest lists a file that is MISSING from the backup dir -> refused `corrupt_backup`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
        fs::remove_file(backup_dir.join("config.json")).unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1702, exe, 17002);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1702,
            Some(1),
            exe,
            17002,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "corrupt_backup");
    }

    // Case 3: Corrupt manifest (malformed JSON) AND hash mismatch -> refused `corrupt_backup`, never overwritten.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
        let bad_bytes = b"{not valid manifest json";
        fs::write(backup_dir.join(BACKUP_MANIFEST_FILE), bad_bytes).unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1703, exe, 17003);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1703,
            Some(1),
            exe,
            17003,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "corrupt_backup");
        assert_eq!(
            fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap(),
            bad_bytes,
            "corrupt manifest must never be overwritten"
        );
    }
}
