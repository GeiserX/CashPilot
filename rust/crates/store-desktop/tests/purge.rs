//! Retention purge tests.

use cashpilot_store_desktop::{DATABASE_NAME, PURGE_BUDGET, PurgeError, Store};
use rusqlite::{Connection, params};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn open_accounts_store() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open_with_accounts(dir.path()).unwrap();
    (dir, store)
}

fn insert_earning(
    store: &mut Store,
    platform: &str,
    account_id: &str,
    balance: f64,
    created_at: &str,
) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, account_id, balance, currency, created_at) \
                 VALUES(?1, ?2, ?3, 'USD', ?4)",
                params![platform, account_id, balance, created_at],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
}

fn count_rows(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// 2025-01-31T00:00:00.1Z in SystemTime (UTC).
fn fixed_now_jan31_2025() -> SystemTime {
    UNIX_EPOCH + Duration::new(1_738_281_600, 100_000_000)
}

/// `retention_days <= 0` is an immediate no-op.
#[test]
fn retention_days_zero_or_negative_is_noop() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-01-02T00:00:00Z");
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('expired', 'old', '', '2020-01-01 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    assert_eq!(store.purge_old_data(0).unwrap(), 0);
    assert_eq!(store.purge_old_data(-30).unwrap(), 0);
    assert_eq!(count_rows(store.connection(), "earnings"), 2);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
}

/// Active platforms keep every row (even old ones); expired platforms keep
/// MAX(id) per (platform, account_id). Also tests exact edge day boundary.
#[test]
fn active_platform_keeps_all_rows_and_expired_keeps_latest_per_account() {
    let (_dir, mut store) = open_accounts_store();
    // Cutoff for retention_days=30 from 2025-01-31T00:00:00.1Z is 2025-01-01T00:00:00.1Z.
    store.set_purge_now(Some(Box::new(fixed_now_jan31_2025)));

    // Active platform: has one row right ON the cutoff edge and one ancient row.
    insert_earning(&mut store, "active", "acct-a", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(
        &mut store,
        "active",
        "acct-a",
        2.0,
        "2025-01-01T00:00:00.1Z",
    );

    // Expired platform with two accounts: latest row is 1ms BEFORE cutoff.
    let exp_a_old = insert_earning(&mut store, "expired", "acct-1", 1.0, "2024-06-01T00:00:00Z");
    let exp_a_keep = insert_earning(
        &mut store,
        "expired",
        "acct-1",
        2.0,
        "2025-01-01T00:00:00.099Z",
    );
    let exp_b_old = insert_earning(&mut store, "expired", "acct-2", 3.0, "2024-06-01T00:00:00Z");
    let exp_b_keep = insert_earning(&mut store, "expired", "acct-2", 4.0, "2024-12-31T23:59:59Z");

    let deleted = store.purge_old_data(30).unwrap();
    assert_eq!(deleted, 2);

    let active_count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM earnings WHERE platform = 'active'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_count, 2, "active platform must keep all rows");

    let mut stmt = store
        .connection()
        .prepare("SELECT id FROM earnings WHERE platform = 'expired' ORDER BY id ASC")
        .unwrap();
    let kept_ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(kept_ids, vec![exp_a_keep, exp_b_keep]);
    assert!(!kept_ids.contains(&exp_a_old));
    assert!(!kept_ids.contains(&exp_b_old));
}

/// The last good balance of each account stays behind the failed reads after it, and so does
/// the newest failed read. An account that never had a good one keeps only its newest row.
#[test]
fn the_last_good_row_of_a_silent_platform_outlives_later_failed_reads() {
    let (_dir, mut store) = open_accounts_store();
    store.set_purge_now(Some(Box::new(fixed_now_jan31_2025)));
    let mut insert = |account: &str, error: &str| {
        let id = insert_earning(&mut store, "silent", account, 1.0, "2024-06-01T00:00:00Z");
        let set = "UPDATE earnings SET error = ?1 WHERE id = ?2";
        store
            .write(|tx| Ok(tx.execute(set, params![error, id])?))
            .unwrap();
        id
    };
    insert("a", "");
    let good = insert("a", "");
    insert("a", "HTTP 403");
    let failed = insert("a", "HTTP 403");
    insert("b", "HTTP 403");
    let only_failed = insert("b", "HTTP 403");
    insert("c", "HTTP 403");
    let recovered = insert("c", "");

    assert_eq!(store.purge_old_data(30).unwrap(), 4);
    let sql = "SELECT id FROM earnings ORDER BY id";
    let kept = |store: &Store| -> Vec<i64> {
        let mut read = store.connection().prepare(sql).unwrap();
        let rows = read.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let expected = [good, failed, only_failed, recovered];
    assert_eq!(kept(&store), expected);
    assert_eq!(store.purge_old_data(30).unwrap(), 0, "the next one");
    assert_eq!(kept(&store), expected);
}

/// RFC3339Nano fractional seconds and timezone offsets compare chronologically in UTC.
#[test]
fn fractional_second_and_offset_timestamp_order() {
    let (_dir, mut store) = open_accounts_store();
    // Cutoff = 2025-01-01T00:00:00.1Z
    store.set_purge_now(Some(Box::new(fixed_now_jan31_2025)));

    // .11Z is 10ms AFTER .1Z (active -> keeps both rows).
    insert_earning(&mut store, "frac", "a1", 1.0, "2024-06-01T00:00:00Z");
    insert_earning(&mut store, "frac", "a1", 2.0, "2025-01-01T00:00:00.11Z");

    // +02:00 is 2024-12-31T23:00:00Z, BEFORE cutoff (expired -> keeps 1 latest row).
    insert_earning(&mut store, "offset", "a2", 3.0, "2024-06-01T00:00:00Z");
    insert_earning(&mut store, "offset", "a2", 4.0, "2025-01-01T01:00:00+02:00");

    let deleted = store.purge_old_data(30).unwrap();
    assert_eq!(deleted, 1);

    let frac_count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM earnings WHERE platform = 'frac'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let offset_count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM earnings WHERE platform = 'offset'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(frac_count, 2);
    assert_eq!(offset_count, 1);
}

/// Any mismatch between deleted IDs and expected expired non-latest IDs rolls
/// back the transaction and raises `retention_warning()`.
#[test]
fn refused_on_deleted_id_mismatch_rolls_back_and_sets_warning() {
    enum Case {
        ExtraKeptRowDeleted,
        ExpiredLatestDeleted,
        ReturnedIdsMissingExpected,
    }
    for case in [
        Case::ExtraKeptRowDeleted,
        Case::ExpiredLatestDeleted,
        Case::ReturnedIdsMissingExpected,
    ] {
        let (_dir, mut store) = open_accounts_store();
        insert_earning(&mut store, "active", "a1", 10.0, "2020-01-01T00:00:00Z");
        insert_earning(&mut store, "active", "a1", 15.0, "2099-01-01T00:00:00Z");
        insert_earning(&mut store, "expired", "e1", 3.0, "2020-01-01T00:00:00Z");
        insert_earning(&mut store, "expired", "e1", 4.0, "2020-02-01T00:00:00Z");
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO runtime_events(slug, event, detail, created_at) \
                     VALUES('active', 'old', '', '2020-01-01 00:00:00')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        store.set_purge_after_delete_hook(Some(Box::new(move |conn, deleted_ids, _deadline| {
            match case {
                Case::ExtraKeptRowDeleted => {
                    let id: i64 = conn.query_row(
                        "DELETE FROM earnings WHERE id = (SELECT MIN(id) FROM earnings WHERE platform = 'active') RETURNING id",
                        [],
                        |r| r.get(0),
                    )?;
                    deleted_ids.push(id);
                }
                Case::ExpiredLatestDeleted => {
                    let id: i64 = conn.query_row(
                        "DELETE FROM earnings WHERE platform = 'expired' RETURNING id",
                        [],
                        |r| r.get(0),
                    )?;
                    deleted_ids.push(id);
                }
                Case::ReturnedIdsMissingExpected => {
                    deleted_ids.clear();
                }
            }
            Ok(())
        })));

        let err = store.purge_old_data(400).unwrap_err();
        assert!(
            matches!(err, PurgeError::Refused(ref msg) if msg.contains("nothing was deleted")),
            "expected Refused, got {err:?}"
        );
        assert!(
            !store.retention_warning().is_empty(),
            "retention_warning must be set after refusal"
        );
        // Full rollback: all 4 earnings rows and the old runtime_event survive.
        assert_eq!(count_rows(store.connection(), "earnings"), 4);
        assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
    }
}

/// Budget expiry rolls back, deletes nothing, and preserves any prior
/// refusal warning. A subsequent normal purge succeeds and clears the warning.
#[test]
fn deferred_on_budget_expiry_deletes_nothing_and_preserves_prior_warning() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('expired', 'old', '', '2020-01-01 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // First trigger a refusal so a prior warning is set.
    store.set_purge_after_delete_hook(Some(Box::new(|_conn, deleted_ids, _deadline| {
        deleted_ids.push(999_999);
        Ok(())
    })));
    assert!(matches!(
        store.purge_old_data(400),
        Err(PurgeError::Refused(_))
    ));
    let prior_warning = store.retention_warning();
    assert!(!prior_warning.is_empty());

    // Now set a short budget and sleep past it inside the hook.
    store.set_purge_budget(Some(Duration::from_millis(40)));
    store.set_purge_after_delete_hook(Some(Box::new(|_conn, _deleted_ids, _deadline| {
        thread::sleep(Duration::from_millis(80));
        Ok(())
    })));

    let err = store.purge_old_data(400).unwrap_err();
    assert!(
        matches!(err, PurgeError::Deferred(ref msg) if msg.contains("nothing was deleted")),
        "expected Deferred, got {err:?}"
    );
    assert_eq!(
        store.retention_warning(),
        prior_warning,
        "deferred purge must preserve prior refusal warning"
    );
    assert_eq!(count_rows(store.connection(), "earnings"), 2);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
}

/// When another writer holds the SQLite write lock past `PURGE_BUDGET`,
/// `begin_immediate` defers cleanly without deleting anything.
#[test]
fn deferred_when_begin_immediate_busy_past_budget() {
    let (dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");

    let peer = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    peer.execute_batch("BEGIN IMMEDIATE").unwrap();

    store.set_purge_budget(Some(Duration::from_millis(50)));
    let started = std::time::Instant::now();
    let err = store.purge_old_data(400).unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        matches!(err, PurgeError::Deferred(ref msg) if msg.contains("nothing was deleted")),
        "expected Deferred when write lock held past budget, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "BEGIN IMMEDIATE busy wait must defer well within wide limit, took {elapsed:?}"
    );

    peer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(count_rows(store.connection(), "earnings"), 2);
}

/// Recovery after refusal commits and clears `retention_warning()`.
#[test]
fn recovery_after_refusal_clears_warning() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('expired', 'old', '', '2020-01-01 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    store.set_purge_after_delete_hook(Some(Box::new(|_conn, deleted_ids, _deadline| {
        deleted_ids.push(888_888);
        Ok(())
    })));
    assert!(matches!(
        store.purge_old_data(400),
        Err(PurgeError::Refused(_))
    ));
    assert!(!store.retention_warning().is_empty());

    // Clear hook and run normal purge -> commits and clears warning.
    store.set_purge_after_delete_hook(None);
    let deleted = store.purge_old_data(400).unwrap();
    assert_eq!(deleted, 2); // 1 expired earnings + 1 old runtime_event
    assert_eq!(store.retention_warning(), "");
    assert_eq!(count_rows(store.connection(), "earnings"), 1);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 0);
}

