use std::fs;
use std::path::Path;

use cashpilot_store_server::upgrade::upgrade_to_v4_with_fault;
use cashpilot_store_server::{
    ENC_PREFIX, INERT_CONFIG_KEYS, KeyVerifyOutcome, MigrationError, OpenOptions,
    SERVER_DB_FILENAME, ServerStore, UpgradeFault, V4_SCHEMA_VERSION, upgrade_to_v4,
};
use rusqlite::{Connection, types::FromSql};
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
        use sha2::{Digest as _, Sha256};
        let digest = Sha256::digest(b"cashpilot-fernet-fixture-v1");
        base64::engine::general_purpose::URL_SAFE.encode(digest)
    })
    .as_str()
}

fn read<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// Matrix row 2: CashPilot 3.0.0 (user_version=0, legacy workers, duplicate earnings) -> 4.0.
#[test]
fn matrix_row_2_upgrade_from_3_0_legacy_fixture() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v0_3_0.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.upgrade.previous_version, 0);
    assert_eq!(report.upgrade.current_version, V4_SCHEMA_VERSION);
    assert_eq!(report.key_verify, KeyVerifyOutcome::Matched);
    assert_eq!(
        report.upgrade.removed_inert_keys,
        vec!["CASHPILOT_HOSTNAME_PREFIX"]
    );
    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-30")
    );
    assert_eq!(
        read::<i32>(store.connection(), "PRAGMA user_version"),
        V4_SCHEMA_VERSION
    );
    assert_eq!(
        read::<String>(
            store.connection(),
            "SELECT client_id FROM workers WHERE id=1"
        ),
        "box-30"
    );
    assert_eq!(
        read::<i64>(store.connection(), "SELECT count(*) FROM earnings"),
        1
    );
    assert_eq!(
        read::<i64>(store.connection(), "SELECT count(*) FROM source_accounts"),
        1
    );
    assert!(!store.migrations_history().unwrap().is_empty());
    drop(store);

    // Second start changes nothing
    let (store2, report2) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(report2.upgrade.applied.is_empty());
    assert!(report2.upgrade.removed_inert_keys.is_empty());
    assert!(report2.encrypted_legacy_keys.is_empty());
    assert_eq!(
        store2.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-30")
    );
}

/// Matrix row 3: v3.7.0 (schema 21) -> 4.0.
#[test]
fn matrix_row_3_upgrade_from_v21_fixture() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v21_3_7.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.upgrade.previous_version, 21);
    assert_eq!(report.upgrade.current_version, V4_SCHEMA_VERSION);
    assert_eq!(
        report.upgrade.removed_inert_keys,
        vec!["CASHPILOT_API_KEY", "TZ"]
    );
    assert_eq!(report.encrypted_legacy_keys, vec!["earnapp_token"]);

    // Existing encrypted credential and newly-encrypted legacy credential both decrypt
    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-21")
    );
    assert_eq!(
        store.get_config("earnapp_token").unwrap().as_deref(),
        Some("legacy-plain-v21")
    );
    let raw_tok: String = read(
        store.connection(),
        "SELECT value FROM config WHERE key='earnapp_token'",
    );
    assert!(raw_tok.starts_with(ENC_PREFIX));

    // Worker api_key_enc decrypts with the same Fernet key
    let wk_enc: String = read(
        store.connection(),
        "SELECT api_key_enc FROM workers WHERE client_id='worker-uuid-21'",
    );
    assert_eq!(
        store.fernet().decrypt_value(&wk_enc).unwrap(),
        "wk-secret-v21-key"
    );
    assert_eq!(
        read::<i64>(store.connection(), "SELECT count(*) FROM source_accounts"),
        1
    );
}

