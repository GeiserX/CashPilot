//! A command line that is not UTF-8 gets the usage error, never a panic.
use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-worker");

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
    assert!(text.contains("usage: cashpilot-worker check"), "{text}");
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

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cashpilot-worker"))
}

fn run_raw(args: &[OsString]) -> (Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("cashpilot-cli-{}", std::process::id()));
    let out = Command::new(worker_bin())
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
fn bad_utf8() -> OsString {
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
    let (code, text) = run_raw(&["check".into(), bad_utf8()]);
    assert_eq!(code, Some(64), "{text}");
    assert!(text.contains("usage: cashpilot-worker check"), "{text}");
}

#[test]
fn a_bad_option_before_an_argument_that_is_not_utf8_is_a_usage_error() {
    let (code, text) = run_raw(&[
        "--disposable".into(),
        "--unknown".into(),
        "x".into(),
        bad_utf8(),
    ]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("usage: --disposable"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn policy_render_ha_profile_writes_narrowed_policy_and_release_digest() {
    let dir = tempfile::tempdir().unwrap();
    let digest_out = Command::new(worker_bin())
        .args(["policy", "digest"])
        .output()
        .unwrap();
    assert!(digest_out.status.success());
    let expected_digest = String::from_utf8(digest_out.stdout).unwrap();
    let expected_digest = expected_digest.trim();
    assert_eq!(expected_digest.len(), 16);

    let render_out = Command::new(worker_bin())
        .args([
            "policy",
            "render",
            "--profile",
            "ha",
            "--out",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        render_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&render_out.stderr)
    );

    let yaml = fs::read_to_string(dir.path().join("sockguard.yaml")).unwrap();
    assert!(yaml.contains("  socket_gid: 1001\n"));
    assert!(yaml.contains("    allowed_devices: [/dev/net/tun]\n"));
    assert!(yaml.contains("    allowed_device_requests: []\n"));
    assert!(!yaml.contains("/dev/ttyUSB0"));

    let written_digest = fs::read_to_string(dir.path().join("policy.digest")).unwrap();
    assert_eq!(written_digest.trim(), expected_digest);
}

#[test]
fn policy_render_unraid_stderr_prints_yaml_and_fingerprint() {
    let out = Command::new(worker_bin())
        .args(["policy", "render", "--unraid-stderr"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stdout.contains("listen:\n  socket: /run/cashpilot-docker/docker.sock\n"));
    assert!(stderr.starts_with("Proxy policy fingerprint: "));
}

#[test]
fn policy_compose_patch_roundtrips_shipped_compose() {
    let compose = fs::read_to_string(repo_root().join("docker-compose.yml")).unwrap();
    let mut child = Command::new(worker_bin())
        .args(["policy", "compose-patch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(compose.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), compose);
}

#[test]
fn migrate_owners_exits_nonzero_with_gate_message() {
    let out = Command::new(worker_bin())
        .args(["migrate-owners", "--dry-run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains(
            "migrate-owners is not implemented in this build yet; your volumes were not changed"
        ),
        "unexpected stderr: {stderr:?}"
    );
}

/// Lead requirement: `migrate-owners` must exit non-zero with the honest unimplemented message.
#[test]
fn migrate_owners_exits_nonzero_with_honest_message() {
    let output = Command::new(BIN)
        .arg("migrate-owners")
        .output()
        .expect("run cashpilot-worker migrate-owners");

    assert!(
        !output.status.success(),
        "migrate-owners must exit non-zero, got {:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "migrate-owners is not implemented in this build yet; your volumes were not changed"
        ),
        "unexpected stderr: {stderr}"
    );
}

/// N5: A bare worker start prints usage and leaves `CASHPILOT_DATA_DIR` completely untouched.
#[test]
fn bare_start_prints_usage_and_leaves_data_dir_byte_equal() {
    let dir = std::env::temp_dir().join(format!(
        "cashpilot-worker-bare-start-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let data_dir = dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let sentinel = data_dir.join(".worker_key");
    fs::write(&sentinel, b"orig-worker-key").unwrap();

    let out = Command::new(BIN)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage: cashpilot-worker"), "{stderr}");
    // Directory entries and contents are byte-equal (no backups/, no .migrate.lock, no .worker_id)
    let mut names: Vec<String> = fs::read_dir(&data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec![".worker_key"]);
    assert_eq!(fs::read(&sentinel).unwrap(), b"orig-worker-key");
    let _ = fs::remove_dir_all(&dir);
}

/// F6 (audit-23 P2): `cashpilot-worker restore-backup` must redact credential-shaped
/// `CASHPILOT_DATA_DIR` components on both stdout and stderr.
#[cfg(unix)]
#[test]
fn f6_restore_backup_cli_redacts_credential_shaped_data_dir() {
    let marker = ["synth", "cred", "9922"].join("-");
    let cred_dir_name = format!("u:{marker}@host-data");
    let root = std::env::temp_dir().join(format!("cashpilot-worker-redact-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join(&cred_dir_name);
    fs::create_dir_all(&data_dir).unwrap();

    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join("note.txt"), b"").unwrap();
    let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();

    // 1. Error path (stderr): `.restore-in-progress` embeds the data_dir path in Display.
    fs::write(data_dir.join(".restore-in-progress"), b"stale").unwrap();
    let err_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(!err_out.status.success());
    let stderr = String::from_utf8_lossy(&err_out.stderr);
    assert!(
        stderr.contains("a previous restore-backup did not finish"),
        "restore must reach the marker error, with only its path redacted: {stderr}"
    );
    assert!(
        !stderr.contains(&marker),
        "stderr leaked credential-shaped data_dir: {stderr}"
    );

    // 2. Success path (stdout).
    fs::remove_file(data_dir.join(".restore-in-progress")).unwrap();
    let ok_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "expected worker restore-backup success, stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(
        !stdout.contains(&marker),
        "stdout leaked credential-shaped data_dir: {stdout}"
    );
    assert!(stdout.contains("<address hidden>"), "{stdout}");
    let _ = fs::remove_dir_all(&root);
}

/// The worker's restore output tells the true state of `.restore_unfinished`: kept when a live
/// record exists, not restored when there is none.
#[test]
fn restore_backup_reports_the_true_restore_record_state() {
    let root = std::env::temp_dir().join(format!("cashpilot-worker-record-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join(".restore_unfinished"), b"hello-v3").unwrap();
    let record_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{".restore_unfinished":"{record_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    let restore = || {
        let out = Command::new(BIN)
            .args(["restore-backup", "pre-4.0.0"])
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let stdout = restore();
    assert!(
        stdout.contains("Did not restore .restore_unfinished"),
        "{stdout}"
    );
    assert!(!stdout.contains("Kept the live"), "{stdout}");
    assert!(!data_dir.join(".restore_unfinished").exists());

    fs::write(data_dir.join(".restore_unfinished"), b"slug vol:n\n").unwrap();
    let stdout = restore();
    assert!(
        stdout.contains("Kept the live .restore_unfinished"),
        "{stdout}"
    );
    assert_eq!(
        fs::read(data_dir.join(".restore_unfinished")).unwrap(),
        b"slug vol:n\n"
    );
    let _ = fs::remove_dir_all(&root);
}

/// CodeRabbit (#1451, round 2): the worker restore keeps the live LAN-fence stop record and
/// says why, and marks the snapshot as restored so the next start takes a fresh one.
#[test]
fn restore_backup_keeps_docker_records_and_marks_the_snapshot_restored() {
    let root = std::env::temp_dir().join(format!("cashpilot-worker-fence-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join(".fence_gated_stopped"), b"hello-v3").unwrap();
    let record_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{".fence_gated_stopped":"{record_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    fs::write(data_dir.join(".fence_gated_stopped"), b"node-b\n").unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(
            "Kept the live .fence_gated_stopped: it records the current Docker containers"
        ),
        "{stdout}"
    );
    assert_eq!(
        fs::read(data_dir.join(".fence_gated_stopped")).unwrap(),
        b"node-b\n"
    );
    assert!(data_dir.join("backups").join(".restored").is_file());
    let _ = fs::remove_dir_all(&root);
}

/// Round 3 review (finding 6): restoring a numbered archive names the folder the operator
/// chose, not the base label its unchanged manifest still carries.
#[test]
fn restore_backup_names_the_restored_archive_folder() {
    let root =
        std::env::temp_dir().join(format!("cashpilot-worker-archive-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0-1");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join("note.txt"), b"hello-v3").unwrap();
    let note_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0-1"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("Restored worker backup 'pre-4.0.0-1'"),
        "{stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}