/// `runtime_events` older than `-retention_days` are pruned in the same tx,
/// while events within the window are preserved.
#[test]
fn runtime_events_pruned_in_same_tx() {
    let (_dir, mut store) = open_accounts_store();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('svc', 'health_up', '', datetime('now', '-400 days', '-2 minutes'))",
                [],
            )?;
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('svc', 'health_up', '', datetime('now', '-400 days', '+2 minutes'))",
                [],
            )?;
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('svc', 'health_down', '', datetime('now'))",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let deleted = store.purge_old_data(400).unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 2);
}

/// WAL readers on another connection succeed immediately while a purge holds
/// `BEGIN IMMEDIATE`.
#[test]
fn purge_does_not_block_wal_readers() {
    let (dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "active", "acct-1", 5.0, "2099-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-2", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-2", 2.0, "2020-02-01T00:00:00Z");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    store.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
        entered_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        Ok(())
    })));

    let db_path = dir.path().join(DATABASE_NAME);
    let handle = thread::spawn(move || store.purge_old_data(400));

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let reader = Connection::open(&db_path).unwrap();
    let count: i64 = reader
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 3, "WAL reader sees pre-commit snapshot immediately");

    release_tx.send(()).unwrap();
    let deleted = handle.join().unwrap().unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(PURGE_BUDGET, Duration::from_secs(20));
}

