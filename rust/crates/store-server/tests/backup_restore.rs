use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cashpilot_store_server::keys::drift_ignore_key;
use cashpilot_store_server::{
    BackupError, BackupFault, BackupOutcome, BackupSpec, FERNET_KEY_FILENAME, MANIFEST_FILENAME,
    MigrateLock, OpenOptions, PRE_4_0_BACKUP_NAME, PRE_4_1_BACKUP_NAME,
    RESTORE_IN_PROGRESS_FILENAME, SCHEMA_VERSION, SERVER_DB_FILENAME, ServerStore, StoreError,
    create_pre_upgrade_backup, create_pre_upgrade_backup_with_hooks, restore_backup,
    restore_backup_with_fault,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use tempfile::tempdir;

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn fixture_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        use base64::Engine as _;
        let digest = Sha256::digest(b"cashpilot-fernet-fixture-v1");
        base64::engine::general_purpose::URL_SAFE.encode(digest)
    })
    .as_str()
}

fn sha256_file(path: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    Some(Sha256::digest(&bytes).to_vec())
}

/// Snapshot all SQLite schema definitions (tables, indexes, triggers, views) and table rows
/// for schema-and-row-exact equality checks.
fn snapshot_db(path: &Path) -> BTreeMap<String, Vec<String>> {
    let conn = Connection::open(path).unwrap();
    let schema: Vec<String> = conn
        .prepare(
            "SELECT type, name, tbl_name, COALESCE(sql, '') \
             FROM sqlite_schema \
             WHERE type IN ('table', 'index', 'trigger', 'view') \
               AND name NOT LIKE 'sqlite_%' \
             ORDER BY type, name",
        )
        .unwrap()
        .query_map([], |row| {
            let ty: String = row.get(0)?;
            let name: String = row.get(1)?;
            let tbl: String = row.get(2)?;
            let sql: String = row.get(3)?;
            Ok(format!("{ty}|{name}|{tbl}|{sql}"))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let mut snap = BTreeMap::new();
    snap.insert("__sqlite_schema__".to_owned(), schema);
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

/// C1: Process-lifetime .migrate.lock prevents restore_backup from overwriting a live server DB
/// (leaving cashpilot.db, -wal, and -shm byte-equal before and after), and ServerStore::open
/// acquires .migrate.lock BEFORE resolve_key (never minting .fernet_key while locked).
#[test]
fn c1_running_store_holds_lock_and_protects_live_db_and_wal_byte_for_byte() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // Open a live store (holds .migrate.lock for its lifetime) and write a row so -wal/-shm exist.
    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    store.set_config("c1_live_marker", "active").unwrap();

    let wal_path = dir.path().join("cashpilot.db-wal");
    let shm_path = dir.path().join("cashpilot.db-shm");
    assert!(wal_path.exists(), "WAL file should exist for live WAL DB");

    let db_hash_before = sha256_file(&db_path).unwrap();
    let wal_hash_before = sha256_file(&wal_path);
    let shm_hash_before = sha256_file(&shm_path);

    // While the store is running, restore_backup MUST refuse with LockHeld.
    assert!(matches!(
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME),
        Err(BackupError::LockHeld)
    ));

    // Live DB, -wal, and -shm are byte-equal before and after the refused restore.
    assert_eq!(sha256_file(&db_path).unwrap(), db_hash_before);
    assert_eq!(sha256_file(&wal_path), wal_hash_before);
    assert_eq!(sha256_file(&shm_path), shm_hash_before);

    drop(store);

    // Also prove ServerStore::open takes .migrate.lock BEFORE resolve_key:
    // on a fresh directory where lock is held, no .fernet_key is minted.
    let fresh = tempdir().unwrap();
    let held = MigrateLock::try_acquire(fresh.path()).unwrap();
    let err = ServerStore::open(fresh.path(), OpenOptions::default()).unwrap_err();
    assert!(matches!(err, StoreError::Backup(BackupError::LockHeld)));
    assert!(
        !fresh.path().join(FERNET_KEY_FILENAME).exists(),
        "must not mint .fernet_key while .migrate.lock is held"
    );
    drop(held);
}

/// M1: An existing but corrupt/truncated manifest.json must NEVER be deleted or overwritten;
/// backup refuses with CorruptBackup and preserves the original pre-upgrade DB (user_version 22).
#[test]
fn m1_corrupt_manifest_refuses_without_deleting_pre_upgrade_backup() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // Create the pre-4.0.0 backup while the live DB is still at v22.
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME), &lock)
            .unwrap();
    }

    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    // Truncate manifest.json so it exists on disk but fails to parse.
    fs::write(&manifest_path, "{truncated").unwrap();

    // Starting on the pre-upgrade v22 DB must refuse with CorruptBackup and NOT delete/overwrite
    // the existing pre-4.0.0 backup directory.
    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::Backup(BackupError::CorruptBackup(_))),
        "expected CorruptBackup, got {err:?}"
    );

    // The preserved backup DB must still be user_version 22 (not deleted or overwritten).
    let conn = Connection::open(backup_dir.join(SERVER_DB_FILENAME)).unwrap();
    let uv: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(uv, 22, "backup DB must still be pre-upgrade v22");
}

/// M2 + M3: Backup enforces 0700/0600 modes; restore stages to *.restore.tmp + fsync BEFORE
/// removing WAL/SHM, so a mid-copy restore failure leaves the live DB + WAL untouched and
/// cleans up leftover *.restore.tmp files.
#[test]
fn m2_m3_modes_and_restore_mid_copy_fault_leaves_live_db_and_wal_untouched() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .set_config("post_upgrade_row", "keep-until-commit")
        .unwrap();
    drop(store);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let backups_root = dir.path().join("backups");
        let backup_dir = backups_root.join(PRE_4_0_BACKUP_NAME);
        assert_eq!(
            fs::metadata(&backups_root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&backup_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(backup_dir.join(SERVER_DB_FILENAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(backup_dir.join(MANIFEST_FILENAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // Create a live WAL file and a stale *.restore.tmp file to verify M3 cleanup + preservation.
    let wal_path = dir.path().join("cashpilot.db-wal");
    fs::write(&wal_path, b"live-wal-payload-must-survive-failed-restore").unwrap();
    let stale_tmp = dir.path().join("cashpilot.db.restore.tmp");
    fs::write(&stale_tmp, b"stale-temp").unwrap();

    let db_hash_before = sha256_file(&db_path).unwrap();
    let wal_hash_before = sha256_file(&wal_path).unwrap();

    let err = restore_backup_with_fault(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::RestoreMidCopy),
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));

    // Live DB and live WAL are untouched; stale/new *.restore.tmp files are cleaned up.
    assert_eq!(sha256_file(&db_path).unwrap(), db_hash_before);
    assert_eq!(sha256_file(&wal_path).unwrap(), wal_hash_before);
    assert!(
        !stale_tmp.exists(),
        "leftover *.restore.tmp must be cleaned"
    );
}

/// M7a: Manifest path traversal keys (`../`, absolute, Windows drive/UNC) are rejected.
#[test]
fn m7a_manifest_path_traversal_keys_are_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }
    let backups_root = dir.path().join("backups");
    let manifest_path = backups_root
        .join(PRE_4_0_BACKUP_NAME)
        .join(MANIFEST_FILENAME);

    // Plant a real file with matching SHA-256 at `backups/escape.txt` (i.e. `pre-4.0.0/../escape.txt`)
    // so removing `validate_relative_key` would actually restore outside root and fail this test!
    let escape_payload = b"escaped-outside-root";
    fs::write(backups_root.join("escape.txt"), escape_payload).unwrap();
    let escape_hash: String = Sha256::digest(escape_payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let original_manifest = fs::read_to_string(&manifest_path).unwrap();

    for bad_key in [
        "../escape.txt",
        "sub/../../escape.txt",
        "/etc/passwd",
        r"C:\Windows\win.ini",
        "C:relative.txt",
        r"\\server\share\file.txt",
        "foo\\bar",
    ] {
        let mut manifest: serde_json::Value = serde_json::from_str(&original_manifest).unwrap();
        manifest["files"][bad_key] = serde_json::Value::String(escape_hash.clone());
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

        let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
        assert!(
            matches!(
                &err,
                BackupError::CorruptBackup(msg)
                    if msg.contains("unsafe") || msg.contains("forbidden")
            ),
            "expected path-validation CorruptBackup for traversal key {bad_key:?}, got {err:?}"
        );
    }
}

/// Matrix row 18 + M7b: disk-full preflight refusal, MidCopy fault, BeforeManifest fault,
/// and key-read fault all resume cleanly on the next start.
#[test]
fn matrix_row_18_preflight_disk_full_and_interrupted_backup_and_key_read_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let sess_val = ["session", "val"].join("-");
    fs::write(dir.path().join(".secret_key"), &sess_val).unwrap();

    let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
    let lock = MigrateLock::try_acquire(dir.path()).unwrap();

    // Full disk refuses at preflight without creating backups/pre-4.0.0
    let err = create_pre_upgrade_backup_with_hooks(&spec, &lock, None, Some(128)).unwrap_err();
    assert!(matches!(err, BackupError::InsufficientSpace { .. }));
    assert!(
        !dir.path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .exists()
    );

    // M7b: MidCopy fault leaves incomplete backup without manifest.json
    let err = create_pre_upgrade_backup_with_hooks(&spec, &lock, Some(BackupFault::MidCopy), None)
        .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    assert!(backup_dir.is_dir());
    assert!(!backup_dir.join(MANIFEST_FILENAME).exists());

    // Interrupted BeforeManifest also leaves no manifest.json
    let err =
        create_pre_upgrade_backup_with_hooks(&spec, &lock, Some(BackupFault::BeforeManifest), None)
            .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    assert!(!backup_dir.join(MANIFEST_FILENAME).exists());

    // Next start sees missing manifest and redoes backup cleanly
    let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
    assert!(matches!(
        outcome,
        BackupOutcome::Created {
            files_backed_up: 2,
            ..
        }
    ));
    assert!(backup_dir.join(MANIFEST_FILENAME).is_file());

    // Subsequent run never overwrites completed backup
    let second = create_pre_upgrade_backup(&spec, &lock).unwrap();
    assert_eq!(second, BackupOutcome::AlreadyExists);
    drop(lock);

    // M7b + F6: Fault during key reading validates DB and touches `.fernet_key` before aborting;
    // DB remains at v22 and next start resumes cleanly.
    let dir2 = tempdir().unwrap();
    let db2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db2).unwrap();
    fs::write(dir2.path().join(".fernet_key"), fixture_key()).unwrap();
    let err = ServerStore::open_with_key_read_fault(dir2.path()).unwrap_err();
    assert!(matches!(err, StoreError::Backup(BackupError::Interrupted)));
    {
        let conn = Connection::open(&db2).unwrap();
        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 22, "key-read fault must leave DB at v22");
    }
    let (_store, report) = ServerStore::open(
        dir2.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
}

/// Matrix row 20: pre-upgrade backup excludes caches & TLS files, and restores exact
/// pre-upgrade database and files when unlocked.
#[test]
fn matrix_row_20_backup_exclusions_and_restore() {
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

/// M4 + Matrix row 22: five database keys, including 3.x-shaped `drift_ignored`
/// JSON object `{"<slug>|<worker_id>": "<catalog_fingerprint>"}` round-trip and rollback shape.
#[test]
fn matrix_row_22_five_database_keys_and_m4_drift_ignored_3x_shape() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // Seed real 3.x drift_ignored JSON object shape (app/main.py:4549-4576).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('drift_ignored', ?1)",
            [r#"{"honeygain|1":"fp-hg-001","pawns|2":"fp-pw-002"}"#],
        )
        .unwrap();
    }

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

    // 2. M4: drift_ignored 3.x JSON object round-trips and writes 3.x-readable object
    let mut drift = store.get_drift_ignored().unwrap();
    assert_eq!(
        drift.get("honeygain|1").map(String::as_str),
        Some("fp-hg-001")
    );
    assert_eq!(drift.get("pawns|2").map(String::as_str), Some("fp-pw-002"));
    drift.insert(drift_ignore_key("earnapp", 3), "fp-ea-003".to_owned());
    store.set_drift_ignored(&drift).unwrap();
    assert_eq!(store.get_drift_ignored().unwrap(), drift);
    // Verify raw JSON on disk is a flat JSON object readable by 3.x Python
    let raw_drift = store.get_config("drift_ignored").unwrap().unwrap();
    let parsed: BTreeMap<String, String> = serde_json::from_str(&raw_drift).unwrap();
    assert_eq!(parsed, drift);

    // 3. _setup_token: refused when users already exist (v22 fixture has 'owner')
    let setup_tok = ["umbrel", "tok", "123"].join("-");
    let wrong_tok = ["wrong", "tok"].join("-");
    assert!(!store.seed_setup_token_if_no_users(&setup_tok).unwrap());
    assert!(!store.has_setup_token().unwrap());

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

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 22).unwrap();
    }

    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    // N4: live DB differs from the original pre-4.0.0 snapshot (was already upgraded before
    // user_version was reset to 22), so the old snapshot is archived as pre-4.0.0-1 and a fresh
    // snapshot is taken.
    assert!(matches!(report2.backup, BackupOutcome::Created { .. }));
    assert!(
        dir.path()
            .join("backups")
            .join("pre-4.0.0-1")
            .join(MANIFEST_FILENAME)
            .is_file()
    );
    assert_eq!(report2.upgrade.previous_version, 22);
    assert_eq!(report2.upgrade.current_version, SCHEMA_VERSION);
    assert!(report2.upgrade.applied.is_empty());
    assert!(report2.upgrade.removed_inert_keys.is_empty());
    assert!(report2.encrypted_legacy_keys.is_empty());
    drop(store2);

    let snap_after_second = snapshot_db(&db_path);
    assert_eq!(snap_after_second, snap_after_first);
}

