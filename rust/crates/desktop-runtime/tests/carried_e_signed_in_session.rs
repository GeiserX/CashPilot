//! CARRIED E (plan/CARRIED.md row E): Windows Credential Manager error 1312
//! (`ERROR_NO_SUCH_LOGON_SESSION`) reaches takeover and the upgrade preflight as its
//! own "needs a signed-in session" outcome. It is never reported as an unreadable key
//! and never leads to a new key. Every other key error keeps its existing outcome.

use cashpilot_desktop_runtime::crypto::MasterKey;
use cashpilot_desktop_runtime::helper::{HelperManager, HelperStatus};
use cashpilot_desktop_runtime::keychain::{
    FALLBACK_MASTER_KEY, KeyOrigin, KeychainBackend, KeychainError, NEEDS_SIGNED_IN_SESSION,
    Secret, resolve_master_key, windows_cred_read_via,
};
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    self, CallerRole, Clock, HelperRegistrar, ProcProbe, ProcessTable, RewriteResult, StopSignal,
    TakeoverContext, TakeoverState,
};
use cashpilot_desktop_runtime::upgrade::{UpgradeContext, run_preflight};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

/// A Windows Credential Manager whose `CredReadW` fails with `code`, read through the
/// production seam `windows_cred_read_via`.
struct CredReadFails {
    code: u32,
    sets: AtomicUsize,
}

impl CredReadFails {
    fn new(code: u32) -> Self {
        Self {
            code,
            sets: AtomicUsize::new(0),
        }
    }
}

impl KeychainBackend for CredReadFails {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        windows_cred_read_via(service, account, |_| Err(self.code))
    }
    fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
        self.sets.fetch_add(1, Ordering::SeqCst);
        Err(KeychainError::LockedOrDenied("write refused".to_owned()))
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
        Ok(())
    }
    fn is_always_present(&self) -> bool {
        true
    }
}

struct EmptyProcs;
impl ProcessTable for EmptyProcs {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
    fn probe(&self, _: u32) -> ProcProbe {
        ProcProbe::Gone
    }
    fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
        Ok(())
    }
}

struct NoReg;
impl HelperRegistrar for NoReg {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
        Ok(RewriteResult::Unchanged)
    }
}

struct NoHelper;
impl HelperManager for NoHelper {
    fn status(&self) -> Result<HelperStatus, String> {
        Ok(HelperStatus::default())
    }
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }
    fn uninstall(&self) -> Result<(), String> {
        Ok(())
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        Ok(())
    }
}

struct FixedClock;
impl Clock for FixedClock {
    fn now_rfc3339(&self) -> String {
        "2026-12-20T03:00:00Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        1_800_000_000_000
    }
    fn sleep(&self, _: std::time::Duration) {}
}

/// A 3.x install with only `config.json`, so the key check runs before anything
/// else and with no database.
fn config_only_install() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("config.json"), r#"{"mode":"lead"}"#).unwrap();
    tmp
}

fn takeover_outcome(app_dir: &Path, kc: &dyn KeychainBackend) -> (TakeoverState, String, String) {
    let env = BTreeMap::new();
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        app_dir,
        None,
        &env,
        300,
        Some(1),
        "/usr/local/bin/cashpilot-desktop",
        5000,
        &EmptyProcs,
        &NoReg,
        kc,
        &FixedClock,
    );
    let out = takeover::run(&ctx).unwrap();
    (out.state, out.reason, out.detail)
}

/// The key-check finding of the upgrade preflight. Other refusals of a bare
/// `config.json` install (such as `backup_missing`) are left out.
const KEY_FINDING_CODES: [&str; 3] = [
    NEEDS_SIGNED_IN_SESSION,
    "keychain_unavailable_or_locked",
    "master_key_unreadable",
];

