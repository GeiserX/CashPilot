use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cashpilot_store_server::upgrade::upgrade_to_v4_with_fault;
use cashpilot_store_server::{
    ENC_PREFIX, FernetError, FernetKey, INERT_CONFIG_KEYS, KeySource, KeyVerifyOutcome,
    MigrationError, OpenOptions, SCHEMA_VERSION, SERVER_DB_FILENAME, ServerStore, StoreError,
    UpgradeFault, upgrade_existing_to_v4, upgrade_to_v4,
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

/// Dump `sqlite_master` (`type, name, sql`) and every table's rows ordered by `rowid`
/// for M2 byte-equal idempotency checks.
fn dump_database_bytes(path: &Path) -> Vec<u8> {
    let conn = Connection::open(path).unwrap();
    let mut out = String::new();

    let mut master = conn
        .prepare(
            "SELECT type, name, coalesce(sql, '') FROM sqlite_master
             WHERE name NOT LIKE 'sqlite_%'
             ORDER BY type, name",
        )
        .unwrap();
    let objects: Vec<(String, String, String)> = master
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for (kind, name, sql) in &objects {
        out.push_str(&format!("OBJ|{kind}|{name}|{sql}\n"));
    }

    let tables: Vec<String> = objects
        .into_iter()
        .filter(|(k, _, _)| k == "table")
        .map(|(_, n, _)| n)
        .collect();
    let mut all_rows: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for table in tables {
        let query = format!("SELECT * FROM \"{table}\" ORDER BY rowid");
        let mut stmt = conn.prepare(&query).unwrap();
        let cols = stmt.column_count();
        let rows: Vec<String> = stmt
            .query_map([], |row| {
                let mut cells = Vec::with_capacity(cols);
                for i in 0..cols {
                    cells.push(format!("{:?}", row.get_ref(i)?));
                }
                Ok(cells.join("|"))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        all_rows.insert(table, rows);
    }
    for (table, rows) in all_rows {
        out.push_str(&format!("TABLE|{table}|{}\n", rows.len()));
        for row in rows {
            out.push_str(&format!("ROW|{table}|{row}\n"));
        }
    }
    out.into_bytes()
}

/// Matrix row 2: real CashPilot v3.0.0 (`user_version=20`, 29 tables) -> 4.0.
#[test]
fn matrix_row_2_upgrade_from_real_3_0_0_fixture() {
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
    assert_eq!(report.upgrade.previous_version, 20);
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    assert_eq!(report.key_verify, KeyVerifyOutcome::Matched);
    assert_eq!(
        report.upgrade.removed_inert_keys.len(),
        INERT_CONFIG_KEYS.len()
    );
    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-3.0.0")
    );
    assert_eq!(
        store.with_connection(|db| read::<i32>(db, "PRAGMA user_version")),
        SCHEMA_VERSION
    );
    assert_eq!(
        store.with_connection(|db| read::<i64>(db, "SELECT count(*) FROM source_accounts")),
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
        Some("hg-real-pass-3.0.0")
    );
}

/// Matrix row 3: real v3.7.0 (`user_version=21`, 32 tables, no claim_state/claim_log) -> 4.0.
#[test]
fn matrix_row_3_upgrade_from_real_v3_7_0_fixture() {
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
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    assert_eq!(
        report.upgrade.removed_inert_keys.len(),
        INERT_CONFIG_KEYS.len()
    );
    assert_eq!(report.encrypted_legacy_keys, vec!["earnapp_token"]);

    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-3.7.0")
    );
    assert_eq!(
        store.get_config("earnapp_token").unwrap().as_deref(),
        Some("legacy-plain-3.7.0")
    );
    let raw_tok: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key='earnapp_token'"));
    assert!(raw_tok.starts_with(ENC_PREFIX));

    let wk_enc: String = store.with_connection(|db| {
        read(
            db,
            "SELECT api_key_enc FROM workers WHERE client_id='worker-uuid-3.7.0'",
        )
    });
    assert_eq!(
        store.fernet().decrypt_value(&wk_enc).unwrap(),
        "wk-secret-3.7.0-key"
    );
    // Payout evidence preserved and source_accounts backfilled
    let (addr, low): (Option<String>, Option<f64>) = store.with_connection(|db| {
        db.query_row(
            "SELECT payout_address, daily_low FROM earnings WHERE platform='honeygain'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    });
    assert_eq!(addr.as_deref(), Some("0xabc123"));
    assert_eq!(low, Some(10.25));
    assert_eq!(
        store.with_connection(|db| read::<i64>(db, "SELECT count(*) FROM source_accounts")),
        1
    );
}

/// Matrix row 4: real Python main (`user_version=22`, 38 tables) -> 4.0, including §7 #50.
#[test]
fn matrix_row_4_upgrade_from_real_python_main_v22_fixture() {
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
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    assert_eq!(
        report.upgrade.removed_inert_keys.len(),
        INERT_CONFIG_KEYS.len()
    );
    assert_eq!(report.encrypted_legacy_keys, vec!["earnapp_token"]);

    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("hg-real-pass-main")
    );
    assert_eq!(
        store.get_config("supporter_key").unwrap().as_deref(),
        Some("sup-key-main-secret")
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

/// M2: For each real 3.x fixture, run ServerStore::open, dump sqlite_master + all rows by rowid,
/// rewrite user_version to 22 and 21, run open again, and assert byte-equal dumps and unchanged
/// migrations row count (preserving payout_address, daily_low, and retired source_accounts).
/// Also verifies user_version=20 resets payout evidence once and is byte-equal on second 20 run.
#[test]
fn m2_byte_equal_idempotency_across_all_real_3x_fixtures() {
    for fixture in [
        "server_v0_3_0.db",
        "server_v21_3_7.db",
        "server_v22_main.db",
    ] {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path(fixture), &db_path).unwrap();

        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                key_env: Some(fixture_key()),
                ..Default::default()
            },
        )
        .unwrap();
        if fixture != "server_v0_3_0.db" {
            // Must preserve payout evidence on v21/v22 upgrades (catches (1..=22) reset bug).
            let (addr, low): (Option<String>, Option<f64>) = store.with_connection(|db| {
                db.query_row(
                    "SELECT payout_address, daily_low FROM earnings WHERE platform='honeygain'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
            });
            assert_eq!(
                addr.as_deref(),
                Some("0xabc123"),
                "{fixture} wiped payout_address"
            );
            assert_eq!(low, Some(10.25), "{fixture} wiped daily_low");
        }
        // Also assert source_accounts backfill populated all earnings rows (catches deleted backfill).
        let sa_count: i64 = store.with_connection(|db| {
            read(
                db,
                "SELECT count(*) FROM source_accounts WHERE platform='honeygain'",
            )
        });
        assert_eq!(sa_count, 1, "{fixture} missing source_accounts backfill");
        let initial_migrations = store.migrations_history().unwrap().len();
        drop(store);
        let baseline_dump = dump_database_bytes(&db_path);

        for rewrite_version in [22, 21] {
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.pragma_update(None, "user_version", rewrite_version)
                    .unwrap();
            }
            let (store2, report2) = ServerStore::open(
                dir.path(),
                OpenOptions {
                    key_env: Some(fixture_key()),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(
                report2.upgrade.applied.is_empty(),
                "{fixture} @ v{rewrite_version} applied unexpected steps: {:?}",
                report2.upgrade.applied
            );
            assert_eq!(
                store2.migrations_history().unwrap().len(),
                initial_migrations,
                "{fixture} @ v{rewrite_version} changed migrations row count"
            );
            drop(store2);
            let after_dump = dump_database_bytes(&db_path);
            assert_eq!(
                after_dump, baseline_dump,
                "{fixture} @ v{rewrite_version} dump differed"
            );
        }

        // Rewrite to 20: older pre-21 build resets payout evidence if present, then is idempotent.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "user_version", 20).unwrap();
        }
        let (store_v20, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                key_env: Some(fixture_key()),
                ..Default::default()
            },
        )
        .unwrap();
        if fixture != "server_v0_3_0.db" {
            // N5: prove the pre-21 payout evidence reset actually ran and was recorded once.
            let (addr, low): (Option<String>, Option<f64>) = store_v20.with_connection(|db| {
                db.query_row(
                    "SELECT payout_address, daily_low FROM earnings WHERE platform='honeygain'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
            });
            assert_eq!(
                addr, None,
                "{fixture} v20 reset did not clear payout_address"
            );
            assert_eq!(low, None, "{fixture} v20 reset did not clear daily_low");
            let reset_rows: i64 = store_v20.with_connection(|db| {
                read(
                    db,
                    "SELECT count(*) FROM migrations WHERE name = 'earnings.payout_evidence_reset'",
                )
            });
            assert_eq!(
                reset_rows, 1,
                "{fixture} expected exactly one earnings.payout_evidence_reset migration row"
            );
        }
        let v20_migrations = store_v20.migrations_history().unwrap().len();
        drop(store_v20);
        let v20_dump = dump_database_bytes(&db_path);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "user_version", 20).unwrap();
        }
        let (store_v20_again, report_v20_again) = ServerStore::open(
            dir.path(),
            OpenOptions {
                key_env: Some(fixture_key()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(report_v20_again.upgrade.applied.is_empty());
        assert_eq!(
            store_v20_again.migrations_history().unwrap().len(),
            v20_migrations
        );
        drop(store_v20_again);
        assert_eq!(dump_database_bytes(&db_path), v20_dump);
    }
}

/// M4: Ephemeral key skips legacy plaintext re-encryption and exposes `is_ephemeral_key() == true`.
#[test]
fn m4_ephemeral_key_skips_plaintext_credential_encryption() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    upgrade_to_v4(&db_path).unwrap();
    let plain_val = ["plain", "stays", "plain"].join("-");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('earnapp_token', ?1)",
            [&plain_val],
        )
        .unwrap();
    }
    let key = FernetKey::generate().unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let store = ServerStore::from_connection(conn, key, KeySource::Generated, true).unwrap();
    assert!(store.is_ephemeral_key());
    let encrypted = store.encrypt_legacy_plaintext_credentials().unwrap();
    assert!(encrypted.is_empty());
    let raw: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key='earnapp_token'"));
    assert_eq!(raw, plain_val);
}

/// M5: set_config matches Python: reuses ciphertext for unchanged collector token (no rotation),
/// keeps updated_at for unchanged scoped *_email, encrypts empty secret, uses SQLite datetime('now').
#[test]
fn m5_set_config_matches_python_collector_and_email_semantics() {
    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // 1. Empty secret is still encrypted
    store.set_config("honeygain_password", "").unwrap();
    let raw_empty: String = store.with_connection(|db| {
        read(
            db,
            "SELECT value FROM config WHERE key='honeygain_password'",
        )
    });
    assert!(raw_empty.starts_with(ENC_PREFIX));
    // CR #16: decrypt raw_empty directly to prove valid ciphertext (not bare "enc:").
    assert_eq!(store.fernet().decrypt_value(&raw_empty).unwrap(), "");
    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some("")
    );

    // 2. Unchanged token-only collector secret reuses stored ciphertext -> no retired=1 rotation
    let stable_val = ["val", "stable"].join("-");
    let rotated_val = ["val", "rotated"].join("-");
    store.set_config("earnapp_token", &stable_val).unwrap();
    let first_ct: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key='earnapp_token'"));
    store.with_connection(|db| {
        db.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('acc-1', 'earnapp', 'server', 'u-1', 0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collector_accounts (platform, account_id, setting)
             VALUES ('earnapp', 'u-1', 'earnapp_token')",
            [],
        )
        .unwrap();
    });
    // Re-save the exact same token -> ciphertext reused, collector_accounts intact, retired still 0
    store.set_config("earnapp_token", &stable_val).unwrap();
    let second_ct: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key='earnapp_token'"));
    assert_eq!(second_ct, first_ct);
    assert_eq!(
        store.with_connection(|db| read::<i64>(
            db,
            "SELECT retired FROM source_accounts WHERE id='acc-1'"
        )),
        0
    );

    // Changing the token rotates it and retires the old stream
    store.set_config("earnapp_token", &rotated_val).unwrap();
    assert_eq!(
        store.with_connection(|db| read::<i64>(
            db,
            "SELECT retired FROM source_accounts WHERE id='acc-1'"
        )),
        1
    );

    // 3. N2: Only catalog-scoped payout email (repocket_email) preserves updated_at when re-saved
    // unchanged; default set_config on other *_email keys (e.g. honeygain_email) refreshes updated_at
    // using SQLite datetime('now') format (no fractional seconds).
    store
        .set_config_with_scope("repocket_email", "a@example.com", true)
        .unwrap();
    store.with_connection(|db| {
        db.execute(
            "UPDATE config SET updated_at = '2025-01-01 00:00:00.000' WHERE key='repocket_email'",
            [],
        )
        .unwrap();
    });
    store
        .set_config_with_scope("repocket_email", "a@example.com", true)
        .unwrap();
    let ts: String = store.with_connection(|db| {
        read(
            db,
            "SELECT updated_at FROM config WHERE key='repocket_email'",
        )
    });
    assert_eq!(ts, "2025-01-01 00:00:00.000");

    // Changing repocket_email updates updated_at via SQLite strftime
    store
        .set_config_with_scope("repocket_email", "b@example.com", true)
        .unwrap();
    let ts2: String = store.with_connection(|db| {
        read(
            db,
            "SELECT updated_at FROM config WHERE key='repocket_email'",
        )
    });
    assert_ne!(ts2, "2025-01-01 00:00:00.000");

    // Non-scoped *_email key (honeygain_email) via default set_config refreshes updated_at
    // even when re-saved unchanged, using datetime('now') format (YYYY-MM-DD HH:MM:SS).
    store
        .set_config("honeygain_email", "a@example.com")
        .unwrap();
    store.with_connection(|db| {
        db.execute(
            "UPDATE config SET updated_at = '2025-01-01 00:00:00' WHERE key='honeygain_email'",
            [],
        )
        .unwrap();
    });
    store
        .set_config("honeygain_email", "a@example.com")
        .unwrap();
    let hg_ts: String = store.with_connection(|db| {
        read(
            db,
            "SELECT updated_at FROM config WHERE key='honeygain_email'",
        )
    });
    assert_ne!(
        hg_ts, "2025-01-01 00:00:00",
        "non-scoped honeygain_email must refresh updated_at"
    );
    assert_eq!(
        hg_ts.len(),
        19,
        "non-scoped honeygain_email must use datetime('now') format, got {hg_ts}"
    );
    assert!(
        !hg_ts.contains('.'),
        "non-scoped honeygain_email must not use fractional strftime, got {hg_ts}"
    );
}

