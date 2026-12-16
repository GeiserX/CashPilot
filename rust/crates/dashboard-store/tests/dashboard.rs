use cashpilot_account_schema::upgrade;
use cashpilot_collectors::Output;
use cashpilot_dashboard::{Dashboard, Status, Valuation};
use cashpilot_dashboard_store::{
    Database, DesktopOverviewError, Error, Service, dashboard, desktop_holdings, desktop_overview,
    snapshot,
};
use cashpilot_earnings::Stream;
use cashpilot_pricing::Rates;
use cashpilot_readings::{DESKTOP_SOURCE, write_desktop, write_desktop_pool, write_server};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::collections::BTreeMap;
use tempfile::{TempDir, tempdir};

// Midnight UTC, 2025-01-01.
const NOW: i64 = 1_735_689_600;
const DAY: i64 = 86_400;
const REPOCKET: Service<'static> = Service {
    slug: "repocket",
    name: "Repocket",
    status: Status::Running,
};
const TOKEN: Service<'static> = Service {
    slug: "anyone",
    name: "Anyone",
    status: Status::Elsewhere,
};

fn server(db: &Connection) -> Database<'_> {
    Database::Server {
        db,
        fiat_updated: Some(NOW - 100),
        crypto_updated: Some(NOW - 30),
    }
}

fn desktop(store: &Store) -> Database<'_> {
    Database::Desktop {
        store,
        display: "USD",
        updated: Some(NOW - 30),
    }
}

fn legacy_server() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (dir, Connection::open(path).unwrap())
}

