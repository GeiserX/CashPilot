use cashpilot_store_server::{MoveWorkerOutcome, OpenOptions, ServerStore, StoreError};
use rusqlite::{OptionalExtension, params};
use tempfile::tempdir;

fn open_test_store() -> (tempfile::TempDir, ServerStore) {
    let dir = tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    (dir, store)
}

fn insert_worker(store: &ServerStore, client_id: &str, name: &str, device_type: &str) -> i64 {
    store
        .with_connection(|db| {
            let info = serde_json::json!({"device_type": device_type}).to_string();
            db.execute(
                "INSERT INTO workers (client_id, name, system_info) VALUES (?1, ?2, ?3)",
                params![client_id, name, info],
            )?;
            Ok::<_, rusqlite::Error>(db.last_insert_rowid())
        })
        .unwrap()
}

#[test]
fn move_worker_client_id_updates_all_tables() {
    let (_dir, store) = open_test_store();
    let old = "my-macbook.local";
    let new = "0123456789abcdef0123456789abcdef";
    let wid = insert_worker(&store, old, old, "desktop");
    // Another worker whose client_id starts with "<old>_" must keep its own config keys.
    let other_id = format!("{old}_2");
    let _other_wid = insert_worker(&store, &other_id, &other_id, "desktop");

    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('honeygain', 5.0, 'USD', '2026-12-01', ?1)",
                params![old],
            )?;
            db.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('worker', ?1, 'offline')",
                params![old],
            )?;
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'managed')",
                params![format!("worker_{old}_upgrade_mode")],
            )?;
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'announce')",
                params![format!("worker_{other_id}_upgrade_mode")],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    // The move succeeds for the authenticated row_id.
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );

    // Verify all tables moved atomically and the other worker's key stayed intact.
    store
        .with_connection(|db| {
            let cid: String = db.query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                params![wid],
                |r| r.get(0),
            )?;
            assert_eq!(cid, new);
            let source: String =
                db.query_row("SELECT source FROM earnings LIMIT 1", [], |r| r.get(0))?;
            assert_eq!(source, new);
            let subject: String =
                db.query_row("SELECT subject FROM alerts LIMIT 1", [], |r| r.get(0))?;
            assert_eq!(subject, new);
            let moved_cfg: String = db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![format!("worker_{new}_upgrade_mode")],
                |r| r.get(0),
            )?;
            assert_eq!(moved_cfg, "managed");
            let other_cfg: String = db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![format!("worker_{other_id}_upgrade_mode")],
                |r| r.get(0),
            )?;
            assert_eq!(other_cfg, "announce");
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
}

