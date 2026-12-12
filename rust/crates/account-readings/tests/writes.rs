use cashpilot_account_history::load;
use cashpilot_account_readings::{
    Error, WorkerReading, import_worker, write_balance, write_collector, write_collectors,
};
use cashpilot_account_schema::upgrade;
use cashpilot_collectors::{Output, State};
use cashpilot_earnings::{Reading, Scope, Selection, Stream};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, types::FromSql};
use tempfile::{TempDir, tempdir};

const DAY: i64 = 86_400;
const A: &str = "ace00000-0000-4000-8000-000000000001";
const B: &str = "ace00000-0000-4000-8000-000000000002";

fn database() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(path).unwrap();
    upgrade(&mut db).unwrap();
    (dir, db)
}

fn scalar<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn registered_stream(db: &Connection, platform: &str, id: &str) -> Stream {
    db.execute(
        "INSERT INTO collector_accounts VALUES(?1,?2,'synthetic')",
        [platform, id],
    )
    .unwrap();
    Stream::new(platform, "server", Some(id)).unwrap()
}

fn output(balance: f64, currency: &str, address: &str) -> Output {
    let mut sample = Output::reading(balance);
    sample.currency = Some(currency.into());
    sample.payout_address = Some(address.into());
    sample
}

fn row(id: Option<&str>, day: i64, balance: f64) -> WorkerReading<'_> {
    WorkerReading {
        platform: "grass",
        account_id: id,
        reading: Reading {
            day,
            balance,
            currency: "usd".into(),
            earned: None,
            fx_rate_usd: None,
        },
    }
}

#[test]
fn same_day_ids_sources_and_ordered_replays_keep_independent_keys() {
    let (dir, mut db) = database();
    let mut rows = [row(Some(A), 1, 10.0), row(Some(B), 1, 10.0)];
    for input in &mut rows {
        input.reading.fx_rate_usd = Some(1.0);
    }
    assert_eq!(import_worker(&mut db, "first", &rows, DAY).unwrap(), 2);
    let id: String = scalar(
        &db,
        "SELECT id FROM source_accounts ORDER BY account_id LIMIT 1",
    );
    assert_eq!(import_worker(&mut db, "first", &rows, DAY + 1).unwrap(), 2);
    import_worker(&mut db, "second", &rows[..1], DAY + 2).unwrap();
    let updates = [row(Some(A), 1, 8.0), row(Some(A), 1, 11.0)];
    assert_eq!(
        import_worker(&mut db, "first", &updates, DAY + 3).unwrap(),
        2
    );
    drop(db);

    let db = Connection::open(dir.path().join("synthetic.db")).unwrap();
    assert_eq!(
        scalar::<i64>(&db, "SELECT count(*) FROM source_accounts"),
        3
    );
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 3);
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM account_rules"), 0);
    assert_eq!(
        scalar::<String>(
            &db,
            "SELECT id FROM source_accounts WHERE source='first' ORDER BY account_id LIMIT 1"
        ),
        id
    );
    assert_eq!(
        scalar::<i64>(
            &db,
            "SELECT unixepoch(created_at) FROM earnings WHERE source='first' ORDER BY account_id DESC LIMIT 1"
        ),
        DAY
    );
    let ledger = load(&db).unwrap();
    assert_eq!(ledger.report("grass", 1).latest(Some("USD")), Some(31.0));
    for (source, local, expected) in [("first", A, 11.0), ("first", B, 10.0), ("second", A, 10.0)] {
        let stream = Stream::new("grass", source, Some(local)).unwrap();
        assert_eq!(ledger.group(&stream, 1), None);
        let close = ledger.raw(&stream).next().unwrap();
        assert_eq!((close.balance, close.fx_rate_usd), (expected, Some(1.0)));
    }
}

