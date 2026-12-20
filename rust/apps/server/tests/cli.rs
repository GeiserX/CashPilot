//! A command line that is not UTF-8 gets the usage error, never a panic.
use std::{ffi::OsString, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-server");

fn run(args: &[OsString]) -> (Option<i32>, String) {
    // Folders that do not exist: check warns and goes on.
    let dir = std::env::temp_dir().join(format!("cashpilot-cli-{}", std::process::id()));
    let out = Command::new(BIN)
        .args(args)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", dir.join("data"))
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

fn run_with_captcha(args: &[OsString], keys: &[(&str, String)]) -> (Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("cashpilot-captcha-cli-{}", std::process::id()));
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", dir.join("data"))
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .env("CASHPILOT_CAPTCHA_PROVIDER", "turnstile");
    for (name, value) in keys {
        cmd.env(name, value);
    }
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

fn both_keys() -> Vec<(&'static str, String)> {
    vec![
        (
            "CASHPILOT_CAPTCHA_SITE_KEY",
            ["site", "-", "runtime", "-", "key"].concat(),
        ),
        (
            "CASHPILOT_CAPTCHA_SECRET_KEY",
            ["secret", "-", "runtime", "-", "key"].concat(),
        ),
    ]
}

/// "x" and one unit that is not text: a 0xFF byte on Unix, and an unpaired
/// surrogate on Windows, whose command line is UTF-16.
fn bad() -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(b"x\xff".to_vec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[u16::from(b'x'), 0xD800])
    }
}

#[test]
fn check_with_an_argument_that_is_not_utf8_is_a_usage_error() {
    let (code, text) = run(&["check".into(), bad()]);
    assert_eq!(code, Some(64), "{text}");
    assert!(text.contains("usage: cashpilot-server check"), "{text}");
}

// The CAPTCHA is ported (app/captcha.py), so a working setting passes check.
#[test]
fn check_accepts_configured_captcha() {
    let (code, text) = run_with_captcha(&["check".into()], &both_keys());
    assert_ne!(code, Some(1), "{text}");
    assert!(!text.contains("not supported yet"), "{text}");
    assert!(!text.contains("CASHPILOT_CAPTCHA_SITE_KEY: "), "{text}");
    assert!(!text.contains("CASHPILOT_CAPTCHA_SECRET_KEY: "), "{text}");
}

// check reads the provider through the settings parse, and a provider
// without a key is still refused there (app/captcha.py:load_config).
#[test]
fn check_sees_the_provider_from_settings_and_refuses_a_missing_key() {
    let keys = &both_keys()[..1];
    let (code, text) = run_with_captcha(&["check".into()], keys);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("CASHPILOT_CAPTCHA_SECRET_KEY: expected a secret key"),
        "{text}"
    );
    let keys = &both_keys()[1..];
    let (code, text) = run_with_captcha(&["check".into()], keys);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("CASHPILOT_CAPTCHA_SITE_KEY: expected a site key"),
        "{text}"
    );
}

// An example key cannot work, so 3.x refuses it at startup; check does too.
#[test]
fn check_refuses_a_placeholder_key() {
    let mut keys = both_keys();
    keys[0].1 = "<your site key>".into();
    let (code, text) = run_with_captcha(&["check".into()], &keys);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("CASHPILOT_CAPTCHA_SITE_KEY: still an example value"),
        "{text}"
    );
}

