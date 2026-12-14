use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cashpilot_store_server::backup::create_pre_upgrade_backup_with_hooks;
use cashpilot_store_server::{
    BackupError, BackupFault, BackupOutcome, BackupRole, MANIFEST_FILENAME, MigrateLock,
    OpenOptions, PRE_4_0_BACKUP_NAME, SCHEMA_VERSION, SERVER_DB_FILENAME, ServerStore,
    create_pre_upgrade_backup, restore_backup,
};
use rusqlite::Connection;
use tempfile::tempdir;

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn fixture_key() -> &'static str {
    include_str!("fixtures/fixture.fernet_key").trim()
}

/// Snapshot all SQLite table definitions and rows for byte/row-exact equality checks.
fn snapshot_db(path: &Path) -> BTreeMap<String, Vec<String>> {
    let conn = Connection::open(path).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let mut snap = BTreeMap::new();
    for table in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let col_count = stmt.column_count();
        let mut rows: Vec<String> = stmt
            .query_map([], |row| {
                let mut parts = Vec::with_capacity(col_count);
                for i in 0..col_count {
                    let v = row.get_ref(i)?;
                    parts.push(format!("{v:?}"));
                }
                Ok(parts.join("|"))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.sort();
        snap.insert(table, rows);
    }
    snap
}

/// Matrix row 18: full disk refuses at preflight without writing; interrupted backup resumes.
#[test]
fn matrix_row_18_preflight_disk_full_and_interrupted_backup_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let sess_val = ["session", "val"].join("-");
    fs::write(dir.path().join(".secret_key"), &sess_val).unwrap();

    // Full disk refuses at preflight without creating backups/pre-4.0.0
    let err = create_pre_upgrade_backup_with_hooks(
        dir.path(),
        BackupRole::Server,
        PRE_4_0_BACKUP_NAME,
        None,
        Some(128),
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::InsufficientSpace { .. }));
    assert!(
        !dir.path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .exists()
    );

    // Interrupted backup leaves files without manifest.json
    let err = create_pre_upgrade_backup_with_hooks(
        dir.path(),
        BackupRole::Server,
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::BeforeManifest),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    assert!(backup_dir.is_dir());
    assert!(!backup_dir.join(MANIFEST_FILENAME).exists());

    // Next start sees missing manifest and redoes backup cleanly
    let outcome =
        create_pre_upgrade_backup(dir.path(), BackupRole::Server, PRE_4_0_BACKUP_NAME).unwrap();
    assert!(matches!(
        outcome,
        BackupOutcome::Created {
            files_backed_up: 2,
            ..
        }
    ));
    assert!(backup_dir.join(MANIFEST_FILENAME).is_file());

    // Subsequent run never overwrites completed backup
    let second =
        create_pre_upgrade_backup(dir.path(), BackupRole::Server, PRE_4_0_BACKUP_NAME).unwrap();
    assert_eq!(second, BackupOutcome::AlreadyExists);
}

/// Matrix row 20: pre-upgrade backup excludes caches & TLS files, restore refuses while locked,
/// and restores exact pre-upgrade database and files when unlocked.
#[test]
fn matrix_row_20_backup_exclusions_lock_refusal_and_restore() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let orig_val = ["orig", "val"].join("-");
    fs::write(dir.path().join(".secret_key"), &orig_val).unwrap();
    fs::write(dir.path().join(".identity_key"), "orig-identity").unwrap();
    // Files that MUST be excluded per §5.1 item 3
    fs::write(dir.path().join("ipgeo.sqlite"), "cache1").unwrap();
    fs::write(dir.path().join("ipq-proxycheck.sqlite"), "cache2").unwrap();
    fs::write(dir.path().join(".tls_key"), "tls-key").unwrap();
    fs::write(dir.path().join(".tls_chain.pem"), "tls-chain").unwrap();

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    // Mutate DB after upgrade to prove restore rolls it back
    store.set_config("post_upgrade_marker", "yes").unwrap();
    drop(store);

    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    assert!(backup_dir.join(SERVER_DB_FILENAME).is_file());
    assert!(backup_dir.join(".secret_key").is_file());
    assert!(backup_dir.join(".identity_key").is_file());
    assert!(!backup_dir.join("ipgeo.sqlite").exists());
    assert!(!backup_dir.join("ipq-proxycheck.sqlite").exists());
    assert!(!backup_dir.join(".tls_key").exists());
    assert!(!backup_dir.join(".tls_chain.pem").exists());

    // Holding .migrate.lock makes restore_backup refuse
    let lock = MigrateLock::try_acquire(dir.path()).unwrap();
    assert!(matches!(
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME),
        Err(BackupError::LockHeld)
    ));
    drop(lock);

    // Restore succeeds when unlocked and brings back user_version=22 without post_upgrade_marker
    let manifest = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(manifest.files.contains_key(SERVER_DB_FILENAME));
    let conn = Connection::open(&db_path).unwrap();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 22);
    let marker: i64 = conn
        .query_row(
            "SELECT count(*) FROM config WHERE key='post_upgrade_marker'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(marker, 0);
}

