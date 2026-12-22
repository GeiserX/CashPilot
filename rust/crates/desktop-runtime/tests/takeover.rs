use cashpilot_desktop_runtime::{
    client_id::{ClientIdentity, device_hostname},
    config::{
        DesktopConfig, ENV_EARNER_SECRETS, ENV_EARNFM_KEY, ENV_PIDS_LIMIT, ENV_PROXIED_ONLY,
        ENV_REPOCKET_KEY, ENV_TUNNEL_IMAGE, Pairing, PairingCredential, detect_desktop_1x,
        load_config, read_pairing, settings_rows,
    },
    crypto::{
        EncryptedColumn, MasterKey, NativeRegistryEntry, encrypt_column_value,
        load_native_registry, read_native_entry_env,
    },
    helper::{
        HelperManager, HelperRecord, HelperStatus, helper_args, quote_windows_arg,
        render_launch_agent_plist, render_launch_agent_plist_preserving_env,
        render_systemd_user_unit, render_windows_task_xml, stop_and_wait, utf16le_with_bom,
        write_helper_record,
    },
    hub_metrics::{MetricsAuthResult, authorize_metrics},
    keychain::{
        ACCOUNT_FLEET_KEY, ACCOUNT_MASTER_KEY, ACCOUNT_PAIRING, ACCOUNT_SECUREVM_PASSWORDS,
        KEYRING_SERVICE, KeyOrigin, KeychainBackend, KeychainError, LinuxSecretOp, MasterKeyError,
        Secret, decode_go_keyring_macos, encode_go_keyring_macos, has_any_ciphertext,
        linux_secret_label, linux_secret_service_get_via, macos_security_get_via,
        map_linux_secret_service_op_error, resolve_master_key, windows_cred_read_via,
        windows_target_name,
    },
    paths::{TargetOs, resolve_app_dir_for, safe_data_dir, safe_data_dir_for_delete},
    takeover::{
        CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
        TakeoverContext, TakeoverOutcome, TakeoverState, run as run_takeover,
    },
    uninstall::{
        EntryOwnership, FirewallRemoval, LiveUninstallHooks, MANUAL_DOCKER_REMOVE_CMD,
        ProcessIdentity, ProcessProbe, UninstallHooks, UninstallOptions, check_entry_ownership,
        firewall_rule_name, is_valid_earner_slug, remove_native_earners_with_hooks, run_uninstall,
        windows_remove_firewall_via,
    },
    upgrade::{
        BACKUP_DIR_NAME, BACKUP_MANIFEST_FILE, BackupState, UpgradeContext, inspect_pre_300_backup,
        run_preflight,
    },
    vm_roles::{
        MACVM_DAEMON_LABEL, MacVmRole, VmGuardOnce, WINVM_MAX_LAB_INSTANCE, WINVM_PRODUCT_DATA_DIR,
        append_rotating_guard_log, check_macvm_root, parse_macvm_args, validate_guard_dir,
    },
};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

struct EmptyProcs;
impl ProcessTable for EmptyProcs {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
    fn probe(&self, _pid: u32) -> ProcProbe {
        ProcProbe::Gone
    }
    fn signal(&self, _pid: u32, _sig: StopSignal) -> Result<(), String> {
        Ok(())
    }
}

struct NoopRegistrar;
impl HelperRegistrar for NoopRegistrar {
    fn registered_exe(&self) -> Result<Option<String>, String> {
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

struct FixedTestClock;
impl Clock for FixedTestClock {
    fn now_rfc3339(&self) -> String {
        "2026-12-15T00:00:00Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        1_700_000_000_000
    }
    fn sleep(&self, _dur: Duration) {}
}

fn run_takeover_ctx(ctx: &UpgradeContext<'_>) -> Result<TakeoverOutcome, String> {
    let procs = EmptyProcs;
    let reg = NoopRegistrar;
    let clock = FixedTestClock;
    let mut tk = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::current(),
        ctx.app_dir,
        ctx.custom_data_dir,
        ctx.env,
        9001,
        None,
        ctx.current_exe,
        500,
        &procs,
        &reg,
        ctx.keychain,
        &clock,
    );
    tk.legacy_hostname = ctx.legacy_hostname;
    #[cfg(feature = "fault-injection")]
    {
        use cashpilot_desktop_runtime::takeover::TakeoverFault;
        use cashpilot_desktop_runtime::upgrade::FaultPoint;
        tk.fault = match ctx.fault {
            FaultPoint::None => TakeoverFault::None,
            FaultPoint::DuringSchemaStep => TakeoverFault::DuringSchemaStep,
            FaultPoint::DuringKeyRead => TakeoverFault::DuringKeyRead,
            FaultPoint::InsufficientDiskSpace => TakeoverFault::InsufficientDiskSpace,
            FaultPoint::AfterConfigWrite => TakeoverFault::AfterConfigWrite,
            FaultPoint::AfterDbCommit => TakeoverFault::AfterDbCommit,
            FaultPoint::AccountsDbAppearsBeforeOpen => TakeoverFault::AccountsDbAppearsBeforeOpen,
            FaultPoint::AccountsDbReplacedBeforeOpen => TakeoverFault::AccountsDbReplacedBeforeOpen,
            FaultPoint::AccountsDbReplacedAfterOpen => TakeoverFault::AccountsDbReplacedAfterOpen,
        };
    }
    run_takeover(&tk)
}

#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<(String, String), Secret>>>,
    locked: bool,
    unavailable: bool,
    always_present: bool,
    set_calls: Arc<Mutex<usize>>,
}

impl FakeKeychain {
    fn with_entry(self, service: &str, account: &str, value: &str) -> Self {
        self.entries.lock().unwrap().insert(
            (service.to_owned(), account.to_owned()),
            Secret::new(value.to_owned()),
        );
        self
    }

    fn count(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    fn set_count(&self) -> usize {
        *self.set_calls.lock().unwrap()
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        if self.unavailable {
            return Err(KeychainError::Unavailable(
                "D-Bus Secret Service unreachable".to_owned(),
            ));
        }
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .ok_or(KeychainError::NotFound)
    }

    fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
        *self.set_calls.lock().unwrap() += 1;
        if self.unavailable {
            return Err(KeychainError::Unavailable(
                "D-Bus Secret Service unreachable".to_owned(),
            ));
        }
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .insert((service.to_owned(), account.to_owned()), value.clone());
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
        if self.locked {
            return Err(KeychainError::LockedOrDenied(
                "keychain is locked".to_owned(),
            ));
        }
        self.entries
            .lock()
            .unwrap()
            .remove(&(service.to_owned(), account.to_owned()))
            .map(|_| ())
            .ok_or(KeychainError::NotFound)
    }

    fn is_always_present(&self) -> bool {
        self.always_present
    }
}

type InstalledReg = (String, Vec<String>);

#[derive(Clone, Default)]
struct FakeHelper {
    status: Arc<Mutex<HelperStatus>>,
    stopped: Arc<Mutex<bool>>,
    uninstalled: Arc<Mutex<bool>>,
    installed_args: Arc<Mutex<Option<InstalledReg>>>,
    stop_polls_remaining: Arc<Mutex<usize>>,
    stay_running_forever: bool,
    fail_on_self_stop: bool,
    stop_before_write_seen: Arc<Mutex<bool>>,
    app_dir_check: Option<PathBuf>,
}

impl FakeHelper {
    fn running_2x(label: &str, app_dir: PathBuf) -> Self {
        Self {
            status: Arc::new(Mutex::new(HelperStatus {
                installed: true,
                running: true,
                label: label.to_owned(),
            })),
            stopped: Arc::new(Mutex::new(false)),
            uninstalled: Arc::new(Mutex::new(false)),
            installed_args: Arc::new(Mutex::new(None)),
            stop_polls_remaining: Arc::new(Mutex::new(1)),
            stay_running_forever: false,
            fail_on_self_stop: false,
            stop_before_write_seen: Arc::new(Mutex::new(false)),
            app_dir_check: Some(app_dir),
        }
    }

    fn was_uninstalled(&self) -> bool {
        *self.uninstalled.lock().unwrap()
    }

    #[allow(dead_code)]
    fn installed_registration(&self) -> Option<(String, Vec<String>)> {
        self.installed_args.lock().unwrap().clone()
    }
}

impl HelperManager for FakeHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        let mut st = self.status.lock().unwrap();
        if *self.stopped.lock().unwrap() && !self.stay_running_forever {
            let mut rem = self.stop_polls_remaining.lock().unwrap();
            if *rem == 0 {
                st.running = false;
            } else {
                *rem -= 1;
            }
        }
        Ok(st.clone())
    }

    fn stop(&self) -> Result<(), String> {
        if self.fail_on_self_stop {
            return Err("FATAL: daemon attempted to stop its own OS service job".to_owned());
        }
        *self.stopped.lock().unwrap() = true;
        if let Some(ref dir) = self.app_dir_check
            && !dir.join("data").join(".client_id").exists()
        {
            *self.stop_before_write_seen.lock().unwrap() = true;
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<(), String> {
        *self.uninstalled.lock().unwrap() = true;
        let mut st = self.status.lock().unwrap();
        st.installed = false;
        st.running = false;
        Ok(())
    }

    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), String> {
        *self.installed_args.lock().unwrap() = Some((exec_path.to_owned(), args.to_vec()));
        let mut st = self.status.lock().unwrap();
        st.installed = true;
        st.running = true;
        Ok(())
    }
}

struct FakeUninstallHooks {
    events: Mutex<Vec<String>>,
    docker_unreachable: bool,
    secure_vm: Option<PathBuf>,
    home: PathBuf,
    live_identities: BTreeMap<i32, ProcessIdentity>,
    unreadable_pids: BTreeMap<i32, String>,
    firewall_not_found: bool,
}

impl FakeUninstallHooks {
    fn new(home: PathBuf, secure_vm: Option<PathBuf>, docker_unreachable: bool) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            docker_unreachable,
            secure_vm,
            home,
            live_identities: BTreeMap::new(),
            unreadable_pids: BTreeMap::new(),
            firewall_not_found: false,
        }
    }

    fn with_live_process(mut self, pid: i32, exe_path: &str, create_time_ms: i64) -> Self {
        self.live_identities.insert(
            pid,
            ProcessIdentity {
                exe_path: exe_path.to_owned(),
                create_time_ms,
            },
        );
        self
    }

    fn with_unreadable_process(mut self, pid: i32, reason: &str) -> Self {
        self.unreadable_pids.insert(pid, reason.to_owned());
        self
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl UninstallHooks for FakeUninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push("disarm_run_once".to_owned());
        Ok(())
    }

    fn remove_containers(&self) -> Result<Vec<String>, String> {
        self.events
            .lock()
            .unwrap()
            .push("remove_containers".to_owned());
        if self.docker_unreachable {
            return Err(format!(
                "Docker is unreachable; remove containers manually with: {MANUAL_DOCKER_REMOVE_CMD}"
            ));
        }
        Ok(vec!["cashpilot-honeygain".to_owned()])
    }

    fn process_identity(&self, pid: i32) -> ProcessProbe {
        if let Some(reason) = self.unreadable_pids.get(&pid) {
            return ProcessProbe::Unreadable {
                create_time_ms: None,
                reason: reason.clone(),
            };
        }
        match self.live_identities.get(&pid) {
            Some(id) => ProcessProbe::Alive(id.clone()),
            None => ProcessProbe::NotFound,
        }
    }

    fn process_alive(&self, pid: i32) -> bool {
        self.live_identities.contains_key(&pid)
    }

    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("stop_native:{slug}:{pid}"));
        Ok(())
    }

    fn remove_native_firewall(
        &self,
        slug: &str,
        bin_path: &str,
    ) -> Result<FirewallRemoval, String> {
        let rule = firewall_rule_name(slug, bin_path);
        self.events
            .lock()
            .unwrap()
            .push(format!("remove_firewall:{slug}:{rule}"));
        if self.firewall_not_found {
            Ok(FirewallRemoval::NotFound(rule))
        } else {
            Ok(FirewallRemoval::Removed(rule))
        }
    }

    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        self.events.lock().unwrap().push(format!(
            "remove_dir:{}",
            dir.file_name().unwrap().to_string_lossy()
        ));
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn secure_vm_dir(&self) -> Option<PathBuf> {
        self.secure_vm.clone()
    }

    fn user_home(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
}