/// Retention never touches any table other than `earnings` and `runtime_events`.
#[test]
fn purge_never_touches_non_retention_tables() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");

    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings_accounts(platform, lookup, account_id) VALUES('expired', X'0102', 'acct-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings_currency_cutoffs(platform, after_id) VALUES('expired', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings_imports(target, client, through_id) VALUES('srv', 'cli', 42)",
                [],
            )?;
            tx.execute(
                "INSERT INTO credentials(slug, value, updated_at) VALUES('expired', 'opaque-blob', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                 VALUES('expired', 'cid-1', 'n', 'img:1', 'running', 'docker', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO payouts(platform, amount, currency, paid_on, created_at) \
                 VALUES('expired', 10.0, 'USD', '2020-01-01', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO fleet_devices(name, kind, status, last_seen, created_at, updated_at) \
                 VALUES('node-a', 'worker', 'offline', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO service_details(slug, detail, updated_at) VALUES('expired', '{}', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO removed_services(slug, removed_at) VALUES('old-svc', '2020-01-01 00:00:00')",
                [],
            )?;
            tx.execute(
                "INSERT INTO obligation_state(slug, rule, updated_at) VALUES('expired', 'r1', '2020-01-01 00:00:00')",
                [],
            )?;
            tx.execute(
                "INSERT INTO obligation_anchors(slug, rule, account_id, updated_at) VALUES('expired', 'r1', 'acct-1', '2020-01-01 00:00:00')",
                [],
            )?;
            tx.execute(
                "INSERT INTO proxies(value, state, created_at, updated_at) VALUES('opaque', '{}', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO routes(slug, proxy_id, created_at) VALUES('expired', 1, '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up) \
                 VALUES('expired', 'dev-1', 1, 100, 200, 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO custom_services(slug, value, deleted, created_at, updated_at) \
                 VALUES('custom-one', '{}', 0, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let deleted = store.purge_old_data(30).unwrap();
    assert_eq!(deleted, 1, "only the older expired earnings row is deleted");

    for table in [
        "earnings_accounts",
        "earnings_currency_cutoffs",
        "earnings_imports",
        "credentials",
        "deployments",
        "payouts",
        "fleet_devices",
        "service_details",
        "obligation_state",
        "obligation_anchors",
        "proxies",
        "routes",
        "pending_device_links",
        "custom_services",
    ] {
        assert_eq!(
            count_rows(store.connection(), table),
            1,
            "retention must never delete from {table}"
        );
    }
    let removed_old: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM removed_services WHERE slug = 'old-svc'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        removed_old, 1,
        "retention must never delete removed_services"
    );
}