/// N1 (MUST): If removing `-wal`/`-shm`/`-journal` fails with anything other than NotFound,
/// `restore_backup` MUST fail BEFORE renaming, leaving the live DB untouched.
/// Also verifies `-journal` is removed on restore and excluded from backup.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn n1_undeletable_wal_sidecar_aborts_restore_before_rename() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    store.set_config("n1_live_v4", "stay-intact").unwrap();
    drop(store);

    let wal_path = dir.path().join("cashpilot.db-wal");
    fs::write(&wal_path, b"undeletable-4.0-wal").unwrap();
    let db_hash_before = sha256_file(&db_path).unwrap();

    // F6: Exercise the sidecar-removal phase deterministically on every OS (including Linux,
    // where a read-only parent directory would fail during staging before reaching sidecars).
    let injected = restore_backup_with_fault(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::SidecarRemoveFailed),
    );
    assert!(
        matches!(injected, Err(BackupError::Io(_))),
        "SidecarRemoveFailed must fail with Io error, got {injected:?}"
    );
    let injected_msg = injected.unwrap_err().to_string();
    assert!(
        injected_msg.contains("cashpilot.db-wal"),
        "sidecar fault must name the WAL sidecar, got: {injected_msg}"
    );
    // Proves staging completed and `.restore-in-progress` was written before sidecar removal.
    assert!(
        dir.path().join(RESTORE_IN_PROGRESS_FILENAME).is_file(),
        "staging must have completed and written .restore-in-progress before sidecar removal"
    );
    assert_eq!(
        sha256_file(&db_path).unwrap(),
        db_hash_before,
        "live DB must NOT be renamed over when sidecar removal fails"
    );

    // On macOS, also test real OS-enforced `chflags uchg` immutability on the WAL file.
    #[cfg(target_os = "macos")]
    {
        let st = std::process::Command::new("chflags")
            .args(["uchg", wal_path.to_str().unwrap()])
            .status()
            .expect("chflags uchg");
        assert!(st.success(), "chflags uchg failed");

        let res = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME);

        let _ = std::process::Command::new("chflags")
            .args(["nouchg", wal_path.to_str().unwrap()])
            .status();

        assert!(
            matches!(res, Err(BackupError::Io(_))),
            "undeletable WAL must fail restore with Io error, got {res:?}"
        );
        let msg = res.unwrap_err().to_string();
        assert!(
            msg.contains("cashpilot.db-wal"),
            "sidecar removal error must name the sidecar path, got: {msg}"
        );
        assert_eq!(sha256_file(&db_path).unwrap(), db_hash_before);
    }

    // Once WAL is deletable and a -journal sidecar exists, restore succeeds and removes -journal too.
    let journal_path = dir.path().join("cashpilot.db-journal");
    fs::write(&journal_path, b"stale-journal").unwrap();
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!wal_path.exists());
    assert!(!journal_path.exists());
}

/// N3: `.restore-in-progress` causes `ServerStore::open` to refuse with `RestoreInProgress`;
/// re-running `restore_backup` completes the restore and removes the marker.
#[test]
fn n3_restore_in_progress_blocks_open_until_restore_completes() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    let marker = dir.path().join(RESTORE_IN_PROGRESS_FILENAME);
    assert!(matches!(
        restore_backup_with_fault(
            dir.path(),
            PRE_4_0_BACKUP_NAME,
            Some(BackupFault::BeforeRestoreRenames),
        ),
        Err(BackupError::Interrupted)
    ));
    assert!(marker.is_file());

    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::Backup(BackupError::RestoreInProgress(_))),
        "expected RestoreInProgress, got {err:?}"
    );
    let err_msg = err.to_string();
    let canonical_marker = fs::canonicalize(&marker).unwrap_or_else(|_| marker.clone());
    assert!(
        err_msg.contains("never delete")
            && err_msg.contains("re-run restore-backup with the same backup")
            && (err_msg.contains(&marker.display().to_string())
                || err_msg.contains(&canonical_marker.display().to_string())),
        "RestoreInProgress message must explain manual escape hatch naming marker path, got: {err_msg}"
    );

    // Re-running restore_backup finishes cleanly and removes `.restore-in-progress`.
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!marker.exists());

    // Now ServerStore::open succeeds again.
    let (_store2, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
}

/// N7 + N9:
/// - Manifest stores `source_db_present` and `source_user_version`.
/// - Up-to-date DB with no `pre-4.0.0` returns `BackupOutcome::SkippedUpToDate`.
/// - Empty `manifest.files` and `manifest.name != folder` mismatch both refuse with `CorruptBackup`.
/// - Non-contention `MigrateLock::try_acquire` failure returns `Io`, NOT `LockHeld`.
#[test]
fn n7_n9_manifest_version_checks_empty_mismatch_and_lock_io_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    // Verify manifest recorded source_db_present=true and source_user_version=Some(22)
    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    let orig_manifest_raw = fs::read_to_string(&manifest_path).unwrap();
    let parsed: cashpilot_store_server::BackupManifest =
        serde_json::from_str(&orig_manifest_raw).unwrap();
    assert!(parsed.source_db_present);
    assert_eq!(parsed.source_user_version, Some(22));

    // N7: Empty manifest.files refuses with CorruptBackup
    let mut empty_m: serde_json::Value = serde_json::from_str(&orig_manifest_raw).unwrap();
    empty_m["files"] = serde_json::json!({});
    fs::write(&manifest_path, serde_json::to_vec(&empty_m).unwrap()).unwrap();
    assert!(matches!(
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME),
        Err(BackupError::CorruptBackup(_))
    ));

    // N7: Name/folder mismatch refuses with CorruptBackup
    let mut wrong_name: serde_json::Value = serde_json::from_str(&orig_manifest_raw).unwrap();
    wrong_name["name"] = serde_json::json!("other-label");
    fs::write(&manifest_path, serde_json::to_vec(&wrong_name).unwrap()).unwrap();
    assert!(matches!(
        restore_backup(dir.path(), PRE_4_0_BACKUP_NAME),
        Err(BackupError::CorruptBackup(_))
    ));

    // N7: If pre-4.0.0 does not exist and DB is already v23, backup is SkippedUpToDate
    fs::remove_dir_all(dir.path().join("backups")).unwrap();
    let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
    let lock = MigrateLock::try_acquire(dir.path()).unwrap();
    let outcome = create_pre_upgrade_backup(&spec, &lock).unwrap();
    drop(lock);
    assert_eq!(
        outcome,
        BackupOutcome::SkippedUpToDate {
            user_version: SCHEMA_VERSION
        }
    );
    assert!(!backup_dir.exists());

    // N9: Non-contention I/O error on MigrateLock returns BackupError::Io (not LockHeld)
    let file_as_dir = dir.path().join("not-a-dir");
    fs::write(&file_as_dir, b"file").unwrap();
    let err = MigrateLock::try_acquire(&file_as_dir).unwrap_err();
    assert!(
        matches!(err, BackupError::Io(_)),
        "non-contention lock error must be Io, got {err:?}"
    );
}

/// B2 (MUST): A fresh server install keyed via `CASHPILOT_ENCRYPTION_KEY` (so no `.fernet_key`
/// exists before backup) writes an empty `pre-4.0.0` manifest on first start and MUST still open
/// cleanly on the second start, while `restore_backup` refuses the empty backup with a clear message.
#[test]
fn b2_fresh_server_folder_with_env_key_opens_twice() {
    let dir = tempdir().unwrap();
    let env_key = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .as_base64()
        .to_owned();

    let (store1, report1) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(&env_key),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        report1.backup,
        BackupOutcome::Created {
            files_backed_up: 0,
            ..
        }
    ));
    drop(store1);

    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(&env_key),
            ..Default::default()
        },
    )
    .expect("second ServerStore::open on fresh install must succeed");
    assert_eq!(
        report2.backup,
        BackupOutcome::SkippedUpToDate {
            user_version: SCHEMA_VERSION
        }
    );
    drop(store2);

    let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
    assert!(
        matches!(err, BackupError::CorruptBackup(ref msg) if msg.contains("empty because the install had no data before 4.0")),
        "restore_backup on empty fresh-install backup must explain why, got {err:?}"
    );
}

/// K3 (SHOULD): Fault-injecting `BeforeRestoreRenames` (after sidecars are removed and before
/// renames) proves `restore_backup` itself writes `.restore-in-progress`, that `ServerStore::open`
/// refuses while it exists, and that re-running `restore_backup` completes cleanly.
#[test]
fn k3_commit_phase_fault_writes_restore_marker_and_blocks_open() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    let marker = dir.path().join(RESTORE_IN_PROGRESS_FILENAME);
    assert!(!marker.exists());

    let err = restore_backup_with_fault(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::BeforeRestoreRenames),
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    assert!(
        marker.is_file(),
        "restore_backup must write .restore-in-progress before the commit phase"
    );

    let open_err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            open_err,
            StoreError::Backup(BackupError::RestoreInProgress(_))
        ),
        "open must refuse while .restore-in-progress exists, got {open_err:?}"
    );
    let msg = open_err.to_string();
    let canonical_marker = fs::canonicalize(&marker).unwrap_or_else(|_| marker.clone());
    assert!(
        msg.contains("never delete")
            && msg.contains("re-run restore-backup with the same backup")
            && (msg.contains(&marker.display().to_string())
                || msg.contains(&canonical_marker.display().to_string())),
        "marker refusal must include manual delete instructions, got: {msg}"
    );

    // Re-running restore_backup finishes and clears the marker.
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!marker.exists());
}

/// N6 (SHOULD): A database with an active hot `-journal` (uncommitted transaction after a crash)
/// is rolled back cleanly when creating the `pre-4.0.0` backup so the backup contains all committed
/// rows and zero uncommitted rows.
#[test]
fn n6_hot_rollback_journal_is_rolled_back_during_pre_upgrade_backup() {
    let src_dir = tempdir().unwrap();
    let src_db = src_dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &src_db).unwrap();

    // Open in DELETE rollback-journal mode, commit 20 probe rows, then start an uncommitted
    // transaction that writes 10 uncommitted rows so SQLite creates a real hot `-journal` file.
    let conn = Connection::open(&src_db).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS n6_probe (id INTEGER PRIMARY KEY, committed INTEGER NOT NULL, payload TEXT NOT NULL DEFAULT 'ok')",
        [],
    )
    .unwrap();
    for i in 1..=20 {
        conn.execute("INSERT INTO n6_probe (id, committed) VALUES (?1, 1)", [i])
            .unwrap();
    }
    // Force SQLite to spill dirty pages to the DB + a synced hot journal without committing.
    conn.pragma_update(None, "cache_size", 1).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let big = "x".repeat(2048);
    for i in 21..=220 {
        conn.execute(
            "INSERT INTO n6_probe (id, committed, payload) VALUES (?1, 0, ?2)",
            rusqlite::params![i, &big],
        )
        .unwrap();
    }
    let src_journal = src_dir.path().join("cashpilot.db-journal");
    assert!(
        src_journal.is_file(),
        "expected SQLite to materialize a hot -journal file"
    );

    // Copy both DB and hot -journal to a fresh data_dir to simulate a crash with hot journal.
    let crash_dir = tempdir().unwrap();
    fs::copy(&src_db, crash_dir.path().join(SERVER_DB_FILENAME)).unwrap();
    fs::copy(&src_journal, crash_dir.path().join("cashpilot.db-journal")).unwrap();
    drop(conn);

    // Positive control: the crash copy's journal is hot, so a read-only open must hit
    // SQLITE_READONLY_ROLLBACK (776) instead of reading the committed rows directly.
    let ro = Connection::open_with_flags(
        crash_dir.path().join(SERVER_DB_FILENAME),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let ro_err = ro
        .query_row("SELECT COUNT(*) FROM n6_probe", [], |r| r.get::<_, i64>(0))
        .unwrap_err();
    assert_eq!(
        ro_err.sqlite_error().map(|e| e.extended_code),
        Some(776),
        "positive control must hit SQLITE_READONLY_ROLLBACK (776), got {ro_err:?}"
    );
    drop(ro);

    let (store, report) = ServerStore::open(
        crash_dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    drop(store);

    // Inspect the pre-4.0.0 backup DB: must be v22 with 20 committed rows and 0 uncommitted rows.
    let backup_db = crash_dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(SERVER_DB_FILENAME);
    let bconn = Connection::open(&backup_db).unwrap();
    let uv: i32 = bconn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(uv, 22);
    let committed_cnt: i64 = bconn
        .query_row(
            "SELECT COUNT(*) FROM n6_probe WHERE committed = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let uncommitted_cnt: i64 = bconn
        .query_row(
            "SELECT COUNT(*) FROM n6_probe WHERE committed = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(committed_cnt, 20);
    assert_eq!(uncommitted_cnt, 0);
}

/// A23 P1 #8: `_setup_token` must be strictly single-use: concurrent callers race through one
/// locked compare-and-delete transaction, and a skipped DELETE (0 rows deleted) must error.
#[test]
fn a23_p1_8_setup_token_is_single_use_under_concurrency_and_skipped_delete() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Ten seed cycles with 8 concurrent consumers each: exactly 1 success per cycle (10 total).
    let mut total_successes = 0usize;
    for cycle in 0..10 {
        let candidate = format!("derived-setup-cycle-{cycle:02}");
        assert!(store.seed_setup_token_if_no_users(&candidate).unwrap());

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = store.clone();
            let b = Arc::clone(&barrier);
            let tok = candidate.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                s.verify_and_consume_setup_token(&tok).unwrap()
            }));
        }
        let wins = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|&ok| ok)
            .count();
        assert_eq!(
            wins, 1,
            "cycle {cycle}: setup token must succeed exactly once across 8 concurrent callers, got {wins}"
        );
        total_successes += wins;
    }
    assert_eq!(total_successes, 10);

    // 2. Skipped DELETE (via BEFORE DELETE trigger raising IGNORE) must NOT return Ok(true).
    let skip_val = format!("derived-skip-check-{}", std::process::id());
    assert!(store.seed_setup_token_if_no_users(&skip_val).unwrap());
    store.with_connection(|db| {
        db.execute_batch(
            "CREATE TRIGGER a23_skip_setup_delete
             BEFORE DELETE ON config
             WHEN OLD.key = '_setup_token'
             BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
    });
    let err = store
        .verify_and_consume_setup_token(&skip_val)
        .expect_err("skipped delete must fail instead of returning Ok(true)");
    assert!(
        matches!(err, StoreError::ConfigWriteSkipped),
        "expected ConfigWriteSkipped on skipped delete, got {err:?}"
    );
    assert!(
        store.has_setup_token().unwrap(),
        "token row still present after skipped delete"
    );
}