fn read_only_server(dir: &TempDir) -> Connection {
    Connection::open_with_flags(
        dir.path().join("server.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn reopened(seed: impl FnOnce(&Connection, &mut Store)) -> (TempDir, Connection, Store) {
    let (dir, db) = legacy_server();
    let mut store = Store::open(dir.path()).unwrap();
    seed(&db, &mut store);
    db.close().unwrap();
    store.close().unwrap();

    let db = read_only_server(&dir);
    let store = Store::open(dir.path()).unwrap();
    // Store::open completes its migration before the read-only boundary.
    store
        .connection()
        .execute_batch("PRAGMA query_only = ON")
        .unwrap();
    (dir, db, store)
}

fn observation(amount: f64, unit: &str) -> Output {
    Output {
        currency: Some(unit.into()),
        ..Output::reading(amount)
    }
}

fn seed_both(
    db: &Connection,
    store: &mut Store,
    slug: &str,
    at: i64,
    amount: f64,
    unit: &str,
    price: Option<f64>,
) {
    let output = observation(amount, unit);
    let local = Stream::new(slug, "server", None).unwrap();
    let client = Stream::new(slug, DESKTOP_SOURCE, None).unwrap();
    write_server(db, &local, &output, at, price).unwrap();
    write_desktop(store, &client, &output, at, price).unwrap();
}

#[test]
fn both_files_preserve_historical_zero_points_and_missing_rows() {
    let (_dir, db, store) = reopened(|db, store| {
        seed_both(db, store, "repocket", NOW - 1, 0.0, "USD", None);
        seed_both(db, store, "repocket", NOW, 6.25, "USD", None);
        seed_both(db, store, "grass", NOW, 420.0, "GRASS", None);
        seed_both(db, store, "repocket", NOW + DAY, 99.0, "USD", None);
        seed_both(db, store, "outside", NOW, 80.0, "USD", None);
    });
    let inventory = [
        REPOCKET,
        Service {
            slug: "grass",
            name: "Grass",
            status: Status::Stopped,
        },
        Service {
            slug: "packetstream",
            name: "PacketStream",
            status: Status::Unknown,
        },
    ];
    let mut rates = Rates::default();
    rates.crypto_usd.insert("GRASS".into(), 99.0);
    let before = (db.total_changes(), store.connection().total_changes());
    for (source, presence) in [(server(&db), Some(true)), (desktop(&store), None)] {
        let view = snapshot(source, &inventory, &rates, NOW).unwrap();
        assert_eq!(view.through, NOW / DAY);
        assert_eq!(view.reports.len(), inventory.len());
        assert_eq!(view.reports["repocket"].latest(None), Some(6.25));
        assert_eq!(view.reports["grass"].latest(None), Some(420.0));
        assert!(view.reports["packetstream"].days.is_empty());
        let current = view.dashboard;
        let wire = serde_json::to_value(&current).unwrap();
        let mut expected = json!({
            "summary": {"total":6.25,"displayCurrency":"USD","hasReadings":presence,
                        "totalKnown":true,"ratesStale":false,"unpricedPlatforms":[]},
            "services":[
                {"name":"Repocket","status":"running","balance":6.25,"currency":"USD"},
                {"name":"Grass","status":"stopped","balance":420.0,"currency":"GRASS"},
                {"name":"PacketStream","status":"unknown","balance":null,"currency":null}
            ]
        });
        if matches!(source, Database::Server { .. }) {
            let mut daily: Vec<_> = (3..=31)
                .map(|day| json!({"date": format!("Dec {day:02}"), "amount": 0.0}))
                .collect();
            daily.push(json!({"date": "Jan 01", "amount": 6.25}));
            expected["daily"] = daily.into();
        }
        assert_eq!(wire, expected);
        assert_eq!(serde_json::from_value::<Dashboard>(wire).unwrap(), current);
        let previous = dashboard(source, &inventory, &rates, NOW - 1).unwrap();
        assert!(previous.daily.is_empty());
        assert_eq!(previous.services[0].balance, Some(0.0));
        assert_eq!(previous.services[1].balance, None);
        assert_eq!(
            previous.summary.unwrap().valuation(),
            Valuation::Priced(0.0)
        );
        assert_eq!(dashboard(source, &inventory, &rates, NOW).unwrap(), current);
    }
    assert_eq!(
        (db.total_changes(), store.connection().total_changes()),
        before
    );
}

#[test]
fn server_daily_sums_recorded_gains_with_an_opening_before_the_window() {
    let (_dir, db) = legacy_server();
    let usd = Stream::new(REPOCKET.slug, "server", None).unwrap();
    let token = Stream::new(TOKEN.slug, "server", None).unwrap();
    for (offset, balance, tokens, price) in [
        (-31, 0.0, 0.0, Some(1.0)),
        (-30, 10.0, 20.0, Some(1.0)),
        (-29, 12.0, 24.0, Some(0.25)),
        (0, 0.0, 30.0, None),
    ] {
        let at = NOW + offset * DAY;
        write_server(&db, &usd, &observation(balance, "USD"), at, None).unwrap();
        write_server(&db, &token, &observation(tokens, "ANYONE"), at, price).unwrap();
    }
    let mut rates = Rates::default();
    rates.crypto_usd.insert("ANYONE".into(), 50.0);
    let read = |inventory: &[Service<'_>], at| {
        dashboard(server(&db), inventory, &rates, at).unwrap().daily
    };
    let daily = read(&[REPOCKET, TOKEN], NOW);
    assert_eq!(daily.len(), 30);
    assert_eq!(daily[0].date, "Dec 03");
    assert_eq!(daily[0].amount, 3.0);
    assert_eq!(read(&[TOKEN], NOW)[0].amount, 1.0);
    assert!(daily[1..].iter().all(|point| point.amount == 0.0));
    // With no current quote the token has historical earnings but no total.
    let unpriced = dashboard(server(&db), &[TOKEN], &Rates::default(), NOW).unwrap();
    assert_eq!(unpriced.summary.unwrap().total, None);
    assert!(unpriced.daily.is_empty());

    // After the first day rolls out, only the USD reset is measurable.
    let zero = read(&[REPOCKET], NOW + DAY);
    assert_eq!(zero.len(), 30);
    assert!(zero.iter().all(|point| point.amount == 0.0));
    assert!(read(&[TOKEN], NOW + DAY).is_empty());
    assert!(read(&[REPOCKET, TOKEN], NOW + 30 * DAY).is_empty());
}

#[test]
fn overflowing_daily_sum_leaves_the_current_valuation_intact() {
    let (_dir, db) = legacy_server();
    for service in [REPOCKET, TOKEN] {
        let stream = Stream::new(service.slug, "server", None).unwrap();
        for (offset, balance) in [(-2, 0.0), (-1, 1.0e308), (0, 1.0)] {
            write_server(
                &db,
                &stream,
                &observation(balance, "USD"),
                NOW + offset * DAY,
                None,
            )
            .unwrap();
        }
    }
    let view = dashboard(server(&db), &[REPOCKET, TOKEN], &Rates::default(), NOW).unwrap();
    assert_eq!(view.summary.unwrap().total, Some(2.0));
    assert!(view.daily.is_empty());
}

#[test]
fn later_writes_only_affect_fresh_snapshots_on_both_hosts() {
    let (dir, db) = legacy_server();
    let mut store = Store::open(dir.path()).unwrap();
    let rates = Rates::default();
    let read = |source: Database<'_>| snapshot(source, &[REPOCKET], &rates, NOW).unwrap();
    seed_both(&db, &mut store, REPOCKET.slug, NOW - 1, 5.0, "USD", None);
    let server_before = read(server(&db));
    let desktop_before = read(desktop(&store));

    seed_both(&db, &mut store, REPOCKET.slug, NOW, 8.0, "USD", None);
    for (before, after) in [
        (server_before, read(server(&db))),
        (desktop_before, read(desktop(&store))),
    ] {
        assert_eq!(before.through, after.through);
        assert_eq!(before.dashboard.services[0].balance, Some(5.0));
        assert_eq!(before.reports[REPOCKET.slug].latest(None), Some(5.0));
        assert!(
            !before.reports[REPOCKET.slug]
                .days
                .contains_key(&before.through)
        );
        assert_eq!(after.dashboard.services[0].balance, Some(8.0));
        assert_eq!(after.reports[REPOCKET.slug].latest(None), Some(8.0));
        assert_eq!(after.reports[REPOCKET.slug].total.accrued_usd, Some(3.0));
    }
}

#[test]
fn missing_history_unknown_money_and_known_partial_zero_are_distinct() {
    let (_dir, db, store) = reopened(|db, store| {
        seed_both(db, store, "anyone", NOW - DAY, 7.0, "ANYONE", Some(0.75));
        seed_both(db, store, "anyone", NOW, 8.0, "ANYONE", None);
        seed_both(db, store, "repocket", NOW, 0.0, "USD", None);
    });
    let rates = Rates::default();
    for (source, empty) in [
        (server(&db), Valuation::NoReadings),
        (desktop(&store), Valuation::Priced(0.0)),
    ] {
        let first = dashboard(source, &[REPOCKET], &rates, NOW - 1).unwrap();
        assert!(first.daily.is_empty());
        assert_eq!(first.services[0].balance, None);
        assert_eq!(first.summary.unwrap().valuation(), empty);

        // Yesterday's price cannot fill today's gap.
        let token = dashboard(source, &[TOKEN], &rates, NOW).unwrap();
        assert!(token.daily.is_empty());
        assert_eq!(token.services[0].balance, Some(8.0));
        let summary = token.summary.unwrap();
        assert_eq!(summary.valuation(), Valuation::Unpriced);
        assert_eq!(summary.total, None);
        assert_eq!(summary.total_known, Some(false));
        assert_eq!(summary.unpriced_platforms, ["anyone"]);

        let both = dashboard(source, &[TOKEN, REPOCKET], &rates, NOW).unwrap();
        let summary = both.summary.unwrap();
        assert_eq!(summary.valuation(), Valuation::Partial(0.0));
        assert_eq!(summary.unpriced_platforms, ["anyone"]);
    }
}

#[test]
fn current_unit_recorded_fallback_and_display_conversion_follow_host_policy() {
    let (_dir, db, store) = reopened(|db, store| {
        seed_both(db, store, "anyone", NOW - DAY, 12.0, "USD", None);
        seed_both(db, store, "anyone", NOW, 8.0, "ANYONE", Some(0.25));
    });
    let mut rates = Rates::default();
    let read = |source, rates: &Rates| {
        let result = dashboard(source, &[TOKEN], rates, NOW).unwrap();
        assert_eq!(result.services.len(), 1);
        assert_eq!(result.services[0].unit(), "ANYONE");
        result.summary.unwrap()
    };
    let fallback = read(server(&db), &rates);
    assert_eq!(fallback.valuation(), Valuation::Partial(2.0));
    assert!(fallback.rates_stale);
    assert_eq!(
        read(desktop(&store), &rates).valuation(),
        Valuation::Unpriced
    );

    rates.crypto_usd.insert("ANYONE".into(), 0.5);
    rates.fiat.insert("EUR".into(), 0.875);
    assert_eq!(
        read(server(&db), &rates).valuation(),
        Valuation::Priced(4.0)
    );
    let converted = read(
        Database::Desktop {
            store: &store,
            display: "EUR",
            updated: Some(NOW - 1801),
        },
        &rates,
    );
    assert_eq!(converted.currency(), "EUR");
    assert_eq!(converted.valuation(), Valuation::Partial(3.5));
}

#[test]
fn legacy_sources_and_failed_attempts_do_not_add_extra_holdings() {
    let (_dir, db, store) = reopened(|db, store| {
        seed_both(db, store, "repocket", NOW - 5, 3.0, "USD", None);
        seed_both(db, store, "repocket", NOW - 2, 4.0, "USD", None);
        let other = Stream::new("repocket", "other", None).unwrap();
        write_server(db, &other, &observation(20.0, "USD"), NOW - 1, None).unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform, balance, currency, error, created_at)
                     VALUES ('repocket', 0, 'USD', 'failed', '2024-12-31T23:59:59Z')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
    });
    // The server's legacy summary takes the highest row ID on the newest day,
    // across sources. Desktop has no other source and ignores the failed attempt.
    for (source, expected) in [(server(&db), 20.0), (desktop(&store), 4.0)] {
        let result = dashboard(source, &[REPOCKET], &Rates::default(), NOW).unwrap();
        assert_eq!(result.services.len(), 1);
        assert_eq!(result.services[0].balance, Some(expected));
        assert_eq!(
            result.summary.unwrap().valuation(),
            Valuation::Priced(expected)
        );
    }
}

#[test]
fn mismatched_schema_and_ambiguous_inventory_fail_explicitly() {
    let (_dir, db, store) = reopened(|_, _| {});
    let rates = Rates::default();
    assert!(matches!(
        dashboard(server(store.connection()), &[REPOCKET], &rates, NOW),
        Err(Error::Readings(
            cashpilot_readings::Error::UnsupportedSchema
        ))
    ));
    for invalid in [REPOCKET, Service { slug: " ", ..TOKEN }] {
        for source in [server(&db), desktop(&store)] {
            assert!(matches!(
                snapshot(source, &[REPOCKET, invalid], &rates, NOW),
                Err(Error::InvalidInventory)
            ));
            assert!(matches!(
                dashboard(source, &[REPOCKET, invalid], &rates, NOW),
                Err(Error::InvalidInventory)
            ));
        }
    }
}

#[test]
fn persisted_links_change_holdings_and_gains_after_read_only_reopen() {
    let (dir, mut db) = legacy_server();
    upgrade(&mut db).unwrap();
    use cashpilot_account_decisions::{Caller, Scope, Selection, Service as Decisions};
    use cashpilot_account_readings::{WorkerReading, import_worker, write_balance};
    use cashpilot_earnings::Reading;
    // Identical local IDs on two sources do not imply a shared account.
    let id = Some("0faeca01-0000-4000-8000-000000000001");
    let local = Stream::new(REPOCKET.slug, "server", id).unwrap();
    let mut imported = Vec::new();
    for (offset, balance) in [(-2, 10.0), (-1, 11.0), (0, 12.0)] {
        let reading = Reading {
            day: NOW / DAY + offset,
            balance,
            currency: "USD".into(),
            fx_rate_usd: Some(1.0),
            earned: None,
        };
        write_balance(&mut db, &local, &reading, None, NOW).unwrap();
        imported.push(WorkerReading {
            platform: REPOCKET.slug,
            account_id: id,
            reading,
        });
    }
    for _ in 0..2 {
        assert_eq!(
            import_worker(&mut db, "desktop", &imported, NOW).unwrap(),
            3
        );
    }
    db.close().unwrap();

    let check = |held, accrued| {
        let db = read_only_server(&dir);
        let rates = Rates::default();
        let view = snapshot(server(&db), &[REPOCKET], &rates, NOW).unwrap();
        let result = view.dashboard;
        assert_eq!(
            result,
            dashboard(server(&db), &[REPOCKET], &rates, NOW).unwrap()
        );
        assert_eq!(result.daily.len(), 30);
        assert_eq!(result.daily[28].amount, accrued / 2.0);
        assert_eq!(result.daily[29].amount, accrued / 2.0);
        assert_eq!(
            result.daily.iter().map(|point| point.amount).sum::<f64>(),
            accrued
        );
        assert_eq!(result.services.len(), 1);
        assert_eq!(result.services[0].balance, Some(held));
        assert_eq!(result.services[0].unit(), "USD");
        assert_eq!(result.summary.unwrap().valuation(), Valuation::Priced(held));

        // This monotonically rising fixture earns exactly the change in holdings.
        let first = dashboard(server(&db), &[REPOCKET], &rates, NOW - 2 * DAY).unwrap();
        assert_eq!(held - first.services[0].balance.unwrap(), accrued);
        let report = &view.reports[REPOCKET.slug];
        assert_eq!(report.latest(Some("USD")), Some(held));
        assert_eq!(report.total.accrued_usd, Some(accrued));
        assert_eq!(
            report,
            &cashpilot_account_history::load(&db)
                .unwrap()
                .report(REPOCKET.slug, NOW / DAY)
        );
        assert_eq!(db.total_changes(), 0);
    };
    check(24.0, 4.0);

    let mut db = Connection::open(dir.path().join("server.db")).unwrap();
    {
        let mut decisions = Decisions::new(&mut db, || NOW);
        let owner = Caller::Owner(1);
        let accounts = decisions.accounts(owner).unwrap();
        assert_eq!(accounts.len(), 2);
        let selection = Selection {
            ids: accounts.into_iter().map(|a| a.id).collect(),
            scope: Scope::History,
        };
        let mut proposal = decisions.preview(owner, &selection).unwrap();
        assert_eq!(proposal.review().before.accrued_usd, Some(4.0));
        assert_eq!(proposal.review().after.accrued_usd, Some(2.0));
        assert_eq!(proposal.review().changes.len(), 3);
        check(24.0, 4.0);
        decisions
            .confirm(owner, &selection, &mut proposal, true)
            .unwrap();
        assert!(
            decisions
                .confirm(owner, &selection, &mut proposal, true)
                .is_err()
        );
    }
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM earnings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 6);
    db.close().unwrap();
    check(12.0, 2.0);
}