fn test_fixture_value(label: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(label.as_bytes());
    format!(
        "fixture-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

fn fixture_earnapp_env() -> String {
    format!("EARNAPP_UUID={}", test_fixture_value("earnapp-444"))
}

fn fixture_pairing_worker() -> String {
    test_fixture_value("pairing-worker-464")
}

/// Build a realistic Go Desktop 2.3.0 fixture directory with:
/// - `config.json` (with dead `timezone` & `autoUpdate`, `mode = "follower"`, `pairingRevision`)
/// - `pairing.json` + `server-commands-firewall.json` (`{}`) + keychain `upstream-pairing`
/// - `helper-version` for v2.3.0
/// - `data/cashpilot-desktop.db` with AES-256-GCM encrypted `credentials.value`
/// - `native/state.json` in Go's REAL `{"entries": {slug: {..., "env": ["K=V"]}}}` shape
fn add_complete_pre300_backup(app_dir: &Path) {
    use sha2::{Digest, Sha256};
    let backup_dir = app_dir.join("backups").join(BACKUP_DIR_NAME);
    let mut files = BTreeMap::new();
    let db_src = app_dir.join("data").join(DATABASE_NAME);
    if db_src.exists() {
        fs::create_dir_all(backup_dir.join("data")).unwrap();
        let bytes = fs::read(&db_src).unwrap();
        fs::write(backup_dir.join("data").join(DATABASE_NAME), &bytes).unwrap();
        let hex: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        files.insert(format!("data/{DATABASE_NAME}"), hex);
    }
    let cfg_src = app_dir.join("config.json");
    if cfg_src.exists() {
        fs::create_dir_all(&backup_dir).unwrap();
        let bytes = fs::read(&cfg_src).unwrap();
        fs::write(backup_dir.join("config.json"), &bytes).unwrap();
        let hex: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        files.insert("config.json".to_owned(), hex);
    }
    let manifest = serde_json::json!({
        "version": 1,
        "name": BACKUP_DIR_NAME,
        "role": "desktop",
        "sqlite_files": files.keys().filter(|k| k.ends_with(DATABASE_NAME)).collect::<Vec<_>>(),
        "files": files,
    });
    fs::write(
        backup_dir.join(BACKUP_MANIFEST_FILE),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

fn build_go_230_fixture(app_dir: &Path) -> (MasterKey, FakeKeychain, String) {
    let master_key = MasterKey::generate().unwrap();
    let cred_plaintext = serde_json::json!({
        "EMAIL": "owner@example.com",
        "PASSWORD": test_fixture_value("cred-pw-364"),
    })
    .to_string();
    let cred_enc = encrypt_column_value(
        &master_key,
        EncryptedColumn::CredentialsValue,
        cred_plaintext.as_bytes(),
    )
    .unwrap();

    let data_dir = app_dir.join("data");
    let store = Store::open(&data_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at)
             VALUES ('honeygain', ?1, '2026-01-01T00:00:00Z')",
            [&cred_enc],
        )
        .unwrap();
    drop(store);

    let config_json = serde_json::json!({
        "firstRunComplete": true,
        "displayCurrency": "EUR",
        "runtimeProvider": "existing-docker",
        "autoUpdate": true,
        "hostnamePrefix": "studio-box",
        "collectIntervalMinutes": 30,
        "retentionDays": 400,
        "timezone": "Europe/Madrid",
        "fleetBindAddress": "127.0.0.1",
        "fleetPort": 8085,
        "metricsEnabled": true,
        "fleetServerEnabled": false,
        "upstreamUrl": "https://hub.example.com:8443",
        "mode": "follower",
        "pairingRevision": "rev-230-abc"
    });
    fs::write(
        app_dir.join("config.json"),
        serde_json::to_vec_pretty(&config_json).unwrap(),
    )
    .unwrap();

    let pairing = Pairing {
        revision: "rev-230-abc".to_owned(),
        server_url: "https://hub.example.com:8443".to_owned(),
        suspended: false,
        alternate: false,
        firewall_program: String::new(),
        remove_firewall: false,
    };
    fs::write(
        app_dir.join("pairing.json"),
        serde_json::to_vec_pretty(&pairing).unwrap(),
    )
    .unwrap();
    // 2.3 keeps server-commands-firewall.json as `{}` when re-pairing (Minor 3).
    fs::write(app_dir.join("server-commands-firewall.json"), "{}\n").unwrap();

    write_helper_record(
        app_dir,
        &HelperRecord {
            version: "2.3.0".to_owned(),
            exe: "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop"
                .to_owned(),
            pid: 4242,
            started: 1_700_000_000_000,
        },
    )
    .unwrap();

    // Real Go 2.3.0 native/state.json shape (M2): {"entries": {slug: {..., "env": ["K=V"]}}}
    fs::create_dir_all(app_dir.join("native").join("earnapp")).unwrap();
    let native_state = serde_json::json!({
        "entries": {
            "earnapp": {
                "slug": "earnapp",
                "pid": 9999,
                "binPath": "/tmp/native/earnapp/earnapp",
                "args": ["run"],
                "env": [fixture_earnapp_env()],
                "url": "https://example.com/earnapp.tar.gz",
                "sha256": "deadbeef",
                "archive": "tar.gz",
                "firewallBlock": ["10.0.0.0/8"],
                "exePath": "/tmp/native/earnapp/earnapp",
                "createTime": 1_700_000_000_000i64,
                "startedAt": "2026-01-01T00:00:00Z",
                "desired": "running"
            }
        }
    });
    fs::write(
        app_dir.join("native").join("state.json"),
        serde_json::to_vec_pretty(&native_state).unwrap(),
    )
    .unwrap();

    let pairing_cred = serde_json::to_string(&PairingCredential {
        revision: "rev-230-abc".to_owned(),
        worker: fixture_pairing_worker(),
        enrolment: String::new(),
    })
    .unwrap();

    let fleet_key_val = test_fixture_value("fleet-key-474");
    let keychain = FakeKeychain {
        always_present: true,
        ..Default::default()
    }
    .with_entry(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, &master_key.to_base64())
    .with_entry(KEYRING_SERVICE, ACCOUNT_FLEET_KEY, &fleet_key_val)
    .with_entry(KEYRING_SERVICE, ACCOUNT_PAIRING, &pairing_cred);

    (master_key, keychain, cred_plaintext)
}

fn test_ctx<'a>(
    app_dir: &'a Path,
    custom_data_dir: Option<&'a Path>,
    env: &'a BTreeMap<String, String>,
    keychain: &'a dyn KeychainBackend,
    helper: &'a dyn HelperManager,
) -> UpgradeContext<'a> {
    UpgradeContext {
        app_dir,
        custom_data_dir,
        env,
        keychain,
        helper,
        current_exe: "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop",
        current_version: "3.0.0",
        legacy_hostname: Some("my-macbook"),
        self_is_daemon: false,
        stop_timeout: Duration::from_millis(50),
        stop_poll_interval: Duration::from_millis(1),
        #[cfg(feature = "fault-injection")]
        fault: cashpilot_desktop_runtime::upgrade::FaultPoint::None,
    }
}

// =========================================================================
// Helper stop_and_wait (used by uninstall) + plist EnvironmentVariables preservation
// =========================================================================

#[test]
fn helper_stop_and_wait_times_out_when_helper_stays_running() {
    let tmp = TempDir::new().unwrap();
    let stuck_helper = FakeHelper {
        stay_running_forever: true,
        ..FakeHelper::running_2x("CashPilot\\Helper", tmp.path().to_path_buf())
    };
    let timeout_err = stop_and_wait(
        &stuck_helper,
        Duration::from_millis(10),
        Duration::from_millis(2),
    )
    .unwrap_err();
    assert!(timeout_err.contains("did not stop"), "{timeout_err}");
}

#[test]
fn plist_rewrite_preserves_existing_environment_variables() {
    let existing = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>cloud.cashpilot.desktop.helper</string>
	<key>EnvironmentVariables</key>
	<dict>
		<key>CASHPILOT_CUSTOM</key>
		<string>keep-me</string>
	</dict>
</dict>
</plist>
"#;
    let rendered = render_launch_agent_plist_preserving_env(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilotClub.app/Contents/MacOS/CashPilotClub",
        &["--daemon".to_owned()],
        "/tmp/out.log",
        "/tmp/err.log",
        Some(existing),
    );
    assert!(rendered.contains("<key>EnvironmentVariables</key>"));
    assert!(rendered.contains("<key>CASHPILOT_CUSTOM</key>"));
    assert!(rendered.contains("<string>keep-me</string>"));
}

// =========================================================================
// C2: No-mint rule — ONE dedicated test per ciphertext source (5 total)
// =========================================================================

fn assert_refuses_mint_for_db(tmp: &TempDir) {
    let empty_kc = FakeKeychain {
        always_present: false,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = test_ctx(tmp.path(), None, &env, &empty_kc, &helper);
    assert_eq!(run_preflight(&ctx).exit_code, 1);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert!(out.detail.contains("refusing to mint"), "{out:?}");
    assert_eq!(empty_kc.set_count(), 0);
    assert!(!tmp.path().join(".credential_key").exists());
}

#[test]
fn c2_no_mint_credentials_value() {
    let tmp = TempDir::new().unwrap();
    let mk = MasterKey::generate().unwrap();
    let cred_val = test_fixture_value("cred-575");
    let ct =
        encrypt_column_value(&mk, EncryptedColumn::CredentialsValue, cred_val.as_bytes()).unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO credentials (slug, value, updated_at) VALUES ('s', ?1, '2026-01-01')",
            [&ct],
        )
        .unwrap();
    drop(store);
    assert_refuses_mint_for_db(&tmp);
}

#[test]
fn c2_no_mint_fleet_devices_api_key_enc() {
    let tmp = TempDir::new().unwrap();
    let mk = MasterKey::generate().unwrap();
    let dev_val = test_fixture_value("device-592");
    let ct = encrypt_column_value(
        &mk,
        EncryptedColumn::FleetDevicesApiKeyEnc,
        dev_val.as_bytes(),
    )
    .unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO fleet_devices (name, kind, api_key_enc, created_at, updated_at)
             VALUES ('box', 'worker', ?1, '2026-01-01', '2026-01-01')",
            [&ct],
        )
        .unwrap();
    drop(store);
    assert_refuses_mint_for_db(&tmp);
}

#[test]
fn c2_no_mint_proxies_value() {
    let tmp = TempDir::new().unwrap();
    let mk = MasterKey::generate().unwrap();
    let proxy_val = format!("socks5://{}:{}@h", "u", test_fixture_value("proxy-610"));
    let ct =
        encrypt_column_value(&mk, EncryptedColumn::ProxiesValue, proxy_val.as_bytes()).unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO proxies (value, created_at, updated_at) VALUES (?1, '2026-01-01', '2026-01-01')",
            [&ct],
        )
        .unwrap();
    drop(store);
    assert_refuses_mint_for_db(&tmp);
}

#[test]
fn c2_no_mint_custom_services_value() {
    let tmp = TempDir::new().unwrap();
    let mk = MasterKey::generate().unwrap();
    let ct = encrypt_column_value(&mk, EncryptedColumn::CustomServicesValue, b"yaml").unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO custom_services (slug, value, created_at, updated_at)
             VALUES ('my-svc', ?1, '2026-01-01', '2026-01-01')",
            [&ct],
        )
        .unwrap();
    drop(store);
    assert_refuses_mint_for_db(&tmp);
}

#[test]
fn c2_no_mint_native_state_env_enc() {
    let tmp = TempDir::new().unwrap();
    let mk = MasterKey::generate().unwrap();
    let env_json =
        serde_json::json!([format!("SECRET={}", test_fixture_value("env-645"))]).to_string();
    let ct = mk.encrypt(env_json.as_bytes()).unwrap();
    fs::create_dir_all(tmp.path().join("native")).unwrap();
    let state = serde_json::json!({
        "entries": {
            "earnapp": {
                "slug": "earnapp",
                "pid": 0,
                "envEnc": ct,
                "desired": "stopped"
            }
        }
    });
    fs::write(
        tmp.path().join("native").join("state.json"),
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
    assert!(has_any_ciphertext(None, tmp.path()).unwrap());
    assert_refuses_mint_for_db(&tmp);
}

// =========================================================================
// M1: Fail-closed pre-3.0.0 backup (manifest present is NEVER overwritten)
// =========================================================================

#[test]
fn m1_existing_backup_manifest_is_never_overwritten_and_corrupt_refuses() {
    let tmp = TempDir::new().unwrap();
    let (_, keychain, _) = build_go_230_fixture(tmp.path());
    let helper = FakeHelper::default();
    let env = BTreeMap::new();

    // Create a corrupt pre-3.0.0 manifest (file hash mismatch)
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join("config.json"), b"original-backup-bytes").unwrap();
    let bad_manifest = desktop_manifest(BTreeMap::from([(
        "config.json".to_owned(),
        "0000badhash".to_owned(),
    )]));
    let bad_bytes = serde_json::to_vec_pretty(&bad_manifest).unwrap();
    fs::write(backup_dir.join(BACKUP_MANIFEST_FILE), &bad_bytes).unwrap();

    assert!(matches!(
        inspect_pre_300_backup(tmp.path()),
        BackupState::CorruptManifest(_)
    ));
    let ctx = test_ctx(tmp.path(), None, &env, &keychain, &helper);
    assert_eq!(run_preflight(&ctx).exit_code, 1);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert!(out.detail.contains("refusing to overwrite"), "{out:?}");
    // Verify the backup directory and manifest were NEVER deleted or overwritten!
    assert_eq!(
        fs::read(backup_dir.join("config.json")).unwrap(),
        b"original-backup-bytes"
    );
    assert_eq!(
        fs::read(backup_dir.join(BACKUP_MANIFEST_FILE)).unwrap(),
        bad_bytes
    );
}

// =========================================================================
// M3 & M8 & Row 28: Keychain OS seams, Unavailable refusal, go-keyring codecs
// =========================================================================

#[test]
fn row28_m3_m8_keychain_seams_and_unavailable_never_mints() {
    // 1. macOS /usr/bin/security call-path seam
    let key = MasterKey::generate().unwrap();
    let raw_b64 = key.to_base64();
    let encoded_macos = encode_go_keyring_macos(&raw_b64);
    assert_eq!(decode_go_keyring_macos(&encoded_macos).unwrap(), raw_b64);
    assert_eq!(
        decode_go_keyring_macos("go-keyring-encoded:68656c6c6f").unwrap(),
        "hello"
    );

    let got_mac = macos_security_get_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |args| {
        assert_eq!(
            args,
            [
                "find-generic-password",
                "-s",
                "CashPilot Desktop",
                "-wa",
                "credential-master-key"
            ]
        );
        Ok((true, encoded_macos.clone(), String::new()))
    })
    .unwrap();
    assert_eq!(got_mac.expose(), raw_b64);

    let err_mac_nf = macos_security_get_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |_| {
        Ok((
            false,
            String::new(),
            "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.".to_owned(),
        ))
    })
    .unwrap_err();
    assert_eq!(err_mac_nf, KeychainError::NotFound);

    // 2. Windows CredReadW call-path seam
    assert_eq!(
        windows_target_name(KEYRING_SERVICE, ACCOUNT_MASTER_KEY),
        "CashPilot Desktop:credential-master-key"
    );
    let got_win = windows_cred_read_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |target| {
        assert_eq!(target, "CashPilot Desktop:credential-master-key");
        Ok(raw_b64.as_bytes().to_vec())
    })
    .unwrap();
    assert_eq!(got_win.expose(), raw_b64);
    assert_eq!(
        windows_cred_read_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |_| Err(1168)).unwrap_err(),
        KeychainError::NotFound
    );

    // 3. Linux Secret Service D-Bus call-path seam
    assert_eq!(
        linux_secret_label(KEYRING_SERVICE, ACCOUNT_MASTER_KEY),
        "Password for 'credential-master-key' on 'CashPilot Desktop'"
    );
    let got_linux = linux_secret_service_get_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |attrs| {
        assert_eq!(
            attrs,
            [
                ("service", "CashPilot Desktop"),
                ("username", "credential-master-key")
            ]
        );
        Ok(Some(raw_b64.as_bytes().to_vec()))
    })
    .unwrap();
    assert_eq!(got_linux.expose(), raw_b64);

    let err_linux_dbus = linux_secret_service_get_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |_| {
        Err(KeychainError::Unavailable(
            "D-Bus connection refused".to_owned(),
        ))
    })
    .unwrap_err();
    assert!(matches!(err_linux_dbus, KeychainError::Unavailable(_)));

    // 4. M3: Headless Linux (Unavailable, no ciphertext) mints into 0600 .credential_key
    //    (matching Go config.go:587-590, 615-619 so dbus-run-session CI passes),
    //    while Unavailable WITH ciphertext ALWAYS refuses, and always-present OS (macOS/Windows) refuses!
    let tmp_headless = TempDir::new().unwrap();
    let linux_unavail_kc = FakeKeychain {
        unavailable: true,
        always_present: false,
        ..Default::default()
    };
    let minted_headless =
        resolve_master_key(&linux_unavail_kc, tmp_headless.path(), false, true).unwrap();
    assert_eq!(minted_headless.origin, KeyOrigin::Minted);
    assert!(tmp_headless.path().join(".credential_key").is_file());
    assert_eq!(
        *linux_unavail_kc.set_calls.lock().unwrap(),
        0,
        "an unavailable keychain is never written: the key goes to the fallback file only"
    );

    // Linux Unavailable WITH ciphertext -> REFUSE, never mint
    let tmp_linux_ct = TempDir::new().unwrap();
    let err_ct =
        resolve_master_key(&linux_unavail_kc, tmp_linux_ct.path(), true, true).unwrap_err();
    assert!(matches!(err_ct, MasterKeyError::RefusedNoMint { .. }));
    assert!(!tmp_linux_ct.path().join(".credential_key").exists());

    // macOS/Windows (always_present: true) Unavailable -> REFUSE even without ciphertext
    let tmp = TempDir::new().unwrap();
    let mac_unavail_kc = FakeKeychain {
        unavailable: true,
        always_present: true,
        ..Default::default()
    };
    let err = resolve_master_key(&mac_unavail_kc, tmp.path(), false, true).unwrap_err();
    assert!(matches!(err, MasterKeyError::KeychainLocked(_)));
    assert_eq!(mac_unavail_kc.set_count(), 0);
    assert!(!tmp.path().join(".credential_key").exists());

    // 5. Non-regular .credential_key (directory) is refused via read_key_file
    let bad_dir = TempDir::new().unwrap();
    fs::create_dir(bad_dir.path().join(".credential_key")).unwrap();
    let empty_kc = FakeKeychain {
        always_present: false,
        ..Default::default()
    };
    let err_nonreg = resolve_master_key(&empty_kc, bad_dir.path(), false, true).unwrap_err();
    assert!(
        matches!(err_nonreg, MasterKeyError::MalformedKey(ref m) if m.contains("not a regular file")),
        "{err_nonreg}"
    );

    // 6. Fresh install (no ciphertext) + NotFound -> mints 32-byte key
    let fresh_kc = FakeKeychain {
        always_present: true,
        ..Default::default()
    };
    let resolved = resolve_master_key(&fresh_kc, tmp.path(), false, true).unwrap();
    assert_eq!(resolved.origin, KeyOrigin::Minted);
    assert_eq!(fresh_kc.set_count(), 1);
}

