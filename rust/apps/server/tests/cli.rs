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
        !stderr.contains("checksum mismatch") && stderr.contains("hidden"),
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