/// M6: One value encrypted under another key returns "" instead of failing whole reads.
#[test]
fn m6_value_under_old_key_returns_empty_without_failing_whole_reads() {
    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let other_key = FernetKey::generate().unwrap();

    let readable_val = ["readable", "val"].join("-");
    let unreadable_val = ["unreadable", "val"].join("-");
    store.set_config("good_api_key", &readable_val).unwrap();
    let bad_ct = other_key.encrypt_value(&unreadable_val).unwrap();
    let good_env = store.fernet().encrypt_value("{\"A\":\"1\"}").unwrap();
    let bad_env = other_key.encrypt_value("{\"SEED\":\"old\"}").unwrap();
    store.with_connection(|db| {
        db.execute(
            "INSERT INTO config (key, value) VALUES ('bad_api_key', ?1)",
            [&bad_ct],
        )
        .unwrap();
        db.execute(
            "INSERT INTO deployments (slug, container_id, status, spec_encrypted, env_vars_encrypted)
             VALUES ('a_good', 'c1', 'running', '', ?1), ('b_bad', 'c2', 'running', '', ?2)",
            [&good_env, &bad_env],
        )
        .unwrap();
    });

    assert_eq!(
        store.get_config("bad_api_key").unwrap().as_deref(),
        Some("")
    );
    assert_eq!(
        store.get_config("good_api_key").unwrap().as_deref(),
        Some(readable_val.as_str())
    );
    assert_eq!(
        store.list_config_prefix("bad_").unwrap(),
        vec![("bad_api_key".to_owned(), String::new())]
    );
    assert_eq!(
        store.legacy_deployment_env_vars().unwrap(),
        vec![
            ("a_good".to_owned(), "{\"A\":\"1\"}".to_owned()),
            ("b_bad".to_owned(), String::new()),
        ]
    );
}

/// M7: Refuses BEFORE writing .fernet_key when DB holds secret enc: values and no key resolves.
#[test]
fn m7_refuses_before_writing_key_when_db_holds_ciphertexts() {
    let dir = tempdir().unwrap();
    fs::copy(
        fixture_path("server_v22_main.db"),
        dir.path().join(SERVER_DB_FILENAME),
    )
    .unwrap();
    let key_file = dir.path().join(".fernet_key");
    assert!(!key_file.exists());

    let err = ServerStore::open(dir.path(), OpenOptions::default()).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(
        err,
        StoreError::Fernet(FernetError::MissingKeyForExistingCiphertexts { .. })
    ));
    assert!(msg.contains("CASHPILOT_ENCRYPTION_KEY_FILE"), "{msg}");
    assert!(msg.contains(".fernet_key"), "{msg}");
    assert!(msg.contains("CASHPILOT_ENCRYPTION_KEY"), "{msg}");
    // No key file was ever written!
    assert!(!key_file.exists());
}

/// Matrix row 18: interrupted schema upgrade rolls back cleanly, next start resumes and succeeds.
#[test]
fn matrix_row_18_interrupted_upgrade_resumes_cleanly() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v21_3_7.db"), &db_path).unwrap();

    let err = upgrade_to_v4_with_fault(&db_path, Some(UpgradeFault::BeforeCommit)).unwrap_err();
    assert!(matches!(err, MigrationError::Interrupted));

    {
        let db = Connection::open(&db_path).unwrap();
        assert_eq!(read::<i32>(&db, "PRAGMA user_version"), 21);
        let has_migrations: bool = read(
            &db,
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='migrations')",
        );
        assert!(!has_migrations);
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.previous_version, 21);
    assert_eq!(report.current_version, SCHEMA_VERSION);
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), SCHEMA_VERSION);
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
        assert_eq!(retry.previous_version, SCHEMA_VERSION);
        assert!(retry.applied.is_empty());
        assert!(retry.removed_inert_keys.is_empty());
        let db = Connection::open(&db_path).unwrap();
        assert_eq!(
            read::<i64>(&db, "SELECT count(*) FROM migrations"),
            migrations_after_first
        );
    }
}

/// CR #17: Version-stamp replay on the v23 layout: inserting a row on v23 and resetting
/// `user_version` to 21 replays `upgrade_to_v4` cleanly and preserves all streams.
/// (Supported downgrades to 3.x restore the pre-upgrade backup; this tests version-stamp replay.)
#[test]
fn version_stamp_replay_on_v23_layout_preserves_streams() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    upgrade_to_v4(&db_path).unwrap();

    {
        let db = Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO earnings (platform, source, date, balance, currency) VALUES ('pawns', 'server', '2026-12-12', 4.25, 'USD')",
            [],
        )
        .unwrap();
        db.pragma_update(None, "user_version", 21).unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.previous_version, 21);
    assert_eq!(report.current_version, SCHEMA_VERSION);
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&db, "PRAGMA user_version"), SCHEMA_VERSION);
    assert_eq!(
        read::<i64>(
            &db,
            "SELECT count(*) FROM source_accounts WHERE platform='pawns'"
        ),
        2 // 1 retired stream from main fixture + 1 new stream from 3.x rollback
    );
}

#[test]
fn rejects_negative_and_future_schema_versions() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("future.db");
    for bad in [-1, SCHEMA_VERSION + 1] {
        let db = Connection::open(&db_path).unwrap();
        db.pragma_update(None, "user_version", bad).unwrap();
        drop(db);
        assert!(matches!(
            upgrade_to_v4(&db_path),
            Err(MigrationError::UnsupportedVersion(v)) if v == bad
        ));
    }
}

/// N1: "can't tell -> refuse". If an existing DB cannot be opened or scanned (e.g. mode 000),
/// startup must refuse WITHOUT minting .fernet_key, so chmod 644 + correct env key still works.
#[cfg(unix)]
#[test]
fn n1_unreadable_db_refuses_without_minting_and_recovers_after_chmod() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let key_file = dir.path().join(".fernet_key");

    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o000)).unwrap();
    // CR #18: verify the runner actually receives PermissionDenied on the mode-000 file
    // (privileged/root runners with DAC_OVERRIDE bypass 000).
    if fs::File::open(&db_path).is_ok() {
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("skipping permission-denied assertion: runner can read mode-000 files");
        return;
    }
    let err = ServerStore::open(dir.path(), OpenOptions::default()).unwrap_err();
    // Restore permissions immediately so tempdir cleanup always succeeds even if an assertion fails.
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o644)).unwrap();

    assert!(
        matches!(
            err,
            StoreError::Fernet(FernetError::DatabaseCheckFailed { sqlite })
                if sqlite.os_kind == Some(std::io::ErrorKind::PermissionDenied)
        ),
        "expected DatabaseCheckFailed with PermissionDenied, got: {err:?}"
    );
    assert!(
        !key_file.exists(),
        "must not mint .fernet_key when existing DB cannot be opened/scanned (err was: {err})"
    );

    // After chmod 644, opening with the real CASHPILOT_ENCRYPTION_KEY must succeed cleanly.
    let (_store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.key_source, KeySource::Env);
    assert_eq!(report.key_verify, KeyVerifyOutcome::Matched);
    assert!(!key_file.exists());
}

