use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cashpilot_store_server::{OpenOptions, ServerStore};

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

    // Wait up to 5s for `serve` to create `cashpilot.db` and acquire its lock.
    let db_path = data_dir.join("cashpilot.db");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !db_path.exists() && Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("cashpilot-server serve exited early: {status}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(db_path.exists(), "serve did not initialize cashpilot.db");

    // While `serve` is alive, a second `ServerStore::open` must fail to acquire the lock.
    let second = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        second.is_err(),
        "second ServerStore::open succeeded while `serve` was running — lock was dropped!"
    );

    // Stop the child process cleanly and verify the lock is released.
    let _ = child.kill();
    let _ = child.wait();
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "reopen failed after serve exited: {reopened:?}"
    );
}
