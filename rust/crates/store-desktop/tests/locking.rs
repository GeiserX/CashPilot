use cashpilot_store_desktop::{DATABASE_NAME, Store, migrate};
use rusqlite::Connection;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn six_simultaneous_opens_upgrade_the_same_legacy_columns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    migrate(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at)
            VALUES ('one','a','one','i','running','docker','then','then');
         ALTER TABLE deployments DROP COLUMN generation;
         ALTER TABLE proxied_copies DROP COLUMN tripped;
         ALTER TABLE securevm_sweeps DROP COLUMN owed;",
    )
    .unwrap();
    drop(db);

    let start = Barrier::new(6);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..6).map(|_| scope.spawn(|| {
            start.wait();
            let store = Store::open(dir.path()).unwrap();
            let generation: String = store.connection().query_row(
                "SELECT generation FROM deployments
                 WHERE EXISTS (SELECT 1 FROM pragma_table_info('proxied_copies') WHERE name='tripped')
                 AND EXISTS (SELECT 1 FROM pragma_table_info('securevm_sweeps') WHERE name='owed')",
                [], |row| row.get(0),
            ).unwrap();
            store.close().unwrap();
            generation
        })).collect();
        let generations: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(generations[0].len(), 16);
        assert!(generations.iter().all(|g| g == &generations[0]));
    });
}

#[test]
fn simultaneous_account_opens_share_one_fresh_schema() {
    let dir = tempfile::tempdir().unwrap();
    let start = Barrier::new(4);
    thread::scope(|scope| {
        for client in 0..4 {
            let start = &start;
            let path = dir.path();
            scope.spawn(move || {
                start.wait();
                let mut store = Store::open_with_accounts(path).unwrap();
                assert!(store.has_accounts());
                store
                    .write(|tx| {
                        tx.execute(
                            "INSERT INTO earnings_imports VALUES ('server',?1,0)",
                            [client],
                        )?;
                        Ok(())
                    })
                    .unwrap();
            });
        }
    });
    let store = Store::open_with_accounts(dir.path()).unwrap();
    let count: i64 = store
        .connection()
        .query_row("SELECT count(*) FROM earnings_imports", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 4);
}

#[test]
fn plain_write_and_returning_both_outwait_a_peer_across_busy_windows() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    for returning in [false, true] {
        let peer = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
        peer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let start = Instant::now();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(1500));
            peer.execute_batch("COMMIT").unwrap();
        });

        let result = store.write(|tx| {
            if returning {
                let id: i64 = tx.query_row(
                    "INSERT INTO fleet_devices(name,kind,created_at,updated_at)
                     VALUES ('pi','worker','then','then') RETURNING id",
                    [], |row| row.get(0),
                )?;
                Ok(id)
            } else {
                let n = tx.execute(
                    "INSERT INTO earnings(platform,balance,currency,created_at) VALUES ('a',1.5,'USD','then')",
                    [],
                )?;
                Ok(n as i64)
            }
        });
        let elapsed = start.elapsed();
        release.join().unwrap();
        assert_eq!(result.unwrap(), 1);
        assert!(elapsed >= Duration::from_millis(1200));
    }
    store.close().unwrap();
    let reopened = Store::open(dir.path()).unwrap();
    let persisted: bool = reopened
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM fleet_devices)=1 AND (SELECT count(*) FROM earnings)=1
           AND (SELECT balance FROM earnings)=1.5",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(persisted);
}

#[test]
fn interrupted_writer_leaves_only_committed_state_on_reopen() {
    // Run the interrupted transaction in this test binary's child so neither
    // Transaction::drop nor Connection::drop can clean up on its behalf.
    const CHILD: &str = "CASHPILOT_DESKTOP_TEST_EXIT_IN_TRANSACTION";
    if std::env::var_os(CHILD).is_some() {
        let mut store = Store::open(".").unwrap();
        store
            .connection()
            .execute_batch("PRAGMA cache_size=8")
            .unwrap();
        let _ = store.write::<()>(|tx| {
            tx.execute("DELETE FROM routes", [])?;
            tx.execute(
                "INSERT INTO service_details VALUES('partial',zeroblob(524288),'then')",
                [],
            )?;
            tx.execute_batch("DROP TABLE removed_services")?;
            std::process::exit(86);
        });
        panic!("writer failed before interruption");
    }

    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .write(|tx| {
            tx.execute("INSERT INTO routes VALUES('keep',4,'then')", [])?;
            tx.execute("INSERT INTO removed_services(slug) VALUES('kept')", [])?;
            Ok(())
        })
        .unwrap();
    store.close().unwrap();

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "interrupted_writer_leaves_only_committed_state_on_reopen",
        ])
        .env(CHILD, "1")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));

    let reopened = Store::open(dir.path()).unwrap();
    let intact: bool = reopened
        .connection()
        .query_row(
            "SELECT (SELECT proxy_id FROM routes WHERE slug='keep')=4
         AND EXISTS(SELECT 1 FROM removed_services WHERE slug='kept')
         AND NOT EXISTS(SELECT 1 FROM service_details)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(intact);
}
