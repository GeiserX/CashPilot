//! C1B-SPEC.md transition tests T1–T15 for `takeover::run(ctx)`.

use cashpilot_desktop_runtime::{
    crypto::{EncryptedColumn, MasterKey, encrypt_column_value},
    helper::{HelperRecord, write_helper_record},
    keychain::{ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainBackend, KeychainError, Secret},
    paths::{DATA_DIR_ENV, TargetOs, resolve_app_dir_and_override_for},
    takeover::{
        self, CallerRole, Clock, DAEMON_REFUSAL_BACKOFF_SECS, HelperRegistrar, ObservedProcessRole,
        PROCESSES_3X_FILE, ProcIdentity, ProcProbe, ProcessTable, RegistrationStatus,
        RewriteResult, StopSignal, TAKEOVER_LOCK_FILE, TAKEOVER_RUN_DIR, TAKEOVER_STATE_REL,
        TakeoverContext, TakeoverFault, TakeoverRecord, TakeoverState, WindowsTaskState,
        available_disk_space, extract_plist_first_program_arg, extract_systemd_exec_start,
        linux_registered_exe_from_path, macos_registered_exe_from_path, parse_windows_task_state,
        read_takeover_record, run_daemon_with_backoff, windows_task_xml_matches,
    },
    upgrade::{
        BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE, BackupState, check_backup_covers_live_accounts_db,
        inspect_pre_300_backup,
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
        role: ObservedProcessRole,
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
    /// The folder variables every live fake process reports from its environment.
    helper_env: BTreeMap<String, String>,
    /// Report every live process's environment as unreadable (as on Windows).
    env_unknown: bool,
}

/// The environment of a helper started with `CASHPILOT_DESKTOP_DATA_DIR=<dir>`, the
/// evidence a live process carries that it serves `dir`.
fn env_serving(dir: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([(
        "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
        dir.to_string_lossy().into_owned(),
    )])
}

impl FakeProcessTable {
    /// A table whose live processes all report an environment that serves `dir`.
    fn serving(dir: &Path) -> Self {
        Self {
            helper_env: env_serving(dir),
            ..Self::default()
        }
    }

    fn insert_alive(&self, pid: u32, exe: &str, start_time_ms: i64) {
        self.insert_alive_with_role(pid, exe, start_time_ms, ObservedProcessRole::Daemon);
    }

    fn insert_alive_with_role(
        &self,
        pid: u32,
        exe: &str,
        start_time_ms: i64,
        role: ObservedProcessRole,
    ) {
        self.procs.lock().unwrap().insert(
            pid,
            FakeProcEntry::Alive {
                exe_path: exe.to_owned(),
                start_time_ms,
                role,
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
                role: ObservedProcessRole::Daemon,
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
                role,
                ..
            }) => ProcProbe::Alive(ProcIdentity {
                exe_path: exe_path.clone(),
                start_time_ms: *start_time_ms,
                role: *role,
                argv_known: true,
                data_dir: None,
                env_known: !self.env_unknown,
                env_vars: if self.env_unknown {
                    BTreeMap::new()
                } else {
                    self.helper_env.clone()
                },
            }),
            Some(FakeProcEntry::Unreadable { exe_path, reason }) => ProcProbe::Unreadable {
                exe_path: exe_path.clone(),
                start_time_ms: None,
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
    registered_exe_err: Mutex<Option<String>>,
    /// Current serialized registration bytes on disk (simulates plist / unit / task XML).
    current_content: Mutex<Option<String>>,
    writes: Mutex<Vec<(String, Vec<String>)>>,
    reloads: AtomicUsize,
    unregistered_fences: AtomicUsize,
    fences: AtomicUsize,
    /// What `registered_helper_env` reports (`None`: not modelled).
    helper_env: Mutex<Option<BTreeMap<String, String>>>,
    /// Whether `registered_args` reports the content's arguments (`false`: not modelled).
    models_args: std::sync::atomic::AtomicBool,
    /// What `check_loaded_job_leaves_this_folder` reports (`None`: no such job).
    loaded_job_err: Mutex<Option<String>>,
}

impl FakeRegistrar {
    fn empty() -> Self {
        Self {
            registered_exe: Mutex::new(None),
            registered_exe_err: Mutex::new(None),
            current_content: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
            reloads: AtomicUsize::new(0),
            unregistered_fences: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            helper_env: Mutex::new(None),
            models_args: std::sync::atomic::AtomicBool::new(false),
            loaded_job_err: Mutex::new(None),
        }
    }

    fn with_2x(exe: &str) -> Self {
        Self {
            registered_exe: Mutex::new(Some(exe.to_owned())),
            registered_exe_err: Mutex::new(None),
            current_content: Mutex::new(Some(format!("2x:{exe} --daemon"))),
            writes: Mutex::new(Vec::new()),
            reloads: AtomicUsize::new(0),
            unregistered_fences: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            helper_env: Mutex::new(None),
            models_args: std::sync::atomic::AtomicBool::new(false),
            loaded_job_err: Mutex::new(None),
        }
    }

    fn failing_read(err: &str) -> Self {
        Self {
            registered_exe: Mutex::new(None),
            registered_exe_err: Mutex::new(Some(err.to_owned())),
            current_content: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
            reloads: AtomicUsize::new(0),
            unregistered_fences: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            helper_env: Mutex::new(None),
            models_args: std::sync::atomic::AtomicBool::new(false),
            loaded_job_err: Mutex::new(None),
        }
    }

    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }

    fn reload_count(&self) -> usize {
        self.reloads.load(Ordering::SeqCst)
    }

    fn last_write(&self) -> Option<(String, Vec<String>)> {
        self.writes.lock().unwrap().last().cloned()
    }
}

/// Marks the registration environment's `CASHPILOT_DESKTOP_DATA_DIR` in a fake
/// registration's content: `"2x:<exe> <args>|env:<dir>"`.
const REG_ENV_MARK: &str = "|env:";

impl HelperRegistrar for FakeRegistrar {
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        // "2x:<exe> <args>" or "3x:<exe> <args>"; the exe may contain spaces.
        let exe = self
            .registered_exe
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default();
        let cur = self.current_content.lock().unwrap();
        let registered = cur
            .as_deref()
            .map(|c| c.split_once(REG_ENV_MARK).map_or(c, |(head, _)| head))
            .and_then(|c| c.get(3..))
            .and_then(|c| c.strip_prefix(exe.as_str()))
            .map(|a| a.trim().to_owned())
            .unwrap_or_default();
        Ok(registered == args.join(" "))
    }

    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        if !self.models_args.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let exe = self
            .registered_exe
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default();
        let cur = self.current_content.lock().unwrap();
        Ok(cur
            .as_deref()
            .map(|c| c.split_once(REG_ENV_MARK).map_or(c, |(head, _)| head))
            .and_then(|c| c.get(3..))
            .and_then(|c| c.strip_prefix(exe.as_str()))
            .map(|a| a.split_whitespace().map(str::to_owned).collect()))
    }

    fn fence_unregistered_launch_authority(
        &self,
        _exec_path: &str,
        _before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        self.unregistered_fences.fetch_add(1, Ordering::SeqCst);
        Ok(false)
    }

    fn check_loaded_job_leaves_this_folder(&self, _exec_path: &str) -> Result<(), String> {
        match self.loaded_job_err.lock().unwrap().clone() {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn fence_launch_authority(
        &self,
        _exec_path: &str,
        _args: &[String],
    ) -> Result<RewriteResult, String> {
        self.fences.fetch_add(1, Ordering::SeqCst);
        Ok(RewriteResult::Unchanged)
    }

    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        Ok(self.helper_env.lock().unwrap().clone())
    }

    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        Ok(self
            .current_content
            .lock()
            .unwrap()
            .as_deref()
            .and_then(|c| c.split_once(REG_ENV_MARK))
            .map(|(_, dir)| dir.to_owned()))
    }

    fn registration_content(&self) -> Result<Option<String>, String> {
        Ok(self.current_content.lock().unwrap().clone())
    }

    fn registered_exe(&self) -> Result<Option<String>, String> {
        if let Some(err) = self.registered_exe_err.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(self.registered_exe.lock().unwrap().clone())
    }

    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        let mut cur = self.current_content.lock().unwrap();
        // Like the LaunchAgent rewrite, keep the registration's environment.
        let env_suffix = cur
            .as_deref()
            .and_then(|c| c.find(REG_ENV_MARK).map(|i| c[i..].to_owned()))
            .unwrap_or_default();
        let rendered = format!("3x:{exec_path} {}{env_suffix}", args.join(" "));
        if cur.as_deref() == Some(rendered.as_str()) {
            if force_reload {
                self.reloads.fetch_add(1, Ordering::SeqCst);
            }
            return Ok(RewriteResult::Unchanged);
        }
        *cur = Some(rendered);
        *self.registered_exe.lock().unwrap() = Some(exec_path.to_owned());
        self.writes
            .lock()
            .unwrap()
            .push((exec_path.to_owned(), args.to_vec()));
        self.reloads.fetch_add(1, Ordering::SeqCst);
        Ok(RewriteResult::Rewritten)
    }
}

struct FakeClock {
    now_ms: AtomicU64,
    real_sleep: bool,
    sleep_notify: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl FakeClock {
    fn instant() -> Self {
        Self {
            now_ms: AtomicU64::new(1_700_000_000_000),
            real_sleep: false,
            sleep_notify: Mutex::new(None),
        }
    }

    fn real_sleep() -> Self {
        Self {
            now_ms: AtomicU64::new(1_700_000_000_000),
            real_sleep: true,
            sleep_notify: Mutex::new(None),
        }
    }

    fn with_sleep_notify(self, tx: std::sync::mpsc::Sender<()>) -> Self {
        *self.sleep_notify.lock().unwrap() = Some(tx);
        self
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
        if let Some(tx) = self.sleep_notify.lock().unwrap().take() {
            let _ = tx.send(());
        }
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

fn test_fixture_value(label: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(label.as_bytes());
    format!(
        "fixture-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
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
        let cred_val = test_fixture_value("cred-c1b-363");
        let ct = encrypt_column_value(key, EncryptedColumn::CredentialsValue, cred_val.as_bytes())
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

    let manifest = desktop_manifest(files);
    fs::write(
        backup_dir.join(BACKUP_MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn is_excluded_takeover_rel_path(rel: &Path) -> bool {
    let takeover_state_path = Path::new("data").join("takeover.json");
    rel == Path::new(TAKEOVER_LOCK_FILE)
        // `.migrate.lock`: the shared lock every takeover takes before Step 5 (c2, M1).
        || rel == Path::new(".migrate.lock")
        || rel == Path::new(TAKEOVER_RUN_DIR)
        || rel.starts_with(Path::new(TAKEOVER_RUN_DIR))
        || rel == takeover_state_path
        || rel == Path::new(TAKEOVER_STATE_REL)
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
            // Exclude takeover runtime metadata files (.takeover.lock, .migrate.lock,
            // .takeover.run/*, data/takeover.json).
            if is_excluded_takeover_rel_path(&rel) {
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

#[test]
fn snapshot_exclusion_uses_path_semantics() {
    assert!(is_excluded_takeover_rel_path(
        &Path::new("data").join("takeover.json")
    ));
    assert!(is_excluded_takeover_rel_path(Path::new(TAKEOVER_STATE_REL)));
    assert!(is_excluded_takeover_rel_path(
        &Path::new(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE)
    ));
    assert!(is_excluded_takeover_rel_path(Path::new(TAKEOVER_LOCK_FILE)));
    assert!(!is_excluded_takeover_rel_path(
        &Path::new("data").join("cashpilot-desktop.db")
    ));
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
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let clock = Arc::new(FakeClock::real_sleep().with_sleep_notify(entered_tx));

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

    // Wait until the second caller has actually hit the held lock and entered the wait loop.
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second caller must enter the lock-wait loop before holder publishes Done");
    // The first holder releases its placeholder lock and runs a real takeover. Whichever
    // run gets the lock migrates; the other waits and decides the published Done record
    // under the lock, so exactly one migration and one registration rewrite happen. A
    // Done record is never taken on trust by the waiter.
    let _ = lock_file.unlock();
    drop(lock_file);
    let env = BTreeMap::new();
    let holder_clock = FakeClock::real_sleep();
    let holder_ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        &app_dir,
        None,
        &env,
        302,
        Some(1),
        exe,
        6001,
        procs.as_ref(),
        reg.as_ref(),
        kc.as_ref(),
        &holder_clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(50),
        Duration::from_millis(10),
    );
    let holder = takeover::run(&holder_ctx).unwrap();
    let out = handle.join().unwrap().unwrap();
    assert_eq!(holder.state, TakeoverState::Done, "{holder:?}");
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(
        u8::from(holder.migrated) + u8::from(out.migrated),
        1,
        "exactly one run migrates: {holder:?} {out:?}"
    );
    assert_eq!(
        reg.write_count(),
        1,
        "exactly one run rewrote the registration"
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

/// c2 (#1462, `DESKTOP.md` B12): a stock 2.3 install with no pre-3.0.0 backup. The
/// takeover stops the old helper, then writes the final snapshot with the shared
/// `cashpilot-backup` module, admits it with the same check as a snapshot made earlier,
/// proves it restores, and completes. The snapshot holds the folder as 2.x left it.
#[test]
fn t05_backup_missing_is_written_after_the_stop_and_the_takeover_completes() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
    let rows_before = credential_rows(&tmp.path().join("data").join(DATABASE_NAME));
    assert!(!rows_before.is_empty());

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    // The old helper's environment names this folder, so the takeover may stop it.
    let procs = FakeProcessTable::serving(tmp.path());
    procs.insert_alive(500, exe, 5000);
    procs.insert_alive(501, exe, 1000); // the old helper: stopped before the snapshot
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
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated);
    assert_eq!(out.stopped_pids, vec![501]);

    // The snapshot passes the admission check and holds 2.x's own files.
    assert_eq!(inspect_pre_300_backup(tmp.path()), BackupState::Complete);
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    assert_eq!(
        fs::read(backup_dir.join("config.json")).unwrap(),
        cfg_before
    );
    assert_eq!(
        credential_rows(&backup_dir.join("data").join(DATABASE_NAME)),
        rows_before
    );
    let manifest: cashpilot_desktop_runtime::upgrade::BackupManifest =
        serde_json::from_slice(&fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap()).unwrap();
    assert_eq!(
        manifest.role,
        Some(cashpilot_desktop_runtime::upgrade::BackupRole::Desktop)
    );
    assert_eq!(manifest.source_app_version.as_deref(), Some("2.3.0"));
    assert_eq!(manifest.sqlite_files, vec![format!("data/{DATABASE_NAME}")]);
    for key in manifest.files.keys() {
        assert!(
            !key.starts_with(TAKEOVER_RUN_DIR) && !key.starts_with("backups"),
            "{key} must not be in the snapshot"
        );
    }
    // The restore check cleaned up after itself.
    assert!(
        !tmp.path()
            .join(TAKEOVER_RUN_DIR)
            .join("restore-check")
            .exists()
    );

    // A second and third start find the snapshot and never rewrite it.
    let manifest_bytes = fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap();
    for _ in 0..2 {
        let again = takeover::run(&ctx).unwrap();
        assert_eq!(again.state, TakeoverState::Done, "{again:?}");
        assert_eq!(
            fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap(),
            manifest_bytes
        );
    }
}

/// The `credentials` rows of a Desktop database, in order.
fn credential_rows(db: &Path) -> Vec<(String, Vec<u8>)> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut stmt = conn
        .prepare("SELECT slug, CAST(value AS BLOB) FROM credentials ORDER BY slug")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// c2: the process dies while the snapshot is copied, before its manifest. No final
/// snapshot is published (the folder has no manifest), nothing is migrated, and the next
/// start redoes the snapshot and completes.
#[test]
fn c2_a_crash_before_the_manifest_leaves_no_final_snapshot() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let db = tmp.path().join("data").join(DATABASE_NAME);
    let db_before = fs::read(&db).unwrap();
    let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1100, exe, 11000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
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
        )
    };

    let crashed =
        takeover::run(&mk().with_fault(TakeoverFault::SnapshotCrashBeforeManifest)).unwrap();
    assert_eq!(crashed.state, TakeoverState::Refused, "{crashed:?}");
    assert_eq!(crashed.reason, "backup_failed", "{crashed:?}");
    assert!(!crashed.migrated);
    assert!(
        !tmp.path()
            .join("backups")
            .join(BACKUP_DIR_NAME)
            .join(BACKUP_MANIFEST_FILE)
            .exists(),
        "no manifest: no final snapshot"
    );
    assert!(matches!(
        inspect_pre_300_backup(tmp.path()),
        BackupState::IncompleteNoManifest | BackupState::Absent
    ));
    assert_eq!(fs::read(&db).unwrap(), db_before, "nothing migrated");
    assert_eq!(
        fs::read(tmp.path().join("config.json")).unwrap(),
        cfg_before
    );

    let second = takeover::run(&mk()).unwrap();
    assert_eq!(second.state, TakeoverState::Done, "{second:?}");
    assert!(second.migrated);
    assert_eq!(inspect_pre_300_backup(tmp.path()), BackupState::Complete);
}

/// c2: a snapshot damaged on disk between its write and its check refuses the takeover
/// with `corrupt_backup` before anything migrates. The failed snapshot is unpublished so
/// the next start writes and verifies a fresh one.
#[test]
fn c2_a_corrupt_final_snapshot_refuses() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let db = tmp.path().join("data").join(DATABASE_NAME);
    let db_before = fs::read(&db).unwrap();
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1100, exe, 11000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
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
        )
    };

    let out = takeover::run(&mk().with_fault(TakeoverFault::SnapshotDamagedAfterWrite)).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(!out.migrated);
    assert_eq!(fs::read(&db).unwrap(), db_before, "nothing migrated");
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    assert!(!backup_dir.exists(), "failed snapshot remained published");

    let again = takeover::run(&mk()).unwrap();
    assert_eq!(again.state, TakeoverState::Done, "{again:?}");
    assert!(again.migrated, "{again:?}");
    assert!(backup_dir.join(BACKUP_MANIFEST_FILE).is_file());
}

/// A cleanup failure cannot leave a rejected complete snapshot trusted on the next launch.
#[test]
fn c2_rejected_snapshot_cleanup_failure_fails_closed_on_retry() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1200, exe, 12000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1200,
            Some(1),
            exe,
            12000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };

    let first = takeover::run(&mk().with_fault(TakeoverFault::SnapshotCleanupFailure)).unwrap();
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert_eq!(first.reason, "corrupt_backup", "{first:?}");
    let marker = tmp.path().join("backups").join("pre-3.0.0.unverified");
    assert!(
        marker.is_file(),
        "rejected snapshot marker must survive cleanup failure"
    );
    assert!(
        !tmp.path()
            .join("backups")
            .join(BACKUP_DIR_NAME)
            .join(BACKUP_MANIFEST_FILE)
            .is_file(),
        "the manifest is unpublished before cleanup"
    );

    let second = takeover::run(&mk()).unwrap();
    assert_eq!(second.state, TakeoverState::Refused, "{second:?}");
    assert_eq!(second.reason, "corrupt_backup", "{second:?}");
    assert!(second.detail.contains("no completed restore verification"));
}

/// A complete snapshot remains untrusted while its restore verification is in progress.
#[test]
fn c2_snapshot_manifest_survives_fault_but_retry_refuses_unverified_snapshot() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1300, exe, 13000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1300,
            Some(1),
            exe,
            13000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };

    let first = takeover::run(&mk().with_fault(TakeoverFault::SnapshotCrashAfterManifest)).unwrap();
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert_eq!(first.reason, "backup_failed", "{first:?}");
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    assert!(backup_dir.join(BACKUP_MANIFEST_FILE).is_file());
    assert!(
        tmp.path()
            .join("backups")
            .join("pre-3.0.0.unverified")
            .is_file(),
        "the unverified marker must accompany the published manifest"
    );

    let second = takeover::run(&mk()).unwrap();
    assert_eq!(second.state, TakeoverState::Refused, "{second:?}");
    assert_eq!(second.reason, "corrupt_backup", "{second:?}");
    assert!(second.detail.contains("no completed restore verification"));
}

/// A marker write failure must stop before the snapshot writer can publish a manifest.
#[test]
fn c2_snapshot_marker_write_failure_publishes_no_manifest() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1400, exe, 14000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        1400,
        Some(1),
        exe,
        14000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let out = takeover::run(&ctx.with_fault(TakeoverFault::SnapshotMarkerWriteFailure)).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "backup_failed", "{out:?}");
    assert!(
        !tmp.path()
            .join("backups")
            .join(BACKUP_DIR_NAME)
            .join(BACKUP_MANIFEST_FILE)
            .is_file(),
        "marker failure must happen before manifest publication"
    );
}

/// A discard marker write failure still unpublishes the manifest and removes the payload.
#[test]
fn c2_discard_marker_write_failure_still_unpublishes_snapshot() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1500, exe, 15000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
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
    );

    let out =
        takeover::run(&ctx.with_fault(TakeoverFault::SnapshotDiscardMarkerWriteFailure)).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(out.detail.contains("could not mark the failed"));
    assert!(
        !tmp.path()
            .join("backups")
            .join(BACKUP_DIR_NAME)
            .join(BACKUP_MANIFEST_FILE)
            .is_file(),
        "discard must remove the manifest even when marker refresh fails"
    );
    assert!(
        !tmp.path().join("backups").join(BACKUP_DIR_NAME).exists(),
        "discard must remove the payload directory even when marker refresh fails"
    );
}

#[test]
fn t06_ciphertext_present_key_unreadable_refused_without_minting_or_stopping() {
    let exe = "/usr/bin/cashpilot-desktop";

    // Subcase A: Keychain locked / unavailable with ciphertext present -> refused `key_unreadable`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));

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
            !tmp.path().join(".credential_key").exists(),
            "must never mint <appDir>/.credential_key"
        );
        assert!(procs.signalled_pids().is_empty(), "nothing stopped");
        assert_eq!(reg.write_count(), 0);
    }

    // Subcase B (Finding 9 / kills mutation M3): Ciphertext present + key MISSING (NotFound,
    // not locked). Must refuse in Step 4 preflight with `key_unreadable` (NOT `migration_failed`),
    // stopping zero processes and writing no `.credential_key`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(610, exe, 6000);
        procs.insert_alive(611, exe, 1000); // old helper
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::default(); // returns NotFound!
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            610,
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
        assert_eq!(
            out.reason, "key_unreadable",
            "NotFound with ciphertext must refuse in preflight (kills M3)"
        );
        assert_eq!(kc.set_count(), 0, "must never mint a new key");
        assert!(
            !tmp.path().join(".credential_key").exists(),
            "must never mint <appDir>/.credential_key"
        );
        assert!(procs.signalled_pids().is_empty(), "nothing stopped");
        assert_eq!(reg.write_count(), 0);
    }
}

#[test]
fn t07_old_helper_stopped_precisely_ignoring_self_parent_recorded_3x_and_other_exe() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::serving(tmp.path());

    // 1. Our pid (700, start=7000)
    procs.insert_alive(700, exe, 7000);
    // 2. Our parent (701, start=6900) with same exe (e.g. wrapper/launcher)
    procs.insert_alive(701, exe, 6900);
    // 3. Recorded 3.0 window (702, start=6800 < own_start) — must NOT be stopped
    procs.insert_alive(702, exe, 6800);
    // 4. Reused recorded pid with another exe (703, recorded 2222, now /usr/bin/other-app) — must NOT be stopped (Finding 15)
    procs.insert_alive(703, "/usr/bin/other-app", 6700);
    // 5. Recorded pid (704) whose start time CHANGED (recorded 1111, live 6600 < own_start) -> counts as unrecorded -> MUST be stopped!
    procs.insert_alive(704, exe, 6600);
    // 6. Real old 2.x helper (705, unrecorded, same exe, start=500 < own_start) -> MUST be stopped!
    procs.insert_alive(705, exe, 500);

    // Pre-seed `.takeover.run/3x-processes.json` with 702 (matching start), 703 (reused by other exe),
    // and 704 (stale start).
    let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join(PROCESSES_3X_FILE),
        r#"{"entries":[{"pid":702,"startTimeMs":6800},{"pid":703,"startTimeMs":2222},{"pid":704,"startTimeMs":1111}]}"#,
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
    assert_eq!(
        reg.reload_count(),
        2,
        "Linux daemon-reload must still run on retry while takeover was not yet done (Finding 10)"
    );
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

/// T11 under c2: a refusal is retried and succeeds once its cause is gone. The first
/// start is refused for want of disk space for the snapshot; with room, the next start
/// writes the snapshot and completes.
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

    let mk = || {
        TakeoverContext::new(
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
        )
    };

    // Room for the migration alone, not for the snapshot and its restore check.
    let tight = takeover::required_takeover_disk_bytes(tmp.path());
    let first = takeover::run(&mk().with_free_disk_bytes(Ok(tight))).unwrap();
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert_eq!(first.reason, "insufficient_disk_space", "{first:?}");
    assert!(first.stopped_pids.is_empty(), "nothing stopped");
    assert!(!tmp.path().join("backups").exists(), "nothing written");

    let second = takeover::run(&mk()).unwrap();
    assert_eq!(second.state, TakeoverState::Done, "{second:?}");
    assert_eq!(second.registration, RegistrationStatus::Rewritten);
    assert!(second.migrated);
}

/// M2: the free-space check budgets the snapshot's peak, three copies (the snapshot, the
/// restore check's scratch copy and its `*.restore.tmp` staging), and counts a large file
/// outside `data/`. One byte short refuses before any stop; exactly enough completes.
#[test]
fn t11b_free_space_boundary_counts_three_copies_of_a_large_root_file() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), false, Some(&key));
    const BIG: u64 = 4 * 1024 * 1024;
    fs::write(
        tmp.path().join("big-root-state.bin"),
        vec![7u8; BIG as usize],
    )
    .unwrap();
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1150, exe, 11500);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1150,
            Some(1),
            exe,
            11500,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };
    let required = || {
        cashpilot_desktop_runtime::final_backup::required_snapshot_bytes(tmp.path()).unwrap()
            + takeover::required_takeover_disk_bytes(tmp.path())
    };

    let snapshot =
        cashpilot_desktop_runtime::final_backup::required_snapshot_bytes(tmp.path()).unwrap();
    assert!(
        snapshot >= 3 * BIG,
        "the root file counts three times: {snapshot}"
    );

    let short = takeover::run(&mk().with_free_disk_bytes(Ok(required() - 1))).unwrap();
    assert_eq!(short.state, TakeoverState::Refused, "{short:?}");
    assert_eq!(short.reason, "insufficient_disk_space", "{short:?}");
    assert!(short.stopped_pids.is_empty(), "nothing stopped");
    assert!(procs.signalled_pids().is_empty());
    assert_eq!(reg.write_count(), 0);
    assert!(!tmp.path().join("backups").exists(), "nothing written");

    let exact = takeover::run(&mk().with_free_disk_bytes(Ok(required()))).unwrap();
    assert_eq!(exact.state, TakeoverState::Done, "{exact:?}");
    assert!(exact.migrated);
    assert_eq!(inspect_pre_300_backup(tmp.path()), BackupState::Complete);
}

/// M1: a takeover over an install that already has a complete pre-3.0.0 snapshot still
/// contends on `.migrate.lock`. While a restore holds it, the takeover refuses before it
/// stops, migrates or rewrites anything; once the restore releases it, the takeover runs.
#[test]
fn t11c_existing_snapshot_takeover_waits_for_a_restore_holding_migrate_lock() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(1160, exe, 11600);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let mk = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1160,
            Some(1),
            exe,
            11600,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };
    let db = tmp.path().join("data").join(DATABASE_NAME);
    let db_before = fs::read(&db).unwrap();

    // A restore on another thread holds the lock while the takeover runs.
    let root = tmp.path().to_path_buf();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let restore = std::thread::spawn(move || {
        let lock = cashpilot_backup::MigrateLock::try_acquire(&root).unwrap();
        held_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(lock);
    });
    held_rx.recv().unwrap();

    let blocked = takeover::run(&mk()).unwrap();
    assert_eq!(blocked.state, TakeoverState::Refused, "{blocked:?}");
    assert_eq!(blocked.reason, "restore_in_progress", "{blocked:?}");
    assert!(!blocked.migrated);
    assert!(blocked.stopped_pids.is_empty(), "nothing stopped");
    assert!(procs.signalled_pids().is_empty());
    assert_eq!(reg.write_count(), 0, "registration untouched");
    assert_eq!(fs::read(&db).unwrap(), db_before, "data root untouched");

    release_tx.send(()).unwrap();
    restore.join().unwrap();

    let done = takeover::run(&mk()).unwrap();
    assert_eq!(done.state, TakeoverState::Done, "{done:?}");
    assert!(done.migrated);
    assert_eq!(done.registration, RegistrationStatus::Rewritten);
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
    // The registration's own environment names the custom folder, so it provably
    // serves it (a bare registration alone could serve the APPDATA default instead).
    let reg = FakeRegistrar::with_2x(exe);
    *reg.current_content.lock().unwrap() = Some(format!(
        "2x:{exe} --daemon{REG_ENV_MARK}{}",
        custom_dir.display()
    ));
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
    assert_eq!(
        parse_windows_task_state("4").unwrap(),
        WindowsTaskState::Running
    );
    assert!(parse_windows_task_state("4").unwrap().is_running());
    assert_eq!(
        parse_windows_task_state("\u{feff}4\r\n").unwrap(),
        WindowsTaskState::Running
    );
    assert_eq!(
        parse_windows_task_state("3\r\n").unwrap(),
        WindowsTaskState::Ready
    );
    assert!(!parse_windows_task_state("3").unwrap().is_running());
    assert_eq!(
        parse_windows_task_state("2").unwrap(),
        WindowsTaskState::Queued
    );
    assert_eq!(
        parse_windows_task_state("1").unwrap(),
        WindowsTaskState::Disabled
    );
    assert_eq!(
        parse_windows_task_state("0").unwrap(),
        WindowsTaskState::Unknown
    );

    // Finding 12: anything outside numeric codes 0..=4 (empty, out-of-range, English,
    // or localized text) MUST return Err, never Unknown/false!
    assert!(parse_windows_task_state("").is_err());
    assert!(parse_windows_task_state("5").is_err());
    assert!(parse_windows_task_state("Running").is_err());
    assert!(parse_windows_task_state("Ready").is_err());
    assert!(parse_windows_task_state("Wird ausgeführt").is_err());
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
        let procs = FakeProcessTable::serving(tmp.path());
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
        assert!(
            out.detail.contains(exe)
                && out.detail.contains("quit all running CashPilot processes")
                && out.detail.contains("reopen CashPilot 4.0"),
            "same-path refusal must name path and recovery action, got: {}",
            out.detail
        );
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
        let procs = FakeProcessTable::serving(tmp.path());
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
        assert!(
            out.detail.contains(exe)
                && out
                    .detail
                    .contains("cannot verify identity of candidate process")
                && out.detail.contains("reopen CashPilot 4.0"),
            "unreadable-identity refusal must name path and recovery action, got: {}",
            out.detail
        );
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
    let cred_val = test_fixture_value("cred-c1b-1461");
    let ct =
        encrypt_column_value(&key, EncryptedColumn::CredentialsValue, cred_val.as_bytes()).unwrap();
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
            r#"{"version":1,"name":"pre-3.0.0","role":"desktop","sqlite_files":[],"files":{}}"#,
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

    // Case 4: Hash mismatch on an existing backup file -> refused `corrupt_backup`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
        fs::write(backup_dir.join("config.json"), b"{\"tampered\":true}").unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(1704, exe, 17004);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            1704,
            Some(1),
            exe,
            17004,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "corrupt_backup");
    }

    // Case 5 (Finding 15): Manifest entry escaping backup folder (`../` or absolute path) -> refused `corrupt_backup`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), false, Some(&key));
        let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
        fs::create_dir_all(&backup_dir).unwrap();
        let live_cfg_hash = sha256_file(&tmp.path().join("config.json"));
        let mut files = BTreeMap::new();
        files.insert("../../config.json".to_owned(), live_cfg_hash);
        let manifest = desktop_manifest(files);
        fs::write(
            backup_dir.join(BACKUP_MANIFEST_FILE),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            inspect_pre_300_backup(tmp.path()),
            BackupState::CorruptManifest(_)
        ));
    }
}

// ---------------------------------------------------------------------------
// c1b rework tests (Findings 1–15 + Mutation M5)
// ---------------------------------------------------------------------------

#[test]
fn f01_linux_deleted_exe_helper_is_stopped_and_unclassifiable_deleted_refuses() {
    let exe = "/usr/bin/cashpilot-desktop";

    // Subcase A: Linux 2.x helper whose binary was replaced on disk (`/usr/bin/cashpilot-desktop (deleted)`)
    // MUST be matched and stopped!
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive(2100, exe, 5000);
        procs.insert_alive(2101, "/usr/bin/cashpilot-desktop (deleted)", 1000);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            2100,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Done);
        assert_eq!(
            out.stopped_pids,
            vec![2101],
            "Linux (deleted) 2.x helper must be matched and stopped"
        );
    }

    // Subcase B: Unclassifiable bare ` (deleted)` path -> refuses `old_helper_alive`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive(2110, exe, 5000);
        procs.insert_alive(2111, " (deleted)", 1000);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::Linux,
            tmp.path(),
            None,
            &env,
            2110,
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
        assert_eq!(out.reason, "old_helper_alive");
        assert!(
            out.detail.contains("unclassifiable deleted executable")
                && out
                    .detail
                    .contains("quit any older CashPilot 2.x processes")
                && out.detail.contains("reopen CashPilot 4.0"),
            "deleted-exe refusal must give actionable recovery guidance, got: {}",
            out.detail
        );
        assert!(!out.migrated);
    }
}