// =========================================================================
// M4: Real OS hostname & 2.x DB without config.json
// =========================================================================

#[test]
fn m4_device_hostname_and_db_without_config_json() {
    let host = device_hostname();
    assert!(!host.trim().is_empty());

    // A 2.x DB with NO config.json must still record legacy_hostname with merged = false
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path().join("data")).unwrap();
    drop(store);
    add_complete_pre300_backup(tmp.path());
    let kc = FakeKeychain {
        always_present: true,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = test_ctx(tmp.path(), None, &env, &kc, &helper);
    let outcome = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(outcome.state, TakeoverState::Done, "{outcome:?}");
    let client_id = ClientIdentity::validate_existing(tmp.path())
        .unwrap()
        .expect("client_id persisted");
    assert!(
        !client_id.merged,
        "2.x DB without config.json must still keep legacy_hostname unmerged"
    );
    assert_eq!(client_id.legacy_hostname.as_deref(), Some("my-macbook"));
}

// =========================================================================
// Matrix row 24: Desktop 2.3.0 -> 3.0 window takeover + re-register helper
// =========================================================================

#[test]
fn row24_daemon_takeover_from_go_230_migrates_data_preserving_keychain_and_credentials() {
    use cashpilot_desktop_runtime::takeover::{HelperRegistrar, RegistrationStatus, RewriteResult};
    use std::sync::Mutex;

    struct LegacyRegistrar {
        exe: Mutex<Option<String>>,
        args: Mutex<Vec<String>>,
        /// The registration's own `CASHPILOT_DESKTOP_DATA_DIR`.
        env_data_dir: Option<String>,
    }
    impl HelperRegistrar for LegacyRegistrar {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(self.exe.lock().unwrap().clone())
        }
        fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
            Ok(*self.args.lock().unwrap() == args)
        }
        fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
            Ok(self.env_data_dir.clone())
        }
        fn rewrite_in_place(
            &self,
            exec_path: &str,
            args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            *self.exe.lock().unwrap() = Some(exec_path.to_owned());
            *self.args.lock().unwrap() = args.to_vec();
            Ok(RewriteResult::Rewritten)
        }
    }

    let tmp = TempDir::new().unwrap();
    let (master_key, keychain, expected_cred) = build_go_230_fixture(tmp.path());
    add_complete_pre300_backup(tmp.path());
    let mut env = BTreeMap::new();
    env.insert(
        cashpilot_desktop_runtime::paths::DATA_DIR_ENV.to_owned(),
        tmp.path().display().to_string(),
    );
    let procs = EmptyProcs;
    let reg = LegacyRegistrar {
        exe: Mutex::new(Some("/old/2.3/cashpilot-desktop".to_owned())),
        args: Mutex::new(vec!["--daemon".to_owned()]),
        // The 2.3 registration started its helper with the folder in its environment.
        env_data_dir: Some(tmp.path().display().to_string()),
    };
    let clock = FixedTestClock;
    let tk = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::current(),
        tmp.path(),
        Some(tmp.path()),
        &env,
        9001,
        None,
        "/opt/cashpilot/cashpilot-desktop",
        500,
        &procs,
        &reg,
        &keychain,
        &clock,
    );
    let outcome = run_takeover(&tk).unwrap();
    assert_eq!(outcome.state, TakeoverState::Done, "{outcome:?}");
    assert!(outcome.migrated);
    assert_eq!(outcome.registration, RegistrationStatus::Rewritten);
    assert_eq!(
        reg.exe.lock().unwrap().as_deref(),
        Some("/opt/cashpilot/cashpilot-desktop")
    );
    assert_eq!(
        *reg.args.lock().unwrap(),
        vec![
            "--daemon".to_owned(),
            "--data-dir".to_owned(),
            tmp.path().display().to_string(),
        ]
    );

    // Credentials decrypt with the unchanged keychain master key
    assert_eq!(keychain.set_count(), 0);
    let store = Store::open_with_accounts(tmp.path().join("data")).unwrap();
    let enc: String = store
        .connection()
        .query_row(
            "SELECT value FROM credentials WHERE slug='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        String::from_utf8(master_key.decrypt(&enc).unwrap()).unwrap(),
        expected_cred
    );

    // M2: native/state.json stays plaintext in Go's exact {"entries": {...}} format (no envEnc)
    let reg = load_native_registry(tmp.path()).unwrap().unwrap();
    let earnapp = &reg.entries["earnapp"];
    assert!(earnapp.env_enc.is_none());
    assert_eq!(
        read_native_entry_env(earnapp, &master_key).unwrap(),
        vec![fixture_earnapp_env()]
    );

    // Pairing kept (and server-commands-firewall.json `{}` was NOT treated as 1.x!)
    let (pairing, cred) = read_pairing(tmp.path(), &keychain).unwrap().unwrap();
    assert_eq!(pairing.revision, "rev-230-abc");
    assert_eq!(cred.unwrap().worker, fixture_pairing_worker());

    // Dead settings dropped on save
    let cfg_text = fs::read_to_string(tmp.path().join("config.json")).unwrap();
    assert!(!cfg_text.contains("\"timezone\""));
    assert!(!cfg_text.contains("\"autoUpdate\""));
}

// =========================================================================
// Matrix row 25: Desktop main (968759f1, account tables) -> 3.0
// =========================================================================

#[test]
fn row25_upgrade_from_desktop_main_with_account_tables() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let store = Store::open_with_accounts(&data_dir).unwrap();
    assert!(store.has_accounts());
    store
        .connection()
        .execute(
            "INSERT INTO earnings_accounts (platform, lookup, account_id)
             VALUES ('honeygain', X'deadbeef', 'acct-1')",
            [],
        )
        .unwrap();
    drop(store);
    add_complete_pre300_backup(tmp.path());

    let keychain = FakeKeychain {
        always_present: true,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = test_ctx(tmp.path(), None, &env, &keychain, &helper);

    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    let reopened = Store::open_with_accounts(&data_dir).unwrap();
    let acct_id: String = reopened
        .connection()
        .query_row(
            "SELECT account_id FROM earnings_accounts WHERE platform='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(acct_id, "acct-1");
}

// =========================================================================
// Matrix row 18 & M8: Interrupted upgrade (schema tx rollback, key read, disk)
// =========================================================================

#[cfg(feature = "fault-injection")]
#[test]
fn row18_m8_interrupted_schema_tx_key_read_and_full_disk() {
    use cashpilot_desktop_runtime::upgrade::FaultPoint;
    let helper = FakeHelper::default();
    let env = BTreeMap::new();

    // (a) Full disk at preflight refuses before writing anything
    let tmp_disk = TempDir::new().unwrap();
    let (_, kc_disk, _) = build_go_230_fixture(tmp_disk.path());
    let mut ctx_disk = test_ctx(tmp_disk.path(), None, &env, &kc_disk, &helper);
    ctx_disk.fault = FaultPoint::InsufficientDiskSpace;
    let out_disk = run_takeover_ctx(&ctx_disk).unwrap();
    assert_eq!(out_disk.state, TakeoverState::Refused);
    assert!(
        out_disk.detail.contains("insufficient free disk space"),
        "{out_disk:?}"
    );
    assert!(!tmp_disk.path().join("data").join(".client_id").exists());

    // (b) Fault INSIDE the real schema migration transaction rolls back the new schema atomically
    let tmp_schema = TempDir::new().unwrap();
    let (_, kc_schema, _) = build_go_230_fixture(tmp_schema.path());
    add_complete_pre300_backup(tmp_schema.path());
    let mut ctx_schema = test_ctx(tmp_schema.path(), None, &env, &kc_schema, &helper);
    ctx_schema.fault = FaultPoint::DuringSchemaStep;
    let out_schema = run_takeover_ctx(&ctx_schema).unwrap();
    assert_eq!(out_schema.state, TakeoverState::Refused);
    assert!(
        out_schema.detail.contains("schema step rolled back"),
        "{out_schema:?}"
    );

    // Verify SQLite rolled back the real schema upgrade (earnings_accounts table NOT committed)!
    let db =
        rusqlite::Connection::open(tmp_schema.path().join("data").join(DATABASE_NAME)).unwrap();
    let has_accounts_before: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='earnings_accounts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        has_accounts_before, 0,
        "schema migration transaction must roll back earnings_accounts table on fault"
    );
    drop(db);

    // Retry without fault installs the new schema cleanly
    ctx_schema.fault = FaultPoint::None;
    let out_retry = run_takeover_ctx(&ctx_schema).unwrap();
    assert_eq!(out_retry.state, TakeoverState::Done, "{out_retry:?}");
    let db =
        rusqlite::Connection::open(tmp_schema.path().join("data").join(DATABASE_NAME)).unwrap();
    let has_accounts_after: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='earnings_accounts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        has_accounts_after, 1,
        "retry without fault must install earnings_accounts schema"
    );
    drop(db);
    assert_eq!(run_preflight(&ctx_schema).exit_code, 0);

    // (c) Fault during key read refuses without minting; next run succeeds
    let tmp_key = TempDir::new().unwrap();
    let (_, kc_key, _) = build_go_230_fixture(tmp_key.path());
    add_complete_pre300_backup(tmp_key.path());
    let mut ctx_key = test_ctx(tmp_key.path(), None, &env, &kc_key, &helper);
    ctx_key.fault = FaultPoint::DuringKeyRead;
    let out_key = run_takeover_ctx(&ctx_key).unwrap();
    assert_eq!(out_key.state, TakeoverState::Refused);
    assert!(out_key.detail.contains("key reading"), "{out_key:?}");
    assert_eq!(kc_key.set_count(), 0);
    ctx_key.fault = FaultPoint::None;
    let out_key_ok = run_takeover_ctx(&ctx_key).unwrap();
    assert_eq!(out_key_ok.state, TakeoverState::Done, "{out_key_ok:?}");
}

// =========================================================================
// Matrix row 19: Retry 3 times, then --check
// =========================================================================

#[test]
fn row19_three_runs_are_byte_identical_then_check_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let (_, keychain, _) = build_go_230_fixture(tmp.path());
    add_complete_pre300_backup(tmp.path());
    let helper = FakeHelper::default();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

    let ctx = test_ctx(tmp.path(), None, &env, &keychain, &helper);
    let run1 = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(run1.state, TakeoverState::Done, "{run1:?}");
    assert!(run1.migrated);

    let snap = |rel: &str| fs::read(tmp.path().join(rel)).unwrap();
    let config1 = snap("config.json");
    let client_id1 = snap("data/.client_id");

    for _ in 0..2 {
        let retry = run_takeover_ctx(&ctx).unwrap();
        assert_eq!(retry.state, TakeoverState::Done);
        assert!(!retry.migrated, "fast-path retry must be a no-op");
        assert_eq!(snap("config.json"), config1);
        assert_eq!(snap("data/.client_id"), client_id1);
    }

    // F6: Also invalidate data/takeover.json so run_migration_locked itself runs twice
    // and proves the migration routine is idempotent, not only the Done fast path.
    for _ in 0..2 {
        cashpilot_desktop_runtime::takeover::invalidate_takeover_marker(tmp.path()).unwrap();
        let re_migrated = run_takeover_ctx(&ctx).unwrap();
        assert_eq!(re_migrated.state, TakeoverState::Done, "{re_migrated:?}");
        assert!(
            re_migrated.migrated,
            "invalidated marker must exercise run_migration_locked directly"
        );
        assert_eq!(snap("config.json"), config1);
        assert_eq!(snap("data/.client_id"), client_id1);
    }

    let check = run_preflight(&ctx);
    assert_eq!(check.exit_code, 0);
}

// =========================================================================
// Matrix row 26: Custom data folder & Windows paths with spaces
// =========================================================================

#[test]
fn row26_app_folder_precedence_and_windows_paths_with_spaces() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), "/Users/alice".to_owned());
    env.insert(
        "APPDATA".to_owned(),
        r"C:\Users\Alice Smith\AppData\Roaming".to_owned(),
    );
    env.insert("XDG_DATA_HOME".to_owned(), "/home/alice/.xdg".to_owned());

    assert_eq!(
        resolve_app_dir_for(TargetOs::MacOs, None, &env).unwrap(),
        PathBuf::from("/Users/alice/Library/Application Support/com.cashpilot.desktop")
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Windows, None, &env).unwrap(),
        PathBuf::from(r"C:\Users\Alice Smith\AppData\Roaming\CashPilot Desktop")
    );
    assert_eq!(
        resolve_app_dir_for(TargetOs::Linux, None, &env).unwrap(),
        PathBuf::from("/home/alice/.xdg/cashpilot-desktop")
    );

    let cli_dir = Path::new(r"C:\Users\Jane Doe\My CashPilot Data");
    assert_eq!(
        resolve_app_dir_for(TargetOs::Windows, Some(cli_dir), &env).unwrap(),
        PathBuf::from(r"C:\Users\Jane Doe\My CashPilot Data")
    );

    let args = helper_args(Some(cli_dir));
    assert_eq!(
        quote_windows_arg(r"C:\Users\Jane Doe\My CashPilot Data"),
        r#""C:\Users\Jane Doe\My CashPilot Data""#
    );
    let win_xml = render_windows_task_xml(
        r"C:\Program Files\CashPilot\CashPilot Desktop.exe",
        &args,
        r"PC\Jane Doe",
        "Helper",
    );
    assert!(win_xml.contains(
        r#"<Arguments>--daemon --data-dir &quot;C:\Users\Jane Doe\My CashPilot Data&quot;</Arguments>"#
    ));
    assert_eq!(&utf16le_with_bom(&win_xml)[..2], &[0xFF, 0xFE]);

    let plist = render_launch_agent_plist(
        "cloud.cashpilot.desktop.helper",
        "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop",
        &args,
        "/tmp/out.log",
        "/tmp/err.log",
    );
    assert!(plist.contains("<string>--data-dir</string>"));
    let unit = render_systemd_user_unit("/opt/CashPilot/cashpilot-desktop", &args, "Helper");
    assert!(unit.contains("--data-dir"));
}

// =========================================================================
// Matrix row 27 & Minor 3: Desktop 1.x refusal (server-commands-firewall.json allowed)
// =========================================================================

#[test]
fn row27_desktop_1x_is_refused_and_23_firewall_json_is_allowed() {
    let tmp1 = TempDir::new().unwrap();
    let value = test_fixture_value("legacy-1x-1132");
    let cfg = DesktopConfig {
        raw_fleet_api_key: value,
        ..Default::default()
    };
    assert!(
        detect_desktop_1x(tmp1.path(), &cfg)
            .unwrap()
            .contains("2.3.0")
    );

    let tmp2 = TempDir::new().unwrap();
    fs::write(
        tmp2.path().join(".upstream_enrolment_key"),
        test_fixture_value("enrol-1142"),
    )
    .unwrap();
    assert!(
        detect_desktop_1x(tmp2.path(), &DesktopConfig::default())
            .unwrap()
            .contains("2.3.0")
    );

    // Minor 3: server-commands-firewall.json `{}` from 2.3 re-pairing is NOT 1.x!
    let tmp_ok = TempDir::new().unwrap();
    fs::write(tmp_ok.path().join("server-commands-firewall.json"), "{}").unwrap();
    assert!(detect_desktop_1x(tmp_ok.path(), &DesktopConfig::default()).is_none());
}