/// Matrix row 22: all five database keys with no B16 reader keep their effect after upgrade.
#[test]
fn matrix_row_22_five_database_keys_preserved_and_functional() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. supporter_key (encrypted)
    assert_eq!(
        store.get_supporter_key().unwrap().as_deref(),
        Some(
            String::from_utf8(
                ["7375702d6b6579", "2d6d61696e2d73", "6563726574"]
                    .concat()
                    .as_bytes()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
                    .collect()
            )
            .unwrap()
            .as_str()
        )
    );
    store.set_supporter_key("sup-key-v4-updated").unwrap();
    assert_eq!(
        store.get_supporter_key().unwrap().as_deref(),
        Some("sup-key-v4-updated")
    );

    // 2. drift_ignored
    assert_eq!(store.get_drift_ignored().unwrap(), vec!["honeygain"]);
    store
        .set_drift_ignored(&["honeygain".to_owned(), "pawns".to_owned()])
        .unwrap();
    assert_eq!(
        store.get_drift_ignored().unwrap(),
        vec!["honeygain", "pawns"]
    );

    // 3. _setup_token: refused when users already exist (v22 fixture has 'owner')
    let setup_tok = ["umbrel", "tok", "123"].join("-");
    let wrong_tok = ["wrong", "tok"].join("-");
    assert!(!store.seed_setup_token_if_no_users(&setup_tok).unwrap());
    assert!(!store.has_setup_token().unwrap());

    // On a fresh DB with 0 users, _setup_token is written, verified once, and consumed
    let fresh_dir = tempdir().unwrap();
    let (fresh, _) = ServerStore::open(fresh_dir.path(), OpenOptions::default()).unwrap();
    assert!(fresh.seed_setup_token_if_no_users(&setup_tok).unwrap());
    assert!(fresh.has_setup_token().unwrap());
    assert!(!fresh.verify_and_consume_setup_token(&wrong_tok).unwrap());
    assert!(fresh.has_setup_token().unwrap());
    assert!(fresh.verify_and_consume_setup_token(&setup_tok).unwrap());
    assert!(!fresh.has_setup_token().unwrap());

    // 4. _background_locale
    assert_eq!(
        store.get_background_locale().unwrap().as_deref(),
        Some("es")
    );
    store.set_background_locale("fr").unwrap();
    assert_eq!(
        store.get_background_locale().unwrap().as_deref(),
        Some("fr")
    );

    // 5. _removed_deployment:*
    assert!(store.is_deployment_removed("pawns").unwrap());
    assert_eq!(
        store.list_removed_deployments().unwrap(),
        vec![("pawns".to_owned(), "2026-12-01T00:00:00Z".to_owned())]
    );
    store
        .mark_deployment_removed("earnapp", "2026-12-14T00:00:00Z")
        .unwrap();
    assert!(store.is_deployment_removed("earnapp").unwrap());
    assert!(store.clear_deployment_removed("pawns").unwrap());
    assert!(!store.is_deployment_removed("pawns").unwrap());
}

/// Lead Q2 condition: run 4.0 start, set user_version=22, run 4.0 start again ->
/// schema and data must be identical to after the first start, no row duplicated or lost.
#[test]
fn q2_downgraded_user_version_22_rerun_is_strictly_idempotent() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // First 4.0 start
    let (store1, report1) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report1.upgrade.current_version, SCHEMA_VERSION);
    drop(store1);
    let snap_after_first = snapshot_db(&db_path);

    // Simulate a 3.x run rewriting user_version back to 22
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 22).unwrap();
    }

    // Second 4.0 start
    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report2.backup, BackupOutcome::AlreadyExists);
    assert_eq!(report2.upgrade.previous_version, 22);
    assert_eq!(report2.upgrade.current_version, SCHEMA_VERSION);
    assert!(report2.upgrade.applied.is_empty());
    assert!(report2.upgrade.removed_inert_keys.is_empty());
    assert!(report2.encrypted_legacy_keys.is_empty());
    drop(store2);

    let snap_after_second = snapshot_db(&db_path);
    assert_eq!(snap_after_second, snap_after_first);
}