/// A23 P1 #1: `sqlite_files` is required in `manifest.json` (never defaulted to empty),
/// and a valid restore removes live `-wal`/`-shm` sidecars so newer WAL rows never replay.
#[test]
fn a23_p1_1_restore_refuses_missing_sqlite_files_and_removes_live_wal() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // Seed 1 row before backup.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE a1_probe (id INTEGER PRIMARY KEY)", [])
            .unwrap();
        conn.execute("INSERT INTO a1_probe VALUES (1)", []).unwrap();
    }

    let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }

    // Write a 2nd row into a live uncheckpointed WAL file.
    {
        let writer = Connection::open(&db_path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        // Hold a reader open so closing writer does not auto-checkpoint the WAL.
        let reader = Connection::open(&db_path).unwrap();
        reader
            .execute_batch("BEGIN DEFERRED; SELECT COUNT(*) FROM a1_probe;")
            .unwrap();
        writer
            .execute("INSERT INTO a1_probe VALUES (2)", [])
            .unwrap();
        let wal_bytes = fs::read(dir.path().join("cashpilot.db-wal")).unwrap();
        assert!(!wal_bytes.is_empty(), "expected non-empty live WAL");
        let shm_bytes = fs::read(dir.path().join("cashpilot.db-shm")).ok();
        let main_bytes = fs::read(&db_path).unwrap();
        drop(writer);
        drop(reader);
        // Re-plant the uncheckpointed main + wal (+ shm) snapshot.
        fs::write(&db_path, main_bytes).unwrap();
        fs::write(dir.path().join("cashpilot.db-wal"), wal_bytes).unwrap();
        if let Some(shm) = shm_bytes {
            fs::write(dir.path().join("cashpilot.db-shm"), shm).unwrap();
        }
    }

    // Remove `sqlite_files` from manifest.json while keeping valid SHA-256 hashes.
    let manifest_path = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(MANIFEST_FILENAME);
    let orig_manifest = fs::read(&manifest_path).unwrap();
    let mut json_val: serde_json::Value = serde_json::from_slice(&orig_manifest).unwrap();
    json_val.as_object_mut().unwrap().remove("sqlite_files");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&json_val).unwrap(),
    )
    .unwrap();

    // Restore MUST refuse a manifest missing `sqlite_files`.
    let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
    assert!(
        matches!(err, BackupError::CorruptBackup(_)),
        "manifest missing sqlite_files must fail with CorruptBackup, got {err:?}"
    );

    // Put back the valid manifest with `sqlite_files`, restore, and verify only row 1 exists.
    fs::write(&manifest_path, orig_manifest).unwrap();
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!dir.path().join("cashpilot.db-wal").exists());
    assert!(!dir.path().join("cashpilot.db-shm").exists());
    let conn = Connection::open(&db_path).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM a1_probe", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1, "newer WAL row must not replay after restore");
}

/// A23 P1 #2: Startup must refuse a damaged or unrelated rollback snapshot instead of reusing it
/// as `AlreadyExists` and migrating the live database.
#[test]
fn a23_p1_2_startup_refuses_damaged_or_unrelated_rollback_snapshot() {
    // Part 1: Deleted backed-up database file must fail startup, not report AlreadyExists.
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME), &lock)
            .unwrap();
    }
    fs::remove_file(
        dir.path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(SERVER_DB_FILENAME),
    )
    .unwrap();

    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::Backup(BackupError::CorruptBackup(_))),
        "missing file in existing backup must refuse startup, got {err:?}"
    );
    let uv: i32 = Connection::open(&db_path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        uv, 22,
        "live DB must not migrate when rollback snapshot is damaged"
    );

    // Part 2: Unrelated database planted inside `backups/pre-4.0.0/` with valid checksums must be refused.
    let dir2 = tempdir().unwrap();
    let backup_dir = dir2.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    fs::create_dir_all(&backup_dir).unwrap();
    let unrelated_db = backup_dir.join(SERVER_DB_FILENAME);
    {
        let c = Connection::open(&unrelated_db).unwrap();
        c.execute_batch("CREATE TABLE unrelated_app (id INTEGER PRIMARY KEY);")
            .unwrap();
    }
    let digest = {
        let bytes = fs::read(&unrelated_db).unwrap();
        let d = Sha256::digest(&bytes);
        d.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let manifest_json = serde_json::json!({
        "version": 1,
        "name": PRE_4_0_BACKUP_NAME,
        "files": { "cashpilot.db": digest },
        "sqlite_files": ["cashpilot.db"],
        "source_db_present": true,
        "source_user_version": 0
    });
    fs::write(
        backup_dir.join(MANIFEST_FILENAME),
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    let live_db = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &live_db).unwrap();
    let err2 = ServerStore::open(
        dir2.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err2,
            StoreError::Backup(BackupError::CorruptBackup(_))
                | StoreError::Migration(
                    cashpilot_store_server::MigrationError::IncompatibleSchema(_)
                )
        ),
        "unrelated rollback snapshot must be refused, got {err2:?}"
    );
    let uv2: i32 = Connection::open(&live_db)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        uv2, 22,
        "live DB must not migrate when rollback snapshot is unrelated"
    );
}

/// A23 P1 #3: A symlinked database must be refused before any mutation — never upgraded with
/// zero files backed up.
#[cfg(unix)]
#[test]
fn a23_p1_3_symlinked_database_is_refused_before_mutation() {
    let ext = tempdir().unwrap();
    let real_db = ext.path().join("real.db");
    fs::copy(fixture_path("server_v22_main.db"), &real_db).unwrap();

    let data_dir = tempdir().unwrap();
    std::os::unix::fs::symlink(&real_db, data_dir.path().join(SERVER_DB_FILENAME)).unwrap();

    let err = ServerStore::open(
        data_dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    let _ = err;
    let uv: i32 = Connection::open(&real_db)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(uv, 22, "symlink target database must not be upgraded");
    assert!(
        !data_dir
            .path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(MANIFEST_FILENAME)
            .exists(),
        "must not publish a zero-file backup for a symlinked database"
    );
}

/// A23 P1 #4: Restore must validate every intermediate path component (symlinks) and never write
/// outside the data directory.
#[cfg(unix)]
#[test]
fn a23_p1_4_restore_validates_intermediate_symlinks_and_never_escapes_root() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    // Any subfolder the restore writes; not a Docker record folder, which restore keeps live.
    let sub = dir.path().join("nested");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("node1.id"), b"orig-id").unwrap();

    let spec = BackupSpec::worker(dir.path(), PRE_4_0_BACKUP_NAME);
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }

    // Replace the backed-up subdirectory with a symlink pointing outside `dir`.
    fs::remove_dir_all(&sub).unwrap();
    std::os::unix::fs::symlink(outside.path(), &sub).unwrap();

    let err = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap_err();
    assert!(
        matches!(err, BackupError::CorruptBackup(_)),
        "symlinked intermediate directory must be refused, got {err:?}"
    );
    assert!(
        !outside.path().join("node1.id").exists(),
        "restore must never write outside the data directory"
    );
}

/// A23 P1 #5 + N3: Explicit entries still reject reserved `manifest.json` and backslashes,
/// while folder walks skip unrepresentable names instead of blocking startup, and APFS
/// case-insensitive duplicates are avoided.
#[test]
fn a23_p1_5_backup_rejects_reserved_manifest_backslash_and_case_collisions() {
    // 1. Explicit PlainFile("manifest.json") is strictly refused.
    let dir1 = tempdir().unwrap();
    fs::write(dir1.path().join("manifest.json"), b"user-file").unwrap();
    let lock1 = MigrateLock::try_acquire(dir1.path()).unwrap();
    let explicit_manifest_spec = BackupSpec {
        root: dir1.path().to_path_buf(),
        label: PRE_4_0_BACKUP_NAME.to_owned(),
        entries: vec![cashpilot_store_server::EntryKind::PlainFile(
            "manifest.json".to_owned(),
        )],
        skip_if_user_version_at_least: None,
        allow_target_version_backup: false,
        source_app_version: None,
        role: None,
    };
    let err1 = create_pre_upgrade_backup(&explicit_manifest_spec, &lock1).unwrap_err();
    assert!(
        matches!(err1, BackupError::CorruptBackup(_)),
        "explicit manifest.json entry must fail backup creation, got {err1:?}"
    );
    // In a folder walk (BackupSpec::server), root manifest.json is skipped cleanly (N3).
    let outcome1 = create_pre_upgrade_backup(
        &BackupSpec::server(dir1.path(), PRE_4_0_BACKUP_NAME),
        &lock1,
    )
    .unwrap();
    assert!(matches!(
        outcome1,
        BackupOutcome::Created {
            files_backed_up: 0,
            ..
        }
    ));
    assert_eq!(
        fs::read(dir1.path().join("manifest.json")).unwrap(),
        b"user-file"
    );

    // 2. Explicit PlainFile("bad\\name") is strictly refused, while folder walk skips it (N3).
    #[cfg(unix)]
    {
        let dir2 = tempdir().unwrap();
        fs::write(dir2.path().join("bad\\name"), b"payload").unwrap();
        let lock2 = MigrateLock::try_acquire(dir2.path()).unwrap();
        let explicit_backslash_spec = BackupSpec {
            root: dir2.path().to_path_buf(),
            label: PRE_4_0_BACKUP_NAME.to_owned(),
            entries: vec![cashpilot_store_server::EntryKind::PlainFile(
                "bad\\name".to_owned(),
            )],
            skip_if_user_version_at_least: None,
            allow_target_version_backup: false,
            source_app_version: None,
            role: None,
        };
        let err2 = create_pre_upgrade_backup(&explicit_backslash_spec, &lock2).unwrap_err();
        assert!(
            matches!(err2, BackupError::CorruptBackup(_)),
            "explicit backslash entry must fail backup creation, got {err2:?}"
        );
        let outcome2 = create_pre_upgrade_backup(
            &BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME),
            &lock2,
        )
        .unwrap();
        assert!(matches!(
            outcome2,
            BackupOutcome::Created {
                files_backed_up: 0,
                ..
            }
        ));
        assert_eq!(fs::read(dir2.path().join("bad\\name")).unwrap(), b"payload");
    }

    // 3. Case-variant `CashPilot.DB` on case-insensitive FS (e.g. macOS APFS) must not double-collect.
    let dir3 = tempdir().unwrap();
    let upper_db = dir3.path().join("CashPilot.DB");
    fs::copy(fixture_path("server_v22_main.db"), &upper_db).unwrap();
    // Check if the filesystem is case-insensitive.
    let is_case_insensitive = dir3.path().join("cashpilot.db").exists();
    if is_case_insensitive {
        let lock3 = MigrateLock::try_acquire(dir3.path()).unwrap();
        let outcome = create_pre_upgrade_backup(
            &BackupSpec::server(dir3.path(), PRE_4_0_BACKUP_NAME),
            &lock3,
        )
        .unwrap();
        drop(lock3);
        assert!(matches!(
            outcome,
            BackupOutcome::Created {
                files_backed_up: 1,
                ..
            }
        ));
        restore_backup(dir3.path(), PRE_4_0_BACKUP_NAME).unwrap();
    }
}

/// A23 P1 #6: Blank install must not back up a newly minted key; stale `.fernet_key.tmp.*` files
/// must be excluded from backups; `encryption_key_status` must report `outside == false` while
/// a backup or staging file still holds the active key.
#[test]
fn a23_p1_6_fernet_status_accounts_for_backup_and_staging_key_copies() {
    use cashpilot_store_server::{
        encryption_key_status, remove_data_folder_key, resolve_fernet_key_for_db,
    };

    // 1. Blank install: backup must have 0 files (must not back up freshly generated .fernet_key).
    let blank = tempdir().unwrap();
    let (_store, report) = ServerStore::open(blank.path(), OpenOptions::default()).unwrap();
    assert!(
        matches!(
            report.backup,
            BackupOutcome::Created {
                files_backed_up: 0,
                ..
            }
        ),
        "blank install must produce 0-file backup, got {:?}",
        report.backup
    );

    // 2. Existing 3.x install with `.fernet_key` and a stale `.fernet_key.tmp.*` file:
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    fs::write(dir.path().join(FERNET_KEY_FILENAME), fixture_key()).unwrap();
    let stale_tmp = dir.path().join(".fernet_key.tmp.99999.deadbeef");
    fs::write(&stale_tmp, fixture_key()).unwrap();

    let (store, _rep) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    drop(store);

    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    assert!(
        !backup_dir.join(".fernet_key.tmp.99999.deadbeef").exists(),
        "stale .fernet_key.tmp.* must not be backed up"
    );
    assert!(
        backup_dir.join(FERNET_KEY_FILENAME).is_file(),
        "pre-existing 3.x .fernet_key must be backed up"
    );

    // 3. Switch to env key and remove local `.fernet_key` + stale tmp.
    // While `backups/pre-4.0.0/.fernet_key` still holds the key, `outside` must be FALSE.
    let resolved_data = resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        None,
        Some(fixture_key()),
        false,
        false,
    )
    .unwrap();
    remove_data_folder_key(&resolved_data).unwrap();
    let resolved_env = resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        None,
        Some(fixture_key()),
        false,
        false,
    )
    .unwrap();
    let st_with_backup = encryption_key_status(&resolved_env);
    assert!(
        !st_with_backup.outside,
        "outside must be false while backups/pre-4.0.0/.fernet_key still holds the key"
    );

    // Removing the backup copy makes `outside == true`.
    fs::remove_file(backup_dir.join(FERNET_KEY_FILENAME)).unwrap();
    let st_without_backup = encryption_key_status(&resolved_env);
    assert!(
        st_without_backup.outside,
        "outside must be true once no copy remains in data dir or backups"
    );
}