/// Matrix row 4: Python main (schema 22) -> 4.0, including §7 #50 legacy env_vars_encrypted read.
#[test]
fn matrix_row_4_upgrade_from_python_main_v22_fixture() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.upgrade.previous_version, 22);
    assert_eq!(report.upgrade.current_version, V4_SCHEMA_VERSION);
    assert_eq!(
        report.upgrade.removed_inert_keys.len(),
        INERT_CONFIG_KEYS.len()
    );
    assert_eq!(report.encrypted_legacy_keys, vec!["earnapp_token"]);

    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-22")
    );
    assert_eq!(
        store.get_config("supporter_key").unwrap().as_deref(),
        Some("sup-key-v22-secret")
    );
    assert_eq!(
        store.get_config("drift_ignored").unwrap().as_deref(),
        Some(r#"["honeygain"]"#)
    );
    assert_eq!(
        store.get_config("_background_locale").unwrap().as_deref(),
        Some("es")
    );
    assert_eq!(
        store.list_config_prefix("_removed_deployment:").unwrap(),
        vec![(
            "_removed_deployment:pawns".to_owned(),
            "2026-12-01T00:00:00Z".to_owned()
        )]
    );

    // §7 #50: legacy deployments.env_vars_encrypted is kept and readable
    let legacy = store.legacy_deployment_env_vars().unwrap();
    assert_eq!(
        legacy,
        vec![(
            "mystnode".to_owned(),
            r#"{"WALLET_SEED":"abandon ability able"}"#.to_owned()
        )]
    );
}

/// Matrix row 18: interrupted schema upgrade rolls back cleanly, next start resumes and succeeds.
#[test]
fn matrix_row_18_interrupted_upgrade_resumes_cleanly() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v21_3_7.db"), &db_path).unwrap();

    let err = upgrade_to_v4_with_fault(&db_path, Some(UpgradeFault::BeforeCommit)).unwrap_err();
    assert!(matches!(err, MigrationError::Interrupted));

    // Rolled back: still user_version 21, no migrations table, inert keys untouched
    {
        let db = Connection::open(&db_path).unwrap();
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
        let has_migrations: bool = read(
            &db,
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='migrations')",
        );
        assert!(!has_migrations);
    }

    // Resume succeeds cleanly
    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.previous_version, 21);
    assert_eq!(report.current_version, V4_SCHEMA_VERSION);
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), V4_SCHEMA_VERSION);
    assert_eq!(read::<String>(&db, "PRAGMA integrity_check"), "ok");
}

/// Matrix row 19: three consecutive runs change nothing after the first run.
#[test]
fn matrix_row_19_three_runs_are_idempotent() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let first = upgrade_to_v4(&db_path).unwrap();
    assert!(!first.applied.is_empty());
    let migrations_after_first: i64 = {
        let db = Connection::open(&db_path).unwrap();
        read(&db, "SELECT count(*) FROM migrations")
    };

    for _ in 0..2 {
        let retry = upgrade_to_v4(&db_path).unwrap();
        assert_eq!(retry.previous_version, V4_SCHEMA_VERSION);
        assert!(retry.applied.is_empty());
        assert!(retry.removed_inert_keys.is_empty());
        let db = Connection::open(&db_path).unwrap();
        assert_eq!(
            read::<i64>(&db, "SELECT count(*) FROM migrations"),
            migrations_after_first
        );
    }
}

/// Matrix row 20 (tag-only rollback + re-upgrade): 3.x writes rows & rewrites user_version,
/// then 4.0 re-upgrades cleanly without data loss.
#[test]
fn matrix_row_20_rollback_to_3x_then_reupgrade_to_4_0() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    upgrade_to_v4(&db_path).unwrap();

    // Simulate a 3.7.x run in between: inserts a row using the 3.x columns (account_id defaults to '')
    // and rewrites PRAGMA user_version = 21.
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO earnings (platform, source, date, balance, currency) VALUES ('pawns', 'server', '2026-12-12', 4.25, 'USD')",
            [],
        )
        .unwrap();
        db.pragma_update(None, "user_version", 21).unwrap();
    }

    // Re-upgrade to 4.0
    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.previous_version, 21);
    assert_eq!(report.current_version, V4_SCHEMA_VERSION);
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), V4_SCHEMA_VERSION);
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM source_accounts WHERE platform='pawns'"
        ),
        1
    );
}

#[test]
fn rejects_negative_and_future_schema_versions() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("future.db");
    for bad in [-1, V4_SCHEMA_VERSION + 1] {
        let db = Connection::open(&db_path).unwrap();
        db.pragma_update(None, "user_version", bad).unwrap();
        drop(db);
        assert!(matches!(
            upgrade_to_v4(&db_path),
            Err(MigrationError::UnsupportedVersion(v)) if v == bad
        ));
    }
}
