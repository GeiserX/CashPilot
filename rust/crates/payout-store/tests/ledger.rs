//! Synthetic replays of CashPilot c3c833f4 and CashPilot-Desktop 26eaf87a.
//! Each test starts with the corresponding Rust migration, without app startup.

use cashpilot_payout_store::{
    Error, Record, Recorded, desktop,
    server::{self, Account},
};
use cashpilot_payouts::{
    Cashout, Probable, Rates, detect,
    manual::{BalanceCurrency, Entry, Manual, NaiveDate, Origin},
    server_totals,
};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use tempfile::{TempDir, tempdir};

fn server_db() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (dir, Connection::open(path).unwrap())
}

fn at(stamp: &str) -> DateTime<Utc> {
    stamp.parse().unwrap()
}

fn day(date: &str) -> NaiveDate {
    date.parse().unwrap()
}

fn manual(origin: Origin, date: &str, today: NaiveDate) -> Entry {
    Manual {
        amount: 40.0,
        currency: "myst",
        method: " wallet ",
        date,
    }
    .prepare(
        origin,
        Some(Cashout::default()),
        BalanceCurrency::Missing,
        today,
        Rates {
            usd_per_token: &[("MYST", 0.25)],
            ..Rates::default()
        },
    )
    .unwrap()
}

fn drop_of_ten() -> Probable {
    detect(Some(11.0), 1.0, None, "MYST", Some(10.0), Rates::default()).unwrap()
}

fn ids(rows: &[Record]) -> Vec<i64> {
    rows.iter().map(|row| row.id).collect()
}

// tests/test_payouts.py, probable round trip, duplicate, answering twice,
// rejection, confirmed-only filtering and the recorded-rate totals cases.
// tests/test_lifetime_earned.py, test_removing_never_touches_an_unanswered_question
// and test_a_cash_out_cannot_be_recorded_while_a_detected_one_waits.
#[test]
fn pending_question_blocks_only_its_platform_until_answered() {
    let (dir, mut db) = server_db();
    let other = Connection::open(dir.path().join("server.db")).unwrap();
    let now = at("2026-03-29T23:59:58.125Z");
    let drop = drop_of_ten();
    let id = server::record_probable(&db, "mine", &drop, "MYST", Some(0.25), None, now)
        .unwrap()
        .unwrap();
    assert_eq!(
        server::record_probable(&other, "mine", &drop, "USD", Some(1.0), None, now).unwrap(),
        None
    );
    let pending = server::list(&other, "mine", false).unwrap();
    assert_eq!(ids(&pending), [id]);
    assert_eq!(pending[0].method, "");
    assert_eq!(
        pending[0].recorded,
        Recorded::Server {
            detected_at: "2026-03-29 23:59:58".into(),
            confirmed: false,
            confirmed_at: None,
        }
    );
    assert!(server::list(&db, "", true).unwrap().is_empty());
    assert_eq!(
        server_totals(None, Some(&[pending[0].as_payout()])).paid_out,
        Some(0.0)
    );
    assert!(!server::delete_confirmed(&db, id).unwrap());

    let entry = manual(Origin::Server, "", now.date_naive());
    assert!(
        matches!(server::add_manual(&mut db, "mine", &entry, now), Err(Error::Pending(p)) if p == id)
    );
    assert!(db.is_autocommit());
    let manual_id = server::add_manual(&mut db, "other", &entry, now).unwrap();
    assert_eq!(ids(&server::list(&other, "", true).unwrap()), [manual_id]);

    let later = at("2026-03-30T00:01:00Z");
    assert!(server::confirm(&other, id, "card", later).unwrap());
    assert!(!server::confirm(&db, id, "second", later).unwrap());
    assert!(!server::reject(&db, id).unwrap());
    assert!(!server::withdraw_recovered(&mut db, "mine", 10.0, 24, None, None, later).unwrap());
    let confirmed = server::list(&db, "mine", true).unwrap();
    assert_eq!(confirmed.len(), 1);
    let row = &confirmed[0];
    assert_eq!(row.method, "card");
    assert_eq!(row.paid_on, day("2026-03-29"));
    assert_eq!(
        row.recorded,
        Recorded::Server {
            detected_at: "2026-03-29 23:59:58".into(),
            confirmed: true,
            confirmed_at: Some("2026-03-30 00:01:00".into()),
        }
    );
    assert_eq!(
        server_totals(None, Some(&[row.as_payout()])).paid_out,
        Some(2.5)
    );

    let next = server::record_probable(&db, "mine", &drop, "MYST", None, None, later)
        .unwrap()
        .unwrap();
    assert_eq!(
        ids(&server::list(&other, "mine", false).unwrap()),
        [next, id]
    );
    assert!(server::reject(&other, next).unwrap());
    assert!(!server::reject(&db, next).unwrap());
    assert!(!server::confirm(&db, next, "card", later).unwrap());
    assert_eq!(ids(&server::list(&db, "mine", false).unwrap()), [id]);
    assert!(server::delete_confirmed(&db, id).unwrap());
    assert!(!server::delete_confirmed(&db, id).unwrap());
    assert!(server::delete_confirmed(&db, manual_id).unwrap());
    assert!(server::list(&db, "", false).unwrap().is_empty());
    assert!(server::add_manual(&mut db, "mine", &entry, later).is_ok());
}