#[test]
fn f02_live_os_process_probe_is_locale_and_tz_independent_and_not_argv0() {
    use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, probe_pid};
    use std::process::Command;

    #[cfg(unix)]
    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .env("TZ", "America/New_York")
        .env("LANG", "fr_FR.UTF-8")
        .spawn()
        .unwrap();
    #[cfg(windows)]
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Start-Sleep 30"])
        .spawn()
        .unwrap();

    let pid = child.id() as i32;
    // On Linux a start can return a moment before the child shows its own program.
    let LiveProcessProbe::Alive(this) = probe_pid(std::process::id() as i32) else {
        panic!("this program must be readable");
    };
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while matches!(probe_pid(pid), LiveProcessProbe::Alive(id) if id.exe_path == this.exe_path)
        && std::time::Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let p1 = probe_pid(pid);
    let p2 = probe_pid(pid);
    let _ = child.kill();
    let _ = child.wait();

    let (LiveProcessProbe::Alive(id1), LiveProcessProbe::Alive(id2)) = (p1, p2) else {
        panic!("live probe must identify spawned child");
    };
    assert_ne!(id1.exe_path, this.exe_path, "still this program");
    assert_eq!(id1.exe_path, id2.exe_path);
    assert_eq!(id1.create_time_ms, id2.create_time_ms);
    // Real Unix millisecond epoch timestamp (post-2020), never an arbitrary hash or 0.
    assert!(id1.create_time_ms > 1_577_836_800_000);
}

#[test]
fn f03_younger_unrecorded_3x_process_is_never_signalled() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    // Us (started at 5000)
    procs.insert_alive(2300, exe, 5000);
    // Younger 3.0 process (started at 5000 and 5001, NOT yet in 3x-processes.json!)
    procs.insert_alive(2301, exe, 5000);
    procs.insert_alive(2302, exe, 5001);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        2300,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert!(
        procs.signalled_pids().is_empty(),
        "processes started at or after our own start time must NEVER be signalled"
    );
}

#[test]
fn f04_corrupt_3x_processes_json_and_unreadable_own_start_time_refuse_old_helper_alive() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // Subcase A: Corrupt 3x-processes.json refuses `old_helper_alive` and never kills recorded window.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join(PROCESSES_3X_FILE), b"{truncated json").unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(2400, exe, 5000);
        procs.insert_alive(2401, exe, 4000); // live 3.0 window
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            2400,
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
        assert_eq!(out.reason, "old_helper_alive");
        assert!(procs.signalled_pids().is_empty());
        assert!(!out.migrated);
    }

    // Subcase B: Unreadable own start time (`0`) refuses `old_helper_alive`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            2410,
            Some(1),
            exe,
            0, // unreadable!
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "old_helper_alive");
        assert!(!out.migrated);
    }
}

#[test]
fn f05_daemon_refusal_backs_off_without_rapid_restart_storm() {
    let mut sleeps = Vec::new();
    let mut count = 0usize;
    let res = run_daemon_with_backoff(
        || {
            count += 1;
            if count <= 4 {
                Ok(takeover::TakeoverOutcome {
                    state: TakeoverState::Refused,
                    reason: "backup_missing".to_owned(),
                    detail: "waiting for backup".to_owned(),
                    registration: RegistrationStatus::Unchanged,
                    migrated: false,
                    stopped_pids: Vec::new(),
                    undecryptable_rows: 0,
                })
            } else {
                Ok(takeover::TakeoverOutcome {
                    state: TakeoverState::Done,
                    reason: "ok".to_owned(),
                    detail: String::new(),
                    registration: RegistrationStatus::Rewritten,
                    migrated: true,
                    stopped_pids: Vec::new(),
                    undecryptable_rows: 0,
                })
            }
        },
        |d| sleeps.push(d.as_secs()),
        Some(10),
    );
    assert!(res.is_ok());
    assert_eq!(sleeps, DAEMON_REFUSAL_BACKOFF_SECS);
}

#[test]
fn f06_waiter_ignores_stale_refused_and_sees_pending_immediately() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/local/bin/cashpilot-desktop";

    // Write a STALE `refused` record from an earlier run (at_ms = 1_600_000_000_000).
    let stale_rec = TakeoverRecord {
        state: TakeoverState::Refused,
        reason: "backup_missing".to_owned(),
        detail: "old refusal".to_owned(),
        at: "2026-12-14T10:00:00Z".to_owned(),
        at_ms: Some(1_600_000_000_000),
        registration: RegistrationStatus::Unchanged,
        generation: None,
        undecryptable_rows: 0,
    };
    fs::write(
        tmp.path().join(TAKEOVER_STATE_REL),
        serde_json::to_vec(&stale_rec).unwrap(),
    )
    .unwrap();

    // Hold `.takeover.lock` on main thread while second thread enters `wait_for_lock_holder`.
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(tmp.path().join(TAKEOVER_LOCK_FILE))
        .unwrap();
    lock_file.try_lock().unwrap();

    let app_dir = tmp.path().to_path_buf();
    let kc = Arc::new(FakeKeychain::with_master_key(&key));
    let procs = Arc::new(FakeProcessTable::default());
    procs.insert_alive(2600, exe, 26000);
    let reg = Arc::new(FakeRegistrar::with_2x(exe));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let clock = Arc::new(FakeClock::real_sleep().with_sleep_notify(entered_tx));

    let dir_t = app_dir.clone();
    let kc_t = kc.clone();
    let procs_t = procs.clone();
    let reg_t = reg.clone();
    let clock_t = clock.clone();

    let handle = std::thread::spawn(move || {
        let env = BTreeMap::new();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            &dir_t,
            None,
            &env,
            2600,
            Some(1),
            exe,
            26000,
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

    // Wait until the waiter has entered the wait loop after checking the stale `refused` record.
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("waiter must enter the lock-wait loop and ignore stale `refused`");
    assert!(
        !handle.is_finished(),
        "waiter must ignore stale `refused` written before its wait began"
    );

    // Holder now finishes with a fresh `done` timestamp >= wait_started_ms.
    let fresh_done = TakeoverRecord {
        state: TakeoverState::Done,
        reason: "ok".to_owned(),
        detail: String::new(),
        at: "2026-12-14T16:00:01Z".to_owned(),
        at_ms: Some(clock.now_ms() + 100),
        registration: RegistrationStatus::Rewritten,
        generation: None,
        undecryptable_rows: 0,
    };
    publish_record_atomically(&app_dir.join(TAKEOVER_STATE_REL), &fresh_done);
    let _ = lock_file.unlock();
    drop(lock_file);

    let out = handle.join().unwrap().unwrap();
    assert_eq!(out.state, TakeoverState::Done);
}

#[test]
fn f07_registrar_io_error_refuses_instead_of_returning_none() {
    let tmp = TempDir::new().unwrap();
    // Directory path where a plist/unit file is expected -> IO error (EISDIR), NOT Ok(None)!
    let dir_as_file = tmp.path().join("not-a-file");
    fs::create_dir(&dir_as_file).unwrap();
    assert!(macos_registered_exe_from_path(&dir_as_file).is_err());
    assert!(linux_registered_exe_from_path(&dir_as_file).is_err());
    // Missing file -> Ok(None).
    assert_eq!(
        macos_registered_exe_from_path(&tmp.path().join("missing.plist")).unwrap(),
        None
    );
    assert_eq!(
        linux_registered_exe_from_path(&tmp.path().join("missing.service")).unwrap(),
        None
    );

    // Registrar read failure during Step 6 refuses `old_helper_alive` and never migrates.
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(2700, exe, 5000);
    let reg = FakeRegistrar::failing_read("EACCES reading LaunchAgent plist");
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        2700,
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
    assert_eq!(out.reason, "old_helper_alive");
    assert!(!out.migrated);
}

#[test]
fn f08_windows_access_denied_candidate_basename_refuses_old_helper_alive() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = r"C:\Program Files\CashPilot\CashPilotClub.exe";

    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(2800, exe, 5000);
    // Unrelated inaccessible system process -> ignored.
    procs.insert_unreadable(4, Some("System"), "ACCESS_DENIED");
    // Inaccessible candidate matching our exe basename (case-insensitive) -> MUST refuse!
    procs.insert_unreadable(2801, Some("cashpilotclub.exe"), "ACCESS_DENIED");
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Windows,
        tmp.path(),
        None,
        &env,
        2800,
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
    assert_eq!(out.reason, "old_helper_alive");
    assert!(!out.migrated);
}

#[test]
fn f11_windows_task_xml_exact_command_and_args_with_xml_unescape() {
    let xml_extra_arg = r#"<Task><Actions><Exec>
        <Command>C:\Program Files\CashPilot\CashPilotClub.exe</Command>
        <Arguments>--daemon --data-dir C:\old</Arguments>
    </Exec></Actions></Task>"#;
    // Substring match would falsely accept `--daemon`; exact comparison must reject!
    assert!(!windows_task_xml_matches(
        xml_extra_arg,
        r"C:\Program Files\CashPilot\CashPilotClub.exe",
        &["--daemon".to_owned()],
    ));

    // XML-escaped `&amp;` in path must match exact unescaped command and args!
    let xml_amp = r#"<Task><Actions><Exec>
        <Command>C:\Users\R&amp;D\CashPilotClub.exe</Command>
        <Arguments>--daemon --data-dir &quot;C:\Users\R&amp;D\My Data&quot;</Arguments>
    </Exec></Actions></Task>"#;
    assert!(windows_task_xml_matches(
        xml_amp,
        r"C:\Users\R&D\CashPilotClub.exe",
        &[
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            r"C:\Users\R&D\My Data".to_owned(),
        ],
    ));
}

#[test]
fn f13_real_free_disk_space_preflight_refuses_low_space_and_query_error() {
    let tmp = TempDir::new().unwrap();
    // Real OS volume query works on the temp directory.
    assert!(available_disk_space(tmp.path()).unwrap() > 0);

    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(3300, exe, 5000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    // Insufficient free disk space (1 KiB) -> refuses `insufficient_disk_space`.
    let ctx_low = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        3300,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Ok(1024));
    let out_low = takeover::run(&ctx_low).unwrap();
    assert_eq!(out_low.state, TakeoverState::Refused);
    assert_eq!(out_low.reason, "insufficient_disk_space");

    // Failed disk space query -> fails closed with `insufficient_disk_space`.
    let ctx_err = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        3300,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_free_disk_bytes(Err("statvfs EIO".to_owned()));
    let out_err = takeover::run(&ctx_err).unwrap();
    assert_eq!(out_err.state, TakeoverState::Refused);
    assert_eq!(out_err.reason, "insufficient_disk_space");
}

#[test]
fn f15_low_items_unescape_and_second_copy_does_not_repoint_registration() {
    // 1. Plist XML unescape (`&amp;`) & systemd quote unescape (`\"`).
    let plist = "<plist><dict><key>ProgramArguments</key><array><string>/Applications/R&amp;D/CashPilot</string></array></dict></plist>";
    assert_eq!(
        extract_plist_first_program_arg(plist).as_deref(),
        Some("/Applications/R&D/CashPilot")
    );
    let unit = "[Service]\nExecStart=\"/opt/My \\\"App\\\"/cashpilot\" --daemon\n";
    assert_eq!(
        extract_systemd_exec_start(unit).as_deref(),
        Some(r#"/opt/My "App"/cashpilot"#)
    );

    // 2. Second app copy started when takeover is already `done` must NOT re-point registration!
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let primary_exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let second_copy = "/Users/dev/Downloads/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(3500, primary_exe, 5000);
    let reg = FakeRegistrar::with_2x(primary_exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx1 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        3500,
        Some(1),
        primary_exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    assert_eq!(takeover::run(&ctx1).unwrap().state, TakeoverState::Done);
    assert_eq!(reg.write_count(), 1);

    // Now launch a second copy from Downloads: must NOT rewrite registration!
    let ctx2 = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        3501,
        Some(1),
        second_copy,
        5001,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out2 = takeover::run(&ctx2).unwrap();
    assert_eq!(out2.state, TakeoverState::Done);
    assert_eq!(out2.registration, RegistrationStatus::Unchanged);
    assert_eq!(reg.write_count(), 1, "second copy must not re-point helper");
}

#[test]
fn m5_first_scan_and_presignal_reread_guards_proven_independently() {
    // Custom ProcessTable that:
    // - Counts probes per PID: PID 4001 is ALREADY recorded before scan -> Guard A (first scan)
    //   must skip it after 1 probe (proving Guard A independently; mutating Guard A -> false
    //   causes a 2nd probe!).
    // - PID 4002 is NOT recorded when the pre-fence scan or the Step 6 scan reads the list.
    //   It records itself while the Step 6 scan probes it (its 2nd probe: the pre-fence scan
    //   is the 1st), after Step 6 took its snapshot of the list. Guard B (the pre-signal
    //   re-read) is then the only check that can see the record, so it must catch it and
    //   NOT signal it.
    struct M5ProcessTable {
        helper_env: BTreeMap<String, String>,
        app_dir: PathBuf,
        exe: String,
        probes_4001: AtomicUsize,
        probes_4002: AtomicUsize,
        signals: Mutex<Vec<u32>>,
    }

    impl ProcessTable for M5ProcessTable {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![4000, 4001, 4002])
        }

        fn probe(&self, pid: u32) -> ProcProbe {
            match pid {
                4000 => ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 5000,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    env_known: true,
                    env_vars: self.helper_env.clone(),
                }),
                4001 => {
                    self.probes_4001.fetch_add(1, Ordering::SeqCst);
                    ProcProbe::Alive(ProcIdentity {
                        exe_path: self.exe.clone(),
                        start_time_ms: 4000,
                        role: ObservedProcessRole::Daemon,
                        argv_known: true,
                        data_dir: None,
                        env_known: true,
                        env_vars: self.helper_env.clone(),
                    })
                }
                4002 => {
                    // Publish the record during the Step 6 scan, after its snapshot.
                    let n = self.probes_4002.fetch_add(1, Ordering::SeqCst) + 1;
                    let list_path = self.app_dir.join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE);
                    let recorded = fs::read_to_string(&list_path).unwrap_or_default();
                    assert_eq!(
                        recorded.contains("4002"),
                        n > 2,
                        "4002 must stay unrecorded until the Step 6 scan probes it (probe {n})"
                    );
                    if n == 2 {
                        fs::write(
                        list_path,
                        r#"{"entries":[{"pid":4000,"startTimeMs":5000},{"pid":4001,"startTimeMs":4000},{"pid":4002,"startTimeMs":4500}]}"#,
                        )
                        .unwrap();
                    }
                    ProcProbe::Alive(ProcIdentity {
                        exe_path: self.exe.clone(),
                        start_time_ms: 4500,
                        role: ObservedProcessRole::Daemon,
                        argv_known: true,
                        data_dir: None,
                        env_known: true,
                        env_vars: self.helper_env.clone(),
                    })
                }
                _ => ProcProbe::Gone,
            }
        }

        fn signal(&self, pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push(pid);
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // Pre-seed 4001 as recorded BEFORE takeover starts; 4002 is NOT yet recorded.
    let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join(PROCESSES_3X_FILE),
        r#"{"entries":[{"pid":4001,"startTimeMs":4000}]}"#,
    )
    .unwrap();

    let procs = M5ProcessTable {
        helper_env: env_serving(tmp.path()),
        app_dir: tmp.path().to_path_buf(),
        exe: exe.to_owned(),
        probes_4001: AtomicUsize::new(0),
        probes_4002: AtomicUsize::new(0),
        signals: Mutex::new(Vec::new()),
    };
    let env = BTreeMap::new();
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        4000,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    // Neither 4001 nor 4002 was signalled (proves Guard B catches 4002!).
    assert!(procs.signals.lock().unwrap().is_empty());
    // 4001 was probed: 1x during record_self_process prune + 1x in the pre-fence scan +
    // 1x in the Step 6 scan + 1x in re-scan = 4 total (NOT 5x! If Guard A is mutated to
    // false, the Step 6 scan falls through to the pre-signal re-probe -> 5x!).
    assert_eq!(
        procs.probes_4001.load(Ordering::SeqCst),
        4,
        "Guard A must skip already-recorded 4001 without pre-signal re-probe (kills M5)"
    );
    // 4002 reached the pre-signal probe (its 3rd) after publishing on its 2nd.
    assert!(
        procs.probes_4002.load(Ordering::SeqCst) >= 3,
        "4002 must reach the pre-signal probe, got {} probes",
        procs.probes_4002.load(Ordering::SeqCst)
    );
}

// ---------------------------------------------------------------------------
// c1b SHIP-WITH-FIXES tests (N1, N2, N4)
// ---------------------------------------------------------------------------

#[test]
fn n1_relaunched_2x_helper_at_different_path_refuses_old_helper_alive() {
    // Repro for N1: registered 2.x exe is `.../CashPilot-2.3.0/...`, own 3.0 exe is
    // `.../CashPilot-3.0.0/...`. When Step 6 signals the old 2.3.0 helper, its OS
    // supervisor immediately relaunches the 2.3.0 exe with a NEW pid and
    // start_time_ms >= own_start_time_ms. Takeover MUST refuse `old_helper_alive`
    // and MUST NOT migrate!
    struct Relaunching2xTable {
        helper_env: BTreeMap<String, String>,
        own_exe: String,
        old_exe: String,
        own_start: i64,
        state: Mutex<BTreeMap<u32, (String, i64)>>,
        next_pid: AtomicU64,
    }

    impl ProcessTable for Relaunching2xTable {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(self.state.lock().unwrap().keys().copied().collect())
        }

        fn probe(&self, pid: u32) -> ProcProbe {
            match self.state.lock().unwrap().get(&pid) {
                Some((exe, st)) => ProcProbe::Alive(ProcIdentity {
                    exe_path: exe.clone(),
                    start_time_ms: *st,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    env_known: true,
                    env_vars: self.helper_env.clone(),
                }),
                None => ProcProbe::Gone,
            }
        }

        fn signal(&self, pid: u32, _sig: StopSignal) -> Result<(), String> {
            let mut g = self.state.lock().unwrap();
            if let Some((exe, _)) = g.remove(&pid)
                && exe == self.old_exe
            {
                // Supervisor immediately relaunches the 2.3.0 binary with start_time >= own_start!
                let new_pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
                g.insert(new_pid, (self.old_exe.clone(), self.own_start + 50));
            }
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
    let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

    let old_exe = "/Applications/CashPilot-2.3.0/CashPilotClub";
    let own_exe = "/Applications/CashPilot-3.0.0/CashPilotClub";
    let mut initial = BTreeMap::new();
    initial.insert(5100, (own_exe.to_owned(), 5000));
    initial.insert(5101, (old_exe.to_owned(), 1000));
    let procs = Relaunching2xTable {
        helper_env: env_serving(tmp.path()),
        own_exe: own_exe.to_owned(),
        old_exe: old_exe.to_owned(),
        own_start: 5000,
        state: Mutex::new(initial),
        next_pid: AtomicU64::new(5200),
    };
    let _ = &procs.own_exe;

    let env = BTreeMap::new();
    let reg = FakeRegistrar::with_2x(old_exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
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
    assert!(
        out.detail.contains(old_exe)
            && out.detail.contains("quit CashPilot 2.x")
            && out
                .detail
                .contains("login item / systemd unit / scheduled task"),
        "refusal detail must be actionable and name the registered path, got: {}",
        out.detail
    );
    assert!(
        !out.migrated,
        "must NOT migrate while relaunched 2.x helper runs"
    );
    assert_eq!(
        fs::read(tmp.path().join("config.json")).unwrap(),
        cfg_before
    );
    assert_eq!(
        fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
        db_before
    );
}

#[test]
fn n1_first_scan_stops_younger_2x_helper_at_different_path() {
    // Covers the N1 first-scan site on its own: a 2.x helper at a DIFFERENT path
    // with `start_time_ms >= own_start_time_ms` that exits cleanly on signal (does NOT
    // relaunch). Reverting ONLY the first-scan `&& same_path(...)` guard skips stopping
    // it in the first scan, leaving it alive for the re-scan which then refuses
    // `old_helper_alive` instead of completing with `Done`.
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let old_exe = "/Applications/CashPilot-2.3.0.app/Contents/MacOS/CashPilotClub";
    let own_exe = "/Applications/CashPilot-3.0.0.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::serving(tmp.path());
    procs.insert_alive(5150, own_exe, 5000);
    // Younger 2.x helper at a different path (start_time_ms 5100 >= own 5000)
    // that exits cleanly when signalled.
    procs.insert_alive(5151, old_exe, 5100);
    let reg = FakeRegistrar::with_2x(old_exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5150,
        Some(1),
        own_exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "first scan must stop younger 2.x helper at different path so takeover succeeds, got: {} ({})",
        out.reason,
        out.detail
    );
    assert_eq!(out.stopped_pids, vec![5151]);
}

#[test]
fn n2_corrupt_3x_processes_never_overwrites_done_or_takeover_json_outside_lock() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // Case A: takeover.json is ALREADY `done`, and 3x-processes.json is corrupt.
    // Must stay `done` (self-record error is only a warning) and NEVER overwrite takeover.json!
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(5200, exe, 5000);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx1 = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            5200,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        assert_eq!(takeover::run(&ctx1).unwrap().state, TakeoverState::Done);
        let done_bytes = fs::read(tmp.path().join(TAKEOVER_STATE_REL)).unwrap();

        // Corrupt 3x-processes.json AFTER takeover is done.
        fs::write(
            tmp.path().join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE),
            b"{corrupt",
        )
        .unwrap();

        let out2 = takeover::run(&ctx1).unwrap();
        assert_eq!(
            out2.state,
            TakeoverState::Done,
            "corrupt 3x-processes.json after Done must NOT turn takeover into Refused"
        );
        assert_eq!(
            fs::read(tmp.path().join(TAKEOVER_STATE_REL)).unwrap(),
            done_bytes,
            "takeover.json must not be overwritten when already Done"
        );
    }

    // Case B: takeover.json is NOT done (absent), and 3x-processes.json is corrupt.
    // Must refuse `old_helper_alive` naming 3x-processes.json and safe repair,
    // and MUST NOT write/overwrite takeover.json outside `.takeover.lock`!
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join(PROCESSES_3X_FILE), b"{corrupt").unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        procs.insert_alive(5210, exe, 5000);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            5210,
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
        assert_eq!(out.reason, "old_helper_alive");
        let expected_abs = run_dir.join(PROCESSES_3X_FILE);
        let expected_abs_str = expected_abs.display().to_string();
        let expected_repair = format!("remove {expected_abs_str} and restart");
        assert!(
            expected_abs.is_absolute() && out.detail.contains(&expected_repair),
            "refusal detail must contain `{expected_repair}`, got: {}",
            out.detail
        );
        assert!(
            !tmp.path().join(TAKEOVER_STATE_REL).exists(),
            "must NOT write takeover.json outside .takeover.lock"
        );
    }
}

#[test]
fn n4_macos_probe_returns_real_exe_not_argv0() {
    #[cfg(unix)]
    {
        use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, probe_pid};
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let mut child = Command::new("/bin/sleep")
            .arg0("/tmp/i-am-argv0")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        // Linux wakes the parent a moment before it shows the new program of the child.
        // Until then the child has the path of this test.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let probed = loop {
            let probed = probe_pid(pid);
            let is_there =
                matches!(&probed, LiveProcessProbe::Alive(id) if id.exe_path.ends_with("/sleep"));
            if is_there || std::time::Instant::now() >= until {
                break probed;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let _ = child.kill();
        let _ = child.wait();

        let LiveProcessProbe::Alive(id) = probed else {
            panic!("expected Alive for spawned /bin/sleep, got {probed:?}");
        };
        assert_ne!(
            id.exe_path, "/tmp/i-am-argv0",
            "probe must return real executable path, never argv[0]"
        );
        assert!(
            id.exe_path.ends_with("/sleep"),
            "expected real /bin/sleep path, got {}",
            id.exe_path
        );
    }
}

#[test]
fn n4_pending_written_immediately_on_lock_acquisition() {
    // Observe `data/takeover.json` inside `registrar.registered_exe()` (called in Step 6,
    // before Step 7/8) to prove `pending` was written immediately when `.takeover.lock` was taken.
    struct PendingObservingRegistrar {
        app_dir: PathBuf,
        exe: String,
        saw_pending: Mutex<bool>,
    }

    impl HelperRegistrar for PendingObservingRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            if let Some(rec) = read_takeover_record(&self.app_dir)
                && rec.state == TakeoverState::Pending
            {
                *self.saw_pending.lock().unwrap() = true;
            }
            Ok(Some(self.exe.clone()))
        }

        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Rewritten)
        }
    }

    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/usr/bin/cashpilot-desktop";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(5400, exe, 5000);
    let reg = PendingObservingRegistrar {
        app_dir: tmp.path().to_path_buf(),
        exe: exe.to_owned(),
        saw_pending: Mutex::new(false),
    };
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        tmp.path(),
        None,
        &env,
        5400,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done);
    assert!(
        *reg.saw_pending.lock().unwrap(),
        "takeover.json must be `pending` immediately after lock acquisition"
    );
}

#[test]
fn go_240_fixture_takeover_preflight_migrate_reopen_and_restore() {
    let fixture = include_bytes!("../../../compat/fixtures/desktop-240/cashpilot-desktop.db");
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path();
    let data_dir = app_dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let db_path = data_dir.join(DATABASE_NAME);
    fs::write(&db_path, fixture).unwrap();
    fs::write(
        app_dir.join("config.json"),
        r#"{"deviceName":"go-desktop-240","serverUrl":"https://api.example.com"}"#,
    )
    .unwrap();
    write_helper_record(
        app_dir,
        &HelperRecord {
            version: "2.4.0".to_owned(),
            exe: "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub".to_owned(),
            pid: 99999,
            started: 1_700_000_000,
        },
    )
    .unwrap();
    add_complete_backup(app_dir);

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(6100, exe, 5000);
    let reg = FakeRegistrar::with_2x(exe);
    let key = generate_master_key();
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();

    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::MacOs,
        app_dir,
        None,
        &env,
        6100,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );

    let schema_ro = |db: &Path| {
        let conn = rusqlite::Connection::open_with_flags(
            db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let mut stmt = conn
            .prepare("SELECT type, name, IFNULL(sql, '') FROM sqlite_master ORDER BY type, name")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<std::collections::BTreeSet<(String, String, String)>, _>>()
            .unwrap()
    };
    let fixture_schema = schema_ro(&db_path);

    // 1. Preflight + takeover migration succeed on the real Go 2.4.0 fixture.
    let out = takeover::run(&ctx).unwrap();
    // The Go 2.4.0 file already carries the whole account layout, so takeover's
    // migration leaves the schema as it was, apart from the Rust-only Secure VM
    // instance column it appends to securevm_placements. Prove it read-only, and
    // validate the migrated file read-only too, before any second schema writer
    // opens it.
    let migrated_schema: std::collections::BTreeSet<(String, String, String)> = fixture_schema
        .iter()
        .map(|(kind, name, sql)| {
            let sql = if kind == "table" && name == "securevm_placements" {
                let (head, tail) = sql.rsplit_once(')').unwrap();
                format!("{head}, instance_id TEXT NOT NULL DEFAULT 'default'){tail}")
            } else {
                sql.clone()
            };
            (kind.clone(), name.clone(), sql)
        })
        .collect();
    assert_ne!(migrated_schema, fixture_schema);
    assert_eq!(schema_ro(&db_path), migrated_schema);
    {
        let conn = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        Store::validate_accounts_readonly(&conn).unwrap();
    }
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "Go 2.4.0 fixture must pass takeover preflight and migrate, got: {out:?}"
    );

    // 2. Verify both accounts' obligation clocks and the late Secure VM sweep survived.
    let read_state = |dir: &Path| {
        let conn = rusqlite::Connection::open_with_flags(
            dir.join(DATABASE_NAME),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT slug, rule, account_id, anchor_at, anchor_censored
                 FROM obligation_anchors ORDER BY account_id",
            )
            .unwrap();
        let anchors: Vec<(String, String, String, Option<String>, i64)> = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let sweep: (String, i64, String) = conn
            .query_row(
                "SELECT install_id, done, late FROM securevm_sweeps WHERE install_id='install-240-fixture'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        drop(stmt);
        (anchors, sweep)
    };

    let expected_anchors = vec![
        (
            "alpha-service".to_owned(),
            "monthly-checkin".to_owned(),
            "acct-alpha".to_owned(),
            Some("2026-01-10".to_owned()),
            0,
        ),
        (
            "alpha-service".to_owned(),
            "monthly-checkin".to_owned(),
            "acct-beta".to_owned(),
            Some("2026-02-14".to_owned()),
            1,
        ),
    ];
    let expected_sweep = (
        "install-240-fixture".to_owned(),
        1,
        r#"["late-earner"]"#.to_owned(),
    );

    let (anchors, sweep) = read_state(&data_dir);
    assert_eq!(anchors, expected_anchors);
    assert_eq!(sweep, expected_sweep);

    // 3. Reopen (second start after Done) succeeds and preserves both clocks and the late sweep.
    let out2 = takeover::run(&ctx).unwrap();
    assert_eq!(out2.state, TakeoverState::Done);
    let (anchors2, sweep2) = read_state(&data_dir);
    assert_eq!(anchors2, expected_anchors);
    assert_eq!(sweep2, expected_sweep);
    // A writable reopen, as a separate step, keeps them too.
    Store::open_with_accounts(&data_dir)
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(
        read_state(&data_dir),
        (expected_anchors.clone(), expected_sweep.clone())
    );

    // 4. Restore in c1b: c1b itself has no automated restore CLI yet (c2 adds backup
    //    writing and restore on top of `backup::pre_upgrade`). Copying the closed DB
    //    back from the verified `backups/pre-3.0.0` snapshot restores the original
    //    Go 2.4.0 database byte for byte and passes read-only preflight again.
    let backup_db = app_dir
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join("data")
        .join(DATABASE_NAME);
    assert_eq!(
        inspect_pre_300_backup(app_dir),
        BackupState::Complete,
        "pre-takeover backup must remain intact and complete after takeover"
    );
    let restored_dir = TempDir::new().unwrap();
    let restored_db = restored_dir.path().join(DATABASE_NAME);
    fs::copy(&backup_db, &restored_db).unwrap();
    // L8: Compare the restored DB against the deterministic SHA-256 committed in this test
    // (not just a copy of `fixture` against itself), so corruption or drift fails loudly.
    const EXPECTED_GO_240_FIXTURE_SHA256: &str =
        "9c643a26a78ec2034107bafb641556fd235bcef0b3edc31c206b3cff3b8c2e50";
    let restored_bytes = fs::read(&restored_db).unwrap();
    let restored_sha256 = format!("{:x}", Sha256::digest(&restored_bytes));
    assert_eq!(
        restored_sha256, EXPECTED_GO_240_FIXTURE_SHA256,
        "restored pre-takeover DB must match the committed Go 2.4.0 fixture SHA-256"
    );
    assert_eq!(
        restored_bytes, fixture,
        "restored pre-takeover DB must match original Go 2.4.0 fixture byte for byte"
    );
    let ro = rusqlite::Connection::open_with_flags(
        &restored_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    Store::validate_accounts_readonly(&ro).unwrap();
}

#[test]
fn x13_window_vs_daemon_role_preservation_and_refusal() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // Case 1 (M2): Same-path legacy 2.x window + genuine registered 2.x daemon.
    // Takeover MUST refuse BEFORE stopping ANY helper when a live unrecorded
    // Window/Unknown/Other process exists. Once the window exits, retry stops
    // the daemon and completes takeover.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive_with_role(7000, exe, 5000, ObservedProcessRole::Daemon);
        procs.insert_alive_with_role(7001, exe, 1000, ObservedProcessRole::Daemon);
        procs.insert_alive_with_role(7002, exe, 1000, ObservedProcessRole::Window);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            7000,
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
        assert_eq!(out.reason, "old_helper_alive");
        assert!(
            out.detail.contains("window") && out.detail.contains("quit CashPilot 2.x"),
            "refusal detail should tell the user to quit CashPilot 2.x: {}",
            out.detail
        );
        let signalled = procs.signalled_pids();
        assert!(
            signalled.is_empty(),
            "M2: must refuse BEFORE stopping any helper when a legacy window is alive, got: {signalled:?}"
        );
        assert_eq!(
            fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
            db_before,
            "DB must stay untouched while legacy window is still running"
        );

        // Once the legacy window exits safely, retry stops the 2.x daemon and succeeds.
        procs.procs.lock().unwrap().remove(&7002);
        let out2 = takeover::run(&ctx).unwrap();
        assert_eq!(out2.state, TakeoverState::Done);
        assert!(
            procs.signalled_pids().iter().any(|(pid, _)| *pid == 7001),
            "genuine 2.x daemon (7001) must be stopped once window is gone"
        );
    }

    // Case 2: Uncertain-role process (`Unknown`) on same exe path.
    // Must NEVER be signalled, and takeover MUST refuse with `old_helper_alive`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive_with_role(7100, exe, 5000, ObservedProcessRole::Daemon);
        procs.insert_alive_with_role(7101, exe, 1000, ObservedProcessRole::Unknown);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            7100,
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
        assert_eq!(out.reason, "old_helper_alive");
        assert!(
            procs.signalled_pids().is_empty(),
            "uncertain-role process (7101) must NEVER be signalled"
        );
        assert_eq!(
            fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
            db_before,
            "DB must stay untouched when a same-path process role is uncertain"
        );
    }

    // Case 3: Recorded 3.0 window on same exe path is preserved and takeover succeeds.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let run_dir = tmp.path().join(TAKEOVER_RUN_DIR);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(
            run_dir.join(PROCESSES_3X_FILE),
            r#"{"entries":[{"pid":7202,"startTimeMs":4500}]}"#,
        )
        .unwrap();

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive_with_role(7200, exe, 5000, ObservedProcessRole::Daemon);
        procs.insert_alive_with_role(7202, exe, 4500, ObservedProcessRole::Window);
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            7200,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Done);
        assert!(
            procs.signalled_pids().is_empty(),
            "recorded 3.0 window (7202) must NEVER be signalled"
        );
    }

    // Case 4 (H1 + L1): TargetOs::Windows with an Unknown-role same-path process
    // refuses with `old_helper_alive`, 0 signals, and names the Windows system tray icon.
    {
        let win_exe = r"C:\Program Files\CashPilot\CashPilot.exe";
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));

        let env = BTreeMap::new();
        let procs = FakeProcessTable::serving(tmp.path());
        procs.insert_alive_with_role(7300, win_exe, 5000, ObservedProcessRole::Daemon);
        procs.insert_alive_with_role(7301, win_exe, 1000, ObservedProcessRole::Unknown);
        let reg = FakeRegistrar::with_2x(win_exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();

        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::Windows,
            tmp.path(),
            None,
            &env,
            7300,
            Some(1),
            win_exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "old_helper_alive");
        assert!(
            out.detail.contains("system tray icon"),
            "Windows refusal must name the system tray icon: {}",
            out.detail
        );
        assert!(
            procs.signalled_pids().is_empty(),
            "Windows Unknown-role process must NEVER be signalled"
        );
    }
}