#[test]
fn move_worker_client_id_refuses_type_mismatch_collision_and_server() {
    let (_dir, store) = open_test_store();
    let old = "docker-box";
    let new = "fedcba9876543210fedcba9876543210";
    let docker_wid = insert_worker(&store, old, old, "docker");

    // Desktop merge must refuse a non-desktop row.
    assert_eq!(
        store
            .move_worker_client_id(docker_wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::TypeMismatch
    );

    // Nested JSON {"nested": {"device_type": "desktop"}} must NOT match top-level device_type.
    let nested_wid = store
        .with_connection(|db| {
            let info = serde_json::json!({"nested": {"device_type": "desktop"}}).to_string();
            db.execute(
                "INSERT INTO workers (client_id, name, system_info) VALUES (?1, ?2, ?3)",
                params!["nested-box", "nested-box", info],
            )?;
            Ok::<_, rusqlite::Error>(db.last_insert_rowid())
        })
        .unwrap();
    assert_eq!(
        store
            .move_worker_client_id(nested_wid, "nested-box", new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::TypeMismatch
    );

    // Wrong row_id on a live move must be refused.
    assert_eq!(
        store
            .move_worker_client_id(docker_wid + 999, old, new, "docker")
            .unwrap(),
        MoveWorkerOutcome::NotFound
    );

    // Reserved "server" id is always refused.
    assert_eq!(
        store
            .move_worker_client_id(docker_wid, "server", new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Reserved
    );
    assert_eq!(
        store
            .move_worker_client_id(docker_wid, old, "server", "docker")
            .unwrap(),
        MoveWorkerOutcome::Reserved
    );

    // Collision: both old and new already exist.
    let desk_a_wid = insert_worker(&store, "desk-a", "desk-a", "desktop");
    insert_worker(&store, new, "desk-b", "desktop");
    assert_eq!(
        store
            .move_worker_client_id(desk_a_wid, "desk-a", new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Collision
    );

    // Zero matches -> NotFound.
    assert_eq!(
        store
            .move_worker_client_id(
                9999,
                "missing",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "desktop"
            )
            .unwrap(),
        MoveWorkerOutcome::NotFound
    );
}

#[test]
fn move_worker_client_id_rolls_back_when_worker_update_is_skipped() {
    let (_dir, store) = open_test_store();
    let old = "skip-worker.local";
    let new = "1234567890abcdef1234567890abcdef";
    let wid = insert_worker(&store, old, old, "desktop");

    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('honeygain', 7.5, 'USD', '2026-12-01', ?1)",
                params![old],
            )?;
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'managed')",
                params![format!("worker_{old}_upgrade_mode")],
            )?;
            db.execute_batch(&format!(
                "CREATE TRIGGER skip_worker_move BEFORE UPDATE ON workers \
                 WHEN OLD.client_id = '{old}' BEGIN SELECT RAISE(IGNORE); END;"
            ))?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    let err = store
        .move_worker_client_id(wid, old, new, "desktop")
        .unwrap_err();
    assert!(
        matches!(err, StoreError::WorkerMoveIncomplete),
        "expected WorkerMoveIncomplete, got {err:?}"
    );

    store
        .with_connection(|db| {
            let cid: String = db.query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                params![wid],
                |r| r.get(0),
            )?;
            assert_eq!(cid, old);
            let source: String =
                db.query_row("SELECT source FROM earnings LIMIT 1", [], |r| r.get(0))?;
            assert_eq!(source, old);
            let cfg: String = db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![format!("worker_{old}_upgrade_mode")],
                |r| r.get(0),
            )?;
            assert_eq!(cfg, "managed");
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
}

#[test]
fn move_worker_client_id_rolls_back_when_config_insert_is_skipped() {
    let (_dir, store) = open_test_store();
    let old = "skip-cfg.local";
    let new = "abcdef0123456789abcdef0123456789";
    let wid = insert_worker(&store, old, old, "desktop");

    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'managed')",
                params![format!("worker_{old}_upgrade_mode")],
            )?;
            db.execute_batch(&format!(
                "CREATE TRIGGER skip_cfg_insert BEFORE INSERT ON config \
                 WHEN NEW.key LIKE 'worker_{new}_%' BEGIN SELECT RAISE(IGNORE); END;"
            ))?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    let err = store
        .move_worker_client_id(wid, old, new, "desktop")
        .unwrap_err();
    assert!(
        matches!(err, StoreError::WorkerMoveIncomplete),
        "expected WorkerMoveIncomplete, got {err:?}"
    );

    store
        .with_connection(|db| {
            let cid: String = db.query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                params![wid],
                |r| r.get(0),
            )?;
            assert_eq!(cid, old);
            let cfg: String = db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![format!("worker_{old}_upgrade_mode")],
                |r| r.get(0),
            )?;
            assert_eq!(cfg, "managed");
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
}

#[test]
fn move_worker_client_id_rolls_back_when_dependent_earnings_update_is_skipped() {
    let (_dir, store) = open_test_store();
    let old = "skip-earnings.local";
    let new = "00112233445566778899aabbccddeeff";
    let wid = insert_worker(&store, old, old, "desktop");

    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('honeygain', 3.0, 'USD', '2026-12-01', ?1)",
                params![old],
            )?;
            db.execute_batch(&format!(
                "CREATE TRIGGER skip_earnings_move BEFORE UPDATE ON earnings \
                 WHEN OLD.source = '{old}' BEGIN SELECT RAISE(IGNORE); END;"
            ))?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    let err = store
        .move_worker_client_id(wid, old, new, "desktop")
        .unwrap_err();
    assert!(
        matches!(err, StoreError::WorkerMoveIncomplete),
        "expected WorkerMoveIncomplete, got {err:?}"
    );

    store
        .with_connection(|db| {
            let cid: String = db.query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                params![wid],
                |r| r.get(0),
            )?;
            assert_eq!(cid, old);
            let source: String =
                db.query_row("SELECT source FROM earnings LIMIT 1", [], |r| r.get(0))?;
            assert_eq!(source, old);
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
}