#[test]
fn upgrading_legacy_closes_preserves_the_dashboard_and_recorded_prices() {
    let (dir, mut db) = legacy_server();
    for (source, amount) in [("worker-a", 12.0), ("worker-z", 8.0)] {
        let stream = Stream::new("anyone", source, None).unwrap();
        write_server(
            &db,
            &stream,
            &observation(amount, "ANYONE"),
            NOW,
            Some(0.25),
        )
        .unwrap();
    }
    let inventory = [TOKEN, REPOCKET];
    let rates = Rates::default();
    let before = dashboard(server(&db), &inventory, &rates, NOW).unwrap();
    assert_eq!(before.services[0].balance, Some(8.0));
    assert_eq!(before.services[1].currency, None);
    assert_eq!(
        before.summary.as_ref().unwrap().valuation(),
        Valuation::Partial(2.0)
    );
    assert_eq!(
        db.query_row("PRAGMA main.user_version", [], |row| row.get::<_, i32>(0))
            .unwrap(),
        21
    );
    upgrade(&mut db).unwrap();
    db.close().unwrap();

    let db = read_only_server(&dir);
    assert_eq!(
        dashboard(server(&db), &inventory, &rates, NOW).unwrap(),
        before
    );
    assert_eq!(db.total_changes(), 0);
}

