use cashpilot_collectors::{Context, Input, Output, Response, State, parse};
use cashpilot_dashboard::{Dashboard, NativeRow, Status};
use cashpilot_earnings::{Ledger, Reading, Stream};
use cashpilot_readings::{
    DESKTOP_SOURCE, Error, PoolRow, load_desktop, load_pool, load_server, write_desktop,
    write_desktop_pool, write_server,
};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde_json::Value;
use tempfile::{TempDir, tempdir};

const DAY: i64 = 86_400;
const REPOCKET: &str = include_str!("../../../compat/collectors/fixtures/repocket.json");
const POOL: &str = include_str!("../../../compat/collectors/fixtures/2miners-etc.json");
const GRASS: &str = include_str!("../../../compat/collectors/fixtures/grass.json");

// Replay the JSON-only cases through the actual provider dispatch.
fn replay(fixture: &str, case: &str) -> Output {
    let data: Value = serde_json::from_str(fixture).unwrap();
    let case = data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == case)
        .unwrap();
    let responses = case["responses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| Response {
            method: r["method"].as_str().unwrap().into(),
            path_suffix: r["path_suffix"].as_str().unwrap().into(),
            status: r["status"].as_u64().unwrap().try_into().unwrap(),
            json: r["json"].clone(),
            text: None,
            final_path: None,
        })
        .collect();
    let input = Input::new(
        data["arguments"].clone(),
        data["now_unix"].as_i64(),
        Context::default(),
        responses,
    );
    parse(data["slug"].as_str().unwrap(), input).unwrap()
}

fn databases() -> (TempDir, Connection, Store) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let db = Connection::open(path).unwrap();
    let desktop = Store::open(dir.path()).unwrap();
    (dir, db, desktop)
}

fn stream(platform: &str, source: &str) -> Stream {
    Stream::new(platform, source, None).unwrap()
}

fn ledger(rows: Vec<(Stream, Reading)>) -> Ledger {
    let mut ledger = Ledger::default();
    for (stream, reading) in rows {
        assert_eq!(stream.account_id(), None);
        ledger.upsert(&stream, reading).unwrap();
    }
    ledger
}

#[test]
fn real_parser_to_both_stores_and_earnings_after_reopen() {
    let (dir, db, mut desktop) = databases();
    let local = stream("repocket", "server");
    let client = stream("repocket", DESKTOP_SOURCE);
    let points = replay(GRASS, "success");
    for (time, case) in [(DAY - 1, "zero"), (DAY, "desktop-success")] {
        let output = replay(REPOCKET, case);
        write_server(&db, &local, &output, time, Some(99.0)).unwrap();
        write_desktop(&mut desktop, &client, &output, time, None).unwrap();
    }
    write_server(&db, &stream("grass", "server"), &points, DAY, None).unwrap();
    write_desktop(
        &mut desktop,
        &stream("grass", DESKTOP_SOURCE),
        &points,
        DAY,
        Some(f64::INFINITY),
    )
    .unwrap();
    db.close().unwrap();
    desktop.close().unwrap();

    let db = Connection::open(dir.path().join("server.db")).unwrap();
    let desktop = Store::open(dir.path()).unwrap();
    let mut payloads = Vec::new();
    for (rows, key) in [
        (load_server(&db).unwrap(), local),
        (load_desktop(&desktop).unwrap(), client),
    ] {
        assert_eq!(rows.len(), 3);
        let ledger = ledger(rows);
        let history: Vec<_> = ledger
            .raw(&key)
            .map(|r| (r.day, r.balance, r.fx_rate_usd))
            .collect();
        assert_eq!(history, [(0, 0.0, Some(1.0)), (1, 6.25, Some(1.0))]);
        let report = ledger.report(key.platform(), 1);
        assert_eq!(report.latest(Some("USD")), Some(6.25));
        assert_eq!(report.total.accrued_usd, Some(6.25));
        let report = ledger.report("grass", 1);
        assert_eq!(report.latest(Some("GRASS")), Some(420.0));
        assert_eq!(report.latest(Some("USD")), None);
        assert!(report.total.unpriced);

        // Nothing reported by the collector establishes the service's
        // current run state or the current price of a point.
        let dashboard = Dashboard {
            summary: None,
            daily: vec![],
            services: ["repocket", "grass", "packetstream"]
                .into_iter()
                .flat_map(|slug| {
                    NativeRow::from_report(slug, Status::Unknown, &ledger.report(slug, 1))
                })
                .collect(),
        };
        let payload = serde_json::to_value(dashboard).unwrap();
        let rows = &payload["services"];
        assert_eq!(rows[0]["balance"], 6.25);
        assert_eq!(rows[0]["currency"], "USD");
        assert_eq!(rows[1]["balance"], 420.0);
        assert_eq!(rows[1]["currency"], "GRASS");
        assert_eq!(rows[2]["status"], "unknown");
        assert_eq!(rows[2].get("balance"), Some(&Value::Null));
        payloads.push(payload);
    }
    assert_eq!(payloads[0], payloads[1]);
}

