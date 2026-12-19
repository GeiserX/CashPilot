use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cashpilot_store_server::{OpenOptions, SETUP_TOKEN_LOG_MARKER, ServerStore};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-server");

/// Proves that `cashpilot-server serve` opens `ServerStore` and keeps its process-lifetime
/// `MigrateLock` alive for the entire serve loop (no dropped `_store`).
#[test]
fn serve_keeps_server_store_and_process_lifetime_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = Command::new(BIN)
        .arg("serve")
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait for `serve` to register its signal handler and emit the setup-token announcement line.
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);
    let mut saw_marker = false;
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains(SETUP_TOKEN_LOG_MARKER) {
            saw_marker = true;
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("cashpilot-server serve exited early: {status}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_marker,
        "serve did not emit SETUP_TOKEN_LOG_MARKER before timeout"
    );
    let db_path = data_dir.join("cashpilot.db");
    assert!(db_path.exists(), "serve did not initialize cashpilot.db");

    // While `serve` is alive, a second `ServerStore::open` must fail to acquire the lock.
    let second = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        second.is_err(),
        "second ServerStore::open succeeded while `serve` was running — lock was dropped!"
    );

    // Stop the child process cleanly via SIGTERM (on Unix) and verify clean exit + lock release.
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "failed to send SIGTERM");
        let exit = child.wait().unwrap();
        assert!(
            exit.success(),
            "serve did not exit cleanly on SIGTERM: {exit:?}"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "reopen failed after serve exited: {reopened:?}"
    );
}

/// Finding 5: if a startup step fails, `cashpilot-server serve` must exit non-zero
/// promptly instead of idling forever waiting for a shutdown signal.
#[test]
fn serve_exits_non_zero_when_startup_step_fails() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    // Pre-initialize a valid store and install a trigger that causes SetupIfNoUsers to fail
    // while ServerStore::open itself still succeeds.
    {
        let (store, _) = ServerStore::open(&data_dir, OpenOptions::default()).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "CREATE TRIGGER fail_setup_token BEFORE INSERT ON config
                 WHEN NEW.key = '_setup_token'
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated startup step failure');
                 END;",
                [],
            )
            .unwrap();
        });
    }

    let mut child = Command::new(BIN)
        .arg("serve")
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cashpilot-server serve idled instead of exiting when a startup step failed");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        !status.success(),
        "serve must exit non-zero when a startup step fails, got: {status}"
    );
}

/// Review #1467: `serve` must open the store with the configured encryption key. A key kept in
/// `CASHPILOT_ENCRYPTION_KEY_FILE` outside the data directory has to reach `ServerStore::open`,
/// or existing ciphertexts fail startup with `MissingKeyForExistingCiphertexts`.
#[test]
fn serve_opens_store_with_the_external_encryption_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let key_file = dir.path().join("fernet.key");
    std::fs::write(&key_file, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n").unwrap();
    let key_file_str = key_file.to_str().unwrap();
    {
        let opts = OpenOptions {
            key_file_env: Some(key_file_str),
            ..OpenOptions::default()
        };
        let (store, _) = ServerStore::open(&data_dir, opts).unwrap();
        store.set_config("honeygain_password", "hunter2").unwrap();
    }
    assert!(
        !data_dir.join(".fernet_key").exists(),
        "the key must stay outside the data directory for this test"
    );

    let mut child = Command::new(BIN)
        .arg("serve")
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &key_file)
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stderr.take().expect("stderr piped"));
    let mut seen = String::new();
    let mut saw_marker = false;
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 {
            seen.push_str(&line);
            if line.contains(SETUP_TOKEN_LOG_MARKER) {
                saw_marker = true;
                break;
            }
        } else if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        saw_marker,
        "serve did not start with the external key file; stderr:\n{seen}"
    );
}