#[test]
fn account_quotes_are_scoped_to_the_winning_close_and_currency() {
    let (_dir, mut db) = legacy_server();
    upgrade(&mut db).unwrap();
    db.execute_batch(
        "INSERT INTO earnings(platform,source,account_id,date,balance,currency,fx_rate_usd) VALUES
         ('anyone','server','0faeca01-0000-4000-8000-000000000001','2025-01-01',8,'ANYONE',NULL),
         ('anyone','worker','0faeca01-0000-4000-8000-000000000001','2025-01-01',4,'ANYONE',0.25),
         ('anyone','server','0faeca01-0000-4000-8000-000000000002','2025-01-01',6,'EUR',NULL);",
    )
    .unwrap();
    let mut rates = Rates::default();
    let result = dashboard(server(&db), &[TOKEN], &rates, NOW).unwrap();
    let native: Vec<_> = result
        .services
        .iter()
        .map(|row| (row.unit(), row.balance))
        .collect();
    assert_eq!(native, [("ANYONE", Some(12.0)), ("EUR", Some(6.0))]);
    let summary = result.summary.unwrap();
    assert_eq!(summary.valuation(), Valuation::Partial(1.0));
    assert_eq!(summary.unpriced_platforms, ["anyone"]);
    assert!(summary.rates_stale);

    rates.crypto_usd.insert("ANYONE".into(), 0.5);
    rates.fiat.insert("EUR".into(), 0.75);
    let priced = dashboard(server(&db), &[TOKEN], &rates, NOW).unwrap();
    assert_eq!(priced.services, result.services);
    assert_eq!(priced.summary.unwrap().valuation(), Valuation::Priced(14.0));

    // The server wins a same-day link. Its missing quote cannot be filled
    // with the losing worker's recorded price, even in a caller transaction.
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO account_rules(stream,effective,canonical)
         SELECT id,'2025-01-01','shared' FROM source_accounts
         WHERE account_id='0faeca01-0000-4000-8000-000000000001'",
        [],
    )
    .unwrap();
    let linked = dashboard(server(&tx), &[TOKEN], &Rates::default(), NOW).unwrap();
    assert_eq!(linked.services[0].balance, Some(8.0));
    let summary = linked.summary.unwrap();
    assert_eq!(summary.valuation(), Valuation::Unpriced);
    assert_eq!(summary.total, None);
    assert_eq!(summary.unpriced_platforms, ["anyone"]);
    tx.rollback().unwrap();
}