/// A23 P1 #7: A real hot rollback journal (that fails SQLITE_OPEN_READ_ONLY with
/// SQLITE_READONLY_ROLLBACK = 776) must be recovered under `.migrate.lock` before verification.
#[test]
fn a23_p1_7_real_hot_journal_recovers_on_startup_instead_of_readonly_rollback_error() {
    let src_dir = tempdir().unwrap();
    let src_db = src_dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &src_db).unwrap();

    let conn = Connection::open(&src_db).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    conn.execute(
        "CREATE TABLE a7_probe (id INTEGER PRIMARY KEY, committed INTEGER NOT NULL, payload TEXT NOT NULL)",
        [],
    )
    .unwrap();
    for i in 1..=20 {
        conn.execute(
            "INSERT INTO a7_probe (id, committed, payload) VALUES (?1, 1, 'ok')",
            [i],
        )
        .unwrap();
    }
    // Force dirty page spill into main DB + synced hot journal header.
    conn.pragma_update(None, "cache_size", 1).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let big = "x".repeat(2048);
    for i in 21..=220 {
        conn.execute(
            "INSERT INTO a7_probe (id, committed, payload) VALUES (?1, 0, ?2)",
            rusqlite::params![i, &big],
        )
        .unwrap();
    }
    let src_journal = src_dir.path().join("cashpilot.db-journal");
    assert!(src_journal.is_file());

    let crash_dir = tempdir().unwrap();
    let crash_db = crash_dir.path().join(SERVER_DB_FILENAME);
    fs::copy(&src_db, &crash_db).unwrap();
    fs::copy(&src_journal, crash_dir.path().join("cashpilot.db-journal")).unwrap();
    drop(conn);

    // Positive control: prove READ_ONLY open actually hits SQLITE_READONLY_ROLLBACK (776).
    let ro =
        Connection::open_with_flags(&crash_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let ro_err = ro
        .query_row("SELECT COUNT(*) FROM a7_probe", [], |r| r.get::<_, i64>(0))
        .unwrap_err();
    assert_eq!(
        ro_err.sqlite_error().map(|e| e.extended_code),
        Some(776),
        "positive control must hit SQLITE_READONLY_ROLLBACK (776), got {ro_err:?}"
    );
    drop(ro);

    // Startup must recover the hot journal cleanly and upgrade to v23.
    let (store, report) = ServerStore::open(
        crash_dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    let (committed, uncommitted): (i64, i64) = store.with_connection(|db| {
        let c: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM a7_probe WHERE committed = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let u: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM a7_probe WHERE committed = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (c, u)
    });
    assert_eq!(committed, 20);
    assert_eq!(uncommitted, 0);
}

/// A23 P1 #10: Restoring a different backup must never clear an interrupted restore's
/// `.restore-in-progress` marker; only completing the interrupted generation clears it.
#[test]
fn a23_p1_10_unrelated_restore_never_clears_interrupted_restore_marker() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    fs::write(dir.path().join("note.txt"), b"v1").unwrap();

    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME), &lock)
            .unwrap();
        create_pre_upgrade_backup(
            &BackupSpec {
                root: dir.path().to_path_buf(),
                label: "other-backup".to_owned(),
                entries: vec![cashpilot_store_server::EntryKind::PlainFile(
                    "note.txt".to_owned(),
                )],
                skip_if_user_version_at_least: None,
                allow_target_version_backup: false,
                source_app_version: None,
                role: None,
            },
            &lock,
        )
        .unwrap();
    }

    // Interrupt restore of `pre-4.0.0`, leaving `.restore-in-progress`.
    let err = restore_backup_with_fault(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::BeforeRestoreRenames),
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    let marker = dir.path().join(RESTORE_IN_PROGRESS_FILENAME);
    assert!(marker.is_file());

    // Restoring `other-backup` must refuse and leave `.restore-in-progress` intact.
    let err2 = restore_backup(dir.path(), "other-backup").unwrap_err();
    assert!(
        matches!(err2, BackupError::RestoreInProgress(_)),
        "unrelated restore must refuse with RestoreInProgress, got {err2:?}"
    );
    assert!(
        marker.is_file(),
        ".restore-in-progress must remain intact after refused unrelated restore"
    );

    // Completing the interrupted `pre-4.0.0` restore clears the marker.
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!marker.exists());
}

/// F1 (P1): A damaged or pruned old `pre-4.0.0` snapshot must NOT block startup of an
/// already-upgraded (v23+) server; crash-retry during backup (missing manifest while DB < 23)
/// must still redo the snapshot cleanly.
#[test]
fn f1_damaged_old_snapshot_does_not_block_already_upgraded_server() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // 1. Upgrade v22 -> v23 (publishes pre-4.0.0 snapshot).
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

    // 2. Delete backups/pre-4.0.0/cashpilot.db (simulating pruning or disk corruption).
    let backup_db = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(SERVER_DB_FILENAME);
    assert!(backup_db.is_file());
    fs::remove_file(&backup_db).unwrap();

    // 3. Reopening the already-upgraded v23 server MUST succeed.
    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("reopening already-upgraded v23 server with deleted old snapshot must succeed");
    assert_eq!(
        report2.backup,
        BackupOutcome::SkippedUpToDate {
            user_version: SCHEMA_VERSION
        }
    );
    drop(store2);

    // 4. Crash-retry check: on a v22 DB with an incomplete backup dir (no manifest.json),
    // ServerStore::open must redo the snapshot cleanly.
    let dir_retry = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir_retry.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    let partial_dir = dir_retry.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    fs::create_dir_all(&partial_dir).unwrap();
    fs::write(partial_dir.join("stale.part"), b"incomplete").unwrap();

    let (store3, report3) = ServerStore::open(
        dir_retry.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("crash-retry without manifest must redo snapshot cleanly");
    assert!(matches!(report3.backup, BackupOutcome::Created { .. }));
    assert!(partial_dir.join(MANIFEST_FILENAME).is_file());
    assert!(!partial_dir.join("stale.part").exists());
    drop(store3);
}

/// F2: Read-only verification and second start must not create `-wal`/`-shm` in `backups/pre-4.0.0/`
/// and must leave the backup folder's file list and hashes unchanged.
#[test]
fn f2_readonly_verify_and_second_start_leave_backup_folder_unchanged() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    // Put the live v22 DB in WAL mode so SQLite backup API would otherwise copy the WAL flag.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    }

    let (store1, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store1);

    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let snapshot_dir = |d: &std::path::Path| -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        for entry in fs::read_dir(d).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let hash = sha256_file(&entry.path()).unwrap();
            out.insert(name, hash);
        }
        out
    };

    let before = snapshot_dir(&backup_dir);
    assert!(
        !before.contains_key("cashpilot.db-wal") && !before.contains_key("cashpilot.db-shm"),
        "backup folder must not contain -wal/-shm after creation: {before:?}"
    );
    // Verify SQLite header bytes 18-19 are 01 01 (DELETE journal mode, not WAL 02 02).
    let header = fs::read(backup_dir.join(SERVER_DB_FILENAME)).unwrap();
    assert_eq!(
        &header[18..20],
        &[1, 1],
        "snapshot DB must be in DELETE mode"
    );

    // Restore the snapshot so the live DB is v22 and matches the snapshot; the second start
    // actively inspects the backup DB read-only and reuses it as AlreadyExists.
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report2.backup, BackupOutcome::AlreadyExists);
    drop(store2);

    let after = snapshot_dir(&backup_dir);
    assert_eq!(
        after, before,
        "second start must leave backup folder file list and hashes unchanged"
    );
}

/// F4: A symlinked data root is accepted (canonicalized once), while symlinks BELOW the root
/// remain refused.
#[cfg(unix)]
#[test]
fn f4_symlinked_data_root_accepted_and_nested_symlink_refused() {
    let real_dir = tempdir().unwrap();
    let link_parent = tempdir().unwrap();
    let link_root = link_parent.path().join("data-link");
    std::os::unix::fs::symlink(real_dir.path(), &link_root).unwrap();

    fs::copy(
        fixture_path("server_v22_main.db"),
        real_dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();

    // Opening and restoring through the symlinked data root MUST succeed.
    let (store, report) = ServerStore::open(
        &link_root,
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("symlinked data root must be accepted");
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    drop(store);

    restore_backup(&link_root, PRE_4_0_BACKUP_NAME)
        .expect("restore_backup through symlinked data root must succeed");

    // A symlink BELOW the symlinked data root must still be refused.
    let outside = tempdir().unwrap();
    let outside_db = outside.path().join("outside.db");
    fs::copy(fixture_path("server_v22_main.db"), &outside_db).unwrap();
    fs::remove_file(real_dir.path().join(SERVER_DB_FILENAME)).unwrap();
    std::os::unix::fs::symlink(&outside_db, real_dir.path().join(SERVER_DB_FILENAME)).unwrap();

    let err = ServerStore::open(
        &link_root,
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Migration(cashpilot_store_server::MigrationError::IncompatibleSchema(
                _
            ))
        ),
        "symlink below symlinked data root must be refused, got {err:?}"
    );
}

/// F5: `cashpilot-store-server upgrade --database` must verify the encryption key BEFORE
/// migrating the schema so a wrong or missing key leaves the database version unchanged.
#[test]
fn f5_upgrade_database_cli_verifies_key_before_migrating() {
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");

    // 1. Wrong key leaves DB at v22.
    let dir_wrong = tempdir().unwrap();
    let db_wrong = dir_wrong.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_wrong).unwrap();
    let wrong_key = cashpilot_store_server::FernetKey::generate().unwrap();
    let out = std::process::Command::new(bin)
        .args(["upgrade", "--database", db_wrong.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", wrong_key.as_base64())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    assert!(
        !out.status.success(),
        "upgrade --database with wrong key must fail"
    );
    {
        let conn = Connection::open(&db_wrong).unwrap();
        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 22, "wrong key must leave DB at v22");
    }

    // 2. Missing key leaves DB at v22.
    let dir_missing = tempdir().unwrap();
    let db_missing = dir_missing.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_missing).unwrap();
    let out = std::process::Command::new(bin)
        .args(["upgrade", "--database", db_missing.to_str().unwrap()])
        .env_remove("CASHPILOT_ENCRYPTION_KEY")
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    assert!(
        !out.status.success(),
        "upgrade --database with missing key must fail"
    );
    {
        let conn = Connection::open(&db_missing).unwrap();
        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 22, "missing key must leave DB at v22");
    }
}

/// F6 (audit-23 P2): Concurrent `ignore_drift` calls must serialize inside a single transaction
/// so every distinct update survives.
#[test]
fn f6_concurrent_ignore_drift_preserves_every_update() {
    let dir = tempdir().unwrap();
    let key = cashpilot_store_server::FernetKey::generate().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key.as_base64()),
            ..Default::default()
        },
    )
    .unwrap();
    let store = std::sync::Arc::new(store);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(20));

    let handles: Vec<_> = (0..20)
        .map(|i| {
            let s = std::sync::Arc::clone(&store);
            let b = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                b.wait();
                s.ignore_drift(&format!("svc-{i}"), i as i64, &format!("fp-{i}"))
                    .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    let map = store.get_drift_ignored().unwrap();
    assert_eq!(
        map.len(),
        20,
        "all 20 concurrent drift updates must survive, got {}: {map:?}",
        map.len()
    );
    for i in 0..20 {
        assert_eq!(
            map.get(&format!("svc-{i}|{i}")).map(String::as_str),
            Some(format!("fp-{i}").as_str())
        );
    }
}

/// F6 (audit-23 P2): Split-API `upgrade_schema` and `finish_open` must reject a `MigrateLock`
/// acquired for a different directory.
#[test]
fn f6_split_api_rejects_lock_for_wrong_directory() {
    let dir_a = tempdir().unwrap();
    let dir_b = tempdir().unwrap();
    let key = cashpilot_store_server::FernetKey::generate().unwrap();
    let opts = OpenOptions {
        key_env: Some(key.as_base64()),
        ..Default::default()
    };

    let lock_b = MigrateLock::try_acquire(dir_b.path()).unwrap();
    let err_upgrade = ServerStore::upgrade_schema(dir_a.path(), &lock_b).unwrap_err();
    assert!(
        matches!(
            err_upgrade,
            StoreError::Backup(BackupError::CorruptBackup(_))
        ),
        "upgrade_schema must reject lock from another dir, got {err_upgrade:?}"
    );

    let lock_a = MigrateLock::try_acquire(dir_a.path()).unwrap();
    let resolved = ServerStore::resolve_key(dir_a.path(), &opts).unwrap();
    let verified = ServerStore::verify_key(dir_a.path(), &resolved, false).unwrap();
    let upgrade = ServerStore::upgrade_schema(dir_a.path(), &lock_a).unwrap();
    drop(lock_a);

    let err_finish = ServerStore::finish_open(
        dir_a.path(),
        lock_b,
        resolved,
        verified,
        BackupOutcome::AlreadyExists,
        upgrade,
    )
    .unwrap_err();
    assert!(
        matches!(
            err_finish,
            StoreError::Backup(BackupError::CorruptBackup(_))
        ),
        "finish_open must reject lock from another dir, got {err_finish:?}"
    );
}

/// F8: A whitespace-only `.fernet_key` on a blank install must be treated like A6 (minting a
/// new key AFTER taking the 0-file pre-4.0.0 backup, never backing up the newly minted key).
#[test]
fn f8_whitespace_only_fernet_key_takes_backup_before_minting() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join(".fernet_key"), "   \n\t \n").unwrap();

    let (store, report) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    assert!(matches!(
        report.backup,
        BackupOutcome::Created {
            files_backed_up: 1, // only the original whitespace-only file or 0 if overwritten after
            ..
        } | BackupOutcome::Created {
            files_backed_up: 0,
            ..
        }
    ));
    // Crucial A6/F8 invariant: the backup copy (if present) must NOT contain the newly minted key!
    let backup_key = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(".fernet_key");
    if backup_key.is_file() {
        let backed_up = fs::read_to_string(&backup_key).unwrap();
        assert!(
            backed_up.trim().is_empty(),
            "backup must never contain the newly minted key, got: {backed_up:?}"
        );
    }
    let live_key = fs::read_to_string(dir.path().join(".fernet_key")).unwrap();
    assert!(!live_key.trim().is_empty());
    drop(store);
}

