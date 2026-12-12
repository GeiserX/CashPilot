use std::path::Path;

use cashpilot_account_transfer::{Heartbeat, Outcome, push, receive};
use cashpilot_collection_api::{Rates, run_account_batch};
use cashpilot_collection_runtime::{Context, Job, Response, Runtime, Stream};
use cashpilot_readings::{DESKTOP_SOURCE, write_desktop};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::Connection;
use serde_json::json;

use super::{Error, NOW, REPOCKET};

const SAMPLE_ID: &str = "00000000-0000-4000-8000-000000000001";
const HEARTBEAT: Heartbeat<'static> = Heartbeat {
    target: "https://example.invalid",
    client_id: "sample-desktop",
    sent_worker_key: true,
    received_worker_key: false,
    earnings_account_ids: true,
};

fn repocket(source: &str, cents: u32) -> Result<Job, Error> {
    Ok(Job {
        stream: Stream::new(REPOCKET.slug, source, Some(SAMPLE_ID))
            .map_err(|_| Error::Unavailable)?,
        arguments: json!({}),
        context: Context::default(),
        responses: vec![Response {
            method: "GET".into(),
            path_suffix: "/reports/current".into(),
            status: 200,
            json: json!({"centsCredited": cents}),
            text: None,
            final_path: None,
        }],
    })
}

pub(super) fn collect(db: &mut Connection, dir: &Path) -> Result<(), Error> {
    db.execute(
        "INSERT INTO collector_accounts(platform, account_id, setting) VALUES(?1, ?2, 'synthetic')",
        [REPOCKET.slug, SAMPLE_ID],
    )
    .map_err(|_| Error::Unavailable)?;
    let mut store = Store::open_with_accounts(dir).map_err(|_| Error::Unavailable)?;
    let mut desktop = Runtime::default();
    for (ago, cents) in [(2, 1000), (1, 1100), (0, 1200)] {
        let at = NOW - ago * 86_400;
        let server = run_account_batch(db, at, vec![repocket("server", cents)?], &Rates::default())
            .map_err(|_| Error::Unavailable)?;
        server.readings().next().ok_or(Error::Unavailable)?;

        let batch = desktop.run_batch(at, [repocket(DESKTOP_SOURCE, cents)?]);
        let (stream, reading) = batch.readings().next().ok_or(Error::Unavailable)?;
        write_desktop(&mut store, stream, reading, at, None).map_err(|_| Error::Unavailable)?;
    }
    store.close().map_err(|_| Error::Unavailable)?;

    let mut local = Connection::open(dir.join(DATABASE_NAME)).map_err(|_| Error::Unavailable)?;
    let outcome = push(
        &mut local,
        HEARTBEAT,
        NOW,
        || true,
        |_, body| receive(db, HEARTBEAT.client_id, &[REPOCKET.slug], NOW, body),
    )
    .map_err(|_| Error::Unavailable)?;
    match outcome {
        Outcome::Confirmed {
            imported: 3,
            skipped: 0,
            ..
        } => Ok(()),
        _ => Err(Error::Unavailable),
    }
}

#[test]
fn only_approval_links_the_streams_and_keeps_both_raw_histories() {
    use super::{Demo, SAMPLE_DB, ui};
    use rusqlite::OpenFlags;

    let mut demo = Demo::new().unwrap();
    let db = Connection::open_with_flags(
        demo.directory.path().join(SAMPLE_DB),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let check = |rules: i64| {
        let counts: (i64, i64) = db
            .query_row(
                "SELECT (SELECT count(*) FROM earnings), (SELECT count(*) FROM account_rules)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (6, rules));
        let mut query = db
            .prepare(
                "SELECT source, date, balance, daily_low FROM earnings
                 WHERE platform='repocket' AND account_id=?1 AND currency='USD' AND fx_rate_usd=1
                 ORDER BY source, date",
            )
            .unwrap();
        let mut rows = query.query([SAMPLE_ID]).unwrap();
        for source in ["sample-desktop", "server"] {
            for (date, balance) in [
                ("2024-12-30", 10.0),
                ("2024-12-31", 11.0),
                ("2025-01-01", 12.0),
            ] {
                let row = rows.next().unwrap().unwrap();
                assert_eq!(row.get::<_, String>(0).unwrap(), source);
                assert_eq!(row.get::<_, String>(1).unwrap(), date);
                assert_eq!(row.get::<_, f64>(2).unwrap(), balance);
                // Only local collection records a daily low. Imported closes omit it.
                assert_eq!(
                    row.get::<_, Option<f64>>(3).unwrap(),
                    (source == "server").then_some(balance)
                );
            }
        }
        assert!(rows.next().unwrap().is_none());
    };
    check(0);
    let rows = demo.dispatch(None).unwrap();
    let selection = ui::Selection {
        ids: rows.accounts.into_iter().map(|row| row.key).collect(),
        scope: ui::Scope::History,
    };
    let preview = demo
        .dispatch(Some(ui::Response::Preview(selection)))
        .unwrap()
        .preview
        .unwrap();
    check(0);
    demo.dispatch(Some(ui::Response::Confirm {
        key: preview.key,
        selection: preview.selection,
    }))
    .unwrap();
    check(2);
}