#[test]
fn incomplete_or_invalid_account_history_never_falls_back_or_repairs() {
    let (_dir, mut db) = legacy_server();
    let read = |db: &Connection| snapshot(server(db), &[REPOCKET], &Rates::default(), NOW);
    // A failed read must also leave the schema and version as it found them.
    let state = |db: &Connection| {
        let version: i64 = db
            .query_row("PRAGMA main.user_version", [], |r| r.get(0))
            .unwrap();
        let mut stmt = db
            .prepare("SELECT type, name, sql FROM main.sqlite_schema ORDER BY type, name")
            .unwrap();
        let schema = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        (version, schema, db.total_changes())
    };
    for partial in [
        "PRAGMA main.user_version = 22",
        "PRAGMA main.user_version = 23",
        "ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT ''",
    ] {
        let tx = db.transaction().unwrap();
        tx.execute_batch(partial).unwrap();
        let before = state(&tx);
        assert!(read(&tx).is_err(), "{partial}");
        assert_eq!(state(&tx), before, "{partial}");
        tx.rollback().unwrap();
    }
    upgrade(&mut db).unwrap();
    db.execute(
        "INSERT INTO earnings(platform,date,balance) VALUES ('repocket','2025-01-01',5)",
        [],
    )
    .unwrap();
    for damage in [
        "DROP TABLE account_rules",
        "DROP TABLE source_accounts",
        "DELETE FROM source_accounts",
        "UPDATE earnings SET currency=' '",
    ] {
        let tx = db.transaction().unwrap();
        tx.execute_batch(damage).unwrap();
        let before = state(&tx);
        assert!(read(&tx).is_err(), "{damage}");
        assert_eq!(state(&tx), before, "{damage}");
        tx.rollback().unwrap();
    }
    let tx = db.transaction().unwrap();
    assert_eq!(read(&tx).unwrap().dashboard.services[0].balance, Some(5.0));
    tx.rollback().unwrap();
}

