use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use cashpilot_store_server::upgrade::upgrade_to_v4_with_fault;
use cashpilot_store_server::{
    ENC_PREFIX, FernetError, FernetKey, INERT_CONFIG_KEYS, KeySource, KeyVerifyOutcome,
    MigrationError, OpenOptions, SCHEMA_VERSION, SERVER_DB_FILENAME, ServerStore, StoreError,
    UpgradeFault, upgrade_to_v4,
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
    store.set_config("honeygain_password", &updated_val).unwrap();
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
        matches!(err, MigrationError::Sqlite(_)),
        "duplicate rows blocking unique index must fail upgrade, got {err:?}"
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