#[test]
fn x13_role_rechecks_before_sigterm_and_sigkill() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // Fake process table whose target PID reports `Daemon` for the first `flip_after_probes`
    // probes, then flips to `Window`, and ignores Term so Kill is reached when `flip_after_probes > 2`.
    struct FlippingRoleProcs {
        helper_env: BTreeMap<String, String>,
        target_pid: u32,
        exe: String,
        flip_after_probes: usize,
        probe_count: AtomicUsize,
        signals: std::sync::Mutex<Vec<(u32, StopSignal)>>,
    }

    impl ProcessTable for FlippingRoleProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![self.target_pid])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid != self.target_pid {
                return ProcProbe::Gone;
            }
            let n = self.probe_count.fetch_add(1, Ordering::SeqCst);
            let role = if n < self.flip_after_probes {
                ObservedProcessRole::Daemon
            } else {
                ObservedProcessRole::Window
            };
            ProcProbe::Alive(ProcIdentity {
                exe_path: self.exe.clone(),
                start_time_ms: 1000,
                role,
                argv_known: true,
                data_dir: None,
                env_known: true,
                env_vars: self.helper_env.clone(),
            })
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            Ok(())
        }
    }

    // Subcase A: Role stays Daemon through pre-fence scan (probe 0) and Step 6 scan (probe 1),
    // then flips to Window on the pre-SIGTERM recheck (probe 2). Neither Term nor Kill may be sent.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let env = BTreeMap::new();
        let procs = FlippingRoleProcs {
            helper_env: env_serving(tmp.path()),
            target_pid: 7401,
            exe: exe.to_owned(),
            flip_after_probes: 2,
            probe_count: AtomicUsize::new(0),
            signals: std::sync::Mutex::new(Vec::new()),
        };
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            7400,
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
        assert_eq!(out.reason, "old_helper_alive");
        assert!(
            procs.probe_count.load(Ordering::SeqCst) >= 3,
            "expected pre-fence, Step 6, and pre-SIGTERM recheck probes, got {}",
            procs.probe_count.load(Ordering::SeqCst)
        );
        assert!(
            procs.signals.lock().unwrap().is_empty(),
            "L3: must not send SIGTERM when role flips at pre-SIGTERM recheck, got: {:?}",
            procs.signals.lock().unwrap()
        );
    }

    // Subcase B: Role stays Daemon through pre-SIGTERM and graceful wait, then flips right before SIGKILL.
    // SIGTERM is sent, SIGKILL must NOT be sent, and takeover refuses with `old_helper_alive`.
    {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let env = BTreeMap::new();
        // With stop_timeout = 10ms and poll_interval = 10ms:
        // probe 0: pre-stop scan (Daemon)
        // probe 1: pre-SIGTERM re-check (Daemon) -> sends Term
        // probe 2: graceful wait poll 1 (Daemon) -> elapsed >= 10ms -> breaks
        // probe 3: pre-SIGKILL re-check (Window!) -> must NOT send Kill!
        let procs = FlippingRoleProcs {
            helper_env: env_serving(tmp.path()),
            target_pid: 7402,
            exe: exe.to_owned(),
            flip_after_probes: 3,
            probe_count: AtomicUsize::new(0),
            signals: std::sync::Mutex::new(Vec::new()),
        };
        let reg = FakeRegistrar::with_2x(exe);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            7400,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_secs(1),
            Duration::from_millis(10),
            Duration::from_millis(10),
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused);
        assert_eq!(out.reason, "old_helper_alive");
        let sigs = procs.signals.lock().unwrap().clone();
        assert!(
            sigs.iter().any(|(_, s)| *s == StopSignal::Term),
            "expected Term before graceful wait, got: {sigs:?}"
        );
        assert!(
            !sigs.iter().any(|(_, s)| *s == StopSignal::Kill),
            "L3: must not send SIGKILL when role flips before SIGKILL, got: {sigs:?}"
        );
    }
}

#[test]
fn x13_classify_process_argv_and_live_probe_role() {
    use cashpilot_desktop_runtime::process_probe::classify_process_argv;

    assert_eq!(
        classify_process_argv::<&str>(&[]),
        ObservedProcessRole::Unknown
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "-daemon", "--data-dir", "/tmp/d"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=true"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=false"]),
        ObservedProcessRole::Window
    );
    // M1: Match Go's flag.NewFlagSet(ContinueOnError) + strconv.ParseBool exactly.
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "-psn_0_1", "--daemon"]),
        ObservedProcessRole::Window,
        "undefined flag -psn_0_1 must stop flag parsing before --daemon"
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "file", "--daemon"]),
        ObservedProcessRole::Window,
        "positional argument must stop flag parsing before --daemon"
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=tRuE"]),
        ObservedProcessRole::Unknown,
        "non-Go ParseBool value tRuE must fail closed (never Daemon)"
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=1"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=True"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--daemon=TRUE"]),
        ObservedProcessRole::Daemon
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--vm-earner-password"]),
        ObservedProcessRole::Other
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "-psn_0_12345", "--resume-setup"]),
        ObservedProcessRole::Window
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--data-dir", "--daemon"]),
        ObservedProcessRole::Window
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--macvm", "daemon"]),
        ObservedProcessRole::Other
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--vm-guard", "/data"]),
        ObservedProcessRole::Other
    );
    assert_eq!(
        classify_process_argv(&["CashPilotClub", "--uninstall-cleanup", "--daemon"]),
        ObservedProcessRole::Other
    );

    #[cfg(unix)]
    {
        use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, probe_pid};
        use std::process::Command;

        // L4: Build a tiny native helper binary in a TempDir so argv[1] is literally
        // `--daemon` (matching Go's flag parser in M1) and there is no `/bin/sh -c` exec race.
        // A space in the folder keeps the probe below honest: it matches the whole
        // command line, never the first space-separated word.
        let tmp = tempfile::Builder::new()
            .prefix("x13 helper ")
            .tempdir()
            .unwrap();
        let src = tmp.path().join("sleeper.c");
        let bin = tmp.path().join("CashPilotClub");
        fs::write(
            &src,
            "#include <unistd.h>\nint main(void) { sleep(30); return 0; }\n",
        )
        .unwrap();
        let cc_status = Command::new("cc")
            .args([src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .status()
            .expect("cc must be available to compile test helper");
        assert!(cc_status.success(), "cc failed to compile sleeper helper");

        // Reaps every child on every path, a failed assertion included.
        struct Reap(Vec<std::process::Child>);
        impl Drop for Reap {
            fn drop(&mut self) {
                for child in &mut self.0 {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        // A child is probed only once its command line is the helper's: right after
        // `spawn` it may not have run `exec` yet and still shows the parent's arguments.
        let bin_line = bin.to_str().unwrap().to_owned();
        let wait_for_exec = |pid: u32, want_daemon: bool| {
            let want = if want_daemon {
                format!("{bin_line} --daemon")
            } else {
                bin_line.clone()
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let out = Command::new("ps")
                    .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
                    .output()
                    .expect("ps must run");
                let last = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if last == want {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "child {pid} did not show the helper command line within 10 s (last: {last:?})"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        let mut children = Reap(Vec::new());
        children.0.push(Command::new(&bin).spawn().unwrap());
        children
            .0
            .push(Command::new(&bin).arg("--daemon").spawn().unwrap());
        let win_pid = children.0[0].id();
        let daemon_pid = children.0[1].id();
        wait_for_exec(win_pid, false);
        wait_for_exec(daemon_pid, true);

        let win_probe = probe_pid(win_pid as i32);
        let daemon_probe = probe_pid(daemon_pid as i32);
        drop(children);

        let LiveProcessProbe::Alive(win_id) = win_probe else {
            panic!("expected Alive for window child, got {win_probe:?}");
        };
        let LiveProcessProbe::Alive(daemon_id) = daemon_probe else {
            panic!("expected Alive for daemon child, got {daemon_probe:?}");
        };
        assert_eq!(win_id.role, ObservedProcessRole::Window);
        assert_eq!(daemon_id.role, ObservedProcessRole::Daemon);
    }
}

#[test]
fn r5_r4_4_go2x_flag_parity_table() {
    use cashpilot_desktop_runtime::process_probe::classify_process_argv;

    let cases: &[(&[&str], ObservedProcessRole)] = &[
        // Go 2.x defined no-op bools do not stop parsing before --daemon.
        (
            &["CashPilotClub", "--resume-setup", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        (
            &["CashPilotClub", "--remove-earners", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        (
            &["CashPilotClub", "--delete-data", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        (
            &["CashPilotClub", "--resume-setup=false", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        (
            &["CashPilotClub", "--remove-earners=1", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        (
            &["CashPilotClub", "--delete-data=TRUE", "--daemon"],
            ObservedProcessRole::Daemon,
        ),
        // Malformed bool value on defined Go 2.x bool -> fail closed Unknown.
        (
            &["CashPilotClub", "--resume-setup=bogus", "--daemon"],
            ObservedProcessRole::Unknown,
        ),
        // `data-dir` is NOT a Go 2.x flag: stops parsing before --daemon -> Window (never Daemon).
        (
            &["CashPilotClub", "--data-dir", "/tmp/d", "--daemon"],
            ObservedProcessRole::Window,
        ),
        (
            &["CashPilotClub", "--data-dir=/tmp/d", "--daemon"],
            ObservedProcessRole::Window,
        ),
        // Go 2.x string sub-role flags with missing value error and stay unset -> Window.
        (
            &["CashPilotClub", "--vm-setup"],
            ObservedProcessRole::Window,
        ),
        (
            &["CashPilotClub", "--vm-guard"],
            ObservedProcessRole::Window,
        ),
        (
            &["CashPilotClub", "--vm-inspect"],
            ObservedProcessRole::Window,
        ),
        (
            &["CashPilotClub", "--vm-remove"],
            ObservedProcessRole::Window,
        ),
        // Non-empty value sets Other.
        (
            &["CashPilotClub", "--vm-setup", "/tmp/params.json"],
            ObservedProcessRole::Other,
        ),
        // `--macvm` is only special at os.Args[1] with a role argument (len(os.Args) > 2).
        (&["CashPilotClub", "--macvm"], ObservedProcessRole::Window),
        (
            &["CashPilotClub", "--macvm", "install"],
            ObservedProcessRole::Other,
        ),
        (
            &["CashPilotClub", "--daemon", "--macvm"],
            ObservedProcessRole::Daemon,
        ),
    ];

    for (argv, expected) in cases {
        assert_eq!(
            classify_process_argv(argv),
            *expected,
            "mismatch for argv={argv:?}"
        );
    }
}

/// Publish a takeover record the way production does: write a staging file in the
/// same directory, then rename it over the record. A waiter polling the record can
/// never read a created-but-empty or half-written file.
fn publish_record_atomically(path: &Path, rec: &TakeoverRecord) {
    let staging = path.with_file_name(format!(
        ".{}.test-staging",
        path.file_name().unwrap().to_string_lossy()
    ));
    fs::write(&staging, serde_json::to_vec(rec).unwrap()).unwrap();
    fs::rename(&staging, path).unwrap();
}

/// CodeRabbit #1446 (r1_fixes.rs:1595-1598), ported to `takeover::run` because r6
/// removed `run_upgrade`: a 2.x folder whose key reads once, then as locked. The first
/// run refuses without leaving `.client_id` behind, and the retry after the unlock
/// completes the migration. The empty-folder case is
/// `r15_empty_folder_never_reaches_the_key_check`.
#[test]
fn r7_legacy_retry_after_locked_phase_key_failure_completes() {
    struct FlipKeychain {
        inner: FakeKeychain,
        gets: AtomicUsize,
        locked_after_first: std::sync::atomic::AtomicBool,
    }
    impl KeychainBackend for FlipKeychain {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            let n = self.gets.fetch_add(1, Ordering::SeqCst);
            if n >= 1 && self.locked_after_first.load(Ordering::SeqCst) {
                return Err(KeychainError::LockedOrDenied("locked mid-run".into()));
            }
            self.inner.get(service, account)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.inner.set(service, account, value)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.inner.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
    let clock = FakeClock::instant();
    let kc = FlipKeychain {
        inner: FakeKeychain::with_master_key(&key),
        gets: AtomicUsize::new(0),
        locked_after_first: std::sync::atomic::AtomicBool::new(true),
    };
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let make_ctx = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            100,
            Some(1),
            exe,
            1000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };

    let first = takeover::run(&make_ctx()).expect("first run returns refusal outcome");
    assert!(
        kc.gets.load(Ordering::SeqCst) >= 2,
        "first run must reach the injected keychain failure, gets={}",
        kc.gets.load(Ordering::SeqCst)
    );
    assert_eq!(
        first.state,
        TakeoverState::Refused,
        "locked keychain mid-run must refuse: {first:?}"
    );
    assert!(
        !tmp.path().join("data").join(".client_id").exists(),
        "mid-run key failure must not leave .client_id behind: {first:?}"
    );

    kc.locked_after_first.store(false, Ordering::SeqCst);
    let retry = takeover::run(&make_ctx()).expect("retry runs");
    assert_eq!(
        retry.state,
        TakeoverState::Done,
        "retry after keychain unlock must complete takeover: {retry:?}"
    );
    assert!(retry.migrated);
}

// ---------------------------------------------------------------------------
// r8: the OS supervisor is fenced before Step 6 (Architecture Major, #1434 r7)
// ---------------------------------------------------------------------------

/// A supervisor model: the registration names the program it starts, and every stop of
/// the running helper is followed at once by a start of whatever is registered then
/// (KeepAlive / Restart=always / RestartOnFailure). `loaded == false` models a macOS
/// job unloaded by `launchctl bootout`: nothing restarts until Step 8 loads it again.
struct Supervisor {
    registered: Mutex<String>,
    loaded: Mutex<bool>,
    fence_mode: SupervisorFence,
    events: Mutex<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SupervisorFence {
    /// Linux/Windows: rewrite the unit or task before the stop.
    Rewrite,
    /// macOS: unload the foreign job before the stop.
    Unload,
    /// The pre-r8 order: nothing is fenced.
    None,
}

impl HelperRegistrar for Supervisor {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(Some(self.registered.lock().unwrap().clone()))
    }
    fn fence_launch_authority(
        &self,
        exec_path: &str,
        _args: &[String],
    ) -> Result<RewriteResult, String> {
        self.events.lock().unwrap().push("fence".to_owned());
        match self.fence_mode {
            SupervisorFence::Rewrite => {
                *self.registered.lock().unwrap() = exec_path.to_owned();
                Ok(RewriteResult::Rewritten)
            }
            SupervisorFence::Unload => {
                *self.loaded.lock().unwrap() = false;
                Ok(RewriteResult::Unchanged)
            }
            SupervisorFence::None => Ok(RewriteResult::Unchanged),
        }
    }
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        _args: &[String],
        _force_reload: bool,
    ) -> Result<RewriteResult, String> {
        self.events.lock().unwrap().push("rewrite".to_owned());
        let mut reg = self.registered.lock().unwrap();
        *self.loaded.lock().unwrap() = true;
        if *reg == exec_path {
            return Ok(RewriteResult::Unchanged);
        }
        *reg = exec_path.to_owned();
        Ok(RewriteResult::Rewritten)
    }
}

struct SupervisedTable<'a> {
    helper_env: BTreeMap<String, String>,
    supervisor: &'a Supervisor,
    /// The old helper ignores every stop signal.
    stubborn: bool,
    own_start: i64,
    state: Mutex<BTreeMap<u32, (String, i64)>>,
    next_pid: AtomicU64,
}

impl ProcessTable for SupervisedTable<'_> {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.state.lock().unwrap().keys().copied().collect())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        match self.state.lock().unwrap().get(&pid) {
            Some((exe, st)) => ProcProbe::Alive(ProcIdentity {
                exe_path: exe.clone(),
                start_time_ms: *st,
                role: ObservedProcessRole::Daemon,
                argv_known: true,
                data_dir: None,
                env_known: true,
                env_vars: self.helper_env.clone(),
            }),
            None => ProcProbe::Gone,
        }
    }
    fn signal(&self, pid: u32, _sig: StopSignal) -> Result<(), String> {
        self.supervisor
            .events
            .lock()
            .unwrap()
            .push(format!("stop {pid}"));
        if self.stubborn {
            return Ok(());
        }
        let mut g = self.state.lock().unwrap();
        if g.remove(&pid).is_some() && *self.supervisor.loaded.lock().unwrap() {
            let exe = self.supervisor.registered.lock().unwrap().clone();
            let new_pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
            g.insert(new_pid, (exe, self.own_start + 50));
        }
        Ok(())
    }
}

fn run_supervised(mode: SupervisorFence) -> (takeover::TakeoverOutcome, Vec<String>, TempDir) {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let old_exe = "/Applications/CashPilot-2.3.0/CashPilotClub";
    let own_exe = "/Applications/CashPilot-4.0.0/CashPilotClub";
    let supervisor = Supervisor {
        registered: Mutex::new(old_exe.to_owned()),
        loaded: Mutex::new(true),
        fence_mode: mode,
        events: Mutex::new(Vec::new()),
    };
    let mut initial = BTreeMap::new();
    initial.insert(5100, (own_exe.to_owned(), 5000));
    initial.insert(5101, (old_exe.to_owned(), 1000));
    let procs = SupervisedTable {
        helper_env: env_serving(tmp.path()),
        supervisor: &supervisor,
        stubborn: false,
        own_start: 5000,
        state: Mutex::new(initial),
        next_pid: AtomicU64::new(5200),
    };
    let env = BTreeMap::new();
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
        &procs,
        &supervisor,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(20),
        Duration::from_millis(5),
    );
    let out = takeover::run(&ctx).unwrap();
    let events = supervisor.events.lock().unwrap().clone();
    (out, events, tmp)
}

/// Linux and Windows: the unit or task names the new executable before the old helper
/// is stopped, so the supervisor's restart starts the new daemon (which waits for the
/// lock), and takeover completes.
#[test]
fn r8_fence_rewrites_the_registration_before_the_old_helper_stops() {
    let (out, events, _tmp) = run_supervised(SupervisorFence::Rewrite);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(out.registration, RegistrationStatus::Rewritten);
    let fence = events.iter().position(|e| e == "fence").unwrap();
    let stop = events.iter().position(|e| e.starts_with("stop")).unwrap();
    assert!(fence < stop, "fence must precede the stop: {events:?}");
}

/// macOS: launchd's loaded job is unloaded before the stop, so nothing restarts the old
/// program; Step 8 loads the rewritten plist after the migration.
#[test]
fn r8_fence_unloads_the_old_launch_agent_before_the_old_helper_stops() {
    let (out, events, _tmp) = run_supervised(SupervisorFence::Unload);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    let fence = events.iter().position(|e| e == "fence").unwrap();
    let stop = events.iter().position(|e| e.starts_with("stop")).unwrap();
    let rewrite = events.iter().position(|e| e == "rewrite").unwrap();
    assert!(fence < stop && stop < rewrite, "{events:?}");
}

/// Control: without the fence the supervisor restarts the old program after the stop.
/// The rescan catches it here, but a restart after the final scan would not be caught,
/// which is why the fence exists.
#[test]
fn r8_without_a_fence_the_supervisor_restarts_the_old_program() {
    let (out, _events, _tmp) = run_supervised(SupervisorFence::None);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "old_helper_alive");
}

/// A fence that fails refuses before anything is stopped or migrated.
#[test]
fn r8_failed_fence_refuses_before_any_stop() {
    struct FailingFence(Supervisor);
    impl HelperRegistrar for FailingFence {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            self.0.registered_exe()
        }
        fn fence_launch_authority(&self, _: &str, _: &[String]) -> Result<RewriteResult, String> {
            Err("launchctl bootout failed: test".to_owned())
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            args: &[String],
            force_reload: bool,
        ) -> Result<RewriteResult, String> {
            self.0.rewrite_in_place(exec_path, args, force_reload)
        }
    }
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let db_before = fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    let old_exe = "/Applications/CashPilot-2.3.0/CashPilotClub";
    let own_exe = "/Applications/CashPilot-4.0.0/CashPilotClub";
    let reg = FailingFence(Supervisor {
        registered: Mutex::new(old_exe.to_owned()),
        loaded: Mutex::new(true),
        fence_mode: SupervisorFence::None,
        events: Mutex::new(Vec::new()),
    });
    let mut initial = BTreeMap::new();
    initial.insert(5100, (own_exe.to_owned(), 5000));
    initial.insert(5101, (old_exe.to_owned(), 1000));
    let procs = SupervisedTable {
        helper_env: env_serving(tmp.path()),
        supervisor: &reg.0,
        stubborn: false,
        own_start: 5000,
        state: Mutex::new(initial),
        next_pid: AtomicU64::new(5200),
    };
    let env = BTreeMap::new();
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "registration_failed");
    assert!(!out.migrated);
    assert!(
        reg.0.events.lock().unwrap().is_empty(),
        "nothing was stopped"
    );
    assert_eq!(
        fs::read(tmp.path().join("data").join(DATABASE_NAME)).unwrap(),
        db_before
    );
}

#[test]
fn r8_loaded_launch_agent_program_is_read_from_launchctl_print() {
    use cashpilot_desktop_runtime::helper::{LoadedLaunchAgent, classify_loaded_launch_agent};
    let own = "/Applications/CashPilot.app/Contents/MacOS/CashPilot";
    let print = |program: &str| {
        Ok((
            true,
            format!(
                "gui/501/club.cashpilot.helper = {{\n\tactive count = 1\n\tprogram = {program}\n\tstate = running\n}}\n"
            ),
            String::new(),
        ))
    };
    assert_eq!(
        classify_loaded_launch_agent(print(own), own).unwrap(),
        LoadedLaunchAgent::Ours
    );
    assert_eq!(
        classify_loaded_launch_agent(print("/Applications/Old.app/x"), own).unwrap(),
        LoadedLaunchAgent::Foreign("/Applications/Old.app/x".to_owned())
    );
    let args_only = Ok((
        true,
        format!("job = {{\n\targuments = {{\n\t\t{own}\n\t\t--daemon\n\t}}\n}}\n"),
        String::new(),
    ));
    assert_eq!(
        classify_loaded_launch_agent(args_only, own).unwrap(),
        LoadedLaunchAgent::Ours
    );
    let missing = Ok((
        false,
        String::new(),
        "Could not find service \"club.cashpilot.helper\" in domain for user gui: 501".to_owned(),
    ));
    assert_eq!(
        classify_loaded_launch_agent(missing, own).unwrap(),
        LoadedLaunchAgent::NotLoaded
    );
    let unnamed = Ok((
        true,
        "job = {\n\tstate = running\n}\n".to_owned(),
        String::new(),
    ));
    assert!(
        classify_loaded_launch_agent(unnamed, own).is_err(),
        "fails closed"
    );
    let denied = Ok((false, String::new(), "Operation not permitted".to_owned()));
    assert!(
        classify_loaded_launch_agent(denied, own).is_err(),
        "fails closed"
    );
}

/// A refusal after the fence (here: the old helper cannot be stopped) leaves the
/// registration on the new executable; the retry must still stop helpers at the old
/// path, which it reads from `fenced-from.json`.
#[test]
fn r8_retry_after_a_fenced_refusal_still_targets_the_old_helper() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let old_exe = "/Applications/CashPilot-2.3.0/CashPilotClub";
    let own_exe = "/Applications/CashPilot-4.0.0/CashPilotClub";
    let supervisor = Supervisor {
        registered: Mutex::new(old_exe.to_owned()),
        loaded: Mutex::new(true),
        fence_mode: SupervisorFence::Rewrite,
        events: Mutex::new(Vec::new()),
    };
    let env = BTreeMap::new();
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let make_procs = |stubborn: bool| {
        let mut initial = BTreeMap::new();
        initial.insert(5100, (own_exe.to_owned(), 5000));
        initial.insert(5101, (old_exe.to_owned(), 1000));
        SupervisedTable {
            helper_env: env_serving(tmp.path()),
            supervisor: &supervisor,
            stubborn,
            own_start: 5000,
            state: Mutex::new(initial),
            next_pid: AtomicU64::new(5200),
        }
    };
    // First run: the old helper ignores the stop, so Step 6 refuses.
    let procs = make_procs(true);
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
        &procs,
        &supervisor,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(20),
        Duration::from_millis(5),
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "old_helper_alive", "{out:?}");
    assert_eq!(*supervisor.registered.lock().unwrap(), own_exe);
    // r16 (CodeRabbit #1434 takeover.rs:2313): the fence already rewrote the
    // registration, and the refusal says so, to this caller and in the record.
    assert_eq!(out.registration, RegistrationStatus::Rewritten, "{out:?}");
    assert_eq!(
        read_takeover_record(tmp.path()).unwrap().registration,
        RegistrationStatus::Rewritten
    );
    let fenced_from = tmp
        .path()
        .join(TAKEOVER_RUN_DIR)
        .join(takeover::FENCED_FROM_FILE);
    assert!(fenced_from.exists());

    // Retry while it still runs: the registration now names the new executable, yet
    // Step 6 still targets the old path and refuses; nothing is migrated.
    let procs = make_procs(true);
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
        &procs,
        &supervisor,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(20),
        Duration::from_millis(5),
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "old_helper_alive", "{out:?}");
    assert!(!out.migrated);

    // Once it stops, the retry completes and drops the list.
    let procs = make_procs(false);
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp.path(),
        None,
        &env,
        5100,
        Some(1),
        own_exe,
        5000,
        &procs,
        &supervisor,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_secs(5),
        Duration::from_millis(20),
        Duration::from_millis(5),
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(!fenced_from.exists());
}

#[test]
fn r8_done_fast_path_with_no_registration_waits_for_a_held_takeover_lock() {
    // NF-R8-1: an uninstall erase holds `.takeover.lock` after it removed the helper
    // registration. A window that reads `takeover.json = Done` must not take the Done
    // fast path past that lock just because nothing is registered any more.
    let tmp = TempDir::new().unwrap();
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
    let kc = FakeKeychain::default();
    let clock = FakeClock::instant();
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let make_ctx = |pid: u32| {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            pid,
            Some(1),
            exe,
            1000 + i64::from(pid),
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_millis(50),
            Duration::from_millis(50),
            Duration::from_millis(10),
        )
    };
    assert_eq!(
        takeover::run(&make_ctx(100)).unwrap().state,
        TakeoverState::Done
    );
    assert_eq!(reg.registered_exe().unwrap(), None);

    let lock_path = tmp.path().join(TAKEOVER_LOCK_FILE);
    let held = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();
    let out = takeover::run(&make_ctx(101)).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "lock_timeout");

    held.unlock().unwrap();
    drop(held);
    assert_eq!(
        takeover::run(&make_ctx(102)).unwrap().state,
        TakeoverState::Done
    );

    // Every Done decision is made under the lock, so a missing lock file is created
    // and taken; with no holder the result is still Done.
    fs::remove_file(&lock_path).unwrap();
    assert_eq!(
        takeover::run(&make_ctx(103)).unwrap().state,
        TakeoverState::Done
    );
    assert!(lock_path.exists());
}

/// NF-R8-3: a loaded program that names our executable through another spelling (a
/// symlink, or another case on a case-insensitive volume) is our job, never one to
/// boot out.
#[cfg(unix)]
#[test]
fn r8_loaded_launch_agent_through_a_symlink_is_ours() {
    use cashpilot_desktop_runtime::helper::{LoadedLaunchAgent, classify_loaded_launch_agent};
    let tmp = TempDir::new().unwrap();
    let exe = tmp.path().join("CashPilot");
    fs::write(&exe, b"exe").unwrap();
    let link = tmp.path().join("CashPilot-link");
    std::os::unix::fs::symlink(&exe, &link).unwrap();
    let other = tmp.path().join("Old");
    fs::write(&other, b"old").unwrap();
    let print = |program: &Path| {
        Ok((
            true,
            format!("job = {{\n\tprogram = {}\n}}\n", program.display()),
            String::new(),
        ))
    };
    let own = exe.to_str().unwrap();
    assert_eq!(
        classify_loaded_launch_agent(print(&link), own).unwrap(),
        LoadedLaunchAgent::Ours
    );
    assert_eq!(
        classify_loaded_launch_agent(print(&other), own).unwrap(),
        LoadedLaunchAgent::Foreign(other.display().to_string())
    );
    let other_case = tmp.path().join("cashpilot");
    if other_case.exists() {
        assert_eq!(
            classify_loaded_launch_agent(print(&other_case), own).unwrap(),
            LoadedLaunchAgent::Ours,
            "case-insensitive volume"
        );
    }
}

/// Architecture review (#1434 r8): the registration is one per OS account. A completed
/// folder must not re-point a registration of this executable that serves another
/// folder.
#[test]
fn r9_done_folder_never_rebinds_a_registration_serving_another_folder() {
    let tmp = TempDir::new().unwrap();
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
    let kc = FakeKeychain::default();
    let clock = FakeClock::instant();
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let run = |pid: u32| {
        takeover::run(&TakeoverContext::new(
            CallerRole::Daemon,
            TargetOs::MacOs,
            tmp.path(),
            Some(tmp.path()),
            &env,
            pid,
            Some(1),
            exe,
            1000 + i64::from(pid),
            &procs,
            &reg,
            &kc,
            &clock,
        ))
        .unwrap()
    };
    assert_eq!(run(100).state, TakeoverState::Done);
    let other = format!("3x:{exe} --daemon --data-dir /Users/me/other-folder");
    *reg.current_content.lock().unwrap() = Some(other.clone());
    *reg.registered_exe.lock().unwrap() = Some(exe.to_owned());

    let out = run(101);
    assert_eq!(out.state, TakeoverState::Done);
    assert_eq!(out.registration, RegistrationStatus::Unchanged);
    assert_eq!(reg.write_count(), 0);
    assert_eq!(
        reg.current_content.lock().unwrap().as_deref(),
        Some(other.as_str())
    );
}

/// The same rule on a first takeover: a 2.x folder whose helper registration was
/// already taken by another folder's 4.0 does not take it back.
#[test]
fn r9_takeover_never_rebinds_a_registration_serving_another_folder() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let other = format!("3x:{exe} --daemon --data-dir /Users/me/other-folder");
    let reg = FakeRegistrar::with_2x(exe);
    *reg.current_content.lock().unwrap() = Some(other.clone());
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
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(reg.write_count(), 0);
    assert_eq!(
        reg.current_content.lock().unwrap().as_deref(),
        Some(other.as_str())
    );
    assert_eq!(reg.fences.load(Ordering::SeqCst), 0);
    assert_eq!(reg.unregistered_fences.load(Ordering::SeqCst), 0);
}

/// The same rule across two app copies. Go 2.x only ever registers `[exe, --daemon]`,
/// so a registration that names another folder with `--data-dir` belongs to another
/// 3.x install, wherever its binary lives. A takeover from a different binary takes
/// the 2.x form but never that binding, and leaves it fully alone: no rewrite, no
/// `launchctl bootout` of the other install's loaded job and no signal to its running
/// helper, on any system.
#[test]
fn r9_takeover_from_another_binary_never_rebinds_a_registration_serving_another_folder() {
    let own_exe = "/Applications/CashPilot-3.0.0.app/Contents/MacOS/CashPilotClub";
    let other_exe = "/Users/me/Apps/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let run_with = |os: TargetOs, content: String, ours: bool| {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let env = BTreeMap::new();
        // Its environment cannot be read (as on Windows). When it is this folder's
        // helper, the helper-version record it wrote here names it.
        let procs = FakeProcessTable {
            env_unknown: true,
            ..FakeProcessTable::default()
        };
        if ours {
            write_helper_record(
                tmp.path(),
                &HelperRecord {
                    version: "2.4.0".to_owned(),
                    exe: other_exe.to_owned(),
                    pid: 4242,
                    started: 5000,
                },
            )
            .unwrap();
        }
        // The other install's helper, started before us and running from its binary.
        procs.insert_alive(4242, other_exe, 5000);
        let reg = FakeRegistrar::with_2x(other_exe);
        *reg.current_content.lock().unwrap() = Some(content);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Daemon,
            os,
            tmp.path(),
            None,
            &env,
            1000,
            Some(1),
            own_exe,
            10000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Done, "{os:?}: {out:?}");
        (
            reg.write_count(),
            reg.current_content.lock().unwrap().clone(),
            reg.fences.load(Ordering::SeqCst) + reg.unregistered_fences.load(Ordering::SeqCst),
            procs.signalled_pids().iter().any(|(pid, _)| *pid == 4242),
        )
    };

    let other = format!("3x:{other_exe} --daemon --data-dir /Users/me/folder-a");
    for os in [TargetOs::MacOs, TargetOs::Linux, TargetOs::Windows] {
        let (writes, content, fences, stopped) = run_with(os, other.clone(), false);
        assert_eq!(
            writes, 0,
            "{os:?}: another install's --data-dir binding was rebound"
        );
        assert_eq!(content.as_deref(), Some(other.as_str()), "{os:?}");
        assert_eq!(
            fences, 0,
            "{os:?}: another install's live helper was fenced (launchctl bootout on macOS)"
        );
        assert!(
            !stopped,
            "{os:?}: another install's live helper was signalled"
        );
    }

    // The 2.x form at another path is still taken over and fenced (C1B steps 5c and 8).
    for os in [TargetOs::MacOs, TargetOs::Linux, TargetOs::Windows] {
        let (writes, content, fences, stopped) =
            run_with(os, format!("2x:{other_exe} --daemon"), true);
        assert_eq!(writes, 1, "{os:?}");
        assert_eq!(content, Some(format!("3x:{own_exe} --daemon")), "{os:?}");
        assert_eq!(fences, 1, "{os:?}");
        assert!(stopped, "{os:?}: the 2.x helper was not stopped");
    }
}