// app/database.py::add_manual_payout and tests/test_lifetime_earned.py,
// test_a_backdated_token_cash_out_is_not_priced_at_todays_rate.
// tests/test_income_export.py, test_only_confirmed_payouts_with_recorded_dates_and_rates.
#[test]
fn server_preserves_selected_day_and_uses_insertion_time_only_when_omitted() {
    let (dir, mut db) = server_db();
    let now = at("2026-03-29T00:17:04.987Z");
    let today = now.date_naive();
    let mut insert = |date| {
        server::add_manual(&mut db, "mine", &manual(Origin::Server, date, today), now).unwrap()
    };
    let omitted = insert("");
    let selected = insert("2026-03-29");
    let old = insert("2024-02-29");
    let tied = insert("2024-02-29");
    server::record_probable(&db, "mine", &drop_of_ten(), "MYST", None, None, now)
        .unwrap()
        .unwrap();
    drop(db);
    let db = Connection::open(dir.path().join("server.db")).unwrap();
    let all = server::confirmed_in_range(&db, day("2024-02-29"), today).unwrap();
    assert_eq!(ids(&all), [old, tied, omitted, selected]);
    assert_eq!(all[0].fx_rate_usd, None);
    assert_eq!(all[0].method, "wallet");
    assert_eq!(all[0].currency, "MYST");
    assert_eq!(all[0].paid_on, day("2024-02-29"));
    assert_eq!(all[2].fx_rate_usd, Some(0.25));
    for (row, detected) in all.iter().zip([
        "2024-02-29 12:00:00",
        "2024-02-29 12:00:00",
        "2026-03-29 00:17:04",
        "2026-03-29 12:00:00",
    ]) {
        assert_eq!(
            row.recorded,
            Recorded::Server {
                detected_at: detected.into(),
                confirmed: true,
                confirmed_at: Some("2026-03-29 00:17:04".into()),
            }
        );
    }
    assert_eq!(
        ids(&server::confirmed_in_range(&db, today, today).unwrap()),
        [omitted, selected]
    );
    db.execute(
        "UPDATE payouts SET detected_at = '2026-03-29T00:02:00+14:00' WHERE id = ?1",
        [old],
    )
    .unwrap();
    let window = server::confirmed_in_range(&db, today, today).unwrap();
    assert_eq!(ids(&window), [omitted, selected, old]);
    assert_eq!(window[2].paid_on, today);
}

// tests/test_database.py, test_repocket_account_observation_cannot_survive_switching_back
// and test_repocket_recovery_does_not_remove_a_previous_account_payout.
#[test]
fn account_value_and_revision_guard_detection_and_recovery() {
    let (_dir, mut db) = server_db();
    let now = at("2026-12-03T15:00:00.456789Z");
    db.execute("INSERT INTO config (key, value, updated_at) VALUES ('scope', 'A', '2026-12-03 15:00:00.300')", []).unwrap();
    let account = Account {
        key: "scope",
        value: "A",
        updated_at: Some("2026-12-03 15:00:00.300"),
    };
    let stale = Account {
        updated_at: Some("2026-12-03 15:00:00.100"),
        ..account
    };
    for wrong in [
        stale,
        Account {
            value: "B",
            ..account
        },
        Account {
            updated_at: None,
            ..account
        },
    ] {
        assert_eq!(
            server::record_probable(&db, "one", &drop_of_ten(), "MYST", None, Some(wrong), now)
                .unwrap(),
            None
        );
    }
    let id = server::record_probable(&db, "one", &drop_of_ten(), "MYST", None, Some(account), now)
        .unwrap()
        .unwrap();
    assert_eq!(
        server::list(&db, "one", false).unwrap()[0].recorded,
        Recorded::Server {
            detected_at: "2026-12-03 15:00:00.456".into(),
            confirmed: false,
            confirmed_at: None,
        }
    );
    assert!(!server::withdraw_recovered(&mut db, "one", 10.0, 24, None, Some(stale), now).unwrap());
    db.execute(
        "UPDATE config SET updated_at = '2026-12-03 15:00:00.456' WHERE key = 'scope'",
        [],
    )
    .unwrap();
    let new = Account {
        updated_at: Some("2026-12-03 15:00:00.456"),
        ..account
    };
    assert!(!server::withdraw_recovered(&mut db, "one", 10.0, 24, None, Some(new), now).unwrap());
    assert!(server::reject(&db, id).unwrap());
    db.execute(
        "UPDATE config SET updated_at = NULL WHERE key = 'scope'",
        [],
    )
    .unwrap();
    let legacy = Account {
        updated_at: None,
        ..account
    };
    assert!(
        server::record_probable(&db, "one", &drop_of_ten(), "MYST", None, Some(legacy), now)
            .unwrap()
            .is_some()
    );
    assert!(server::withdraw_recovered(&mut db, "one", 10.0, 24, None, Some(legacy), now).unwrap());
}

