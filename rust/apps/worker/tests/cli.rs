//! A command line that is not UTF-8 gets the usage error, never a panic.
use std::{ffi::OsString, fs, process::Command};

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