#[test]
fn reopened_desktop_keeps_both_accounts_and_only_counts_unassigned_before_tags() {
    use cashpilot_earnings::Ledger;
    use cashpilot_readings::load_desktop;

    let dir = tempdir().unwrap();
    let legacy = Stream::new(REPOCKET.slug, DESKTOP_SOURCE, None).unwrap();
    let [a, b] = [
        "0faeca01-0000-4000-8000-000000000001",
        "0faeca01-0000-4000-8000-000000000002",
    ]
    .map(|id| Stream::new(REPOCKET.slug, DESKTOP_SOURCE, Some(id)).unwrap());

    let mut baseline = Store::open(dir.path()).unwrap();
    write_desktop(
        &mut baseline,
        &legacy,
        &observation(99.0, "USD"),
        NOW - 3 * DAY,
        None,
    )
    .unwrap();
    baseline.close().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    for (offset, value) in [(-2, 10.0), (-1, 11.0), (0, 12.0)] {
        for stream in [&a, &b] {
            write_desktop(
                &mut store,
                stream,
                &observation(value, "USD"),
                NOW + offset * DAY,
                None,
            )
            .unwrap();
        }
    }
    // Preserve both same-day and newer unassigned closes without creating a third holding.
    for offset in [0, 1] {
        write_desktop(
            &mut store,
            &legacy,
            &observation(99.0, "USD"),
            NOW + offset * DAY,
            None,
        )
        .unwrap();
    }
    // One account resets while the other earns another dollar.
    for (stream, value) in [(&a, 0.0), (&b, 13.0)] {
        write_desktop(
            &mut store,
            stream,
            &observation(value, "USD"),
            NOW + 2 * DAY,
            None,
        )
        .unwrap();
    }
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    store
        .connection()
        .execute_batch("PRAGMA query_only = ON")
        .unwrap();
    let before = store.connection().total_changes();
    for (offset, held) in [(-3, 99.0), (-2, 20.0), (0, 24.0), (1, 24.0), (2, 13.0)] {
        let at = NOW + offset * DAY;
        let source = Database::Desktop {
            store: &store,
            display: "USD",
            updated: Some(at),
        };
        let view = snapshot(source, &[REPOCKET], &Rates::default(), at).unwrap();
        assert_eq!(view.through, NOW / DAY + offset);
        let report = &view.reports[REPOCKET.slug];
        assert_eq!(report.latest(Some("USD")), Some(held));
        if offset == 0 {
            assert_eq!(report.total.accrued_usd, Some(4.0));
        } else if offset == 2 {
            assert_eq!(report.total.accrued_usd, Some(5.0));
            assert_eq!(report.days[&view.through].accrued_usd, Some(1.0));
        }
        let result = view.dashboard;
        assert_eq!(result.services.len(), 1);
        assert_eq!(result.services[0].balance, Some(held));
        assert_eq!(result.summary.unwrap().valuation(), Valuation::Priced(held));
    }

    let mut ledger = Ledger::default();
    for (stream, close) in load_desktop(&store).unwrap() {
        ledger.upsert(&stream, close).unwrap();
    }
    assert_eq!(ledger.raw(&legacy).count(), 3);
    for stream in [&a, &b] {
        assert_eq!(ledger.raw(stream).count(), 4);
        assert_eq!(ledger.group(stream, NOW / DAY), None);
    }
    assert_eq!(store.connection().total_changes(), before);
}

#[test]
fn tagged_pool_closes_require_address_selection_and_bad_ids_never_become_legacy() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO earnings(platform,balance,currency,created_at,account_id)
                 VALUES ('supportxmr',1,'XMR','2025-01-01T00:00:00Z',?1)",
                ["0faeca01-0000-4000-8000-000000000001"],
            )?;
            Ok(())
        })
        .unwrap();
    let pool = Service {
        slug: "supportxmr",
        ..TOKEN
    };
    let read = |service| snapshot(desktop(&store), &[service], &Rates::default(), NOW);
    assert!(matches!(
        read(pool),
        Err(Error::Readings(cashpilot_readings::Error::UnsupportedPool))
    ));
    assert_eq!(read(REPOCKET).unwrap().dashboard.services[0].balance, None);
    store
        .write(|tx| {
            tx.execute("UPDATE earnings SET account_id='invalid'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        snapshot(desktop(&store), &[REPOCKET], &Rates::default(), NOW),
        Err(Error::Readings(cashpilot_readings::Error::InvalidReading))
    ));
}