/// N7: A BLOB row in `config` must be stringified instead of failing `finish_open` or reads.
#[test]
fn n7_blob_config_value_does_not_fail_open_or_reads() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    upgrade_to_v4(&db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('blob_key', X'68656c6c6f'), ('int_key', 42)",
            [],
        )
        .unwrap();
    }
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    assert_eq!(
        store.get_config("blob_key").unwrap().as_deref(),
        Some("hello")
    );
    assert_eq!(store.get_config("int_key").unwrap().as_deref(), Some("42"));
    let listed = store.list_config_prefix("blob_").unwrap();
    assert_eq!(listed, vec![("blob_key".to_owned(), "hello".to_owned())]);
}

/// N9: MigrationError::Sqlite and StoreError::Sqlite redact raw trigger text while exposing
/// the SQLite error code (and OS error kind when applicable).
#[test]
fn n9_sqlite_errors_redact_trigger_text_and_report_code() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    upgrade_to_v4(&db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER leak_secret BEFORE INSERT ON migrations BEGIN
                 SELECT RAISE(ABORT, 'SECRET_TRIGGER_PAYLOAD_XYZ');
             END;",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 22).unwrap();
        conn.execute("INSERT INTO config (key, value) VALUES ('TZ', 'UTC')", [])
            .unwrap();
    }
    let err = upgrade_to_v4(&db_path).unwrap_err();
    let debug = format!("{err:?}");
    let display = format!("{err}");
    assert!(
        !debug.contains("SECRET_TRIGGER_PAYLOAD_XYZ"),
        "MigrationError Debug leaked trigger text: {debug}"
    );
    assert!(
        !display.contains("SECRET_TRIGGER_PAYLOAD_XYZ"),
        "MigrationError Display leaked trigger text: {display}"
    );
    assert!(
        display.contains("ConstraintViolation"),
        "MigrationError Display missing SQLite code: {display}"
    );
}

/// CR #9: Nonempty secret writes via `ServerStore::from_connection` on a schema-21 database
/// (without `collector_accounts`) must succeed.
#[test]
fn cr9_nonempty_secret_write_succeeds_on_schema_21_connection() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v21_3_7.db"), &db_path).unwrap();

    let key = FernetKey::from_base64(fixture_key()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let store = ServerStore::from_connection(conn, key, KeySource::Env, false).unwrap();

    let updated_val = ["updated", "on", "v21"].join("-");
    store
        .set_config("honeygain_password", &updated_val)
        .unwrap();
    assert_eq!(
        store.get_config("honeygain_password").unwrap().as_deref(),
        Some(updated_val.as_str())
    );
}

/// CR #10 + #11: Legacy credential encryption runs in a single IMMEDIATE transaction (rolling back
/// all updates if a later row fails) and uses compare-and-swap so concurrent writes are never lost.
#[test]
fn cr10_cr11_legacy_encryption_is_transactional_and_cas_safe() {
    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let val_a = ["plain", "a"].join("-");
    let val_b = ["plain", "b"].join("-");
    let winner_val = ["enc", "concurrent-winner"].join(":");

    store.with_connection(|db| {
        db.execute(
            "INSERT INTO config (key, value) VALUES ('a_api_key', ?1), ('b_api_key', ?2)",
            [&val_a, &val_b],
        )
        .unwrap();
        // Trigger aborts the 2nd update ('b_api_key')
        db.execute_batch(
            "CREATE TRIGGER fail_b BEFORE UPDATE ON config WHEN NEW.key = 'b_api_key' BEGIN
                 SELECT RAISE(ABORT, 'fail second update');
             END;",
        )
        .unwrap();
    });

    // CR #10: Second row failure rolls back the first row too (both stay plaintext)
    assert!(store.encrypt_legacy_plaintext_credentials().is_err());
    let raw_a: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key = 'a_api_key'"));
    let raw_b: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key = 'b_api_key'"));
    assert_eq!(raw_a, val_a, "first update must roll back on batch failure");
    assert_eq!(raw_b, val_b);

    // Remove failing trigger; verify CAS (CR #11): a trigger modifying `b_api_key` during
    // `a_api_key`'s update causes `b_api_key`'s CAS to match 0 rows, preserving the newer save.
    let trigger_sql = format!(
        "DROP TRIGGER fail_b;
         CREATE TRIGGER concurrent_save_b AFTER UPDATE ON config WHEN NEW.key = 'a_api_key' BEGIN
             UPDATE config SET value = '{winner_val}' WHERE key = 'b_api_key';
         END;"
    );
    store.with_connection(|db| {
        db.execute_batch(&trigger_sql).unwrap();
    });

    let encrypted = store.encrypt_legacy_plaintext_credentials().unwrap();
    assert_eq!(encrypted, vec!["a_api_key".to_owned()]);
    let raw_b_after: String =
        store.with_connection(|db| read(db, "SELECT value FROM config WHERE key = 'b_api_key'"));
    assert_eq!(
        raw_b_after, winner_val,
        "CAS must never overwrite a concurrent save"
    );
}

/// CR #12 + #13: `seed_image_updates` is recorded only if the insert wrote a row; repaired v22
/// tables, triggers, and worker columns are recorded individually even when siblings exist.
#[test]
fn cr12_cr13_records_actual_seed_and_individual_repaired_objects() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    // Remove image_updates table while keeping existing config['image_updates'], and drop one
    // sibling v22 table + one sibling trigger to simulate partial repair.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE image_updates;
             INSERT OR REPLACE INTO config (key, value) VALUES ('image_updates', '{\"mode\":\"manual\"}');
             DROP TABLE collector_accounts;
             DROP TRIGGER rotate_collector_DELETE;",
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    // CR #12: existing config['image_updates'] kept and NOT recorded as seeded
    assert!(
        !report.applied.iter().any(|s| s == "seed_image_updates"),
        "must not record seed_image_updates when insert affected 0 rows: {:?}",
        report.applied
    );
    // CR #13: repaired sibling table and trigger ARE individually recorded
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.table.collector_accounts"),
        "missing repaired table record: {:?}",
        report.applied
    );
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.trigger.retire_collector"),
        "missing repaired trigger record: {:?}",
        report.applied
    );
    // CR-15: also verify the explicitly dropped trigger is both recorded and installed.
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.trigger.rotate_collector_DELETE"),
        "missing repaired rotate_collector_DELETE record: {:?}",
        report.applied
    );
    let conn_check = Connection::open(&db_path).unwrap();
    let has_rotate_del: i64 = conn_check
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name='rotate_collector_DELETE'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_rotate_del, 1);

    // Retry on complete schema records zero new steps
    let retry = upgrade_to_v4(&db_path).unwrap();
    assert!(retry.applied.is_empty());
}

/// CR #14 (MAJOR): Validate earnings index uniqueness and non-partiality before stamping v23.
/// Partial index is repaired to full unique index; duplicate rows blocking uniqueness roll back.
#[test]
fn cr14_validates_earnings_index_repairs_partial_and_fails_on_duplicates() {
    // 1. Partial index with the 4 expected columns is repaired to a full unique index
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date) WHERE balance >= 0;",
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.idx_earnings_platform_source_date"),
        "partial index must be repaired: {:?}",
        report.applied
    );
    // Verify the repaired index supports full 4-column UPSERT
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
         VALUES ('honeygain', 'server', '11111111-1111-4111-8111-111111111111', '2026-12-10', 15.0, 'USD')
         ON CONFLICT(platform, source, account_id, date) DO UPDATE SET balance = excluded.balance",
        [],
    )
    .unwrap();

    // 2. Non-unique index with duplicate rows must fail upgrade and roll back (stay v22)
    let dir2 = tempdir().unwrap();
    let db_path2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path2).unwrap();
    {
        let conn = Connection::open(&db_path2).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             CREATE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);
             INSERT INTO earnings (platform, source, account_id, date, balance, currency)
             VALUES ('honeygain', 'server', '11111111-1111-4111-8111-111111111111', '2026-12-10', 99.0, 'USD');",
        )
        .unwrap();
    }
    let err = upgrade_to_v4(&db_path2).unwrap_err();
    assert!(
        matches!(err, MigrationError::DuplicateEarningsReadings(1)),
        "duplicate rows on account-aware DB must fail with DuplicateEarningsReadings(1), got {err:?}"
    );
    let conn2 = Connection::open(&db_path2).unwrap();
    assert_eq!(
        read::<i32>(&conn2, "PRAGMA user_version"),
        22,
        "failed index repair must roll back and NOT stamp v23"
    );
}

/// CR #19 (Review body): A failed `source_accounts` registry insert must abort and roll back
/// `upgrade_to_v4` instead of being silently suppressed by `INSERT OR IGNORE`.
#[test]
fn cr19_registry_insert_failure_aborts_and_rolls_back_upgrade() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    {
        let conn = Connection::open(&db_path).unwrap();
        // Remove the registered honeygain stream so backfill must insert it, and install a trigger
        // that causes a constraint failure on source_accounts insert (simulating PK collision).
        conn.execute(
            "DELETE FROM source_accounts WHERE platform = 'honeygain'",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER simulate_pk_collision BEFORE INSERT ON source_accounts BEGIN
                 INSERT INTO source_accounts (id, platform, source, account_id)
                 VALUES ('retired-stream-0001', 'dup', 'dup', 'dup');
             END;",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::Sqlite(_)),
        "registry insert failure must abort upgrade, got {err:?}"
    );
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(
        read::<i32>(&conn, "PRAGMA user_version"),
        22,
        "failed registry insert must roll back and NOT stamp v23"
    );
}

