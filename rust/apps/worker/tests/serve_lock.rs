use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cashpilot_store_worker::{WORKER_ID_FILENAME, WorkerStore};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-worker");

/// Proves that `cashpilot-worker serve` opens `WorkerStore` and keeps its process-lifetime
/// `MigrateLock` alive for the entire serve loop (no dropped `_store`).
#[test]
fn serve_keeps_worker_store_and_process_lifetime_lock() {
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
        .env("CASHPILOT_WORKER_NAME", "test-box")
        .env("DOCKER_HOST", "http://127.0.0.1:2375")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait up to 5s for `serve` to initialize `.worker_id` and acquire `.migrate.lock`.
    let id_path = data_dir.join(WORKER_ID_FILENAME);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !id_path.exists() && Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut err) = child.stderr.take() {
                use std::io::Read;
                let _ = err.read_to_string(&mut stderr);
            }
            panic!("cashpilot-worker serve exited early: {status}; stderr={stderr}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(id_path.exists(), "serve did not initialize .worker_id");

    // While `serve` is alive, a second `WorkerStore::open` must fail to acquire the lock.
    let second = WorkerStore::open(&data_dir, "test-box", false);
    assert!(
        second.is_err(),
        "second WorkerStore::open succeeded while `serve` was running — lock was dropped!"
    );

    // Stop the child process cleanly and verify the lock is released.
    let _ = child.kill();
    let _ = child.wait();
    let reopened = WorkerStore::open(&data_dir, "test-box", false);
    assert!(
        reopened.is_ok(),
        "reopen failed after serve exited: {reopened:?}"
    );
}