// =========================================================================
// Matrix row 29 & M5: Exact Go Secure VM identifiers & never create folder
// =========================================================================

#[test]
fn row29_m5_exact_go_secure_vm_identifiers_and_never_create_dir() {
    assert_eq!(MACVM_DAEMON_LABEL, "org.cashpilot.securevm");
    assert_eq!(WINVM_PRODUCT_DATA_DIR, r"C:\ProgramData\CashPilot");
    assert_eq!(WINVM_MAX_LAB_INSTANCE, 9);

    assert!(check_macvm_root(false).is_err());
    assert!(check_macvm_root(true).is_ok());
    assert_eq!(
        parse_macvm_args("daemon", &[], "3.0.0").unwrap(),
        MacVmRole::Daemon
    );

    assert_eq!(
        validate_guard_dir(r"C:\ProgramData\CashPilot").unwrap(),
        r"C:\ProgramData\CashPilot"
    );
    assert!(validate_guard_dir(r"C:\ProgramData\CashPilot\lab\cpd-svm-9").is_ok());
    assert!(validate_guard_dir(r"C:\ProgramData\CashPilot\lab\cpd-svm-10").is_err());
    assert!(validate_guard_dir(r"C:\ProgramData\CashPilot\SecureVM").is_err());
    assert_eq!(VmGuardOnce::parse(Some("boot")).unwrap(), VmGuardOnce::Boot);
    assert!(VmGuardOnce::parse(Some("bad")).is_err());

    // M5: append_rotating_guard_log NEVER creates a missing folder
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("must-not-be-created");
    assert!(append_rotating_guard_log(&missing, "line", 100).is_err());
    assert!(!missing.exists());

    // Works when folder already exists
    fs::create_dir(&missing).unwrap();
    append_rotating_guard_log(&missing, "line-1-xxxxxxxxxx", 20).unwrap();
    append_rotating_guard_log(&missing, "line-2-yyyyyyyyyy", 20).unwrap();
    assert!(missing.join("guard.log").exists());
    assert!(missing.join("guard.log.1").exists());
}

// =========================================================================
// Matrix row 30: Rollback 3.0 -> 2.3.0 -> 3.0 (with real Go native/state.json)
// =========================================================================

#[test]
fn row30_rollback_to_230_and_reupgrade_to_30() {
    let tmp = TempDir::new().unwrap();
    let (master_key, keychain, expected_cred) = build_go_230_fixture(tmp.path());
    let helper = FakeHelper::default();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "1".to_owned());
    env.insert(ENV_EARNER_SECRETS.to_owned(), "file".to_owned());
    env.insert(ENV_PIDS_LIMIT.to_owned(), "256".to_owned());
    env.insert(
        ENV_TUNNEL_IMAGE.to_owned(),
        "ghcr.io/example/tunnel:1".to_owned(),
    );
    env.insert(ENV_EARNFM_KEY.to_owned(), test_fixture_value("earnfm-1215"));
    env.insert(
        ENV_REPOCKET_KEY.to_owned(),
        test_fixture_value("repocket-1219"),
    );

    let ctx = test_ctx(tmp.path(), None, &env, &keychain, &helper);
    add_complete_pre300_backup(tmp.path());
    let assert_all_six_carried = |cfg: &cashpilot_desktop_runtime::config::DesktopConfig| {
        assert_eq!(cfg.proxied_only, Some(true));
        assert_eq!(cfg.earner_secrets.as_deref(), Some("file"));
        assert_eq!(cfg.pids_limit, Some(256));
        assert_eq!(
            cfg.tunnel_image.as_deref(),
            Some("ghcr.io/example/tunnel:1")
        );
        assert_eq!(
            cfg.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some(test_fixture_value("earnfm-1215").as_str())
        );
        assert_eq!(
            cfg.collector_keys.repocket_firebase_key.as_deref(),
            Some(test_fixture_value("repocket-1219").as_str())
        );
    };
    let out1 = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out1.state, TakeoverState::Done, "{out1:?}");
    let (cfg1, _) = load_config(tmp.path()).unwrap();
    assert_all_six_carried(&cfg1);
    let uuid_before = ClientIdentity::validate_existing(tmp.path())
        .unwrap()
        .unwrap()
        .id;

    // 2.3.0 rollback: DB user_version == 0, credentials decrypt, native/state.json still readable by 2.3.0
    let db = rusqlite::Connection::open(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
    let uv: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(uv, 0);
    let enc: String = db
        .query_row(
            "SELECT value FROM credentials WHERE slug='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        String::from_utf8(master_key.decrypt(&enc).unwrap()).unwrap(),
        expected_cred
    );
    drop(db);

    let reg = load_native_registry(tmp.path()).unwrap().unwrap();
    assert_eq!(reg.entries["earnapp"].env, vec![fixture_earnapp_env()]);

    // 2.3.0 rewrites config.json dropping the 6 new 3.0 fields
    let rolled_back_cfg = serde_json::json!({
        "firstRunComplete": true,
        "displayCurrency": "EUR",
        "runtimeProvider": "existing-docker",
        "hostnamePrefix": "studio-box",
        "collectIntervalMinutes": 30,
        "retentionDays": 400,
        "fleetBindAddress": "127.0.0.1",
        "fleetPort": 8085,
        "upstreamUrl": "https://hub.example.com:8443",
        "mode": "follower",
        "pairingRevision": "rev-230-abc"
    });
    fs::write(
        tmp.path().join("config.json"),
        serde_json::to_vec_pretty(&rolled_back_cfg).unwrap(),
    )
    .unwrap();

    // Re-upgrade to 3.0 re-carries the 6 env vars cleanly (no marker!) and keeps UUID
    let out2 = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out2.state, TakeoverState::Done, "{out2:?}");
    assert!(out2.migrated);
    let uuid_after = ClientIdentity::validate_existing(tmp.path())
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(uuid_after, uuid_before);
    let (cfg2, _) = load_config(tmp.path()).unwrap();
    assert_all_six_carried(&cfg2);
}

// =========================================================================
// Matrix row 31, M6, Minor 1 & 2: Uninstall ordering, Docker error, path safety
// =========================================================================