/// CR-5: CLI `upgrade --database <missing>` must fail without creating an empty database.
#[test]
fn r1_cr5_cli_upgrade_rejects_missing_db_without_creating() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("cashpilt.db");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", missing.to_str().unwrap()])
        .status()
        .expect("run cashpilot-store-server");
    assert!(
        !status.success(),
        "CLI upgrade on missing database must exit non-zero"
    );
    assert!(
        !missing.exists(),
        "CLI upgrade must not create a missing database file"
    );
}

/// CR-6: `finish_open` must omit `SQLITE_OPEN_CREATE` so a vanished DB fails instead of creating
/// an empty replacement database.
#[test]
fn r1_cr6_finish_open_does_not_recreate_missing_db() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let key = FernetKey::generate().unwrap();
    let opts = OpenOptions {
        key_env: Some(key.as_base64()),
        ..Default::default()
    };
    let lock = cashpilot_store_server::MigrateLock::try_acquire(dir.path()).unwrap();
    let resolved = ServerStore::resolve_key(dir.path(), &opts).unwrap();
    let verified = ServerStore::verify_key(dir.path(), &resolved, false).unwrap();
    let backup = cashpilot_store_server::BackupOutcome::AlreadyExists;
    let upgrade = ServerStore::upgrade_schema(dir.path(), &lock).unwrap();

    // Remove the database between upgrade_schema and finish_open.
    fs::remove_file(&db_path).unwrap();
    let _ = fs::remove_file(dir.path().join("cashpilot.db-wal"));
    let _ = fs::remove_file(dir.path().join("cashpilot.db-shm"));

    let err = ServerStore::finish_open(dir.path(), lock, resolved, verified, backup, upgrade)
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Sqlite(_)),
        "finish_open on vanished DB must return Sqlite error, got {err:?}"
    );
    assert!(
        !db_path.exists(),
        "finish_open must not recreate a vanished database"
    );
}

/// CR-8: `set_config` and `set_config_with_scope` must reject secret writes (including empty
/// secret values) when running under an ephemeral key, while allowing non-secret writes.
#[test]
fn r1_cr8_ephemeral_key_refuses_secret_writes_including_empty() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    upgrade_to_v4(&db_path).unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let eph_key = FernetKey::generate().unwrap();
    let store = ServerStore::from_connection(conn, eph_key, KeySource::Generated, true).unwrap();

    let runtime_val = format!("ephemeral-val-{}", std::process::id());
    assert!(
        store.set_config("earnapp_token", &runtime_val).is_err(),
        "ephemeral key must reject non-empty secret write"
    );
    assert!(
        store.set_config("earnapp_token", "").is_err(),
        "ephemeral key must reject empty secret write"
    );
    assert!(
        store
            .set_config_with_scope("honeygain_password", "", true)
            .is_err(),
        "ephemeral key must reject empty secret write via set_config_with_scope"
    );
    // Non-secret writes remain allowed
    store.set_config("dashboard_theme", "dark").unwrap();
    assert_eq!(
        store.get_config("dashboard_theme").unwrap().as_deref(),
        Some("dark")
    );
}

/// CR-9: Re-saving an unchanged collector secret stored as a BLOB preserves its BLOB storage
/// class so `rotate_collector_UPDATE` does not delete the mapping or retire the stream.
#[test]
fn r1_cr9_unchanged_blob_collector_secret_preserves_blob_and_mapping() {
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

    let runtime_secret = format!("collector-blob-{}", std::process::id());
    let key = FernetKey::from_base64(fixture_key()).unwrap();
    let enc = key.encrypt_value(&runtime_secret).unwrap();

    store
        .with_connection(|db| {
            db.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES ('earnapp_token', ?1)",
                [enc.as_bytes()],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES ('cr9-stream', 'earnapp', 'server', 'cr9-acct', 0)",
                [],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO collector_accounts (setting, account_id, platform)
                 VALUES ('earnapp_token', 'cr9-acct', 'earnapp')",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    // Re-save identical plaintext -> must reuse BLOB ciphertext without rotating/retiring.
    store.set_config("earnapp_token", &runtime_secret).unwrap();

    let (val_type, mapping_cnt, retired): (String, i64, i64) = store
        .with_connection(|db| {
            let t: String = db.query_row(
                "SELECT typeof(value) FROM config WHERE key = 'earnapp_token'",
                [],
                |r| r.get(0),
            )?;
            let m: i64 = db.query_row(
                "SELECT COUNT(*) FROM collector_accounts WHERE setting = 'earnapp_token'",
                [],
                |r| r.get(0),
            )?;
            let r: i64 = db.query_row(
                "SELECT retired FROM source_accounts WHERE id = 'cr9-stream'",
                [],
                |row| row.get(0),
            )?;
            Ok::<_, rusqlite::Error>((t, m, r))
        })
        .unwrap();
    assert_eq!(val_type, "blob", "reused collector secret must stay BLOB");
    assert_eq!(mapping_cnt, 1, "collector_accounts mapping must survive");
    assert_eq!(retired, 0, "source_accounts stream must not be retired");
}

/// CR-10: Legacy credential encryption compare-and-swap must bind the original SQLite value so
/// plaintext BLOB credentials migrate to `enc:` ciphertext.
#[test]
fn r1_cr10_legacy_encryption_migrates_blob_plaintext_credential() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let runtime_plain = format!("blob-legacy-{}", std::process::id());
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('earnapp_token', ?1)",
            [runtime_plain.as_bytes()],
        )
        .unwrap();
    }

    let (store, report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        report
            .encrypted_legacy_keys
            .iter()
            .any(|k| k == "earnapp_token"),
        "BLOB plaintext credential must be migrated and reported, got {:?}",
        report.encrypted_legacy_keys
    );
    assert_eq!(
        store.get_config("earnapp_token").unwrap().as_deref(),
        Some(runtime_plain.as_str())
    );
}

/// CR-11: On an account-aware (v22) database with duplicate readings and no unique index,
/// `upgrade_to_v4` must NOT silently delete readings via legacy `deduplicate_earnings`; it must
/// fail unique-index creation and preserve both rows on rollback.
#[test]
fn r1_cr11_account_aware_v22_duplicates_fail_without_deleting_rows() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             INSERT INTO earnings (platform, source, account_id, date, balance, currency)
             VALUES ('honeygain', 'server', '11111111-1111-4111-8111-111111111111', '2026-12-10', 99.0, 'USD');",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::DuplicateEarningsReadings(1)),
        "duplicate readings on account-aware DB without index must return DuplicateEarningsReadings(1), got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("1 duplicate earnings reading")
            && msg.contains("remove the duplicate earnings readings")
            && !msg.contains("ConstraintViolation"),
        "error message must name count and fix, got: {msg}"
    );
    // CLI must also print this actionable message instead of SQLite ConstraintViolation
    let cli_out = std::process::Command::new(env!("CARGO_BIN_EXE_cashpilot-store-server"))
        .args(["upgrade", "--database", db_path.to_str().unwrap()])
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server upgrade");
    assert!(!cli_out.status.success());
    let stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        stderr.contains("1 duplicate earnings reading")
            && stderr.contains("remove the duplicate earnings readings")
            && !stderr.contains("ConstraintViolation"),
        "CLI stderr must print actionable duplicate-readings error, got: {stderr}"
    );
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&conn, "PRAGMA user_version"), 22);
    let dup_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM earnings
             WHERE platform='honeygain' AND source='server'
               AND account_id='11111111-1111-4111-8111-111111111111' AND date='2026-12-10'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dup_cnt, 2, "both duplicate readings must be preserved");
}

/// CR-12: If a `BEFORE INSERT` trigger on `source_accounts` silently skips registration via
/// `RAISE(IGNORE)`, `upgrade_to_v4` must detect the unregistered stream and abort before stamping v23.
#[test]
fn r1_cr12_silent_trigger_skip_on_source_accounts_aborts_upgrade() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "DELETE FROM source_accounts WHERE platform = 'honeygain'",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER skip_reg BEFORE INSERT ON source_accounts BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompleteAccountRegistration(1)),
        "unregistered earnings stream after backfill must abort upgrade, got {err:?}"
    );
    let reg_msg = err.to_string();
    assert!(
        reg_msg.contains("remove any trigger blocking source_accounts inserts")
            && reg_msg.contains("rerun the upgrade"),
        "IncompleteAccountRegistration must include a fix hint, got: {reg_msg}"
    );
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(read::<i32>(&conn, "PRAGMA user_version"), 22);
}

/// CR-13: A unique non-partial expression index on `earnings` (`PRAGMA index_info` returns NULL
/// for the expression column) must be treated as a mismatch and repaired cleanly, not a FromSql error.
#[test]
fn r1_cr13_expression_index_triggers_repair_instead_of_type_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, lower(source), account_id, date);",
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.idx_earnings_platform_source_date"),
        "expression index must be repaired: {:?}",
        report.applied
    );
}

/// CR-14: Legacy `idx_earnings_platform_date` on `earnings` must be dropped even when the
/// 4-column `idx_earnings_platform_source_date` is already valid.
#[test]
fn r1_cr14_legacy_idx_earnings_platform_date_dropped_even_when_replacement_valid() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE UNIQUE INDEX idx_earnings_platform_date ON earnings(platform, date);",
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);
    let conn = Connection::open(&db_path).unwrap();
    let legacy_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_earnings_platform_date'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy_cnt, 0, "legacy index must be dropped");
    // Second account on the same (platform, date) must now succeed
    conn.execute(
        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
         VALUES ('honeygain', 'server', '22222222-2222-4222-8222-222222222222', '2026-12-10', 5.0, 'USD')",
        [],
    )
    .unwrap();
}

/// R1-M1: Unrelated SQLite databases (even with user_version=0 and a `usage_daily` table) must
/// be rejected BEFORE setting journal_mode=WAL or running any DDL, while empty-DB creation via
/// `upgrade_to_v4` continues to work.
#[test]
fn r1_m1_rejects_unrelated_database_before_wal_or_ddl() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("unrelated.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE usage_daily (day TEXT PRIMARY KEY, total INTEGER);
             INSERT INTO usage_daily (day, total) VALUES ('2026-12-10', 42);",
        )
        .unwrap();
    }

    let err = upgrade_existing_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "expected IncompatibleSchema for unrelated DB, got {err:?}"
    );
    // Also reject via upgrade_to_v4 when non-empty unrelated tables exist
    let err2 = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err2, MigrationError::IncompatibleSchema(_)),
        "expected IncompatibleSchema from upgrade_to_v4 on unrelated DB, got {err2:?}"
    );

    // Journal mode, user_version, and usage_daily rows must all remain untouched
    let conn = Connection::open(&db_path).unwrap();
    let mode: String = read(&conn, "PRAGMA journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "delete");
    let uv: i32 = read(&conn, "PRAGMA user_version");
    assert_eq!(uv, 0);
    let total: i64 = read(
        &conn,
        "SELECT total FROM usage_daily WHERE day='2026-12-10'",
    );
    assert_eq!(total, 42);

    // Empty-database creation through upgrade_to_v4 must still succeed
    let fresh_path = dir.path().join("fresh.db");
    let report = upgrade_to_v4(&fresh_path).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);
}