/// Mutation gap A3 layer 1: `ServerStore::open` must refuse a symlinked DB at layer 1
/// (`MigrationError::IncompatibleSchema`) before reaching fernet/backup layers.
#[cfg(unix)]
#[test]
fn a3_layer1_store_open_refuses_symlinked_db_with_incompatible_schema() {
    let real_dir = tempdir().unwrap();
    let real_db = real_dir.path().join("real.db");
    fs::copy(fixture_path("server_v22_main.db"), &real_db).unwrap();

    let dir = tempdir().unwrap();
    std::os::unix::fs::symlink(&real_db, dir.path().join(SERVER_DB_FILENAME)).unwrap();

    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Migration(cashpilot_store_server::MigrationError::IncompatibleSchema(
                _
            ))
        ),
        "layer 1 (store.rs) must refuse symlinked DB with IncompatibleSchema, got {err:?}"
    );
}

/// Mutation gap A3 layers 2 & 5: `upgrade_to_v4` (layer 2) and `verify_encryption_key_matches`
/// / `check_db_ciphertexts` (layer 5) each independently refuse a symlinked SQLite database.
#[cfg(unix)]
#[test]
fn a3_layers_2_and_5_upgrade_and_fernet_independently_refuse_symlinked_db() {
    let real_dir = tempdir().unwrap();
    let real_db = real_dir.path().join("real.db");
    fs::copy(fixture_path("server_v22_main.db"), &real_db).unwrap();

    let dir = tempdir().unwrap();
    let link_db = dir.path().join(SERVER_DB_FILENAME);
    std::os::unix::fs::symlink(&real_db, &link_db).unwrap();

    // Layer 2: upgrade_to_v4 refuses symlinked DB directly.
    let err_upgrade = cashpilot_store_server::upgrade_to_v4(&link_db).unwrap_err();
    assert!(
        matches!(
            err_upgrade,
            cashpilot_store_server::MigrationError::IncompatibleSchema(_)
        ),
        "layer 2 (upgrade_to_v4) must refuse symlinked DB, got {err_upgrade:?}"
    );

    // Layer 5: verify_encryption_key_matches / check_db_ciphertexts refuses symlinked DB directly.
    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &real_db,
        None,
        Some(fixture_key()),
        false,
        false,
    )
    .unwrap();
    let err_fernet =
        cashpilot_store_server::verify_encryption_key_matches(&link_db, &resolved, false)
            .unwrap_err();
    assert!(
        matches!(
            err_fernet,
            cashpilot_store_server::FernetError::DatabaseCheckFailed { .. }
        ),
        "layer 5 (verify_encryption_key_matches) must refuse symlinked DB, got {err_fernet:?}"
    );
}

/// N3 (P1): Odd filenames in the server data root (backslash, `C:x`, root-level `manifest.json`)
/// must be skipped during folder walks instead of blocking `ServerStore::open`, while leaving
/// those files untouched on disk.
#[test]
fn n3_backslash_and_odd_names_in_data_root_do_not_block_open() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    fs::write(dir.path().join("manifest.json"), b"user-manifest").unwrap();
    #[cfg(unix)]
    {
        fs::write(dir.path().join("notes\\2026.txt"), b"x").unwrap();
        fs::write(dir.path().join("C:odd.txt"), b"drive-prefix").unwrap();
    }

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("odd filenames in data root must not block ServerStore::open");
    assert!(matches!(
        report.backup,
        BackupOutcome::Created {
            files_backed_up: 1,
            ..
        }
    ));
    drop(store);

    assert_eq!(
        fs::read(dir.path().join("manifest.json")).unwrap(),
        b"user-manifest"
    );
    #[cfg(unix)]
    {
        assert_eq!(fs::read(dir.path().join("notes\\2026.txt")).unwrap(), b"x");
        assert_eq!(
            fs::read(dir.path().join("C:odd.txt")).unwrap(),
            b"drive-prefix"
        );
    }
}

/// N4 (P2): Re-upgrading after a rollback + new 3.x writes must preserve the previous snapshot
/// under `<label>-1` and take a fresh `pre-4.0.0` snapshot that contains the new 3.x rows.
#[test]
fn n4_reupgrade_after_rollback_archives_old_snapshot_and_protects_new_rows() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();

    let (s, r) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(r.backup, BackupOutcome::Created { .. }));
    drop(s);

    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    {
        let c = Connection::open(&db).unwrap();
        let v: i32 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(v < SCHEMA_VERSION);
        c.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('written_by_3x_after_rollback', 'month-of-data')",
            [],
        )
        .unwrap();
    }

    let (s, r) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(r.backup, BackupOutcome::Created { .. }),
        "re-upgrade after rollback + new writes must take a fresh snapshot, got {:?}",
        r.backup
    );
    drop(s);

    // Fresh pre-4.0.0 snapshot MUST contain the row written by 3.x after rollback.
    let snap = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(SERVER_DB_FILENAME);
    let c = Connection::open_with_flags(&snap, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let n: i64 = c
        .query_row(
            "SELECT count(*) FROM config WHERE key='written_by_3x_after_rollback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1, "fresh pre-4.0.0 snapshot must protect new 3.x rows");

    // Archived pre-4.0.0-1 preserves the original snapshot (0 new rows) and remains restorable.
    let archived = dir
        .path()
        .join("backups")
        .join("pre-4.0.0-1")
        .join(SERVER_DB_FILENAME);
    let ca =
        Connection::open_with_flags(&archived, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let na: i64 = ca
        .query_row(
            "SELECT count(*) FROM config WHERE key='written_by_3x_after_rollback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        na, 0,
        "archived pre-4.0.0-1 must preserve original snapshot"
    );
    drop(c);
    drop(ca);
    restore_backup(dir.path(), "pre-4.0.0-1")
        .expect("archived pre-4.0.0-1 snapshot must remain valid and restorable");
}

/// N5 (P3): `cashpilot-store-server upgrade --database` must recover a real hot rollback
/// `-journal` cleanly (matching A7) instead of failing with SQLite `ReadOnly`.
#[test]
fn n5_upgrade_database_cli_recovers_hot_journal() {
    let src_dir = tempdir().unwrap();
    let src_db = src_dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &src_db).unwrap();

    let conn = Connection::open(&src_db).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    conn.execute(
        "CREATE TABLE n5_probe (id INTEGER PRIMARY KEY, committed INTEGER NOT NULL, payload TEXT NOT NULL)",
        [],
    )
    .unwrap();
    for i in 1..=20 {
        conn.execute(
            "INSERT INTO n5_probe (id, committed, payload) VALUES (?1, 1, 'ok')",
            [i],
        )
        .unwrap();
    }
    conn.pragma_update(None, "cache_size", 1).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let big = "x".repeat(2048);
    for i in 21..=220 {
        conn.execute(
            "INSERT INTO n5_probe (id, committed, payload) VALUES (?1, 0, ?2)",
            rusqlite::params![i, &big],
        )
        .unwrap();
    }
    let src_journal = src_dir.path().join("cashpilot.db-journal");
    assert!(src_journal.is_file());

    let crash_dir = tempdir().unwrap();
    let crash_db = crash_dir.path().join(SERVER_DB_FILENAME);
    fs::copy(&src_db, &crash_db).unwrap();
    fs::copy(&src_journal, crash_dir.path().join("cashpilot.db-journal")).unwrap();
    drop(conn);

    // Positive control: prove plain READ_ONLY open hits SQLITE_READONLY_ROLLBACK (776).
    let ro =
        Connection::open_with_flags(&crash_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let ro_err = ro
        .query_row("SELECT COUNT(*) FROM n5_probe", [], |r| r.get::<_, i64>(0))
        .unwrap_err();
    assert_eq!(
        ro_err.sqlite_error().map(|e| e.extended_code),
        Some(776),
        "positive control must hit SQLITE_READONLY_ROLLBACK (776), got {ro_err:?}"
    );
    drop(ro);

    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");
    let out = std::process::Command::new(bin)
        .args(["upgrade", "--database", crash_db.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    assert!(
        out.status.success(),
        "upgrade --database must recover hot journal and succeed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let upgraded = Connection::open(&crash_db).unwrap();
    let ver: i32 = upgraded
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, SCHEMA_VERSION);
    let committed: i64 = upgraded
        .query_row(
            "SELECT COUNT(*) FROM n5_probe WHERE committed = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let uncommitted: i64 = upgraded
        .query_row(
            "SELECT COUNT(*) FROM n5_probe WHERE committed = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(committed, 20);
    assert_eq!(uncommitted, 0);
}

/// N6(a): Flipping snapshot DB header bytes 18-19 to `02 02` (legacy WAL-flagged snapshot)
/// proves `sqlite_immutable_ro_uri` sets `immutable=1` so read-only snapshot verification
/// succeeds without creating `-wal`/`-shm` sidecars in the backup folder.
#[test]
fn n6_immutable_ro_uri_opens_legacy_wal_flagged_snapshot_without_sidecars() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let (store1, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store1);

    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();

    // Flip header bytes 18-19 of the backup DB to 02/02 (WAL mode) and update manifest SHA-256.
    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let backup_db = backup_dir.join(SERVER_DB_FILENAME);
    let mut bytes = fs::read(&backup_db).unwrap();
    bytes[18] = 2;
    bytes[19] = 2;
    fs::write(&backup_db, &bytes).unwrap();
    let new_sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    let mut manifest_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest_val["files"][SERVER_DB_FILENAME] = serde_json::Value::String(new_sha);
    manifest_val
        .as_object_mut()
        .unwrap()
        .remove("source_db_sha256");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest_val).unwrap(),
    )
    .unwrap();

    // Without `immutable=1`, opening a WAL-flagged DB with `?mode=ro` either fails or creates
    // `-shm` in the backup directory.
    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("immutable=1 must allow read-only inspection of a WAL-flagged snapshot");
    assert_eq!(report2.backup, BackupOutcome::AlreadyExists);
    drop(store2);

    assert!(
        !backup_dir.join("cashpilot.db-wal").exists(),
        "immutable read-only inspection must not create -wal in backup dir"
    );
    assert!(
        !backup_dir.join("cashpilot.db-shm").exists(),
        "immutable read-only inspection must not create -shm in backup dir"
    );
}

/// N6(b): `validate_existing_db_readonly` (CLI read-only validator) must refuse a symlinked DB.
#[cfg(unix)]
#[test]
fn n6_validate_existing_db_readonly_refuses_symlinked_db() {
    let real_dir = tempdir().unwrap();
    let real_db = real_dir.path().join("real.db");
    fs::copy(fixture_path("server_v22_main.db"), &real_db).unwrap();

    let dir = tempdir().unwrap();
    let link_db = dir.path().join(SERVER_DB_FILENAME);
    std::os::unix::fs::symlink(&real_db, &link_db).unwrap();

    let err = cashpilot_store_server::validate_existing_db_readonly(&link_db).unwrap_err();
    assert!(
        matches!(
            err,
            cashpilot_store_server::MigrationError::IncompatibleSchema(msg)
                if msg.contains("symlink")
        ),
        "validate_existing_db_readonly must refuse symlinked DB, got {err:?}"
    );
}

/// #1435 re-check P3: Inert config rows (such as `CASHPILOT_API_KEY`, which v23 upgrade deletes)
/// must be excluded from ciphertext key verification so a key that only decrypts an inert row
/// (and is wrong for every live row) is refused BEFORE v23 is committed.
#[test]
fn p3_inert_config_key_does_not_mask_wrong_key_before_upgrade() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let key_a = cashpilot_store_server::FernetKey::generate().unwrap();
    let key_b = cashpilot_store_server::FernetKey::generate().unwrap();
    let inert_val = format!("inert-{}", 101);
    let inert_enc = key_a.encrypt_value(&inert_val).unwrap();
    let retained_col = ["pawns", "api", "key"].join("_");
    let retained_val = format!("other-{}", 202);
    let retained_enc = key_b.encrypt_value(&retained_val).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM config", []).unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params!["CASHPILOT_API_KEY", &inert_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&retained_col, &retained_enc],
        )
        .unwrap();
    }

    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key_a.as_base64()),
            accept_unreadable_credentials: false,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Fernet(cashpilot_store_server::FernetError::KeyMismatch { .. })
        ),
        "key that only decrypts inert CASHPILOT_API_KEY must fail with KeyMismatch, got {err:?}"
    );

    // Crucial: DB must still be at v22 (never upgraded to v23 before refusing).
    let conn = Connection::open(&db_path).unwrap();
    let uv: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        uv, 22,
        "wrong key masked only by inert CASHPILOT_API_KEY must refuse BEFORE v23 is committed"
    );
}