/// Architecture review (#1434 r8): on macOS launchd can keep a legacy job loaded
/// after its plist is gone. With no registration on disk and no helper record,
/// takeover still fences the loaded job before it stops anything.
#[test]
fn r9_takeover_fences_a_loaded_job_without_any_registration_file() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    fs::remove_file(tmp.path().join("helper-version")).unwrap();
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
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
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(reg.unregistered_fences.load(Ordering::SeqCst), 1);
}

/// The registration readers decode exactly what the renderers write, so a folder
/// recognises its own arguments on every system.
#[test]
fn r9_registration_arguments_read_back_as_rendered() {
    use cashpilot_desktop_runtime::helper::{
        render_launch_agent_plist, render_systemd_user_unit, render_windows_task_xml,
    };
    use cashpilot_desktop_runtime::takeover::{
        extract_plist_program_args, extract_systemd_exec_start_args, windows_task_args_match,
    };
    let exe = "/opt/Cash Pilot/cashpilot-desktop";
    let args: Vec<String> = ["--daemon", "--data-dir", r#"/data/a b$HOME%i "q" \x"#]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut full = vec![exe.to_owned()];
    full.extend(args.iter().cloned());

    let plist = render_launch_agent_plist("l", exe, &args, "/o", "/e");
    assert_eq!(extract_plist_program_args(&plist), Some(full.clone()));
    let unit = render_systemd_user_unit(exe, &args, "d");
    assert_eq!(extract_systemd_exec_start_args(&unit), Some(full));
    // Task Scheduler expands `%NAME%`, so a `%` never matches (r15c F7); the other
    // special characters read back.
    let xml = render_windows_task_xml(r"C:\Program Files\CashPilot\c.exe", &args, "u", "d");
    assert!(!windows_task_args_match(&xml, &args));
    let win_args: Vec<String> = ["--daemon", "--data-dir", r#"C:\data\a b$HOME "q" \x\"#]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let xml = render_windows_task_xml(r"C:\Program Files\CashPilot\c.exe", &win_args, "u", "d");
    assert!(windows_task_args_match(&xml, &win_args));
    assert!(!windows_task_args_match(&xml, &win_args[..1]));
}

/// takeover.rs:914: a completed migrated install takes the fast path without staging a
/// copy of its database. The child run has an unusable temporary folder, so a staged
/// copy would fail and print the generation warning.
#[cfg(unix)]
#[test]
fn r9_migrated_done_launch_stages_no_database_copy() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let clock = FakeClock::instant();
    if let Some(dir) = std::env::var_os("CASHPILOT_R9_DONE_DIR") {
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let dir = PathBuf::from(dir);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &dir,
            None,
            &env,
            2000,
            Some(1),
            exe,
            20000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        assert_eq!(takeover::run(&ctx).unwrap().state, TakeoverState::Done);
        return;
    }
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let reg = FakeRegistrar::empty();
    let kc = FakeKeychain::with_master_key(&key);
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
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated);

    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "r9_migrated_done_launch_stages_no_database_copy",
            "--nocapture",
        ])
        .env("CASHPILOT_R9_DONE_DIR", tmp.path())
        .env("TMPDIR", tmp.path().join("no-such-temp"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}{stderr}"
    );
    assert!(
        !stderr.contains("could not verify Done generation"),
        "{stderr}"
    );
}

/// takeover.rs:1574: an open legacy window refuses the takeover before Step 5c changes
/// the helper registration, so the refusal leaves the old install as it was.
#[test]
fn r9_open_legacy_window_refuses_before_the_fence() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive_with_role(900, exe, 5000, ObservedProcessRole::Window);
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
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert_eq!(out.reason, "old_helper_alive");
    assert_eq!(
        reg.fences.load(Ordering::SeqCst),
        0,
        "the registration was not touched"
    );
    assert_eq!(reg.write_count(), 0);
}

/// A clock whose first sleep releases a held lock, so the next poll would find it free.
struct ReleasingClock {
    inner: FakeClock,
    held: Mutex<Option<fs::File>>,
}

impl Clock for ReleasingClock {
    fn now_rfc3339(&self) -> String {
        self.inner.now_rfc3339()
    }
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }
    fn sleep(&self, dur: Duration) {
        if let Some(f) = self.held.lock().unwrap().take() {
            f.unlock().unwrap();
        }
        self.inner.sleep(dur);
    }
}

/// takeover.rs:1048/1368/1405: a window whose lock deadline passes during a poll sleep
/// returns `lock_timeout`; it never acts on the poll after its deadline. Both wait
/// loops: the fresh-start waiter and the Done-path repair waiter.
#[test]
fn r9_window_never_acts_on_a_poll_after_its_lock_deadline() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    for done_first in [false, true] {
        let tmp = TempDir::new().unwrap();
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        if done_first {
            let clock = FakeClock::instant();
            let ctx = TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                100,
                Some(1),
                exe,
                1100,
                &procs,
                &reg,
                &kc,
                &clock,
            );
            assert_eq!(takeover::run(&ctx).unwrap().state, TakeoverState::Done);
        }
        let held = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(tmp.path().join(TAKEOVER_LOCK_FILE))
            .unwrap();
        held.try_lock().unwrap();
        let clock = ReleasingClock {
            inner: FakeClock::instant(),
            held: Mutex::new(Some(held)),
        };
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            101,
            Some(1),
            exe,
            1101,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_millis(50),
            Duration::from_millis(50),
            Duration::from_millis(1000),
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(
            out.reason, "lock_timeout",
            "done_first={done_first}: {out:?}"
        );
    }
}

/// PRRT_kwDORwZVOM7FWo46: after a fresh install creates its database, or on an unchanged
/// legacy Done record without `generation`, the first launch validates the DB once and
/// updates `takeover.json` so subsequent launches stage no database copy. Dropping an
/// incompatible legacy DB into a fresh-install folder before a DB is recorded is still caught.
#[cfg(unix)]
#[test]
fn r10_fresh_and_legacy_done_launches_stop_repeating_db_snapshots() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let clock = FakeClock::instant();
    if let Some(dir) = std::env::var_os("CASHPILOT_R10_DONE_DIR") {
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let dir = PathBuf::from(dir);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &dir,
            None,
            &env,
            2000,
            Some(1),
            exe,
            20000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        assert_eq!(takeover::run(&ctx).unwrap().state, TakeoverState::Done);
        return;
    }

    let assert_no_snapshot_on_relaunch = |dir: &Path, label: &str| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "r10_fresh_and_legacy_done_launches_stop_repeating_db_snapshots",
                "--nocapture",
            ])
            .env("CASHPILOT_R10_DONE_DIR", dir)
            .env("TMPDIR", dir.join("no-such-temp"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{label}: {stdout}{stderr}"
        );
        assert!(
            !stderr.contains("could not verify Done generation"),
            "{label}: unexpected DB snapshot attempt on repeat launch: {stderr}"
        );
    };

    // Case 1: Fresh install creates its 3.0 DB -> first launch validates & refreshes generation ->
    // second launch with broken TMPDIR stages NO database copy.
    {
        let tmp = TempDir::new().unwrap();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                pid,
                Some(1),
                exe,
                10000 + i64::from(pid),
                &procs,
                &reg,
                &kc,
                &clock,
            )
        };
        let fresh = takeover::run(&make_ctx(1000)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        assert_eq!(fresh.reason, "fresh_install");
        // App creates its 3.0 DB.
        let store =
            cashpilot_store_desktop::Store::open_with_accounts(tmp.path().join("data")).unwrap();
        drop(store);
        // Launch 1 validates the DB once and records db_present=true.
        let after_db = takeover::run(&make_ctx(1001)).unwrap();
        assert_eq!(after_db.state, TakeoverState::Done);
        assert_eq!(after_db.reason, "fresh_install");
        // Launch 2 must not stage any DB copy.
        assert_no_snapshot_on_relaunch(tmp.path(), "fresh_install_repeat");
    }

    // Case 2: Legacy Done record without `generation` -> first launch validates & backfills
    // generation -> second launch with broken TMPDIR stages NO database copy.
    {
        let tmp = TempDir::new().unwrap();
        let store =
            cashpilot_store_desktop::Store::open_with_accounts(tmp.path().join("data")).unwrap();
        drop(store);
        let _ =
            cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(tmp.path(), None)
                .unwrap();
        fs::write(
            tmp.path().join("data").join("takeover.json"),
            r#"{"state":"done","reason":"migrated","detail":"","at":"2026-01-01T00:00:00Z","registration":"unchanged"}"#,
        )
        .unwrap();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            1002,
            Some(1),
            exe,
            11002,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let first = takeover::run(&ctx).unwrap();
        assert_eq!(first.state, TakeoverState::Done);
        // Launch 2 must not stage any DB copy.
        assert_no_snapshot_on_relaunch(tmp.path(), "legacy_no_generation_repeat");
    }

    // Case 3: Fresh install without DB -> incompatible legacy DB dropped in later -> still caught!
    {
        let tmp = TempDir::new().unwrap();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                pid,
                Some(1),
                exe,
                12000 + i64::from(pid),
                &procs,
                &reg,
                &kc,
                &clock,
            )
        };
        let fresh = takeover::run(&make_ctx(1003)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        // Drop an incompatible SQLite DB (unsupported user_version=99) into data/.
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        drop(conn);
        let after_drop = takeover::run(&make_ctx(1004)).unwrap();
        assert_eq!(
            after_drop.state,
            TakeoverState::Refused,
            "incompatible DB dropped into fresh install must be detected: {after_drop:?}"
        );
    }
}

/// R10b J2: after the first launch records `generation.db_present = true`, swapping an
/// incompatible SQLite database (`user_version=99`, or unknown table) into `data/` while
/// keeping `data/.client_id` must still be caught and refused with `database_incompatible`,
/// while valid launches continue to run without staging a DB copy.
#[test]
fn r10b_incompatible_db_swapped_after_recorded_launch_is_still_refused() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let clock = FakeClock::instant();

    // Case A: user_version=99 swapped in after fresh_install generation refresh.
    {
        let tmp = TempDir::new().unwrap();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                pid,
                Some(1),
                exe,
                20000 + i64::from(pid),
                &procs,
                &reg,
                &kc,
                &clock,
            )
        };
        let fresh = takeover::run(&make_ctx(1)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        assert_eq!(fresh.reason, "fresh_install");

        // Create a valid 3.x DB and launch once so generation.db_present = true is recorded.
        let store =
            cashpilot_store_desktop::Store::open_with_accounts(tmp.path().join("data")).unwrap();
        drop(store);
        let first_recorded = takeover::run(&make_ctx(2)).unwrap();
        assert_eq!(first_recorded.state, TakeoverState::Done);
        assert_eq!(first_recorded.reason, "fresh_install");

        // Replace cashpilot-desktop.db with an incompatible DB (user_version=99),
        // keeping data/.client_id intact.
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-wal")));
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-shm")));
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        drop(conn);

        let after_swap = takeover::run(&make_ctx(3)).unwrap();
        assert_eq!(
            after_swap.state,
            TakeoverState::Refused,
            "incompatible DB swapped after generation refresh must be refused: {after_swap:?}"
        );
        assert_eq!(
            after_swap.reason, "database_incompatible",
            "expected database_incompatible refusal: {after_swap:?}"
        );
    }

    // Case B: unknown-table SQLite DB (user_version=0, application_id=0) swapped in after refresh.
    {
        let tmp = TempDir::new().unwrap();
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                pid,
                Some(1),
                exe,
                30000 + i64::from(pid),
                &procs,
                &reg,
                &kc,
                &clock,
            )
        };
        assert_eq!(
            takeover::run(&make_ctx(1)).unwrap().state,
            TakeoverState::Done
        );
        let store =
            cashpilot_store_desktop::Store::open_with_accounts(tmp.path().join("data")).unwrap();
        drop(store);
        assert_eq!(
            takeover::run(&make_ctx(2)).unwrap().state,
            TakeoverState::Done
        );

        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-wal")));
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-shm")));
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE foreign_app_table (id INTEGER PRIMARY KEY);")
            .unwrap();
        drop(conn);

        let after_swap = takeover::run(&make_ctx(3)).unwrap();
        assert_eq!(
            after_swap.state,
            TakeoverState::Refused,
            "foreign-schema DB swapped after generation refresh must be refused: {after_swap:?}"
        );
        assert_eq!(
            after_swap.reason, "database_incompatible",
            "expected database_incompatible refusal: {after_swap:?}"
        );
    }
}

/// PRRT_kwDORwZVOM7FbxaJ: on Linux, when the data folder comes from `XDG_DATA_HOME`
/// rather than `--data-dir`, takeover binds the rewritten unit explicitly with
/// `--data-dir` so a systemd user manager lacking `XDG_DATA_HOME` opens the migrated folder.
#[test]
fn r10_linux_xdg_data_home_binds_helper_explicitly() {
    use cashpilot_desktop_runtime::paths::resolve_app_dir_and_override_for;

    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/home/alice".to_owned());
    env.insert("XDG_DATA_HOME".to_owned(), "/srv/xdg".to_owned());

    let (app_dir, explicit) =
        resolve_app_dir_and_override_for(TargetOs::Linux, None, &env).unwrap();
    assert_eq!(app_dir, PathBuf::from("/srv/xdg/cashpilot-desktop"));
    assert_eq!(
        explicit,
        Some(PathBuf::from("/srv/xdg/cashpilot-desktop")),
        "XDG_DATA_HOME must be carried as an explicit --data-dir binding"
    );

    // Without XDG_DATA_HOME, the default $HOME/.local/share folder needs no explicit flag.
    env.remove("XDG_DATA_HOME");
    let (default_dir, default_explicit) =
        resolve_app_dir_and_override_for(TargetOs::Linux, None, &env).unwrap();
    assert_eq!(
        default_dir,
        PathBuf::from("/home/alice/.local/share/cashpilot-desktop")
    );
    assert_eq!(default_explicit, None);
}

/// PRRT_kwDORwZVOM7Fbxad: LaunchAgent plist decoding preserves leading and trailing
/// whitespace in both the executable and `--data-dir` arguments.
#[test]
fn r10_launch_agent_plist_reader_preserves_whitespace() {
    use cashpilot_desktop_runtime::helper::render_launch_agent_plist;
    use cashpilot_desktop_runtime::takeover::{
        extract_plist_first_program_arg, extract_plist_program_args,
    };

    let exe = "/Applications/CashPilot .app/Contents/MacOS/CashPilot ";
    let args = vec![
        "--daemon".to_owned(),
        "--data-dir".to_owned(),
        "/tmp/CashPilot ".to_owned(),
    ];
    let plist = render_launch_agent_plist(
        "cloud.cashpilot.desktop.helper",
        exe,
        &args,
        "/tmp/out.log",
        "/tmp/err.log",
    );
    assert_eq!(
        extract_plist_first_program_arg(&plist).as_deref(),
        Some(exe),
        "executable trailing space must be preserved"
    );
    let parsed = extract_plist_program_args(&plist).unwrap();
    assert_eq!(
        parsed,
        vec![
            exe.to_owned(),
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            "/tmp/CashPilot ".to_owned(),
        ]
    );
    assert_ne!(parsed[3], "/tmp/CashPilot");
}

/// PRRT_kwDORwZVOM7FbxaV: starting takeover for folder B must not signal a running
/// daemon bound to folder A via `--data-dir A`, even when both share `own_exe`.
#[test]
fn r10_takeover_leaves_sibling_folder_helper_running_on_same_exe() {
    struct SiblingDaemonProcs {
        exe: String,
        sibling_dir: String,
        signals: Mutex<Vec<(u32, StopSignal)>>,
    }
    impl ProcessTable for SiblingDaemonProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![5501])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5501 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 1000,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: Some(self.sibling_dir.clone()),
                    env_known: true,
                    env_vars: BTreeMap::new(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            Ok(())
        }
    }

    let tmp_a = TempDir::new().unwrap();
    let tmp_b = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(tmp_b.path(), true, Some(&key));
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = SiblingDaemonProcs {
        exe: exe.to_owned(),
        sibling_dir: tmp_a.path().display().to_string(),
        signals: Mutex::new(Vec::new()),
    };
    let reg = FakeRegistrar {
        registered_exe: Mutex::new(Some(exe.to_owned())),
        registered_exe_err: Mutex::new(None),
        current_content: Mutex::new(Some(format!(
            "3x:{exe} --daemon --data-dir {}",
            tmp_a.path().display()
        ))),
        writes: Mutex::new(Vec::new()),
        reloads: AtomicUsize::new(0),
        unregistered_fences: AtomicUsize::new(0),
        helper_env: Mutex::new(None),
        models_args: std::sync::atomic::AtomicBool::new(false),
        loaded_job_err: Mutex::new(None),
        fences: AtomicUsize::new(0),
    };
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        tmp_b.path(),
        Some(tmp_b.path()),
        &env,
        5600,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(
        procs.signals.lock().unwrap().is_empty(),
        "folder B takeover must not signal folder A's helper: {:?}",
        procs.signals.lock().unwrap()
    );
    // Also verify argv parser directly for both forms.
    use cashpilot_desktop_runtime::process_probe::extract_process_data_dir;
    assert_eq!(
        extract_process_data_dir(&[exe, "--daemon", "--data-dir", "/tmp/A"]).as_deref(),
        Some("/tmp/A")
    );
    assert_eq!(
        extract_process_data_dir(&[exe, "--daemon", "--data-dir=/tmp/A "]).as_deref(),
        Some("/tmp/A ")
    );
}

/// R10b/R10c J1: a default-folder 3.x helper running `exe --daemon` with no `--data-dir`
/// and no `CASHPILOT_DESKTOP_DATA_DIR` serves the default folder resolved per Go 2.4.0.
/// When `HOME` is set and resolves to a different folder, an explicit-folder takeover for
/// folder B leaves that sibling helper and registration alone. When `HOME` is unset so
/// the default folder cannot be resolved, takeover fails closed (`Refused/old_helper_alive`).
#[test]
fn r10b_takeover_for_explicit_folder_leaves_default_folder_helper_and_registration_alone() {
    struct DefaultFolderDaemonProcs {
        exe: String,
        helper_env: BTreeMap<String, String>,
        signals: Mutex<Vec<(u32, StopSignal)>>,
    }
    impl ProcessTable for DefaultFolderDaemonProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![5501])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5501 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 1000,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    env_known: true,
                    env_vars: self.helper_env.clone(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            Ok(())
        }
    }

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    for (label, env, expect_refused) in [
        (
            "with_home",
            {
                let mut m = BTreeMap::new();
                m.insert("HOME".to_owned(), "/Users/alice".to_owned());
                m
            },
            false,
        ),
        ("empty_env", BTreeMap::new(), true),
    ] {
        let tmp_b = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp_b.path(), true, Some(&key));
        let procs = DefaultFolderDaemonProcs {
            exe: exe.to_owned(),
            // The helper runs in the same session: its own HOME, no override.
            helper_env: env.clone(),
            signals: Mutex::new(Vec::new()),
        };
        let initial_reg = format!("3x:{exe} --daemon");
        let reg = FakeRegistrar {
            registered_exe: Mutex::new(Some(exe.to_owned())),
            registered_exe_err: Mutex::new(None),
            current_content: Mutex::new(Some(initial_reg.clone())),
            writes: Mutex::new(Vec::new()),
            reloads: AtomicUsize::new(0),
            unregistered_fences: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            helper_env: Mutex::new(None),
            models_args: std::sync::atomic::AtomicBool::new(false),
            loaded_job_err: Mutex::new(None),
        };
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp_b.path(),
            Some(tmp_b.path()),
            &env,
            5600,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        if expect_refused {
            assert_eq!(out.state, TakeoverState::Refused, "{label}: {out:?}");
            assert_eq!(out.reason, "old_helper_alive", "{label}: {out:?}");
        } else {
            assert_eq!(out.state, TakeoverState::Done, "{label}: {out:?}");
        }
        assert_eq!(
            out.registration,
            RegistrationStatus::Unchanged,
            "{label}: default folder's registration must not be rewritten to folder B"
        );
        assert!(
            procs.signals.lock().unwrap().is_empty(),
            "{label}: folder B takeover must not signal the default-folder helper: {:?}",
            procs.signals.lock().unwrap()
        );
        assert!(
            reg.writes.lock().unwrap().is_empty(),
            "{label}: default folder's registration must have zero writes: {:?}",
            reg.writes.lock().unwrap()
        );
        assert_eq!(
            reg.current_content.lock().unwrap().as_deref(),
            Some(initial_reg.as_str()),
            "{label}: default folder's registration content must stay unchanged"
        );
    }
}

/// R10c J1(a): an own-exe process whose argv could not be read (`Unknown` or
/// `argv_known: false`) must always refuse with `old_helper_alive`, never be skipped
/// as a default-folder helper during an explicit-folder takeover.
#[test]
fn r10c_j1_unreadable_argv_refuses_even_on_explicit_folder() {
    struct UnreadableArgvProcs {
        exe: String,
        role: ObservedProcessRole,
        signals: Mutex<Vec<(u32, StopSignal)>>,
    }
    impl ProcessTable for UnreadableArgvProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![5501])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5501 {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 1000,
                    role: self.role,
                    argv_known: false,
                    data_dir: None,
                    env_known: false,
                    env_vars: BTreeMap::new(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            Ok(())
        }
    }

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/Users/alice".to_owned());

    for (label, role) in [
        ("unknown_role", ObservedProcessRole::Unknown),
        ("windows_mutex_daemon_no_argv", ObservedProcessRole::Daemon),
    ] {
        let tmp_b = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp_b.path(), true, Some(&key));
        let procs = UnreadableArgvProcs {
            exe: exe.to_owned(),
            role,
            signals: Mutex::new(Vec::new()),
        };
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp_b.path(),
            Some(tmp_b.path()),
            &env,
            5600,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Refused, "{label}: {out:?}");
        assert_eq!(out.reason, "old_helper_alive", "{label}: {out:?}");
        assert!(
            !out.migrated,
            "{label}: must not migrate under unreadable process"
        );
        assert!(
            procs.signals.lock().unwrap().is_empty(),
            "{label}: must not signal"
        );
    }
}

/// R10c J1(b): when `--data-dir` reaches the default folder through a symlinked alias,
/// folder identity comparison must recognize it as the default folder, stop its bare
/// helper, and rewrite its registration.
#[cfg(unix)]
#[test]
fn r10c_j1_symlinked_data_dir_to_default_folder_stops_bare_helper_and_rewrites_reg() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicBool;

    struct StoppableBareHelper {
        exe: String,
        helper_env: BTreeMap<String, String>,
        alive: AtomicBool,
        signals: Mutex<Vec<(u32, StopSignal)>>,
    }
    impl ProcessTable for StoppableBareHelper {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            if self.alive.load(Ordering::SeqCst) {
                Ok(vec![5501])
            } else {
                Ok(Vec::new())
            }
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5501 && self.alive.load(Ordering::SeqCst) {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 1000,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    env_known: true,
                    env_vars: self.helper_env.clone(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    let tmp = TempDir::new().unwrap();
    let real_home = tmp.path().join("home");
    let alias_home = tmp.path().join("alias");
    let real_default_dir = real_home
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&real_default_dir).unwrap();
    symlink(&real_home, &alias_home).unwrap();
    let aliased_dir = alias_home
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let key = generate_master_key();
    create_go_2x_fixture(&real_default_dir, true, Some(&key));

    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), real_home.to_string_lossy().into_owned());
    let procs = StoppableBareHelper {
        exe: exe.to_owned(),
        // The bare helper's own environment: the real HOME, no override.
        helper_env: env.clone(),
        alive: AtomicBool::new(true),
        signals: Mutex::new(Vec::new()),
    };
    let reg = FakeRegistrar {
        registered_exe: Mutex::new(Some(exe.to_owned())),
        registered_exe_err: Mutex::new(None),
        current_content: Mutex::new(Some(format!("2x:{exe} --daemon"))),
        writes: Mutex::new(Vec::new()),
        reloads: AtomicUsize::new(0),
        unregistered_fences: AtomicUsize::new(0),
        helper_env: Mutex::new(None),
        models_args: std::sync::atomic::AtomicBool::new(false),
        loaded_job_err: Mutex::new(None),
        fences: AtomicUsize::new(0),
    };
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        &aliased_dir,
        Some(&aliased_dir),
        &env,
        5600,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(
        *procs.signals.lock().unwrap(),
        vec![(5501, StopSignal::Term)],
        "bare default-folder helper must be stopped when --data-dir aliases the default folder"
    );
    assert_eq!(
        out.registration,
        RegistrationStatus::Rewritten,
        "default-folder registration must be rewritten"
    );
}

/// R10c J1(c): a 2.x helper serving folder B via `CASHPILOT_DESKTOP_DATA_DIR` (process env,
/// registration env, or `helper.json` recording) must be stopped and its registration
/// rewritten when takeover runs with `--data-dir B`; an own-exe bare helper whose env
/// cannot be read must refuse fail-closed rather than be skipped.
#[test]
fn r10c_j1_2x_helper_via_env_is_stopped_and_unknown_env_refuses() {
    use std::sync::atomic::AtomicBool;
    struct EnvAwareHelperProcs {
        exe: String,
        env_known: bool,
        env_vars: BTreeMap<String, String>,
        alive: AtomicBool,
        signals: Mutex<Vec<(u32, StopSignal)>>,
    }
    impl ProcessTable for EnvAwareHelperProcs {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            if self.alive.load(Ordering::SeqCst) {
                Ok(vec![5502])
            } else {
                Ok(Vec::new())
            }
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5502 && self.alive.load(Ordering::SeqCst) {
                ProcProbe::Alive(ProcIdentity {
                    exe_path: self.exe.clone(),
                    start_time_ms: 1000,
                    role: ObservedProcessRole::Daemon,
                    argv_known: true,
                    data_dir: None,
                    env_known: self.env_known,
                    env_vars: self.env_vars.clone(),
                })
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
            self.signals.lock().unwrap().push((pid, sig));
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    let own_exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let old_exe = "/Applications/CashPilot2x.app/Contents/MacOS/CashPilot";
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/Users/alice".to_owned());

    // Subcase 1: 2.x helper (other exe; reg `2x:{old} --daemon` whose environment sets
    // CASHPILOT_DESKTOP_DATA_DIR=B) serves B via CASHPILOT_DESKTOP_DATA_DIR in its
    // process env.
    {
        let tmp_b = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp_b.path(), true, Some(&key));
        write_helper_record(
            tmp_b.path(),
            &HelperRecord {
                version: "2.4.0".to_owned(),
                exe: old_exe.to_owned(),
                pid: 5502,
                started: 1_700_000_000,
            },
        )
        .unwrap();
        let procs = EnvAwareHelperProcs {
            exe: old_exe.to_owned(),
            env_known: true,
            env_vars: BTreeMap::from([(
                "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
                tmp_b.path().to_string_lossy().into_owned(),
            )]),
            alive: AtomicBool::new(true),
            signals: Mutex::new(Vec::new()),
        };
        let reg = FakeRegistrar {
            registered_exe: Mutex::new(Some(old_exe.to_owned())),
            registered_exe_err: Mutex::new(None),
            // The registration's own environment names B, so it provably serves B.
            current_content: Mutex::new(Some(format!(
                "2x:{old_exe} --daemon{REG_ENV_MARK}{}",
                tmp_b.path().display()
            ))),
            writes: Mutex::new(Vec::new()),
            reloads: AtomicUsize::new(0),
            unregistered_fences: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            helper_env: Mutex::new(None),
            models_args: std::sync::atomic::AtomicBool::new(false),
            loaded_job_err: Mutex::new(None),
        };
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp_b.path(),
            Some(tmp_b.path()),
            &env,
            5600,
            Some(1),
            own_exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(out.state, TakeoverState::Done, "2x env helper: {out:?}");
        assert_eq!(
            *procs.signals.lock().unwrap(),
            vec![(5502, StopSignal::Term)],
            "2.x helper serving B via CASHPILOT_DESKTOP_DATA_DIR must be stopped"
        );
        assert_eq!(
            out.registration,
            RegistrationStatus::Rewritten,
            "2.x registration serving B must be rewritten"
        );
    }

    // Subcase 2: own-exe bare helper whose process env cannot be read (`env_known: false`)
    // during an explicit-folder takeover for B must REFUSE fail-closed.
    {
        let tmp_b = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp_b.path(), true, Some(&key));
        let procs = EnvAwareHelperProcs {
            exe: own_exe.to_owned(),
            env_known: false,
            env_vars: BTreeMap::new(),
            alive: AtomicBool::new(true),
            signals: Mutex::new(Vec::new()),
        };
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp_b.path(),
            Some(tmp_b.path()),
            &env,
            5600,
            Some(1),
            own_exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(
            out.state,
            TakeoverState::Refused,
            "bare helper with unreadable env must refuse: {out:?}"
        );
        assert_eq!(out.reason, "old_helper_alive", "{out:?}");
        assert!(
            out.detail.contains(own_exe),
            "refusal must name helper: {}",
            out.detail
        );
        assert!(procs.signals.lock().unwrap().is_empty());
    }

    // Subcase 3: direct unit checks for plist & systemd env extraction and KERN_PROCARGS2 envp.
    let plist = "<plist><dict><key>EnvironmentVariables</key><dict><key>PATH</key><string>/usr/bin</string><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/srv/cp &amp; co</string></dict></dict></plist>";
    assert_eq!(
        takeover::try_extract_plist_env_var(plist, "CASHPILOT_DESKTOP_DATA_DIR"),
        Ok(Some("/srv/cp & co".to_owned()))
    );
    let unit = "[Service]\nEnvironment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/my folder\"\n";
    assert_eq!(
        takeover::try_extract_systemd_env_var(unit, "CASHPILOT_DESKTOP_DATA_DIR"),
        Ok(Some("/srv/my folder".to_owned()))
    );
    let mut procargs = Vec::new();
    procargs.extend_from_slice(&2i32.to_ne_bytes());
    procargs.extend_from_slice(
        b"/bin/cp\0\0/bin/cp\0--daemon\0HOME=/Users/a\0CASHPILOT_DESKTOP_DATA_DIR=/srv/b\0\0",
    );
    let (argv, envp) =
        cashpilot_desktop_runtime::process_probe::parse_macos_procargs2_with_env(&procargs)
            .expect("parse procargs2 with env");
    assert_eq!(argv, vec!["/bin/cp", "--daemon"]);
    assert_eq!(
        cashpilot_desktop_runtime::process_probe::extract_env_data_dir(&envp).as_deref(),
        Some("/srv/b")
    );
}