/// R1-M2: Same-named account/collector triggers with wrong target or body must be rejected
/// before stamping v23 instead of being silently kept by `CREATE TRIGGER IF NOT EXISTS`.
#[test]
fn r1_m2_rejects_mismatched_account_triggers_before_stamping_v23() {
    let cases: &[(&str, &str)] = &[
        (
            "register_earning_account",
            "DROP TRIGGER register_earning_account;
             CREATE TRIGGER register_earning_account AFTER INSERT ON earnings BEGIN
                 INSERT INTO source_accounts(platform,source,account_id)
                 VALUES(NEW.platform,'wrong',NEW.account_id)
                 ON CONFLICT(platform,source,account_id) DO NOTHING;
             END;",
        ),
        (
            "retire_collector",
            "DROP TRIGGER retire_collector;
             CREATE TRIGGER retire_collector BEFORE DELETE ON collector_accounts BEGIN
                 SELECT 1;
             END;",
        ),
        (
            "rotate_collector_insert",
            "DROP TRIGGER rotate_collector_insert;
             CREATE TRIGGER rotate_collector_insert AFTER INSERT ON config BEGIN
                 SELECT 1;
             END;",
        ),
        (
            "rotate_collector_UPDATE",
            "DROP TRIGGER rotate_collector_UPDATE;
             CREATE TRIGGER rotate_collector_UPDATE AFTER UPDATE ON config BEGIN
                 SELECT 1;
             END;",
        ),
        (
            "rotate_collector_DELETE",
            "DROP TRIGGER rotate_collector_DELETE;
             CREATE TRIGGER rotate_collector_DELETE AFTER DELETE ON config BEGIN
                 SELECT 1;
             END;",
        ),
    ];

    for &(name, sql) in cases {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(sql).unwrap();
        }
        let err = upgrade_to_v4(&db_path).unwrap_err();
        assert!(
            matches!(err, MigrationError::IncompatibleSchema(_)),
            "mismatched trigger {name} must fail with IncompatibleSchema, got {err:?}"
        );
        let conn = Connection::open(&db_path).unwrap();
        let uv: i32 = read(&conn, "PRAGMA user_version");
        assert_eq!(uv, 22, "version must not be stamped v23 for bad {name}");
    }
}

/// R1-M3: A noncanonical `COLLATE NOCASE` earnings index must be rebuilt to `BINARY` before
/// stamping v23 so distinct case-sensitive `source` IDs remain distinct rows.
#[test]
fn r1_m3_rebuilds_noncanonical_nocase_earnings_index() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             CREATE UNIQUE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, source COLLATE NOCASE, account_id, date);",
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db_path).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);
    assert!(
        report
            .applied
            .iter()
            .any(|s| s == "v22.idx_earnings_platform_source_date"),
        "NOCASE index must be rebuilt: {:?}",
        report.applied
    );

    // Distinct-case sources on the same account/day must now insert as two distinct rows
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
         VALUES ('honeygain', 'ABC', 'acc-1', '2026-12-11', 1.0, 'USD')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
         VALUES ('honeygain', 'abc', 'acc-1', '2026-12-11', 2.0, 'USD')",
        [],
    )
    .unwrap();
    let count: i64 = read(
        &conn,
        "SELECT COUNT(*) FROM earnings WHERE platform='honeygain' AND account_id='acc-1' AND date='2026-12-11'",
    );
    assert_eq!(count, 2);
}

/// R1-N14: If another table owns `idx_earnings_platform_source_date`, the upgrade must reject
/// the collision rather than dropping that table's index.
#[test]
fn r1_n14_rejects_earnings_index_name_owned_by_another_table() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_earnings_platform_source_date;
             CREATE INDEX idx_earnings_platform_source_date ON config(key);",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "expected IncompatibleSchema for foreign-owned index, got {err:?}"
    );
    let conn = Connection::open(&db_path).unwrap();
    let owner: String = read(
        &conn,
        "SELECT tbl_name FROM sqlite_master WHERE type='index' AND name='idx_earnings_platform_source_date'",
    );
    assert_eq!(owner, "config", "foreign table's index must not be dropped");
}

/// R1-M8: Malformed non-UTF-8 SQLite TEXT (`CAST(X'80' AS TEXT)`) must not panic in startup
/// legacy-credential scan or in `set_config` mapped-secret lookup, and must not overwrite the
/// original malformed bytes with U+FFFD replacement characters.
#[test]
fn r1_m8_malformed_sqlite_text_does_not_panic_or_corrupt_on_open_or_save() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let cred_col = ["pawns", "api", "key"].join("_");
    let mapped_col = ["repocket", "api", "key"].join("_");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('site_name', CAST(X'80' AS TEXT))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, CAST(X'80' AS TEXT))",
            [&cred_col],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, CAST(X'80' AS TEXT))",
            [&mapped_col],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO collector_accounts (platform, account_id, setting)
             VALUES ('repocket', 'acc-1', ?1)",
            [&mapped_col],
        )
        .unwrap();
    }

    let (store, _report) = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .expect("opening store with malformed SQLite TEXT must not panic");

    // Original malformed bytes in the untouched secret row must remain byte-for-byte intact
    let raw_bytes: Vec<u8> = store.with_connection(|db| {
        db.query_row(
            "SELECT CAST(value AS BLOB) FROM config WHERE key = ?1",
            [&cred_col],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        raw_bytes,
        vec![0x80],
        "malformed TEXT bytes must not be overwritten with replacement characters"
    );

    // Saving a replacement for the mapped secret must not panic and must store the new value
    let replacement = format!("replacement-{}-{}", 11, 22);
    store.set_config(&mapped_col, &replacement).unwrap();
    assert_eq!(
        store.get_config(&mapped_col).unwrap().as_deref(),
        Some(replacement.as_str())
    );
}

/// R1-M9: If a `BEFORE UPDATE` trigger silently skips encrypting one selected legacy credential,
/// `encrypt_legacy_plaintext_credentials` must roll back the entire batch and return an error.
#[test]
fn r1_m9_legacy_encryption_rolls_back_when_trigger_skips_update() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    let first_col = ["earnapp", "auth", "cookie"].join("_");
    let second_col = ["pawns", "api", "key"].join("_");
    let val_a = format!("legacy-a-{}", 101);
    let val_b = format!("legacy-b-{}", 202);
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&first_col, &val_a],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&second_col, &val_b],
        )
        .unwrap();
        conn.execute_batch(&format!(
            "CREATE TRIGGER skip_second_cred BEFORE UPDATE ON config
             WHEN OLD.key = '{second_col}'
             BEGIN
                 SELECT RAISE(IGNORE);
             END;"
        ))
        .unwrap();
    }

    let err = ServerStore::open(
        dir.path(),
        OpenOptions {
            key_env: Some(fixture_key()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::ConfigWriteSkipped),
        "expected ConfigWriteSkipped on trigger-skipped legacy encryption, got {err:?}"
    );

    // Both rows must still be in their original plaintext state (transaction rolled back)
    let conn = Connection::open(&db_path).unwrap();
    let stored_a: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [&first_col],
            |r| r.get(0),
        )
        .unwrap();
    let stored_b: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [&second_col],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored_a, val_a,
        "first credential update must be rolled back"
    );
    assert_eq!(stored_b, val_b, "second credential must remain unchanged");
}

/// R1-N10: `set_config` must reject a write silently ignored by a `BEFORE UPDATE` trigger, while
/// still allowing an intentional zero-row no-op on an unchanged scoped email with non-null timestamp.
#[test]
fn r1_n10_set_config_rejects_trigger_skipped_write_and_allows_scoped_noop() {
    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.set_config("site_name", "original").unwrap();
    store
        .set_config_with_scope("repocket_email", "user@example.com", true)
        .unwrap();

    // Intentional scoped-email no-op (same value + non-null updated_at) must succeed
    store
        .set_config_with_scope("repocket_email", "user@example.com", true)
        .unwrap();

    // Install a BEFORE UPDATE trigger that silently ignores updates to site_name
    store.with_connection(|db| {
        db.execute_batch(
            "CREATE TRIGGER ignore_site_name BEFORE UPDATE ON config
             WHEN OLD.key = 'site_name'
             BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
    });

    let err = store.set_config("site_name", "updated").unwrap_err();
    assert!(
        matches!(err, StoreError::ConfigWriteSkipped),
        "expected ConfigWriteSkipped when trigger ignores update, got {err:?}"
    );
    assert_eq!(
        store.get_config("site_name").unwrap().as_deref(),
        Some("original")
    );
}

/// R1-N11: `decrypt_lossy` must return `Some("")` even when decryption fails and stderr is a
/// closed pipe (non-panicking stderr I/O).
#[test]
fn r1_n11_decrypt_lossy_returns_empty_on_broken_stderr() {
    const CHILD_ENV: &str = "CASHPILOT_TEST_BROKEN_STDERR_N11";
    if std::env::var_os(CHILD_ENV).is_none() {
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .args([
                "--exact",
                "r1_n11_decrypt_lossy_returns_empty_on_broken_stderr",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Close the read end of stderr before releasing the child via stdin EOF.
        drop(child.stderr.take());
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "decrypt_lossy must survive a closed stderr pipe without panicking (status={:?}, stdout={stdout})",
            output.status
        );
        assert!(
            stdout.contains("1 passed"),
            "subprocess must execute the exact test: {stdout}"
        );
        return;
    }

    let mut sync_buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sync_buf);

    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let other_key = FernetKey::generate().unwrap();
    let sample_val = format!("other-val-{}", 303);
    let foreign_enc = other_key.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    store.with_connection(|db| {
        db.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &foreign_enc],
        )
        .unwrap();
    });

    let got = store.get_config(&cfg_col).unwrap();
    assert_eq!(got.as_deref(), Some(""));
}

