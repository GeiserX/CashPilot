mod support;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use cashpilot_reading_health::{Caller, Context, demo_router};
use chrono::{DateTime, Utc};
use serde_json::json;
use tower::ServiceExt;

use support::{FLATLINES, NOW, SCORES, fixture, get};

#[tokio::test]
async fn roles_are_injected_and_reader_only_gets_scores() {
    let app = demo_router(Context::default(), || NOW.parse().unwrap(), |_| Ok(())).unwrap();
    for uri in [SCORES, FLATLINES] {
        assert_eq!(
            get(&app, uri, None, StatusCode::UNAUTHORIZED).await,
            json!({"detail": "Not authenticated"})
        );
        assert_eq!(
            get(&app, uri, Some(Caller::Fleet), StatusCode::FORBIDDEN).await,
            json!({"detail": "The fleet key only enrolls workers"})
        );
        for role in [Caller::Owner, Caller::Admin, Caller::Writer, Caller::Viewer] {
            assert_eq!(get(&app, uri, Some(role), StatusCode::OK).await, json!([]));
        }
    }
    assert_eq!(
        get(&app, SCORES, Some(Caller::Reader), StatusCode::OK).await,
        json!([])
    );
    assert_eq!(
        get(&app, FLATLINES, Some(Caller::Reader), StatusCode::FORBIDDEN).await,
        json!({"detail": "Read-only token"})
    );
}

#[tokio::test]
async fn scores_use_inclusive_clock_cutoff_group_all_instances_and_keep_unknown_events() {
    let app = fixture();
    let read = Some(Caller::Reader);
    let scores = get(&app, SCORES, read, StatusCode::OK).await;
    assert_eq!(
        scores,
        json!([
            {"slug":"alpha","name":"Alpha Service","score":69.2,"restarts":1,"crashes":1,
             "stops":1,"uptime_checks":2,"total_checks":3,"uptime_pct":66.7},
            {"slug":"beta","name":"beta","score":100.0,"restarts":0,"crashes":0,
             "stops":0,"uptime_checks":0,"total_checks":0,"uptime_pct":null},
            {"slug":"edge","name":"edge","score":95.0,"restarts":1,"crashes":0,
             "stops":0,"uptime_checks":0,"total_checks":0,"uptime_pct":null},
            {"slug":"future","name":"future","score":40.0,"restarts":0,"crashes":0,
             "stops":0,"uptime_checks":0,"total_checks":1,"uptime_pct":0.0}
        ])
    );
    let query = format!("{SCORES}?days=no&x=3&%64ays=%2B7.00");
    assert_eq!(get(&app, &query, read, StatusCode::OK).await, scores);
    let one = get(&app, &format!("{SCORES}?days=1"), read, StatusCode::OK).await;
    assert_eq!(one.as_array().unwrap().len(), 3);
    assert_eq!(one[0], scores[0]);
    let all = get(&app, &format!("{SCORES}?days=9_0"), read, StatusCode::OK).await;
    assert_eq!(all[4]["slug"], "older");
}