/// R10c J2 + N3: after the first recorded launch, swapping in:
/// 1. a WAL-mode DB with `-wal` (holding `user_version = 99`) and no `-shm` (main header = 0),
/// 2. a valid Desktop DB with an extra table (`evil`) and trigger on `earnings`, or
/// 3. an unknown-table DB next to an empty 0-byte `-journal`,
///
/// must all be caught and refused with `database_incompatible`.
#[test]
fn r10c_j2_swapped_db_with_wal_extra_objects_or_empty_journal_is_refused() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let clock = FakeClock::instant();

    let setup_recorded = |tmp: &TempDir| {
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let make_ctx = |pid: u32| {
            TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                tmp.path(),
                None,
                &env,
                pid,
                Some(1),
                exe,
                30000 + i64::from(pid),
                &procs,
                &reg,
                &kc,
                &clock,
            )
        };
        let fresh = takeover::run(&make_ctx(1)).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done);
        let store =
            cashpilot_store_desktop::Store::open_with_accounts(tmp.path().join("data")).unwrap();
        drop(store);
        let recorded = takeover::run(&make_ctx(2)).unwrap();
        assert_eq!(recorded.state, TakeoverState::Done);
    };

    // Case 1: a valid Desktop DB whose main file passes on its own, copied with a `-wal`
    // that commits only `user_version=99` and NO `-shm`, while the main header has 0.
    {
        let tmp = TempDir::new().unwrap();
        setup_recorded(&tmp);

        let src = TempDir::new().unwrap();
        let src_db = src.path().join(DATABASE_NAME);
        drop(cashpilot_store_desktop::Store::open_with_accounts(src.path()).unwrap());
        let conn = rusqlite::Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA user_version = 99;",
        )
        .unwrap();
        // Control: the same main file without the `-wal` is accepted.
        {
            let main_only = TempDir::new().unwrap();
            setup_recorded(&main_only);
            let main_db = main_only.path().join("data").join(DATABASE_NAME);
            for side in ["", "-wal", "-shm"] {
                let _ = fs::remove_file(main_db.with_file_name(format!("{DATABASE_NAME}{side}")));
            }
            fs::copy(&src_db, &main_db).unwrap();
            let reg = FakeRegistrar::empty();
            let kc = FakeKeychain::default();
            let ctx = TakeoverContext::new(
                CallerRole::Window,
                TargetOs::MacOs,
                main_only.path(),
                None,
                &env,
                4,
                Some(1),
                exe,
                30004,
                &procs,
                &reg,
                &kc,
                &clock,
            );
            let out = takeover::run(&ctx).unwrap();
            assert_eq!(
                out.state,
                TakeoverState::Done,
                "control: the main file alone is a compatible Desktop database: {out:?}"
            );
        }
        // Copy db + -wal while conn holds WAL uncheckpointed, WITHOUT copying -shm.
        let live_uv: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(live_uv, 99, "control: live WAL connection must read 99");
        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let wal_path = db_path.with_file_name(format!("{DATABASE_NAME}-wal"));
        let shm_path = db_path.with_file_name(format!("{DATABASE_NAME}-shm"));
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(&wal_path);
        let _ = fs::remove_file(&shm_path);
        fs::copy(&src_db, &db_path).unwrap();
        fs::copy(src.path().join(format!("{DATABASE_NAME}-wal")), &wal_path).unwrap();
        drop(conn);

        let raw = fs::read(&db_path).unwrap();
        assert_eq!(
            u32::from_be_bytes([raw[60], raw[61], raw[62], raw[63]]),
            0,
            "control: main DB header must still have user_version=0"
        );
        assert!(wal_path.exists() && !shm_path.exists());

        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            3,
            Some(1),
            exe,
            30003,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(
            out.state,
            TakeoverState::Refused,
            "WAL-only user_version=99 swap must be refused: {out:?}"
        );
        assert_eq!(out.reason, "database_incompatible", "{out:?}");
    }

    // Case 2: valid Desktop DB plus extra table `evil` and trigger on `earnings`.
    {
        let tmp = TempDir::new().unwrap();
        setup_recorded(&tmp);

        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE evil (id INTEGER PRIMARY KEY);
             CREATE TRIGGER evil_trig AFTER INSERT ON earnings BEGIN DELETE FROM credentials; END;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
        drop(conn);

        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            4,
            Some(1),
            exe,
            30004,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(
            out.state,
            TakeoverState::Refused,
            "extra table + trigger swap must be refused: {out:?}"
        );
        assert_eq!(out.reason, "database_incompatible", "{out:?}");
    }

    // Case 3 (N3): unknown-table DB next to an empty 0-byte `-journal`.
    {
        let tmp = TempDir::new().unwrap();
        setup_recorded(&tmp);

        let db_path = tmp.path().join("data").join(DATABASE_NAME);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-wal")));
        let _ = fs::remove_file(db_path.with_file_name(format!("{DATABASE_NAME}-shm")));
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (id INTEGER PRIMARY KEY);")
            .unwrap();
        drop(conn);
        fs::write(
            db_path.with_file_name(format!("{DATABASE_NAME}-journal")),
            b"",
        )
        .unwrap();

        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            5,
            Some(1),
            exe,
            30005,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(
            out.state,
            TakeoverState::Refused,
            "unknown-table DB with empty -journal must be refused: {out:?}"
        );
        assert_eq!(out.reason, "database_incompatible", "{out:?}");
    }
}

// ---------------------------------------------------------------------------
// R10d: a helper or registration is ours only when what is read from it proves it.
// ---------------------------------------------------------------------------

const R10D_EXE: &str = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

/// One live process with a fully described identity; it exits on the first signal.
struct OneProc {
    pid: u32,
    id: ProcIdentity,
    alive: std::sync::atomic::AtomicBool,
    signals: Mutex<Vec<(u32, StopSignal)>>,
}

impl OneProc {
    fn new(pid: u32, id: ProcIdentity) -> Self {
        Self {
            pid,
            id,
            alive: std::sync::atomic::AtomicBool::new(true),
            signals: Mutex::new(Vec::new()),
        }
    }
    fn signals(&self) -> Vec<(u32, StopSignal)> {
        self.signals.lock().unwrap().clone()
    }
}

impl ProcessTable for OneProc {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(if self.alive.load(Ordering::SeqCst) {
            vec![self.pid]
        } else {
            Vec::new()
        })
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        if pid == self.pid && self.alive.load(Ordering::SeqCst) {
            ProcProbe::Alive(self.id.clone())
        } else {
            ProcProbe::Gone
        }
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        self.signals.lock().unwrap().push((pid, sig));
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// A `--daemon` process identity. `env: None` means its environment could not be read.
fn r10d_daemon(
    role: ObservedProcessRole,
    data_dir: Option<&Path>,
    env: Option<BTreeMap<String, String>>,
) -> ProcIdentity {
    ProcIdentity {
        exe_path: R10D_EXE.to_owned(),
        start_time_ms: 1000,
        role,
        argv_known: true,
        data_dir: data_dir.map(|d| d.to_string_lossy().into_owned()),
        env_known: env.is_some(),
        env_vars: env.unwrap_or_default(),
    }
}

fn r10d_registrar(content: Option<String>) -> FakeRegistrar {
    let reg = FakeRegistrar::empty();
    if content.is_some() {
        *reg.registered_exe.lock().unwrap() = Some(R10D_EXE.to_owned());
    }
    *reg.current_content.lock().unwrap() = content;
    reg
}

/// Run one takeover for `app_dir` (a Go 2.x install) with `procs` and `reg`.
fn r10d_run(
    os: TargetOs,
    app_dir: &Path,
    custom: Option<&Path>,
    env: &BTreeMap<String, String>,
    procs: &dyn ProcessTable,
    reg: &dyn HelperRegistrar,
) -> takeover::TakeoverOutcome {
    let key = generate_master_key();
    create_go_2x_fixture(app_dir, true, Some(&key));
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        os,
        app_dir,
        custom,
        env,
        5600,
        Some(1),
        R10D_EXE,
        5000,
        procs,
        reg,
        &kc,
        &clock,
    );
    takeover::run(&ctx).unwrap()
}

/// R10d J1: when the takeover folder B comes from `CASHPILOT_DESKTOP_DATA_DIR` (macOS) or
/// `XDG_DATA_HOME` (Linux), a bare `--daemon` helper whose own environment has neither
/// serves the OS default folder, never B. Takeover leaves that helper running and never
/// rewrites the bare registration, which may serve either folder: it refuses instead.
#[test]
fn r10d_j1_env_or_xdg_folder_never_claims_a_bare_default_folder_helper() {
    // (takeover env, the bare helper's own env), both rooted at `base`.
    let macos_env_var = |base: &Path| {
        let home = base.join("home").to_string_lossy().into_owned();
        (
            BTreeMap::from([
                ("HOME".to_owned(), home.clone()),
                (
                    DATA_DIR_ENV.to_owned(),
                    base.join("B").to_string_lossy().into_owned(),
                ),
            ]),
            BTreeMap::from([("HOME".to_owned(), home)]),
        )
    };
    let linux_xdg = |base: &Path| {
        let home = base.join("home").to_string_lossy().into_owned();
        (
            BTreeMap::from([
                ("HOME".to_owned(), home.clone()),
                (
                    "XDG_DATA_HOME".to_owned(),
                    base.join("xdg").to_string_lossy().into_owned(),
                ),
            ]),
            BTreeMap::from([("HOME".to_owned(), home)]),
        )
    };
    type Setup<'a> = &'a dyn Fn(&Path) -> (BTreeMap<String, String>, BTreeMap<String, String>);
    let mut cases: Vec<(&str, TargetOs, Setup<'_>)> = vec![(
        "macOS CASHPILOT_DESKTOP_DATA_DIR",
        TargetOs::MacOs,
        &macos_env_var,
    )];
    // An `XDG_DATA_HOME` counts only when rooted at `/`, which a Windows host's
    // temporary folder never is.
    if cfg!(unix) {
        cases.push(("Linux XDG_DATA_HOME", TargetOs::Linux, &linux_xdg));
    }
    for (label, os, setup) in cases {
        for with_registration in [true, false] {
            let tmp = TempDir::new().unwrap();
            let (env, helper_env) = setup(tmp.path());
            // Resolved the way the desktop binary resolves it (main.rs).
            let (app_dir, custom) = resolve_app_dir_and_override_for(os, None, &env).unwrap();
            assert!(custom.is_some(), "{label}: B is an explicit folder");
            // The bare helper runs with this user's HOME and no override of its own.
            let procs = OneProc::new(
                5501,
                r10d_daemon(ObservedProcessRole::Daemon, None, Some(helper_env)),
            );
            let reg = r10d_registrar(with_registration.then(|| format!("2x:{R10D_EXE} --daemon")));
            let out = r10d_run(os, &app_dir, custom.as_deref(), &env, &procs, &reg);
            assert!(
                procs.signals().is_empty(),
                "{label}: a helper serving the default folder was stopped for B"
            );
            if with_registration {
                // The bare registration may serve either folder: refuse, write nothing.
                assert_eq!(out.state, TakeoverState::Refused, "{label}: {out:?}");
                assert_eq!(out.reason, "old_helper_alive", "{label}: {out:?}");
                assert!(
                    reg.writes.lock().unwrap().is_empty(),
                    "{label}: the bare registration was rewritten: {:?}",
                    reg.writes.lock().unwrap()
                );
            } else {
                // The helper is proven to serve another folder: it keeps running.
                assert_eq!(out.state, TakeoverState::Done, "{label}: {out:?}");
            }
        }
    }
}

/// R10d M2: when a helper's environment cannot be read (always on Windows), takeover
/// does not assume it serves the default folder. Only proof read from the process
/// itself stops it: an explicit `--data-dir`, or this folder's `helper-version` record
/// naming its PID, start time and executable. Anything else refuses.
#[test]
fn r10d_m2_unreadable_env_needs_proof_before_any_stop() {
    let run = |data_dir: Option<&str>, record: Option<(u32, i64)>| {
        let tmp = TempDir::new().unwrap();
        let env = BTreeMap::from([(
            "HOME".to_owned(),
            tmp.path().join("home").to_string_lossy().into_owned(),
        )]);
        // A default-folder takeover: the helper's folder is not given by any override.
        let (app_dir, custom) =
            resolve_app_dir_and_override_for(TargetOs::MacOs, None, &env).unwrap();
        assert!(custom.is_none());
        let key = generate_master_key();
        create_go_2x_fixture(&app_dir, true, Some(&key));
        if let Some((pid, started)) = record {
            write_helper_record(
                &app_dir,
                &HelperRecord {
                    version: "2.4.0".to_owned(),
                    exe: R10D_EXE.to_owned(),
                    pid,
                    started,
                },
            )
            .unwrap();
        }
        let dir = data_dir.map(|d| {
            if d == "this" {
                app_dir.clone()
            } else {
                tmp.path().join(d)
            }
        });
        let procs = OneProc::new(
            5701,
            r10d_daemon(ObservedProcessRole::Daemon, dir.as_deref(), None),
        );
        let reg = r10d_registrar(None);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app_dir,
            None,
            &env,
            5600,
            Some(1),
            R10D_EXE,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        (out, procs.signals())
    };

    let (out, signals) = run(None, None);
    assert_eq!(out.state, TakeoverState::Refused, "no proof: {out:?}");
    assert_eq!(out.reason, "old_helper_alive");
    assert!(
        out.detail.contains("environment cannot be read"),
        "{}",
        out.detail
    );
    assert!(signals.is_empty(), "no proof: helper signalled");

    let (out, signals) = run(None, Some((5701, 1000)));
    assert_eq!(out.state, TakeoverState::Done, "record names it: {out:?}");
    assert_eq!(signals, vec![(5701, StopSignal::Term)]);

    let (out, signals) = run(None, Some((5701, 999)));
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "record start differs: {out:?}"
    );
    assert!(signals.is_empty());

    let (out, signals) = run(None, Some((5702, 1000)));
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "record pid differs: {out:?}"
    );
    assert!(signals.is_empty());

    let (out, signals) = run(Some("this"), None);
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "--data-dir names it: {out:?}"
    );
    assert_eq!(signals, vec![(5701, StopSignal::Term)]);

    let (out, signals) = run(Some("elsewhere"), None);
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "--data-dir names another: {out:?}"
    );
    assert!(
        signals.is_empty(),
        "a helper for another folder was stopped"
    );
}

/// R10d M2: a registration whose environment cannot be read is never treated as
/// having none: takeover refuses with the read error.
#[test]
fn r10d_m2_registration_env_read_error_refuses() {
    struct UnreadableEnvRegistrar {
        writes: AtomicUsize,
    }
    impl HelperRegistrar for UnreadableEnvRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(Some(R10D_EXE.to_owned()))
        }
        fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
            Ok(args == ["--daemon".to_owned()])
        }
        fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
            Err("cannot read LaunchAgent plist: permission denied".to_owned())
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            Ok(RewriteResult::Rewritten)
        }
    }
    let tmp = TempDir::new().unwrap();
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = UnreadableEnvRegistrar {
        writes: AtomicUsize::new(0),
    };
    let out = r10d_run(TargetOs::MacOs, tmp.path(), None, &env, &procs, &reg);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "old_helper_alive", "{out:?}");
    assert!(out.detail.contains("permission denied"), "{}", out.detail);
    assert_eq!(reg.writes.load(Ordering::SeqCst), 0);
}

/// R10d M3: the registration and process environment readers return a value only for
/// forms they read exactly, verbatim; any other form fails so takeover refuses.
#[test]
fn r10d_m3_env_readers_refuse_forms_they_do_not_read() {
    use cashpilot_desktop_runtime::paths::helper_env_app_dir_for;
    use cashpilot_desktop_runtime::process_probe::{
        extract_folder_env, parse_macos_procargs2_argv_and_folder_env,
    };
    use takeover::{systemd_dropin_for, try_extract_plist_env_var, try_extract_systemd_env_var};
    const K: &str = "CASHPILOT_DESKTOP_DATA_DIR";

    // systemd: exact forms.
    let ok = |unit: &str| try_extract_systemd_env_var(unit, K);
    assert_eq!(
        ok("[Service]\nEnvironment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/a \"\n"),
        Ok(Some("/srv/a ".to_owned())),
        "kept verbatim"
    );
    assert_eq!(
        ok("[Service]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=\"/srv/my folder\"\n"),
        Ok(Some("/srv/my folder".to_owned())),
        "quote inside a word"
    );
    assert_eq!(
        ok("[Service]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=/a\nEnvironment=\n"),
        Ok(None),
        "an empty Environment= clears"
    );
    assert_eq!(
        ok("[Service]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=/a%%b\n"),
        Ok(Some("/a%b".to_owned()))
    );
    assert_eq!(ok("[Service]\nExecStart=/x --daemon\n"), Ok(None));
    // systemd: forms it does not read.
    for (label, unit) in [
        (
            "EnvironmentFile",
            "[Service]\nEnvironmentFile=/etc/cp.env\n",
        ),
        (
            "UnsetEnvironment",
            "[Service]\nUnsetEnvironment=CASHPILOT_DESKTOP_DATA_DIR\n",
        ),
        (
            "% specifier",
            "[Service]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=%h/cp\n",
        ),
        (
            "backslash escape",
            "[Service]\nEnvironment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/a\\x20b\"\n",
        ),
        (
            "line continuation",
            "[Service]\nEnvironment=A=1 \\\n CASHPILOT_DESKTOP_DATA_DIR=/srv/b\n",
        ),
        (
            "another folder variable",
            "[Service]\nEnvironment=HOME=/srv/home\n",
        ),
        (
            "XDG_DATA_HOME",
            "[Service]\nEnvironment=XDG_DATA_HOME=/srv/xdg\n",
        ),
        (
            "outside [Service]",
            "[Unit]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=/srv/a\n",
        ),
        (
            "unterminated quote",
            "[Service]\nEnvironment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/a\n",
        ),
    ] {
        assert!(ok(unit).is_err(), "{label}: {:?}", ok(unit));
    }
    // systemd drop-ins make the environment unknown.
    let home = TempDir::new().unwrap();
    assert_eq!(systemd_dropin_for(home.path()), Ok(None));
    let dropin_dir = home
        .path()
        .join(".config/systemd/user/cashpilot-helper.service.d");
    fs::create_dir_all(&dropin_dir).unwrap();
    fs::write(dropin_dir.join("README"), "not a drop-in").unwrap();
    assert_eq!(systemd_dropin_for(home.path()), Ok(None));
    fs::write(
        dropin_dir.join("override.conf"),
        "[Service]\nEnvironment=X=1\n",
    )
    .unwrap();
    assert_eq!(
        systemd_dropin_for(home.path()),
        Ok(Some(dropin_dir.join("override.conf")))
    );

    // LaunchAgent plist: through the validated parser, verbatim.
    let plist = |env: &str| {
        format!(
            "<?xml version=\"1.0\"?>\n<plist version=\"1.0\"><dict><key>Label</key><string>x</string>{env}</dict></plist>"
        )
    };
    let read = |env: &str| try_extract_plist_env_var(&plist(env), K);
    assert_eq!(read(""), Ok(None));
    assert_eq!(
        read(
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string> /srv/a </string></dict>"
        ),
        Ok(Some(" /srv/a ".to_owned())),
        "kept verbatim"
    );
    assert_eq!(
        read(
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string/><key>PATH</key><string>/srv/shifted</string></dict>"
        ),
        Ok(None),
        "an empty <string/> never takes the next key's value"
    );
    assert_eq!(
        read(
            "<!-- <key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/srv/c</string></dict> -->"
        ),
        Ok(None),
        "commented-out text is not the environment"
    );
    for (label, env) in [
        (
            "duplicate key",
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/a</string><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/b</string></dict>",
        ),
        (
            "duplicate block",
            "<key>EnvironmentVariables</key><dict></dict><key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/b</string></dict>",
        ),
        (
            "non-string value",
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><integer>1</integer></dict>",
        ),
        (
            "HOME",
            "<key>EnvironmentVariables</key><dict><key>HOME</key><string>/srv/home</string></dict>",
        ),
        (
            "malformed",
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key></dict>",
        ),
        (
            "uppercase hex CharRef",
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/srv/&#X41;</string></dict>",
        ),
    ] {
        assert!(read(env).is_err(), "{label}: {:?}", read(env));
    }
    assert_eq!(
        read(
            "<key>EnvironmentVariables</key><dict><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/srv/&#x41;</string></dict>"
        ),
        Ok(Some("/srv/A".to_owned())),
        "lowercase hex CharRef"
    );

    // Process environment: verbatim, the first entry wins (Go `copyenv`).
    let env = extract_folder_env(&[
        "CASHPILOT_DESKTOP_DATA_DIR=/first ",
        "PATH=/usr/bin",
        "CASHPILOT_DESKTOP_DATA_DIR=/second",
        "HOME=/Users/a",
    ]);
    assert_eq!(env.get(K).map(String::as_str), Some("/first "));
    assert_eq!(env.get("HOME").map(String::as_str), Some("/Users/a"));
    assert!(!env.contains_key("PATH"));
    // An empty entry ends KERN_PROCARGS2's environment list; a folder variable after it
    // makes the environment unknown rather than read short.
    let procargs = |tail: &[u8]| {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/bin/cp\0\0/bin/cp\0--daemon\0");
        buf.extend_from_slice(tail);
        buf
    };
    let (_, env) = parse_macos_procargs2_argv_and_folder_env(&procargs(
        b"HOME=/Users/a\0\0executable_path=/bin/cp\0",
    ))
    .unwrap();
    assert_eq!(
        env.unwrap().get("HOME").map(String::as_str),
        Some("/Users/a")
    );
    let (argv, env) = parse_macos_procargs2_argv_and_folder_env(&procargs(
        b"HOME=/Users/a\0\0CASHPILOT_DESKTOP_DATA_DIR=/srv/b\0",
    ))
    .unwrap();
    assert_eq!(argv, vec!["/bin/cp", "--daemon"]);
    assert_eq!(
        env, None,
        "a hidden folder variable makes the environment unknown"
    );

    // A helper's own folder, resolved as Go 2.4.0 does, or refused when it depends on
    // the helper's working folder.
    let dir = |os, pairs: &[(&str, &str)]| {
        helper_env_app_dir_for(
            os,
            &pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    };
    assert_eq!(
        dir(TargetOs::MacOs, &[("HOME", "/Users/a")]),
        Ok(PathBuf::from(
            "/Users/a/Library/Application Support/com.cashpilot.desktop"
        ))
    );
    assert_eq!(
        dir(
            TargetOs::Linux,
            &[("HOME", "/home/a"), ("XDG_DATA_HOME", "/x")]
        ),
        Ok(PathBuf::from("/x/cashpilot-desktop"))
    );
    assert_eq!(
        dir(TargetOs::Linux, &[("HOME", "/home/a"), (K, "/srv/cp ")]),
        Ok(PathBuf::from("/srv/cp "))
    );
    for (label, os, pairs) in [
        (
            "relative override",
            TargetOs::MacOs,
            vec![("HOME", "/Users/a"), (K, "cp")],
        ),
        (
            "blank override",
            TargetOs::MacOs,
            vec![("HOME", "/Users/a"), (K, "  ")],
        ),
        (
            "relative XDG_DATA_HOME",
            TargetOs::Linux,
            vec![("HOME", "/home/a"), ("XDG_DATA_HOME", "xdg")],
        ),
        (
            "'..' in HOME",
            TargetOs::Linux,
            vec![("HOME", "/home/a/../b")],
        ),
        ("no HOME", TargetOs::MacOs, vec![]),
    ] {
        assert!(dir(os, &pairs).is_err(), "{label}");
    }
}

/// R10d N2: two folders are the same only by real identity. A `..` that may cross a
/// symlink refuses, and a folder literally named `<B> (deleted)` is not B.
#[cfg(unix)]
#[test]
fn r10d_n2_folder_identity_is_never_decided_from_text() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("B");
    fs::create_dir_all(tmp.path().join("elsewhere/sub")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("elsewhere/sub"), tmp.path().join("link")).unwrap();
    let env = BTreeMap::new();

    // `<tmp>/link/../B` cleans lexically to `<tmp>/B`, but `link/..` is `<tmp>/elsewhere`.
    let dotdot = tmp.path().join("link").join("..").join("B");
    let procs = OneProc::new(
        5801,
        r10d_daemon(ObservedProcessRole::Daemon, Some(&dotdot), None),
    );
    let reg = r10d_registrar(None);
    let out = r10d_run(TargetOs::MacOs, &app, Some(&app), &env, &procs, &reg);
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "'..' across a symlink: {out:?}"
    );
    assert!(
        procs.signals().is_empty(),
        "'..' across a symlink: helper signalled"
    );

    // On Linux `same_path` strips " (deleted)" from executables; a folder never.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("B");
    let deleted = PathBuf::from(format!("{} (deleted)", app.display()));
    let procs = OneProc::new(
        5802,
        r10d_daemon(ObservedProcessRole::Daemon, Some(&deleted), None),
    );
    let reg = r10d_registrar(None);
    let out = r10d_run(TargetOs::Linux, &app, Some(&app), &env, &procs, &reg);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(
        procs.signals().is_empty(),
        "a helper for '<B> (deleted)' was stopped as B's"
    );
}

/// R10d J1(a): the role check runs before the folder check, in the pre-stop scan and in
/// the post-stop rescan. A window or another CashPilot role refuses even when its
/// `--data-dir` names another folder, so it is never skipped as another install's helper.
#[test]
fn r10d_j1a_role_check_runs_before_the_folder_check() {
    // Pre-stop scan: a window that quits before the post-stop rescan (it is listed
    // only once), so only the pre-stop scan can refuse it.
    struct WindowListedOnce {
        id: ProcIdentity,
        lists: AtomicUsize,
    }
    impl ProcessTable for WindowListedOnce {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(if self.lists.fetch_add(1, Ordering::SeqCst) == 0 {
                vec![5901]
            } else {
                Vec::new()
            })
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            if pid == 5901 && self.lists.load(Ordering::SeqCst) == 1 {
                ProcProbe::Alive(self.id.clone())
            } else {
                ProcProbe::Gone
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            Ok(())
        }
    }
    for role in [ObservedProcessRole::Window, ObservedProcessRole::Other] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("B");
        let procs = WindowListedOnce {
            id: r10d_daemon(role, Some(&tmp.path().join("A")), Some(BTreeMap::new())),
            lists: AtomicUsize::new(0),
        };
        let reg = r10d_registrar(None);
        let out = r10d_run(
            TargetOs::MacOs,
            &app,
            Some(&app),
            &BTreeMap::new(),
            &procs,
            &reg,
        );
        assert_eq!(
            out.state,
            TakeoverState::Refused,
            "pre-stop {role:?}: {out:?}"
        );
        assert_eq!(out.reason, "old_helper_alive", "pre-stop {role:?}: {out:?}");
    }

    // Post-stop rescan: this folder's old helper is stopped, and a window for another
    // folder appears only then.
    struct WindowAfterStop {
        app: PathBuf,
        other: PathBuf,
        stopped: std::sync::atomic::AtomicBool,
    }
    impl ProcessTable for WindowAfterStop {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![if self.stopped.load(Ordering::SeqCst) {
                5903
            } else {
                5902
            }])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            match (pid, self.stopped.load(Ordering::SeqCst)) {
                (5902, false) => ProcProbe::Alive(r10d_daemon(
                    ObservedProcessRole::Daemon,
                    Some(&self.app),
                    None,
                )),
                (5903, true) => ProcProbe::Alive(r10d_daemon(
                    ObservedProcessRole::Window,
                    Some(&self.other),
                    Some(BTreeMap::new()),
                )),
                _ => ProcProbe::Gone,
            }
        }
        fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("B");
    let procs = WindowAfterStop {
        app: app.clone(),
        other: tmp.path().join("A"),
        stopped: std::sync::atomic::AtomicBool::new(false),
    };
    let reg = r10d_registrar(None);
    let out = r10d_run(
        TargetOs::MacOs,
        &app,
        Some(&app),
        &BTreeMap::new(),
        &procs,
        &reg,
    );
    assert!(
        procs.stopped.load(Ordering::SeqCst),
        "the old helper was stopped first"
    );
    assert_eq!(out.state, TakeoverState::Refused, "post-stop: {out:?}");
    assert_eq!(out.reason, "old_helper_alive", "post-stop: {out:?}");
}

/// takeover.rs:1160: a compatible database that the unlocked Done check asked to record
/// is replaced by an incompatible one before the lock is taken. The check under the lock
/// sees the change and sends the launch back through preflight, which refuses, instead
/// of returning Done.
#[test]
fn r11_changed_generation_under_the_lock_goes_back_through_preflight() {
    struct SwapDbOnRegistrationRead {
        db: PathBuf,
        reads: AtomicUsize,
    }
    impl HelperRegistrar for SwapDbOnRegistrationRead {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            // The Done path reads the registration right before it takes the lock.
            if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
                let conn = rusqlite::Connection::open(&self.db).unwrap();
                conn.execute_batch(
                    "CREATE TABLE evil (id INTEGER PRIMARY KEY);
                     PRAGMA wal_checkpoint(TRUNCATE);",
                )
                .unwrap();
            }
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            Ok(RewriteResult::Unchanged)
        }
    }

    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let clock = FakeClock::instant();
    let kc = FakeKeychain::default();
    let tmp = TempDir::new().unwrap();
    let fresh_reg = FakeRegistrar::empty();
    let ctx_for = |pid: u32, reg: &dyn HelperRegistrar| -> takeover::TakeoverOutcome {
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            tmp.path(),
            None,
            &env,
            pid,
            Some(1),
            exe,
            40000 + i64::from(pid),
            &procs,
            reg,
            &kc,
            &clock,
        );
        takeover::run(&ctx).unwrap()
    };
    assert_eq!(ctx_for(1, &fresh_reg).state, TakeoverState::Done);
    // A compatible database appears after the fresh-install record: the next launch
    // validates it and asks to record it.
    drop(Store::open_with_accounts(tmp.path().join("data")).unwrap());
    let swapping = SwapDbOnRegistrationRead {
        db: tmp.path().join("data").join(DATABASE_NAME),
        reads: AtomicUsize::new(0),
    };
    let out = ctx_for(2, &swapping);
    assert!(swapping.reads.load(Ordering::SeqCst) >= 1, "the swap ran");
    assert_eq!(
        out.state,
        TakeoverState::Refused,
        "a database swapped before the lock must not return Done: {out:?}"
    );
    assert_eq!(out.reason, "database_incompatible", "{out:?}");
}

/// R11 m5: LaunchAgent arguments are compared as launchd reads them. A numeric character
/// reference (`&#32;`, `&#x20;`) decodes to its character, CDATA stays literal, and
/// literal whitespace is kept; a plist this reader cannot read exactly gives no
/// arguments, so callers fail closed.
#[test]
fn r11_launch_agent_arguments_are_read_as_plist_strings() {
    use cashpilot_desktop_runtime::takeover::{
        extract_plist_first_program_arg, extract_plist_program_args,
    };
    let wrap = |args: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>cloud.geiser.cashpilot.desktop</string>\n\t<key>ProgramArguments</key>\n\t<array>{args}</array>\n</dict>\n</plist>\n"
        )
    };
    let plist = wrap(
        "<string>/Applications/R&#x26;D/CashPilot</string><string>--daemon</string><string>--data-dir</string><string>/tmp/My&#32;Data <![CDATA[&amp;]]></string>",
    );
    assert_eq!(
        extract_plist_program_args(&plist),
        Some(vec![
            "/Applications/R&D/CashPilot".to_owned(),
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            "/tmp/My Data &amp;".to_owned(),
        ])
    );
    assert_eq!(
        extract_plist_first_program_arg(&plist).as_deref(),
        Some("/Applications/R&D/CashPilot")
    );
    // Forms that cannot be read exactly give no arguments.
    for bad in [
        wrap("<string>/x</string><integer>1</integer>"),
        wrap("<string>/x&#0;</string>"),
        wrap("<string>/x&unknown;</string>"),
        format!(
            "{}<!-- trailing -->junk",
            wrap("<string>/x</string>").trim_end()
        ),
        "<plist><dict><key>ProgramArguments</key><array><string>/a</string></array><key>ProgramArguments</key><array><string>/b</string></array></dict></plist>".to_owned(),
    ] {
        assert_eq!(extract_plist_program_args(&bad), None, "{bad}");
    }
}

/// R11 FpR-f / M1: a bare `--daemon` registration takes its folder from the environment
/// its supervisor gives it, not from this session's. When that environment points at
/// another folder, takeover of the default folder leaves the registration alone: no
/// fence, no rewrite. When it resolves to this folder, the registration is taken over.
#[test]
fn r11_bare_registration_is_decided_by_the_supervisor_environment() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let run_with = |app: &Path, helper_env: BTreeMap<String, String>| {
        let key = generate_master_key();
        create_go_2x_fixture(app, true, Some(&key));
        let procs = FakeProcessTable::serving(app);
        let reg = FakeRegistrar::with_2x(exe);
        *reg.helper_env.lock().unwrap() = Some(helper_env);
        let kc = FakeKeychain::with_master_key(&key);
        let clock = FakeClock::instant();
        let env = BTreeMap::new();
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            app,
            None,
            &env,
            4000,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        );
        let out = takeover::run(&ctx).unwrap();
        (out, reg.fences.load(Ordering::SeqCst), reg.write_count())
    };

    let tmp = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let (out, fences, writes) = run_with(
        tmp.path(),
        BTreeMap::from([(
            DATA_DIR_ENV.to_owned(),
            elsewhere.path().to_string_lossy().into_owned(),
        )]),
    );
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(
        fences, 0,
        "another folder's registration must not be fenced"
    );
    assert_eq!(
        writes, 0,
        "another folder's registration must not be rewritten"
    );

    // The same registration whose environment resolves to this folder is taken over.
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let (out, fences, _) = run_with(
        &app,
        BTreeMap::from([(
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        )]),
    );
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(fences, 1, "this folder's registration is fenced");
}

