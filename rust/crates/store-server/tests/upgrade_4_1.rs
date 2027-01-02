//! Schema 24 and the way back to 4.0.x, with the real 3.x database as the origin.

use std::fs;
use std::path::{Path, PathBuf};

use cashpilot_store_server::{
    BackupOutcome, MANIFEST_FILENAME, MigrationError, OpenOptions, OpenReport, PRE_4_0_BACKUP_NAME,
    PRE_4_1_BACKUP_NAME, SCHEMA_VERSION, SERVER_DB_FILENAME, ServerStore,
    restore_server_backup_keeping_live_where, upgrade_to_v4,
};
use rusqlite::{Connection, types::FromSql};
use tempfile::tempdir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn open(data: &Path) -> OpenReport {
    let (_store, report) = ServerStore::open(data, OpenOptions::default()).unwrap();
    report
}

fn sql(data: &Path, statement: &str) {
    Connection::open(data.join(SERVER_DB_FILENAME))
        .unwrap()
        .execute_batch(statement)
        .unwrap();
}

fn read<T: FromSql>(db: &Path, query: &str) -> T {
    Connection::open(db)
        .unwrap()
        .query_row(query, [], |row| row.get(0))
        .unwrap()
}

fn restore(data: &Path, label: &str) {
    restore_server_backup_keeping_live_where(data, label, &[], |_, _| false).unwrap();
}

/// A database as 4.0.x leaves it: schema 23, without the tables of 4.1.
fn folder_4_0(data: &Path) {
    open(data);
    sql(
        data,
        "DROP TABLE worker_identities; DROP TABLE desktop_instances;
         DELETE FROM migrations WHERE name LIKE 'v24%';
         INSERT INTO workers (client_id, api_key_enc, key_confirmed) VALUES ('w', 'key-4.0', 1);
         PRAGMA user_version = 23;",
    );
    // As after an upgrade long ago whose snapshot the user damaged: 4.1 must not read it.
    let old = data.join("backups").join(PRE_4_0_BACKUP_NAME);
    fs::write(old.join(MANIFEST_FILENAME), "damaged").unwrap();
}

#[test]
fn upgrades_4_0_and_goes_back_twice() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    let live = data.join(SERVER_DB_FILENAME);
    let version = || read::<i32>(&live, "PRAGMA user_version");
    let key = |db: &Path| read::<String>(db, "SELECT api_key_enc FROM workers");
    folder_4_0(data);

    let report = open(data);
    assert!(matches!(report.backup, BackupOutcome::Created { .. }));
    assert_eq!(report.upgrade.previous_version, 23);
    assert_eq!(version(), SCHEMA_VERSION);
    assert_eq!(
        report.upgrade.applied,
        ["v24.table.worker_identities", "v24.table.desktop_instances"]
    );
    let snapshot =
        |label: &str| -> PathBuf { data.join("backups").join(label).join(SERVER_DB_FILENAME) };
    assert_eq!(
        read::<i32>(&snapshot(PRE_4_1_BACKUP_NAME), "PRAGMA user_version"),
        23
    );

    // Pairing replaces the worker's key and pins it. A restart takes no snapshot.
    sql(
        data,
        "UPDATE workers SET api_key_enc = 'key-paired';
         INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, 'aa');",
    );
    assert!(matches!(
        open(data).backup,
        BackupOutcome::SkippedUpToDate { .. }
    ));

    restore(data, PRE_4_1_BACKUP_NAME);
    assert_eq!((version(), key(&live)), (23, "key-4.0".to_owned()));
    assert_eq!(
        read::<i64>(
            &live,
            "SELECT count(*) FROM sqlite_master WHERE name = 'worker_identities'"
        ),
        0
    );

    // 4.0.x rotates the key and runs on. The second upgrade protects that.
    sql(data, "UPDATE workers SET api_key_enc = 'key-rotated';");
    assert!(matches!(open(data).backup, BackupOutcome::Created { .. }));
    assert_eq!(key(&snapshot(PRE_4_1_BACKUP_NAME)), "key-rotated");
    assert_eq!(key(&snapshot("pre-4.1.0-1")), "key-4.0");
    assert_eq!(
        read::<i64>(&live, "SELECT count(*) FROM worker_identities"),
        0,
        "the first pairing came back"
    );

    sql(data, "UPDATE workers SET api_key_enc = 'key-paired-2';");
    restore(data, PRE_4_1_BACKUP_NAME);
    assert_eq!((version(), key(&live)), (23, "key-rotated".to_owned()));
}