/// A 3.x install (`config.json` and a valid `data/.client_id`). It is not a legacy
/// install, so the preflight needs no pre-3.0.0 backup and reaches the key check.
fn install_3x() -> TempDir {
    let tmp = config_only_install();
    fs::create_dir_all(tmp.path().join("data")).unwrap();
    let id = format!("{:08x}-0000-4000-8000-{:012x}", 1, 1);
    fs::write(
        tmp.path().join("data").join(".client_id"),
        format!(r#"{{"id":"{id}","merged":true}}"#),
    )
    .unwrap();
    tmp
}

/// Run the upgrade preflight on a fresh 3.x install; returns the exit code, the key
/// finding's code and message, and the install (to check no key was written).
fn preflight_finding(kc: &dyn KeychainBackend) -> (u8, String, String, TempDir) {
    let tmp = install_3x();
    let app_dir = tmp.path();
    let env = BTreeMap::new();
    let ctx = UpgradeContext::new(
        app_dir,
        None,
        &env,
        kc,
        &NoHelper,
        "/usr/local/bin/cashpilot-desktop",
        "4.0.0",
        None,
        false,
    );
    let report = run_preflight(&ctx);
    let key: Vec<_> = report
        .findings
        .iter()
        .filter(|f| KEY_FINDING_CODES.contains(&f.code.as_str()))
        .collect();
    assert_eq!(key.len(), 1, "one key finding: {:?}", report.findings);
    assert_eq!(key[0].level, "refuse", "{:?}", key[0]);
    let (code, message) = (key[0].code.clone(), key[0].message.clone());
    (report.exit_code, code, message, tmp)
}

#[test]
fn credential_manager_1312_is_needs_a_signed_in_session_in_takeover_and_upgrade() {
    let tmp = config_only_install();
    let kc = CredReadFails::new(1312);

    let (state, reason, detail) = takeover_outcome(tmp.path(), &kc);
    assert_eq!(state, TakeoverState::Refused);
    assert_eq!(reason, NEEDS_SIGNED_IN_SESSION);
    assert_eq!(reason, "needs_signed_in_session");
    assert!(
        detail.contains("needs a signed-in Windows session"),
        "{detail}"
    );
    assert!(!detail.contains("unreadable"), "{detail}");

    let (exit_code, code, message, pre) = preflight_finding(&kc);
    assert_eq!(exit_code, 1);
    assert_eq!(code, "needs_signed_in_session");
    assert!(
        message.contains("needs a signed-in Windows session"),
        "{message}"
    );
    assert!(!message.contains("unreadable"), "{message}");

    // Never a new key: nothing written to the keychain or the fallback file.
    assert_eq!(kc.sets.load(Ordering::SeqCst), 0);
    assert!(!tmp.path().join(FALLBACK_MASTER_KEY).exists());
    assert!(!pre.path().join(FALLBACK_MASTER_KEY).exists());
}

#[test]
fn other_credential_manager_errors_keep_their_existing_outcomes() {
    // 13120 contains "1312" but is not error 1312: it stays a locked/denied keychain.
    for code in [5u32, 13120] {
        let tmp = config_only_install();
        let kc = CredReadFails::new(code);
        let (state, reason, _) = takeover_outcome(tmp.path(), &kc);
        assert_eq!(state, TakeoverState::Refused, "code {code}");
        assert_eq!(reason, "key_unreadable", "code {code}");
        let (exit_code, finding, _, pre) = preflight_finding(&kc);
        assert_eq!(exit_code, 1);
        assert_eq!(finding, "keychain_unavailable_or_locked", "code {code}");
        assert_eq!(kc.sets.load(Ordering::SeqCst), 0);
        assert!(!tmp.path().join(FALLBACK_MASTER_KEY).exists());
        assert!(!pre.path().join(FALLBACK_MASTER_KEY).exists());
    }
}

#[test]
fn a_fallback_key_file_still_wins_over_1312() {
    // Go MasterKey reads .credential_key before it looks at the keychain error
    // (internal/config/config.go:641-656).
    let tmp = TempDir::new().unwrap();
    let key = MasterKey::generate().unwrap();
    fs::write(tmp.path().join(FALLBACK_MASTER_KEY), key.to_base64()).unwrap();
    let kc = CredReadFails::new(1312);
    let resolved = resolve_master_key(&kc, tmp.path(), false, true).unwrap();
    assert_eq!(resolved.origin, KeyOrigin::FallbackFile);
    assert_eq!(resolved.key.as_bytes(), key.as_bytes());
}