/// R11 FpR-9: a legacy unit that sets a literal `XDG_DATA_HOME` (or `HOME`) is read and
/// resolved, not refused; the unit's settings sit on top of the user manager's, and an
/// empty `Environment=` clears the unit's earlier ones. Forms that cannot be read
/// exactly still fail, and so does a quoted value from the manager.
#[test]
fn r11_systemd_folder_settings_are_resolved_not_refused() {
    use cashpilot_desktop_runtime::takeover::{
        helper_folder_for, parse_systemd_show_environment, supervised_helper_env,
        try_extract_systemd_folder_env,
    };
    let daemon = ["--daemon".to_owned()];
    let unit = "[Service]\nExecStart=/opt/cp --daemon\nEnvironment=XDG_DATA_HOME=/srv/cp OTHER=1\n";
    let own = try_extract_systemd_folder_env(unit).unwrap();
    assert_eq!(
        own,
        BTreeMap::from([("XDG_DATA_HOME".to_owned(), "/srv/cp".to_owned())])
    );
    let manager = parse_systemd_show_environment(
        "LANG=C.UTF-8\nHOME=/home/u\nXDG_DATA_HOME=/home/u/.data\nPATH=/usr/bin\n",
    )
    .unwrap();
    let env = supervised_helper_env(manager.clone(), own, None);
    assert_eq!(
        helper_folder_for(TargetOs::Linux, &daemon, &env).unwrap(),
        PathBuf::from("/srv/cp/cashpilot-desktop")
    );
    // Without the unit's setting the manager's XDG_DATA_HOME decides.
    let env = supervised_helper_env(manager, BTreeMap::new(), Some("/x".to_owned()));
    assert_eq!(
        helper_folder_for(TargetOs::Linux, &daemon, &env).unwrap(),
        PathBuf::from("/home/u/.data/cashpilot-desktop")
    );
    // An empty Environment= clears the unit's earlier settings.
    let cleared = try_extract_systemd_folder_env(
        "[Service]\nEnvironment=HOME=/a\nEnvironment=\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=/d\n",
    )
    .unwrap();
    assert_eq!(
        cleared,
        BTreeMap::from([("CASHPILOT_DESKTOP_DATA_DIR".to_owned(), "/d".to_owned())])
    );
    // The account home stands in only when nothing sets HOME.
    let env = supervised_helper_env(BTreeMap::new(), BTreeMap::new(), Some("/home/v".to_owned()));
    assert_eq!(
        helper_folder_for(TargetOs::Linux, &daemon, &env).unwrap(),
        PathBuf::from("/home/v/.local/share/cashpilot-desktop")
    );
    for bad in [
        "[Service]\nEnvironment=XDG_DATA_HOME=%h/cp\n",
        "[Service]\nEnvironmentFile=/etc/cp.env\n",
        "[Service]\nEnvironment=\"XDG_DATA_HOME=/srv/c\\p\"\n",
        "[Unit]\nEnvironment=HOME=/a\n",
    ] {
        assert!(try_extract_systemd_folder_env(bad).is_err(), "{bad}");
    }
    assert!(parse_systemd_show_environment("HOME=$'/home/\\nu'\n").is_err());
    // Relative folders and unknown argument lists are not guessed.
    let rel = BTreeMap::from([("XDG_DATA_HOME".to_owned(), "srv".to_owned())]);
    assert!(helper_folder_for(TargetOs::Linux, &daemon, &rel).is_err());
    assert!(helper_folder_for(TargetOs::Linux, &["--other".to_owned()], &env).is_err());
}

/// R11 FpR-k: the folder of the job launchd has loaded is read from `launchctl print`
/// (its arguments, its own and inherited environment), with the user domain's
/// variables and the account home underneath, before the fence may unload it.
#[test]
fn r11_loaded_launch_agent_folder_is_read_from_launchctl_print() {
    use cashpilot_desktop_runtime::takeover::{loaded_job_folder, parse_launchctl_print_job};
    let print = |args: &str, env: &str| {
        format!(
            "gui/501/cloud.geiser.cashpilot.desktop = {{\n\tactive count = 0\n\tpath = /Users/u/Library/LaunchAgents/x.plist\n\tstate = not running\n\n\tprogram = /Applications/Old.app/Contents/MacOS/Old\n\targuments = {{\n\t\t/Applications/Old.app/Contents/MacOS/Old\n{args}\t}}\n\n\tinherited environment = {{\n\t\tSSH_AUTH_SOCK => /tmp/s\n\t}}\n\n\tdefault environment = {{\n\t\tPATH => /usr/bin\n\t}}\n\n\tenvironment = {{\n{env}\t\tXPC_SERVICE_NAME => x\n\t}}\n\n\tspawn type = daemon (3)\n\tendpoints = {{\n\t\t\"x\" = {{\n\t\t\tport = 0\n\t\t}}\n\t}}\n}}\n"
        )
    };
    let home = Some("/Users/u".to_owned());
    // Bare job: the account home decides.
    let b = parse_launchctl_print_job(&print("\t\t--daemon\n", "")).unwrap();
    assert_eq!(
        loaded_job_folder(&b, BTreeMap::new(), home.clone()).unwrap(),
        PathBuf::from("/Users/u/Library/Application Support/com.cashpilot.desktop")
    );
    // The job's own CASHPILOT_DESKTOP_DATA_DIR wins over the domain's.
    let b = parse_launchctl_print_job(&print(
        "\t\t--daemon\n",
        "\t\tCASHPILOT_DESKTOP_DATA_DIR => /Volumes/A/cp\n",
    ))
    .unwrap();
    let domain = BTreeMap::from([(DATA_DIR_ENV.to_owned(), "/Volumes/B/cp".to_owned())]);
    assert_eq!(
        loaded_job_folder(&b, domain.clone(), home.clone()).unwrap(),
        PathBuf::from("/Volumes/A/cp")
    );
    // A bare job in a domain with launchctl setenv serves the domain's folder.
    let b = parse_launchctl_print_job(&print("\t\t--daemon\n", "")).unwrap();
    assert_eq!(
        loaded_job_folder(&b, domain, home.clone()).unwrap(),
        PathBuf::from("/Volumes/B/cp")
    );
    // An explicit --data-dir names the folder.
    let b = parse_launchctl_print_job(&print(
        "\t\t--daemon\n\t\t--data-dir\n\t\t/Volumes/C/cp\n",
        "",
    ))
    .unwrap();
    assert_eq!(
        loaded_job_folder(&b, BTreeMap::new(), home.clone()).unwrap(),
        PathBuf::from("/Volumes/C/cp")
    );
    // Output that cannot be read exactly, or a folder that cannot be told, is refused.
    assert!(parse_launchctl_print_job("gui/501/x = {\n\tprogram = /a\n}\n").is_err());
    assert!(parse_launchctl_print_job("gui/501/x = {\n\targuments = {\n\t\t/a\n").is_err());
    let b = parse_launchctl_print_job(&print("\t\t--weird\n", "")).unwrap();
    assert!(loaded_job_folder(&b, BTreeMap::new(), home).is_err());
    let b = parse_launchctl_print_job(&print("\t\t--daemon\n", "")).unwrap();
    assert!(
        loaded_job_folder(&b, BTreeMap::new(), None).is_err(),
        "no HOME anywhere: the folder is unknown"
    );
}

/// R11: the LaunchAgent's own folder settings are read through the validated plist
/// reader; a duplicate or non-string setting fails.
#[test]
fn r11_launch_agent_folder_settings_are_read_structurally() {
    use cashpilot_desktop_runtime::helper::try_extract_plist_folder_env;
    let wrap = |env: &str| {
        format!(
            "<plist version=\"1.0\"><dict><key>ProgramArguments</key><array><string>/a</string><string>--daemon</string></array><key>EnvironmentVariables</key><dict>{env}</dict></dict></plist>"
        )
    };
    assert_eq!(
        try_extract_plist_folder_env(&wrap(
            "<key>HOME</key><string>/Users/x</string><key>PATH</key><string>/bin</string><key>CASHPILOT_DESKTOP_DATA_DIR</key><string>/V&#32;A</string>"
        ))
        .unwrap(),
        BTreeMap::from([
            ("CASHPILOT_DESKTOP_DATA_DIR".to_owned(), "/V A".to_owned()),
            ("HOME".to_owned(), "/Users/x".to_owned()),
        ])
    );
    for bad in [
        wrap("<key>HOME</key><string>/a</string><key>HOME</key><string>/b</string>"),
        wrap("<key>HOME</key><integer>1</integer>"),
    ] {
        assert!(try_extract_plist_folder_env(&bad).is_err(), "{bad}");
    }
}

// ---------------------------------------------------------------------------
// Round 12
// ---------------------------------------------------------------------------

/// A registrar whose account-wide registration lock is a real file lock, and which
/// records, at every fence and rewrite, whether that lock was held by someone else.
struct LockingRegistrar {
    inner: FakeRegistrar,
    lock_path: PathBuf,
    held_at_change: AtomicUsize,
    free_at_change: AtomicUsize,
}

impl LockingRegistrar {
    fn new(inner: FakeRegistrar, lock_path: PathBuf) -> Self {
        Self {
            inner,
            lock_path,
            held_at_change: AtomicUsize::new(0),
            free_at_change: AtomicUsize::new(0),
        }
    }

    fn note_lock(&self) {
        use cashpilot_desktop_runtime::helper::try_lock_registration_at;
        match try_lock_registration_at(&self.lock_path).unwrap() {
            Some(_) => self.free_at_change.fetch_add(1, Ordering::SeqCst),
            None => self.held_at_change.fetch_add(1, Ordering::SeqCst),
        };
    }
}

impl HelperRegistrar for LockingRegistrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        self.inner.registered_exe()
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        self.inner.registered_args_match(args)
    }
    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        self.inner.registered_env_data_dir()
    }
    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        self.inner.registered_helper_env()
    }
    fn try_lock_registration(
        &self,
    ) -> Result<Option<cashpilot_desktop_runtime::helper::RegistrationLock>, String> {
        cashpilot_desktop_runtime::helper::try_lock_registration_at(&self.lock_path)
    }
    fn fence_unregistered_launch_authority(
        &self,
        exec_path: &str,
        before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        self.note_lock();
        self.inner
            .fence_unregistered_launch_authority(exec_path, before_unload)
    }
    fn fence_launch_authority(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<RewriteResult, String> {
        self.note_lock();
        self.inner.fence_launch_authority(exec_path, args)
    }
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        self.note_lock();
        self.inner.rewrite_in_place(exec_path, args, force_reload)
    }
}

/// R12 item 1: the account-wide registration lock is held from the ownership decision
/// through the fence and the Step 8 rewrite, so a sibling folder's takeover cannot
/// replace the registration in between. While another process holds it, a window
/// refuses before any registration, process, fence or migration change, and leaves
/// `takeover.json` as it was (see `r13_account_lock_timeout_publishes_no_pending_record`).
#[test]
fn r12_registration_lock_covers_fence_and_rewrite() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let locks = TempDir::new().unwrap();
    let lock_path = locks.path().join("registration.lock");
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let procs = FakeProcessTable::serving(&app);
    let inner = FakeRegistrar::with_2x(exe);
    *inner.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]));
    let reg = LockingRegistrar::new(inner, lock_path.clone());
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let env = BTreeMap::new();
    let ctx = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app,
            None,
            &env,
            4000,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };

    // Another process holds the registration: the window refuses before any change to
    // the registration, processes or data.
    {
        let held = cashpilot_desktop_runtime::helper::try_lock_registration_at(&lock_path)
            .unwrap()
            .unwrap();
        let out = takeover::run(&ctx()).unwrap();
        drop(held);
        assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
        assert_eq!(out.reason, "lock_timeout");
        assert_eq!(reg.inner.fences.load(Ordering::SeqCst), 0);
        assert_eq!(reg.inner.write_count(), 0);
        assert!(procs.signalled_pids().is_empty());
    }

    let out = takeover::run(&ctx()).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(reg.inner.fences.load(Ordering::SeqCst), 1);
    assert_eq!(
        reg.inner.write_count(),
        1,
        "Step 8 rewrote the registration"
    );
    assert_eq!(
        reg.free_at_change.load(Ordering::SeqCst),
        0,
        "the registration lock was free during a fence or rewrite"
    );
    assert!(reg.held_at_change.load(Ordering::SeqCst) >= 2);
}

/// R12 items 1 and 4: on the Done path, the repair of this folder's registration runs
/// under the registration lock; an unreadable registration refuses (it is not another
/// folder's), and the registration and the Done record stay as they were.
#[test]
fn r12_done_path_repair_is_locked_and_unknown_refuses() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let locks = TempDir::new().unwrap();
    let lock_path = locks.path().join("registration.lock");
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let procs = FakeProcessTable::serving(&app);
    let home_env = BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]);
    let inner = FakeRegistrar::with_2x(exe);
    *inner.helper_env.lock().unwrap() = Some(home_env.clone());
    let reg = LockingRegistrar::new(inner, lock_path.clone());
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let env = BTreeMap::new();
    let ctx = || {
        TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app,
            None,
            &env,
            4000,
            Some(1),
            exe,
            5000,
            &procs,
            &reg,
            &kc,
            &clock,
        )
    };
    let first = takeover::run(&ctx()).unwrap();
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    let record = read_takeover_record(&app).unwrap();

    // The registration drifted back to an old form of this folder's helper: the Done
    // path repairs it, under the lock.
    *reg.inner.current_content.lock().unwrap() = Some(format!("2x:{exe} --daemon"));
    let writes = reg.inner.write_count();
    let before = reg.held_at_change.load(Ordering::SeqCst);
    let out = takeover::run(&ctx()).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(
        reg.inner.write_count(),
        writes + 1,
        "the Done path repaired it"
    );
    assert_eq!(reg.held_at_change.load(Ordering::SeqCst), before + 1);
    assert_eq!(reg.free_at_change.load(Ordering::SeqCst), 0);

    // Its environment does not decide a folder: which folder it serves is unknown.
    // Refuse.
    *reg.inner.current_content.lock().unwrap() = Some(format!("2x:{exe} --daemon"));
    *reg.inner.helper_env.lock().unwrap() = Some(BTreeMap::new());
    let writes = reg.inner.write_count();
    let out = takeover::run(&ctx()).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "registration_unknown");
    assert_eq!(reg.inner.write_count(), writes, "nothing was rewritten");
    assert_eq!(
        reg.inner.current_content.lock().unwrap().as_deref(),
        Some(format!("2x:{exe} --daemon").as_str())
    );
    assert_eq!(read_takeover_record(&app).unwrap(), record);
    assert!(procs.signalled_pids().is_empty());

    // The environment reads again and names another folder: unchanged success.
    let other = TempDir::new().unwrap();
    *reg.inner.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        DATA_DIR_ENV.to_owned(),
        other.path().to_string_lossy().into_owned(),
    )]));
    let out = takeover::run(&ctx()).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(reg.inner.write_count(), writes);
}

/// R12 item 1 (uninstall side): which folder the account's registration serves.
#[test]
fn r12_registration_binding_names_the_folder_or_unknown() {
    use cashpilot_desktop_runtime::helper::RegistrationBinding;
    use cashpilot_desktop_runtime::takeover::registration_binding_for;
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let reg = FakeRegistrar::empty();
    assert_eq!(
        registration_binding_for(&reg, TargetOs::MacOs, &app).unwrap(),
        RegistrationBinding::NotRegistered
    );
    let reg = FakeRegistrar::with_2x(exe);
    assert!(matches!(
        registration_binding_for(&reg, TargetOs::MacOs, &app).unwrap(),
        RegistrationBinding::Unknown(_)
    ));
    *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]));
    assert_eq!(
        registration_binding_for(&reg, TargetOs::MacOs, &app).unwrap(),
        RegistrationBinding::ThisFolder
    );
    let other = TempDir::new().unwrap();
    *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        DATA_DIR_ENV.to_owned(),
        other.path().to_string_lossy().into_owned(),
    )]));
    assert!(matches!(
        registration_binding_for(&reg, TargetOs::MacOs, &app).unwrap(),
        RegistrationBinding::AnotherFolder(_)
    ));
    *reg.current_content.lock().unwrap() = Some(format!("2x:{exe} --weird"));
    assert!(matches!(
        registration_binding_for(&reg, TargetOs::MacOs, &app).unwrap(),
        RegistrationBinding::Unknown(_)
    ));
    assert!(
        registration_binding_for(
            &FakeRegistrar::failing_read("denied"),
            TargetOs::MacOs,
            &app
        )
        .is_err()
    );
}

/// R12 items 3 and 6: a truncated or unknown `launchctl print`, and a malformed
/// `systemctl --user show-environment` line, are refused, not read around.
#[test]
fn r12_supervisor_output_parsers_refuse_truncated_or_unknown_text() {
    use cashpilot_desktop_runtime::takeover::{
        parse_launchctl_print_job, parse_systemd_show_environment,
    };
    let full = "gui/501/x = {\n\tstate = running\n\tprogram = /a\n\targuments = {\n\t\t/a\n\t\t--daemon\n\t}\n\n\tendpoints = {\n\t\t\"x\" => {\n\t\t\tport = 0\n\t\t}\n\t}\n}\n";
    assert!(parse_launchctl_print_job(full).is_ok());
    // The outer job block never closes.
    let truncated = full.trim_end().strip_suffix('}').unwrap();
    assert!(parse_launchctl_print_job(truncated).is_err());
    assert!(parse_launchctl_print_job("gui/501/x = {\n\targuments = {\n\t\t/a\n\t}\n").is_err());
    // A job line that is not `key = value`, text after the block, a missing header,
    // or a second arguments block.
    for bad in [
        full.replace("\tstate = running\n", "\tstate running\n"),
        format!("{full}more = 1\n"),
        full.replacen("gui/501/x = {\n", "", 1),
        full.replace("\tendpoints", "\targuments = {\n\t\t/b\n\t}\n\tendpoints"),
    ] {
        assert!(parse_launchctl_print_job(&bad).is_err(), "{bad}");
    }
    assert!(parse_systemd_show_environment("HOME=/home/u\n\nLANG=C\n").is_ok());
    assert!(parse_systemd_show_environment("HOME=/home/u\nXDG_DATA_HOME\n").is_err());
}

/// R12 item 7: the macOS fence checks the loaded job's folder whether it runs this
/// executable or another one, and refuses a job it cannot prove serves this folder.
#[test]
fn r12_fence_verifies_a_loaded_job_of_this_executable_too() {
    use cashpilot_desktop_runtime::helper::loaded_job_fence_needs_bootout;
    let own = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let print = |prog: &str| {
        Ok((
            true,
            format!(
                "gui/501/x = {{\n\tprogram = {prog}\n\targuments = {{\n\t\t{prog}\n\t\t--daemon\n\t}}\n}}\n"
            ),
            String::new(),
        ))
    };
    let refuse = |_: &str| Err("serves another folder".to_owned());
    let accept = |_: &str| Ok(());
    assert!(loaded_job_fence_needs_bootout(print(own), own, &refuse).is_err());
    assert!(!loaded_job_fence_needs_bootout(print(own), own, &accept).unwrap());
    assert!(
        loaded_job_fence_needs_bootout(print("/Applications/Old.app/x"), own, &refuse).is_err()
    );
    assert!(
        loaded_job_fence_needs_bootout(print("/Applications/Old.app/x"), own, &accept).unwrap()
    );
    let missing = Ok((false, String::new(), "Could not find service".to_owned()));
    assert!(!loaded_job_fence_needs_bootout(missing, own, &refuse).unwrap());
}

// ---------------------------------------------------------------------------
// Round 13
// ---------------------------------------------------------------------------

fn set_user_version(db: &Path, v: i64) {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch(&format!("PRAGMA user_version = {v};"))
        .unwrap();
}

fn user_version(db: &Path) -> i64 {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// A registrar that changes the database's `user_version` on its first registration
/// read, then behaves as `inner`.
struct VersionBumpOnRead<'a> {
    inner: &'a FakeRegistrar,
    db: PathBuf,
    armed: std::sync::atomic::AtomicBool,
}

impl HelperRegistrar for VersionBumpOnRead<'_> {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        if self.armed.swap(false, Ordering::SeqCst) {
            set_user_version(&self.db, 99);
        }
        self.inner.registered_exe()
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        self.inner.registered_args_match(args)
    }
    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        self.inner.registered_env_data_dir()
    }
    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        self.inner.registered_helper_env()
    }
    fn fence_unregistered_launch_authority(
        &self,
        exec_path: &str,
        before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        self.inner
            .fence_unregistered_launch_authority(exec_path, before_unload)
    }
    fn fence_launch_authority(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<RewriteResult, String> {
        self.inner.fence_launch_authority(exec_path, args)
    }
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        self.inner.rewrite_in_place(exec_path, args, force_reload)
    }
}

/// A clock whose first sleep changes the database's `user_version` and then releases a
/// held `.takeover.lock`: another holder changed the folder while this run waited.
struct BumpThenReleaseClock {
    inner: FakeClock,
    db: PathBuf,
    held: Mutex<Option<fs::File>>,
}

impl Clock for BumpThenReleaseClock {
    fn now_rfc3339(&self) -> String {
        self.inner.now_rfc3339()
    }
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }
    fn sleep(&self, dur: Duration) {
        if let Some(f) = self.held.lock().unwrap().take() {
            set_user_version(&self.db, 99);
            f.unlock().unwrap();
        }
        self.inner.sleep(dur);
    }
}

/// R13 item 1: a migrated Done record is decided under `.takeover.lock` every time. A
/// database whose `user_version` changes after the unlocked check (here during the
/// first registration read) is not returned as Done.
#[test]
fn r13_done_decision_rechecks_the_generation_under_the_lock() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let procs = FakeProcessTable::serving(&app);
    let reg = FakeRegistrar::with_2x(exe);
    *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]));
    let kc = FakeKeychain::with_master_key(&key);
    let env = BTreeMap::new();
    let run_with = |reg: &dyn HelperRegistrar, clock: &dyn Clock| {
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app,
            None,
            &env,
            4000,
            Some(1),
            exe,
            5000,
            &procs,
            reg,
            &kc,
            clock,
        );
        takeover::run(&ctx).unwrap()
    };
    let clock = FakeClock::instant();
    let first = run_with(&reg, &clock);
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated, "{first:?}");
    let db = app.join("data").join(DATABASE_NAME);
    let good = user_version(&db);
    let record = read_takeover_record(&app).unwrap();
    assert_eq!(run_with(&reg, &clock).state, TakeoverState::Done);

    // The database changes during the first registration read after the unlocked check.
    let bumping = VersionBumpOnRead {
        inner: &reg,
        db: db.clone(),
        armed: std::sync::atomic::AtomicBool::new(true),
    };
    let out = run_with(&bumping, &clock);
    assert!(!bumping.armed.load(Ordering::SeqCst), "the change ran");
    assert_eq!(user_version(&db), 99);
    assert_ne!(
        out.state,
        TakeoverState::Done,
        "a database changed after the unlocked check must not return Done: {out:?}"
    );
    assert!(!out.migrated, "{out:?}");
    set_user_version(&db, good);
    fs::write(
        app.join(TAKEOVER_STATE_REL),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();
    assert_eq!(run_with(&reg, &clock).state, TakeoverState::Done);
}

/// R13 item 1: a database that another holder of `.takeover.lock` changes while this
/// run waits for the lock is checked again once the lock is taken, not returned as Done.
#[test]
fn r13_done_decision_rechecks_after_waiting_for_the_lock() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let procs = FakeProcessTable::serving(&app);
    let reg = FakeRegistrar::with_2x(exe);
    *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]));
    let kc = FakeKeychain::with_master_key(&key);
    let env = BTreeMap::new();
    let run_with = |reg: &dyn HelperRegistrar, clock: &dyn Clock| {
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app,
            None,
            &env,
            4000,
            Some(1),
            exe,
            5000,
            &procs,
            reg,
            &kc,
            clock,
        );
        takeover::run(&ctx).unwrap()
    };
    let clock = FakeClock::instant();
    let first = run_with(&reg, &clock);
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated, "{first:?}");
    let db = app.join("data").join(DATABASE_NAME);
    assert_eq!(run_with(&reg, &clock).state, TakeoverState::Done);

    // Another holder changes the database while this run waits for the lock.
    let lock_path = app.join(TAKEOVER_LOCK_FILE);
    let held = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();
    let waiting = BumpThenReleaseClock {
        inner: FakeClock::instant(),
        db: db.clone(),
        held: Mutex::new(Some(held)),
    };
    let out = run_with(&reg, &waiting);
    assert!(
        waiting.held.lock().unwrap().is_none(),
        "the holder released"
    );
    assert_eq!(user_version(&db), 99);
    assert_ne!(
        out.state,
        TakeoverState::Done,
        "a database changed by the lock holder must not return Done: {out:?}"
    );
    assert!(!out.migrated, "{out:?}");
}

/// R13 item 2: a window that times out on the account-wide registration lock leaves
/// `takeover.json` as it was (no `Pending` record). The only record it leaves is its own
/// entry in `3x-processes.json`, which every launch writes. Nothing removes that entry
/// on exit; a later launch prunes it once the process is gone. A record another run
/// writes meanwhile is never cleared.
#[test]
fn r13_account_lock_timeout_publishes_no_pending_record() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let locks = TempDir::new().unwrap();
    let lock_path = locks.path().join("registration.lock");
    let home = TempDir::new().unwrap();
    let app = home
        .path()
        .join("Library")
        .join("Application Support")
        .join("com.cashpilot.desktop");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let procs = FakeProcessTable::serving(&app);
    let inner = FakeRegistrar::with_2x(exe);
    *inner.helper_env.lock().unwrap() = Some(BTreeMap::from([(
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    )]));
    let reg = LockingRegistrar::new(inner, lock_path.clone());
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let env = BTreeMap::new();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        &app,
        None,
        &env,
        4000,
        Some(1),
        exe,
        5000,
        &procs,
        &reg,
        &kc,
        &clock,
    );
    let state_path = app.join(TAKEOVER_STATE_REL);
    let held = cashpilot_desktop_runtime::helper::try_lock_registration_at(&lock_path)
        .unwrap()
        .unwrap();

    // No record before: none after.
    assert!(!state_path.exists());
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.reason, "lock_timeout", "{out:?}");
    assert!(
        !state_path.exists(),
        "a lock timeout must not publish a Pending record"
    );
    let list = fs::read_to_string(app.join(TAKEOVER_RUN_DIR).join(PROCESSES_3X_FILE)).unwrap();
    assert!(list.contains("4000"), "this process's live entry: {list}");

    // A record already there (here, another run's Pending) stays exactly as it was.
    let other = TakeoverRecord {
        state: TakeoverState::Pending,
        reason: "in_progress".to_owned(),
        detail: String::new(),
        at: "2026-01-01T00:00:00Z".to_owned(),
        at_ms: Some(1),
        registration: RegistrationStatus::Unchanged,
        generation: None,
        undecryptable_rows: 0,
    };
    let bytes = serde_json::to_vec_pretty(&other).unwrap();
    fs::write(&state_path, &bytes).unwrap();
    let out = takeover::run(&ctx).unwrap();
    assert_eq!(out.reason, "lock_timeout", "{out:?}");
    assert_eq!(fs::read(&state_path).unwrap(), bytes);
    assert_eq!(reg.inner.fences.load(Ordering::SeqCst), 0);
    assert_eq!(reg.inner.write_count(), 0);
    assert!(procs.signalled_pids().is_empty());
    drop(held);
}

// ---------------------------------------------------------------------------
// Round 14
// ---------------------------------------------------------------------------

/// A migrated Done folder (a 2.x install taken over once), for the round-14 tests.
struct MigratedDone {
    home: TempDir,
    app: PathBuf,
    key: MasterKey,
    exe: &'static str,
}

impl MigratedDone {
    fn new() -> Self {
        let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
        let home = TempDir::new().unwrap();
        let app = home
            .path()
            .join("Library")
            .join("Application Support")
            .join("com.cashpilot.desktop");
        fs::create_dir_all(&app).unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(&app, true, Some(&key));
        Self {
            home,
            app,
            key,
            exe,
        }
    }

    fn registrar(&self) -> FakeRegistrar {
        let reg = FakeRegistrar::with_2x(self.exe);
        *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([(
            "HOME".to_owned(),
            self.home.path().to_string_lossy().into_owned(),
        )]));
        reg
    }

    fn db(&self) -> PathBuf {
        self.app.join("data").join(DATABASE_NAME)
    }

    fn run(
        &self,
        pid: u32,
        procs: &dyn ProcessTable,
        reg: &dyn HelperRegistrar,
        clock: &dyn Clock,
    ) -> takeover::TakeoverOutcome {
        let env = BTreeMap::new();
        let kc = FakeKeychain::with_master_key(&self.key);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &self.app,
            None,
            &env,
            pid,
            Some(1),
            self.exe,
            1000 + i64::from(pid),
            procs,
            reg,
            &kc,
            clock,
        );
        takeover::run(&ctx).unwrap()
    }
}

/// A clock whose first sleep publishes a fresh copy of a Done record and then releases a
/// held `.takeover.lock`: a holder that just finished, as a waiting window sees it.
struct PublishDoneThenReleaseClock {
    inner: FakeClock,
    state_path: PathBuf,
    record: TakeoverRecord,
    held: Mutex<Option<fs::File>>,
}

impl Clock for PublishDoneThenReleaseClock {
    fn now_rfc3339(&self) -> String {
        self.inner.now_rfc3339()
    }
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }
    fn sleep(&self, dur: Duration) {
        if let Some(f) = self.held.lock().unwrap().take() {
            let mut fresh = self.record.clone();
            fresh.at_ms = Some(self.inner.now_ms());
            publish_record_atomically(&self.state_path, &fresh);
            f.unlock().unwrap();
        }
        self.inner.sleep(dur);
    }
}

/// R14 item 1: a window waiting for `.takeover.lock` that sees a fresh Done record does
/// not return it on trust. It takes the lock and decides under it; a database whose
/// `user_version` no longer matches the record is not returned as Done.
#[test]
fn r14_window_waiter_decides_a_fresh_done_record_under_the_lock() {
    let f = MigratedDone::new();
    let procs = FakeProcessTable::serving(&f.app);
    let reg = f.registrar();
    let first = f.run(4000, &procs, &reg, &FakeClock::instant());
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated);
    let record = read_takeover_record(&f.app).unwrap();

    // The database changes, and another process holds the lock while this window starts.
    set_user_version(&f.db(), 99);
    let held = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(f.app.join(TAKEOVER_LOCK_FILE))
        .unwrap();
    held.try_lock().unwrap();
    let clock = PublishDoneThenReleaseClock {
        inner: FakeClock::instant(),
        state_path: f.app.join(TAKEOVER_STATE_REL),
        record,
        held: Mutex::new(Some(held)),
    };
    let out = f.run(4001, &procs, &reg, &clock);
    assert!(
        clock.held.lock().unwrap().is_none(),
        "the holder published and released"
    );
    assert_ne!(
        out.state,
        TakeoverState::Done,
        "a fresh Done record over a changed database must not return Done: {out:?}"
    );
    assert!(!out.migrated, "{out:?}");
}

/// A process table that restores the database's `user_version` on its first probe (the
/// self-record step, between the unlocked check and `run_locked`), then behaves as
/// `inner`.
struct RestoreVersionOnProbe<'a> {
    inner: &'a FakeProcessTable,
    db: PathBuf,
    version: i64,
    armed: std::sync::atomic::AtomicBool,
}

impl ProcessTable for RestoreVersionOnProbe<'_> {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        self.inner.list_pids()
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        if self.armed.swap(false, Ordering::SeqCst) {
            set_user_version(&self.db, self.version);
        }
        self.inner.probe(pid)
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        self.inner.signal(pid, sig)
    }
}

/// R14 item 2: `run_locked` entered with a Done record confirms the generation after the
/// registration step. The unlocked check sees a changed database and sends the run to
/// `run_locked`; the database matches again by the time `run_locked` checks it, and
/// changes once more during the first registration read. That is not returned as Done.
#[test]
fn r14_run_locked_confirms_the_generation_after_the_registration_step() {
    let f = MigratedDone::new();
    let procs = FakeProcessTable::serving(&f.app);
    let reg = f.registrar();
    let first = f.run(4000, &procs, &reg, &FakeClock::instant());
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated);
    let good = user_version(&f.db());

    set_user_version(&f.db(), 99);
    let restoring = RestoreVersionOnProbe {
        inner: &procs,
        db: f.db(),
        version: good,
        armed: std::sync::atomic::AtomicBool::new(true),
    };
    let bumping = VersionBumpOnRead {
        inner: &reg,
        db: f.db(),
        armed: std::sync::atomic::AtomicBool::new(true),
    };
    let out = f.run(4001, &restoring, &bumping, &FakeClock::instant());
    assert!(!restoring.armed.load(Ordering::SeqCst), "the restore ran");
    assert!(!bumping.armed.load(Ordering::SeqCst), "the change ran");
    assert_eq!(user_version(&f.db()), 99);
    assert_ne!(
        out.state,
        TakeoverState::Done,
        "a database changed during the registration step must not return Done: {out:?}"
    );
    assert!(!out.migrated, "{out:?}");
}