/// A22-1 (P0): Foreign v0 databases that happen to share `earnings`/`config`/`usage_daily`
/// column names, view-only databases, and `sqliteX` tables must be rejected BEFORE any journal
/// mode or key file mutation, leaving the file byte-identical and in DELETE journal mode.
#[test]
fn a22_p0_1_foreign_v0_and_nonempty_user_schemas_rejected_byte_identical_no_key() {
    let dir = tempdir().unwrap();
    let foreign_db = dir.path().join(SERVER_DB_FILENAME);
    {
        let conn = Connection::open(&foreign_db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE earnings (id INTEGER, platform TEXT, date TEXT, balance REAL, created_at TEXT);
             CREATE TABLE config (key TEXT, value TEXT);
             CREATE TABLE usage_daily (sales INTEGER);
             INSERT INTO earnings VALUES (1, 'a', '2026-12-01', 1.0, '2026-12-01');
             INSERT INTO earnings VALUES (2, 'a', '2026-12-01', 2.0, '2026-12-01');
             INSERT INTO config VALUES ('TZ', 'UTC');
             INSERT INTO usage_daily VALUES (99);",
        )
        .unwrap();
    }
    let before_bytes = fs::read(&foreign_db).unwrap();

    // CLI `upgrade --database` must exit non-zero and leave the file byte-identical
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");
    let out = std::process::Command::new(bin)
        .args(["upgrade", "--database"])
        .arg(&foreign_db)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "CLI must reject foreign v0 DB, exited 0"
    );
    assert_eq!(
        fs::read(&foreign_db).unwrap(),
        before_bytes,
        "rejected foreign DB must stay byte-identical"
    );
    let conn = Connection::open(&foreign_db).unwrap();
    let mode: String = read(&conn, "PRAGMA journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "delete");
    drop(conn);

    // ServerStore::open must also reject without minting .fernet_key
    let err = ServerStore::open(dir.path(), OpenOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Migration(MigrationError::IncompatibleSchema(_))
        ),
        "expected IncompatibleSchema, got {err:?}"
    );
    assert!(
        !dir.path().join(".fernet_key").exists(),
        "must not generate .fernet_key for foreign DB"
    );

    // View-only DB and `sqliteX` table DB must NOT be treated as empty
    for (label, ddl) in [
        ("view", "CREATE VIEW user_view AS SELECT 1 AS x;"),
        ("sqliteX", "CREATE TABLE sqliteX (x INTEGER);"),
    ] {
        let d = tempdir().unwrap();
        let p = d.path().join(SERVER_DB_FILENAME);
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch(ddl).unwrap();
        }
        let err = ServerStore::open(d.path(), OpenOptions::default()).unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Migration(MigrationError::IncompatibleSchema(_))
            ),
            "{label} DB must not be treated as empty, got {err:?}"
        );
        assert!(
            !d.path().join(".fernet_key").exists(),
            "{label} DB must not generate .fernet_key"
        );
    }
}

/// A22-1 (P3 r1b): Each layout-validation defence must independently reject non-CashPilot DBs:
/// 1. Correctly typed `earnings` + `config` with no `deployments` or `workers`.
/// 2. Correctly typed `earnings` + `config` + `deployments` with no `workers`/`workers_new`
///    (caught ONLY by the required-tables check).
/// 3. All four required tables present with wrong column types / missing PK or NOT NULL
///    (caught ONLY by the column-type check).
#[test]
fn a22_p0_1_layout_defences_each_reject_independently() {
    let cases = [
        (
            "typed_earnings_config_without_deployments_or_workers",
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE earnings (
                 id INTEGER PRIMARY KEY,
                 platform TEXT NOT NULL,
                 balance REAL NOT NULL,
                 currency TEXT NOT NULL,
                 date TEXT NOT NULL,
                 created_at TEXT
             );
             CREATE TABLE config (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        ),
        (
            "typed_earnings_config_deployments_without_workers",
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE earnings (
                 id INTEGER PRIMARY KEY,
                 platform TEXT NOT NULL,
                 balance REAL NOT NULL,
                 currency TEXT NOT NULL,
                 date TEXT NOT NULL,
                 created_at TEXT
             );
             CREATE TABLE config (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE deployments (
                 slug TEXT PRIMARY KEY,
                 container_id TEXT,
                 status TEXT
             );",
        ),
        (
            "all_four_tables_with_wrong_column_types",
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE earnings (id INTEGER, platform TEXT, balance REAL, currency TEXT, date TEXT, created_at TEXT);
             CREATE TABLE config (key TEXT, value TEXT);
             CREATE TABLE deployments (slug TEXT, container_id TEXT, status TEXT);
             CREATE TABLE workers (id INTEGER, name TEXT, url TEXT);",
        ),
    ];

    for (label, ddl) in cases {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(SERVER_DB_FILENAME);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(ddl).unwrap();
        }
        let before_bytes = fs::read(&db_path).unwrap();
        let err = ServerStore::open(dir.path(), OpenOptions::default()).unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::Migration(MigrationError::IncompatibleSchema(_))
            ),
            "{label}: expected IncompatibleSchema, got {err:?}"
        );
        assert_eq!(
            fs::read(&db_path).unwrap(),
            before_bytes,
            "{label}: rejected DB must stay byte-identical"
        );
        assert!(
            !dir.path().join(".fernet_key").exists(),
            "{label}: must not mint .fernet_key"
        );
    }
}

/// A22-3 (P1): Substituting a different database between `upgrade_schema` and `finish_open`
/// must be rejected on the final handle before any credential writes occur.
#[test]
fn a22_p1_3_finish_open_rejects_replaced_database() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let opts = OpenOptions {
        key_env: Some(fixture_key()),
        ..Default::default()
    };
    let lock = cashpilot_store_server::MigrateLock::try_acquire(dir.path()).unwrap();
    let resolved = ServerStore::resolve_key(dir.path(), &opts).unwrap();
    let verify = ServerStore::verify_key(dir.path(), &resolved, false).unwrap();
    let backup = cashpilot_store_server::BackupOutcome::AlreadyExists;
    let upgrade = ServerStore::upgrade_schema(dir.path(), &lock).unwrap();

    // Substitute a config-only DB stamped 888 with a plaintext row
    let _ = fs::remove_file(dir.path().join("cashpilot.db-wal"));
    let _ = fs::remove_file(dir.path().join("cashpilot.db-shm"));
    fs::remove_file(&db_path).unwrap();
    let sample_col = ["pawns", "api", "key"].join("_");
    let sample_val = format!("plain-{}", 888);
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             PRAGMA user_version = 888;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&sample_col, &sample_val],
        )
        .unwrap();
    }

    let err =
        ServerStore::finish_open(dir.path(), lock, resolved, verify, backup, upgrade).unwrap_err();
    assert!(
        matches!(err, StoreError::UnsupportedSchema(888)),
        "finish_open must reject substituted DB stamped 888, got {err:?}"
    );
    let conn = Connection::open(&db_path).unwrap();
    let stored: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [&sample_col],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored, sample_val,
        "substituted DB row must remain untouched"
    );
}

/// R3-L (Nitpick 12): Substituting a valid v23 database whose ciphertext uses a different key
/// must reach final key verification in `finish_open`, fail with `KeyMismatch`, and leave any
/// plaintext row unchanged.
#[test]
fn a22_p1_3_finish_open_rejects_replaced_v23_database_with_wrong_key() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let opts = OpenOptions {
        key_env: Some(fixture_key()),
        ..Default::default()
    };
    let lock = cashpilot_store_server::MigrateLock::try_acquire(dir.path()).unwrap();
    let resolved = ServerStore::resolve_key(dir.path(), &opts).unwrap();
    let verify = ServerStore::verify_key(dir.path(), &resolved, false).unwrap();
    let upgrade = ServerStore::upgrade_schema(dir.path(), &lock).unwrap();

    // Build a second valid v23 DB encrypted with a different key plus a plaintext secret row.
    let sub_dir = tempdir().unwrap();
    let sub_db = sub_dir.path().join(SERVER_DB_FILENAME);
    let sub_report = upgrade_to_v4(&sub_db).unwrap();
    assert_eq!(sub_report.current_version, SCHEMA_VERSION);

    let other_key = FernetKey::generate().unwrap();
    let foreign_val = format!("foreign-{}", 909);
    let foreign_enc = other_key.encrypt_value(&foreign_val).unwrap();
    let foreign_col = ["earnapp", "auth", "cookie"].join("_");
    let plain_col = ["pawns", "api", "key"].join("_");
    let plain_val = format!("plain-{}", 999);
    {
        let conn = Connection::open(&sub_db).unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&foreign_col, &foreign_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&plain_col, &plain_val],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    let _ = fs::remove_file(dir.path().join("cashpilot.db-wal"));
    let _ = fs::remove_file(dir.path().join("cashpilot.db-shm"));
    fs::copy(&sub_db, &db_path).unwrap();

    let err = ServerStore::finish_open(
        dir.path(),
        lock,
        resolved,
        verify,
        cashpilot_store_server::BackupOutcome::AlreadyExists,
        upgrade,
    )
    .unwrap_err();
    assert!(
        matches!(err, StoreError::Fernet(FernetError::KeyMismatch { .. })),
        "finish_open must reach final key verification and return KeyMismatch, got {err:?}"
    );
    let conn = Connection::open(&db_path).unwrap();
    let stored: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [&plain_col],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored, plain_val,
        "plaintext row in substituted v23 DB must remain unchanged"
    );
}

/// A22-5 (P1): Legacy index ownership must be checked case-insensitively before dropping,
/// and an uppercase legacy `IDX_EARNINGS_PLATFORM_DATE` on `earnings` must be dropped.
#[test]
fn a22_p1_5_legacy_index_ownership_and_uppercase_legacy_index_cleanup() {
    // 1. Foreign table owning idx_earnings_platform_date on v21 fixture must be rejected
    let dir1 = tempdir().unwrap();
    let db1 = dir1.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v21_3_7.db"), &db1).unwrap();
    {
        let conn = Connection::open(&db1).unwrap();
        conn.execute_batch("CREATE UNIQUE INDEX idx_earnings_platform_date ON config(key);")
            .unwrap();
    }
    let err = upgrade_to_v4(&db1).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "foreign idx_earnings_platform_date must be rejected, got {err:?}"
    );
    let conn = Connection::open(&db1).unwrap();
    let owner: String = read(
        &conn,
        "SELECT tbl_name FROM sqlite_master WHERE type='index' AND name='idx_earnings_platform_date'",
    );
    assert_eq!(owner, "config");

    // 2. Uppercase IDX_EARNINGS_PLATFORM_DATE on earnings in v22 fixture must be dropped
    let dir2 = tempdir().unwrap();
    let db2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db2).unwrap();
    {
        let conn = Connection::open(&db2).unwrap();
        conn.execute_batch(
            "CREATE UNIQUE INDEX IDX_EARNINGS_PLATFORM_DATE ON earnings(platform, date);",
        )
        .unwrap();
    }
    upgrade_to_v4(&db2).unwrap();
    let conn2 = Connection::open(&db2).unwrap();
    conn2
        .execute(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
             VALUES ('honeygain', 'worker-2', 'acc-2', '2026-12-10', 3.0, 'USD')",
            [],
        )
        .expect("second same-day source must succeed after uppercase legacy index drop");
}