#[test]
fn row31_m6_uninstall_stops_native_first_reports_docker_error_and_checks_path_before_keychain() {
    let tmp = TempDir::new().unwrap();
    let custom_dir = tmp.path().join("Custom CashPilot Data");
    let vm_dir = tmp.path().join("SecureVM");
    fs::create_dir_all(&custom_dir).unwrap();
    fs::create_dir_all(&vm_dir).unwrap();
    let (_, keychain, _) = build_go_230_fixture(&custom_dir);

    // 1. Unsafe folder (no marker file) refuses BEFORE deleting keychain secrets (Minor 1 & 2)
    let unmarked = tmp.path().join("RandomUserFolder");
    fs::create_dir_all(&unmarked).unwrap();
    let helper0 = FakeHelper::default();
    let hooks0 = FakeUninstallHooks::new(tmp.path().join("home"), None, false);
    let rep_unsafe = run_uninstall(
        &unmarked,
        &UninstallOptions {
            remove_earners: false,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: false,
            remove_account_helper: false,
        },
        &helper0,
        &keychain,
        &hooks0,
    );
    assert_eq!(rep_unsafe.exit_code, 1);
    assert_eq!(
        keychain.count(),
        3,
        "keychain secrets MUST NOT be deleted when safe_data_dir_for_delete fails"
    );
    assert!(unmarked.exists());

    // Path traversal `..` is rejected (Minor 2)
    assert!(safe_data_dir(Path::new("/tmp/foo/../bar"), None).is_err());
    assert!(safe_data_dir(Path::new(r"C:\Users\..\Windows"), None).is_err());
    assert!(safe_data_dir_for_delete(&unmarked, None).is_err());

    // 2. Unreachable Docker reports an error with the manual command (M6)
    let hooks_nodocker =
        FakeUninstallHooks::new(tmp.path().join("home"), Some(vm_dir.clone()), true);
    let rep_nodocker = run_uninstall(
        &custom_dir,
        &UninstallOptions {
            remove_earners: true,
            delete_data: false,
            delete_shared_keychain: false,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper0,
        &keychain,
        &hooks_nodocker,
    );
    assert_eq!(rep_nodocker.exit_code, 1);
    assert!(
        rep_nodocker
            .failures
            .iter()
            .any(|f| f.contains(MANUAL_DOCKER_REMOVE_CMD))
    );

    // 3. Full uninstall with native earners: verifies entryIsOurs, stops process -> removes Go-named firewall rule -> deletes folder (M6)
    let custom2 = tmp.path().join("Custom CashPilot Data 2");
    fs::create_dir_all(&custom2).unwrap();
    let (_, kc2, _) = build_go_230_fixture(&custom2);
    // Item 5: seed securevm-guest-passwords and verify uninstall preserves it for the kept Secure VM
    let svm_pw_json = serde_json::json!({
        "admin": test_fixture_value("svm-a-1350"),
        "earner": test_fixture_value("svm-e-1350"),
    })
    .to_string();
    let kc2 = kc2.with_entry(KEYRING_SERVICE, ACCOUNT_SECUREVM_PASSWORDS, &svm_pw_json);
    let helper2 = FakeHelper::running_2x("CashPilot\\Helper", custom2.clone());
    let hooks2 = FakeUninstallHooks::new(tmp.path().join("home"), Some(vm_dir.clone()), false)
        .with_live_process(9999, "/tmp/native/earnapp/earnapp", 1_700_000_000_000);
    let rep2 = run_uninstall(
        &custom2,
        &UninstallOptions {
            remove_earners: true,
            delete_data: true,
            delete_shared_keychain: true,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper2,
        &kc2,
        &hooks2,
    );
    assert_eq!(rep2.exit_code, 0);
    assert!(helper2.was_uninstalled());
    assert!(!custom2.exists());
    assert_eq!(
        kc2.count(),
        1,
        "only securevm-guest-passwords should remain in keychain"
    );
    assert!(
        kc2.get(KEYRING_SERVICE, ACCOUNT_SECUREVM_PASSWORDS).is_ok(),
        "uninstall must NOT delete securevm-guest-passwords"
    );
    assert!(vm_dir.exists());

    let expected_rule = firewall_rule_name("earnapp", "/tmp/native/earnapp/earnapp");
    assert!(expected_rule.starts_with("CashPilot: block earnapp from private networks ("));
    assert_eq!(
        firewall_rule_name(
            "mysterium",
            r"C:\Users\ana\AppData\Roaming\CashPilot\native\mysterium\myst.exe"
        ),
        firewall_rule_name(
            "mysterium",
            r"c:\users\ANA\AppData\Roaming\CashPilot\native\mysterium\myst.exe"
        )
    );

    let evs = hooks2.events();
    let stop_idx = evs
        .iter()
        .position(|e| e == "stop_native:earnapp:9999")
        .unwrap();
    let fw_idx = evs
        .iter()
        .position(|e| e == &format!("remove_firewall:earnapp:{expected_rule}"))
        .unwrap();
    let del_idx = evs.iter().position(|e| e == "remove_dir:earnapp").unwrap();
    assert!(stop_idx < fw_idx && fw_idx < del_idx, "events: {evs:?}");

    // 4. Recycled PID (mismatched exe/createTime) is NEVER signalled, and missing firewall rule is reported (M6)
    let custom3 = tmp.path().join("Custom CashPilot Data 3");
    fs::create_dir_all(&custom3).unwrap();
    let (_, kc3, _) = build_go_230_fixture(&custom3);
    let mut hooks3 = FakeUninstallHooks::new(tmp.path().join("home"), None, false)
        .with_live_process(9999, "/usr/bin/unrelated-stranger", 1_999_999_999_999);
    hooks3.firewall_not_found = true;
    let rep3 = run_uninstall(
        &custom3,
        &UninstallOptions {
            remove_earners: true,
            delete_data: false,
            delete_shared_keychain: false,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper0,
        &kc3,
        &hooks3,
    );
    assert_eq!(rep3.exit_code, 0);
    assert!(
        !hooks3
            .events()
            .iter()
            .any(|e| e.starts_with("stop_native:")),
        "recycled PID must NEVER be signalled"
    );
    assert!(
        rep3.lines
            .iter()
            .any(|l| l.contains("no rules matched") && l.contains(&expected_rule)),
        "missing firewall rule must be reported in output: {:?}",
        rep3.lines
    );
}

// =========================================================================
// Matrix row 32: Persisted UUID client_id & new_client_id merge
// =========================================================================

#[test]
fn row32_uuid_client_id_retries_on_lost_merge_heartbeat() {
    let tmp = TempDir::new().unwrap();
    let mut id = ClientIdentity::load_or_init(tmp.path(), Some("old-macbook")).unwrap();
    assert!(!id.merged);

    let hb1 = id.heartbeat_identity();
    assert_eq!(hb1.client_id, "old-macbook");
    let wire_id = id.id.replace('-', "");
    assert_eq!(hb1.new_client_id.as_deref(), Some(wire_id.as_str()));

    let id_reloaded = ClientIdentity::load_or_init(tmp.path(), Some("ignored-host")).unwrap();
    assert_eq!(id_reloaded.heartbeat_identity(), hb1);

    id.confirm_merge(tmp.path()).unwrap();
    let hb2 = id.heartbeat_identity();
    assert_eq!(hb2.client_id, wire_id);
    assert_eq!(hb2.new_client_id, None);
}

// =========================================================================
// D11 (/metrics behind fleet key) & Redaction & Plain Settings labels
// =========================================================================

#[test]
fn d11_metrics_requires_fleet_key_and_secrets_never_print() {
    let fleet_val = test_fixture_value("fleet-1467");
    let bearer = format!("Bearer {fleet_val}");
    let fleet_key = Secret::new(fleet_val.clone());
    assert_eq!(
        authorize_metrics(false, Some(&fleet_key), Some(bearer.as_str()), None),
        MetricsAuthResult::Disabled
    );
    assert_eq!(
        authorize_metrics(true, Some(&fleet_key), None, None),
        MetricsAuthResult::Unauthorized
    );
    assert_eq!(
        authorize_metrics(true, Some(&fleet_key), Some(bearer.as_str()), None),
        MetricsAuthResult::Authorized
    );

    let master = MasterKey::generate().unwrap();
    let master_b64 = master.to_base64();
    assert!(!format!("{master:?}").contains(&master_b64));
    assert!(!format!("{master}").contains(&master_b64));
    assert!(!format!("{fleet_key:?}").contains(&fleet_val));
    assert!(!format!("{fleet_key}").contains(&fleet_val));

    let url_pw = test_fixture_value("url-pw-1499");
    let url_tok = test_fixture_value("url-tok-1499");
    let anon_val = test_fixture_value("anon-1503");
    let mut cfg = DesktopConfig {
        upstream_url: format!("https://user:{url_pw}@hub.example.com/path?token={url_tok}"),
        ..Default::default()
    };
    cfg.collector_keys.earnfm_supabase_anon_key = Some(anon_val.clone());
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(&url_pw), "{dbg}");
    assert!(!dbg.contains(&url_tok), "{dbg}");
    assert!(!dbg.contains(&anon_val), "{dbg}");

    let rows = settings_rows(&cfg, Path::new("/custom/folder"));
    assert!(
        rows.iter()
            .any(|r| r.label == "Data folder" && r.value == "/custom/folder")
    );
    assert!(rows.iter().all(|r| !r.label.contains("CASHPILOT_")));
    assert!(
        rows.iter()
            .all(|r| r.key != "timezone" && r.key != "autoUpdate")
    );
}

#[test]
fn item6_parse_errors_never_echo_secrets() {
    let tmp = TempDir::new().unwrap();
    // Wrong-type JSON where serde_json would otherwise echo the secret string literal
    let cfg_sentinel = test_fixture_value("cfg-parse-1525");
    fs::write(
        tmp.path().join("config.json"),
        format!(r#"{{"collectorKeys":"{cfg_sentinel}"}}"#),
    )
    .unwrap();
    let cfg_err = load_config(tmp.path()).unwrap_err();
    assert!(
        !cfg_err.contains(&cfg_sentinel),
        "config.json parse error leaked secret: {cfg_err}"
    );

    let env_sentinel = test_fixture_value("env-parse-1537");
    fs::create_dir_all(tmp.path().join("native")).unwrap();
    fs::write(
        tmp.path().join("native").join("state.json"),
        format!(r#"{{"entries":{{"earnapp":{{"env":"{env_sentinel}"}}}}}}"#),
    )
    .unwrap();
    let native_err = load_native_registry(tmp.path()).unwrap_err();
    assert!(
        !native_err.contains(&env_sentinel),
        "native/state.json parse error leaked secret: {native_err}"
    );
}

#[test]
fn item7_corrupt_native_state_is_tolerated_and_empty_manifest_is_rejected() {
    // 1. Corrupt native/state.json is tolerated when a readable master key already exists,
    //    even with NO encrypted credential row in SQLite (no encrypted-DB shortcut).
    let tmp = TempDir::new().unwrap();
    let (_, keychain, _) = build_go_230_fixture(tmp.path());
    {
        let db = rusqlite::Connection::open(tmp.path().join("data").join(DATABASE_NAME)).unwrap();
        db.execute("DELETE FROM credentials", []).unwrap();
    }
    add_complete_pre300_backup(tmp.path());
    fs::write(
        tmp.path().join("native").join("state.json"),
        b"{corrupt json",
    )
    .unwrap();
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = test_ctx(tmp.path(), None, &env, &keychain, &helper);
    assert_ne!(run_preflight(&ctx).exit_code, 1);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");

    // 2. Empty manifest `{"version":"pre-3.0.0","files":{}}` is NEVER Complete
    let backup_dir = tmp.path().join("backups").join(BACKUP_DIR_NAME);
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(
        backup_dir.join(BACKUP_MANIFEST_FILE),
        r#"{"version":1,"name":"pre-3.0.0","role":"desktop","sqlite_files":[],"files":{}}"#,
    )
    .unwrap();
    assert!(
        matches!(
            inspect_pre_300_backup(tmp.path()),
            BackupState::CorruptManifest(_)
        ),
        "empty manifest must NOT be treated as Complete"
    );
}

#[test]
fn c1a_f2_live_process_probe_matches_child_and_stops_via_go_state_json() {
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    let before_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        - 5_000;

    #[cfg(unix)]
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    #[cfg(windows)]
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Start-Sleep 30"])
        .spawn()
        .unwrap();

    let pid = child.id() as i32;
    let hooks = LiveUninstallHooks;
    assert!(hooks.process_alive(pid), "spawned child must be alive");

    let probed = hooks.process_identity(pid);
    let ProcessProbe::Alive(id) = probed else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("live OS probe must return ProcessProbe::Alive for spawned child, got {probed:?}");
    };
    assert!(!id.exe_path.is_empty());
    let after_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 5_000;
    assert!(
        id.create_time_ms >= before_ms && id.create_time_ms <= after_ms,
        "create_time_ms {} out of expected Unix ms range [{before_ms}, {after_ms}]",
        id.create_time_ms
    );

    // Write a Go 2.3-format native/state.json with this child's exact exePath + createTime
    // and verify live uninstall stops the real child and removes its folder + state.json.
    let tmp = TempDir::new().unwrap();
    let earner_dir = tmp.path().join("native").join("demo-earner");
    fs::create_dir_all(&earner_dir).unwrap();
    fs::write(earner_dir.join("marker.txt"), b"earner-data").unwrap();
    let state_json = serde_json::json!({
        "entries": {
            "demo-earner": {
                "slug": "demo-earner",
                "binPath": id.exe_path,
                "pid": pid,
                "exePath": id.exe_path,
                "createTime": id.create_time_ms,
                "env": []
            }
        }
    });
    fs::write(
        tmp.path().join("native").join("state.json"),
        serde_json::to_vec(&state_json).unwrap(),
    )
    .unwrap();

    let summary = remove_native_earners_with_hooks(tmp.path(), &hooks).unwrap();
    // Bounded wait: assert the child was terminated by uninstall rather than sleeping to normal exit 0.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let exit_status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("uninstall left spawned native earner child still running");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert!(
        !exit_status.success(),
        "spawned child should have been terminated by uninstall, not exited normally: {exit_status:?}"
    );
    assert_eq!(summary.removed, vec!["demo-earner".to_owned()]);
    assert!(!earner_dir.exists());
    assert!(!tmp.path().join("native").join("state.json").exists());

    // Fail-closed rule ("can't tell -> refuse"): unreadable process identity must report
    // a FAILURE, keep the earner folder and state.json, and exit non-zero (never "did not match" + exit 0).
    let tmp_unreadable = TempDir::new().unwrap();
    let kept_dir = tmp_unreadable.path().join("native").join("mystery-earner");
    fs::create_dir_all(&kept_dir).unwrap();
    let state_path = tmp_unreadable.path().join("native").join("state.json");
    fs::write(
        &state_path,
        r#"{"entries":{"mystery-earner":{"slug":"mystery-earner","binPath":"/usr/bin/earner","pid":7777,"exePath":"/usr/bin/earner","createTime":1700000000000}}}"#,
    )
    .unwrap();
    let unreadable_hooks = FakeUninstallHooks::new(PathBuf::from("/Users/test"), None, false)
        .with_unreadable_process(7777, "EPERM reading process identity");
    let helper = FakeHelper::default();
    let kc = FakeKeychain::default();
    let report = run_uninstall(
        tmp_unreadable.path(),
        &UninstallOptions {
            remove_earners: true,
            delete_data: false,
            delete_shared_keychain: false,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper,
        &kc,
        &unreadable_hooks,
    );
    assert_eq!(
        report.exit_code, 1,
        "unreadable identity must exit non-zero"
    );
    assert!(
        report
            .failures
            .iter()
            .any(|f| f.contains("cannot verify process identity")),
        "expected failure message, got: {:?}",
        report.failures
    );
    assert!(
        kept_dir.exists(),
        "earner folder must be kept on identity failure"
    );
    assert!(
        state_path.exists(),
        "state.json must be kept on identity failure"
    );
}

#[test]
fn c1a_f3_linux_locked_keyring_refuses_and_never_mints() {
    // Seam returning a locked/dismissed error must map to LockedOrDenied (NEVER Unavailable)
    // and resolve_master_key must refuse without minting or writing .credential_key.
    struct SeamLinuxLockedBackend;
    impl KeychainBackend for SeamLinuxLockedBackend {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            linux_secret_service_get_via(service, account, |_| {
                Err(KeychainError::LockedOrDenied(
                    "keyring collection locked: prompt dismissed".to_owned(),
                ))
            })
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied("locked".to_owned()))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            false
        }
    }

    let tmp = TempDir::new().unwrap();
    let backend = SeamLinuxLockedBackend;
    let err = resolve_master_key(&backend, tmp.path(), false, true).unwrap_err();
    assert!(
        matches!(err, MasterKeyError::KeychainLocked(ref m) if m.contains("locked")),
        "locked Linux keyring must refuse with KeychainLocked naming the state, got: {err}"
    );
    assert!(
        !tmp.path().join(".credential_key").exists(),
        "locked Linux keyring must never mint or write .credential_key"
    );
}

#[test]
fn c1a_f4_decrypted_native_env_parse_error_never_echoes_plaintext_secret() {
    let mk = MasterKey::generate().unwrap();
    let sentinel = test_fixture_value("env-dec-1742");
    // Encrypt a JSON string (wrong type for Vec<String>) so serde_json would echo it in its error.
    let ct = mk.encrypt(format!(r#""{sentinel}""#).as_bytes()).unwrap();
    let entry = NativeRegistryEntry {
        slug: "earnapp".to_owned(),
        env_enc: Some(ct),
        ..Default::default()
    };
    let err = read_native_entry_env(&entry, &mk).unwrap_err();
    assert!(
        !err.contains(&sentinel),
        "decrypted native env parse error leaked plaintext secret: {err}"
    );
}

#[test]
fn c1a_f5_firewall_rule_name_uses_unicode_lowercase_matching_go() {
    // Pinned against Go `strings.ToLower(filepath.Clean(p))` + `sha256.Sum256(...)[..4]`:
    // `C:\Users\ÁLVARO\AppData\Roaming\CashPilot Desktop\native\mysterium\myst.exe` -> `9f295693`.
    let got = firewall_rule_name(
        "mysterium",
        r"C:\Users\ÁLVARO\AppData\Roaming\CashPilot Desktop\native\mysterium\myst.exe",
    );
    assert_eq!(
        got,
        "CashPilot: block mysterium from private networks (9f295693)"
    );
}

#[test]
fn c1a_f6_windows_firewall_removal_uses_structured_query_and_never_english_netsh() {
    let rule = "CashPilot: block mysterium from private networks (9f295693)";

    // 1. Structured query reports rule absent -> NotFound (even on non-English Windows; remove not called).
    let res_absent = windows_remove_firewall_via(
        rule,
        |_| Ok(r#"{"found":false}"#.to_owned()),
        |_| panic!("remove must not run when rule is absent"),
    )
    .unwrap();
    assert_eq!(res_absent, FirewallRemoval::NotFound(rule.to_owned()));

    // 2. Structured query reports rule present + remove exits 0 -> Removed.
    let res_removed =
        windows_remove_firewall_via(rule, |_| Ok(r#"{"found":true}"#.to_owned()), |_| Ok(true))
            .unwrap();
    assert_eq!(res_removed, FirewallRemoval::Removed(rule.to_owned()));

    // 3. Structured query reports rule present + non-elevated remove exits non-zero -> clear Err, NEVER NotFound!
    let err_denied =
        windows_remove_firewall_via(rule, |_| Ok(r#"{"found":true}"#.to_owned()), |_| Ok(false))
            .unwrap_err();
    assert!(
        err_denied.contains("elevation") || err_denied.contains("failed to remove"),
        "expected clear elevation/removal failure, got: {err_denied}"
    );

    // 4. Query failure -> clear Err, NEVER NotFound ("can't tell -> refuse").
    let err_query = windows_remove_firewall_via(
        rule,
        |_| Err("COM HNetCfg.FwPolicy2 unavailable".to_owned()),
        |_| Ok(true),
    )
    .unwrap_err();
    assert!(err_query.contains("FwPolicy2"), "{err_query}");
}

#[test]
fn c1a_f7_uninstall_refuses_and_keeps_corrupt_native_state_json() {
    let tmp = TempDir::new().unwrap();
    let native_dir = tmp.path().join("native");
    fs::create_dir_all(&native_dir).unwrap();
    let state_path = native_dir.join("state.json");
    fs::write(&state_path, b"{not valid json").unwrap();

    let hooks = FakeUninstallHooks::new(PathBuf::from("/Users/test"), None, false);
    let helper = FakeHelper::default();
    let kc = FakeKeychain::default();
    let report = run_uninstall(
        tmp.path(),
        &UninstallOptions {
            remove_earners: true,
            delete_data: false,
            delete_shared_keychain: false,
            remove_all_desktop_containers: true,
            remove_account_helper: false,
        },
        &helper,
        &kc,
        &hooks,
    );
    assert_eq!(
        report.exit_code, 1,
        "corrupt state.json must fail uninstall"
    );
    assert!(
        !report.failures.is_empty(),
        "corrupt state.json must report a failure"
    );
    assert!(
        state_path.exists(),
        "corrupt native/state.json must be kept on disk"
    );
    assert_eq!(fs::read(&state_path).unwrap(), b"{not valid json");
}

#[test]
fn c1a_f3_windows_1312_no_logon_session_returns_locked_or_denied_and_never_mints() {
    let err =
        windows_cred_read_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |_| Err(1312)).unwrap_err();
    assert!(
        matches!(err, KeychainError::LockedOrDenied(ref m) if m.contains("signed-in Windows session")),
        "Win32 1312 must map to LockedOrDenied naming signed-in Windows session, got: {err}"
    );

    struct SeamWin1312Backend;
    impl KeychainBackend for SeamWin1312Backend {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            windows_cred_read_via(service, account, |_| Err(1312))
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Err(KeychainError::LockedOrDenied(
                "signed-in Windows session required".to_owned(),
            ))
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    let tmp = TempDir::new().unwrap();
    let res_err = resolve_master_key(&SeamWin1312Backend, tmp.path(), false, true).unwrap_err();
    // CARRIED E: 1312 is its own outcome, never a locked or unreadable keychain.
    assert!(
        matches!(res_err, MasterKeyError::NeedsSignedInSession(ref m) if m.contains("signed-in Windows session")),
        "1312 must refuse with NeedsSignedInSession naming signed-in Windows session, got: {res_err}"
    );
    assert!(
        !tmp.path().join(".credential_key").exists(),
        "1312 must never mint or write .credential_key"
    );
}

#[test]
fn c1a_add1_delete_data_skips_folder_and_keychain_when_native_removal_fails() {
    // Subcase A: delete_data: true with unreadable PID -> keeps earner folder, state.json, AND keychain secrets!
    {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("config.json"), "{}").unwrap();
        let kept_dir = tmp.path().join("native").join("mystery-earner");
        fs::create_dir_all(&kept_dir).unwrap();
        let state_path = tmp.path().join("native").join("state.json");
        fs::write(
            &state_path,
            r#"{"entries":{"mystery-earner":{"slug":"mystery-earner","binPath":"/usr/bin/earner","pid":7777,"exePath":"/usr/bin/earner","createTime":1700000000000}}}"#,
        )
        .unwrap();
        let hooks = FakeUninstallHooks::new(PathBuf::from("/Users/test"), None, false)
            .with_unreadable_process(7777, "EPERM");
        let helper = FakeHelper::default();
        let kc = FakeKeychain::default();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(test_fixture_value("keep-mk-1905")),
        )
        .unwrap();

        let report = run_uninstall(
            tmp.path(),
            &UninstallOptions {
                remove_earners: true,
                delete_data: true,
                delete_shared_keychain: true,
                remove_all_desktop_containers: true,
                remove_account_helper: false,
            },
            &helper,
            &kc,
            &hooks,
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            kept_dir.exists(),
            "earner folder must be kept with --delete-data"
        );
        assert!(
            state_path.exists(),
            "state.json must be kept with --delete-data"
        );
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
            "keychain secrets must be kept when native removal fails"
        );
    }

    // Subcase B: delete_data: true with corrupt state.json -> keeps state.json AND keychain secrets!
    {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("config.json"), "{}").unwrap();
        fs::create_dir_all(tmp.path().join("native")).unwrap();
        let state_path = tmp.path().join("native").join("state.json");
        fs::write(&state_path, b"{corrupt").unwrap();

        let hooks = FakeUninstallHooks::new(PathBuf::from("/Users/test"), None, false);
        let helper = FakeHelper::default();
        let kc = FakeKeychain::default();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_MASTER_KEY,
            &Secret::new(test_fixture_value("keep-mk-1905")),
        )
        .unwrap();

        let report = run_uninstall(
            tmp.path(),
            &UninstallOptions {
                remove_earners: true,
                delete_data: true,
                delete_shared_keychain: true,
                remove_all_desktop_containers: true,
                remove_account_helper: false,
            },
            &helper,
            &kc,
            &hooks,
        );
        assert_eq!(report.exit_code, 1);
        assert!(
            state_path.exists(),
            "corrupt state.json must be kept with --delete-data"
        );
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_MASTER_KEY).is_ok(),
            "keychain secrets must be kept when state.json is corrupt"
        );
    }
}

#[test]
fn c1a_add2_corrupt_native_state_refuses_ciphertext_check_and_never_mints() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("native")).unwrap();
    // Truncated native/state.json that contained envEnc.
    fs::write(
        tmp.path().join("native").join("state.json"),
        br#"{"entries":{"earnapp":{"envEnc":"AAAA"#,
    )
    .unwrap();

    assert!(
        has_any_ciphertext(None, tmp.path()).is_err(),
        "corrupt native/state.json must return Err from has_any_ciphertext (never Ok(false))"
    );

    let linux_unavail_kc = FakeKeychain {
        unavailable: true,
        always_present: false,
        ..Default::default()
    };
    let helper = FakeHelper::default();
    let env = BTreeMap::new();
    let ctx = test_ctx(tmp.path(), None, &env, &linux_unavail_kc, &helper);
    let report = run_preflight(&ctx);
    assert_eq!(
        report.exit_code, 1,
        "preflight must refuse when native/state.json is corrupt"
    );
    assert!(!tmp.path().join(".credential_key").exists());
}