/// Delegates to `inner`; right after `rewrite_in_place` it puts a directory where
/// `config.json` was, so the Done path's final check cannot read it. Unlike a
/// permission change, a privileged runner cannot read a directory as the file.
#[cfg(unix)]
struct UnreadableConfigAfterRewrite<'a> {
    inner: &'a FakeRegistrar,
    config: PathBuf,
}

#[cfg(unix)]
impl HelperRegistrar for UnreadableConfigAfterRewrite<'_> {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        self.inner.registered_exe()
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        self.inner.registered_args_match(args)
    }
    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        self.inner.registered_env_data_dir()
    }
    fn registered_helper_env(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        self.inner.registered_helper_env()
    }
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        let res = self.inner.rewrite_in_place(exec_path, args, force_reload);
        fs::remove_file(&self.config).unwrap();
        fs::create_dir(&self.config).unwrap();
        res
    }
}

/// CodeRabbit #1434 takeover.rs:1947: when the Done path rewrote the registration and
/// the final check then cannot read the folder, the refusal reports the rewrite instead
/// of "nothing was changed".
#[cfg(unix)]
#[test]
fn r15_done_unverified_reports_a_registration_rewrite() {
    let f = MigratedDone::new();
    let procs = FakeProcessTable::serving(&f.app);
    let reg = f.registrar();
    let first = f.run(4000, &procs, &reg, &FakeClock::instant());
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    // Our executable with a registration that differs on disk, so the Done path
    // rewrites it.
    *reg.current_content.lock().unwrap() = Some(format!("2x:{} --daemon", f.exe));
    let config = f.app.join("config.json");
    let wrapped = UnreadableConfigAfterRewrite {
        inner: &reg,
        config: config.clone(),
    };
    let out = f.run(4001, &procs, &wrapped, &FakeClock::instant());
    assert!(config.is_dir(), "the hook ran");
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "done_unverified", "{out:?}");
    assert_eq!(out.registration, RegistrationStatus::Rewritten, "{out:?}");
    assert!(
        !out.detail.contains("nothing was changed"),
        "{}",
        out.detail
    );
    assert!(
        out.detail.contains("registration was updated"),
        "{}",
        out.detail
    );
}

/// CodeRabbit #1434 uninstall.rs:901: a registration with an explicit `--data-dir` is
/// compared with the cleaned folder by identity: another folder is `AnotherFolder`
/// (cleanup keeps it and names that folder), the same folder spelled differently is
/// `ThisFolder`, and arguments that do not decide a plain absolute folder stay
/// `Unknown`.
#[test]
fn r15_registration_binding_reads_an_explicit_folder() {
    use cashpilot_desktop_runtime::helper::RegistrationBinding;
    use cashpilot_desktop_runtime::takeover::registration_binding_for;
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let app = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let reg = FakeRegistrar::with_2x(exe);
    reg.models_args.store(true, Ordering::SeqCst);
    let bind = |args: String| {
        *reg.current_content.lock().unwrap() = Some(format!("2x:{exe} {args}"));
        registration_binding_for(&reg, TargetOs::MacOs, app.path()).unwrap()
    };
    assert_eq!(
        bind(format!("--daemon --data-dir {}", other.path().display())),
        RegistrationBinding::AnotherFolder(other.path().display().to_string())
    );
    assert_eq!(
        bind(format!("--daemon --data-dir {}/", app.path().display())),
        RegistrationBinding::ThisFolder
    );
    for args in [
        "--daemon --data-dir relative/folder".to_owned(),
        format!("--daemon --data-dir {}/x/..", other.path().display()),
        format!("--daemon --verbose --data-dir {}", other.path().display()),
    ] {
        assert!(
            matches!(bind(args.clone()), RegistrationBinding::Unknown(_)),
            "{args}"
        );
    }
}

const R15_OWN_EXE: &str = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
const R15_OLD_EXE: &str = "/Applications/CashPilot Old.app/Contents/MacOS/CashPilotClub";

fn r15_run(
    app: &Path,
    pid: u32,
    procs: &dyn ProcessTable,
    reg: &dyn HelperRegistrar,
    kc: &FakeKeychain,
) -> takeover::TakeoverOutcome {
    r15_try_run(app, pid, procs, reg, kc).unwrap()
}

fn r15_try_run(
    app: &Path,
    pid: u32,
    procs: &dyn ProcessTable,
    reg: &dyn HelperRegistrar,
    kc: &FakeKeychain,
) -> Result<takeover::TakeoverOutcome, String> {
    r15_try_run_on(TargetOs::MacOs, app, pid, procs, reg, kc)
}

fn r15_try_run_on(
    os: TargetOs,
    app: &Path,
    pid: u32,
    procs: &dyn ProcessTable,
    reg: &dyn HelperRegistrar,
    kc: &FakeKeychain,
) -> Result<takeover::TakeoverOutcome, String> {
    let env = BTreeMap::new();
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        os,
        app,
        None,
        &env,
        pid,
        Some(1),
        R15_OWN_EXE,
        1000 + i64::from(pid),
        procs,
        reg,
        kc,
        &clock,
    );
    takeover::run(&ctx)
}

/// CodeRabbit #1434 takeover.rs:851: a legacy registration or daemon proven (by its own
/// arguments or environment) to serve a sibling folder does not demote a completed
/// fresh install, so it needs no legacy backup. One bound to this folder, or whose
/// folder is not proven, still demotes it and keeps the backup requirement.
#[test]
fn r15_done_check_ignores_a_proven_sibling_helper() {
    let home = TempDir::new().unwrap();
    let app = home.path().join("A");
    let sibling = home.path().join("B");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    let kc = FakeKeychain::default();
    let none = FakeProcessTable::default();
    let first = r15_run(&app, 4100, &none, &FakeRegistrar::empty(), &kc);
    assert_eq!(first.reason, "fresh_install", "{first:?}");
    fs::write(app.join("config.json"), b"{}").unwrap();

    let reg = FakeRegistrar::with_2x(R15_OLD_EXE);
    reg.models_args.store(true, Ordering::SeqCst);
    let set_args = |args: String| {
        *reg.current_content.lock().unwrap() = Some(format!("2x:{R15_OLD_EXE} {args}"));
    };
    set_args(format!("--daemon --data-dir {}", sibling.display()));
    let out = r15_run(&app, 4101, &none, &reg, &kc);
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "a sibling's registration: {out:?}"
    );

    // A live legacy daemon whose own environment names the sibling folder.
    let daemons = FakeProcessTable::serving(&sibling);
    daemons.insert_alive(777, R15_OLD_EXE, 1);
    let out = r15_run(&app, 4102, &daemons, &FakeRegistrar::empty(), &kc);
    assert_eq!(
        out.state,
        TakeoverState::Done,
        "a sibling's daemon: {out:?}"
    );

    // Bound to this folder, or not proven: the demotion and its backup requirement stay.
    set_args(format!("--daemon --data-dir {}", app.display()));
    let out = r15_run(&app, 4103, &none, &reg, &kc);
    assert_eq!(out.reason, "backup_missing", "{out:?}");
    set_args("--daemon --weird".to_owned());
    let out = r15_run(&app, 4104, &none, &reg, &kc);
    assert_eq!(out.reason, "backup_missing", "{out:?}");
    let unproven = FakeProcessTable::serving(&app);
    unproven.insert_alive(778, R15_OLD_EXE, 1);
    let out = r15_run(&app, 4105, &unproven, &FakeRegistrar::empty(), &kc);
    assert_eq!(out.reason, "backup_missing", "{out:?}");
}

/// CodeRabbit #1434 takeover.rs:3878: a systemd drop-in fails the unit's arguments for
/// either binding form, so an explicit `--data-dir` in the base unit is never accepted
/// while a drop-in may replace `ExecStart=`.
#[test]
fn r15_linux_registered_args_refuse_a_dropin() {
    use cashpilot_desktop_runtime::helper::{LINUX_UNIT_NAME, render_systemd_user_unit};
    use cashpilot_desktop_runtime::takeover::linux_registered_args_at;
    let home = TempDir::new().unwrap();
    let user = home.path().join(".config").join("systemd").join("user");
    fs::create_dir_all(&user).unwrap();
    let unit = render_systemd_user_unit(
        "/opt/cashpilot/CashPilotClub",
        &[
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            "/srv/a".to_owned(),
        ],
        "CashPilot",
    );
    fs::write(user.join(LINUX_UNIT_NAME), unit).unwrap();
    assert_eq!(
        linux_registered_args_at(home.path()).unwrap(),
        ["--daemon", "--data-dir", "/srv/a"]
    );
    let dropins = user.join(format!("{LINUX_UNIT_NAME}.d"));
    fs::create_dir_all(&dropins).unwrap();
    fs::write(
        dropins.join("override.conf"),
        "[Service]\nExecStart=\nExecStart=/opt/old/CashPilotClub --daemon --data-dir /srv/b\n",
    )
    .unwrap();
    let err = linux_registered_args_at(home.path()).unwrap_err();
    assert!(err.contains("drop-in"), "{err}");
}

/// CodeRabbit #1434 takeover.rs:4161: the replacement unit keeps the folder variables
/// the old unit set for itself, so a unit that overrode the user manager's folder still
/// serves the verified folder after the rewrite. A form it cannot read or write back
/// exactly fails, so nothing is rewritten.
#[test]
fn r15_systemd_rewrite_keeps_the_units_own_folder() {
    use cashpilot_desktop_runtime::helper::{HELPER_DESCRIPTION, render_systemd_user_unit};
    use cashpilot_desktop_runtime::takeover::{
        extract_systemd_exec_start_args, render_systemd_unit_preserving_env,
        try_extract_systemd_folder_env,
    };
    let old = "[Unit]\nDescription=old\n\n[Service]\nEnvironment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/a 100%%\" OTHER=1\nExecStart=/opt/old/CashPilotClub --daemon\n";
    let exe = "/opt/new/CashPilotClub";
    let args = ["--daemon".to_owned()];
    let new = render_systemd_unit_preserving_env(Some(old), exe, &args).unwrap();
    assert_eq!(
        try_extract_systemd_folder_env(&new).unwrap(),
        BTreeMap::from([(
            "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
            "/srv/a 100%".to_owned()
        )])
    );
    assert_eq!(
        extract_systemd_exec_start_args(&new).unwrap(),
        [exe, "--daemon"]
    );
    // No unit yet: the plain unit.
    assert_eq!(
        render_systemd_unit_preserving_env(None, exe, &args).unwrap(),
        render_systemd_user_unit(exe, &args, HELPER_DESCRIPTION)
    );
    assert!(
        render_systemd_unit_preserving_env(Some("[Service]\nEnvironmentFile=/etc/x\n"), exe, &args)
            .is_err()
    );
}

/// CodeRabbit #1434 takeover.rs:2127: when no registration is on disk but the fence
/// unloaded this folder's loaded legacy job, Step 8 writes a registration for this
/// version in its place instead of finishing with no startup job.
#[test]
fn r15_unloaded_unregistered_job_is_replaced_by_a_registration() {
    struct UnloadingRegistrar(FakeRegistrar);
    impl HelperRegistrar for UnloadingRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            self.0.registered_exe()
        }
        fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
            self.0.registered_args_match(args)
        }
        fn fence_unregistered_launch_authority(
            &self,
            exec_path: &str,
            before_unload: &dyn Fn() -> Result<(), String>,
        ) -> Result<bool, String> {
            self.0
                .fence_unregistered_launch_authority(exec_path, before_unload)?;
            before_unload()?;
            Ok(true)
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            args: &[String],
            force_reload: bool,
        ) -> Result<RewriteResult, String> {
            self.0.rewrite_in_place(exec_path, args, force_reload)
        }
    }
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let _ = fs::remove_file(app.join("helper-version"));
    let reg = UnloadingRegistrar(FakeRegistrar::empty());
    let kc = FakeKeychain::with_master_key(&key);
    let out = r15_run(&app, 4200, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(reg.0.unregistered_fences.load(Ordering::SeqCst), 1);
    // r16 (CodeRabbit #1434 takeover.rs:3044): the replacement names the folder the
    // fence verified, not whatever launchd's own HOME selects.
    assert_eq!(
        reg.0.last_write(),
        Some((
            R15_OWN_EXE.to_owned(),
            vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                app.display().to_string()
            ]
        )),
        "a registration replaces the unloaded job"
    );
    assert_eq!(out.registration, RegistrationStatus::Rewritten, "{out:?}");
}

/// CodeRabbit #1434 uninstall.rs:901 (Windows): the task's `<Arguments>` split back into
/// the arguments the task XML renderer wrote, spaces, quotes and trailing backslashes
/// included; any other quoting is refused instead of guessed.
#[test]
fn r15_windows_task_args_round_trip_or_refuse() {
    use cashpilot_desktop_runtime::helper::render_windows_task_xml;
    use cashpilot_desktop_runtime::takeover::parse_windows_task_args;
    for args in [
        vec!["--daemon".to_owned()],
        vec![
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            r"C:\Users\Jane Doe\CashPilot Data\".to_owned(),
        ],
        vec![
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            r#"C:\a "b"\c"#.to_owned(),
        ],
        vec!["--daemon".to_owned(), String::new()],
    ] {
        let xml = render_windows_task_xml(r"C:\CashPilot\CashPilotClub.exe", &args, "u", "d");
        assert_eq!(parse_windows_task_args(&xml).unwrap(), args);
    }
    for raw in [
        r#"--daemon --data-dir "C:\x"#,
        "--daemon  --data-dir C:\\x",
        r#"--daemon "--data-dir" C:\x"#,
    ] {
        let xml = format!("<Task><Arguments>{raw}</Arguments></Task>");
        assert!(parse_windows_task_args(&xml).is_err(), "{raw}");
    }
}

/// CodeRabbit #1434 takeover_c1b.rs:3894: an empty folder (a fresh install) never
/// reaches the migration key check: even with the keychain locked, the first run ends
/// `fresh_install` without reading a key, creates no config or database, and a later
/// launch stays Done without asking for a legacy backup.
#[test]
fn r15_empty_folder_never_reaches_the_key_check() {
    struct LockedKeychain(AtomicUsize);
    impl KeychainBackend for LockedKeychain {
        fn get(&self, _service: &str, _account: &str) -> Result<Secret, KeychainError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(KeychainError::LockedOrDenied("locked".into()))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".into()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".into()))
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    let reg = FakeRegistrar::empty();
    let clock = FakeClock::instant();
    let kc = LockedKeychain(AtomicUsize::new(0));
    let run = |pid: u32| {
        takeover::run(&TakeoverContext::new(
            CallerRole::Window,
            TargetOs::MacOs,
            &app,
            None,
            &env,
            pid,
            Some(1),
            R15_OWN_EXE,
            1000 + i64::from(pid),
            &procs,
            &reg,
            &kc,
            &clock,
        ))
        .unwrap()
    };
    let first = run(4300);
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert_eq!(first.reason, "fresh_install", "{first:?}");
    assert_eq!(kc.0.load(Ordering::SeqCst), 0, "no key is read");
    assert!(!app.join("config.json").exists());
    assert!(!app.join("data").join(DATABASE_NAME).exists());
    let retry = run(4301);
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert_eq!(retry.reason, "fresh_install", "{retry:?}");
}

/// r15b re-check A1/I7: a registration that binds this folder explicitly
/// (`--daemon --data-dir A`) while its own environment names B serves A, because the
/// argument wins. Neither the takeover nor the Done-path repair may replace it with a
/// bare `--daemon` that keeps the environment: that unit would serve B.
#[test]
fn r15b_rewrite_keeps_an_explicit_binding_over_an_inline_folder_variable() {
    let home = TempDir::new().unwrap();
    let app = home.path().join("A");
    let sibling = home.path().join("B");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let f = MigratedDone {
        home,
        app,
        key,
        exe: "/opt/cashpilot/CashPilotClub",
    };
    let explicit = format!("2x:{} --daemon --data-dir {}", f.exe, f.app.display());
    let reg = FakeRegistrar::with_2x(f.exe);
    reg.models_args.store(true, Ordering::SeqCst);
    *reg.current_content.lock().unwrap() = Some(explicit.clone());
    *reg.helper_env.lock().unwrap() = Some(BTreeMap::from([
        (
            "HOME".to_owned(),
            f.home.path().to_string_lossy().into_owned(),
        ),
        (
            "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
            sibling.to_string_lossy().into_owned(),
        ),
    ]));
    let bound = vec![
        "--daemon".to_owned(),
        "--data-dir".to_owned(),
        f.app.display().to_string(),
    ];
    let procs = FakeProcessTable::serving(&f.app);
    // The takeover itself.
    let first = f.run(4600, &procs, &reg, &FakeClock::instant());
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    for (_, args) in reg.writes.lock().unwrap().iter() {
        assert_eq!(args, &bound, "the takeover rewrite dropped the binding");
    }
    // The Done-path repair of a registration that drifted back to the old form.
    *reg.current_content.lock().unwrap() = Some(explicit);
    *reg.registered_exe.lock().unwrap() = Some(f.exe.to_owned());
    let repaired = f.run(4601, &procs, &reg, &FakeClock::instant());
    assert_eq!(repaired.state, TakeoverState::Done, "{repaired:?}");
    assert_eq!(
        repaired.registration,
        RegistrationStatus::Rewritten,
        "{repaired:?}"
    );
    assert_eq!(
        reg.last_write().unwrap().1,
        bound,
        "the repair dropped the binding"
    );
}

/// Writes the helper unit under `home` and returns `linux_registered_args_at(home)`.
fn r15b_unit_args(home: &Path, data_dir: &str) -> Result<Vec<String>, String> {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    use cashpilot_desktop_runtime::takeover::linux_registered_args_at;
    let user = home.join(".config").join("systemd").join("user");
    fs::create_dir_all(&user).unwrap();
    fs::write(
        user.join(LINUX_UNIT_NAME),
        format!(
            "[Unit]\nDescription=CashPilot\n\n[Service]\nType=simple\nExecStart=/opt/cashpilot/CashPilotClub --daemon --data-dir {data_dir}\n"
        ),
    )
    .unwrap();
    linux_registered_args_at(home)
}

/// r15b re-check I5: systemd also applies drop-ins from dash-truncated prefix
/// directories and from every unit load path, and a unit file of the same name in a
/// directory searched first replaces ours. Each of these fails the unit's arguments.
#[test]
fn r15b_linux_unit_args_refuse_every_dropin_and_shadowing_unit() {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    let override_conf =
        "[Service]\nExecStart=\nExecStart=/opt/old/CashPilotClub --daemon --data-dir /srv/b\n";
    let cases: Vec<(PathBuf, String)> = vec![
        (
            PathBuf::from(".config/systemd/user/cashpilot-.service.d"),
            "override.conf".to_owned(),
        ),
        (
            PathBuf::from(".config/systemd/user/service.d"),
            "override.conf".to_owned(),
        ),
        (
            PathBuf::from(format!(".local/share/systemd/user/{LINUX_UNIT_NAME}.d")),
            "override.conf".to_owned(),
        ),
        (
            PathBuf::from(".config/systemd/user.control"),
            LINUX_UNIT_NAME.to_owned(),
        ),
    ];
    for (dir, file) in cases {
        let home = TempDir::new().unwrap();
        assert_eq!(
            r15b_unit_args(home.path(), "/srv/a").unwrap(),
            ["--daemon", "--data-dir", "/srv/a"]
        );
        fs::create_dir_all(home.path().join(&dir)).unwrap();
        fs::write(home.path().join(&dir).join(&file), override_conf).unwrap();
        assert!(
            r15b_unit_args(home.path(), "/srv/a").is_err(),
            "{} was not seen",
            dir.join(&file).display()
        );
    }
}

/// r15b re-check I4/I8: systemd expands `%` specifiers and `$VAR` in `ExecStart=`
/// arguments, so `--data-dir /srv/%u` may well name this folder. An unresolved
/// substitution is not a proven folder; only `%%` and `$$` decode to a literal.
#[test]
fn r15b_linux_unit_args_refuse_unresolved_substitutions() {
    for dir in ["/srv/%u", "/srv/%h/x", "/srv/$USER", "/srv/${USER}"] {
        let home = TempDir::new().unwrap();
        assert!(
            r15b_unit_args(home.path(), dir).is_err(),
            "{dir} was read as a literal folder"
        );
    }
    let home = TempDir::new().unwrap();
    assert_eq!(
        r15b_unit_args(home.path(), "/srv/100%%/$$x").unwrap(),
        ["--daemon", "--data-dir", "/srv/100%/$x"]
    );
}

/// r15b re-check I5, the variable folders: drop-ins under the folders the manager's XDG
/// variables name (data, config dirs, runtime transient) count, a drop-in that only
/// sets a timeout does not, and a search path this cannot model fails. Unix only: the
/// XDG values must be `/` paths, as systemd ignores any other.
#[cfg(unix)]
#[test]
fn r15b_dropin_scan_follows_the_xdg_search_path() {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    use cashpilot_desktop_runtime::takeover::systemd_dropin_for_env;
    let home = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let base = elsewhere.path();
    let env = BTreeMap::from([
        (
            "XDG_DATA_HOME".to_owned(),
            base.join("data").display().to_string(),
        ),
        (
            "XDG_CONFIG_DIRS".to_owned(),
            format!("relative/ignored:{}", base.join("cfg").display()),
        ),
        (
            "XDG_RUNTIME_DIR".to_owned(),
            base.join("run").display().to_string(),
        ),
    ]);
    assert_eq!(systemd_dropin_for_env(home.path(), &env).unwrap(), None);
    let unit_d = format!("{LINUX_UNIT_NAME}.d");
    for dir in [
        base.join("data/systemd/user").join(&unit_d),
        base.join("cfg/systemd/user/service.d"),
        base.join("run/systemd/transient/cashpilot-.service.d"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("10-timeout.conf"), "[Service]\nTimeoutStopSec=5\n").unwrap();
        assert_eq!(
            systemd_dropin_for_env(home.path(), &env).unwrap(),
            None,
            "an inert drop-in in {} counted",
            dir.display()
        );
        fs::write(
            dir.join("20-env.conf"),
            "[Service]\nEnvironment=HOME=/elsewhere\n",
        )
        .unwrap();
        assert_eq!(
            systemd_dropin_for_env(home.path(), &env).unwrap(),
            Some(dir.join("20-env.conf"))
        );
        fs::remove_file(dir.join("20-env.conf")).unwrap();
    }
    // A unit of the same name in the runtime control folder replaces ours.
    let control = base.join("run/systemd/user.control");
    fs::create_dir_all(&control).unwrap();
    fs::write(control.join(LINUX_UNIT_NAME), "[Service]\n").unwrap();
    assert_eq!(
        systemd_dropin_for_env(home.path(), &env).unwrap(),
        Some(control.join(LINUX_UNIT_NAME))
    );
    for (key, value) in [
        ("SYSTEMD_UNIT_PATH", "/x:".to_owned()),
        ("XDG_CONFIG_HOME", base.join("conf").display().to_string()),
    ] {
        let mut env = env.clone();
        env.insert(key.to_owned(), value);
        assert!(systemd_dropin_for_env(home.path(), &env).is_err(), "{key}");
    }
}

/// r15b: Task Scheduler expands `%NAME%` in a task's arguments, so a `%` there is not
/// read as a literal folder either.
#[test]
fn r15b_windows_task_args_refuse_a_percent() {
    use cashpilot_desktop_runtime::takeover::parse_windows_task_args;
    assert!(
        parse_windows_task_args(
            "<Arguments>--daemon --data-dir C:\\Users\\%USERNAME%\\CashPilot</Arguments>"
        )
        .is_err()
    );
}

/// Writes `unit` as the helper unit under `home` and returns `linux_registered_args_at`.
fn r15c_unit_text_args(home: &Path, unit: &str) -> Result<Vec<String>, String> {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    use cashpilot_desktop_runtime::takeover::linux_registered_args_at;
    let user = home.join(".config").join("systemd").join("user");
    fs::create_dir_all(&user).unwrap();
    fs::write(user.join(LINUX_UNIT_NAME), unit).unwrap();
    linux_registered_args_at(home)
}

/// r15c re-check F4 (I5): with no base unit, the unit takeover would publish is still
/// checked against the drop-ins first. A drop-in that replaces `ExecStart=` refuses the
/// rewrite before anything is written, so takeover never publishes a unit systemd
/// would run differently.
#[test]
fn r15c_linux_unit_rewrite_checks_overrides_before_a_first_unit_is_written() {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    use cashpilot_desktop_runtime::takeover::render_linux_unit_preserving_env;
    let home = TempDir::new().unwrap();
    let unit = home
        .path()
        .join(".config")
        .join("systemd")
        .join("user")
        .join(LINUX_UNIT_NAME);
    let args = vec!["--daemon".to_owned()];
    let exe = "/opt/cashpilot/CashPilotClub";
    assert!(render_linux_unit_preserving_env(&unit, exe, &args).is_ok());
    let dropins = unit.with_file_name("cashpilot-.service.d");
    fs::create_dir_all(&dropins).unwrap();
    fs::write(
        dropins.join("override.conf"),
        "[Service]\nExecStart=\nExecStart=/opt/old/CashPilotClub --daemon --data-dir /srv/b\n",
    )
    .unwrap();
    assert!(
        render_linux_unit_preserving_env(&unit, exe, &args).is_err(),
        "a unit was rendered for publication under an ExecStart= override"
    );
    assert!(!unit.exists());
}

/// r15c re-check F5 (I5): systemd ends a line at `\r` and reads NUL differently from
/// this reader, so a drop-in or unit with either fails before the allowlist applies.
#[test]
fn r15c_systemd_files_with_a_carriage_return_or_nul_fail_closed() {
    use cashpilot_desktop_runtime::helper::LINUX_UNIT_NAME;
    let plain = "[Unit]\nDescription=CashPilot\n\n[Service]\nType=simple\nExecStart=/opt/cashpilot/CashPilotClub --daemon --data-dir /srv/a\n";
    for sep in ["\r", "\0"] {
        let home = TempDir::new().unwrap();
        assert_eq!(
            r15c_unit_text_args(home.path(), plain).unwrap(),
            ["--daemon", "--data-dir", "/srv/a"]
        );
        let dir = home
            .path()
            .join(".config/systemd/user")
            .join(format!("{LINUX_UNIT_NAME}.d"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("10-timeout.conf"),
            format!(
                "[Service]\nTimeoutStopSec=5{sep}ExecStart={sep}ExecStart=/opt/old/CashPilotClub --daemon --data-dir /srv/b\n"
            ),
        )
        .unwrap();
        assert!(
            r15c_unit_text_args(home.path(), plain).is_err(),
            "a drop-in split by {sep:?} passed"
        );
        let home = TempDir::new().unwrap();
        let unit = plain.replace("Type=simple\n", &format!("Type=simple{sep}"));
        assert!(
            r15c_unit_text_args(home.path(), &unit).is_err(),
            "a unit with {sep:?} passed"
        );
    }
}

/// r15c re-check F6 (I4/I8): the effective `ExecStart=` is the last one after the last
/// empty reset; two without a reset, or a backslash escape this does not decode
/// exactly, fail instead of naming a folder.
#[test]
fn r15c_linux_unit_args_follow_resets_and_refuse_escapes() {
    let unit =
        |exec: &str| format!("[Unit]\nDescription=CashPilot\n\n[Service]\nType=simple\n{exec}\n");
    let home = TempDir::new().unwrap();
    assert_eq!(
        r15c_unit_text_args(
            home.path(),
            &unit(
                "ExecStart=/opt/x --daemon --data-dir /srv/b\nExecStart=\nExecStart=/opt/x --daemon --data-dir /srv/a"
            )
        )
        .unwrap(),
        ["--daemon", "--data-dir", "/srv/a"],
        "the reset was ignored"
    );
    for exec in [
        "ExecStart=/opt/x --daemon --data-dir /srv/b\nExecStart=/opt/x --daemon --data-dir /srv/a",
        "ExecStart=/opt/x --daemon --data-dir \"/srv/\\x41\"",
        "ExecStart=/opt/x --daemon --data-dir \"/srv/\\101\"",
        "ExecStart=/opt/x --daemon --data-dir \"/srv/\\u0041\"",
        "ExecStart=/opt/x --daemon --data-dir /srv/\\x41",
        "ExecStart=/opt/x --daemon --data-dir '/srv/a'",
        "ExecStart=@/opt/x x --daemon --data-dir /srv/a",
        "ExecStart=/opt/x --daemon --data-dir /srv/a\nExecStart=",
    ] {
        let home = TempDir::new().unwrap();
        assert!(
            r15c_unit_text_args(home.path(), &unit(exec)).is_err(),
            "{exec:?} named a folder"
        );
    }
    let home = TempDir::new().unwrap();
    assert_eq!(
        r15c_unit_text_args(
            home.path(),
            &unit("ExecStart=/opt/x --daemon --data-dir \"/srv/a b\\\\c\\\"d\"")
        )
        .unwrap(),
        ["--daemon", "--data-dir", "/srv/a b\\c\"d"],
        "the escapes the renderer writes still decode"
    );
    assert!(
        takeover::try_extract_systemd_folder_env(&unit(
            "Environment=\"CASHPILOT_DESKTOP_DATA_DIR=/srv/\\x41\"\nExecStart=/opt/x --daemon"
        ))
        .is_err()
    );
}

/// A registrar whose registration is the Windows task `xml`, matched and parsed the
/// way the OS registrar does it on Windows.
struct R15cWindowsTask {
    xml: String,
}

impl HelperRegistrar for R15cWindowsTask {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(takeover::parse_windows_task_command(&self.xml))
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        Ok(takeover::windows_task_args_match(&self.xml, args))
    }
    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        takeover::parse_windows_task_args(&self.xml).map(Some)
    }
    fn rewrite_in_place(
        &self,
        _exec_path: &str,
        _args: &[String],
        _force_reload: bool,
    ) -> Result<RewriteResult, String> {
        Ok(RewriteResult::Unchanged)
    }
}

/// r15c re-check F7: a task whose `--data-dir` contains `%` is never this folder, even
/// when its text equals this folder's path exactly: Task Scheduler expands `%NAME%`,
/// so the exact-match shortcut refuses it like the parser does.
#[test]
fn r15c_windows_exact_match_refuses_a_percent_folder() {
    use cashpilot_desktop_runtime::helper::{
        RegistrationBinding, helper_args, render_windows_task_xml,
    };
    use cashpilot_desktop_runtime::takeover::registration_binding_for;
    let app = PathBuf::from(r"C:\Users\%USERNAME%\CashPilot");
    let args = helper_args(Some(&app));
    let xml = render_windows_task_xml(r"C:\Program Files\CashPilot\cp.exe", &args, "u", "d");
    assert!(!takeover::windows_task_args_match(&xml, &args));
    let reg = R15cWindowsTask { xml };
    let binding = registration_binding_for(&reg, TargetOs::Windows, &app);
    assert!(
        !matches!(binding, Ok(RegistrationBinding::ThisFolder)),
        "{binding:?}"
    );
}

/// CodeRabbit #1434 architecture finding and takeover.rs:2294: takeover unloads a
/// verified job that has no plist and no `helper-version`, then stops before Step 8.
/// The retry sees no loaded job and no registration, yet still writes the replacement,
/// because the obligation was saved before the unload. It is cleared once installed.
#[test]
fn r16_an_unloaded_jobs_replacement_survives_a_stopped_takeover() {
    struct LoadedOnly {
        inner: FakeRegistrar,
        loaded: std::sync::atomic::AtomicBool,
        fail_rewrite_once: std::sync::atomic::AtomicBool,
    }
    impl HelperRegistrar for LoadedOnly {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            self.inner.registered_exe()
        }
        fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
            self.inner.registered_args_match(args)
        }
        fn fence_unregistered_launch_authority(
            &self,
            _exec_path: &str,
            before_unload: &dyn Fn() -> Result<(), String>,
        ) -> Result<bool, String> {
            if !self.loaded.load(Ordering::SeqCst) {
                return Ok(false);
            }
            before_unload()?;
            self.loaded.store(false, Ordering::SeqCst);
            Ok(true)
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            args: &[String],
            force_reload: bool,
        ) -> Result<RewriteResult, String> {
            if self.fail_rewrite_once.swap(false, Ordering::SeqCst) {
                return Err("injected: the process stopped before Step 8".to_owned());
            }
            self.inner.rewrite_in_place(exec_path, args, force_reload)
        }
    }
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let _ = fs::remove_file(app.join("helper-version"));
    let reg = LoadedOnly {
        inner: FakeRegistrar::empty(),
        loaded: std::sync::atomic::AtomicBool::new(true),
        fail_rewrite_once: std::sync::atomic::AtomicBool::new(true),
    };
    let kc = FakeKeychain::with_master_key(&key);
    let intent = app
        .join(TAKEOVER_RUN_DIR)
        .join(takeover::REPLACE_UNLOADED_JOB_FILE);

    let first = r15_run(&app, 4200, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert!(!reg.loaded.load(Ordering::SeqCst), "the job was unloaded");
    assert!(intent.exists(), "the owed replacement was not saved");
    assert_eq!(reg.inner.last_write(), None);

    let retry = r15_run(&app, 4201, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert_eq!(
        retry.registration,
        RegistrationStatus::Rewritten,
        "{retry:?}"
    );
    assert_eq!(
        reg.inner.last_write(),
        Some((
            R15_OWN_EXE.to_owned(),
            vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                app.display().to_string()
            ]
        )),
        "the retry installs the replacement"
    );
    assert!(!intent.exists(), "a met obligation stays behind");
}