/// A22-6 (P1): If `earnings.source` itself declares `COLLATE NOCASE`, rebuilding the index
/// inherits NOCASE and must be rejected before stamping v23.
#[test]
fn a22_p1_6_column_level_nocase_collation_rejected_before_stamping_v23() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE earnings;
             CREATE TABLE earnings (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 platform TEXT NOT NULL,
                 balance REAL NOT NULL,
                 currency TEXT NOT NULL DEFAULT 'USD',
                 date TEXT NOT NULL,
                 fx_rate_usd REAL,
                 source TEXT NOT NULL COLLATE NOCASE DEFAULT 'server',
                 account_id TEXT NOT NULL DEFAULT '',
                 created_at TEXT NOT NULL DEFAULT (datetime('now')),
                 earned REAL,
                 payout_address TEXT,
                 daily_low REAL
             );
             CREATE UNIQUE INDEX idx_earnings_platform_source_date
                 ON earnings(platform, source, account_id, date);",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db_path).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "column-level NOCASE collation must be rejected, got {err:?}"
    );
    let conn = Connection::open(&db_path).unwrap();
    let uv: i32 = read(&conn, "PRAGMA user_version");
    assert_eq!(uv, 22);
}

/// A22-7 (P1): Missing `source_accounts` triple uniqueness, nullable `earnings.account_id`,
/// conditional extra triggers on `source_accounts`, and late config-delete triggers must all
/// abort the upgrade before stamping v23.
#[test]
fn a22_p1_7_account_registration_constraints_defaults_triggers_and_late_delete() {
    // 1. source_accounts without UNIQUE(platform, source, account_id)
    {
        let dir = tempdir().unwrap();
        let db = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "DROP TABLE source_accounts;
             CREATE TABLE source_accounts (
                 id TEXT PRIMARY KEY NOT NULL,
                 platform TEXT NOT NULL,
                 source TEXT NOT NULL,
                 account_id TEXT NOT NULL,
                 retired INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            upgrade_to_v4(&db),
            Err(MigrationError::IncompatibleSchema(_))
        ));
    }

    // 2. Nullable earnings.account_id without DEFAULT ''
    {
        let dir = tempdir().unwrap();
        let db = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "DROP TABLE earnings;
             CREATE TABLE earnings (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 platform TEXT NOT NULL,
                 balance REAL NOT NULL,
                 currency TEXT NOT NULL DEFAULT 'USD',
                 date TEXT NOT NULL,
                 fx_rate_usd REAL,
                 source TEXT NOT NULL DEFAULT 'server',
                 account_id TEXT,
                 created_at TEXT NOT NULL DEFAULT (datetime('now')),
                 earned REAL,
                 payout_address TEXT,
                 daily_low REAL
             );",
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            upgrade_to_v4(&db),
            Err(MigrationError::IncompatibleSchema(_))
        ));
    }

    // 3. Conditional extra trigger on source_accounts that would suppress future registrations
    {
        let dir = tempdir().unwrap();
        let db = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_future BEFORE INSERT ON source_accounts
             WHEN NEW.platform = 'future_platform'
             BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            upgrade_to_v4(&db),
            Err(MigrationError::IncompatibleSchema(_))
        ));
    }

    // 4. Late config-delete trigger emptying source_accounts during step 5 inert-key cleanup
    {
        let dir = tempdir().unwrap();
        let db = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER wipe_registry_on_inert_del AFTER DELETE ON config
             WHEN OLD.key = 'TZ'
             BEGIN
                 DELETE FROM source_accounts;
             END;",
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            upgrade_to_v4(&db),
            Err(MigrationError::IncompleteAccountRegistration(_))
        ));
    }
}

/// A22-8 (P1): Legacy credential migration must roll back if an `AFTER UPDATE` trigger restores
/// an earlier credential to plaintext, must migrate BLOB keys using their original storage class,
/// and must preserve non-UTF-8 BLOB values without corrupting them into U+FFFD bytes.
#[test]
fn a22_p1_8_legacy_migration_after_trigger_rollback_blob_key_and_non_utf8_blob() {
    // 1. AFTER UPDATE trigger restoring first credential back to plaintext must roll back
    {
        let dir = tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let k1 = ["a", "api", "key"].join("_");
        let k2 = ["b", "api", "key"].join("_");
        let v1 = format!("plain-1-{}", 10);
        let v2 = format!("plain-2-{}", 20);
        store.with_connection(|db| {
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2), (?3, ?4)",
                rusqlite::params![&k1, &v1, &k2, &v2],
            )
            .unwrap();
            db.execute_batch(&format!(
                "CREATE TRIGGER restore_first AFTER UPDATE ON config
                 WHEN NEW.key = '{k2}'
                 BEGIN
                     UPDATE config SET value = '{v1}' WHERE key = '{k1}';
                 END;"
            ))
            .unwrap();
        });
        let err = store.encrypt_legacy_plaintext_credentials().unwrap_err();
        assert!(
            matches!(err, StoreError::ConfigWriteSkipped),
            "AFTER trigger restoring plaintext must roll back, got {err:?}"
        );
        let cur1: String = store.with_connection(|db| {
            db.query_row("SELECT value FROM config WHERE key = ?1", [&k1], |r| {
                r.get(0)
            })
            .unwrap()
        });
        let cur2: String = store.with_connection(|db| {
            db.query_row("SELECT value FROM config WHERE key = ?1", [&k2], |r| {
                r.get(0)
            })
            .unwrap()
        });
        assert_eq!(cur1, v1);
        assert_eq!(cur2, v2);
    }

    // 2. BLOB key migrates cleanly, and non-UTF-8 BLOB value (61 FF 62) is NOT corrupted
    {
        let dir = tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let blob_key_name = ["pawns", "api", "key"].join("_");
        let blob_val = format!("blob-val-{}", 30);
        let raw_key_name = ["earnapp", "auth", "cookie"].join("_");
        let raw_bytes: Vec<u8> = vec![0x61, 0xFF, 0x62];
        store.with_connection(|db| {
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![blob_key_name.as_bytes(), &blob_val],
            )
            .unwrap();
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![&raw_key_name, &raw_bytes],
            )
            .unwrap();
        });

        let migrated = store.encrypt_legacy_plaintext_credentials().unwrap();
        assert_eq!(migrated, vec![blob_key_name.clone()]);
        let stored_blob_key_val: String = store.with_connection(|db| {
            db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                [blob_key_name.as_bytes()],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert!(stored_blob_key_val.starts_with(ENC_PREFIX));
        assert_eq!(
            store.fernet().decrypt_value(&stored_blob_key_val).unwrap(),
            blob_val
        );

        let untouched_raw: Vec<u8> = store.with_connection(|db| {
            db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                [&raw_key_name],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            untouched_raw, raw_bytes,
            "non-UTF-8 BLOB credential must not be corrupted into U+FFFD"
        );
    }
}

/// R3-D (Major 3): Existing `source_accounts` validation must require canonical defaults for
/// both omitted fields `id` and `retired` before accepting the registry and stamping v23.
#[test]
fn r3_d_source_accounts_missing_defaults_rejected_before_stamping_v23() {
    let cases = [
        (
            "missing id default",
            "DROP TABLE source_accounts;
             CREATE TABLE source_accounts (
                 id TEXT PRIMARY KEY NOT NULL,
                 platform TEXT NOT NULL,
                 source TEXT NOT NULL,
                 account_id TEXT NOT NULL,
                 retired INTEGER NOT NULL DEFAULT 0,
                 UNIQUE(platform, source, account_id)
             );",
        ),
        (
            "missing retired default",
            "DROP TABLE source_accounts;
             CREATE TABLE source_accounts (
                 id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                 platform TEXT NOT NULL,
                 source TEXT NOT NULL,
                 account_id TEXT NOT NULL,
                 retired INTEGER NOT NULL,
                 UNIQUE(platform, source, account_id)
             );",
        ),
    ];

    for (label, ddl) in cases {
        let dir = tempdir().unwrap();
        let db = dir.path().join(SERVER_DB_FILENAME);
        fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(ddl).unwrap();
            // Pre-register every existing stream so backfill inserts nothing and only validation catches it.
            conn.execute_batch(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 SELECT lower(hex(randomblob(16))), platform, source, account_id, 0
                 FROM (SELECT DISTINCT platform, source, account_id FROM earnings);",
            )
            .unwrap();
        }
        let err = upgrade_to_v4(&db).unwrap_err();
        assert!(
            matches!(err, MigrationError::IncompatibleSchema(_)),
            "{label}: expected IncompatibleSchema, got {err:?}"
        );
        let conn = Connection::open(&db).unwrap();
        let uv: i32 = read(&conn, "PRAGMA user_version");
        assert_eq!(uv, 22, "{label}: must not stamp v23");
    }
}

/// R3-E (Major 4): `source_accounts` key columns with non-BINARY column collation (e.g. `NOCASE`
/// even when the unique index explicitly uses `BINARY`) must be rejected before stamping v23.
#[test]
fn r3_e_source_accounts_non_binary_column_collation_rejected_before_stamping_v23() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "DROP TABLE source_accounts;
             CREATE TABLE source_accounts (
                 id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                 platform TEXT NOT NULL,
                 source TEXT NOT NULL COLLATE NOCASE,
                 account_id TEXT NOT NULL,
                 retired INTEGER NOT NULL DEFAULT 0,
                 UNIQUE(platform COLLATE BINARY, source COLLATE BINARY, account_id COLLATE BINARY)
             );
             INSERT INTO source_accounts (platform, source, account_id)
             SELECT DISTINCT platform, UPPER(source), account_id FROM earnings;",
        )
        .unwrap();
    }
    let err = upgrade_to_v4(&db).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "source_accounts column-level NOCASE must be rejected, got {err:?}"
    );
    let conn = Connection::open(&db).unwrap();
    let uv: i32 = read(&conn, "PRAGMA user_version");
    assert_eq!(uv, 22, "must not stamp v23");
}