#[test]
fn unreadable_cutoff_keeps_all_fresh_rows() {
    for days in [741_000, 999_999, 2_470_000, i32::MAX] {
        let (_dir, mut store) = open_accounts_store();
        for offset in ["-3 hours", "-2 hours", "-1 hours", "-0 hours"] {
            let ts: String = store
                .connection()
                .query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                    [offset],
                    |r| r.get(0),
                )
                .unwrap();
            insert_earning(&mut store, "live", "acct-1", 1.0, &ts);
        }
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO runtime_events(slug, event, detail, created_at) \
                     VALUES('live', 'health_up', '', datetime('now', '-1 hours'))",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO runtime_events(slug, event, detail, created_at) \
                     VALUES('live', 'health_up', '', datetime('now'))",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let deleted = store.purge_old_data(days).unwrap();
        assert_eq!(deleted, 0, "days={days} must not delete any rows");
        assert_eq!(
            count_rows(store.connection(), "earnings"),
            4,
            "days={days} must keep all 4 fresh earnings rows"
        );
        assert_eq!(
            count_rows(store.connection(), "runtime_events"),
            2,
            "days={days} must keep all fresh runtime_events rows"
        );
    }
}

#[test]
fn budget_interrupts_long_running_delete_promptly() {
    let (_dir, mut store) = open_accounts_store();
    store
        .write(|tx| {
            tx.execute(
                "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i < 2000000) \
                 INSERT INTO runtime_events(slug, event, detail, created_at) \
                 SELECT 'old', 'health_up', '', '2020-01-01 00:00:00' FROM c",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    store.set_purge_budget(Some(Duration::from_millis(100)));
    let started = std::time::Instant::now();
    let err = store.purge_old_data(400).unwrap_err();
    let elapsed = started.elapsed();

    assert!(
        matches!(err, PurgeError::Deferred(_)),
        "expected Deferred, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "expected SQLite interrupt well below unlimited run (~4s+), took {elapsed:?}"
    );
    assert_eq!(
        count_rows(store.connection(), "runtime_events"),
        2_000_000,
        "interrupted purge must roll back all rows"
    );
}

#[test]
fn refuses_purge_without_accounts_column() {
    let dir = TempDir::new().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, created_at) \
                 VALUES('expired', 1.0, 'USD', '2020-01-01T00:00:00Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, created_at) \
                 VALUES('expired', 2.0, 'USD', '2020-02-01T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let err = store.purge_old_data(400).unwrap_err();
    assert!(
        matches!(err, PurgeError::Refused(_)),
        "expected Refused without account_id column, got {err:?}"
    );
    assert!(!store.retention_warning().is_empty());
    assert_eq!(count_rows(store.connection(), "earnings"), 2);
}

#[test]
fn baseline_handle_after_peer_accounts_upgrade_keeps_per_account_latest() {
    let dir = TempDir::new().unwrap();
    let mut baseline = Store::open(dir.path()).unwrap();
    let mut upgraded = Store::open_with_accounts(dir.path()).unwrap();
    for acct in ["acct-1", "acct-2", "acct-3"] {
        insert_earning(&mut upgraded, "expired", acct, 1.0, "2020-01-01T00:00:00Z");
    }

    let deleted = baseline.purge_old_data(400).unwrap();
    assert_eq!(deleted, 0);
    assert_eq!(count_rows(upgraded.connection(), "earnings"), 3);
}

#[test]
fn unreadable_created_at_counts_as_active() {
    for bad_ts in [
        "",
        "then",
        "2026-12-23T10:00:00+0200",
        "2026-12-23T10:00:00,5Z",
        "1766480000",
    ] {
        let (_dir, mut store) = open_accounts_store();
        for _ in 0..3 {
            insert_earning(&mut store, "odd", "acct-1", 1.0, bad_ts);
        }
        let deleted = store.purge_old_data(400).unwrap();
        assert_eq!(
            deleted, 0,
            "unreadable created_at={bad_ts:?} must count as active"
        );
        assert_eq!(
            count_rows(store.connection(), "earnings"),
            3,
            "unreadable created_at={bad_ts:?} must keep all 3 rows"
        );
    }
}

#[test]
fn store_write_waits_for_shared_purge_gate_in_order() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let order_purge = std::sync::Arc::clone(&order);
    store.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
        let _ = entered_tx.send(());
        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        order_purge.lock().unwrap().push("purge-release");
        Ok(())
    })));
    // Hold longer than SQLite's 250ms busy_timeout + 100ms write retry budget so
    // an ungated writer fails with SQLITE_BUSY before the purge is released.
    store.set_write_retry_budget(Some(Duration::from_millis(100)));

    let handle = store.purge_handle();
    let purge_thread = thread::spawn(move || handle.purge_old_data(400));

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");

    let writer_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer_done_bg = std::sync::Arc::clone(&writer_done);
    let order_writer = std::sync::Arc::clone(&order);
    let writer_thread = thread::spawn(move || {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO runtime_events(slug, event, detail, created_at) \
                     VALUES('after-purge', 'ok', '', datetime('now'))",
                    [],
                )?;
                Ok(())
            })
            .expect("write must wait on shared purge gate and succeed after purge finishes");
        order_writer.lock().unwrap().push("writer-done");
        writer_done_bg.store(true, std::sync::atomic::Ordering::SeqCst);
        store
    });

    thread::sleep(Duration::from_millis(450));
    assert!(
        !writer_done.load(std::sync::atomic::Ordering::SeqCst),
        "writer must still be waiting while purge holds the gate"
    );
    release_tx.send(()).unwrap();

    assert_eq!(purge_thread.join().unwrap().unwrap(), 1);
    let store = writer_thread.join().unwrap();
    assert_eq!(*order.lock().unwrap(), vec!["purge-release", "writer-done"]);
    assert_eq!(count_rows(store.connection(), "earnings"), 1);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
}