/// CodeRabbit #1434 takeover.rs:553: `run` records its process again before it takes
/// `.takeover.lock`. That second record waits for `3x-processes.lock` only as long as
/// the startup recorder does, then refuses, so a process that holds the list's lock
/// cannot keep a window or daemon blocked.
#[test]
fn r16_the_second_process_record_wait_is_bounded() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(app.join(TAKEOVER_RUN_DIR)).unwrap();
    let holder = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(app.join(TAKEOVER_RUN_DIR).join("3x-processes.lock"))
        .unwrap();
    holder.lock().unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let path = app.clone();
    std::thread::spawn(move || {
        let reg = FakeRegistrar::empty();
        let kc = FakeKeychain::default();
        let out = r15_run(&path, 4300, &FakeProcessTable::default(), &reg, &kc);
        let _ = tx.send(out);
    });
    let wait = takeover::STARTUP_RECORD_LOCK_WAIT;
    let out = rx
        .recv_timeout(wait + Duration::from_secs(20))
        .expect("takeover blocked on 3x-processes.lock");
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "old_helper_alive", "{out:?}");
    assert!(
        out.detail.contains("another CashPilot process is updating"),
        "{out:?}"
    );
    assert!(!out.detail.contains("remove"), "{out:?}");
    drop(holder);
}

/// CodeRabbit #1434 takeover.rs:4086: the executable is read from the same effective
/// `ExecStart=` as the arguments. A first command cleared by an empty `ExecStart=`
/// does not name the executable, and forms the effective reader refuses have none.
#[test]
fn r16_systemd_exe_follows_the_effective_exec_start() {
    let unit = "[Service]\nExecStart=/opt/one/cashpilot --daemon\nExecStart=\nExecStart=/opt/two/cashpilot --daemon --data-dir /srv/b\n";
    assert_eq!(
        extract_systemd_exec_start(unit).as_deref(),
        Some("/opt/two/cashpilot")
    );
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("cashpilot.service");
    fs::write(&path, unit).unwrap();
    assert_eq!(
        linux_registered_exe_from_path(&path).unwrap().as_deref(),
        Some("/opt/two/cashpilot")
    );
    for refused in [
        "[Service]\nExecStart=/opt/one/cashpilot\nExecStart=/opt/two/cashpilot\n",
        "[Service]\nExecStart=\n",
        "[Service]\nExecStart=-/opt/one/cashpilot --daemon\n",
    ] {
        assert_eq!(extract_systemd_exec_start(refused), None, "{refused}");
        fs::write(&path, refused).unwrap();
        assert!(linux_registered_exe_from_path(&path).is_err(), "{refused}");
    }
    let single = "[Service]\nExecStart=/opt/one/cashpilot --daemon\n";
    assert_eq!(
        extract_systemd_exec_start(single).as_deref(),
        Some("/opt/one/cashpilot")
    );
}

/// CodeRabbit #1434 takeover.rs:4111 (r17): another executable's unit is read for its
/// executable alone, so an argument systemd substitutes (`%u`, `$USER`) does not turn
/// "a different program, leave it alone" into an error on the `Done` path. The full
/// argument reader still refuses those arguments before any claim or rewrite.
#[test]
fn r17_a_foreign_units_substituted_arguments_do_not_hide_its_executable() {
    for unit in [
        "[Service]\nExecStart=/opt/other/cashpilot --daemon --data-dir /srv/%u\n",
        "[Service]\nExecStart=/opt/other/cashpilot --daemon --data-dir $HOME/cp\n",
        "[Service]\nExecStart=/opt/other/cashpilot 'single quoted'\n",
    ] {
        assert_eq!(
            extract_systemd_exec_start(unit).as_deref(),
            Some("/opt/other/cashpilot"),
            "{unit}"
        );
        assert_eq!(
            cashpilot_desktop_runtime::takeover::extract_systemd_exec_start_args(unit),
            None,
            "{unit}"
        );
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("cashpilot.service");
        fs::write(&path, unit).unwrap();
        assert_eq!(
            linux_registered_exe_from_path(&path).unwrap().as_deref(),
            Some("/opt/other/cashpilot"),
            "{unit}"
        );
    }
}

/// A registrar for the r17 cases: a job launchd keeps loaded with no plist (the inner
/// fake models the plist), a Step 8 that fails once before writing, and an activation
/// that fails after the plist or unit is written.
struct R17Registrar {
    inner: FakeRegistrar,
    loaded: std::sync::atomic::AtomicBool,
    fail_rewrite_once: std::sync::atomic::AtomicBool,
    fail_activation: std::sync::atomic::AtomicBool,
    fence_writes: std::sync::atomic::AtomicBool,
    args_need_registration: std::sync::atomic::AtomicBool,
    /// r18: launchd keeps another folder's job loaded with no plist on disk.
    loaded_other: std::sync::atomic::AtomicBool,
    /// r18: rewrites asked to load the plist (`force_reload`).
    forced_rewrites: AtomicUsize,
}

impl R17Registrar {
    fn new(inner: FakeRegistrar) -> Self {
        Self {
            inner,
            loaded: std::sync::atomic::AtomicBool::new(false),
            fail_rewrite_once: std::sync::atomic::AtomicBool::new(false),
            fail_activation: std::sync::atomic::AtomicBool::new(false),
            fence_writes: std::sync::atomic::AtomicBool::new(false),
            args_need_registration: std::sync::atomic::AtomicBool::new(false),
            loaded_other: std::sync::atomic::AtomicBool::new(false),
            forced_rewrites: AtomicUsize::new(0),
        }
    }

    fn set_registration(&self, content: Option<(&str, &str)>) {
        *self.inner.registered_exe.lock().unwrap() = content.map(|(exe, _)| exe.to_owned());
        *self.inner.current_content.lock().unwrap() =
            content.map(|(exe, args)| format!("3x:{exe} {args}"));
    }
}

impl HelperRegistrar for R17Registrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        self.inner.registered_exe()
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        self.inner.registered_args_match(args)
    }
    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        // The OS registrar fails to read the arguments of a missing plist or unit.
        if self.args_need_registration.load(Ordering::SeqCst)
            && self.inner.registered_exe()?.is_none()
        {
            return Err("cannot read LaunchAgent plist: No such file".to_owned());
        }
        self.inner.registered_args()
    }
    fn fence_unregistered_launch_authority(
        &self,
        _exec_path: &str,
        before_unload: &dyn Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        self.inner
            .unregistered_fences
            .fetch_add(1, Ordering::SeqCst);
        if !self.loaded.load(Ordering::SeqCst) {
            return Ok(false);
        }
        before_unload()?;
        self.loaded.store(false, Ordering::SeqCst);
        Ok(true)
    }
    fn registration_content(&self) -> Result<Option<String>, String> {
        self.inner.registration_content()
    }
    fn check_loaded_job_for_replacement(&self, _exec_path: &str) -> Result<(), String> {
        if self.loaded_other.load(Ordering::SeqCst) {
            return Err("injected: launchd has another folder's job loaded".to_owned());
        }
        Ok(())
    }
    fn fence_launch_authority(
        &self,
        exec_path: &str,
        args: &[String],
    ) -> Result<RewriteResult, String> {
        self.inner.fences.fetch_add(1, Ordering::SeqCst);
        // The registered fence unloads a loaded job too, but records nothing.
        self.loaded.store(false, Ordering::SeqCst);
        if self.fence_writes.load(Ordering::SeqCst) {
            // Linux: the unit is written, then `daemon-reload` fails.
            self.inner.rewrite_in_place(exec_path, args, true)?;
            if self.fail_activation.load(Ordering::SeqCst) {
                return Err("injected: systemctl --user daemon-reload failed".to_owned());
            }
            return Ok(RewriteResult::Rewritten);
        }
        Ok(RewriteResult::Unchanged)
    }
    fn rewrite_in_place(
        &self,
        exec_path: &str,
        args: &[String],
        force_reload: bool,
    ) -> Result<RewriteResult, String> {
        if self.fail_rewrite_once.swap(false, Ordering::SeqCst) {
            return Err("injected: the process stopped before Step 8".to_owned());
        }
        if force_reload {
            self.forced_rewrites.fetch_add(1, Ordering::SeqCst);
        }
        let result = self.inner.rewrite_in_place(exec_path, args, force_reload)?;
        if self.fail_activation.load(Ordering::SeqCst) {
            // macOS: the plist is written, then `launchctl bootstrap` fails.
            return Err("injected: launchctl bootstrap failed".to_owned());
        }
        Ok(result)
    }
}

/// CodeRabbit #1434 takeover.rs:2413 (r17): a retry that finds another folder's
/// registration holding the account's job leaves it alone and keeps this folder's owed
/// replacement. `Done` says it is pending. Once that registration is gone, the `Done`
/// path installs this folder's replacement and clears the obligation.
#[test]
fn r17_a_siblings_registration_keeps_the_replacement_owed() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let _ = fs::remove_file(app.join("helper-version"));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    reg.inner.models_args.store(true, Ordering::SeqCst);
    reg.loaded.store(true, Ordering::SeqCst);
    reg.fail_rewrite_once.store(true, Ordering::SeqCst);
    let kc = FakeKeychain::with_master_key(&key);
    let intent = app
        .join(TAKEOVER_RUN_DIR)
        .join(takeover::REPLACE_UNLOADED_JOB_FILE);

    let first = r15_run(&app, 4200, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert!(intent.exists(), "the owed replacement was not saved");

    // Folder B takes the account's registration before A retries.
    let sibling = tmp.path().join("other");
    fs::create_dir_all(&sibling).unwrap();
    let b_args = format!("--daemon --data-dir {}", sibling.display());
    reg.set_registration(Some((R15_OWN_EXE, &b_args)));
    let writes = reg.inner.write_count();
    let retry = r15_run(&app, 4201, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert_eq!(
        reg.inner.write_count(),
        writes,
        "B's registration was touched"
    );
    assert!(intent.exists(), "A forgot the replacement it still owes");
    assert!(
        retry.detail.contains("still pending"),
        "the pending replacement is not reported: {retry:?}"
    );

    // B's registration goes away: A's next launch installs its own.
    reg.set_registration(None);
    let later = r15_run(&app, 4202, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(later.state, TakeoverState::Done, "{later:?}");
    assert_eq!(
        later.registration,
        RegistrationStatus::Rewritten,
        "{later:?}"
    );
    assert_eq!(
        reg.inner.last_write(),
        Some((
            R15_OWN_EXE.to_owned(),
            vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                app.display().to_string()
            ]
        )),
        "the owed replacement names this folder"
    );
    assert!(!intent.exists(), "a met obligation stays behind");
    // r17b: once installed, the pending note is gone from the outcome and from
    // `takeover.json`.
    assert!(!later.detail.contains("still pending"), "{later:?}");
    let rec = read_takeover_record(&app).unwrap();
    assert!(!rec.detail.contains("still pending"), "{rec:?}");
}

/// CodeRabbit #1434 takeover.rs:3121 (r17): with the plist gone and only
/// `helper-version` left, the fence is chosen by the plist, not the helper record, so
/// the unloaded job's replacement names the folder the fence verified instead of a
/// bare `--daemon` that launchd's own environment may point elsewhere.
#[test]
fn r17_a_helper_record_without_a_plist_keeps_the_proven_folder() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    assert!(
        app.join("helper-version").exists(),
        "fixture keeps the record"
    );
    let reg = R17Registrar::new(FakeRegistrar::empty());
    reg.loaded.store(true, Ordering::SeqCst);
    let kc = FakeKeychain::with_master_key(&key);
    let out = r15_run(&app, 4200, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(
        !reg.loaded.load(Ordering::SeqCst),
        "the job was not unloaded"
    );
    assert_eq!(
        reg.inner.last_write(),
        Some((
            R15_OWN_EXE.to_owned(),
            vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                app.display().to_string()
            ]
        )),
        "the replacement does not name the verified folder"
    );
}

/// CodeRabbit #1434 takeover.rs:2409 (r17): a plist written before `launchctl
/// bootstrap` fails, or a unit written before `daemon-reload` fails, is published. The
/// refusal stays (the next launch retries), but `takeover.json` and the outcome report
/// the registration as rewritten, not unchanged.
#[test]
fn r17_a_failed_activation_reports_the_published_registration() {
    for linux_fence in [false, true] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(&app).unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(&app, true, Some(&key));
        let reg = R17Registrar::new(FakeRegistrar::with_2x("/Applications/CashPilot 2.app/cp"));
        reg.fail_activation.store(true, Ordering::SeqCst);
        reg.fence_writes.store(linux_fence, Ordering::SeqCst);
        let kc = FakeKeychain::with_master_key(&key);
        // The fence that writes is the Linux and Windows one: run that case as Linux.
        let os = if linux_fence {
            TargetOs::Linux
        } else {
            TargetOs::MacOs
        };
        let out = r15_try_run_on(os, &app, 4200, &FakeProcessTable::default(), &reg, &kc).unwrap();
        assert_eq!(out.state, TakeoverState::Refused, "{linux_fence}: {out:?}");
        assert_eq!(out.reason, "registration_failed", "{linux_fence}: {out:?}");
        assert!(
            reg.inner.write_count() > 0,
            "{linux_fence}: nothing was written"
        );
        assert_eq!(
            out.registration,
            RegistrationStatus::Rewritten,
            "{linux_fence}: {out:?}"
        );
        let rec = read_takeover_record(&app).unwrap();
        assert_eq!(
            rec.registration,
            RegistrationStatus::Rewritten,
            "{linux_fence}"
        );
    }
}

/// r17b re-check item 2: with no plist before Step 8, the "before" reading has no
/// arguments to read (the OS registrar fails on the missing file). It still counts as a
/// reading, so a plist written before a failed `launchctl bootstrap` is reported as
/// rewritten.
#[test]
fn r17b_a_first_registration_written_before_a_failed_activation_is_reported() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let _ = fs::remove_file(app.join("helper-version"));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    reg.inner.models_args.store(true, Ordering::SeqCst);
    reg.args_need_registration.store(true, Ordering::SeqCst);
    reg.loaded.store(true, Ordering::SeqCst);
    reg.fail_activation.store(true, Ordering::SeqCst);
    let kc = FakeKeychain::with_master_key(&key);
    let out = r15_run(&app, 4200, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "registration_failed", "{out:?}");
    assert_eq!(reg.inner.write_count(), 1, "the plist was not written");
    assert_eq!(out.registration, RegistrationStatus::Rewritten, "{out:?}");
    let rec = read_takeover_record(&app).unwrap();
    assert_eq!(rec.registration, RegistrationStatus::Rewritten);
}

/// r18 helper: folder A's takeover records `Done` while folder B's registration holds
/// the account's job, so A still owes its replacement. Returns A's folder and the
/// marker path.
fn r18_owed_replacement(
    tmp: &TempDir,
    reg: &R17Registrar,
    kc: &FakeKeychain,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let _ = fs::remove_file(app.join("helper-version"));
    reg.inner.models_args.store(true, Ordering::SeqCst);
    reg.loaded.store(true, Ordering::SeqCst);
    reg.fail_rewrite_once.store(true, Ordering::SeqCst);
    let intent = app
        .join(TAKEOVER_RUN_DIR)
        .join(takeover::REPLACE_UNLOADED_JOB_FILE);
    let first = r15_run(&app, 4200, &FakeProcessTable::default(), reg, kc);
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    let sibling = tmp.path().join("other");
    fs::create_dir_all(&sibling).unwrap();
    let b_args = format!("--daemon --data-dir {}", sibling.display());
    reg.set_registration(Some((R15_OWN_EXE, &b_args)));
    let retry = r15_run(&app, 4201, &FakeProcessTable::default(), reg, kc);
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert!(intent.exists(), "the replacement is not owed");
    assert!(retry.detail.contains("still pending"), "{retry:?}");
    (app, intent)
}

/// CodeRabbit #1434 takeover.rs:1730 (r18): a `Done` launch that wrote the owed plist
/// and then failed `launchctl bootstrap` leaves the replacement owed. The next launch
/// finds its own plist and must load it again before it clears the marker.
#[test]
fn r18_owed_replacement_retries_activation_before_it_is_cleared() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&tmp.path().join("CashPilot"), true, Some(&key));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    let kc = FakeKeychain::with_master_key(&key);
    let (app, intent) = r18_owed_replacement(&tmp, &reg, &kc);

    // B's registration is gone; A writes its plist, then `launchctl bootstrap` fails.
    reg.set_registration(None);
    reg.fail_activation.store(true, Ordering::SeqCst);
    let failed = r15_try_run(&app, 4202, &FakeProcessTable::default(), &reg, &kc);
    assert!(failed.is_err(), "{failed:?}");
    assert!(intent.exists(), "a failed activation cleared the marker");
    assert_eq!(
        reg.inner.registered_exe().unwrap().as_deref(),
        Some(R15_OWN_EXE),
        "the plist was not written before the bootstrap failed"
    );

    reg.fail_activation.store(false, Ordering::SeqCst);
    let forced = reg.forced_rewrites.load(Ordering::SeqCst);
    let later = r15_run(&app, 4203, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(later.state, TakeoverState::Done, "{later:?}");
    assert!(
        reg.forced_rewrites.load(Ordering::SeqCst) > forced,
        "the owed replacement was cleared without loading its plist"
    );
    assert!(!intent.exists(), "a met obligation stays behind");
    assert!(!later.detail.contains("still pending"), "{later:?}");
}

/// CodeRabbit #1434 takeover.rs:1696 (r18): B's plist is gone but launchd still has
/// B's job loaded. A missing plist does not prove that no job is loaded, so A writes
/// nothing and keeps its replacement owed until that job is gone.
#[test]
fn r18_owed_replacement_waits_for_a_loaded_job_of_another_folder() {
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&tmp.path().join("CashPilot"), true, Some(&key));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    let kc = FakeKeychain::with_master_key(&key);
    let (app, intent) = r18_owed_replacement(&tmp, &reg, &kc);

    reg.set_registration(None);
    reg.loaded_other.store(true, Ordering::SeqCst);
    let writes = reg.inner.write_count();
    let held = r15_run(&app, 4202, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(held.state, TakeoverState::Done, "{held:?}");
    assert_eq!(held.registration, RegistrationStatus::Unchanged, "{held:?}");
    assert_eq!(
        reg.inner.write_count(),
        writes,
        "a plist was written while another folder's job is loaded"
    );
    assert!(intent.exists(), "the replacement is no longer owed");
    assert!(held.detail.contains("still pending"), "{held:?}");

    reg.loaded_other.store(false, Ordering::SeqCst);
    let later = r15_run(&app, 4203, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(
        later.registration,
        RegistrationStatus::Rewritten,
        "{later:?}"
    );
    assert!(!intent.exists(), "a met obligation stays behind");
}

/// CodeRabbit #1434 takeover.rs:1697 (r18): when `takeover.json` cannot be saved
/// without the pending note, the marker stays, so a later launch confirms the
/// installed registration again and clears the note.
#[cfg(unix)]
#[test]
fn r18_pending_note_cleanup_is_retried_after_a_failed_record_write() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&tmp.path().join("CashPilot"), true, Some(&key));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    let kc = FakeKeychain::with_master_key(&key);
    let (app, intent) = r18_owed_replacement(&tmp, &reg, &kc);

    // `takeover.json` sits in `data/`: a read-only `data/` fails its save.
    reg.set_registration(None);
    let data = app.join("data");
    fs::set_permissions(&data, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(data.join(".r18-probe"), b"").is_ok() {
        // Running as root: the folder stays writable, so the failure cannot be made.
        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let failed = r15_try_run(&app, 4202, &FakeProcessTable::default(), &reg, &kc);
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(failed.is_err(), "{failed:?}");
    assert!(
        intent.exists(),
        "the marker went before the record was saved"
    );

    let later = r15_run(&app, 4203, &FakeProcessTable::default(), &reg, &kc);
    assert_eq!(later.state, TakeoverState::Done, "{later:?}");
    assert!(!later.detail.contains("still pending"), "{later:?}");
    let rec = read_takeover_record(&app).unwrap();
    assert!(!rec.detail.contains("still pending"), "{rec:?}");
    assert!(!intent.exists(), "a met obligation stays behind");
}

/// CodeRabbit #1434 takeover.rs:3305 (r18): the Linux fence rewrites a unit whose
/// executable and arguments are already this folder's but whose other text differs,
/// and `daemon-reload` then fails. The unit file was replaced, so the refusal reports
/// the registration as rewritten, not unchanged.
#[test]
fn r18_a_rewrite_that_keeps_exe_and_args_is_reported_as_published() {
    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("CashPilot");
    fs::create_dir_all(&app).unwrap();
    let key = generate_master_key();
    create_go_2x_fixture(&app, true, Some(&key));
    let reg = R17Registrar::new(FakeRegistrar::empty());
    reg.inner.models_args.store(true, Ordering::SeqCst);
    // The fake's "2x:" prefix stands for text other than the executable and arguments.
    *reg.inner.registered_exe.lock().unwrap() = Some(R15_OWN_EXE.to_owned());
    *reg.inner.current_content.lock().unwrap() = Some(format!(
        "2x:{R15_OWN_EXE} --daemon --data-dir {}",
        app.display()
    ));
    let before_args = reg.inner.registered_args().unwrap();
    reg.fence_writes.store(true, Ordering::SeqCst);
    reg.fail_activation.store(true, Ordering::SeqCst);
    let kc = FakeKeychain::with_master_key(&key);
    // A unit rewrite: run it as Linux.
    let out = r15_try_run_on(
        TargetOs::Linux,
        &app,
        4200,
        &FakeProcessTable::default(),
        &reg,
        &kc,
    )
    .unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "registration_failed", "{out:?}");
    assert_eq!(reg.inner.write_count(), 1, "the unit was not written");
    assert_eq!(
        reg.inner.registered_args().unwrap(),
        before_args,
        "the write changed the arguments, so it does not test this case"
    );
    assert_eq!(out.registration, RegistrationStatus::Rewritten, "{out:?}");
    let rec = read_takeover_record(&app).unwrap();
    assert_eq!(rec.registration, RegistrationStatus::Rewritten);
}

/// A `pre-3.0.0` manifest in the shared `cashpilot-backup` contract, with every Desktop
/// database listed in `sqlite_files`.
#[allow(dead_code)]
fn desktop_manifest(
    files: std::collections::BTreeMap<String, String>,
) -> cashpilot_desktop_runtime::upgrade::BackupManifest {
    let sqlite_files = files
        .keys()
        .filter(|k| k.rsplit('/').next() == Some(cashpilot_store_desktop::DATABASE_NAME))
        .cloned()
        .collect();
    cashpilot_desktop_runtime::upgrade::BackupManifest {
        version: cashpilot_desktop_runtime::upgrade::BACKUP_MANIFEST_VERSION,
        name: cashpilot_desktop_runtime::upgrade::BACKUP_DIR_NAME.to_owned(),
        source_app_version: Some("2.3.0".to_owned()),
        files,
        sqlite_files,
        source_db_present: false,
        source_user_version: None,
        source_db_sha256: None,
        scope: None,
        role: Some(cashpilot_desktop_runtime::upgrade::BackupRole::Desktop),
    }
}

/// Review 6413216066, architecture 1: one artifact contract. A `pre-3.0.0` snapshot that
/// `cashpilot-backup` produces for a stock 2.x install is admitted by Desktop, and the same
/// snapshot is restored by `cashpilot-backup`, which clears the database's SQLite sidecars.
#[test]
fn r19_shared_backup_artifact_is_admitted_and_restorable() {
    use cashpilot_backup::{
        BackupOutcome, BackupRole, BackupSpec, EntryKind, MigrateLock, PRE_3_0_BACKUP_NAME,
        create_pre_upgrade_backup, restore_backup,
    };
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let key = generate_master_key();
    create_go_2x_fixture(app, false, Some(&key));
    let db_rel = format!("data/{DATABASE_NAME}");
    let cfg_before = fs::read(app.join("config.json")).unwrap();
    assert_eq!(inspect_pre_300_backup(app), BackupState::Absent);

    let spec = BackupSpec {
        root: app.to_path_buf(),
        label: PRE_3_0_BACKUP_NAME.to_owned(),
        entries: vec![
            EntryKind::PlainFile("config.json".to_owned()),
            EntryKind::SqliteFile(db_rel.clone()),
        ],
        skip_if_user_version_at_least: None,
        allow_target_version_backup: false,
        source_app_version: Some("2.3.0".to_owned()),
        role: Some(BackupRole::Desktop),
    };
    {
        let lock = MigrateLock::try_acquire(app).unwrap();
        let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
        assert!(
            matches!(outcome, BackupOutcome::Created { .. }),
            "{outcome:?}"
        );
    }

    // Admitted: the shared producer's manifest passes Desktop's check.
    assert_eq!(inspect_pre_300_backup(app), BackupState::Complete);

    // Restorable: change the live files, leave stale sidecars, restore with the shared crate.
    fs::write(app.join("config.json"), br#"{"deviceName":"changed"}"#).unwrap();
    fs::write(app.join(&db_rel), b"not the snapshot").unwrap();
    for suffix in ["-wal", "-shm", "-journal"] {
        fs::write(app.join(format!("{db_rel}{suffix}")), b"stale sidecar").unwrap();
    }
    let manifest = restore_backup(app, PRE_3_0_BACKUP_NAME).unwrap();
    assert_eq!(manifest.sqlite_files, vec![db_rel.clone()]);
    assert_eq!(fs::read(app.join("config.json")).unwrap(), cfg_before);
    assert_eq!(sha256_file(&app.join(&db_rel)), manifest.files[&db_rel]);
    let restored = rusqlite::Connection::open(app.join(&db_rel)).unwrap();
    let n: i64 = restored
        .query_row("SELECT count(*) FROM credentials", [], |r| r.get(0))
        .unwrap();
    assert!(n > 0, "the restored database holds the snapshot's rows");
    drop(restored);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !app.join(format!("{db_rel}{suffix}")).exists(),
            "restore must clear the {suffix} sidecar"
        );
    }

    // A manifest outside the shared contract is refused, never admitted: the old Desktop-only
    // string version, and a shared manifest that does not record the Desktop role.
    let manifest_path = app
        .join("backups")
        .join(BACKUP_DIR_NAME)
        .join(BACKUP_MANIFEST_FILE);
    let shared: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    for (what, edit) in [
        ("string version", ("version", serde_json::json!("2.3.0"))),
        ("server role", ("role", serde_json::json!("server"))),
        ("no sqlite_files", ("sqlite_files", serde_json::json!([]))),
    ] {
        let mut bad = shared.clone();
        bad[edit.0] = edit.1;
        fs::remove_file(&manifest_path).unwrap();
        fs::write(&manifest_path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(
            matches!(inspect_pre_300_backup(app), BackupState::CorruptManifest(_)),
            "{what} must be refused"
        );
    }
}

/// Review 6415120092, architecture: a valid Desktop snapshot is not enough on its own. When
/// the folder holds a live Accounts database, the takeover migrates it, so the admitted
/// snapshot must cover it. A config-only snapshot from the shared producer is refused
/// before anything is stopped, fenced or migrated; one that covers the database is admitted.
#[test]
fn r20_a_snapshot_must_cover_the_live_accounts_database() {
    use cashpilot_backup::{
        BackupOutcome, BackupRole, BackupSpec, EntryKind, MigrateLock, PRE_3_0_BACKUP_NAME,
        create_pre_upgrade_backup,
    };
    let snapshot = |app: &Path, entries: Vec<EntryKind>| {
        let spec = BackupSpec {
            root: app.to_path_buf(),
            label: PRE_3_0_BACKUP_NAME.to_owned(),
            entries,
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: Some("2.3.0".to_owned()),
            role: Some(BackupRole::Desktop),
        };
        let lock = MigrateLock::try_acquire(app).unwrap();
        let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
        assert!(
            matches!(outcome, BackupOutcome::Created { .. }),
            "{outcome:?}"
        );
    };
    let db_rel = format!("data/{DATABASE_NAME}");
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";

    // A valid config-only Desktop snapshot while the live Accounts database exists.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let key = generate_master_key();
    create_go_2x_fixture(app, false, Some(&key));
    snapshot(app, vec![EntryKind::PlainFile("config.json".to_owned())]);
    // The snapshot itself is intact; it just does not hold the database.
    assert_eq!(inspect_pre_300_backup(app), BackupState::Complete);
    match check_backup_covers_live_accounts_db(app) {
        Err(msg) => assert!(msg.contains(&db_rel), "{msg}"),
        Ok(()) => panic!("a snapshot without the live Accounts database was admitted"),
    }
    let before = snapshot_user_files(app);
    let env = BTreeMap::new();
    let procs = FakeProcessTable::default();
    procs.insert_alive(500, exe, 5000);
    procs.insert_alive(501, exe, 1000);
    let reg = FakeRegistrar::with_2x(exe);
    let kc = FakeKeychain::with_master_key(&key);
    let clock = FakeClock::instant();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::MacOs,
        app,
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
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(!out.migrated);
    assert!(procs.signalled_pids().is_empty(), "nothing stopped");
    assert_eq!(reg.write_count(), 0, "the registration was not touched");
    assert_eq!(reg.fences.load(Ordering::SeqCst), 0, "no fence");
    assert_eq!(
        reg.unregistered_fences.load(Ordering::SeqCst),
        0,
        "no fence"
    );
    assert_eq!(before, snapshot_user_files(app), "nothing changed");

    // Control: the same folder with a snapshot that covers the database is admitted.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    create_go_2x_fixture(app, false, Some(&key));
    snapshot(
        app,
        vec![
            EntryKind::PlainFile("config.json".to_owned()),
            EntryKind::SqliteFile(db_rel.clone()),
        ],
    );
    assert_eq!(inspect_pre_300_backup(app), BackupState::Complete);
    assert_eq!(check_backup_covers_live_accounts_db(app), Ok(()));

    // Control: a config-only snapshot of a folder with no Accounts database is admitted.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    create_go_2x_fixture(app, false, None);
    fs::remove_file(app.join(&db_rel)).unwrap();
    snapshot(app, vec![EntryKind::PlainFile("config.json".to_owned())]);
    assert_eq!(inspect_pre_300_backup(app), BackupState::Complete);
    assert_eq!(check_backup_covers_live_accounts_db(app), Ok(()));
}

/// Review 6413216066, architecture 3: a sibling's plist on disk does not prove who owns
/// the job launchd has loaded. When the loaded job may still serve this folder, the
/// takeover refuses before Step 6, and touches neither the job nor the sibling's plist.
#[test]
fn r19_sibling_registration_still_checks_the_loaded_job() {
    let exe = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let other = format!("3x:{exe} --daemon --data-dir /Users/me/other-folder");
    for loaded_job_err in [Some("launchd still has the old helper job loaded"), None] {
        let tmp = TempDir::new().unwrap();
        let key = generate_master_key();
        create_go_2x_fixture(tmp.path(), true, Some(&key));
        let cfg_before = fs::read(tmp.path().join("config.json")).unwrap();
        let env = BTreeMap::new();
        let procs = FakeProcessTable::default();
        let reg = FakeRegistrar::with_2x(exe);
        *reg.current_content.lock().unwrap() = Some(other.clone());
        *reg.loaded_job_err.lock().unwrap() = loaded_job_err.map(str::to_owned);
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
        let out = takeover::run(&ctx).unwrap();
        assert_eq!(reg.write_count(), 0);
        assert_eq!(reg.fences.load(Ordering::SeqCst), 0);
        assert_eq!(reg.unregistered_fences.load(Ordering::SeqCst), 0);
        assert_eq!(
            reg.current_content.lock().unwrap().as_deref(),
            Some(other.as_str())
        );
        match loaded_job_err {
            Some(err) => {
                assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
                assert_eq!(out.reason, "old_helper_alive");
                assert!(out.detail.contains(err), "{out:?}");
                assert_eq!(
                    fs::read(tmp.path().join("config.json")).unwrap(),
                    cfg_before,
                    "nothing is migrated"
                );
            }
            None => assert_eq!(out.state, TakeoverState::Done, "{out:?}"),
        }
    }
}

/// The classifier behind the check: no job, or a job of this executable, leaves the
/// folder; a job of another executable needs proof that it serves another folder.
#[test]
fn r19_loaded_job_of_another_executable_needs_proof_of_another_folder() {
    use cashpilot_desktop_runtime::helper::loaded_job_leaves_this_folder;
    let own = "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub";
    let print = |prog: &str| {
        Ok((
            true,
            format!(
                "gui/501/x = {{\n\tprogram = {prog}\n\targuments = {{\n\t\t{prog}\n\t\t--daemon\n\t}}\n}}\n"
            ),
            String::new(),
        ))
    };
    let this_folder = |_: &str| Err("serves this folder".to_owned());
    let another = |_: &str| Ok(());
    let old = "/Applications/Old.app/x";
    assert!(loaded_job_leaves_this_folder(print(old), own, &this_folder).is_err());
    assert!(loaded_job_leaves_this_folder(print(old), own, &another).is_ok());
    assert!(loaded_job_leaves_this_folder(print(own), own, &this_folder).is_ok());
    let missing = Ok((false, String::new(), "Could not find service".to_owned()));
    assert!(loaded_job_leaves_this_folder(missing, own, &this_folder).is_ok());
    assert!(
        loaded_job_leaves_this_folder(Err("launchctl timed out".to_owned()), own, &another)
            .is_err()
    );
}