#[test]
fn single_samples_backfill_quotes_keep_lows_and_unbind_address_changes() {
    let (_dir, mut db) = database();
    let stream = Stream::new("pool", "server", Some(A)).unwrap();
    let mut sample = row(None, 0, 0.0).reading;
    sample.currency = " xmr ".into();
    for (now, balance, rate) in [
        (0, 0.0, None),
        (1, 0.0, Some(2.0)),
        (2, 5.0, None),
        (3, 5.0, Some(9.0)),
    ] {
        sample.balance = balance;
        sample.fx_rate_usd = rate;
        write_balance(&mut db, &stream, &sample, Some("first"), now).unwrap();
    }
    assert!(scalar::<bool>(
        &db,
        "SELECT daily_low=0 AND currency='XMR' AND fx_rate_usd=2
        AND unixepoch(created_at)=2 AND payout_address='first' FROM earnings"
    ));
    write_balance(&mut db, &stream, &sample, Some("second"), 4).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT payout_address='' AND unixepoch(created_at)=4 FROM earnings"
    ));
    sample.currency = "ETC".into();
    sample.fx_rate_usd = None;
    write_balance(&mut db, &stream, &sample, Some("first"), 5).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT currency='ETC' AND fx_rate_usd IS NULL FROM earnings"
    ));
    for balance in [1.0, 7.0] {
        sample.balance = balance;
        write_balance(&mut db, &stream, &sample, Some("first"), 6).unwrap();
    }
    assert!(scalar::<bool>(
        &db,
        "SELECT payout_address='' AND daily_low IS NULL AND balance=7 FROM earnings"
    ));
}

#[test]
fn imports_only_invalidate_evidence_on_update_and_preserve_existing_counter() {
    let (_dir, mut db) = database();
    let stream = Stream::new("grass", "peer", Some(A)).unwrap();
    let mut input = row(Some(A), 0, 8.0);
    input.reading.currency = "XMR".into();
    input.reading.fx_rate_usd = Some(3.0);
    write_balance(&mut db, &stream, &input.reading, Some("first"), 0).unwrap();
    db.execute("UPDATE earnings SET earned=30", []).unwrap();
    input.reading.fx_rate_usd = None;
    import_worker(&mut db, "peer", std::slice::from_ref(&input), 1).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT daily_low=8 AND payout_address='first' AND unixepoch(created_at)=0 FROM earnings"
    ));
    input.reading.balance = 9.0;
    import_worker(&mut db, "peer", std::slice::from_ref(&input), 2).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT daily_low IS NULL AND payout_address=''
        AND fx_rate_usd=3 AND earned=30 AND balance=9 FROM earnings"
    ));
    input.reading.currency = "BTC".into();
    let before = db.total_changes();
    assert!(matches!(
        import_worker(&mut db, "peer", &[row(Some(B), 0, 1.0), input], 3),
        Err(Error::UnsupportedSettlement)
    ));
    assert_eq!(db.total_changes(), before);
}