#[tokio::test]
async fn query_validation_and_authorization_precede_clock_and_database() {
    let app = demo_router(
        Context::default(),
        || panic!("unexpected clock read"),
        |_| Ok(()),
    )
    .unwrap();
    for input in ["0", "-1", "91", "999999999999999999999999999"] {
        let uri = format!("{SCORES}?days={input}");
        assert_eq!(
            get(&app, &uri, Some(Caller::Reader), StatusCode::BAD_REQUEST).await,
            json!({"detail":"days must be between 1 and 90"})
        );
        get(&app, &uri, None, StatusCode::UNAUTHORIZED).await;
    }
    for (raw, decoded) in [("", ""), ("1.5", "1.5"), ("a+b", "a b"), ("1__2", "1__2")] {
        let uri = format!("{SCORES}?days=7&days={raw}");
        assert_eq!(
            get(&app, &uri, None, StatusCode::UNPROCESSABLE_ENTITY).await,
            json!({"detail":[{"type":"int_parsing","loc":["query","days"],
              "msg":"Input should be a valid integer, unable to parse string as an integer","input":decoded}]})
        );
    }
    let uri = format!("{SCORES}?days={}", "1".repeat(4301));
    let error = get(&app, &uri, None, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(error["detail"][0]["type"], "int_parsing_size");
    get(&app, FLATLINES, Some(Caller::Reader), StatusCode::FORBIDDEN).await;
}

#[tokio::test]
async fn flatlines_use_account_order_native_balance_and_only_reporting_platforms() {
    let app = fixture();
    let result = get(
        &app,
        &format!("{FLATLINES}?days=invalid"),
        Some(Caller::Viewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        result,
        json!([
            {"platform":"daily","balance":101.0,"currency":"EUR","days_flat":6,"since":"2026-10-23",
             "last_increase":"2026-10-23","usual_gap_days":1,"last_recorded":"2026-10-29"},
            {"platform":"never","balance":0.0,"currency":"USD","days_flat":8,"since":"2026-10-21",
             "last_increase":null,"usual_gap_days":null,"last_recorded":"2026-10-29"},
            {"platform":"switch","balance":100.0,"currency":"PTS","days_flat":19,"since":"2026-10-10",
             "last_increase":null,"usual_gap_days":null,"last_recorded":"2026-10-29"}
        ])
    );
}

#[tokio::test]
async fn only_get_and_redirects_keep_the_query() {
    let app = fixture();
    for path in [SCORES, FLATLINES] {
        for method in ["POST", "HEAD", "OPTIONS", "DELETE"] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()["allow"], "GET");
        }
        let request = Request::get(format!("{path}/?days=1"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            response.headers()["location"].to_str().unwrap(),
            format!("{path}?days=1")
        );
    }
}

#[tokio::test]
async fn invalid_storage_returns_a_generic_error() {
    let app = demo_router(
        Context::default(),
        || NOW.parse::<DateTime<Utc>>().unwrap(),
        |db| {
            db.execute_batch(
                "DROP TABLE health_events;
            INSERT INTO earnings (platform, balance, date) VALUES ('bad', 'not-a-float', '2026-10-29')",
            )
        },
    )
    .unwrap();
    for path in [SCORES, FLATLINES] {
        assert_eq!(
            get(
                &app,
                path,
                Some(Caller::Owner),
                StatusCode::SERVICE_UNAVAILABLE
            )
            .await,
            json!({"detail":"Readings unavailable"})
        );
    }
}

#[tokio::test]
async fn clock_is_sampled_once_per_read_and_new_utc_day_excludes_stale_balances() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = AtomicUsize::new(0);
    let app = demo_router(
        support::context(),
        move || match calls.fetch_add(1, Ordering::Relaxed) {
            0 => NOW.parse().unwrap(),
            1 => "2026-10-29T10:20:31Z".parse().unwrap(),
            2 => "2026-10-30T00:00:00Z".parse().unwrap(),
            _ => panic!("extra clock read"),
        },
        |db| db.execute_batch(support::SEED),
    )
    .unwrap();
    let role = Some(Caller::Writer);
    let first = get(&app, SCORES, role, StatusCode::OK).await;
    let later = get(&app, SCORES, role, StatusCode::OK).await;
    assert_eq!(first[2]["slug"], "edge");
    assert_eq!(later[2]["slug"], "future");
    assert_eq!(get(&app, FLATLINES, role, StatusCode::OK).await, json!([]));
}