/// 3.x straight to 4.1 has one snapshot, and its name says where it leads.
#[test]
fn a_3x_database_keeps_the_pre_4_0_label() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture("server_v0_3_0.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    let backups = dir.path().join("backups");
    ServerStore::open(
        dir.path(),
        OpenOptions {
            accept_unreadable_credentials: true,
            key_env: Some("MDEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIzNDU2Nzg5MDE="),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(backups.join(PRE_4_0_BACKUP_NAME).is_dir());
    assert!(!backups.join(PRE_4_1_BACKUP_NAME).exists());
}

/// A pin must go with the worker, also on a connection without foreign keys.
#[test]
fn removing_a_worker_removes_its_identity_and_desktops() {
    for foreign_keys in ["ON", "OFF"] {
        let dir = tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        store
            .with_connection(|db| {
                db.execute_batch(&format!(
                    "PRAGMA foreign_keys = {foreign_keys};
                     INSERT INTO workers (id, client_id) VALUES (1, 'gone'), (2, 'stays');
                     INSERT INTO worker_identities (worker_id, endpoint_id)
                         VALUES (1, 'aa'), (2, 'bb');
                     INSERT INTO desktop_instances (worker_id, instance_id)
                         VALUES (1, 'default'), (2, 'default');"
                ))
            })
            .unwrap();
        assert!(store.delete_worker_tx(1).unwrap());
        for table in ["worker_identities", "desktop_instances"] {
            let left: Vec<i64> = store
                .with_connection(|db| {
                    db.prepare(&format!("SELECT worker_id FROM {table}"))?
                        .query_map([], |row| row.get(0))?
                        .collect::<Result<_, _>>()
                })
                .unwrap();
            assert_eq!(left, [2], "{table}, foreign keys {foreign_keys}");
        }
    }
}

#[test]
fn a_4_1_table_with_other_columns_stops_the_upgrade() {
    let dir = tempdir().unwrap();
    folder_4_0(dir.path());
    sql(
        dir.path(),
        "CREATE TABLE worker_identities (worker_id INTEGER PRIMARY KEY);",
    );
    let db = dir.path().join(SERVER_DB_FILENAME);
    assert!(matches!(
        upgrade_to_v4(&db),
        Err(MigrationError::IncompatibleSchema(_))
    ));
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 23);
}

/// Without the copy there is no way back, so the start must end before it changes the database.
#[test]
fn a_start_that_cannot_make_the_copy_leaves_the_database_of_4_0() {
    let dir = tempdir().unwrap();
    let data = dir.path();
    let live = data.join(SERVER_DB_FILENAME);
    folder_4_0(data);
    // No folder can be made where a file is, on any system and for any user.
    let backups = data.join("backups");
    fs::remove_dir_all(&backups).unwrap();
    fs::write(&backups, "in the way").unwrap();

    assert!(ServerStore::open(data, OpenOptions::default()).is_err());
    assert_eq!(read::<i32>(&live, "PRAGMA user_version"), 23);
    assert_eq!(
        read::<i64>(
            &live,
            "SELECT count(*) FROM sqlite_master
             WHERE name IN ('worker_identities', 'desktop_instances')"
        ),
        0
    );

    // The next start, with the cause gone, makes the copy and then upgrades.
    fs::remove_file(&backups).unwrap();
    assert!(matches!(open(data).backup, BackupOutcome::Created { .. }));
    assert_eq!(read::<i32>(&live, "PRAGMA user_version"), SCHEMA_VERSION);
}