/// Major 1 (p2v4 review): Through `ServerStore::open`, a v22 DB with a duplicate earnings reading
/// (schema cookie > 1, refused in `upgrade_schema` after backup) must leave only `backups/pre-4.0.0`
/// after 4 consecutive failed starts (never archiving and re-copying on every restart).
#[test]
fn major1_restart_loop_after_post_backup_refusal_keeps_single_snapshot() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    {
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             INSERT INTO earnings (platform, source, account_id, date, balance, currency)
             VALUES ('honeygain', 'server', '11111111-1111-4111-8111-111111111111', '2026-12-10', 99.0, 'USD');",
        )
        .unwrap();
    }

    for attempt in 0..4 {
        let err = ServerStore::open(
            dir.path(),
            OpenOptions {
                key_env: Some(fixture_key()),
                ..Default::default()
            },
        )
        .expect_err("duplicate earnings reading must refuse upgrade");
        assert!(
            err.to_string().contains("duplicate earnings"),
            "start {attempt}: expected duplicate earnings refusal, got: {err}"
        );
    }

    let mut names: Vec<String> = fs::read_dir(dir.path().join("backups"))
        .unwrap()
        .filter_map(|e| {
            let e = e.unwrap();
            e.file_type()
                .ok()
                .filter(|t| t.is_dir())
                .map(|_| e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![PRE_4_0_BACKUP_NAME.to_owned()],
        "4 failed starts on an unchanged DB must leave only pre-4.0.0, got {names:?}"
    );
}

/// Minor 1 (p2v5 review): after a refused start, the documented rollback
/// (`restore-backup pre-4.0.0`) writes the DELETE-mode snapshot back. The next start switches
/// the DB to WAL mode before it refuses again. Later refused starts must still reuse the one
/// snapshot and never take an extra full copy.
#[test]
fn minor1_restore_then_refused_retries_keep_single_snapshot() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    {
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             INSERT INTO earnings (platform, source, account_id, date, balance, currency)
             VALUES ('honeygain', 'server', '11111111-1111-4111-8111-111111111111', '2026-12-10', 99.0, 'USD');",
        )
        .unwrap();
    }
    let refused_open = |label: &str| {
        let err = ServerStore::open(
            dir.path(),
            OpenOptions {
                key_env: Some(fixture_key()),
                ..Default::default()
            },
        )
        .expect_err("duplicate earnings reading must refuse upgrade");
        assert!(
            err.to_string().contains("duplicate earnings"),
            "{label}: expected duplicate earnings refusal, got: {err}"
        );
    };
    let names = || {
        let mut names: Vec<String> = fs::read_dir(dir.path().join("backups"))
            .unwrap()
            .filter_map(|e| {
                let e = e.unwrap();
                e.file_type()
                    .ok()
                    .filter(|t| t.is_dir())
                    .map(|_| e.file_name().to_string_lossy().into_owned())
            })
            .collect();
        names.sort();
        names
    };

    refused_open("start before rollback");
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    for attempt in 1..=3 {
        refused_open(&format!("start {attempt} after rollback"));
        assert_eq!(
            names(),
            vec![PRE_4_0_BACKUP_NAME.to_owned()],
            "start {attempt} after rollback must reuse the single pre-4.0.0 snapshot"
        );
    }
}

/// CodeRabbit (#1451, main.rs): `upgrade --database` must hold `.migrate.lock` and refuse an
/// unfinished restore, so it never upgrades a half-restored or concurrently restored DB.
#[test]
fn cr_upgrade_database_cli_takes_migrate_lock_and_refuses_unfinished_restore() {
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");
    let run = |db: &Path| {
        std::process::Command::new(bin)
            .args(["upgrade", "--database", db.to_str().unwrap()])
            .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
            .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
            .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
            .output()
            .expect("run cashpilot-store-server")
    };
    let version = |db: &Path| -> i32 {
        Connection::open(db)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    };

    // 1. An unfinished restore blocks the upgrade.
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    fs::write(dir.path().join(RESTORE_IN_PROGRESS_FILENAME), b"x").unwrap();
    let out = run(&db);
    assert!(
        !out.status.success(),
        "unfinished restore must block upgrade"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("restore-backup did not finish"),
        "stderr must name the unfinished restore: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(version(&db), 22);

    // 2. A held migrate lock (for example a running restore) blocks the upgrade.
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let lock = MigrateLock::try_acquire(dir.path()).unwrap();
    let out = run(&db);
    assert!(
        !out.status.success(),
        "held migrate lock must block upgrade"
    );
    assert_eq!(version(&db), 22);
    drop(lock);

    // Control: with the lock free and no marker, the same command upgrades.
    let out = run(&db);
    assert!(
        out.status.success(),
        "upgrade must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_ne!(version(&db), 22);
}

/// CodeRabbit (#1451, store.rs:437): a start that snapshots a table-free SQLite file and stops
/// before creating the schema must not block the next start. A table-free snapshot is still
/// refused once the live DB holds tables.
#[test]
fn cr_table_free_snapshot_does_not_block_next_start() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    {
        let c = Connection::open(&db).unwrap();
        c.execute_batch("CREATE TABLE t(a); DROP TABLE t;").unwrap();
    }
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        let spec = cashpilot_store_server::BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }
    let (store, _report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("a table-free snapshot of a table-free live DB must not block startup");
    drop(store);
}

/// Round 3 review (surviving mutation): an interrupted restore records the files it keeps
/// live in its marker. With a non-empty list (a worker Docker record), a retry that would keep
/// another file is refused, and the identical retry completes.
#[test]
fn r3_interrupted_restore_records_a_non_empty_kept_list() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join(".fence_gated_stopped"), b"node-a\n").unwrap();
    fs::write(dir.path().join("a.txt"), b"old").unwrap();
    let spec = BackupSpec::worker(dir.path(), PRE_4_0_BACKUP_NAME);
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }
    fs::write(dir.path().join("a.txt"), b"new").unwrap();

    let err = restore_backup_with_fault(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        Some(BackupFault::BeforeRestoreRenames),
    )
    .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted), "got {err:?}");
    let marker_path = dir.path().join(RESTORE_IN_PROGRESS_FILENAME);
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(&marker_path).unwrap()).unwrap();
    assert_eq!(
        marker["kept_live"],
        serde_json::json!([".fence_gated_stopped"])
    );

    let err = cashpilot_store_server::restore_backup_keeping_live(
        dir.path(),
        PRE_4_0_BACKUP_NAME,
        &["a.txt"],
    )
    .unwrap_err();
    assert!(
        matches!(err, BackupError::RestoreInProgress(_)),
        "got {err:?}"
    );
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"new");

    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert!(!marker_path.exists());
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old");
    assert_eq!(
        fs::read(dir.path().join(".fence_gated_stopped")).unwrap(),
        b"node-a\n"
    );
}

/// CodeRabbit (#1451, round 3): `upgrade --database` commits the schema before it converts the
/// stored credentials. When that conversion then fails, the next start sees schema 23 and takes
/// no snapshot, so the command itself must have taken the `pre-4.0.0` snapshot before it wrote.
#[test]
fn cr_upgrade_database_cli_snapshots_before_a_conversion_that_fails() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let plaintext = |db: &Path| -> String {
        Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT value FROM config WHERE key = 'earnapp_token'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let before = plaintext(&db);
    assert!(
        !before.starts_with("enc:"),
        "fixture token must be plaintext"
    );
    // A trigger that refuses only the conversion's write: the schema upgrade still commits.
    Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER cr1451_block_enc BEFORE UPDATE ON config
             WHEN NEW.value LIKE 'enc:%' BEGIN SELECT RAISE(ABORT, 'conversion blocked'); END;",
        )
        .unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the conversion must fail: {stderr}");
    let version: i32 = Connection::open(&db)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        version, SCHEMA_VERSION,
        "the schema commits before the conversion"
    );

    let manifest_path = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(MANIFEST_FILENAME);
    assert!(
        manifest_path.is_file(),
        "a failed conversion after the schema commit must leave a recovery point"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["source_user_version"], 22);

    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).expect("the snapshot restores");
    let restored: i32 = Connection::open(&db)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(restored, 22);
    assert_eq!(plaintext(&db), before);
}

/// CodeRabbit (#1451, round 3): `upgrade --database` now also converts credentials, so it needs
/// the runtime key even when only the schema is behind. A refusal for the key must say so.
#[test]
fn cr_upgrade_database_cli_names_the_key_prerequisite() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db.to_str().unwrap()])
        .env_remove("CASHPILOT_ENCRYPTION_KEY")
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "a missing key must refuse: {stderr}");
    assert!(
        stderr.contains("also encrypts the stored credentials")
            && stderr.contains("CASHPILOT_ENCRYPTION_KEY_FILE"),
        "the refusal must name the key prerequisite: {stderr}"
    );
}

/// CodeRabbit (#1451, round 5, Arch Minor): a database already at schema 23 that still holds
/// plaintext credentials (e.g. from an earlier schema-only `upgrade --database`) must still get
/// a pre-conversion recovery snapshot before credentials are encrypted.
#[test]
fn r5_v23_with_plaintext_credentials_takes_pre_conversion_backup() {
    let make_v23_plaintext_db = |dir: &std::path::Path| -> (std::path::PathBuf, String) {
        let db = dir.join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        // Upgrade schema to 23 WITHOUT encrypting credentials (simulates merge-base CLI).
        cashpilot_store_server::upgrade_existing_to_v4(&db).unwrap();
        let conn = Connection::open(&db).unwrap();
        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, SCHEMA_VERSION);
        // 4.0.x left it at 23.
        conn.pragma_update(None, "user_version", 23).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('earnapp_auth_cookie', 'plain-token-v23')",
            [],
        )
        .unwrap();
        let plain = "plain-token-v23".to_owned();
        assert!(!dir.join("backups").exists());
        (db, plain)
    };

    // 1. `upgrade --database` CLI path
    let dir_cli = tempdir().unwrap();
    let (db_cli, plain_cli) = make_v23_plaintext_db(dir_cli.path());
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db_cli.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "upgrade CLI failed: {stderr}");
    let cli_manifest = dir_cli
        .path()
        .join("backups")
        .join(PRE_4_1_BACKUP_NAME)
        .join(MANIFEST_FILENAME);
    assert!(
        cli_manifest.is_file(),
        "v23 DB with plaintext credentials must get a pre-conversion snapshot on CLI upgrade"
    );
    let after_cli: String = Connection::open(&db_cli)
        .unwrap()
        .query_row(
            "SELECT value FROM config WHERE key = 'earnapp_auth_cookie'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(after_cli.starts_with("enc:"));
    restore_backup(dir_cli.path(), PRE_4_1_BACKUP_NAME).unwrap();
    let restored_cli: String = Connection::open(&db_cli)
        .unwrap()
        .query_row(
            "SELECT value FROM config WHERE key = 'earnapp_auth_cookie'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(restored_cli, plain_cli);

    // 2. `ServerStore::open` guarded-start path
    let dir_open = tempdir().unwrap();
    let (_db_open, _plain_open) = make_v23_plaintext_db(dir_open.path());
    let key = fixture_key();
    let (_store, report) = ServerStore::open(
        dir_open.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        matches!(report.backup, BackupOutcome::Created { .. }),
        "v23 DB with plaintext credentials must take a pre-conversion snapshot on open, got {:?}",
        report.backup
    );
}

/// CodeRabbit (#1451, round 5, Major): upgrading a separate custom database file in the server
/// data directory must not overwrite or archive the canonical `pre-4.0.0` server rollback target.
#[test]
fn r5_custom_database_upgrade_preserves_default_server_rollback() {
    let dir = tempdir().unwrap();
    let main_db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &main_db).unwrap();
    let key = fixture_key();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    let pre_manifest_path = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(MANIFEST_FILENAME);
    let pre_before = fs::read(&pre_manifest_path).unwrap();

    // Place a separate v22 `other.db` beside `cashpilot.db` and upgrade it via CLI.
    let other_db = dir.path().join("other.db");
    fs::copy(fixture_path("server_v22_main.db"), &other_db).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", other_db.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", key)
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "custom DB upgrade failed: {stderr}");

    // The canonical `pre-4.0.0` snapshot must be completely untouched and not archived.
    assert_eq!(
        fs::read(&pre_manifest_path).unwrap(),
        pre_before,
        "upgrading other.db must leave pre-4.0.0 manifest byte-identical"
    );
    assert!(
        !dir.path()
            .join("backups")
            .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
            .exists(),
        "upgrading other.db must not archive pre-4.0.0"
    );

    // `other.db` gets its own separate single-file backup label.
    let custom_label =
        cashpilot_store_server::custom_database_backup_label(PRE_4_0_BACKUP_NAME, "other.db");
    let custom_dir = dir.path().join("backups").join(&custom_label);
    let custom_manifest_path = custom_dir.join(MANIFEST_FILENAME);
    assert!(
        custom_manifest_path.is_file(),
        "custom DB must have its own backup at backups/{custom_label}"
    );
    let custom_manifest =
        cashpilot_store_server::read_manifest(&custom_dir, &custom_label).unwrap();
    assert!(custom_manifest.files.contains_key("other.db"));
    assert!(
        !custom_manifest.files.contains_key(SERVER_DB_FILENAME),
        "custom DB backup must not capture cashpilot.db"
    );
}

/// CodeRabbit (#1451, round 5, Major): a zero-byte `cashpilot.db` with a non-empty `-wal` must
/// be refused BEFORE any SQLite open in both `ServerStore::open` and `upgrade --database`, so
/// SQLite cannot delete the WAL.
#[test]
fn r5_zero_byte_db_with_wal_refused_before_sqlite_open() {
    let wal_payload = b"WAL-COMMITTED-BYTES-MUST-SURVIVE-REFUSAL";

    // 1. `ServerStore::open` path
    let dir_open = tempdir().unwrap();
    let db_open = dir_open.path().join(SERVER_DB_FILENAME);
    let wal_open = dir_open.path().join(format!("{SERVER_DB_FILENAME}-wal"));
    fs::write(&db_open, b"").unwrap();
    fs::write(&wal_open, wal_payload).unwrap();
    let err = ServerStore::open(dir_open.path(), OpenOptions::default()).unwrap_err();
    assert!(
        matches!(err, StoreError::Backup(BackupError::UnsafeDatabase(_))),
        "expected UnsafeDatabase before SQLite open, got {err:?}"
    );
    assert_eq!(
        fs::read(&wal_open).expect("WAL must still exist after ServerStore::open refusal"),
        wal_payload
    );

    // 2. `upgrade --database` CLI path (and `validate_existing_db_readonly`)
    let dir_cli = tempdir().unwrap();
    let db_cli = dir_cli.path().join(SERVER_DB_FILENAME);
    let wal_cli = dir_cli.path().join(format!("{SERVER_DB_FILENAME}-wal"));
    fs::write(&db_cli, b"").unwrap();
    fs::write(&wal_cli, wal_payload).unwrap();
    assert!(
        cashpilot_store_server::validate_existing_db_readonly(&db_cli).is_err(),
        "validate_existing_db_readonly must refuse zero-byte DB with WAL"
    );
    assert_eq!(
        fs::read(&wal_cli).expect("WAL must still exist after validate_existing_db_readonly"),
        wal_payload
    );
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db_cli.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .output()
        .expect("run cashpilot-store-server");
    assert!(
        !out.status.success(),
        "upgrade --database must refuse zero-byte DB with WAL"
    );
    assert_eq!(
        fs::read(&wal_cli).expect("WAL must still exist after upgrade --database refusal"),
        wal_payload
    );
}