// tests/test_payout_transient_drop.py, test_the_alert_goes_with_the_question,
// test_an_old_question_is_not_withdrawn and test_supportxmr_recovers_an_exact_minimum_drop.
#[test]
fn recovery_removes_only_matching_pending_and_alert_or_neither() {
    let (_dir, mut db) = server_db();
    let now = at("2026-12-01T12:00:00Z");
    let edge = at("2026-12-02T12:00:00Z");
    let late = at("2026-12-02T12:00:01Z");
    let probable = detect(
        Some(0.011),
        0.001,
        None,
        "XMR",
        Some(0.01),
        Rates::default(),
    )
    .unwrap();
    let id = server::record_probable(&db, "pool", &probable, "XMR", None, None, now)
        .unwrap()
        .unwrap();
    db.execute_batch(
        "INSERT INTO alerts(kind, subject) VALUES
        ('payout','pool'), ('payout','other'), ('collector','pool');
        CREATE TRIGGER stop_alert BEFORE DELETE ON alerts BEGIN SELECT RAISE(ABORT, 'stop'); END;",
    )
    .unwrap();
    for (amount, unit, time) in [
        (0.009999999999, "XMR", edge),
        (1.0, "USD", edge),
        (0.01, "XMR", late),
    ] {
        assert!(
            !server::withdraw_recovered(&mut db, "pool", amount, 24, Some(unit), None, time)
                .unwrap()
        );
    }
    assert!(
        server::withdraw_recovered(&mut db, "pool", 0.01, 24, Some("xmr"), None, edge).is_err()
    );
    assert_eq!(ids(&server::list(&db, "", false).unwrap()), [id]);
    db.execute_batch("DROP TRIGGER stop_alert").unwrap();
    assert!(
        server::withdraw_recovered(&mut db, "pool", 0.01, 24, Some("xmr"), None, edge).unwrap()
    );
    assert!(server::list(&db, "", false).unwrap().is_empty());
    let remaining: (i64, i64) = db
        .query_row(
            "SELECT count(*), sum(kind = 'payout' AND subject = 'pool') FROM alerts",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(remaining, (2, 0));
}

// internal/store/payouts_test.go::TestPayoutLedgerRoundTrip and
// internal/store/payouts.go::ListPayoutsInRange. The user-selected day can
// already be tomorrow in UTC+14 while the creation stamp is still yesterday.
#[test]
fn desktop_preserves_local_day_and_orders_same_day_by_id_after_reopen() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let now = at("2026-03-29T00:15:00.123400+14:00");
    let today = day("2026-03-29");
    let explicit = manual(Origin::Desktop, "2026-03-29", today);
    let current = desktop::add_manual(&mut store, "mine", &explicit, now).unwrap();
    let omitted = desktop::add_manual(
        &mut store,
        "other",
        &manual(Origin::Desktop, "", today),
        now,
    )
    .unwrap();
    let backdated = desktop::add_manual(
        &mut store,
        "mine",
        &manual(Origin::Desktop, "2024-02-29", today),
        at("2026-03-28T10:16:00Z"),
    )
    .unwrap();
    assert_eq!(current.paid_on, today);
    assert_eq!(omitted.paid_on, today);
    assert_eq!(
        current.recorded,
        Recorded::Desktop {
            created_at: "2026-03-28T10:15:00.1234Z".into()
        }
    );
    assert_eq!(
        backdated.recorded,
        Recorded::Desktop {
            created_at: "2026-03-28T10:16:00Z".into()
        }
    );
    assert_eq!(current.fx_rate_usd, Some(0.25));
    assert_eq!(backdated.fx_rate_usd, None);
    assert!(current.as_payout().confirmed);
    store.close().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(
        desktop::list(&store, "").unwrap(),
        [omitted.clone(), current.clone(), backdated.clone()]
    );
    assert_eq!(
        ids(&desktop::list(&store, "mine").unwrap()),
        [current.id, backdated.id]
    );
    assert_eq!(
        ids(&desktop::list_in_range(&store, Some(today), today).unwrap()),
        [current.id, omitted.id]
    );
    assert_eq!(
        ids(&desktop::list_in_range(&store, None, backdated.paid_on).unwrap()),
        [backdated.id]
    );
    assert!(desktop::delete(&mut store, current.id).unwrap());
    assert!(!desktop::delete(&mut store, current.id).unwrap());
    assert_eq!(desktop::list(&store, "mine").unwrap(), [backdated]);
}