fn amount(balance: f64, currency: &str) -> Output {
    Output {
        currency: Some(currency.into()),
        ..Output::reading(balance)
    }
}

#[test]
fn server_retries_keep_sources_rates_and_daily_evidence_separate() {
    let (_dir, db, _) = databases();
    let local = stream("sample", "server");
    let other = stream("sample", "peer");
    for (key, time, value, rate) in [
        (&local, 0, 4.0, None),
        (&other, 0, 50.0, Some(2.0)),
        (&local, 1, 4.0, Some(2.0)),
        (&local, 2, 5.0, None),
        (&local, 3, 5.0, Some(9.0)),
        (&local, DAY, 6.0, Some(3.0)),
        (&other, DAY, 51.0, Some(4.0)),
    ] {
        write_server(&db, key, &amount(value, "xmr"), time, rate).unwrap();
    }
    let row: (f64, i64) = db.query_row(
        "SELECT daily_low, unixepoch(created_at) FROM earnings WHERE source='server' ORDER BY date LIMIT 1",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!(row, (4.0, 2));
    let history = ledger(load_server(&db).unwrap());
    assert_eq!(history.raw(&local).count(), 2);
    assert_eq!(history.raw(&other).count(), 2);
    assert_eq!(history.raw(&local).next().unwrap().fx_rate_usd, Some(2.0));
    assert_eq!(history.report("sample", 1).total.accrued_usd, Some(7.0));

    write_server(&db, &local, &amount(6.0, "ETC"), DAY + 1, None).unwrap();
    write_server(&db, &local, &amount(0.0, "ETC"), DAY + 2, Some(-1.0)).unwrap();
    let history = ledger(load_server(&db).unwrap());
    let close = history.raw(&local).last().unwrap();
    assert_eq!(close.currency, "ETC");
    assert_eq!(close.fx_rate_usd, None);
    assert_eq!(close.balance, 0.0);
    let unknown: bool = db
        .query_row(
            "SELECT daily_low IS NULL AND payout_address = '' FROM earnings
         WHERE source='server' ORDER BY date DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(unknown);
}

#[test]
fn server_normalizes_collector_codes_before_comparing_the_stored_unit() {
    let (_dir, db, _) = databases();
    let local = stream("sample", "server");
    let observation = |balance, unit: &str| Output {
        payout_address: Some("sample-address".into()),
        ..amount(balance, unit)
    };
    let stored = || -> (String, Option<f64>, String) {
        db.query_row(
            "SELECT currency, fx_rate_usd, payout_address FROM earnings WHERE platform='sample'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    write_server(&db, &local, &observation(4.0, "xmr"), 0, Some(150.0)).unwrap();
    write_server(&db, &local, &observation(5.0, "XmR"), 1, None).unwrap();
    assert_eq!(
        stored(),
        ("XMR".into(), Some(150.0), "sample-address".into())
    );

    // A row written outside the collector path can contain a noncanonical
    // unit. The pinned Python upsert compares that stored text exactly.
    db.execute(
        "UPDATE earnings SET currency='xmr' WHERE platform='sample'",
        [],
    )
    .unwrap();
    write_server(&db, &local, &observation(5.0, "XMR"), 2, None).unwrap();
    assert_eq!(stored(), ("XMR".into(), None, String::new()));

    write_server(&db, &local, &observation(6.0, "XMR"), DAY, Some(150.0)).unwrap();
    write_server(&db, &local, &observation(6.0, "ETC"), DAY + 1, None).unwrap();
    let changed: bool = db
        .query_row(
            "SELECT fx_rate_usd IS NULL AND payout_address = '' FROM earnings WHERE currency='ETC'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(changed);
}

#[test]
fn desktop_last_success_is_chosen_by_id_without_removing_attempts() {
    let (_dir, _, mut desktop) = databases();
    let key = stream("sample", DESKTOP_SOURCE);
    write_desktop(&mut desktop, &key, &amount(7.0, "USD"), 30, None).unwrap();
    write_desktop(&mut desktop, &key, &amount(0.0, "XMR"), 10, Some(150.0)).unwrap();
    desktop
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, error, created_at)
                    VALUES ('sample', 0, 'USD', 'failed', '1970-01-01T00:00:31Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let rows = load_desktop(&desktop).unwrap();
    assert_eq!(rows.len(), 1);
    let history = ledger(rows);
    let close = history.raw(&key).next().unwrap();
    assert_eq!(close.fx_rate_usd, Some(150.0));
    assert_eq!(history.report("sample", 0).latest(Some("XMR")), Some(0.0));
    let count: i64 = desktop
        .connection()
        .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 3);
}

#[test]
fn unsupported_observations_never_create_balance_rows() {
    let (_dir, db, mut desktop) = databases();
    let key = stream("repocket", DESKTOP_SOURCE);
    let tagged = Stream::new(
        "repocket",
        DESKTOP_SOURCE,
        Some("00000000-0000-4000-8000-000000000001"),
    )
    .unwrap();
    let good = replay(REPOCKET, "desktop-success");
    assert!(matches!(
        write_server(&db, &tagged, &good, 0, None),
        Err(Error::UnsupportedAccount)
    ));
    assert!(matches!(
        write_desktop(&mut desktop, &tagged, &good, 0, None),
        Err(Error::UnsupportedAccount)
    ));
    let remote = stream("repocket", "peer");
    assert!(matches!(
        write_desktop(&mut desktop, &remote, &good, 0, None),
        Err(Error::UnsupportedSource)
    ));
    let pool = stream("2miners-etc", DESKTOP_SOURCE);
    assert!(matches!(
        write_desktop(&mut desktop, &pool, &replay(POOL, "success"), 0, None),
        Err(Error::UnsupportedPool)
    ));
    for (stream, output, state) in [
        (&key, replay(REPOCKET, "denied"), State::Error),
        (&pool, replay(POOL, "unseen-http"), State::Unknown),
    ] {
        for result in [
            write_server(&db, stream, &output, 0, None),
            write_desktop(&mut desktop, stream, &output, 0, None),
        ] {
            assert!(matches!(result, Err(Error::NoReading(actual)) if actual == state));
        }
    }
    for invalid in [
        Output::reading(1.0),
        amount(1.0, "  "),
        Output {
            balance: Some(f64::INFINITY),
            ..good.clone()
        },
    ] {
        assert!(matches!(
            write_server(&db, &key, &invalid, 0, None),
            Err(Error::InvalidReading)
        ));
        assert!(matches!(
            write_desktop(&mut desktop, &key, &invalid, 0, None),
            Err(Error::InvalidReading)
        ));
    }
    let nodes = Output {
        nodes: Some(vec![]),
        ..good
    };
    assert!(matches!(
        write_server(&db, &key, &nodes, 0, None),
        Err(Error::UnsupportedNodes)
    ));
    assert!(matches!(
        write_desktop(&mut desktop, &key, &nodes, 0, None),
        Err(Error::UnsupportedNodes)
    ));
    assert!(load_server(&db).unwrap().is_empty());
    assert!(load_desktop(&desktop).unwrap().is_empty());
}

#[test]
fn existing_counters_load_but_future_account_columns_fail_closed() {
    let (_dir, db, _) = databases();
    db.execute_batch(
        "INSERT INTO earnings(platform, date, balance, currency, earned) VALUES
         ('mysterium', '1969-12-31', 10, 'MYST', 20),
         ('mysterium', '1970-01-01', 1, 'MYST', 22);",
    )
    .unwrap();
    let history = ledger(load_server(&db).unwrap());
    assert_eq!(
        history.report("mysterium", 0).total.accrued_native["MYST"],
        2.0
    );
    db.execute_batch("ALTER TABLE earnings ADD COLUMN account_id TEXT")
        .unwrap();
    assert!(matches!(load_server(&db), Err(Error::UnsupportedSchema)));
    assert!(matches!(
        write_server(
            &db,
            &stream("sample", "server"),
            &amount(1.0, "USD"),
            0,
            None
        ),
        Err(Error::UnsupportedSchema)
    ));
}

#[test]
fn desktop_tagged_retries_keep_zero_and_ignore_failures_without_assigning_legacy() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    let id = Some("00000000-0000-4000-8000-000000000001");
    let tagged = Stream::new("sample", DESKTOP_SOURCE, id).unwrap();
    let legacy = stream("sample", DESKTOP_SOURCE);
    let output = amount(7.0, "USD");
    let mut attempt = |platform, source| {
        let key = Stream::new(platform, source, id).unwrap();
        write_desktop(&mut store, &key, &output, 0, None)
    };
    assert!(matches!(
        attempt("sample", "peer"),
        Err(Error::UnsupportedSource)
    ));
    assert!(matches!(
        attempt("supportxmr", DESKTOP_SOURCE),
        Err(Error::UnsupportedPool)
    ));
    assert!(matches!(
        attempt("mysterium", DESKTOP_SOURCE),
        Err(Error::UnsupportedNodes)
    ));
    assert!(matches!(
        write_desktop(&mut store, &tagged, &Output::unknown(), 0, None),
        Err(Error::NoReading(State::Unknown))
    ));
    assert!(matches!(
        write_desktop(&mut store, &tagged, &replay(REPOCKET, "denied"), 0, None),
        Err(Error::NoReading(State::Error))
    ));
    write_desktop(&mut store, &tagged, &output, 30, None).unwrap();
    write_desktop(&mut store, &legacy, &output, 20, None).unwrap();
    write_desktop(&mut store, &tagged, &amount(0.0, "xmr"), 10, Some(150.0)).unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform,balance,currency,error,created_at,account_id)
                 VALUES ('sample',9,'USD','failed','1970-01-01T00:00:31Z',?1)",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    let rows = load_desktop(&store).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, legacy);
    assert_eq!(rows[0].1.balance, 7.0);
    assert_eq!(rows[1].0, tagged);
    assert_eq!(rows[1].1.day, 0);
    assert_eq!(rows[1].1.balance, 0.0);
    assert_eq!(rows[1].1.currency, "XMR");
    assert_eq!(rows[1].1.fx_rate_usd, Some(150.0));
    let counts: (i64, i64, i64) = store
        .connection()
        .query_row(
            "SELECT count(*), (SELECT count(*) FROM earnings_accounts),
                (SELECT count(*) FROM earnings_imports) FROM earnings",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(counts, (4, 0, 0));
}

#[test]
fn desktop_rejects_stale_handles_and_partial_account_layouts() {
    let dir = tempdir().unwrap();
    let mut baseline = Store::open(dir.path()).unwrap();
    Store::open_with_accounts(dir.path())
        .unwrap()
        .close()
        .unwrap();
    let check = |store: &mut Store| {
        assert!(matches!(load_desktop(store), Err(Error::UnsupportedSchema)));
        assert!(matches!(
            write_desktop(
                store,
                &stream("sample", DESKTOP_SOURCE),
                &amount(1.0, "USD"),
                0,
                None
            ),
            Err(Error::UnsupportedSchema)
        ));
        assert!(matches!(
            load_pool(store, "ocean", 0),
            Err(Error::UnsupportedSchema)
        ));
        assert!(matches!(
            write_desktop_pool(
                store,
                &stream("ocean", DESKTOP_SOURCE),
                &amount(1.0, "BTC"),
                0,
                None,
                "pool-A"
            ),
            Err(Error::UnsupportedSchema)
        ));
        let count: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    };
    check(&mut baseline);
    for change in [
        "PRAGMA main.user_version = 1",
        "PRAGMA main.application_id = 1",
        "DROP TABLE earnings_imports",
        "ALTER TABLE earnings DROP COLUMN account_id",
    ] {
        let scratch = tempdir().unwrap();
        let mut accounts = Store::open_with_accounts(scratch.path()).unwrap();
        accounts
            .write(|tx| {
                tx.execute_batch(change)?;
                Ok(())
            })
            .unwrap();
        check(&mut accounts);
    }
}

#[test]
fn pool_history_keeps_successes_across_hash_changes_in_utc_day_then_id_order() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let pool = stream("supportxmr", DESKTOP_SOURCE);
    for (time, balance, hash) in [
        (DAY, 8.0, "future"),
        (DAY - 1, 0.0, "A"),
        (30, 2.0, "A"),
        (10, 3.0, "B"),
    ] {
        let output = Output {
            payout_address: Some("ignored-synthetic-marker".into()),
            ..amount(balance, " xmr ")
        };
        write_desktop_pool(&mut store, &pool, &output, time, Some(150.0), hash).unwrap();
    }
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO earnings(platform,balance,currency,error,created_at) VALUES
                 ('supportxmr',1,'XMR','','1970-01-01T00:30:00+01:00'),
                 ('supportxmr',9,'XMR','failed','1970-01-01T12:00:00Z'),
                 ('ocean',10,'BTC','','1970-01-01T12:00:00Z')",
            )?;
            Ok(())
        })
        .unwrap();
    store.close().unwrap();

    let store = Store::open(dir.path()).unwrap();
    let rows: Vec<PoolRow> = load_pool(&store, pool.platform(), 0).unwrap();
    assert!(rows.iter().all(|r| r.stream == pool));
    assert_eq!(
        rows.iter()
            .map(|r| (r.id, r.reading.day, r.reading.balance, r.pool_hash.as_str()))
            .collect::<Vec<_>>(),
        [
            (5, -1, 1.0, ""),
            (2, 0, 0.0, "A"),
            (3, 0, 2.0, "A"),
            (4, 0, 3.0, "B")
        ]
    );
    assert_eq!(rows[1].reading.currency, "XMR");
    assert_eq!(rows[1].reading.fx_rate_usd, Some(150.0));
    assert_eq!(rows[1].reading.earned, None);
    assert_eq!(load_pool(&store, pool.platform(), -1).unwrap(), &rows[..1]);
    assert_eq!(
        load_pool(&store, pool.platform(), 1)
            .unwrap()
            .last()
            .unwrap()
            .id,
        1
    );
    let closes = load_desktop(&store).unwrap();
    assert_eq!(
        closes
            .iter()
            .find(|(s, r)| s == &pool && r.day == 0)
            .unwrap()
            .1
            .balance,
        3.0
    );
}

