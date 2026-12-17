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
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{digest}"}},"sqlite_files":[],"source_db_present":false}}"#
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
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false}}"#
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
            r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}","{key_name}":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false}}"#
        );
        std::fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
        data_dir
    };
    let external = root.join("secrets");
    std::fs::create_dir_all(&external).unwrap();
    let key_file = external.join("key.txt");
    std::fs::write(&key_file, b"external").unwrap();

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
            r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}","{key_name}":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false}}"#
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