// internal/store/store.go::validFxRate and payouts_test.go::TestPayoutLedgerUnreadableIsAnError.
#[test]
fn invalid_desktop_rates_are_null_and_broken_ledgers_are_unknown() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let now = at("2026-01-01T12:00:00Z");
    let mut entry = manual(Origin::Desktop, "", now.date_naive());
    for rate in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        entry.fx_rate_usd = Some(rate);
        assert_eq!(
            desktop::add_manual(&mut store, "one", &entry, now)
                .unwrap()
                .fx_rate_usd,
            None
        );
    }
    let rows = desktop::list(&store, "").unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row.fx_rate_usd.is_none()));
    store
        .connection()
        .execute(
            "UPDATE payouts SET paid_on = '2026-02-30' WHERE id = ?1",
            [rows[3].id],
        )
        .unwrap();
    assert!(matches!(desktop::list(&store, ""), Err(Error::InvalidDay)));
    store
        .connection()
        .execute_batch("DROP TABLE payouts")
        .unwrap();
    assert!(desktop::list(&store, "").is_err());
}

// Both pinned schemas lack account IDs. Never delete from a different or
// newly tagged ledger just because its numeric IDs happen to match.
#[test]
fn incompatible_ledgers_fail_before_mutation() {
    let (dir, db) = server_db();
    let mut store = Store::open(dir.path()).unwrap();
    let now = at("2026-01-01T12:00:00Z");
    let row = desktop::add_manual(
        &mut store,
        "one",
        &manual(Origin::Desktop, "", now.date_naive()),
        now,
    )
    .unwrap();
    assert!(matches!(
        server::delete_confirmed(store.connection(), row.id),
        Err(Error::UnsupportedSchema)
    ));
    assert_eq!(desktop::list(&store, "").unwrap(), [row]);
    let id = server::record_probable(&db, "one", &drop_of_ten(), "MYST", None, None, now)
        .unwrap()
        .unwrap();
    db.execute_batch("ALTER TABLE payouts ADD COLUMN account_id TEXT")
        .unwrap();
    assert!(matches!(
        server::reject(&db, id),
        Err(Error::UnsupportedSchema)
    ));
    assert!(matches!(
        server::list(&db, "", false),
        Err(Error::UnsupportedSchema)
    ));
    assert_eq!(
        db.query_row("SELECT id FROM payouts", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        id
    );
}

// app/database.py::add_manual_payout reserves the writer before checking the
// pending row. A concurrent writer could otherwise answer it during the check.
#[test]
fn manual_check_requires_writer_and_does_not_commit_another_transaction() {
    let (dir, mut db) = server_db();
    let other = Connection::open(dir.path().join("server.db")).unwrap();
    db.busy_timeout(std::time::Duration::ZERO).unwrap();
    let now = at("2026-01-01T12:00:00Z");
    let entry = manual(Origin::Server, "", now.date_naive());
    let pending = server::record_probable(&db, "one", &drop_of_ten(), "MYST", None, None, now)
        .unwrap()
        .unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(server::reject(&other, pending).unwrap());
    assert!(matches!(
        server::add_manual(&mut db, "one", &entry, now),
        Err(Error::Sqlite(e)) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
    ));
    other.execute_batch("ROLLBACK").unwrap();
    assert!(matches!(
        server::add_manual(&mut db, "one", &entry, now),
        Err(Error::Pending(id)) if id == pending
    ));
    assert_eq!(ids(&server::list(&db, "", false).unwrap()), [pending]);
}

#[test]
fn server_accepts_schema_22_and_v4_schema_23() {
    for version in [22, 23] {
        let (_dir, db) = server_db();
        db.pragma_update(None, "user_version", version).unwrap();
        assert!(server::list(&db, "", false).unwrap().is_empty());
    }
}