#[test]
fn late_legacy_imports_win_until_the_owner_links_the_server_settlement() {
    let (_dir, mut db) = database();
    db.execute_batch(
        "INSERT INTO earnings(platform,date,balance,earned) VALUES
        ('grass','1970-01-02',10,10), ('grass','1970-01-03',1,11), ('grass','1970-01-04',2,12);",
    )
    .unwrap();
    let late = [row(None, 3, 2.1), row(None, 2, 1.1), row(None, 1, 10.1)];
    import_worker(&mut db, "peer", &late, 5 * DAY).unwrap();
    assert!(scalar::<bool>(&db, "SELECT count(*)=3 FROM earnings WHERE source='peer' AND account_id=''
        AND daily_low IS NULL AND payout_address IS NULL AND earned IS NULL AND unixepoch(created_at)=432000"));
    let mut ledger = load(&db).unwrap();
    let peer = Stream::new("grass", "peer", None).unwrap();
    assert_eq!(
        ledger.raw(&peer).map(|r| r.day).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    // The peer rows have higher IDs, even though the batch arrived out of order.
    let unlinked = ledger.report("grass", 5);
    assert_eq!(unlinked.latest(None), Some(2.1));
    assert_eq!(unlinked.days[&2].balances["USD"], 1.1);
    let selection = Selection {
        streams: vec![Stream::new("grass", "server", None).unwrap(), peer],
        scope: Scope::History,
    };
    let preview = ledger.preview(1, 5 * DAY, &selection).unwrap();
    assert_eq!(ledger.report("grass", 5).latest(None), Some(2.1));
    ledger
        .confirm(&preview, 1, 5 * DAY, &selection, true)
        .unwrap();
    let report = ledger.report("grass", 5);
    assert_eq!(report.latest(None), Some(2.0));
    assert_eq!(report.previous["USD"], 1.0);
    assert_eq!(report.days[&2].accrued_native["USD"], 1.0);
}

#[test]
fn collector_rejects_rotated_ids_nodes_and_missing_readings() {
    let (_dir, mut db) = database();
    let stream = Stream::new("grass", "server", Some(A)).unwrap();
    let mut sample = Output::reading(2.0);
    sample.currency = Some("USD".into());
    assert!(matches!(
        write_collector(&mut db, &stream, &sample, 0, None),
        Err(Error::StaleStream)
    ));
    db.execute(
        "INSERT INTO collector_accounts VALUES('grass',?1,'synthetic')",
        [A],
    )
    .unwrap();
    assert!(matches!(
        write_collector(&mut db, &stream, &Output::unknown(), 0, None),
        Err(Error::NoReading(State::Unknown))
    ));
    sample.nodes = Some(Vec::new());
    assert!(matches!(
        write_collector(&mut db, &stream, &sample, 0, None),
        Err(Error::UnsupportedSettlement)
    ));
    sample.nodes = None;
    write_collector(&mut db, &stream, &sample, -1, None).unwrap();
    db.execute("DELETE FROM collector_accounts", []).unwrap();
    db.execute(
        "INSERT INTO collector_accounts VALUES('grass',?1,'synthetic')",
        [B],
    )
    .unwrap();
    assert!(matches!(
        write_collector(&mut db, &stream, &sample, 0, None),
        Err(Error::StaleStream)
    ));
    assert!(matches!(
        write_balance(&mut db, &stream, &row(None, 0, 5.0).reading, None, 0),
        Err(Error::StaleStream)
    ));
    assert!(scalar::<bool>(
        &db,
        "SELECT count(*)=1 AND min(date)='1969-12-31' FROM earnings"
    ));
    assert!(scalar::<bool>(&db, "SELECT retired=1 FROM source_accounts"));
}

#[test]
fn collector_batch_keeps_each_address_quote_and_low_in_input_order() {
    let (_dir, mut db) = database();
    let pool = registered_stream(&db, "pool", A);
    let grass = registered_stream(&db, "grass", B);
    let first = output(2.0, " xmr ", "first");
    let second = output(7.0, "usd", "second");
    let latest = output(5.0, "XMR", "first");
    let batch = [
        (&pool, &first, Some(3.0)),
        (&grass, &second, Some(9.0)),
        (&pool, &latest, None),
    ];
    assert_eq!(write_collectors(&mut db, batch, DAY).unwrap(), 3);
    assert_eq!(
        write_collectors(&mut db, batch[1..].iter().copied(), DAY + 1).unwrap(),
        2
    );
    assert!(scalar::<bool>(
        &db,
        "SELECT count(*)=2 FROM earnings WHERE source='server' AND date='1970-01-02'
         AND unixepoch(created_at)=86400 AND (
          (platform='pool' AND balance=5 AND currency='XMR' AND fx_rate_usd=3
           AND payout_address='first' AND daily_low=2) OR
          (platform='grass' AND balance=7 AND currency='USD' AND fx_rate_usd=1
           AND payout_address='second' AND daily_low=7))"
    ));
    let ledger = load(&db).unwrap();
    assert_eq!(ledger.raw(&pool).next().unwrap().balance, 5.0);
    assert_eq!(ledger.raw(&grass).next().unwrap().balance, 7.0);
}

#[test]
fn collector_batch_rejects_invalid_or_stale_tail_before_any_upsert() {
    let (_dir, mut db) = database();
    let grass = registered_stream(&db, "grass", A);
    let other = Stream::new("grass", "peer", Some(A)).unwrap();
    let stale = Stream::new("grass", "server", Some(B)).unwrap();
    let sample = output(1.0, "USD", "first");
    let before = db.total_changes();
    {
        let mut batch = |stream: &Stream, tail: &Output| {
            write_collectors(&mut db, [(&grass, &sample, None), (stream, tail, None)], 0)
        };
        assert!(matches!(batch(&other, &sample), Err(Error::InvalidSource)));
        assert!(matches!(batch(&stale, &sample), Err(Error::StaleStream)));
        assert!(matches!(
            batch(&grass, &Output::unknown()),
            Err(Error::NoReading(State::Unknown))
        ));
        let mut bad = sample.clone();
        bad.error = "synthetic failure".into();
        assert!(matches!(batch(&grass, &bad), Err(Error::InvalidReading)));
        bad.error.clear();
        bad.nodes = Some(Vec::new());
        assert!(matches!(
            batch(&grass, &bad),
            Err(Error::UnsupportedSettlement)
        ));
    }
    assert_eq!(db.total_changes(), before);
    assert!(db.is_autocommit());
}

#[test]
fn collector_batch_rejects_retired_stream_even_with_matching_registration() {
    let (_dir, mut db) = database();
    let grass = registered_stream(&db, "grass", A);
    let pool = registered_stream(&db, "pool", B);
    let sample = output(1.0, "USD", "first");
    write_collector(&mut db, &pool, &sample, 0, None).unwrap();
    db.execute(
        "UPDATE source_accounts SET retired=1 WHERE platform='pool'",
        [],
    )
    .unwrap();
    let before = db.total_changes();
    assert!(matches!(
        write_collectors(
            &mut db,
            [(&grass, &sample, None), (&pool, &sample, None)],
            DAY
        ),
        Err(Error::StaleStream)
    ));
    assert_eq!(db.total_changes(), before);
}

#[test]
fn collector_batch_rolls_back_closes_and_registrations_on_sql_failure() {
    let (_dir, mut db) = database();
    let grass = registered_stream(&db, "grass", A);
    let pool = registered_stream(&db, "pool", B);
    let sample = output(1.0, "USD", "first");
    let batch = [(&grass, &sample, None), (&pool, &sample, None)];
    db.execute_batch(
        "CREATE TRIGGER stop_collection BEFORE INSERT ON earnings
         WHEN NEW.platform='pool' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
    )
    .unwrap();
    assert!(matches!(
        write_collectors(&mut db, batch, 0),
        Err(Error::Sqlite(_))
    ));
    assert!(db.is_autocommit());
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 0);
    assert_eq!(
        scalar::<i64>(&db, "SELECT count(*) FROM source_accounts"),
        0
    );
    db.execute_batch("DROP TRIGGER stop_collection").unwrap();
    assert_eq!(write_collectors(&mut db, batch, 0).unwrap(), 2);
}

#[test]
fn invalid_or_unsupported_tail_is_rejected_before_any_insert() {
    let (_dir, mut db) = database();
    let good = row(Some(A), 0, 1.0);
    let before = db.total_changes();
    for source in ["", "  ", "server", " server "] {
        assert!(matches!(
            import_worker(&mut db, source, std::slice::from_ref(&good), 0),
            Err(Error::InvalidSource)
        ));
    }
    for id in [
        "",
        "ACE00000-0000-4000-8000-000000000001",
        "ace00000-0000-1000-8000-000000000001",
        "local-name",
    ] {
        assert!(matches!(
            import_worker(&mut db, "peer", &[good.clone(), row(Some(id), 0, 1.0)], 0),
            Err(Error::InvalidStream)
        ));
    }
    let mut counter = good.clone();
    counter.reading.earned = Some(4.0);
    for bad in [
        counter,
        WorkerReading {
            platform: "mysterium",
            ..good.clone()
        },
    ] {
        assert!(matches!(
            import_worker(&mut db, "peer", &[good.clone(), bad], 0),
            Err(Error::UnsupportedSettlement)
        ));
    }
    let mut bad_rate = good.clone();
    bad_rate.reading.fx_rate_usd = Some(f64::INFINITY);
    for bad in [
        bad_rate,
        row(None, 1, 1.0),
        row(None, i64::MIN, 1.0),
        row(None, 0, f64::NAN),
    ] {
        assert!(matches!(
            import_worker(&mut db, "peer", &[good.clone(), bad], 0),
            Err(Error::InvalidReading)
        ));
    }
    assert_eq!(db.total_changes(), before);
}

#[test]
fn sql_failure_rolls_back_updates_inserts_and_trigger_registrations_then_retries() {
    let (_dir, mut db) = database();
    import_worker(&mut db, "peer", &[row(Some(A), 0, 1.0)], DAY).unwrap();
    db.execute_batch(
        "CREATE TRIGGER stop_import BEFORE INSERT ON earnings
        WHEN NEW.balance=4 BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
    )
    .unwrap();
    let batch = [
        row(Some(A), 0, 2.0),
        row(Some(B), 0, 3.0),
        row(Some(B), 1, 4.0),
    ];
    assert!(matches!(
        import_worker(&mut db, "peer", &batch, DAY),
        Err(Error::Sqlite(_))
    ));
    assert!(db.is_autocommit());
    assert!(scalar::<bool>(
        &db,
        "SELECT count(*)=1 AND min(balance)=1 FROM earnings"
    ));
    assert_eq!(
        scalar::<i64>(&db, "SELECT count(*) FROM source_accounts"),
        1
    );
    db.execute_batch("DROP TRIGGER stop_import").unwrap();
    assert_eq!(import_worker(&mut db, "peer", &batch, DAY).unwrap(), 3);
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 3);
}

#[test]
fn empty_batch_takes_no_lock_and_nonempty_writes_require_v22() {
    let (_dir, mut db) = database();
    let stream = registered_stream(&db, "grass", A);
    let sample = output(1.0, "USD", "first");
    db.execute_batch("BEGIN").unwrap();
    assert_eq!(import_worker(&mut db, "peer", &[], 0).unwrap(), 0);
    assert_eq!(write_collectors(&mut db, [], 0).unwrap(), 0);
    assert!(!db.is_autocommit());
    db.execute_batch("ROLLBACK; PRAGMA user_version=21")
        .unwrap();
    let rows = [row(None, 0, 1.0)];
    assert!(matches!(
        write_collectors(&mut db, [(&stream, &sample, None)], 0),
        Err(Error::UnsupportedSchema)
    ));
    assert!(matches!(
        import_worker(&mut db, "peer", &rows, 0),
        Err(Error::UnsupportedSchema)
    ));
    db.execute_batch("PRAGMA user_version=22; DROP TRIGGER register_earning_account")
        .unwrap();
    assert!(matches!(
        import_worker(&mut db, "peer", &rows, 0),
        Err(Error::UnsupportedSchema)
    ));
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 0);
}