/// CodeRabbit (#1451, round 5, Minor): if a previous start snapshotted a table-free
/// `cashpilot.db` and 3.x later initialized that file with real CashPilot tables, the next
/// upgrade must archive the table-free snapshot as stale and capture the live 3.x data rather
/// than failing with `CorruptBackup`. Nonempty unrelated snapshots must still be rejected.
#[test]
fn r5_table_free_snapshot_is_archived_when_live_db_has_3x_data() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    // 1. Create a table-free (v0, 0 tables) DB and snapshot it as `pre-4.0.0`.
    {
        let c = Connection::open(&db).unwrap();
        c.execute_batch("PRAGMA user_version = 0;").unwrap();
    }
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        create_pre_upgrade_backup(&BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME), &lock)
            .unwrap();
    }

    // 2. 3.x initializes the live DB with a real v22 CashPilot schema and data.
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let key = fixture_key();
    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .expect("live v22 DB must archive stale table-free snapshot instead of CorruptBackup");
    drop(store);
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    assert!(
        dir.path()
            .join("backups")
            .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
            .join(MANIFEST_FILENAME)
            .is_file(),
        "old table-free snapshot must be archived as pre-4.0.0-1"
    );
    let fresh_manifest = cashpilot_store_server::read_manifest(
        &dir.path().join("backups").join(PRE_4_0_BACKUP_NAME),
        PRE_4_0_BACKUP_NAME,
    )
    .unwrap();
    assert_eq!(fresh_manifest.source_user_version, Some(22));

    // Control: a nonempty unrelated snapshot is still rejected as CorruptBackup.
    let dir_bad = tempdir().unwrap();
    let db_bad = dir_bad.path().join(SERVER_DB_FILENAME);
    {
        let c = Connection::open(&db_bad).unwrap();
        c.execute_batch("CREATE TABLE foreign_stuff(x INT); PRAGMA user_version = 0;")
            .unwrap();
    }
    {
        let lock = MigrateLock::try_acquire(dir_bad.path()).unwrap();
        create_pre_upgrade_backup(
            &BackupSpec::server(dir_bad.path(), PRE_4_0_BACKUP_NAME),
            &lock,
        )
        .unwrap();
    }
    fs::copy(fixture_path("server_v22_main.db"), &db_bad).unwrap();
    let err = ServerStore::open(
        dir_bad.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::Backup(BackupError::CorruptBackup(_))),
        "nonempty unrelated snapshot must still be refused as CorruptBackup, got {err:?}"
    );
}

/// CodeRabbit (#1451, round 6, Arch Minor a): retrying a failed upgrade after schema 23 already
/// committed (with pending plaintext credentials) must keep the original verified 3.x `pre-4.0.0`
/// snapshot instead of archiving it and replacing `pre-4.0.0` with the schema-23 middle state.
#[test]
fn r6_retry_after_failed_conversion_keeps_original_pre_4_0_0_snapshot() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    // Block `enc:%` updates so schema 23 commits and credential conversion fails.
    Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER r6_block_enc BEFORE UPDATE ON config
             WHEN NEW.value LIKE 'enc:%' BEGIN SELECT RAISE(ABORT, 'conversion blocked'); END;",
        )
        .unwrap();

    let key = fixture_key();
    let first_err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .expect_err("first open must fail during credential conversion");
    let _ = first_err;

    let pre_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let manifest_before: serde_json::Value =
        serde_json::from_slice(&fs::read(pre_dir.join(MANIFEST_FILENAME)).unwrap()).unwrap();
    assert_eq!(manifest_before["source_user_version"], 22);

    // Schema 23 committed, plaintext still pending. Drop the trigger and retry.
    Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TRIGGER r6_block_enc;")
        .unwrap();

    let (_store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(key),
            ..Default::default()
        },
    )
    .expect("retry after dropping trigger must succeed");
    assert!(
        matches!(report.backup, BackupOutcome::AlreadyExists),
        "retry must reuse the original 3.x pre-4.0.0 snapshot, got {:?}",
        report.backup
    );

    let manifest_after: serde_json::Value =
        serde_json::from_slice(&fs::read(pre_dir.join(MANIFEST_FILENAME)).unwrap()).unwrap();
    assert_eq!(
        manifest_after["source_user_version"], 22,
        "pre-4.0.0 must still name the original v22 3.x snapshot, not the schema-23 middle state"
    );
    assert!(
        !dir.path()
            .join("backups")
            .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
            .exists(),
        "original pre-4.0.0 snapshot must not be moved to a numbered archive"
    );
}

/// CodeRabbit (#1451, round 6, Arch Minor b): file-mode `upgrade --database` must scope its
/// backup strictly to the selected database (and its SQLite sidecars), never capturing or
/// restoring unrelated sibling files even when the basename is `cashpilot.db`.
#[test]
fn r6_file_mode_upgrade_does_not_capture_sibling_files() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let sibling = dir.path().join("sibling_secret.txt");
    fs::write(&sibling, b"do-not-capture-me").unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "upgrade --database failed: {stderr}");

    let pre_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(pre_dir.join(MANIFEST_FILENAME)).unwrap()).unwrap();
    let files = manifest["files"].as_object().unwrap();
    assert!(
        files.contains_key(SERVER_DB_FILENAME),
        "backup must contain cashpilot.db"
    );
    assert!(
        !files.contains_key("sibling_secret.txt"),
        "file-mode upgrade --database must not capture sibling files: {files:?}"
    );
    assert!(
        !pre_dir.join("sibling_secret.txt").exists(),
        "sibling file must not be copied into backups/pre-4.0.0"
    );

    // Restoring `pre-4.0.0` rolls back cashpilot.db while leaving modified sibling files alone.
    fs::write(&sibling, b"modified-after-upgrade").unwrap();
    restore_backup(dir.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert_eq!(fs::read(&sibling).unwrap(), b"modified-after-upgrade");
}

/// CodeRabbit (#1451, round 6, 4960642980): `upgrade --database` must classify the canonical
/// `cashpilot.db` by filesystem identity (not filename spelling), so aliases resolving to the
/// same file use `pre-4.0.0` while distinct files use `pre-4.0.0-db-*` and print their label.
#[test]
fn r6_upgrade_database_classifies_canonical_by_file_identity() {
    let dir = tempdir().unwrap();
    let canonical = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &canonical).unwrap();
    let alias = dir.path().join("ALIAS_CASHPILOT.DB");
    fs::hard_link(&canonical, &alias).unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", alias.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "alias upgrade failed: {stderr}");

    assert!(
        dir.path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .join(MANIFEST_FILENAME)
            .is_file(),
        "alias with same file identity as cashpilot.db must use standard pre-4.0.0 label"
    );
    let custom_label = cashpilot_store_server::custom_database_backup_label(
        PRE_4_0_BACKUP_NAME,
        "ALIAS_CASHPILOT.DB",
    );
    assert!(
        !dir.path().join("backups").join(&custom_label).exists(),
        "alias must not create a custom backup label {custom_label}"
    );

    // Control: a distinct database file uses a custom label and prints it on stdout.
    let other = dir.path().join("other.db");
    fs::copy(fixture_path("server_v22_main.db"), &other).unwrap();
    let out2 = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", other.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(out2.status.success(), "other.db upgrade failed: {stderr2}");
    let other_label =
        cashpilot_store_server::custom_database_backup_label(PRE_4_0_BACKUP_NAME, "other.db");
    assert!(
        stdout2.contains(&other_label),
        "custom DB upgrade must print its backup label '{other_label}', got: {stdout2}"
    );
}

/// CodeRabbit (#1451, round 6, 4960642969 + N3; round 8, 4962335583): `sync_recorded_key_policy`
/// must surface I/O errors when persisting or clearing `backups/.key_policy`, and
/// `remove_data_folder_key` must persist the policy BEFORE unlinking `.fernet_key` so an I/O
/// failure leaves `.fernet_key` intact and retryable. Uses a directory at the marker path as a
/// deterministic conflict independent of runner privileges (`CAP_DAC_OVERRIDE`).
#[test]
fn r6_key_policy_sync_error_propagates_and_preserves_live_key() {
    let dir = tempdir().unwrap();
    let backups_dir = dir.path().join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let policy_path = backups_dir.join(cashpilot_store_server::KEY_POLICY_FILENAME);
    let ext_dir = tempdir().unwrap();
    let ext_key = ext_dir.path().join("ext.key");
    let key = fixture_key();
    fs::write(&ext_key, key).unwrap();
    fs::write(
        dir.path().join(cashpilot_store_server::FERNET_KEY_FILENAME),
        key,
    )
    .unwrap();

    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        Some(&ext_key),
        None,
        false,
        false,
    )
    .unwrap();

    // Place a directory at `.key_policy` so atomic rename fails deterministically regardless of
    // runner privileges.
    fs::create_dir(&policy_path).unwrap();
    let err = cashpilot_store_server::remove_data_folder_key(&resolved)
        .expect_err("remove_data_folder_key must fail when .key_policy is a directory");
    assert!(
        matches!(
            err,
            cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. }
        ),
        "expected KeyPolicySyncFailed, got {err:?}"
    );
    assert!(
        dir.path()
            .join(cashpilot_store_server::FERNET_KEY_FILENAME)
            .exists(),
        ".fernet_key must remain intact when policy persistence fails so removal can be retried"
    );

    // Remove the conflict and retry: removal succeeds and policy is recorded.
    fs::remove_dir(&policy_path).unwrap();
    cashpilot_store_server::remove_data_folder_key(&resolved)
        .expect("retry after removing conflicting directory must succeed");
    assert!(
        !dir.path()
            .join(cashpilot_store_server::FERNET_KEY_FILENAME)
            .exists()
    );
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::ExternalFile)
    );

    // Also verify clearing `.key_policy` surfaces errors deterministically when a directory
    // occupies the marker path, then succeeds once removed.
    fs::write(
        dir.path().join(cashpilot_store_server::FERNET_KEY_FILENAME),
        key,
    )
    .unwrap();
    fs::remove_file(&policy_path).unwrap();
    fs::create_dir(&policy_path).unwrap();
    let clear_err = cashpilot_store_server::sync_recorded_key_policy(dir.path(), &resolved)
        .expect_err("clearing .key_policy must fail when a directory occupies the marker path");
    fs::remove_dir(&policy_path).unwrap();
    assert!(
        matches!(
            clear_err,
            cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. }
        ),
        "expected KeyPolicySyncFailed on clear, got {clear_err:?}"
    );
    cashpilot_store_server::sync_recorded_key_policy(dir.path(), &resolved)
        .expect("retry clearing policy after removing conflicting directory must succeed");
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir.path()),
        None
    );
}

/// CodeRabbit (#1451, round 6, Carried 1): `backups/.key_policy` must be persisted BEFORE
/// fallible schema upgrade or credential conversion in both `ServerStore::open` and canonical
/// `upgrade --database`, so an offline restore after a mid-upgrade failure still preserves key
/// separation.
#[test]
fn r6_key_policy_recorded_before_fallible_upgrade_work() {
    // 1. Guarded open fails during credential conversion; `.key_policy` is already recorded.
    let dir_open = tempdir().unwrap();
    let db_open = dir_open.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_open).unwrap();
    Connection::open(&db_open)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER r6_block_enc BEFORE UPDATE ON config
             WHEN NEW.value LIKE 'enc:%' BEGIN SELECT RAISE(ABORT, 'conversion blocked'); END;",
        )
        .unwrap();
    let _ = ServerStore::open(
        dir_open.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect_err("conversion must fail");
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir_open.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::EnvironmentOnly),
        "guarded open must record .key_policy before fallible upgrade/conversion work"
    );

    // 2. Canonical `upgrade --database` CLI also records `.key_policy` before conversion.
    let dir_cli = tempdir().unwrap();
    let db_cli = dir_cli.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_cli).unwrap();
    Connection::open(&db_cli)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER r6_block_enc BEFORE UPDATE ON config
             WHEN NEW.value LIKE 'enc:%' BEGIN SELECT RAISE(ABORT, 'conversion blocked'); END;",
        )
        .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db_cli.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server");
    assert!(!out.status.success(), "conversion must fail");
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir_cli.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::EnvironmentOnly),
        "canonical upgrade --database must record .key_policy before fallible conversion"
    );
}

/// CodeRabbit (#1451, round 8, Major): if an interrupted first start leaves a table-free v0
/// snapshot and a populated schema-only v23 DB with plaintext credentials later occupies that
/// directory, `ServerStore::open` must archive the blank snapshot and snapshot the populated v23
/// DB before converting credentials.
#[test]
fn r8_store_open_replaces_blank_v0_snapshot_for_populated_v23_db() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);

    // 1. Leave a verified table-free v0 snapshot under `backups/pre-4.0.0`.
    {
        let conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "user_version", 0).unwrap();
    }
    {
        let lock = MigrateLock::try_acquire(dir.path()).unwrap();
        let spec = BackupSpec::server(dir.path(), PRE_4_0_BACKUP_NAME);
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }

    // 2. Place a populated schema-only v23 DB with plaintext credentials in the data dir.
    fs::remove_file(&db).unwrap();
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    cashpilot_store_server::upgrade_existing_to_v4(&db).unwrap();

    // 3. Guarded open must archive the blank v0 snapshot to `pre-4.0.0-1` and take a fresh
    //    pre-conversion snapshot of the populated v23 DB under `pre-4.0.0`.
    let (_store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("guarded open must archive blank v0 snapshot and convert credentials");
    assert!(
        matches!(report.backup, BackupOutcome::Created { .. }),
        "expected fresh snapshot of populated v23 DB, got {:?}",
        report.backup
    );
    assert!(
        dir.path()
            .join("backups")
            .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
            .join(MANIFEST_FILENAME)
            .is_file(),
        "blank v0 snapshot must be archived under pre-4.0.0-1"
    );
    let snap_db = dir
        .path()
        .join("backups")
        .join(PRE_4_0_BACKUP_NAME)
        .join(SERVER_DB_FILENAME);
    let conn =
        Connection::open_with_flags(&snap_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        tables > 0,
        "new pre-4.0.0 snapshot must contain the populated v23 database tables"
    );
}

