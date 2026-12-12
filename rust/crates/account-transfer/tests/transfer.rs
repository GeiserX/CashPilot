use cashpilot_account_decisions::{Caller, Scope, Selection, Service as Decisions};
use cashpilot_account_transfer::{Error, Heartbeat, Outcome, push, receive};
use cashpilot_dashboard::Status;
use cashpilot_dashboard_store::{Database, Service, dashboard};
use cashpilot_pricing::Rates;
use cashpilot_store_desktop::{self as desktop, DATABASE_NAME};
use cashpilot_store_server::{self as server, CredentialMigration::SkipForCompatibility};
use rusqlite::{Connection, OpenFlags, params, types::FromSql};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const NOW: i64 = 1_735_689_600; // 2025-01-01 UTC
const ID: &str = "0faeca01-0000-4000-8000-000000000001";
const CATALOG: &[&str] = &["repocket", "anyone"];
const READY: Heartbeat<'static> = Heartbeat {
    target: "  https://example.invalid/// ",
    client_id: "desktop",
    sent_worker_key: true,
    received_worker_key: false,
    earnings_account_ids: true,
};

fn client() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join(DATABASE_NAME);
    desktop::migrate(&path).unwrap();
    let mut db = Connection::open(path).unwrap();
    cashpilot_desktop_accounts::upgrade(&mut db).unwrap();
    (dir, db)
}

fn host() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    server::migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(path).unwrap();
    cashpilot_account_schema::upgrade(&mut db).unwrap();
    (dir, db)
}

fn scalar<T: FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn close(db: &Connection, date: &str, amount: f64) {
    db.execute(
        "INSERT INTO earnings(platform, account_id, balance, currency, created_at, pool_address_hash)
         VALUES('repocket', ?1, ?2, ' USD ', ?3, 'private')",
        params![ID, amount, date],
    ).unwrap();
}

fn checkpoint(db: &Connection) -> i64 {
    scalar(
        db,
        "SELECT coalesce(max(through_id),0) FROM earnings_imports",
    )
}

#[test]
fn only_confirmed_capable_heartbeats_send_and_only_tagged_closes_cross() {
    let (dir, mut local) = client();
    let (_server_dir, mut remote) = host();
    local
        .execute_batch(
            "INSERT INTO earnings(platform,balance,currency,created_at)
         VALUES('repocket',99,'USD','2025-01-01')",
        )
        .unwrap();
    close(&local, "2023-01-01", 77.0);
    close(&local, "2025-01-01", 10.0);
    close(&local, "2025-01-01", 11.0);
    local
        .execute(
            "INSERT INTO earnings(platform,account_id,balance,currency,created_at,fx_rate_usd)
         VALUES('anyone',?1,8,'ANYONE','2024-12-31',0.25)",
            [ID],
        )
        .unwrap();
    for (sent, received, capable) in [
        (false, false, true),
        (false, true, true),
        (true, true, true),
        (true, false, false),
    ] {
        let heartbeat = Heartbeat {
            sent_worker_key: sent,
            received_worker_key: received,
            earnings_account_ids: capable,
            ..READY
        };
        assert_eq!(
            push(&mut local, heartbeat, NOW, || true, |_, _| panic!()).unwrap(),
            Outcome::Ineligible
        );
    }
    assert_eq!(checkpoint(&local), 0);

    let writer = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    let result = push(&mut local, READY, NOW, || true, |endpoint, body| {
        assert_eq!(endpoint, "https://example.invalid/api/workers/earnings-import");
        assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), json!({
            "client_id": "desktop", "readings": [
                {"account_id":ID,"slug":"anyone","balance":8.0,"date":"2024-12-31","currency":"ANYONE","fx_rate_usd":0.25},
                {"account_id":ID,"slug":"repocket","balance":11.0,"date":"2025-01-01","currency":"USD"}
            ]
        }));
        // This new close must survive the acknowledgement of the earlier snapshot.
        close(&writer, "2025-01-01", 12.0);
        receive(&mut remote, "desktop", CATALOG, NOW, body)
    }).unwrap();
    assert_eq!(
        result,
        Outcome::Confirmed {
            through: 5,
            imported: 2,
            skipped: 0
        }
    );
    drop(writer);
    drop(local);
    let mut local = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    assert_eq!(
        scalar::<f64>(&local, "SELECT balance FROM earnings WHERE account_id=''"),
        99.0
    );
    let normalized = Heartbeat {
        target: "https://example.invalid",
        ..READY
    };
    let result = push(
        &mut local,
        normalized,
        NOW,
        || true,
        |_, body| receive(&mut remote, "desktop", CATALOG, NOW, body),
    )
    .unwrap();
    assert_eq!(
        result,
        Outcome::Confirmed {
            through: 6,
            imported: 1,
            skipped: 0
        }
    );
    assert_eq!(
        scalar::<i64>(
            &remote,
            "SELECT count(*) FROM earnings WHERE source='desktop'"
        ),
        2
    );
    assert_eq!(
        scalar::<f64>(
            &remote,
            "SELECT balance FROM earnings WHERE platform='repocket'"
        ),
        12.0
    );
    assert_eq!(
        scalar::<f64>(
            &remote,
            "SELECT fx_rate_usd FROM earnings WHERE platform='anyone'"
        ),
        0.25
    );
    assert_eq!(
        push(&mut local, READY, NOW, || true, |_, _| panic!()).unwrap(),
        Outcome::CaughtUp
    );
}