#[test]
fn pool_history_uses_the_callers_snapshot_and_preserves_local_accounts() {
    let dir = tempdir().unwrap();
    let mut writer = Store::open_with_accounts(dir.path()).unwrap();
    let reader = Store::open_with_accounts(dir.path()).unwrap();
    let unassigned = stream("ocean", DESKTOP_SOURCE);
    let tagged = Stream::new(
        "ocean",
        DESKTOP_SOURCE,
        Some("00000000-0000-4000-8000-000000000001"),
    )
    .unwrap();
    let output = amount(2.0, "BTC");
    write_desktop_pool(&mut writer, &unassigned, &output, 0, None, "A").unwrap();
    let snapshot = reader.connection().unchecked_transaction().unwrap();
    assert_eq!(load_desktop(&reader).unwrap().len(), 1);
    write_desktop_pool(&mut writer, &tagged, &output, 1, Some(-1.0), "A").unwrap();
    let rows = load_pool(&reader, "ocean", 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].stream, unassigned);
    snapshot.commit().unwrap();
    let rows = load_pool(&reader, "ocean", 0).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].stream, tagged);
    assert_eq!(rows[1].pool_hash, "A");
    assert_eq!(rows[1].reading.fx_rate_usd, None);

    writer
        .write(|tx| {
            tx.execute(
                "UPDATE earnings SET account_id = 'malformed' WHERE account_id <> ''",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        load_pool(&reader, "ocean", 0),
        Err(Error::InvalidReading)
    ));
    assert!(reader.connection().is_autocommit());
}