/// CodeRabbit (#1451, round 8, Major + Architecture context): file-mode (`upgrade --database`) and
/// folder-mode (`compat upgrade --data-dir`) must never reuse each other's `pre-4.0.0` snapshot
/// in either direction, and must preserve the original recovery point under `pre-4.0.0-1`.
#[test]
fn r8_file_mode_and_folder_mode_upgrades_do_not_reuse_each_others_snapshot() {
    // Direction 1: file-mode creates DB-only `pre-4.0.0` and fails key preflight; folder-mode
    // then runs with a valid key and MUST archive the DB-only snapshot and capture siblings.
    let dir1 = tempdir().unwrap();
    let db1 = dir1.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db1).unwrap();
    fs::write(
        dir1.path()
            .join(cashpilot_store_server::FERNET_KEY_FILENAME),
        fixture_key(),
    )
    .unwrap();
    fs::write(dir1.path().join("sibling.txt"), b"original-sibling").unwrap();

    let out_file_fail = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db1.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", "/nonexistent/r8-bad.key")
        .env_remove("CASHPILOT_ENCRYPTION_KEY")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run file-mode upgrade");
    assert!(
        !out_file_fail.status.success(),
        "file-mode upgrade must fail with invalid key file"
    );

    let out_dir_ok = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args([
            "compat",
            "upgrade",
            "--data-dir",
            dir1.path().to_str().unwrap(),
        ])
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ENCRYPTION_KEY")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run folder-mode upgrade");
    let stderr1 = String::from_utf8_lossy(&out_dir_ok.stderr);
    assert!(
        out_dir_ok.status.success(),
        "folder-mode upgrade failed: {stderr1}"
    );

    let pre1: serde_json::Value = serde_json::from_slice(
        &fs::read(
            dir1.path()
                .join("backups")
                .join(PRE_4_0_BACKUP_NAME)
                .join(MANIFEST_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(pre1["scope"].as_str(), Some("data-dir"));
    assert!(
        pre1["files"]
            .as_object()
            .unwrap()
            .contains_key(cashpilot_store_server::FERNET_KEY_FILENAME),
        "folder-mode pre-4.0.0 must include .fernet_key"
    );
    assert!(
        pre1["files"]
            .as_object()
            .unwrap()
            .contains_key("sibling.txt"),
        "folder-mode pre-4.0.0 must include sibling files"
    );
    let arch1: serde_json::Value = serde_json::from_slice(
        &fs::read(
            dir1.path()
                .join("backups")
                .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
                .join(MANIFEST_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(arch1["scope"].as_str(), Some("database-only"));

    // Direction 2: folder-mode creates full-folder `pre-4.0.0` (e.g. before a failed key check or
    // via pre-upgrade backup); file-mode then runs and MUST archive the folder-mode snapshot and
    // create a DB-only `pre-4.0.0` so restoring `pre-4.0.0` leaves sibling files untouched.
    let dir2 = tempdir().unwrap();
    let db2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db2).unwrap();
    let sibling2 = dir2.path().join("sibling.txt");
    fs::write(&sibling2, b"original-sibling").unwrap();
    {
        let lock = MigrateLock::try_acquire(dir2.path()).unwrap();
        let spec = BackupSpec::server(dir2.path(), PRE_4_0_BACKUP_NAME);
        create_pre_upgrade_backup(&spec, &lock).unwrap();
    }

    let out_file_ok = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db2.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run file-mode upgrade");
    let stderr2 = String::from_utf8_lossy(&out_file_ok.stderr);
    assert!(
        out_file_ok.status.success(),
        "file-mode upgrade failed: {stderr2}"
    );

    let pre2: serde_json::Value = serde_json::from_slice(
        &fs::read(
            dir2.path()
                .join("backups")
                .join(PRE_4_0_BACKUP_NAME)
                .join(MANIFEST_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(pre2["scope"].as_str(), Some("database-only"));
    assert!(
        !pre2["files"]
            .as_object()
            .unwrap()
            .contains_key("sibling.txt"),
        "file-mode pre-4.0.0 must not capture sibling files"
    );
    let arch2: serde_json::Value = serde_json::from_slice(
        &fs::read(
            dir2.path()
                .join("backups")
                .join(format!("{PRE_4_0_BACKUP_NAME}-1"))
                .join(MANIFEST_FILENAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(arch2["scope"].as_str(), Some("data-dir"));
    assert!(
        arch2["files"]
            .as_object()
            .unwrap()
            .contains_key("sibling.txt"),
        "original folder-mode snapshot must be preserved at pre-4.0.0-1"
    );

    // Restoring file-mode `pre-4.0.0` leaves modified sibling files alone.
    fs::write(&sibling2, b"modified-after-upgrade").unwrap();
    restore_backup(dir2.path(), PRE_4_0_BACKUP_NAME).unwrap();
    assert_eq!(fs::read(&sibling2).unwrap(), b"modified-after-upgrade");
}

/// CodeRabbit (#1451, round 8, Minor, fernet.rs:797): when `backups/` cannot be opened for
/// directory sync (mode `0300` — writable + searchable, not readable), retrying key removal when
/// `.key_policy` already matches (or clearing `.key_policy`) must still sync `backups/`,
/// propagate `KeyPolicySyncFailed`, and keep `.fernet_key` intact.
#[cfg(unix)]
#[test]
fn r8_key_policy_syncs_backups_dir_on_matching_and_cleared_retry() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let backups_dir = dir.path().join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let ext_dir = tempdir().unwrap();
    let ext_key = ext_dir.path().join("ext.key");
    let key = fixture_key();
    fs::write(&ext_key, key).unwrap();
    let data_key = dir.path().join(cashpilot_store_server::FERNET_KEY_FILENAME);
    fs::write(&data_key, key).unwrap();

    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        Some(&ext_key),
        None,
        false,
        false,
    )
    .unwrap();

    // Mode 0300 allows creating/renaming/unlinking entries by name, but blocks opening the
    // directory itself for fsync (unless the runner holds CAP_DAC_OVERRIDE).
    fs::set_permissions(&backups_dir, fs::Permissions::from_mode(0o300)).unwrap();
    if fs::File::open(&backups_dir).is_ok() {
        // Privileged runner (e.g. root with CAP_DAC_OVERRIDE): restore mode and skip.
        fs::set_permissions(&backups_dir, fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    // Attempt 1: marker rename succeeds, `sync_dir` fails -> error returned, `.fernet_key` kept.
    let err1 = cashpilot_store_server::remove_data_folder_key(&resolved)
        .expect_err("first attempt must fail when backups/ cannot be synced");
    assert!(matches!(
        err1,
        cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. }
    ));
    assert!(
        data_key.exists(),
        ".fernet_key must stay intact after sync failure"
    );
    let policy_path = backups_dir.join(cashpilot_store_server::KEY_POLICY_FILENAME);
    assert_eq!(
        fs::read_to_string(&policy_path).unwrap(),
        "external-file\n",
        "first attempt must have renamed .key_policy into place before sync_dir failed"
    );

    // Attempt 2 (retry while backups/ is still 0300): `.key_policy` already contains
    // "external-file\n", so the matching-text branch MUST still sync `backups/` and fail.
    let err2 = cashpilot_store_server::remove_data_folder_key(&resolved)
        .expect_err("retry with matching marker text must still sync backups/ and fail");
    assert!(matches!(
        err2,
        cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. }
    ));
    assert!(
        data_key.exists(),
        ".fernet_key must stay intact on retry until backups/ sync succeeds"
    );

    // Clearing `.key_policy` under mode 0300 unlinks the marker by name, then MUST fail sync.
    let clear_err = cashpilot_store_server::sync_recorded_key_policy(dir.path(), &resolved)
        .expect_err("clearing .key_policy must sync backups/ and fail under mode 0300");
    assert!(matches!(
        clear_err,
        cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. }
    ));
    assert_eq!(
        fs::File::open(&policy_path).unwrap_err().kind(),
        std::io::ErrorKind::NotFound,
        "clearing .key_policy must have unlinked the marker before sync_dir failed"
    );

    // Restoring 0700 allows retry to succeed cleanly.
    fs::set_permissions(&backups_dir, fs::Permissions::from_mode(0o700)).unwrap();
    cashpilot_store_server::remove_data_folder_key(&resolved)
        .expect("retry after restoring backups/ permissions must succeed");
    assert!(!data_key.exists());
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::ExternalFile)
    );
}

/// Round 9 (Minor, fernet.rs:736): a whitespace-only `.fernet_key` does not supply a usable key,
/// so when `CASHPILOT_ENCRYPTION_KEY` is active, `sync_recorded_key_policy` must record
/// `environment-only` instead of clearing `.key_policy`.
#[test]
fn r9_blank_data_key_records_environment_only_policy() {
    let dir = tempdir().unwrap();
    let backups_dir = dir.path().join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let key = fixture_key();
    fs::write(dir.path().join(FERNET_KEY_FILENAME), "   \n\t  ").unwrap();

    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        None,
        Some(key),
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved.source, cashpilot_store_server::KeySource::Env);

    cashpilot_store_server::sync_recorded_key_policy(dir.path(), &resolved).unwrap();
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::EnvironmentOnly),
        "whitespace-only .fernet_key must not count as a usable live copy"
    );
}

/// Round 9 (Minor x2, fernet.rs:780): the key-policy writer must not accept a symlink as a
/// synchronized marker (it must replace it with a regular file readable by the offline reader),
/// and must reject a non-regular policy file (FIFO) without blocking.
#[cfg(unix)]
#[test]
fn r9_key_policy_writer_replaces_symlink_and_rejects_fifo() {
    use std::os::unix::fs::symlink;

    // 1. Symlink containing "external-file\n" must be atomically replaced with a regular file.
    let dir = tempdir().unwrap();
    let backups_dir = dir.path().join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let ext_dir = tempdir().unwrap();
    let ext_key = ext_dir.path().join("ext.key");
    let key = fixture_key();
    fs::write(&ext_key, key).unwrap();
    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    fs::write(&data_key, key).unwrap();

    let target = ext_dir.path().join("fake_policy");
    fs::write(&target, "external-file\n").unwrap();
    let policy_path = backups_dir.join(cashpilot_store_server::KEY_POLICY_FILENAME);
    symlink(&target, &policy_path).unwrap();

    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        Some(&ext_key),
        None,
        false,
        false,
    )
    .unwrap();
    cashpilot_store_server::remove_data_folder_key(&resolved).unwrap();
    assert!(
        !fs::symlink_metadata(&policy_path)
            .unwrap()
            .file_type()
            .is_symlink(),
        ".key_policy must be a regular file, not a symlink, after sync"
    );
    assert_eq!(
        cashpilot_store_server::read_recorded_key_policy(dir.path()),
        Some(cashpilot_store_server::RecordedKeyPolicy::ExternalFile),
        "offline reader must accept the synchronized marker"
    );

    // 2. FIFO at backups/.key_policy must return KeyPolicySyncFailed promptly without blocking.
    let fifo_dir = tempdir().unwrap();
    let fifo_backups = fifo_dir.path().join("backups");
    fs::create_dir_all(&fifo_backups).unwrap();
    let fifo_path = fifo_backups.join(cashpilot_store_server::KEY_POLICY_FILENAME);
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("mkfifo available on unix");
    assert!(status.success());

    let fifo_resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        fifo_dir.path(),
        &fifo_dir.path().join(SERVER_DB_FILENAME),
        None,
        Some(key),
        false,
        false,
    )
    .unwrap();
    let fifo_root = fifo_dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = cashpilot_store_server::sync_recorded_key_policy(&fifo_root, &fifo_resolved);
        let _ = tx.send(res);
    });
    let res = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("sync_recorded_key_policy must not block on a FIFO");
    assert!(
        matches!(
            res,
            Err(cashpilot_store_server::FernetError::KeyPolicySyncFailed { .. })
        ),
        "expected KeyPolicySyncFailed for FIFO, got {res:?}"
    );
}

/// Round 9b (F4): an unreadable leftover `.fernet_key` beside an external key file must fail
/// closed with an error naming `.fernet_key`, not `backups/.key_policy`.
#[cfg(unix)]
#[test]
fn r9b_unreadable_data_key_error_names_fernet_key() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let backups_dir = dir.path().join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let ext_dir = tempdir().unwrap();
    let ext_key = ext_dir.path().join("ext.key");
    let key = fixture_key();
    fs::write(&ext_key, key).unwrap();

    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    fs::write(&data_key, key).unwrap();

    let resolved = cashpilot_store_server::resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        Some(&ext_key),
        None,
        false,
        false,
    )
    .unwrap();

    fs::set_permissions(&data_key, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&data_key).is_err() {
        let err = cashpilot_store_server::sync_recorded_key_policy(dir.path(), &resolved)
            .expect_err("unreadable .fernet_key must fail closed");
        let msg = err.to_string();
        assert!(
            msg.contains(FERNET_KEY_FILENAME),
            "error must name .fernet_key, got: {msg}"
        );
        assert!(
            !msg.contains(cashpilot_store_server::KEY_POLICY_FILENAME),
            "error must not misblame backups/.key_policy, got: {msg}"
        );
    }
    let _ = fs::set_permissions(&data_key, fs::Permissions::from_mode(0o600));
}