/// R3-H (Minor 8): `ServerStore::open` must preserve `OpenOptions.accept_unreadable_credentials`
/// into final verification even when initial verification returned `Matched` (via an inert
/// `CASHPILOT_API_KEY` row that the upgrade subsequently deletes, leaving only unreadable tokens).
#[test]
fn r3_h_open_preserves_accept_unreadable_override_after_inert_key_deletion() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db_path).unwrap();

    let key_a = FernetKey::generate().unwrap();
    let key_b = FernetKey::generate().unwrap();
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

    let opts = OpenOptions {
        key_env: Some(key_a.as_base64()),
        accept_unreadable_credentials: true,
        ..Default::default()
    };
    let (_store, report) = ServerStore::open(dir.path(), opts)
        .expect("open with accept_unreadable_credentials=true must succeed on first boot");
    assert_eq!(report.upgrade.current_version, SCHEMA_VERSION);
    assert!(
        matches!(
            report.key_verify,
            KeyVerifyOutcome::AcceptedUnreadable { checked } if checked >= 1
        ),
        "final verification must report AcceptedUnreadable, got {:?}",
        report.key_verify
    );
}

/// R3-I (Minor 9): Inert config key deletion must remove both TEXT and BLOB rows matching by
/// exact bytes while leaving differently named or different-case keys untouched.
#[test]
fn r3_i_inert_config_keys_deleted_for_both_text_and_blob_exact_bytes() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    let api_val = format!("blob-api-{}", 303);
    let tz_val = "UTC";
    let keep_lower = "tz";
    let keep_other = "TZ_KEEP";
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![b"CASHPILOT_API_KEY".as_slice(), &api_val],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![b"TZ".as_slice(), tz_val],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![keep_lower, "keep-lower"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![keep_other, "keep-other"],
        )
        .unwrap();
    }

    let report = upgrade_to_v4(&db).unwrap();
    assert_eq!(report.current_version, SCHEMA_VERSION);
    let conn = Connection::open(&db).unwrap();
    let remaining_inert: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM config
             WHERE key IN ('CASHPILOT_API_KEY', 'TZ')
                OR key IN (CAST('CASHPILOT_API_KEY' AS BLOB), CAST('TZ' AS BLOB))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining_inert, 0,
        "both TEXT and BLOB inert rows must be deleted"
    );
    let lower_val: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [keep_lower],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(lower_val, "keep-lower");
    let other_val: String = conn
        .query_row(
            "SELECT value FROM config WHERE key = ?1",
            [keep_other],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other_val, "keep-other");
}

/// R3-J (Minor 10): If a trigger silently skips an `INSERT INTO migrations`, the upgrade must
/// fail and roll back instead of committing without persisted migration records.
#[test]
fn r3_j_skipped_migration_record_insert_aborts_upgrade() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS migrations (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 applied_at TEXT NOT NULL DEFAULT (datetime('now'))
             );
             CREATE TRIGGER skip_migration_record BEFORE INSERT ON migrations BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
        // Ensure at least one step is applied so INSERT INTO migrations executes.
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('TZ', 'UTC')",
            [],
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "skipped migrations insert must fail upgrade, got {err:?}"
    );
    let conn = Connection::open(&db).unwrap();
    let uv: i32 = read(&conn, "PRAGMA user_version");
    assert_eq!(
        uv, 22,
        "upgrade must roll back when migrations insert is skipped"
    );
}

/// R3-K (Minor 11): If a `BEFORE DELETE` trigger silently skips deletion of an inert config row,
/// final validation must fail and roll back before stamping v23.
#[test]
fn r3_k_surviving_inert_config_row_aborts_and_rolls_back_upgrade() {
    let dir = tempdir().unwrap();
    let db = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('TZ', 'UTC')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER skip_tz_delete BEFORE DELETE ON config WHEN OLD.key = 'TZ' BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
    }

    let err = upgrade_to_v4(&db).unwrap_err();
    assert!(
        matches!(err, MigrationError::IncompatibleSchema(_)),
        "surviving inert config row must fail upgrade, got {err:?}"
    );
    let conn = Connection::open(&db).unwrap();
    let uv: i32 = read(&conn, "PRAGMA user_version");
    assert_eq!(
        uv, 22,
        "upgrade must roll back when inert config row survives"
    );
}

/// C (compat dispatch): `cashpilot-store-server` CLI `upgrade --database` and
/// `compat upgrade --data-dir` must run schema 23 AND legacy plaintext credential conversion
/// (never skipping either).
#[test]
fn compat_dispatch_cli_runs_schema_23_and_credential_conversion() {
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");

    // 1. `upgrade --database <path>` upgrades v22 -> v23 AND encrypts plaintext `earnapp_token`.
    let dir1 = tempdir().unwrap();
    let db1 = dir1.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db1).unwrap();
    {
        let c = Connection::open(&db1).unwrap();
        let before: String = c
            .query_row(
                "SELECT value FROM config WHERE key = 'earnapp_token'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !before.starts_with(ENC_PREFIX),
            "fixture earnapp_token should start as plaintext"
        );
    }

    let out1 = std::process::Command::new(bin)
        .args(["upgrade", "--database"])
        .arg(&db1)
        .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
        .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
        .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
        .output()
        .expect("run cashpilot-store-server upgrade");
    assert!(
        out1.status.success(),
        "upgrade --database failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    {
        let c = Connection::open(&db1).unwrap();
        assert_eq!(read::<i32>(&c, "PRAGMA user_version"), SCHEMA_VERSION);
        let after: String = c
            .query_row(
                "SELECT value FROM config WHERE key = 'earnapp_token'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            after.starts_with(ENC_PREFIX),
            "upgrade --database must convert plaintext credentials to enc:, got: {after}"
        );
    }

    // 2. `compat upgrade --data-dir <dir>` runs full ServerStore::open (pre-4.0.0 backup +
    // schema 23 + credential conversion) and is idempotent on a second run.
    let dir2 = tempdir().unwrap();
    let db2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &db2).unwrap();

    for attempt in 1..=2 {
        let out2 = std::process::Command::new(bin)
            .args(["compat", "upgrade", "--data-dir"])
            .arg(dir2.path())
            .env("CASHPILOT_ENCRYPTION_KEY", fixture_key())
            .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
            .env_remove("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")
            .output()
            .expect("run cashpilot-store-server compat upgrade");
        assert!(
            out2.status.success(),
            "compat upgrade attempt {attempt} failed: {}",
            String::from_utf8_lossy(&out2.stderr)
        );
    }
    assert!(
        dir2.path()
            .join("backups")
            .join("pre-4.0.0")
            .join("manifest.json")
            .is_file(),
        "compat upgrade must create backups/pre-4.0.0/manifest.json"
    );
    {
        let c = Connection::open(&db2).unwrap();
        assert_eq!(read::<i32>(&c, "PRAGMA user_version"), SCHEMA_VERSION);
        let after: String = c
            .query_row(
                "SELECT value FROM config WHERE key = 'earnapp_token'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            after.starts_with(ENC_PREFIX),
            "compat upgrade must convert plaintext credentials to enc:"
        );
    }
}

/// 3.x `app/database.py:_decrypt_checked` logs a value encrypted under another key at ERROR,
/// names the encryption key settings and the data folder's key file, says it is not a bad
/// credential and gives the recovery steps. Never the value or the key.
#[test]
fn decrypt_mismatch_logs_the_3x_error_and_recovery_guidance() {
    const CHILD_ENV: &str = "CASHPILOT_TEST_DECRYPT_MISMATCH_LOG";
    const CHILD_DIR_ENV: &str = "CASHPILOT_TEST_DECRYPT_MISMATCH_DIR";
    let sample_val = format!("other-val-{}", 404);
    if std::env::var_os(CHILD_ENV).is_none() {
        let dir = tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "decrypt_mismatch_logs_the_3x_error_and_recovery_guidance",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, "1")
            .env(CHILD_DIR_ENV, dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed: {stdout}\n{stderr}");
        assert!(
            stdout.contains("1 passed"),
            "child must run the exact test: {stdout}"
        );
        // The store logs the canonical data folder it locked (a /private prefix on macOS,
        // a verbatim prefix on Windows), so compare against the same form.
        let key_file = std::fs::canonicalize(dir.path())
            .unwrap()
            .join(".fernet_key");
        let expected = format!(
            "[ERROR] cashpilot_store_server: Failed to decrypt a stored credential: the \
             credential-encryption key (CASHPILOT_ENCRYPTION_KEY / {}) does not match the key \
             this value was encrypted with. This is NOT a bad credential and NOT \
             CASHPILOT_SECRET_KEY, which only signs sessions. Restore the original encryption \
             key to recover, or re-enter the affected credentials.\n",
            key_file.display()
        );
        assert!(
            stderr.contains(&expected),
            "missing the 3.x error line.\nexpected: {expected}\nstderr: {stderr}"
        );
        assert!(
            !stderr.contains(&sample_val),
            "the value must never be logged"
        );
        return;
    }

    let dir = std::path::PathBuf::from(std::env::var_os(CHILD_DIR_ENV).unwrap());
    let (store, _) = ServerStore::open(&dir, OpenOptions::default()).unwrap();
    let other_key = FernetKey::generate().unwrap();
    let foreign_enc = other_key.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    store.with_connection(|db| {
        db.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &foreign_enc],
        )
        .unwrap();
    });
    assert_eq!(store.get_config(&cfg_col).unwrap().as_deref(), Some(""));
}

/// A restored or hand-edited file can name the current version and still lack a column.
#[test]
fn a_missing_column_is_added_when_the_version_is_already_current() {
    let dir = tempdir().unwrap();
    let path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(fixture_path("server_v22_main.db"), &path).unwrap();
    upgrade_to_v4(&path).unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch("ALTER TABLE earnings DROP COLUMN fx_rate_usd;")
        .unwrap();

    let report = upgrade_to_v4(&path).unwrap();
    assert_eq!(report.previous_version, SCHEMA_VERSION);
    assert_eq!(report.applied, ["earnings.fx_rate_usd"]);
    let conn = Connection::open(&path).unwrap();
    let rows: i64 = read(
        &conn,
        "SELECT count(*) FROM earnings WHERE fx_rate_usd IS NULL",
    );
    assert_eq!(rows, 1, "the column is back and the reading is kept");
}