/// Both HeroMiners pools added in 4.x keep the address digest that separates two wallets.
#[test]
fn herominers_pools_are_stored_with_their_address_digest() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    for (slug, coin) in [("herominers-prl", "PRL"), ("herominers-quantus", "QTC")] {
        let key = stream(slug, DESKTOP_SOURCE);
        let output = amount(0.084216350927, coin);
        assert!(matches!(
            write_desktop(&mut store, &key, &output, 0, None),
            Err(Error::UnsupportedPool)
        ));
        write_desktop_pool(&mut store, &key, &output, 0, None, "A").unwrap();
        let rows = load_pool(&store, slug, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pool_hash, "A");
        assert_eq!(rows[0].reading.balance, 0.084216350927);
    }
}

#[test]
fn pool_writes_require_a_selector_supported_stream_and_valid_success() {
    let dir = tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let pool = stream("ocean", DESKTOP_SOURCE);
    let tagged = Stream::new(
        "ocean",
        DESKTOP_SOURCE,
        Some("00000000-0000-4000-8000-000000000001"),
    )
    .unwrap();
    let good = amount(1.0, "BTC");
    assert!(matches!(
        write_desktop(&mut store, &pool, &good, 0, None),
        Err(Error::UnsupportedPool)
    ));
    let mut attempt = |key: &Stream, output: &Output, hash: &str| {
        write_desktop_pool(&mut store, key, output, 0, None, hash)
    };
    for hash in ["", "  "] {
        assert!(matches!(
            attempt(&pool, &good, hash),
            Err(Error::UnsupportedPool)
        ));
    }
    assert!(matches!(
        attempt(&stream("grass", DESKTOP_SOURCE), &good, "A"),
        Err(Error::UnsupportedPool)
    ));
    assert!(matches!(
        attempt(&stream("ocean", "peer"), &good, "A"),
        Err(Error::UnsupportedSource)
    ));
    assert!(matches!(
        attempt(&tagged, &good, "A"),
        Err(Error::UnsupportedAccount)
    ));
    assert!(matches!(
        attempt(&pool, &Output::unknown(), "A"),
        Err(Error::NoReading(State::Unknown))
    ));
    assert!(matches!(
        attempt(&pool, &amount(f64::NAN, "BTC"), "A"),
        Err(Error::NoReading(State::Error))
    ));
    let malformed = Output {
        balance: Some(f64::INFINITY),
        ..good
    };
    assert!(matches!(
        attempt(&pool, &malformed, "A"),
        Err(Error::InvalidReading)
    ));
    assert!(matches!(
        load_pool(&store, "grass", 0),
        Err(Error::UnsupportedPool)
    ));
    assert!(load_desktop(&store).unwrap().is_empty());
}