#[test]
fn store_write_restarts_retry_budget_after_purge_gate_wait() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");

    let (purge_active_tx, purge_active_rx) = mpsc::channel();
    store.set_purge_on_active_hook(Some(Box::new(move || {
        let _ = purge_active_tx.send(());
    })));
    let (entered_purge_tx, entered_purge_rx) = mpsc::channel();
    let (release_purge_tx, release_purge_rx) = mpsc::channel();
    store.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
        let _ = entered_purge_tx.send(());
        release_purge_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        Ok(())
    })));
    store.set_write_retry_budget(Some(Duration::from_millis(120)));

    let handle = store.purge_handle();
    let (in_attempt1_tx, in_attempt1_rx) = mpsc::channel();
    let (release_attempt1_tx, release_attempt1_rx) = mpsc::channel();
    let purge_finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let purge_finished_writer = std::sync::Arc::clone(&purge_finished);

    let writer_thread = thread::spawn(move || {
        let mut attempt = 0u32;
        let mut injected_post_purge_busy = false;
        let res = store.write(|tx| {
            attempt += 1;
            if attempt == 1 {
                // Inside the retry loop with `deadline = now + 120ms`. Hold the
                // SQLite write lock until the purge signals `purge_active`,
                // then return SQLITE_BUSY so `store.write` waits on `purge_gate`.
                let _ = in_attempt1_tx.send(());
                release_attempt1_rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                return Err(cashpilot_store_desktop::Error::Sqlite(
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                        None,
                    ),
                ));
            }
            if purge_finished_writer.load(std::sync::atomic::Ordering::SeqCst)
                && !injected_post_purge_busy
            {
                injected_post_purge_busy = true;
                return Err(cashpilot_store_desktop::Error::Sqlite(
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                        None,
                    ),
                ));
            }
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('after-restart', 'ok', '', datetime('now'))",
                [],
            )?;
            Ok(())
        });
        (store, res, injected_post_purge_busy)
    });

    in_attempt1_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer entered attempt 1");
    let purge_thread = thread::spawn(move || handle.purge_old_data(400));
    purge_active_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge became active");
    release_attempt1_tx.send(()).unwrap();

    entered_purge_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("purge reached hook");
    // Hold past the writer's original 120ms retry budget.
    thread::sleep(Duration::from_millis(250));
    purge_finished.store(true, std::sync::atomic::Ordering::SeqCst);
    release_purge_tx.send(()).unwrap();

    assert_eq!(purge_thread.join().unwrap().unwrap(), 1);
    let (store, write_res, injected_post_purge_busy) = writer_thread.join().unwrap();
    assert!(
        injected_post_purge_busy,
        "test must exercise one busy retry after purge wait"
    );
    write_res.expect("write must restart its retry budget after waiting on the purge gate");
    assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
}