#[tokio::test]
async fn flatlines_follow_owner_account_mapping() {
    let app = demo_router(
        support::context(),
        || NOW.parse().unwrap(),
        |db| {
            // Two distinct accounts on the same source ('server'):
            // acc-a grew daily from 2026-10-10..2026-10-15, then stayed flat at 15.0 through 2026-10-29.
            // acc-b appeared on 2026-10-29 with balance 20.0.
            // Grouping raw rows by source masks acc-a's flatline as growth (15 -> 20).
            // Following account mapping keeps acc-a and acc-b separate so acc-a is flatlined.
            db.execute_batch(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
                 ('honeygain', 'server', 'acc-a', '2026-10-10', 10.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-11', 11.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-12', 12.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-13', 13.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-14', 14.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-15', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-20', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-25', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-29', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-b', '2026-10-29', 20.0, 'USD');",
            )
        },
    )
    .unwrap();
    let flat = get(&app, FLATLINES, Some(Caller::Writer), StatusCode::OK).await;
    let list = flat.as_array().expect("flatlines array");
    assert!(
        list.iter().any(|row| row["platform"] == "honeygain"),
        "expected honeygain to be reported flatlined when acc-a is quiet, got: {flat}"
    );
}

#[tokio::test]
async fn flatlines_respect_mapping_rule_end_date() {
    let app = demo_router(
        support::context(),
        || NOW.parse().unwrap(),
        |db| {
            // acc-a (source='server') is mapped to 'group-1' from 2026-10-01 and remapped to
            // 'group-2' from 2026-10-20 (so its 'group-1' interval has until = '2026-10-20').
            // acc-b (source='desktop') stays in 'group-1' and grows 10.0 (Oct 20) -> 15.0 (Oct 29).
            // With `until` respected, group-1 grew on Oct 29 so honeygain is NOT flatlined.
            // If `until` were ignored, acc-a (server, 15.0) would shadow acc-b (desktop, 10.0)
            // on Oct 20 in group-1, making group-1 look flat (15 -> 15 -> 15) and falsely flatlining honeygain.
            db.execute_batch(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency) VALUES
                 ('honeygain', 'server', 'acc-a', '2026-10-10', 10.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-11', 11.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-12', 12.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-13', 13.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-14', 14.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-15', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-20', 15.0, 'USD'),
                 ('honeygain', 'server', 'acc-a', '2026-10-29', 15.0, 'USD'),
                 ('honeygain', 'desktop', 'acc-b', '2026-10-20', 10.0, 'USD'),
                 ('honeygain', 'desktop', 'acc-b', '2026-10-29', 15.0, 'USD');",
            )?;
            let stream_a: String = db.query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND account_id='acc-a'",
                [],
                |r| r.get(0),
            )?;
            let stream_b: String = db.query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND account_id='acc-b'",
                [],
                |r| r.get(0),
            )?;
            db.execute(
                "INSERT INTO account_rules (stream, effective, canonical) VALUES
                 (?1, '2026-10-01', 'group-1'),
                 (?1, '2026-10-20', 'group-2'),
                 (?2, '2026-10-01', 'group-1')",
                rusqlite::params![stream_a, stream_b],
            )?;
            Ok(())
        },
    )
    .unwrap();
    let flat = get(&app, FLATLINES, Some(Caller::Writer), StatusCode::OK).await;
    assert_eq!(
        flat,
        json!([]),
        "group-1 grew 10 -> 15 on 2026-10-29 once acc-a left it at 2026-10-20, so honeygain must not flatline"
    );
}

#[tokio::test]
async fn flatlines_report_the_balance_of_the_last_canonical_series() {
    let app = demo_router(
        support::context(),
        || NOW.parse().unwrap(),
        |db| {
            // `server` and `z` are one account (group-2, 20.0) and `worker` is another (group-1,
            // 10.0). 3.x sorts by the canonical series, so group-2 supplies the balance. Sorting
            // by the sampler would put `worker` last and report 10.0.
            for (source, account, group, top) in [
                ("server", "acc-a", "group-2", 20.0),
                ("z", "acc-b", "group-2", 20.0),
                ("worker", "acc-c", "group-1", 10.0),
            ] {
                for (day, below) in [
                    ("10", 5.0),
                    ("11", 4.0),
                    ("12", 3.0),
                    ("13", 2.0),
                    ("14", 1.0),
                    ("15", 0.0),
                    ("20", 0.0),
                    ("25", 0.0),
                    ("29", 0.0),
                ] {
                    db.execute(
                        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                         VALUES ('honeygain', ?1, ?2, '2026-10-' || ?3, ?4, 'USD')",
                        rusqlite::params![source, account, day, top - below],
                    )?;
                }
                db.execute(
                    "INSERT INTO account_rules (stream, effective, canonical)
                     SELECT id, '2026-10-01', ?1 FROM source_accounts
                     WHERE platform = 'honeygain' AND account_id = ?2",
                    [group, account],
                )?;
            }
            Ok(())
        },
    )
    .unwrap();
    let flat = get(&app, FLATLINES, Some(Caller::Writer), StatusCode::OK).await;
    let row = flat
        .as_array()
        .and_then(|list| list.iter().find(|row| row["platform"] == "honeygain"))
        .unwrap_or_else(|| panic!("honeygain is flat, got: {flat}"));
    assert_eq!(row["balance"], 20.0, "{flat}");
}