#[test]
fn c1a_add3_firewall_rule_name_matches_go_for_turkish_i_and_final_sigma() {
    assert_eq!(
        firewall_rule_name(
            "mysterium",
            r"C:\Users\İSMAIL\AppData\Roaming\CashPilot Desktop\native\mysterium\myst.exe",
        ),
        "CashPilot: block mysterium from private networks (18425fef)"
    );
    assert_eq!(
        firewall_rule_name(
            "mysterium",
            r"C:\Users\ΝΙΚΟΣ\AppData\Roaming\CashPilot Desktop\native\mysterium\myst.exe",
        ),
        "CashPilot: block mysterium from private networks (7e50848f)"
    );
}

#[test]
fn c1a_add4_recycled_root_pid1_returns_not_ours_via_early_create_time() {
    // On macOS/Linux, root-owned PID 1 has a readable start time via sysctl / /proc/1/stat
    // even though its exe path is unreadable to a non-root user. When the recorded createTime
    // differs, check_entry_ownership must return NotOurs (NOT Unknown).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        // Only run the live PID 1 assertion when the host permits reading PID 1's creation time
        // (under Linux `hidepid=1`, PID 1's `/proc/1/stat` is unreadable so `Unknown` is expected).
        let pid1_has_time = matches!(
            LiveUninstallHooks.process_identity(1),
            ProcessProbe::Alive(_)
                | ProcessProbe::Unreadable {
                    create_time_ms: Some(_),
                    ..
                }
        );
        if pid1_has_time {
            let entry = NativeRegistryEntry {
                slug: "stale-earner".to_owned(),
                pid: 1,
                exe_path: "/usr/local/bin/some-earner".to_owned(),
                create_time: 123_456_789, // definitely not PID 1's boot time
                ..Default::default()
            };
            let verdict = check_entry_ownership(&entry, &LiveUninstallHooks);
            assert_eq!(
                verdict,
                EntryOwnership::NotOurs,
                "recycled root PID 1 with mismatched createTime must be NotOurs, not Unknown"
            );
        }
    }

    // Cross-platform unit check: Unreadable with matching create_time STILL returns Unknown!
    let matching_entry = NativeRegistryEntry {
        slug: "mystery".to_owned(),
        pid: 4242,
        exe_path: "/usr/bin/earner".to_owned(),
        create_time: 1_700_000_000_000,
        ..Default::default()
    };
    struct UnreadableWithTime(Option<i64>);
    impl UninstallHooks for UnreadableWithTime {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn process_identity(&self, _: i32) -> ProcessProbe {
            ProcessProbe::Unreadable {
                create_time_ms: self.0,
                reason: "EPERM".to_owned(),
            }
        }
        fn process_alive(&self, _: i32) -> bool {
            true
        }
        fn stop_native_process(&self, _: &str, _: i32) -> Result<(), String> {
            Ok(())
        }
        fn remove_native_firewall(&self, _: &str, _: &str) -> Result<FirewallRemoval, String> {
            Ok(FirewallRemoval::Removed(String::new()))
        }
    }
    assert_eq!(
        check_entry_ownership(&matching_entry, &UnreadableWithTime(Some(999))),
        EntryOwnership::NotOurs
    );
    assert!(matches!(
        check_entry_ownership(
            &matching_entry,
            &UnreadableWithTime(Some(1_700_000_000_000))
        ),
        EntryOwnership::Unknown(_)
    ));
    assert!(matches!(
        check_entry_ownership(&matching_entry, &UnreadableWithTime(None)),
        EntryOwnership::Unknown(_)
    ));
}

#[test]
fn c1a_add6_invalid_earner_slug_rejected_before_powershell() {
    assert!(is_valid_earner_slug("mysterium"));
    assert!(is_valid_earner_slug("earn-app-2"));
    assert!(!is_valid_earner_slug(""));
    assert!(!is_valid_earner_slug("bad’slug")); // curly single quote
    assert!(!is_valid_earner_slug("bad*slug")); // wildcard
    assert!(!is_valid_earner_slug("BadUpper"));
    assert!(
        LiveUninstallHooks
            .remove_native_firewall("bad’slug", r"C:\myst.exe")
            .is_err()
    );
}

#[test]
fn c1a_add_linux_secret_service_op_error_mapping() {
    assert!(matches!(
        map_linux_secret_service_op_error(LinuxSecretOp::Connect, "no bus".into()),
        KeychainError::Unavailable(_)
    ));
    assert!(matches!(
        map_linux_secret_service_op_error(LinuxSecretOp::OpenCollection, "no svc".into()),
        KeychainError::Unavailable(_)
    ));
    for op in [
        LinuxSecretOp::CollectionLockCheck,
        LinuxSecretOp::CollectionUnlock,
        LinuxSecretOp::SearchItems,
        LinuxSecretOp::ItemLockCheck,
        LinuxSecretOp::ItemUnlock,
        LinuxSecretOp::GetSecret,
    ] {
        assert!(
            matches!(
                map_linux_secret_service_op_error(op, "denied".into()),
                KeychainError::LockedOrDenied(_)
            ),
            "op {op:?} must map to LockedOrDenied"
        );
    }
}

/// CodeRabbit #1434 upgrade.rs:504: a folder that holds only a 2.x `native/state.json`
/// is a legacy install for `--check` as it is for takeover, so a missing backup is
/// planned. An empty folder needs none.
#[test]
fn r16_check_counts_a_native_only_install_as_legacy() {
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let env = BTreeMap::new();

    let empty = TempDir::new().unwrap();
    let ctx = test_ctx(empty.path(), None, &env, &kc, &helper);
    let report = run_preflight(&ctx);
    assert!(
        !report.findings.iter().any(|f| f.code == "backup_missing"),
        "{report:?}"
    );

    let native = TempDir::new().unwrap();
    std::fs::create_dir_all(native.path().join("native")).unwrap();
    std::fs::write(
        native.path().join("native").join("state.json"),
        br#"{"entries":{}}"#,
    )
    .unwrap();
    let ctx = test_ctx(native.path(), None, &env, &kc, &helper);
    let report = run_preflight(&ctx);
    // c2: the takeover writes the missing snapshot, so `--check` plans it.
    assert!(report.backup_needed, "{report:?}");
    assert!(
        report
            .planned_steps
            .iter()
            .any(|s| s.contains("backups/pre-3.0.0/")),
        "{report:?}"
    );
    let empty_ctx = test_ctx(empty.path(), None, &env, &kc, &helper);
    assert!(!run_preflight(&empty_ctx).backup_needed);
}

/// CodeRabbit #1434 upgrade.rs:502 (r17): on a completed fresh install with no backup,
/// `CASHPILOT_PROXIED_ONLY` with `proxiedOnly` unset is a planned change for `--check`
/// (exit 0), and launch applies it on the `Done` path instead of refusing with
/// `backup_missing`. An unchanged fresh install still needs no backup.
#[test]
fn r17_a_fresh_installs_env_setting_needs_no_backup_at_launch() {
    use cashpilot_desktop_runtime::config::save_config;
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let none = BTreeMap::new();
    let ctx = test_ctx(app, None, &none, &kc, &helper);
    let fresh = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(fresh.state, TakeoverState::Done, "{fresh:?}");
    save_config(app, &DesktopConfig::default()).unwrap();
    // r18 (CodeRabbit #1434 tests/takeover.rs:2546): without the variable `--check`
    // plans no setting change.
    let control = run_preflight(&ctx);
    assert_eq!(r18_carry_over_steps(&control), 0, "{control:?}");
    let unchanged = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(unchanged.state, TakeoverState::Done, "{unchanged:?}");

    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let report = run_preflight(&ctx);
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!report.backup_needed, "{report:?}");
    assert_eq!(r18_carry_over_steps(&report), 1, "{report:?}");
    assert!(
        report
            .planned_steps
            .iter()
            .any(|s| s.starts_with("carry over 1 environment setting")),
        "{report:?}"
    );
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(load_config(app).unwrap().0.proxied_only, Some(true));
    let again = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(again.state, TakeoverState::Done, "{again:?}");
}

/// r17b re-check item 1: the setting is written only after the generation check confirms
/// the folder is still its fresh install. A folder whose `.client_id` is gone, or that
/// gained a 1.x `desktop.db`, is demoted: it is refused with its config untouched, or
/// taken over as a legacy folder after its final snapshot (c2, #1462).
#[test]
fn r17b_a_changed_fresh_install_keeps_its_config_untouched() {
    use cashpilot_desktop_runtime::config::save_config;
    for change in ["client_id", "desktop_db"] {
        let kc = FakeKeychain::default();
        let helper = FakeHelper::default();
        let tmp = TempDir::new().unwrap();
        let app = tmp.path();
        let none = BTreeMap::new();
        let ctx = test_ctx(app, None, &none, &kc, &helper);
        let fresh = run_takeover_ctx(&ctx).unwrap();
        assert_eq!(fresh.state, TakeoverState::Done, "{change}: {fresh:?}");
        save_config(app, &DesktopConfig::default()).unwrap();
        match change {
            "client_id" => std::fs::remove_file(ClientIdentity::file_path(app)).unwrap(),
            _ => std::fs::write(app.join("desktop.db"), b"").unwrap(),
        }
        let before = std::fs::read(app.join("config.json")).unwrap();

        let mut env = BTreeMap::new();
        env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());
        let ctx = test_ctx(app, None, &env, &kc, &helper);
        // The folder is no longer its fresh install, so the fresh-install path never
        // writes its config. Since c2 (#1462) a demoted folder is taken over as a legacy
        // one: it may finish `Done`, but only as a migration, after a copy kept config.json
        // exactly as it was. The copy never says `pre-3.0.0`: this version was used here.
        match run_takeover_ctx(&ctx) {
            Ok(out) if change == "desktop_db" => {
                assert_eq!(out.state, TakeoverState::Refused, "{change}: {out:?}");
                assert_eq!(out.reason, "desktop_1x", "{change}: {out:?}");
                assert_eq!(
                    std::fs::read(app.join("config.json")).unwrap(),
                    before,
                    "{change}: config.json was rewritten before the folder was confirmed"
                );
            }
            Ok(out) if out.state == TakeoverState::Done => {
                assert!(out.migrated, "{change}: {out:?}");
                assert_ne!(out.reason, "fresh_install", "{change}: {out:?}");
                assert!(!app.join("backups/pre-3.0.0").exists(), "{change}");
                let copies = own_copies(app);
                assert_eq!(copies.len(), 1, "{change}: {copies:?}");
                assert_eq!(
                    std::fs::read(copies[0].join("config.json")).unwrap(),
                    before,
                    "{change}: the copy does not hold the config as it was"
                );
            }
            Ok(out) => panic!("{change}: unexpected outcome {out:?}"),
            Err(err) => panic!("{change}: takeover errored: {err}"),
        }
    }
}

/// The `--check` steps that carry environment settings into `config.json`.
fn r18_carry_over_steps(report: &cashpilot_desktop_runtime::upgrade::CheckReport) -> usize {
    report
        .planned_steps
        .iter()
        .filter(|s| s.starts_with("carry over "))
        .count()
}

/// CodeRabbit #1434 takeover.rs:2200 (r18): a fresh install with no `config.json` gets
/// the setting `--check` plans, both when the folder is new and on a later `Done`
/// launch. With no carried-over variable no `config.json` is created.
#[test]
fn r18_fresh_install_without_config_gets_the_planned_setting() {
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());
    let none = BTreeMap::new();

    // A fresh install recorded without the variable and without a config.
    let done = TempDir::new().unwrap();
    let plain = test_ctx(done.path(), None, &none, &kc, &helper);
    assert_eq!(run_takeover_ctx(&plain).unwrap().state, TakeoverState::Done);
    assert!(
        !done.path().join("config.json").exists(),
        "a config was created with nothing to save"
    );
    assert_eq!(run_takeover_ctx(&plain).unwrap().state, TakeoverState::Done);
    assert!(!done.path().join("config.json").exists());
    let ctx = test_ctx(done.path(), None, &env, &kc, &helper);
    assert_eq!(r18_carry_over_steps(&run_preflight(&ctx)), 1);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert_eq!(
        load_config(done.path()).unwrap().0.proxied_only,
        Some(true),
        "the Done launch did not save the planned setting"
    );

    // A new folder: the first launch records the fresh install and saves the setting.
    let new = TempDir::new().unwrap();
    let ctx = test_ctx(new.path(), None, &env, &kc, &helper);
    assert_eq!(r18_carry_over_steps(&run_preflight(&ctx)), 1);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    let (cfg, existed) = load_config(new.path()).unwrap();
    assert!(existed, "the new folder got no config.json");
    assert_eq!(
        cfg.proxied_only,
        Some(true),
        "the new folder did not get the planned setting"
    );
}

/// CodeRabbit #1434 takeover.rs:2202 (r18): on the `Done` path a window does not wait
/// on `config.json.lock` when no setting can change, and waits no longer than its lock
/// deadline when one can. The run is in a thread, so a wait without a deadline shows
/// as a timeout here instead of a hung test.
#[test]
fn r18_done_path_config_lock_wait_is_bounded() {
    use std::sync::mpsc;
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let none = BTreeMap::new();
    let ctx = test_ctx(app, None, &none, &kc, &helper);
    assert_eq!(run_takeover_ctx(&ctx).unwrap().state, TakeoverState::Done);
    cashpilot_desktop_runtime::config::save_config(app, &DesktopConfig::default()).unwrap();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

    let holder = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app.join("config.json.lock"))
        .unwrap();
    holder.lock().unwrap();
    let window_run = |env: &BTreeMap<String, String>| {
        let procs = EmptyProcs;
        let reg = NoopRegistrar;
        let clock = FixedTestClock;
        let tk = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::current(),
            app,
            None,
            env,
            9002,
            None,
            "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop",
            501,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_millis(200),
            Duration::from_millis(50),
            Duration::from_millis(1),
        );
        run_takeover(&tk)
    };
    // One case at a time, each in a worker: the no-setting case then tests only the
    // config lock it promises to skip, and a run that waits without a deadline fails the
    // test instead of hanging it.
    let bounded = |env: &BTreeMap<String, String>| {
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            scope.spawn(move || {
                let _ = tx.send(window_run(env));
            });
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(out) => out,
                Err(_) => {
                    holder.unlock().unwrap();
                    panic!("a Done launch waited on config.json.lock");
                }
            }
        })
    };
    let plain = bounded(&none).unwrap();
    assert_eq!(plain.state, TakeoverState::Done, "{plain:?}");
    let set = bounded(&env).unwrap();
    assert_eq!(set.state, TakeoverState::Refused, "{set:?}");
    assert_eq!(set.reason, "lock_timeout", "{set:?}");
    holder.unlock().unwrap();
    assert_eq!(
        load_config(app).unwrap().0.proxied_only,
        None,
        "the config changed without its lock"
    );
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    assert_eq!(run_takeover_ctx(&ctx).unwrap().state, TakeoverState::Done);
    assert_eq!(load_config(app).unwrap().0.proxied_only, Some(true));
}