#[test]
fn configured_pool_can_recover_a_same_day_zero_without_adding_other_addresses() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    let service = Service {
        slug: "supportxmr",
        ..TOKEN
    };
    let stream = Stream::new(
        service.slug,
        DESKTOP_SOURCE,
        Some("0faeca01-0000-4000-8000-000000000001"),
    )
    .unwrap();
    for (at, hash, value) in [
        (NOW - DAY, "first", 3.0),
        (NOW, "first", 0.0),
        (NOW, "second", 5.0),
        (NOW + DAY, "first", 9.0),
    ] {
        write_desktop_pool(
            &mut store,
            &stream,
            &observation(value, "XMR"),
            at,
            Some(2.0),
            hash,
        )
        .unwrap();
    }
    let legacy = Stream::new(REPOCKET.slug, DESKTOP_SOURCE, None).unwrap();
    write_desktop(&mut store, &legacy, &observation(4.0, "USD"), NOW, None).unwrap();
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    let mut rates = Rates::default();
    rates.crypto_usd.insert("XMR".into(), 2.0);
    let read = |key: Option<&str>| {
        let selectors: BTreeMap<_, _> = key.map(|k| (service.slug, k)).into_iter().collect();
        desktop_holdings(
            &store,
            "USD",
            Some(NOW),
            &selectors,
            &[service, REPOCKET],
            &rates,
            NOW,
        )
        .unwrap()
    };
    let db = store.connection();
    let changes = db.total_changes();
    let first = read(Some("first"));
    assert_eq!(first.services[0].balance, Some(0.0));
    assert_eq!(first.summary.unwrap().total, Some(4.0));
    assert!(db.is_autocommit());
    db.execute_batch("BEGIN DEFERRED").unwrap();
    let second = read(Some("second"));
    assert_eq!(second.services[0].balance, Some(5.0));
    assert_eq!(second.summary.unwrap().total, Some(14.0));
    assert!(!db.is_autocommit());
    db.execute_batch("ROLLBACK").unwrap();
    for missing in [None, Some(""), Some("unknown")] {
        let view = read(missing);
        assert_eq!(view.services[0].balance, None);
        assert_eq!(view.summary.unwrap().total, Some(4.0));
    }
    assert_eq!(db.total_changes(), changes);
}

#[test]
fn reopened_overview_keeps_intraday_pool_gains_for_every_selector() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    let pool = Service {
        slug: "supportxmr",
        ..TOKEN
    };
    let other = Service {
        slug: "ocean",
        ..TOKEN
    };
    let inventory = [pool, other, REPOCKET];
    let account = Some("0faeca01-0000-4000-8000-000000000001");
    let stream = Stream::new(pool.slug, DESKTOP_SOURCE, account).unwrap();
    let ocean = Stream::new(other.slug, DESKTOP_SOURCE, account).unwrap();
    // At two USD per XMR the three periods earn (2 + 3 + 1) * 2 today.
    // Tomorrow's close affects the latest month endpoint only.
    for (source, at, hash, value) in [
        (&stream, NOW - DAY, "a", 10.0),
        (&stream, NOW, "a", 12.0),
        (&stream, NOW, "b", 100.0),
        (&stream, NOW, "b", 103.0),
        (&stream, NOW, "a", 7.0),
        (&stream, NOW, "a", 8.0),
        (&stream, NOW + DAY, "a", 9.0),
        (&ocean, NOW - DAY, "a", 20.0),
        (&ocean, NOW, "a", 23.0),
    ] {
        write_desktop_pool(
            &mut store,
            source,
            &observation(value, "XMR"),
            at,
            None,
            hash,
        )
        .unwrap();
    }
    let ordinary = Stream::new(REPOCKET.slug, DESKTOP_SOURCE, None).unwrap();
    for (at, value) in [(NOW - DAY, 2.0), (NOW, 3.0)] {
        write_desktop(&mut store, &ordinary, &observation(value, "USD"), at, None).unwrap();
    }
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    let db = store.connection();
    db.execute_batch("PRAGMA query_only = ON").unwrap();
    let changes = db.total_changes();
    let mut rates = Rates::default();
    rates.crypto_usd.insert("XMR".into(), 2.0);
    let read = |key: Option<&str>| {
        let mut selectors = BTreeMap::from([(other.slug, "a")]);
        if let Some(key) = key {
            selectors.insert(pool.slug, key);
        }
        let view = desktop_overview(
            &store,
            "USD",
            Some(NOW),
            &selectors,
            &inventory,
            &rates,
            NOW,
        )
        .unwrap();
        let holdings = desktop_holdings(
            &store,
            "USD",
            Some(NOW),
            &selectors,
            &inventory,
            &rates,
            NOW,
        )
        .unwrap();
        assert!(holdings.daily.is_empty());
        assert_eq!(view.dashboard.summary, holdings.summary);
        assert_eq!(view.dashboard.services, holdings.services);
        assert_eq!(view.dashboard.daily.len(), 30);
        for (point, period) in view.dashboard.daily.iter().zip(&view.periods.daily) {
            assert_eq!(point.date, period.day);
            assert_eq!(point.amount, period.amount);
        }
        assert_eq!(view.dashboard.services[1].balance, Some(23.0));
        assert_eq!(view.dashboard.services[2].balance, Some(3.0));
        view
    };
    let first = read(Some("a"));
    assert!(db.is_autocommit());
    assert_eq!(first.dashboard.services[0].balance, Some(8.0));
    // The second pool adds six USD and the ordinary service adds one.
    assert_eq!(first.periods.today, 19.0);
    assert_eq!(first.periods.month, 21.0);
    assert_eq!(first.periods.daily.len(), 30);
    assert_eq!(first.periods.daily[29].day, "Jan 01");
    assert_eq!(first.periods.daily[29].amount, 19.0);

    db.execute_batch("BEGIN DEFERRED").unwrap();
    for (key, balance) in [
        (Some("b"), Some(103.0)),
        (Some("unknown"), None),
        (Some("  "), None),
        (None, None),
    ] {
        let view = read(key);
        assert_eq!(view.dashboard.services[0].balance, balance);
        assert_eq!(view.periods, first.periods);
        assert!(!db.is_autocommit());
    }
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(db.total_changes(), changes);
}

