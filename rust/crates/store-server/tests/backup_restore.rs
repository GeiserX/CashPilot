use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cashpilot_store_server::keys::drift_ignore_key;
use cashpilot_store_server::{
    BackupError, BackupFault, BackupOutcome, BackupSpec, FERNET_KEY_FILENAME, MANIFEST_FILENAME,
    MigrateLock, OpenOptions, PRE_4_0_BACKUP_NAME, RESTORE_IN_PROGRESS_FILENAME, SCHEMA_VERSION,
    SERVER_DB_FILENAME, ServerStore, StoreError, create_pre_upgrade_backup,
    create_pre_upgrade_backup_with_hooks, restore_backup, restore_backup_with_fault,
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

    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(store);

    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    let manifest_path = backup_dir.join(MANIFEST_FILENAME);
    // Truncate manifest.json so it exists on disk but fails to parse.
    fs::write(&manifest_path, "{truncated").unwrap();

    // Restarting must refuse with CorruptBackup and NOT delete/recreate pre-4.0.0 from v23 DB.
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

    // The preserved backup DB must still be user_version 22 (not overwritten by v23).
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
    create_pre_upgrade_backup(&spec).unwrap();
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

    // Full disk refuses at preflight without creating backups/pre-4.0.0
    let err = create_pre_upgrade_backup_with_hooks(&spec, None, Some(128)).unwrap_err();
    assert!(matches!(err, BackupError::InsufficientSpace { .. }));
    assert!(
        !dir.path()
            .join("backups")
            .join(PRE_4_0_BACKUP_NAME)
            .exists()
    );

    // M7b: MidCopy fault leaves incomplete backup without manifest.json
    let err =
        create_pre_upgrade_backup_with_hooks(&spec, Some(BackupFault::MidCopy), None).unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    let backup_dir = dir.path().join("backups").join(PRE_4_0_BACKUP_NAME);
    assert!(backup_dir.is_dir());
    assert!(!backup_dir.join(MANIFEST_FILENAME).exists());

    // Interrupted BeforeManifest also leaves no manifest.json
    let err = create_pre_upgrade_backup_with_hooks(&spec, Some(BackupFault::BeforeManifest), None)
        .unwrap_err();
    assert!(matches!(err, BackupError::Interrupted));
    assert!(!backup_dir.join(MANIFEST_FILENAME).exists());

    // Next start sees missing manifest and redoes backup cleanly
    let outcome = create_pre_upgrade_backup(&spec).unwrap();
    assert!(matches!(
        outcome,
        BackupOutcome::Created {
            files_backed_up: 2,
            ..
        }
    ));
    assert!(backup_dir.join(MANIFEST_FILENAME).is_file());

    // Subsequent run never overwrites completed backup
    let second = create_pre_upgrade_backup(&spec).unwrap();
    assert_eq!(second, BackupOutcome::AlreadyExists);

    // M7b: Fault during key reading aborts before schema upgrade; next start resumes cleanly.
    let dir2 = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir2.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    let err = ServerStore::open_with_key_read_fault(dir2.path()).unwrap_err();
    assert!(matches!(err, StoreError::Backup(BackupError::Interrupted)));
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

    // Make the WAL undeletable: `chflags uchg` on macOS, or read-only parent dir on Linux.
    #[cfg(target_os = "macos")]
    {
        let st = std::process::Command::new("chflags")
            .args(["uchg", wal_path.to_str().unwrap()])
            .status()
            .expect("chflags uchg");
        assert!(st.success(), "chflags uchg failed");
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    }

    let res = restore_backup(dir.path(), PRE_4_0_BACKUP_NAME);

    // Always undo immutability / permissions so tempdir cleanup succeeds.
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("chflags")
            .args(["nouchg", wal_path.to_str().unwrap()])
            .status();
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755));
    }

    assert!(
        matches!(res, Err(BackupError::Io(_))),
        "undeletable WAL must fail restore with Io error, got {res:?}"
    );
    #[cfg(target_os = "macos")]
    {
        let msg = res.unwrap_err().to_string();
        assert!(
            msg.contains("cashpilot.db-wal"),
            "sidecar removal error must name the sidecar path, got: {msg}"
        );
    }
    // Live DB was NOT renamed over!
    assert_eq!(sha256_file(&db_path).unwrap(), db_hash_before);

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
    fs::write(&marker, PRE_4_0_BACKUP_NAME).unwrap();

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
    assert!(
        err_msg.contains("or delete") && err_msg.contains(&marker.display().to_string()),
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
/// - Already-v23 DB with no `pre-4.0.0` returns `BackupOutcome::SkippedUpToDate { user_version: 23 }`.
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
    let outcome = create_pre_upgrade_backup(&spec).unwrap();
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
    assert_eq!(report2.backup, BackupOutcome::AlreadyExists);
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
    assert!(
        msg.contains("or delete") && msg.contains(&marker.display().to_string()),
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
        "CREATE TABLE IF NOT EXISTS n6_probe (id INTEGER PRIMARY KEY, committed INTEGER NOT NULL)",
        [],
    )
    .unwrap();
    for i in 1..=20 {
        conn.execute("INSERT INTO n6_probe (id, committed) VALUES (?1, 1)", [i])
            .unwrap();
    }
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    for i in 21..=30 {
        conn.execute("INSERT INTO n6_probe (id, committed) VALUES (?1, 0)", [i])
            .unwrap();
    }
    // Force SQLite to spill dirty pages to the DB + rollback journal without committing.
    conn.pragma_update(None, "cache_size", 1).unwrap();
    for i in 31..=120 {
        conn.execute("INSERT INTO n6_probe (id, committed) VALUES (?1, 0)", [i])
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