#[test]
fn deferred_when_deadline_expires_after_events_delete_before_commit() {
    let (_dir, mut store) = open_accounts_store();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-02-01T00:00:00Z");
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) \
                 VALUES('expired', 'old', '', '2020-01-01 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    store.set_purge_budget(Some(Duration::from_millis(200)));
    store.set_purge_after_events_delete_hook(Some(Box::new(|| {
        thread::sleep(Duration::from_millis(350));
    })));

    let err = store.purge_old_data(400).unwrap_err();
    assert!(
        matches!(err, PurgeError::Deferred(ref msg) if msg.contains("nothing was deleted")),
        "deadline expiry after runtime_events DELETE must defer before COMMIT, got {err:?}"
    );
    assert_eq!(count_rows(store.connection(), "earnings"), 2);
    assert_eq!(count_rows(store.connection(), "runtime_events"), 1);
}

fn store_with_an_expired_row(dir: &std::path::Path) -> Store {
    let mut store = Store::open_with_accounts(dir).unwrap();
    insert_earning(&mut store, "expired", "acct-1", 1.0, "2020-01-01T00:00:00Z");
    insert_earning(&mut store, "expired", "acct-1", 2.0, "2020-01-02T00:00:00Z");
    store
}

/// A handle never outlives its store, however the store ends and whatever is at its path
/// afterwards. The handle of the next store on that path works.
#[test]
fn a_handle_deletes_nothing_once_its_store_is_gone() {
    type End = fn(Store, &std::path::Path) -> Store;
    let ends: [(&str, End); 4] = [
        ("closed", |store, dir| {
            store.close().unwrap();
            Store::open_with_accounts(dir).unwrap()
        }),
        ("dropped", |store, dir| {
            drop(store);
            Store::open_with_accounts(dir).unwrap()
        }),
        ("closed beside a second store", |store, dir| {
            let second = Store::open_with_accounts(dir).unwrap();
            store.close().unwrap();
            second
        }),
        ("replaced by a restored file", |store, dir| {
            store.close().unwrap();
            let backup = TempDir::new().unwrap();
            store_with_an_expired_row(backup.path()).close().unwrap();
            std::fs::copy(backup.path().join(DATABASE_NAME), dir.join(DATABASE_NAME)).unwrap();
            Store::open_with_accounts(dir).unwrap()
        }),
    ];
    for (how, end) in ends {
        let dir = TempDir::new().unwrap();
        let store = store_with_an_expired_row(dir.path());
        let old = store.purge_handle();
        let next = end(store, dir.path());

        let result = old.purge_old_data(400);
        assert!(
            matches!(result, Err(PurgeError::Closed)),
            "{how}: {result:?}"
        );
        assert_eq!(count_rows(next.connection(), "earnings"), 2, "{how}");
        assert_eq!(next.purge_handle().purge_old_data(400).unwrap(), 1, "{how}");
    }
}