/// A clock that really passes, for deadline tests.
struct RealTestClock(std::time::Instant);
impl Clock for RealTestClock {
    fn now_rfc3339(&self) -> String {
        "2026-12-15T00:00:00Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        1_700_000_000_000 + self.0.elapsed().as_millis() as u64
    }
    fn sleep(&self, dur: Duration) {
        std::thread::sleep(dur);
    }
}

/// CodeRabbit #1452 review 6412176100 (config.rs:665, r18): the window's wait for
/// `config.json.lock` stays within its one takeover deadline. Here the window first
/// waits 2.4 s of its 3 s for `.takeover.lock`, then meets a held `config.json.lock`.
/// It returns `lock_timeout` at about 3 s; a wait that restarted the full 3 s for the
/// config lock would return at about 5.4 s.
#[test]
fn r18_config_lock_wait_stays_within_the_window_takeover_deadline() {
    use std::time::Instant;
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let none = BTreeMap::new();
    assert_eq!(
        run_takeover_ctx(&test_ctx(app, None, &none, &kc, &helper))
            .unwrap()
            .state,
        TakeoverState::Done
    );
    cashpilot_desktop_runtime::config::save_config(app, &DesktopConfig::default()).unwrap();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());

    let open = |name: &str| {
        fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(app.join(name))
            .unwrap()
    };
    let config_holder = open("config.json.lock");
    config_holder.lock().unwrap();
    let takeover_holder = open(".takeover.lock");
    takeover_holder.lock().unwrap();

    let procs = EmptyProcs;
    let reg = NoopRegistrar;
    let clock = RealTestClock(Instant::now());
    let deadline = Duration::from_millis(3_000);
    let (out, elapsed) = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(2_400));
            takeover_holder.unlock().unwrap();
        });
        // The takeover runs in a worker, so a wait without a deadline fails the test
        // (after releasing the config lock) instead of hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let tk = TakeoverContext::new(
                CallerRole::Window,
                TargetOs::current(),
                app,
                None,
                &env,
                9003,
                None,
                "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop",
                502,
                &procs,
                &reg,
                &kc,
                &clock,
            )
            .with_timeouts(
                deadline,
                Duration::from_millis(50),
                Duration::from_millis(20),
            );
            let start = Instant::now();
            let out = run_takeover(&tk);
            let _ = tx.send((out, start.elapsed()));
        });
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(done) => done,
            Err(_) => {
                config_holder.unlock().unwrap();
                panic!("the takeover waited on config.json.lock without a deadline");
            }
        }
    });
    config_holder.unlock().unwrap();
    let out = out.unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "lock_timeout", "{out:?}");
    assert!(
        elapsed < Duration::from_millis(4_200),
        "the config lock wait went past the takeover deadline: {elapsed:?}"
    );
    assert_eq!(load_config(app).unwrap().0.proxied_only, None);
}

/// Review 6413216066, takeover.rs:2367: the launch that first records a fresh install
/// does not report `Done` when its carried-over setting was not saved: it gets
/// `lock_timeout`, as a later `Done` launch would. The `fresh_install` record stays, so
/// the next launch saves the setting without asking for a legacy backup.
#[test]
fn r19_first_fresh_launch_reports_an_unsaved_setting() {
    let kc = FakeKeychain::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let mut env = BTreeMap::new();
    env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());
    let holder = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app.join("config.json.lock"))
        .unwrap();
    holder.lock().unwrap();
    let window_run = || {
        let procs = EmptyProcs;
        let reg = NoopRegistrar;
        let clock = FixedTestClock;
        let tk = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::current(),
            app,
            None,
            &env,
            9005,
            None,
            "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop",
            504,
            &procs,
            &reg,
            &kc,
            &clock,
        )
        .with_timeouts(
            Duration::from_millis(200),
            Duration::from_millis(50),
            Duration::from_millis(1),
        );
        run_takeover(&tk)
    };
    let first = window_run().unwrap();
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert_eq!(first.reason, "lock_timeout", "{first:?}");
    let rec = cashpilot_desktop_runtime::takeover::read_takeover_record(app).unwrap();
    assert_eq!(rec.state, TakeoverState::Done, "{rec:?}");
    assert_eq!(rec.reason, "fresh_install");
    assert_eq!(load_config(app).unwrap().0.proxied_only, None);

    holder.unlock().unwrap();
    let second = window_run().unwrap();
    assert_eq!(second.state, TakeoverState::Done, "{second:?}");
    assert_eq!(load_config(app).unwrap().0.proxied_only, Some(true));
}

/// Review 6413216066, takeover.rs:1851: on the `Done` path the registration lock wait
/// ends at the window's one takeover deadline, the same one that ended its
/// `.takeover.lock` wait, instead of starting a full timeout of its own.
#[test]
fn r19_registration_lock_wait_stays_within_the_window_takeover_deadline() {
    use cashpilot_desktop_runtime::helper::RegistrationLock;
    use std::time::Instant;
    const EXE: &str = "/Applications/CashPilotClub Desktop.app/Contents/MacOS/CashPilot Desktop";
    struct HeldRegistration;
    impl HelperRegistrar for HeldRegistration {
        fn registered_exe(&self) -> Result<Option<String>, String> {
            Ok(Some(EXE.to_owned()))
        }
        fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
            Ok(None)
        }
        fn rewrite_in_place(
            &self,
            _exec_path: &str,
            _args: &[String],
            _force_reload: bool,
        ) -> Result<RewriteResult, String> {
            panic!("nothing is rewritten without the registration lock")
        }
    }
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let env = BTreeMap::new();
    assert_eq!(
        run_takeover_ctx(&test_ctx(app, None, &env, &kc, &helper))
            .unwrap()
            .state,
        TakeoverState::Done
    );
    let takeover_holder = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(app.join(".takeover.lock"))
        .unwrap();
    takeover_holder.lock().unwrap();

    let procs = EmptyProcs;
    let reg = HeldRegistration;
    let clock = RealTestClock(Instant::now());
    let tk = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::current(),
        app,
        None,
        &env,
        9004,
        None,
        EXE,
        503,
        &procs,
        &reg,
        &kc,
        &clock,
    )
    .with_timeouts(
        Duration::from_millis(3_000),
        Duration::from_millis(50),
        Duration::from_millis(20),
    );
    let (out, elapsed) = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(2_400));
            takeover_holder.unlock().unwrap();
        });
        let start = Instant::now();
        let out = run_takeover(&tk);
        (out, start.elapsed())
    });
    let out = out.unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "lock_timeout", "{out:?}");
    assert!(
        elapsed < Duration::from_millis(4_200),
        "the registration lock wait went past the takeover deadline: {elapsed:?}"
    );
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

/// Review re-check of round 20: the Accounts database coverage rule is about the takeover
/// still to come. After a 2.x install without a database completes its takeover, Step 7
/// has created the database: `--check` must not then call the old config-only snapshot
/// corrupt. A database that existed before the takeover still needs the snapshot.
#[test]
fn r20b_check_passes_after_a_db_less_install_completes_its_takeover() {
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let db = |app: &Path| app.join("data").join(DATABASE_NAME);
    let legacy = |app: &Path| {
        fs::write(
            app.join("config.json"),
            r#"{"firstRunComplete":true,"mode":"standalone"}"#,
        )
        .unwrap();
        add_complete_pre300_backup(app);
    };

    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    legacy(app);
    assert!(!db(app).exists());
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(db(app).exists(), "Step 7 created the Accounts database");
    // Without the Step 7a marker too (a run folder cleared after Done), the completed
    // install is not legacy, so `--check` does not ask the old snapshot for the database.
    fs::remove_file(
        app.join(".takeover.run")
            .join(cashpilot_desktop_runtime::takeover::ACCOUNTS_DB_CREATED_FILE),
    )
    .unwrap();
    let report = run_preflight(&ctx);
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.code == "corrupt_backup_manifest"),
        "--check refuses a completed install: {report:?}"
    );
    assert_ne!(report.exit_code, 1, "{report:?}");

    // Control: the database existed before the takeover and the snapshot lacks it.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    drop(Store::open(app.join("data")).unwrap());
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let report = run_preflight(&ctx);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "corrupt_backup_manifest"),
        "{report:?}"
    );
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
}

/// Review re-check of round 20: a 2.x install without an Accounts database passes Step 5,
/// Step 7 creates the database, and the run fails before Done. The retry finds a database
/// the snapshot does not hold, but this takeover created it, so the retry finishes. A
/// database that existed before the takeover is still refused without coverage.
#[test]
fn r20b_a_retry_finishes_after_the_takeover_created_the_database() {
    use cashpilot_desktop_runtime::upgrade::FaultPoint;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let db = |app: &Path| app.join("data").join(DATABASE_NAME);
    let legacy = |app: &Path| {
        fs::write(
            app.join("config.json"),
            r#"{"firstRunComplete":true,"mode":"standalone"}"#,
        )
        .unwrap();
        add_complete_pre300_backup(app);
    };

    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    legacy(app);
    let mut ctx = test_ctx(app, None, &env, &kc, &helper);
    ctx.fault = FaultPoint::AfterDbCommit;
    let first = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(first.state, TakeoverState::Refused, "{first:?}");
    assert!(
        db(app).exists(),
        "Step 7 created the database before the fault"
    );
    ctx.fault = FaultPoint::None;
    let retry = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert_ne!(run_preflight(&ctx).exit_code, 1);

    // Control: the same fault on an install whose database existed before the takeover,
    // with a snapshot that lacks it, is refused before Step 7 and on every retry.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    drop(Store::open(app.join("data")).unwrap());
    let mut ctx = test_ctx(app, None, &env, &kc, &helper);
    ctx.fault = FaultPoint::AfterDbCommit;
    assert_eq!(
        run_takeover_ctx(&ctx).unwrap().reason,
        "corrupt_backup",
        "the snapshot does not hold a database that existed before"
    );
    ctx.fault = FaultPoint::None;
    assert_eq!(run_takeover_ctx(&ctx).unwrap().reason, "corrupt_backup");
}

fn r20c_legacy(app: &Path) {
    fs::write(
        app.join("config.json"),
        r#"{"firstRunComplete":true,"mode":"standalone"}"#,
    )
    .unwrap();
    add_complete_pre300_backup(app);
}

fn r20c_marker(app: &Path) -> PathBuf {
    app.join(".takeover.run")
        .join(cashpilot_desktop_runtime::takeover::ACCOUNTS_DB_CREATED_FILE)
}

/// What a 2.x launch does on a folder with no Accounts database: create one, maybe with a row.
fn r20c_2x_creates_db(app: &Path, with_row: bool) {
    fs::create_dir_all(app.join("data")).unwrap();
    drop(Store::open(app.join("data")).unwrap());
    if with_row {
        let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
        db.execute(
            "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
            [],
        )
        .unwrap();
    }
}

fn r20c_assert_snapshot_refused(ctx: &UpgradeContext<'_>) {
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    assert!(check_backup_covers_live_accounts_db(ctx.app_dir).is_err());
    let report = run_preflight(ctx);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "corrupt_backup_manifest"),
        "--check admits a database the snapshot lacks: {report:?}"
    );
    assert_eq!(report.exit_code, 1, "{report:?}");
    let out = run_takeover_ctx(ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
}

/// Step 7 has started once, and a database it did not create is there now: no backup holds
/// it. `--check` agrees with the takeover, which copies it first and then finishes.
fn r20c_assert_copied_first(ctx: &UpgradeContext<'_>) {
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    let app = ctx.app_dir;
    assert!(check_backup_covers_live_accounts_db(app).is_err());
    let earnings = |app: &Path| -> i64 {
        rusqlite::Connection::open(app.join("data").join(DATABASE_NAME))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
            .unwrap()
    };
    let rows = earnings(app);
    let report = run_preflight(ctx);
    assert_eq!(report.exit_code, 0, "{report:?}");
    let out = run_takeover_ctx(ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    let copies = own_copies(app);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert!(copies[0].join("manifest.json").is_file());
    let db = rusqlite::Connection::open(copies[0].join("data").join(DATABASE_NAME)).unwrap();
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "the copy was made after Step 7"
    );
    assert_eq!((earnings(&copies[0]), earnings(app)), (rows, rows));
}