// The disposable parser rejects the unknown option before it reaches the
// argument that is not UTF-8, as it did before check existed.
#[test]
fn a_bad_option_before_an_argument_that_is_not_utf8_is_a_usage_error() {
    let (code, text) = run(&["--disposable".into(), "--unknown".into(), "x".into(), bad()]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("usage: --disposable"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
}

/// N5: A bare server start prints usage and leaves `CASHPILOT_DATA_DIR` completely untouched.
#[test]
fn bare_start_prints_usage_and_leaves_data_dir_byte_equal() {
    let dir = std::env::temp_dir().join(format!(
        "cashpilot-server-bare-start-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let data_dir = dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let sentinel = data_dir.join("cashpilot.db");
    std::fs::write(&sentinel, b"untouched-sentinel-bytes").unwrap();

    let out = Command::new(BIN)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage: cashpilot-server"), "{stderr}");
    let mut names: Vec<String> = std::fs::read_dir(&data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["cashpilot.db"]);
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"untouched-sentinel-bytes"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// F6 (audit-23 P2): `cashpilot-server restore-backup` must redact credential-shaped
/// `CASHPILOT_DATA_DIR` components on both stdout and stderr.
#[cfg(unix)]
#[test]
fn f6_restore_backup_cli_redacts_credential_shaped_data_dir() {
    let marker = ["synth", "cred", "9921"].join("-");
    let cred_dir_name = format!("u:{marker}@host-data");
    let root = std::env::temp_dir().join(format!("cashpilot-server-redact-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join(&cred_dir_name);
    std::fs::create_dir_all(&data_dir).unwrap();

    // 1. Error path (stderr): `.restore-in-progress` embeds the data_dir path in Display.
    std::fs::write(data_dir.join(".restore-in-progress"), b"stale").unwrap();
    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    std::fs::create_dir_all(&backup_dir).unwrap();
    let payload = b"hello-v3";
    std::fs::write(backup_dir.join("note.txt"), payload).unwrap();
    let digest = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{digest}"}},"sqlite_files":[],"source_db_present":false,"role":"server"}}"#
    );
    std::fs::write(backup_dir.join("manifest.json"), manifest).unwrap();

    let err_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(!err_out.status.success());
    let stderr = String::from_utf8_lossy(&err_out.stderr);
    assert!(
        !stderr.contains("checksum mismatch")
            && stderr.contains("hidden")
            && stderr.contains("a previous restore-backup did not finish"),
        "restore must pass the hash check and reach the marker error, whose path is redacted: {stderr}"
    );
    assert!(
        !stderr.contains(&marker),
        "stderr leaked credential-shaped data_dir: {stderr}"
    );

    // 2. Success path (stdout): remove marker, compute real hash via restore, check stdout.
    std::fs::remove_file(data_dir.join(".restore-in-progress")).unwrap();
    // Write a valid empty-file manifest? restore_backup requires non-empty; compute SHA-256 of "" (e3b0c44...).
    std::fs::write(backup_dir.join("note.txt"), b"").unwrap();
    let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let valid_manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"server"}}"#
    );
    std::fs::write(backup_dir.join("manifest.json"), valid_manifest).unwrap();

    let ok_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "expected restore-backup success, stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(
        !stdout.contains(&marker),
        "stdout leaked credential-shaped data_dir: {stdout}"
    );
    assert!(stdout.contains("<address hidden>"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit (#1451): when `CASHPILOT_ENCRYPTION_KEY_FILE` points outside the data directory,
/// `restore-backup` must not write the snapshot's `.fernet_key` back into the live directory,
/// and must say so. Control: without an external key file the key is restored.
#[test]
fn restore_backup_skips_fernet_key_when_key_file_is_external() {
    let root = std::env::temp_dir().join(format!("cashpilot-server-extkey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let setup = |name: &str| {
        let data_dir = root.join(name);
        let backup_dir = data_dir.join("backups").join("pre-4.0.0");
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(backup_dir.join("note.txt"), b"hello-v3").unwrap();
        std::fs::write(backup_dir.join(".fernet_key"), b"").unwrap();
        let note_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
        let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let key_name = ".fernet_key";
        let manifest = format!(
            r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}","{key_name}":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"server"}}"#
        );
        std::fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
        data_dir
    };
    let external = root.join("secrets");
    std::fs::create_dir_all(&external).unwrap();
    let key_file = external.join("key.txt");
    let valid_key = cashpilot_store_server::FernetKey::generate().unwrap();
    std::fs::write(&key_file, valid_key.as_base64()).unwrap();

    let data_dir = setup("external");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &key_file)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !data_dir.join(".fernet_key").exists(),
        "external key: the live .fernet_key must stay absent"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"hello-v3"
    );
    assert!(stdout.contains("Skipped .fernet_key"), "{stdout}");

    // A key file inside the data directory is not external: the key is restored.
    let data_dir = setup("inside");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env(
            "CASHPILOT_ENCRYPTION_KEY_FILE",
            data_dir.join(".fernet_key"),
        )
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(data_dir.join(".fernet_key").is_file());

    // Control: no key file configured restores the key too.
    let data_dir = setup("none");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(data_dir.join(".fernet_key").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit (#1451, round 2 architecture Minor): an operator who supplies the key only
/// through `CASHPILOT_ENCRYPTION_KEY` and deleted the data folder's copy keeps that choice
/// after `restore-backup`: the snapshot's `.fernet_key` is not written back, and the output
/// says so. Control: with a live copy, the key is restored as before.
#[test]
fn restore_backup_keeps_an_environment_only_key_out_of_the_data_dir() {
    let root = std::env::temp_dir().join(format!("cashpilot-server-envkey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let setup = |name: &str| {
        let data_dir = root.join(name);
        let backup_dir = data_dir.join("backups").join("pre-4.0.0");
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(backup_dir.join("note.txt"), b"hello-v3").unwrap();
        std::fs::write(backup_dir.join(".fernet_key"), b"").unwrap();
        let note_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
        let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let key_name = ".fernet_key";
        let manifest = format!(
            r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}","{key_name}":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"server"}}"#
        );
        std::fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
        data_dir
    };
    // A valid Fernet key: 32 zero bytes in urlsafe base64.
    let env_key = "A".repeat(43) + "=";

    let data_dir = setup("env-only");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", &env_key)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !data_dir.join(".fernet_key").exists(),
        "environment-only key: no copy may appear in the data directory"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"hello-v3"
    );
    assert!(stdout.contains("Skipped .fernet_key"), "{stdout}");

    // Control: with a live copy the operator has not chosen environment-only storage.
    let data_dir = setup("live-copy");
    std::fs::write(data_dir.join(".fernet_key"), b"live").unwrap();
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", &env_key)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(std::fs::read(data_dir.join(".fernet_key")).unwrap(), b"");

    // Round 3 review (blocker 3): a key file setting that names the data folder's own key,
    // beside the same valid key in the environment, selects that file: the key is restored,
    // or the next start would refuse on the missing file.
    let data_dir = setup("file-and-env");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env(
            "CASHPILOT_ENCRYPTION_KEY_FILE",
            data_dir.join(".fernet_key"),
        )
        .env("CASHPILOT_ENCRYPTION_KEY", &env_key)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(data_dir.join(".fernet_key").is_file(), "{stdout}");
    assert!(!stdout.contains("Skipped .fernet_key"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn r5_offline_restore_preserves_env_only_key_separation() {
    let root = std::env::temp_dir().join(format!("cashpilot-r5-offline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let env_key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();

    // Start 4.0 with a local `.fernet_key` so `backups/pre-4.0.0/` captures it.
    std::fs::write(data_dir.join(".fernet_key"), &env_key).unwrap();
    let (store, _) = cashpilot_store_server::ServerStore::open(
        &data_dir,
        cashpilot_store_server::OpenOptions::default(),
    )
    .unwrap();
    drop(store);
    assert!(
        data_dir
            .join("backups")
            .join("pre-4.0.0")
            .join(".fernet_key")
            .is_file()
    );

    // Operator moves the key to CASHPILOT_ENCRYPTION_KEY and removes `/data/.fernet_key`.
    std::fs::remove_file(data_dir.join(".fernet_key")).unwrap();
    let (store, _) = cashpilot_store_server::ServerStore::open(
        &data_dir,
        cashpilot_store_server::OpenOptions {
            key_env: Some(&env_key),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    // Offline rollback outside `infisical run` (no key env vars passed to `restore-backup`).
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        !data_dir.join(".fernet_key").exists(),
        "offline restore must keep .fernet_key absent under recorded env-only policy: {stdout}"
    );
    assert!(stdout.contains("Skipped .fernet_key"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn r5_restore_skips_custom_named_key_copy() {
    let root = std::env::temp_dir().join(format!("cashpilot-r5-custom-key-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();

    // Snapshot holds `key.txt` (from an upgrade where CASHPILOT_ENCRYPTION_KEY_FILE=/data/key.txt)
    // and a non-key file `note.txt`.
    std::fs::write(data_dir.join("key.txt"), &key).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    // Operator moves the key outside `/data` and removes `/data/key.txt`.
    let external_key = root.join("external.key");
    std::fs::write(&external_key, &key).unwrap();
    std::fs::remove_file(data_dir.join("key.txt")).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &external_key)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        !data_dir.join("key.txt").exists(),
        "restore must not write custom-named key copy back into /data: {stdout}"
    );
    assert!(stdout.contains("Skipped key.txt"), "{stdout}");
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v3-note"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// CodeRabbit (#1451, round 6, security 4960642948): if `CASHPILOT_ENCRYPTION_KEY_FILE` points
/// outside the data directory but cannot be read or does not contain a valid Fernet key,
/// `restore-backup` must fail BEFORE staging rather than silently writing custom-named key copies
/// from the snapshot back beside the database.
#[test]
fn r6_restore_refuses_unreadable_or_invalid_external_key_file_before_staging() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r6-bad-extkey-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let secrets_dir = root.join("secrets");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&secrets_dir).unwrap();

    let key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    std::fs::write(data_dir.join("custom_key.txt"), &key).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    std::fs::remove_file(data_dir.join("custom_key.txt")).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();

    // 1. Missing external key file whose parent resolves outside data_dir.
    let missing_key = secrets_dir.join("missing.key");
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &missing_key)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "missing external key file must fail restore before staging"
    );
    assert!(
        stderr.contains("CASHPILOT_ENCRYPTION_KEY_FILE") && stderr.contains("unset"),
        "stderr must mention CASHPILOT_ENCRYPTION_KEY_FILE and next step: {stderr}"
    );
    assert!(
        !data_dir.join("custom_key.txt").exists(),
        "custom_key.txt must not be restored when external key file is missing"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v4-note",
        "live files must be untouched when restore refuses before staging"
    );

    // 2. Missing external key file whose parent folder is also missing (e.g. /run/secrets/...
    // in a container started without the secret mount). Must refuse fail-closed before staging.
    let missing_parent_key = root
        .join("missing_run")
        .join("secrets")
        .join("cashpilot_encryption_key");
    let out_missing_parent = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &missing_parent_key)
        .output()
        .unwrap();
    let stderr_missing_parent = String::from_utf8_lossy(&out_missing_parent.stderr);
    assert!(
        !out_missing_parent.status.success(),
        "external key file with missing parent folder must fail restore before staging"
    );
    assert!(
        stderr_missing_parent.contains("CASHPILOT_ENCRYPTION_KEY_FILE")
            && stderr_missing_parent.contains("unset"),
        "stderr must mention CASHPILOT_ENCRYPTION_KEY_FILE and next step: {stderr_missing_parent}"
    );
    assert!(
        !data_dir.join("custom_key.txt").exists(),
        "custom_key.txt must not be restored when external key file parent is missing"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v4-note",
        "live files must be untouched when restore refuses missing parent before staging"
    );

    // 3. Unparseable external key file.
    let invalid_key = secrets_dir.join("invalid.key");
    std::fs::write(&invalid_key, b"not-a-valid-fernet-key").unwrap();
    let out2 = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &invalid_key)
        .output()
        .unwrap();
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        !out2.status.success(),
        "invalid external key file must fail restore before staging"
    );
    assert!(
        stderr2.contains("valid Fernet key"),
        "stderr must report invalid Fernet key: {stderr2}"
    );
    assert!(
        !data_dir.join("custom_key.txt").exists(),
        "custom_key.txt must not be restored when external key file is invalid"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Round 5 review N1: an invalid `CASHPILOT_ENCRYPTION_KEY` must not override a recorded
/// `backups/.key_policy` and silently restore `.fernet_key` back into `/data`.
#[test]
fn r6_invalid_env_key_refuses_when_recorded_policy_exists() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r6-bad-envkey-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    std::fs::write(data_dir.join(".fernet_key"), &key).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    std::fs::remove_file(data_dir.join(".fernet_key")).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();
    std::fs::write(
        data_dir
            .join("backups")
            .join(cashpilot_store_server::KEY_POLICY_FILENAME),
        b"environment-only\n",
    )
    .unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", "garbage")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "invalid CASHPILOT_ENCRYPTION_KEY with recorded policy must refuse restore"
    );
    assert!(
        stderr.contains("CASHPILOT_ENCRYPTION_KEY") && stderr.contains(".key_policy"),
        "stderr must explain the conflict with recorded key policy: {stderr}"
    );
    assert!(
        !data_dir.join(".fernet_key").exists(),
        ".fernet_key must not be written back when invalid env key conflicts with recorded policy"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v4-note",
        "live files must stay untouched when restore refuses"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Round 9 (Minor, fernet.rs:721): offline restore must stop before staging when
/// `backups/.key_policy` exists but cannot be read (or is invalid/non-regular), instead of
/// falling back to no-policy and writing `.fernet_key` back into the data directory.
#[cfg(unix)]
#[test]
fn r9_offline_restore_refuses_unreadable_key_policy() {
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r9-unreadable-policy-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    std::fs::write(data_dir.join(".fernet_key"), &key).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    std::fs::remove_file(data_dir.join(".fernet_key")).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();
    let policy_path = data_dir
        .join("backups")
        .join(cashpilot_store_server::KEY_POLICY_FILENAME);
    std::fs::write(&policy_path, b"external-file\n").unwrap();
    std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    if std::fs::read(&policy_path).is_err() {
        let out = Command::new(BIN)
            .args(["restore-backup", "pre-4.0.0"])
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "unreadable .key_policy must stop offline restore before staging"
        );
        assert!(
            !data_dir.join(".fernet_key").exists(),
            "refused restore must not write .fernet_key back"
        );
        assert_eq!(
            std::fs::read(data_dir.join("note.txt")).unwrap(),
            b"v4-note",
            "refused restore must leave live files untouched"
        );
    }

    let _ = std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o600));
    let _ = std::fs::remove_dir_all(&root);
}

/// Round 9 (Minor, fernet.rs:736): a whitespace-only `.fernet_key` does not supply a usable key,
/// so environment-only restore with `CASHPILOT_ENCRYPTION_KEY` must still skip the snapshot's
/// `.fernet_key` instead of overwriting the blank file with the snapshot's key.
#[test]
fn r9_env_only_restore_skips_snapshot_key_when_live_key_is_blank() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r9-blank-key-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    std::fs::write(data_dir.join(".fernet_key"), &key).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    // Replace live .fernet_key with whitespace-only content and run with CASHPILOT_ENCRYPTION_KEY.
    std::fs::write(data_dir.join(".fernet_key"), "   \n").unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", &key)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(data_dir.join(".fernet_key")).unwrap(),
        "   \n",
        "snapshot .fernet_key must not overwrite blank live .fernet_key under env-only policy"
    );
    assert!(stdout.contains("Skipped .fernet_key"), "{stdout}");
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v3-note"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Round 9 (Arch Major): `cashpilot-server restore-backup` must refuse a worker snapshot.
#[test]
fn r9_server_cli_refuses_worker_snapshot() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r9-wrong-role-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    std::fs::write(data_dir.join(".worker_key"), b"wkey-snap").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::worker(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);
    std::fs::write(data_dir.join(".worker_key"), b"wkey-live").unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "cashpilot-server restore-backup must refuse a worker snapshot"
    );
    assert_eq!(
        std::fs::read(data_dir.join(".worker_key")).unwrap(),
        b"wkey-live",
        "refused cross-role restore must leave live files untouched"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Round 11 (Minor, main.rs:143-149): skip messages must not claim "the backup still holds its
/// copy" when a snapshot's `.fernet_key` is skipped by name without verifying it holds a valid
/// key (e.g. a whitespace-only or empty `.fernet_key`).
#[test]
fn r11_skip_messages_do_not_claim_backup_holds_key_copy() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r11-skip-msg-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let setup = |name: &str| {
        let data_dir = root.join(name);
        let backup_dir = data_dir.join("backups").join("pre-4.0.0");
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(backup_dir.join("note.txt"), b"hello-v3").unwrap();
        std::fs::write(backup_dir.join(".fernet_key"), b"").unwrap();
        let note_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
        let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let manifest = format!(
            r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}",".fernet_key":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"server"}}"#
        );
        std::fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
        data_dir
    };

    let valid_key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();

    // 1. KeyPolicy::ExternalFile
    let external = root.join("secrets");
    std::fs::create_dir_all(&external).unwrap();
    let key_file = external.join("key.txt");
    std::fs::write(&key_file, &valid_key).unwrap();
    let data_ext = setup("ext");
    let out_ext = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_ext)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &key_file)
        .output()
        .unwrap();
    let stdout_ext = String::from_utf8_lossy(&out_ext.stdout);
    assert!(out_ext.status.success(), "{stdout_ext}");
    assert!(stdout_ext.contains("Skipped .fernet_key"), "{stdout_ext}");
    assert!(
        !stdout_ext.contains("the backup still holds its copy"),
        "ExternalFile skip message must not claim the backup holds a key copy: {stdout_ext}"
    );

    // 2. KeyPolicy::EnvironmentOnly
    let data_env = setup("env");
    let out_env = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_env)
        .env("CASHPILOT_ENCRYPTION_KEY", &valid_key)
        .output()
        .unwrap();
    let stdout_env = String::from_utf8_lossy(&out_env.stdout);
    assert!(out_env.status.success(), "{stdout_env}");
    assert!(stdout_env.contains("Skipped .fernet_key"), "{stdout_env}");
    assert!(
        stdout_env.contains("no .fernet_key copy"),
        "EnvironmentOnly skip message must name .fernet_key specifically: {stdout_env}"
    );
    assert!(
        !stdout_env.contains("the backup still holds its copy"),
        "EnvironmentOnly skip message must not claim the backup holds a key copy: {stdout_env}"
    );

    // 3. KeyPolicy::Recorded
    let data_rec = setup("rec");
    std::fs::write(
        data_rec
            .join("backups")
            .join(cashpilot_store_server::KEY_POLICY_FILENAME),
        b"environment-only\n",
    )
    .unwrap();
    let out_rec = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_rec)
        .output()
        .unwrap();
    let stdout_rec = String::from_utf8_lossy(&out_rec.stdout);
    assert!(out_rec.status.success(), "{stdout_rec}");
    assert!(stdout_rec.contains("Skipped .fernet_key"), "{stdout_rec}");
    assert!(
        !stdout_rec.contains("the backup still holds its copy"),
        "Recorded skip message must not claim the backup holds a key copy: {stdout_rec}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// Round 11 (Minor, fernet.rs:792 / pre-staging symlink guard): when `data/.fernet_key` is a
/// dangling symlink to a missing `key.txt` inside `data/` and `CASHPILOT_ENCRYPTION_KEY` holds
/// key A while the snapshot contains `key.txt` (key B), `restore-backup` must refuse BEFORE
/// staging so `data/` stays untouched and key B is never installed.
#[cfg(unix)]
#[test]
fn r11_env_only_restore_refuses_dangling_fernet_key_symlink_targeting_restored_file() {
    let root = std::env::temp_dir().join(format!(
        "cashpilot-server-r11-dangling-link-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let key_a = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    let key_b = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();
    assert_ne!(key_a, key_b);

    // Snapshot holds key.txt (key B) and note.txt (v3-note).
    std::fs::write(data_dir.join("key.txt"), &key_b).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v3-note").unwrap();
    let lock = cashpilot_store_server::MigrateLock::try_acquire(&data_dir).unwrap();
    cashpilot_store_server::create_pre_upgrade_backup(
        &cashpilot_store_server::BackupSpec::server(&data_dir, "pre-4.0.0"),
        &lock,
    )
    .unwrap();
    drop(lock);

    // Live state: key.txt removed, note.txt advanced to v4-note, .fernet_key is a dangling
    // symlink to key.txt.
    std::fs::remove_file(data_dir.join("key.txt")).unwrap();
    std::fs::write(data_dir.join("note.txt"), b"v4-note").unwrap();
    std::os::unix::fs::symlink("key.txt", data_dir.join(".fernet_key")).unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", &key_a)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "restore must fail when dangling .fernet_key symlink targets a restored file"
    );
    assert!(
        stderr.contains(".fernet_key") && stderr.contains("key.txt"),
        "stderr must name .fernet_key and key.txt with actionable guidance: {stderr}"
    );
    assert!(
        !data_dir.join("key.txt").exists(),
        "refused restore must not create key.txt (key B)"
    );
    assert!(
        std::fs::symlink_metadata(data_dir.join(".fernet_key"))
            .unwrap()
            .file_type()
            .is_symlink()
            && !data_dir.join(".fernet_key").exists(),
        ".fernet_key must remain a dangling symlink"
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v4-note",
        "refused restore must leave live files untouched"
    );
    assert!(
        !data_dir.join(".restore-in-progress").exists(),
        "refused restore must not write .restore-in-progress"
    );
    assert!(
        std::fs::read_dir(&data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".restore.tmp")),
        "refused restore must not leave any .restore.tmp staging files"
    );

    // Control: a dangling .fernet_key symlink pointing outside data_dir is not materialized by
    // the restore, so EnvironmentOnly restore succeeds.
    std::fs::remove_file(data_dir.join(".fernet_key")).unwrap();
    std::os::unix::fs::symlink(
        root.join("outside-missing.key"),
        data_dir.join(".fernet_key"),
    )
    .unwrap();
    let ok_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_ENCRYPTION_KEY", &key_a)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "dangling symlink outside data_dir must not block restore: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert_eq!(
        std::fs::read(data_dir.join("note.txt")).unwrap(),
        b"v3-note"
    );
    let _ = std::fs::remove_dir_all(&root);
}