#[test]
fn lost_second_reply_replays_committed_chunks_without_duplicate_streams() {
    let (dir, mut local) = client();
    let (_server_dir, mut remote) = host();
    local
        .execute_batch(
            "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<1001)
         INSERT INTO earnings(platform,account_id,balance,currency,created_at)
         SELECT 'repocket',printf('ace00000-0000-4000-8000-%012x',i),i,'USD','2025-01-01' FROM ids",
        )
        .unwrap();
    let mut requests = Vec::new();
    let failed = push(
        &mut local,
        READY,
        NOW,
        || true,
        |_, body| {
            requests.push(body.to_vec());
            let reply = receive(&mut remote, "desktop", CATALOG, NOW, body)?;
            if requests.len() == 2 {
                return Err(Error::Transport);
            }
            Ok(reply)
        },
    );
    assert!(matches!(failed, Err(Error::Transport)));
    assert_eq!(checkpoint(&local), 0);
    assert_eq!(
        scalar::<i64>(&remote, "SELECT count(*) FROM earnings"),
        1001
    );
    drop(local);

    let mut local = Connection::open(dir.path().join(DATABASE_NAME)).unwrap();
    let mut replay = requests.iter();
    let mut sizes = Vec::new();
    let result = push(
        &mut local,
        READY,
        NOW,
        || true,
        |_, body| {
            assert_eq!(body, replay.next().unwrap().as_slice());
            let request: Value = serde_json::from_slice(body).unwrap();
            sizes.push(request["readings"].as_array().unwrap().len());
            receive(&mut remote, "desktop", CATALOG, NOW + 1, body)
        },
    )
    .unwrap();
    assert_eq!(sizes, [1000, 1]);
    assert_eq!(
        result,
        Outcome::Confirmed {
            through: 1001,
            imported: 1001,
            skipped: 0
        }
    );
    assert_eq!(checkpoint(&local), 1001);
    assert_eq!(
        scalar::<i64>(&remote, "SELECT count(*) FROM earnings"),
        1001
    );
    assert_eq!(
        scalar::<i64>(&remote, "SELECT count(*) FROM source_accounts"),
        1001
    );
}