/// A purge that still waits for a writer ends when the store does, not after its budget.
#[test]
fn closing_the_store_ends_a_waiting_purge() {
    let dir = TempDir::new().unwrap();
    let store = store_with_an_expired_row(dir.path());
    let permit = store.write_gate().acquire();
    let handle = store.purge_handle();
    let (done, result) = mpsc::channel();
    let purge = thread::spawn(move || done.send(handle.purge_old_data(400)).unwrap());
    assert!(
        result.recv_timeout(Duration::from_millis(200)).is_err(),
        "the purge did not wait for the writer"
    );
    store.close().unwrap();
    let result = result
        .recv_timeout(PURGE_BUDGET / 2)
        .expect("the purge still waits for the writer of a closed store");
    assert!(matches!(result, Err(PurgeError::Closed)), "{result:?}");
    drop(permit);
    purge.join().unwrap();
}

/// A store that ends while its purge runs waits for it, so nothing is deleted at its path
/// afterwards.
#[test]
fn a_store_ends_after_its_running_purge() {
    type End = fn(Store);
    let ends: [(&str, End); 2] = [("close", |store| store.close().unwrap()), ("drop", drop)];
    for (how, end) in ends {
        let dir = TempDir::new().unwrap();
        let mut store = store_with_an_expired_row(dir.path());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        store.set_purge_after_delete_hook(Some(Box::new(move |_conn, _ids, _deadline| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            Ok(())
        })));
        let handle = store.purge_handle();
        let purge = thread::spawn(move || handle.purge_old_data(400));
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

        let (ended_tx, ended_rx) = mpsc::channel();
        let ending = thread::spawn(move || {
            end(store);
            ended_tx.send(()).unwrap();
        });
        assert!(
            ended_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "{how}: the store ended while its purge was still deleting"
        );
        release_tx.send(()).unwrap();
        assert_eq!(purge.join().unwrap().unwrap(), 1, "{how}");
        ended_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        ending.join().unwrap();
    }
}