#[test]
fn late_tagged_closes_follow_existing_rules_without_changing_them() {
    let (_dir, mut db) = database();
    for source in ["first", "second"] {
        import_worker(&mut db, source, &[row(Some(A), 3, 12.0)], 3 * DAY).unwrap();
    }
    db.execute_batch(
        "INSERT INTO account_rules(stream,effective,canonical)
         SELECT id,'1970-01-03','together' FROM source_accounts;",
    )
    .unwrap();
    for source in ["first", "second"] {
        let backfill = [row(Some(A), 2, 11.0), row(Some(A), 1, 10.0)];
        import_worker(&mut db, source, &backfill, 5 * DAY).unwrap();
    }
    let ledger = load(&db).unwrap();
    assert_eq!(ledger.report("grass", 1).latest(None), Some(20.0));
    assert_eq!(ledger.report("grass", 2).latest(None), Some(11.0));
    assert_eq!(ledger.report("grass", 5).latest(None), Some(12.0));
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 6);
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM account_rules"), 2);
}

#[test]
fn a_missing_worker_quote_stays_null_until_backfill_even_for_usd() {
    let (_dir, mut db) = database();
    let mut rows = [row(Some(A), 1, 10.0)];
    import_worker(&mut db, "peer", &rows, DAY).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT fx_rate_usd IS NULL FROM earnings"
    ));
    let ledger = load(&db).unwrap();
    assert_eq!(
        ledger
            .report("grass", 1)
            .recorded_value("USD")
            .unwrap()
            .priced_usd,
        Some(10.0)
    );
    rows[0].reading.fx_rate_usd = Some(1.0);
    import_worker(&mut db, "peer", &rows, DAY + 1).unwrap();
    import_worker(&mut db, "peer", &rows, DAY + 2).unwrap();
    assert!(scalar::<bool>(
        &db,
        "SELECT fx_rate_usd=1 AND unixepoch(created_at)=86401 FROM earnings"
    ));
}