/// The copies a takeover made under its own name.
fn own_copies(app: &Path) -> Vec<PathBuf> {
    fs::read_dir(app.join("backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains("before-takeover-"))
        .collect()
}

/// Review re-check of round 20b, hole A: Step 7 fails before it creates the Accounts
/// database (a locked keychain, a failed `config.json` write). No marker may stay behind,
/// so a database 2.x creates afterwards is copied before the takeover migrates it.
#[test]
fn r20c_a_failure_before_the_database_leaves_no_marker() {
    use cashpilot_desktop_runtime::upgrade::FaultPoint;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    for fault in [FaultPoint::DuringKeyRead, FaultPoint::AfterConfigWrite] {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path();
        r20c_legacy(app);
        let mut ctx = test_ctx(app, None, &env, &kc, &helper);
        ctx.fault = fault;
        let out = run_takeover_ctx(&ctx).unwrap();
        assert_eq!(out.reason, "migration_failed", "{fault:?}: {out:?}");
        assert!(!app.join("data").join(DATABASE_NAME).exists(), "{fault:?}");
        assert!(
            !r20c_marker(app).exists(),
            "{fault:?}: the marker outlived Step 7"
        );

        ctx.fault = FaultPoint::None;
        r20c_2x_creates_db(app, false);
        r20c_assert_copied_first(&ctx);
    }
}

/// Review re-check of round 20b, the pending window: a takeover stopped after Step 7a
/// wrote the marker and before it was bound or removed. The marker then exempts only a
/// database that holds no rows: the one Step 7 was creating is retried and bound; one
/// holding rows, which may be 2.x data, still needs the snapshot.
#[test]
fn r20c_a_pending_marker_admits_only_an_empty_database() {
    use cashpilot_desktop_runtime::upgrade::{FaultPoint, check_backup_covers_live_accounts_db};
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();

    // A crash between Step 7 creating the database and binding the marker.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    let mut ctx = test_ctx(app, None, &env, &kc, &helper);
    ctx.fault = FaultPoint::AfterDbCommit;
    assert_eq!(run_takeover_ctx(&ctx).unwrap().reason, "migration_failed");
    assert!(
        !fs::read(r20c_marker(app)).unwrap().is_empty(),
        "the marker is bound to the database Step 7 created"
    );
    fs::write(r20c_marker(app), b"").unwrap();
    assert_eq!(check_backup_covers_live_accounts_db(app), Ok(()));
    ctx.fault = FaultPoint::None;
    let retry = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(retry.state, TakeoverState::Done, "{retry:?}");
    assert!(
        !fs::read(r20c_marker(app)).unwrap().is_empty(),
        "the retry binds the pending marker"
    );

    // A pending marker left behind (it could not be removed), then 2.x creates a
    // database and writes to it.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join(".takeover.run")).unwrap();
    fs::write(r20c_marker(app), b"").unwrap();
    r20c_2x_creates_db(app, true);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    r20c_assert_snapshot_refused(&ctx);
}

/// Review re-check of round 20b, hole B: a 2.x install without an Accounts database
/// completes its takeover, and the marker stays. The user rolls back to 2.x, which
/// creates a new database. That file is not the one the takeover created, so the next
/// takeover needs the snapshot to hold it. The database the takeover created, with rows
/// 3.0 wrote, stays exempt.
#[test]
fn r20c_b_a_database_2x_creates_after_a_rollback_needs_the_snapshot() {
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    let data = app.join("data");
    r20c_legacy(app);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(r20c_marker(app).exists());

    // Control: 3.0 writes to the database it created; that file needs no snapshot, and a
    // demoted re-takeover (a carried-over setting) finishes.
    {
        let db = rusqlite::Connection::open(data.join(DATABASE_NAME)).unwrap();
        db.execute(
            "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
            [],
        )
        .unwrap();
    }
    assert_eq!(check_backup_covers_live_accounts_db(app), Ok(()));
    let mut demoting_env = BTreeMap::new();
    demoting_env.insert(ENV_PROXIED_ONLY.to_owned(), "true".to_owned());
    let demoted_ctx = test_ctx(app, None, &demoting_env, &kc, &helper);
    let out = run_takeover_ctx(&demoted_ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");

    // Roll back: the 2.x settings come back, the 3.0 identity goes, and the 3.0 database
    // is moved aside (kept, so its inode cannot be reused). 2.x creates a new one.
    fs::write(
        app.join("config.json"),
        r#"{"firstRunComplete":true,"mode":"standalone"}"#,
    )
    .unwrap();
    fs::remove_file(data.join(".client_id")).unwrap();
    fs::remove_file(data.join("takeover.json")).unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let from = data.join(format!("{DATABASE_NAME}{suffix}"));
        if from.exists() {
            fs::rename(&from, data.join(format!("rolled-back-3.0.db{suffix}"))).unwrap();
        }
    }
    assert!(r20c_marker(app).exists(), "the rollback leaves the marker");
    r20c_2x_creates_db(app, false);
    r20c_assert_snapshot_refused(&ctx);
}

#[cfg(feature = "fault-injection")]
fn r20d_run(
    ctx: &UpgradeContext<'_>,
    fault: cashpilot_desktop_runtime::takeover::TakeoverFault,
) -> TakeoverOutcome {
    let procs = EmptyProcs;
    let reg = NoopRegistrar;
    let clock = FixedTestClock;
    let mut tk = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::current(),
        ctx.app_dir,
        ctx.custom_data_dir,
        ctx.env,
        9001,
        None,
        ctx.current_exe,
        500,
        &procs,
        &reg,
        ctx.keychain,
        &clock,
    );
    tk.legacy_hostname = ctx.legacy_hostname;
    tk.fault = fault;
    run_takeover(&tk).unwrap()
}

/// Review of round 20c: an Accounts database 2.x creates between the Step 5 coverage
/// check and the observation that decides whether Step 7a runs was never checked
/// against the snapshot. The takeover refuses instead of migrating it.
#[cfg(feature = "fault-injection")]
#[test]
fn r20d_a_database_that_appears_after_the_backup_check_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbAppearsAfterBackupCheck);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("changed while the pre-3.0.0 backup was checked"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");
}

/// Review of round 20c: a database the snapshot covers, replaced by another file (here a
/// byte-identical copy) while Step 6 stops the helpers, is not the file the coverage
/// check passed. Step 7a refuses before Step 7 opens it.
#[cfg(feature = "fault-injection")]
#[test]
fn r20d_a_database_replaced_before_step_7_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_2x_creates_db(app, true);
    r20c_legacy(app);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbReplacedDuringStop);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("was replaced after the pre-3.0.0 backup was checked"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");

    // Control: the same database, not replaced, migrates.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_2x_creates_db(app, true);
    r20c_legacy(app);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::None);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
}

/// Review of round 20d: Step 7a observes only the path. 2.x creates the Accounts database
/// after that observation and right before Step 7 opens the path with `SQLITE_OPEN_CREATE`.
/// The file Step 7 opened holds rows the backup never covered: refuse before writing it,
/// and leave no marker that would exempt it from the coverage check.
#[cfg(feature = "fault-injection")]
#[test]
fn r20e_a_database_that_appears_right_before_step_7_opens_it_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbAppearsBeforeOpen);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("appeared after the pre-3.0.0 backup was checked and holds rows"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");

    // Nothing was written to the 2.x database: it still has the baseline schema only.
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "Step 7 migrated the 2.x database"
    );
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    drop(db);
    // The 2.x database is not taken for the one Step 7 creates.
    r20c_assert_copied_first(&ctx);

    // Control: with no database appearing, the same folder migrates.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::None);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
}

/// Review of round 20d: the database the backup covers is replaced by another file after
/// Step 7a observed the path and right before Step 7 opens it. The file Step 7 opened is
/// not the one the coverage check passed: refuse before writing it.
#[cfg(feature = "fault-injection")]
#[test]
fn r20e_a_database_replaced_right_before_step_7_opens_it_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_2x_creates_db(app, true);
    r20c_legacy(app);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbReplacedBeforeOpen);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("is not the file the pre-3.0.0 backup was checked against"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "Step 7 migrated the replacement database"
    );
}

/// Review of round 20e: with no Accounts database, Step 7 creates an empty one. A sync
/// tool replaces it with a database that holds rows after Step 7 opened it and before
/// Step 7 checks it. The open connection still sees its own empty file, so only a proof
/// that the file at the path is the file Step 7 opened may bind the marker. Refuse, and
/// leave no marker that would exempt the replacement from the coverage check.
///
/// Unix only: Windows refuses to rename a file over one SQLite holds open (SQLite opens
/// without `FILE_SHARE_DELETE`), so the replacement cannot happen there and the fault
/// itself fails with `Access is denied`.
#[cfg(all(unix, feature = "fault-injection"))]
#[test]
fn r20f_a_created_database_replaced_before_the_check_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbReplacedAfterOpen);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("cannot be proven to be the empty file at that path"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");

    // The replacement is untouched: baseline schema, its row, and no marker exempts it.
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "Step 7 migrated the replacement database"
    );
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    drop(db);
    r20c_assert_copied_first(&ctx);

    // Control: the created database, not replaced, migrates and binds the marker.
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::None);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    assert!(check_backup_covers_live_accounts_db(app).is_ok());
}

/// Review of round 20f: with no Accounts database, Step 7 creates one and marks it to
/// prove the file at the path is the file it opened. A crash or an error right after the
/// mark and before the restore leaves the mark in the file. A plain rerun must still
/// accept that empty database and reach `Done`, never stay refused until someone repairs
/// SQLite by hand.
#[cfg(feature = "fault-injection")]
#[test]
fn r20g_a_stop_after_the_mark_leaves_a_database_a_rerun_accepts() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbCreatedStopsAfterMark);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert!(
        out.detail.contains("fault injected after the mark"),
        "{out:?}"
    );
    assert!(!out.migrated, "{out:?}");
    // The mark stayed in the created file, which holds no tables and no rows.
    let db_path = app.join("data").join(DATABASE_NAME);
    let db = rusqlite::Connection::open(&db_path).unwrap();
    let mark: (i32, i32) = db
        .query_row(
            "SELECT schema_version, user_version FROM pragma_schema_version, pragma_user_version",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_ne!(mark, (0, 0), "the fault did not leave the mark behind");
    let objects: i64 = db
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))
        .unwrap();
    assert_eq!(objects, 0);
    drop(db);

    // A plain rerun reaches Done and binds the marker to that file.
    let report = run_preflight(&ctx);
    assert_eq!(
        report.exit_code, 0,
        "--check refuses the leftover: {report:?}"
    );
    let out = r20d_run(&ctx, TakeoverFault::None);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated, "{out:?}");
    assert!(check_backup_covers_live_accounts_db(app).is_ok());
    let db = rusqlite::Connection::open(&db_path).unwrap();
    Store::validate_accounts_readonly_allowing_additive_columns(&db).unwrap();
}

/// An install migrated before `securevm_placements.instance_id` existed is still that
/// migrated install: the next launch takes the `Done` path. It must not run the takeover
/// again.
#[test]
fn a_migrated_install_awaiting_the_instance_column_stays_done() {
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let first = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(first.state, TakeoverState::Done, "{first:?}");
    assert!(first.migrated, "{first:?}");

    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    db.execute_batch("ALTER TABLE securevm_placements DROP COLUMN instance_id;")
        .unwrap();
    drop(db);
    let record = fs::read(app.join("data/takeover.json")).unwrap();
    fs::write(app.join("backups/pre-3.0.0/manifest.json"), b"damaged").unwrap();

    let again = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(again.state, TakeoverState::Done, "{again:?}");
    assert!(!again.migrated, "{again:?}");
    assert_eq!(fs::read(app.join("data/takeover.json")).unwrap(), record);

    // Control: a database that is not that install's still goes through the takeover,
    // which refuses it.
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    db.execute_batch("ALTER TABLE securevm_placements DROP COLUMN container_id;")
        .unwrap();
    drop(db);
    let other = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(other.state, TakeoverState::Refused, "{other:?}");
}

/// Review of round 20g, Major 1: an interrupted `restore-backup` leaves
/// `.restore-in-progress` in the folder, and configuration and Accounts may then be from
/// different points. Both startup paths refuse before they act, and change nothing.
#[test]
fn r20h_a_restore_in_progress_marker_refuses_startup() {
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::write(app.join(".restore-in-progress"), b"interrupted").unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "restore_in_progress", "{out:?}");
    assert!(out.detail.contains(".restore-in-progress"), "{out:?}");
    assert!(!out.migrated, "{out:?}");
    assert!(!app.join("data").join(DATABASE_NAME).exists());
    assert!(!app.join("data").join("takeover.json").exists());

    // Control: once the restore finished and cleared its marker, startup proceeds.
    fs::remove_file(app.join(".restore-in-progress")).unwrap();
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
}

/// Review of round 20g, Major 2: Step 5 decides coverage from the manifest it verified.
/// A verified config-only snapshot swapped for one that also lists the live Accounts
/// database (whose file the backup lacks) must not admit that database.
#[cfg(feature = "fault-injection")]
#[test]
fn r20h_b_coverage_uses_the_verified_manifest() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    r20c_2x_creates_db(app, true);
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::BackupManifestSwappedAfterInspection);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(out.detail.contains("does not cover"), "{out:?}");
    assert!(!out.migrated, "{out:?}");
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "Step 7 migrated a database the snapshot lacks"
    );
}

/// Review of round 20g, Major 3: a retry admits an empty Accounts database under a
/// pending marker without backup coverage. A legacy helper then writes rows into that
/// same file before Step 6 stops it. Step 7 must find the file still empty under the
/// migration's writer lock, or refuse and leave the marker pending, so the next launch
/// copies the now-populated database first.
#[cfg(feature = "fault-injection")]
#[test]
fn r20h_c_an_admitted_empty_database_filled_later_is_refused() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    use cashpilot_desktop_runtime::upgrade::check_backup_covers_live_accounts_db;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    // An earlier run created the empty database and left the marker pending.
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbCreatedStopsAfterMark);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert!(check_backup_covers_live_accounts_db(app).is_ok());

    let out = r20d_run(&ctx, TakeoverFault::AccountsDbFilledAfterBackupCheck);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(out.detail.contains("holds rows now"), "{out:?}");
    assert!(!out.migrated, "{out:?}");
    // The rows are untouched and the marker still exempts only an empty file.
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    assert!(
        Store::validate_accounts_readonly_allowing_additive_columns(&db).is_err(),
        "Step 7 migrated the populated database"
    );
    drop(db);
    assert_eq!(fs::read(r20c_marker(app)).unwrap(), b"", "marker bound");
    r20c_assert_copied_first(&ctx);
}

/// Review of round 20g (takeover.rs 2889): Step 9 publishes `Done` only for the file
/// Step 7 migrated. A copy put at the path after the migration is another file.
///
/// Unix only: Windows refuses the rename over a database file in use.
#[cfg(all(unix, feature = "fault-injection"))]
#[test]
fn r20h_d_done_is_refused_when_the_migrated_database_was_replaced() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbReplacedBeforeDone);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail.contains("changed after Step 7 migrated it"),
        "{out:?}"
    );
}

/// Review of round 20g (takeover.rs 912): a Desktop 1.x pairing file is refused with or
/// without `config.json`, never treated as a fresh folder.
#[test]
fn r20h_e_a_1x_pairing_file_without_config_is_refused() {
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    fs::write(app.join(".upstream_worker_key"), b"legacy").unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    let report = run_preflight(&ctx);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.code == "desktop_1x_unsupported"),
        "{report:?}"
    );
    let out = run_takeover_ctx(&ctx).unwrap();
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "desktop_1x", "{out:?}");
    assert!(!app.join("config.json").exists());
}

/// Cross-check of round 20h: a database admitted only because it was empty is checked
/// again before `Done`, not only under the migration's writer lock. A writer that adds a
/// row in place after the migration gets a refusal, never `Done`.
#[cfg(feature = "fault-injection")]
#[test]
fn r20h_f_rows_added_after_migration_refuse_done() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let admitted_empty = |fault: TakeoverFault| {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path();
        r20c_legacy(app);
        fs::create_dir_all(app.join("data")).unwrap();
        let ctx = test_ctx(app, None, &env, &kc, &helper);
        // An earlier run created the empty database and left the marker pending.
        let out = r20d_run(&ctx, TakeoverFault::AccountsDbCreatedStopsAfterMark);
        assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
        (r20d_run(&ctx, fault), tmp)
    };

    let (out, _tmp) = admitted_empty(TakeoverFault::AccountsDbRowAddedBeforeDone);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");
    assert_eq!(out.reason, "corrupt_backup", "{out:?}");
    assert!(
        out.detail
            .contains("rows were added after Step 7 migrated it"),
        "{out:?}"
    );

    // Control: the same retry with no writer reaches Done.
    let (out, _tmp) = admitted_empty(TakeoverFault::None);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated, "{out:?}");
}

/// Re-check of round 20i: Step 9 holds SQLite's writer lock on an admitted-empty
/// database from its row check until `Done` is written. A writer that tries to add a row
/// in between is turned away (busy), so `Done` never covers a row the backup lacks. Once
/// `Done` is written the lock is released and the database takes writes again.
#[cfg(feature = "fault-injection")]
#[test]
fn r20h_g_a_writer_blocked_until_done() {
    use cashpilot_desktop_runtime::takeover::TakeoverFault;
    let env = BTreeMap::new();
    let kc = FakeKeychain::default();
    let helper = FakeHelper::default();
    let tmp = TempDir::new().unwrap();
    let app = tmp.path();
    r20c_legacy(app);
    fs::create_dir_all(app.join("data")).unwrap();
    let ctx = test_ctx(app, None, &env, &kc, &helper);
    // An earlier run created the empty database and left the marker pending.
    let out = r20d_run(&ctx, TakeoverFault::AccountsDbCreatedStopsAfterMark);
    assert_eq!(out.state, TakeoverState::Refused, "{out:?}");

    let out = r20d_run(&ctx, TakeoverFault::AccountsDbWriteWhileDoneIsPublished);
    assert_eq!(out.state, TakeoverState::Done, "{out:?}");
    assert!(out.migrated, "{out:?}");
    let db = rusqlite::Connection::open(app.join("data").join(DATABASE_NAME)).unwrap();
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "a write landed while Done was published");
    // The lock is released after Done.
    db.busy_timeout(std::time::Duration::ZERO).unwrap();
    db.execute(
        "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('p',2,'USD','then')",
        [],
    )
    .unwrap();
}