#[test]
fn overview_scopes_history_to_inventory_and_keeps_each_account_baseline() {
    let dir = tempdir().unwrap();
    let mut store = Store::open_with_accounts(dir.path()).unwrap();
    let [a, b] = [
        "0faeca01-0000-4000-8000-000000000001",
        "0faeca01-0000-4000-8000-000000000002",
    ]
    .map(|id| Stream::new(REPOCKET.slug, DESKTOP_SOURCE, Some(id)).unwrap());
    let legacy = Stream::new(REPOCKET.slug, DESKTOP_SOURCE, None).unwrap();
    let outside = Stream::new(TOKEN.slug, DESKTOP_SOURCE, None).unwrap();
    for (stream, balances) in [
        (&a, [8.0, 10.0, 0.0]),
        (&b, [20.0, 22.0, 25.0]),
        (&legacy, [90.0, 91.0, 98.0]),
        (&outside, [0.0, 100.0, 500.0]),
    ] {
        for (offset, balance) in [-2, -1, 0].into_iter().zip(balances) {
            write_desktop(
                &mut store,
                stream,
                &observation(balance, "USD"),
                NOW + offset * DAY,
                None,
            )
            .unwrap();
        }
    }
    store.close().unwrap();

    let store = Store::open_with_accounts(dir.path()).unwrap();
    let mut rates = Rates::default();
    rates.fiat.insert("EUR".into(), 0.5);
    let view = desktop_overview(
        &store,
        "EUR",
        Some(NOW),
        &BTreeMap::new(),
        &[REPOCKET],
        &rates,
        NOW,
    )
    .unwrap();
    // Only tagged holdings count. Account A's reset cannot cancel B's gain,
    // and the unassigned series still earns against its own prior close.
    assert_eq!(view.dashboard.services[0].balance, Some(25.0));
    assert_eq!(view.dashboard.summary.unwrap().total, Some(12.5));
    assert_eq!(view.dashboard.daily[28].amount, 2.5);
    assert_eq!(view.dashboard.daily[29].amount, 5.0);
    assert_eq!(view.periods.daily[28].amount, 2.5);
    assert_eq!(view.periods.today, 5.0);
    assert_eq!(view.periods.today_change, 100.0);
    assert_eq!(view.periods.month, 5.0);
}

#[test]
fn overview_distinguishes_inventory_and_period_errors() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let read = |inventory: &[Service<'_>], now| {
        desktop_overview(
            &store,
            "USD",
            None,
            &BTreeMap::new(),
            inventory,
            &Rates::default(),
            now,
        )
    };
    let empty = read(&[REPOCKET], NOW).unwrap();
    assert_eq!(empty.dashboard.summary.unwrap().total, Some(0.0));
    assert!(empty.dashboard.daily.is_empty());
    assert_eq!(empty.periods.daily.len(), 30);
    assert!(matches!(
        read(&[REPOCKET, REPOCKET], NOW),
        Err(DesktopOverviewError::Dashboard(Error::InvalidInventory))
    ));
    assert!(matches!(
        read(&[REPOCKET], i64::MAX),
        Err(DesktopOverviewError::Periods(_))
    ));
    assert!(store.connection().is_autocommit());
}

#[test]
fn server_reads_upgraded_v4_schema_23_via_account_history() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v4.db");
    cashpilot_store_server::upgrade_to_v4(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, currency)
         VALUES ('repocket', 'server', '', '2025-01-01', 5.0, 'USD')",
        [],
    )
    .unwrap();
    let result = dashboard(
        Database::Server {
            db: &db,
            fiat_updated: None,
            crypto_updated: None,
        },
        &[REPOCKET],
        &Rates::default(),
        NOW,
    )
    .unwrap();
    assert_eq!(result.summary.unwrap().total, Some(5.0));
}