#[test]
fn incomplete_replies_and_pairing_changes_leave_the_previous_bound_intact() {
    let (_dir, mut db) = client();
    close(&db, "2024-12-30", 10.0);
    push(
        &mut db,
        READY,
        NOW,
        || true,
        |_, _| Ok(br#"{"status":"ok","imported":1}"#.to_vec()),
    )
    .unwrap();
    close(&db, "2024-12-31", 11.0);
    close(&db, "2025-01-01", 12.0);
    for reply in [
        r#"{"status":"ok","imported":1}"#,
        r#"{"status":"ok","imported":1,"skipped":["other"]}"#,
        r#"{"status":"ok","imported":3}"#,
        r#"{"status":"error","imported":2}"#,
        r#"{"status":"ok","imported":2,"skipped":["repocket"]}"#,
        "malformed",
    ] {
        let result = push(
            &mut db,
            READY,
            NOW,
            || true,
            |_, _| Ok(reply.as_bytes().to_vec()),
        );
        assert!(matches!(
            result,
            Err(Error::Incomplete | Error::InvalidResponse)
        ));
        assert_eq!(checkpoint(&db), 1);
    }
    let current = std::cell::Cell::new(true);
    let result = push(
        &mut db,
        READY,
        NOW,
        || current.get(),
        |_, _| {
            current.set(false);
            Ok(br#"{"status":"ok","imported":2}"#.to_vec())
        },
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(checkpoint(&db), 1);
}

#[test]
fn explicit_catalog_skips_account_for_each_day() {
    let (_dir, mut db) = client();
    let (_server_dir, mut remote) = host();
    close(&db, "2024-12-31", 11.0);
    close(&db, "2025-01-01", 12.0);
    let result = push(
        &mut db,
        READY,
        NOW,
        || true,
        |_, body| {
            let reply = receive(&mut remote, "desktop", &[], NOW, body)?;
            assert_eq!(
                serde_json::from_slice::<Value>(&reply).unwrap(),
                json!({"status":"ok","imported":0,"skipped":["repocket"],"source":"desktop"})
            );
            Ok(reply)
        },
    )
    .unwrap();
    assert_eq!(
        result,
        Outcome::Confirmed {
            through: 2,
            imported: 0,
            skipped: 2
        }
    );
    assert_eq!(scalar::<i64>(&remote, "SELECT count(*) FROM earnings"), 0);
}

#[test]
fn server_rejects_source_fields_and_keeps_legacy_balances_unassigned() {
    let (_dir, mut db) = host();
    let row = json!({"slug":"repocket","balance":99.0,"date":"2025-01-01"});
    let mut payload = json!({"client_id":"untrusted", "readings":[row]});
    let import = |db: &mut Connection, payload: &Value| {
        receive(
            db,
            "trusted",
            CATALOG,
            NOW,
            &serde_json::to_vec(payload).unwrap(),
        )
    };
    assert!(matches!(
        import(&mut db, &payload),
        Err(Error::InvalidRequest)
    ));
    payload["client_id"] = json!("trusted");
    import(&mut db, &payload).unwrap();
    payload["readings"][0]["account_id"] = json!(ID);
    payload["readings"][0]["balance"] = json!(10.0);
    import(&mut db, &payload).unwrap();
    payload["readings"][0]["source"] = json!("server");
    assert!(matches!(
        import(&mut db, &payload),
        Err(Error::InvalidRequest)
    ));
    payload["readings"][0]
        .as_object_mut()
        .unwrap()
        .remove("source");
    payload["source"] = json!("other");
    assert!(matches!(
        import(&mut db, &payload),
        Err(Error::InvalidRequest)
    ));
    assert!(matches!(
        import(
            &mut db,
            &json!({"client_id":"trusted","readings":vec![row;2001]})
        ),
        Err(Error::InvalidRequest)
    ));
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 2);
    assert_eq!(
        scalar::<f64>(
            &db,
            "SELECT balance FROM earnings WHERE source='trusted' AND account_id=''"
        ),
        99.0
    );
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM account_rules"), 0);
}

// The approved ledger must drive every projection, including the completed
// month's CSV. Recreate all outputs on a fresh read before and after consent.
async fn check_reports(ledger: &cashpilot_earnings::Ledger, held: f64, gained: f64) {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use cashpilot_earnings_api::{Context, Snapshot, demo_router};
    use cashpilot_income_export::{Provider, Request as Export, Service as ExportService};
    use std::sync::Arc;
    use tower::ServiceExt;
    let today = NOW / 86_400;
    let snapshot =
        Arc::new(Snapshot::from_ledger(ledger, &["repocket"], today, Context::default()).unwrap());
    let app = demo_router(move || Some(snapshot.clone()), || NOW);
    let get = async |path: &str| {
        let request = Request::get(format!("/api/earnings/{path}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let data = to_bytes(response.into_body(), 65536).await.unwrap();
        serde_json::from_slice::<Value>(&data).unwrap()
    };
    let summary = get("summary").await;
    assert_eq!(summary["total"], held);
    assert_eq!(summary["latest_reading"], "2024-12-31");
    let daily = get("daily?days=4").await;
    assert_eq!(
        daily
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["amount"].as_f64().unwrap())
            .sum::<f64>(),
        gained
    );
    let breakdown = get("breakdown").await;
    assert_eq!(breakdown.as_array().unwrap().len(), 1);
    assert_eq!(breakdown[0]["balance"], held);
    assert_eq!(breakdown[0]["last_updated"], "2024-12-31");
    let history = get("history?period=all").await;
    assert_eq!(history.as_array().unwrap().len(), 3);
    assert_eq!(history[0]["balance"], held);

    let report = ledger.report("repocket", today);
    let provider = Provider {
        service: ExportService {
            slug: "repocket",
            category: "bandwidth",
            pool: false,
        },
        report: &report,
    };
    let csv = Export::server("2024-12-01", "2024-12-31", "USD", "koinly-accrual", today)
        .unwrap()
        .build(&[provider], &[], |_, _, _| panic!("USD requires no lookup"))
        .unwrap()
        .chunks
        .concat();
    assert_eq!(csv.lines().count(), 2);
    assert!(csv.contains(&format!(",,,{gained},USD,,,{gained},USD,")));
}

#[tokio::test]
async fn identical_local_ids_remain_separate_until_owner_approval_survives_reopen() {
    let (dir, mut remote) = host();
    for source in ["worker-a", "worker-b"] {
        let (_local_dir, mut local) = client();
        close(&local, "2024-12-29", 10.0);
        close(&local, "2024-12-30", 11.0);
        close(&local, "2024-12-31", 12.0);
        push(
            &mut local,
            Heartbeat {
                client_id: source,
                ..READY
            },
            NOW,
            || true,
            |_, body| receive(&mut remote, source, CATALOG, NOW, body),
        )
        .unwrap();
    }
    drop(remote);
    let path = dir.path().join("server.db");
    let check = async |held, gained| {
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let view = dashboard(
            Database::Server {
                db: &db,
                fiat_updated: Some(NOW),
                crypto_updated: Some(NOW),
            },
            &[Service {
                slug: "repocket",
                name: "Repocket",
                status: Status::Running,
            }],
            &Rates::default(),
            NOW,
        )
        .unwrap();
        assert_eq!(view.services[0].balance, Some(held));
        assert_eq!(view.summary.unwrap().total, Some(held));
        let ledger = cashpilot_account_history::load(&db).unwrap();
        assert_eq!(
            ledger.report("repocket", NOW / 86_400).total.accrued_usd,
            Some(gained)
        );
        assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 6);
        drop(db);
        check_reports(&ledger, held, gained).await;
    };
    check(24.0, 4.0).await;
    {
        let mut db = Connection::open(&path).unwrap();
        let mut decisions = Decisions::new(&mut db, || NOW);
        let owner = Caller::Owner(1);
        let accounts = decisions.accounts(owner).unwrap();
        assert_eq!(accounts.len(), 2);
        assert!(
            accounts
                .iter()
                .all(|a| a.account_id.as_deref() == Some(ID) && a.canonical_id.is_none())
        );
        let selection = Selection {
            ids: accounts.into_iter().map(|a| a.id).collect(),
            scope: Scope::History,
        };
        let mut proposal = decisions.preview(owner, &selection).unwrap();
        assert_eq!(proposal.review().before.accrued_usd, Some(4.0));
        assert_eq!(proposal.review().after.accrued_usd, Some(2.0));
        check(24.0, 4.0).await;
        decisions
            .confirm(owner, &selection, &mut proposal, true)
            .unwrap();
    }
    check(12.0, 2.0).await;
}

#[test]
fn server_refusal_and_checkpoint_write_failure_both_allow_replay() {
    let (_dir, mut local) = client();
    let (_server_dir, mut remote) = host();
    close(&local, "2025-01-01", 12.0);
    let mut attempt = |db: &mut Connection, source: &str| {
        push(
            db,
            Heartbeat {
                client_id: source,
                ..READY
            },
            NOW,
            || true,
            |_, body| receive(&mut remote, source, CATALOG, NOW, body),
        )
    };
    assert!(matches!(
        attempt(&mut local, "server"),
        Err(Error::InvalidRequest)
    ));
    assert_eq!(checkpoint(&local), 0);
    local.execute_batch("PRAGMA query_only=ON").unwrap();
    assert!(matches!(
        attempt(&mut local, "worker-a"),
        Err(Error::Desktop(_))
    ));
    assert_eq!(checkpoint(&local), 0);
    local.execute_batch("PRAGMA query_only=OFF").unwrap();
    attempt(&mut local, "worker-a").unwrap();
    assert_eq!(checkpoint(&local), 1);
    assert_eq!(scalar::<i64>(&remote, "SELECT count(*) FROM earnings"), 1);
}

#[test]
fn import_validates_every_row_before_filtering_and_sorts_skipped_slugs() {
    let (_dir, mut db) = host();
    let row = |slug: &str| json!({"slug":slug,"date":" 2025-01-01 ","balance":2.0});
    let mut payload = json!({"client_id":" desktop ","readings":[row(" anyone "),row("z"),row(" "),row("a"),row("z")]});
    let import = |db: &mut Connection, input: &Value| {
        receive(
            db,
            "desktop",
            CATALOG,
            NOW,
            &serde_json::to_vec(input).unwrap(),
        )
    };
    for invalid in [
        json!({"account_id":null}),
        json!({"account_id":"bad"}),
        json!({"date":"2025-01-02"}),
    ] {
        let mut broken = payload.clone();
        broken["readings"][1]
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(matches!(
            import(&mut db, &broken),
            Err(Error::InvalidRequest)
        ));
    }
    assert_eq!(scalar::<i64>(&db, "SELECT count(*) FROM earnings"), 0);
    let reply: Value = serde_json::from_slice(&import(&mut db, &payload).unwrap()).unwrap();
    assert_eq!(
        reply,
        json!({"source":"desktop","status":"ok","imported":1,"skipped":["(blank)","a","z"]})
    );
    assert_eq!(
        scalar::<String>(&db, "SELECT currency FROM earnings WHERE platform='anyone'"),
        "USD"
    );
    payload.as_object_mut().unwrap().remove("readings");
    assert!(import(&mut db, &payload).is_ok());
}