#[test]
fn lost_reply_retry_with_the_same_row_is_moved() {
    let (_dir, store) = open_test_store();
    let old = "retry.local";
    let new = "0123456789abcdef0123456789abcde0";
    let wid = insert_worker(&store, old, old, "desktop");
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
}

#[test]
fn lost_reply_retry_with_another_row_is_a_collision() {
    let (_dir, store) = open_test_store();
    let old = "retry-other.local";
    let new = "0123456789abcdef0123456789abcde1";
    let wid = insert_worker(&store, old, old, "desktop");
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
    assert_eq!(
        store
            .move_worker_client_id(wid + 999, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Collision
    );
}

fn config_value(store: &ServerStore, key: &str) -> Option<String> {
    store
        .with_connection(|db| {
            db.query_row(
                "SELECT value FROM config WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
        })
        .unwrap()
}

fn client_id_of(store: &ServerStore, wid: i64) -> String {
    store
        .with_connection(|db| {
            db.query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                params![wid],
                |r| r.get(0),
            )
        })
        .unwrap()
}

#[test]
fn move_never_overwrites_another_live_workers_setting() {
    let (_dir, store) = open_test_store();
    let old = "clobber.local";
    let new = "0123456789abcdef0123456789abcde2";
    let wid = insert_worker(&store, old, old, "desktop");
    let child = format!("{new}_child");
    insert_worker(&store, &child, &child, "desktop");
    let stale = format!("worker_{old}_child_upgrade_mode");
    let live = format!("worker_{child}_upgrade_mode");
    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'managed')",
                params![stale],
            )?;
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'announce')",
                params![live],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Collision
    );
    assert_eq!(config_value(&store, &live).as_deref(), Some("announce"));
    assert_eq!(config_value(&store, &stale).as_deref(), Some("managed"));
    assert_eq!(client_id_of(&store, wid), old);
}

#[test]
fn move_keeps_copying_when_no_live_worker_owns_the_destination() {
    let (_dir, store) = open_test_store();
    let old = "no-owner.local";
    let new = "0123456789abcdef0123456789abcde3";
    let wid = insert_worker(&store, old, old, "desktop");
    // A live worker under "<new>_…" whose keys the move does not touch.
    let child = format!("{new}_child");
    insert_worker(&store, &child, &child, "desktop");
    let own = format!("worker_{old}_upgrade_mode");
    store
        .with_connection(|db| {
            db.execute(
                "INSERT INTO config (key, value) VALUES (?1, 'managed')",
                params![own],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
    assert_eq!(
        config_value(&store, &format!("worker_{new}_upgrade_mode")).as_deref(),
        Some("managed")
    );
}

#[test]
fn move_on_a_schema_21_connection_is_refused_before_any_write() {
    let (_dir, store) = open_test_store();
    let old = "old-schema.local";
    let new = "0123456789abcdef0123456789abcde4";
    let wid = insert_worker(&store, old, old, "desktop");
    store
        .with_connection(|db| db.execute_batch("PRAGMA user_version = 21;"))
        .unwrap();
    let err = store
        .move_worker_client_id(wid, old, new, "desktop")
        .unwrap_err();
    assert!(
        matches!(err, StoreError::UnsupportedSchema(21)),
        "expected UnsupportedSchema(21), got {err:?}"
    );
    assert_eq!(client_id_of(&store, wid), old);

    // Schema 22 has source_accounts, so the move goes ahead.
    store
        .with_connection(|db| db.execute_batch("PRAGMA user_version = 22;"))
        .unwrap();
    assert_eq!(
        store
            .move_worker_client_id(wid, old, new, "desktop")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
}

#[test]
fn an_old_id_with_a_wildcard_moves_only_its_own_settings() {
    let (_dir, store) = open_test_store();
    let new = "0123456789abcdef0123456789abcde3";
    let wid = insert_worker(&store, "p%", "p%", "android");
    store.set_config("worker_p%_watts", "1").unwrap();
    store.set_config("worker_px_watts", "2").unwrap();
    assert_eq!(
        store
            .move_worker_client_id(wid, "p%", new, "android")
            .unwrap(),
        MoveWorkerOutcome::Moved
    );
    let moved = config_value(&store, &format!("worker_{new}_watts"));
    assert_eq!(moved.as_deref(), Some("1"));
    assert_eq!(config_value(&store, "worker_p%_watts"), None);
    let other = config_value(&store, "worker_px_watts");
    assert_eq!(other.as_deref(), Some("2"));
}
