use std::fs;

use cashpilot_store_server::{BackupOutcome, PRE_4_0_BACKUP_NAME, restore_backup};
use cashpilot_store_worker::{
    FENCE_GATED_FAILED_FILENAME, FENCE_GATED_IDENTITY_DIR, FENCE_GATED_STOPPED_FILENAME,
    ISOLATION_ON_FILENAME, NODE_ACCOUNTS_DB_FILENAME, RESTORE_UNFINISHED_FILENAME, ROUTED_FILENAME,
    WORKER_ID_FILENAME, WORKER_KEY_FILENAME, WorkerStore,
};
use rusqlite::Connection;
use tempfile::tempdir;

fn derive_fixture_val(label: &str) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for b in label.as_bytes() {
        h1 = (h1 ^ u64::from(*b)).wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3) ^ u64::from(*b);
    }
    format!("{h1:016x}{h2:016x}")
}

/// Matrix row 7: Worker `/data` from 3.7.0 (token-enrolled with `.worker_id`, `.worker_key`,
/// `.node-accounts.db`, and all markers) keeps exact identity, key, account IDs, and markers.
#[test]
fn matrix_row_7_preserves_3_7_worker_data_and_node_accounts() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join(WORKER_ID_FILENAME), "worker-uuid-37\n").unwrap();
    fs::write(
        dir.path().join(WORKER_KEY_FILENAME),
        format!("{}\n", derive_fixture_val("worker-fixture-3.0.0")),
    )
    .unwrap();
    fs::write(dir.path().join(ISOLATION_ON_FILENAME), "1").unwrap();
    fs::write(dir.path().join(ROUTED_FILENAME), "1").unwrap();
    fs::write(dir.path().join(RESTORE_UNFINISHED_FILENAME), "mystnode").unwrap();
    fs::write(dir.path().join(FENCE_GATED_STOPPED_FILENAME), "[]").unwrap();
    fs::write(dir.path().join(FENCE_GATED_FAILED_FILENAME), "[]").unwrap();
    fs::write(dir.path().join(".proxied_gluetun"), "running").unwrap();
    fs::create_dir_all(dir.path().join(FENCE_GATED_IDENTITY_DIR)).unwrap();
    fs::write(
        dir.path().join(FENCE_GATED_IDENTITY_DIR).join("node1.id"),
        "id-bytes",
    )
    .unwrap();

    // Seed 3.x .node-accounts.db
    {
        let db = Connection::open(dir.path().join(NODE_ACCOUNTS_DB_FILENAME)).unwrap();
        db.execute(
            "CREATE TABLE accounts(slug TEXT, instance INTEGER, account_id TEXT NOT NULL, PRIMARY KEY(slug,instance))",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO accounts VALUES ('mystnode', 1, 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa')",
            [],
        )
        .unwrap();
    }

    let (store, report) = WorkerStore::open(dir.path(), "server-b", true).unwrap();
    assert_eq!(report.client_id, "worker-uuid-37");
    assert!(report.has_worker_key);
    assert!(!report.ephemeral_name_warning);
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    assert_eq!(
        store.worker_key().unwrap().expose(),
        &derive_fixture_val("worker-fixture-3.0.0")
    );
    // Redaction check
    assert!(
        !format!("{:?}", store.worker_key().unwrap())
            .contains(&derive_fixture_val("worker-fixture-3.0.0"))
    );
    assert!(!format!("{store:?}").contains(&derive_fixture_val("worker-fixture-3.0.0")));

    // Existing node account_id is preserved; new instance gets a fresh UUID
    assert_eq!(
        store.node_account_id("mystnode", 1).unwrap(),
        "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
    );
    let inst2 = store.node_account_id("mystnode", 2).unwrap();
    assert_ne!(inst2, "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
    assert_eq!(store.node_account_id("mystnode", 2).unwrap(), inst2);

    // Markers honoured
    assert!(store.is_isolation_on());
    assert!(store.is_routed());
    assert!(store.is_restore_unfinished());
    assert_eq!(
        store.list_proxied_markers().unwrap(),
        vec![".proxied_gluetun"]
    );
    assert!(store.fence_gated_identity_dir().join("node1.id").is_file());

    // Retry (matrix row 19) keeps backup intact and identity unchanged
    drop(store);
    let (store2, report2) = WorkerStore::open(dir.path(), "server-b", true).unwrap();
    assert_eq!(report2.backup, BackupOutcome::AlreadyExists);
    assert_eq!(store2.client_id(), "worker-uuid-37");

    // Pre-4.0.0 worker backup includes .worker_key, .worker_id, .node-accounts.db, and .fence_gated_identity/node1.id
    drop(store2);
    let manifest = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(manifest.files.contains_key(WORKER_ID_FILENAME));
    assert!(manifest.files.contains_key(WORKER_KEY_FILENAME));
    assert!(manifest.files.contains_key(NODE_ACCOUNTS_DB_FILENAME));
    assert!(
        manifest
            .files
            .contains_key(".fence_gated_identity/node1.id")
    );
}

/// Matrix row 7 (3.0.0 pre-client_id worker): has `.worker_key` but no `.worker_id`.
/// Migrates `client_id` to `WORKER_NAME` (not a new UUID) so the server does not 401.
#[test]
fn matrix_row_7_migrates_3_0_worker_without_worker_id_file() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join(WORKER_KEY_FILENAME), "wk-30-key").unwrap();

    let (store, report) = WorkerStore::open(dir.path(), "homelab-box", true).unwrap();
    assert_eq!(report.client_id, "homelab-box");
    assert!(!report.ephemeral_name_warning);
    assert_eq!(
        fs::read_to_string(dir.path().join(WORKER_ID_FILENAME)).unwrap(),
        "homelab-box"
    );
    assert_eq!(store.worker_key().unwrap().expose(), "wk-30-key");

    // Ephemeral 12-hex Docker container ID inside container does NOT get reused as client_id
    let dir2 = tempdir().unwrap();
    fs::write(dir2.path().join(WORKER_KEY_FILENAME), "wk-ephemeral").unwrap();
    let (store2, report2) = WorkerStore::open(dir2.path(), "a1b2c3d4e5f6", true).unwrap();
    assert!(report2.ephemeral_name_warning);
    assert_ne!(store2.client_id(), "a1b2c3d4e5f6");
}
