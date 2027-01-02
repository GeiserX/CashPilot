//! Tower ports of the CashPilot c3c833f4 and 254ec12 route and SQLite oracles.
//! All timestamps are synthetic. Day 0 is 1970-01-01 UTC.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_earnings::{Reading, Stream};
use cashpilot_earnings_api::{Context, Service, Snapshot, SnapshotError, demo_router};
use cashpilot_payouts::{Cashout, Payout, Tier};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use tower::ServiceExt;

type Row = (Stream, Reading);

fn close(slug: &str, day: i64, balance: f64, currency: &str, rate: Option<f64>) -> Row {
    (
        Stream::new(slug, "server", None).unwrap(),
        Reading {
            day,
            balance,
            currency: currency.into(),
            earned: None,
            fx_rate_usd: rate,
        },
    )
}

fn usd(slug: &str, day: i64, balance: f64) -> Row {
    close(slug, day, balance, "USD", None)
}

fn app(rows: &[Row], context: Context<'_>) -> Router {
    let snapshot = Arc::new(Snapshot::new(rows, context).unwrap());
    demo_router(move || Some(snapshot.clone()), || 0)
}

async fn get(app: &Router, route: &str, status: u16) -> Value {
    let request = Request::get(format!("/api/earnings/{route}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), status, "{route}");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

// tests/test_beads_batch_19.py, tests/web/earnings_age.test.ts, test_lifetime_earned.py.
#[tokio::test]
async fn empty_unknown_and_measured_zero_are_distinct() {
    let empty = app(&[], Context::default());
    assert_eq!(
        get(&empty, "summary", 200).await,
        json!({
            "total":0.0, "today":0.0, "month":0.0, "today_change":0.0, "month_change":null,
            "total_bonus":0.0, "total_adjusted":0.0, "active_services":null,
            "has_readings":false, "latest_reading":null, "unpriced_platforms":[],
            "paid_out":null, "earned_all_time":null, "unpriced_payouts":0
        })
    );
    for path in ["history", "breakdown"] {
        assert_eq!(get(&empty, path, 200).await, json!([]));
    }
    let chart = get(&empty, "daily", 200).await;
    assert_eq!(chart.as_array().unwrap().len(), 7);
    assert_eq!(chart[0], json!({"amount":0.0,"date":"Dec 26"}));
    assert_eq!(chart[6], json!({"amount":0.0,"date":"Jan 01"}));

    let observed = app(
        &[usd("zero", -1, 0.0)],
        Context {
            active_services: Some(0),
            payouts: Some(&[]),
            ..Default::default()
        },
    );
    let result = get(&observed, "summary", 200).await;
    assert_eq!(result["has_readings"], true);
    assert_eq!(result["latest_reading"], "1969-12-31");
    assert_eq!(result["active_services"], 0);
    assert_eq!(result["paid_out"], 0.0);
    assert_eq!(result["earned_all_time"], 0.0);
}

// tests/test_dashboard_currency.py, test_summary_bonus.py, test_lifetime_earned.py.
// Cached quotes value holdings. Daily chart deltas use recorded closing rates.
#[tokio::test]
async fn summary_prices_clamps_and_counts_omissions() {
    let rows = [
        usd("cash", -2, 0.0),
        usd("cash", -1, 2.0),
        usd("cash", 0, 3.0),
        close("token", -1, 10.0, "TOK", Some(2.0)),
        close("token", 0, 14.0, "TOK", Some(0.5)),
        close("fallback", 0, 10.0, "OLD", Some(0.25)),
        close("z", 0, 20.0, "Z", Some(-1.0)),
        close("a", 0, 20.0, "A", None),
        close("points", 0, 400.0, "GRASS", None),
    ];
    let mut context = Context {
        active_services: Some(2),
        ..Default::default()
    };
    context.rates.crypto_usd.insert("TOK".into(), 1.0);
    for (slug, bonus) in [
        ("cash", "10"),
        ("token", "4"),
        ("fallback", "2"),
        ("z", "bad"),
    ] {
        context.services.insert(
            slug.to_owned(),
            Service {
                signup_bonus: Some(bonus),
                ..Default::default()
            },
        );
    }
    let payouts = [
        Payout {
            currency: "USD",
            amount: 5.0,
            fx_rate_usd: None,
            confirmed: true,
        },
        Payout {
            currency: "TOK",
            amount: 1.0,
            fx_rate_usd: None,
            confirmed: true,
        },
        Payout {
            currency: "USD",
            amount: 30.0,
            fx_rate_usd: None,
            confirmed: false,
        },
    ];
    context.payouts = Some(&payouts);
    let app = app(&rows, context);
    assert_eq!(
        get(&app, "summary", 200).await,
        json!({
            "total":19.5, "today":3.0, "month":3.0, "today_change":50.0, "month_change":null,
            "total_bonus":14.5, "total_adjusted":12.0, "active_services":2,
            "has_readings":true, "latest_reading":"1970-01-01", "unpriced_platforms":["a","z"],
            "paid_out":5.0, "earned_all_time":17.0, "unpriced_payouts":1
        })
    );
    assert_eq!(
        get(&app, "daily?days=2", 200).await,
        json!([
            {"date":"Dec 31","amount":2.0}, {"date":"Jan 01","amount":3.0}
        ])
    );
}

// app/database.py::_EarnedSteps and tests/test_mysterium_node_balance.py.
#[tokio::test]
async fn daily_keeps_source_baselines_and_resets_after_missing_prices() {
    let mut rows = [
        usd("multi", -1, 12.0),
        usd("multi", 0, 1.0),
        usd("multi", -1, 3.0),
        usd("multi", 0, 6.0),
        close("token", -2, 10.0, "TOK", Some(1.0)),
        close("token", -1, 20.0, "TOK", None),
        close("token", 0, 30.0, "TOK", Some(1.0)),
        usd("node", -1, 8.0),
        usd("node", 0, 1.0),
    ];
    for row in &mut rows[2..4] {
        row.0 = Stream::new("multi", "other", None).unwrap();
    }
    rows[7].1.earned = Some(8.0);
    rows[8].1.earned = Some(10.0);
    let app = app(&rows, Context::default());
    let summary = get(&app, "summary", 200).await;
    assert_eq!(summary["today"], 5.0);
    assert_eq!(summary["total"], 38.0);
    assert_eq!(summary["total_adjusted"], 37.0);
    assert_eq!(
        get(&app, "daily?days=1", 200).await,
        json!([{"date":"Jan 01","amount":5.0}])
    );
    let breakdown = get(&app, "breakdown", 200).await;
    let deltas: Vec<_> = breakdown
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["platform"] == "multi")
        .map(|v| v["delta"].as_f64().unwrap())
        .collect();
    assert_eq!(deltas, [3.0, -6.0, -2.0, -11.0]);

    for path in ["history", "history?period=all"] {
        let history = get(&app, path, 200).await;
        let balances: Vec<_> = history
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["platform"] == "multi")
            .map(|v| v["balance"].as_f64().unwrap())
            .collect();
        assert_eq!(balances, [6.0, 1.0, 3.0, 12.0]);
    }
}

// tests/test_eligibility.py and test_beads_batch_17.py.
#[tokio::test]
async fn breakdown_uses_raw_balance_declared_and_comparable_units_and_native_precision() {
    let rows = [
        close("coin", -1, 0.01598128, "BTC", None),
        close("coin", 0, 0.01599128, "BTC", None),
        usd("example", -1, 7.5),
        usd("example", 0, 10.0),
        usd("tier", 0, 3.0),
        usd("later", 0, 2.0),
    ];
    let mut context = Context::default();
    context.rates.crypto_usd.insert("TOK".into(), 0.25);
    context.services.insert(
        "example".into(),
        Service {
            name: Some("Example"),
            signup_bonus: Some("8"),
            cashout: Some(Cashout {
                currency: "TOK",
                min_amount: Some(20.0),
                min_exclusive: true,
                ..Default::default()
            }),
            method: Some("api"),
            dashboard_url: "https://example.invalid/desk?a=1&b=2",
            notes: "Weekly",
            ..Default::default()
        },
    );
    for (slug, tier) in [("tier", Tier::FirstOrUnknown), ("later", Tier::AfterFirst)] {
        context.services.insert(
            slug.into(),
            Service {
                tier,
                cashout: Some(Cashout {
                    min_amount: Some(4.0),
                    min_after_first: Some(2.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }
    let data = get(&app(&rows, context), "breakdown", 200).await;
    assert_eq!(
        data[0],
        json!({
            "platform":"example","name":"Example","balance":10.0,"balance_adjusted":2.0,
            "signup_bonus":8.0,"currency":"USD","last_updated":"1970-01-01","delta":2.5,
            "cashout":{"eligible":true,"min_amount":20.0,"min_amount_exclusive":true,
            "min_amount_comparable":5.0,"min_amount_currency":"TOK","method":"api",
            "dashboard_url":"https://example.invalid/desk?a=1&b=2","notes":"Weekly"}
        })
    );
    assert!(data[1]["cashout"]["eligible"].is_null());
    assert_eq!(data[2]["cashout"]["eligible"], true);
    assert_eq!(data[2]["cashout"]["min_amount"], 2.0);
    assert_eq!(data[3]["name"], "coin");
    assert_eq!(data[3]["balance"], 0.01599128);
    assert_eq!(data[3]["delta"], 0.00001);
    assert_eq!(data[3]["cashout"]["eligible"], false);
    assert_eq!(data[3]["cashout"]["method"], "redirect");
}

// app/database.py::get_earnings_history selects >= UTC today minus N days.
#[tokio::test]
async fn history_is_inclusive_and_ordered_and_clock_is_sampled_per_request() {
    let rows = [
        usd("z", 0, 1.0),
        usd("a", -7, 3.0),
        usd("a", 0, 2.0),
        usd("a", -8, 4.0),
        usd("a", -30, 5.0),
        usd("a", -31, 6.0),
        usd("a", -365, 7.0),
        usd("a", -366, 8.0),
    ];
    let snapshot = Arc::new(Snapshot::new(&rows, Context::default()).unwrap());
    let now = Arc::new(AtomicI64::new(86_399));
    let clock = now.clone();
    let app = demo_router(
        move || Some(snapshot.clone()),
        move || clock.load(Ordering::Relaxed),
    );
    let week = json!([
        {"date":"1970-01-01","platform":"a","currency":"USD","balance":2.0},
        {"date":"1970-01-01","platform":"z","currency":"USD","balance":1.0},
        {"date":"1969-12-25","platform":"a","currency":"USD","balance":3.0}
    ]);
    assert_eq!(get(&app, "history", 200).await, week);
    assert_eq!(get(&app, "history?period=week", 200).await, week);
    for (period, count) in [("month", 5), ("year", 7), ("all", 8)] {
        let result = get(&app, &format!("history?period={period}"), 200).await;
        assert_eq!(result.as_array().unwrap().len(), count);
    }
    now.store(86_400, Ordering::Relaxed);
    assert_eq!(get(&app, "history", 200).await.as_array().unwrap().len(), 2);
    now.store(-1, Ordering::Relaxed);
    assert_eq!(get(&app, "daily?days=1", 200).await[0]["date"], "Dec 31");
}

#[tokio::test]
async fn history_all_keeps_only_the_newest_fifty_thousand() {
    let rows: Vec<_> = (0_i64..=50_000)
        .map(|n| usd("series", -n, n as f64))
        .collect();
    let result = get(&app(&rows, Context::default()), "history?period=all", 200).await;
    assert_eq!(result.as_array().unwrap().len(), 50_000);
    assert_eq!(result[0]["balance"], 0.0);
    assert_eq!(result[49_999]["balance"], 49_999.0);
}

// tests/test_main_routes.py and app/main.py::_validation_error_handler.
#[tokio::test]
async fn invalid_queries_are_rejected_before_observation() {
    let missing = demo_router(|| None, || panic!("unavailable snapshot"));
    for invalid in ["0", "-1", "366", "1000000000000000000000"] {
        assert_eq!(
            get(&missing, &format!("daily?days={invalid}"), 400).await,
            json!({"detail":"days must be between 1 and 365"})
        );
    }
    for invalid in ["", "abc", "2.5"] {
        assert_eq!(
            get(&missing, &format!("daily?days={invalid}"), 422).await,
            json!({"detail":[{"type":"int_parsing","loc":["query","days"],
                "msg":"Input should be a valid integer, unable to parse string as an integer","input":invalid}]})
        );
    }
    assert_eq!(
        get(&missing, "history?period=Week", 400).await,
        json!({"detail":"period must be week, month, year, or all"})
    );
    assert_eq!(
        get(&missing, "summary", 503).await,
        json!({"status":"unavailable"})
    );
    let app = app(&[], Context::default());
    for (query, count) in [
        ("days=365", 365),
        ("days=no&%64ays=%2B2.0", 2),
        ("other=10", 7),
    ] {
        assert_eq!(
            get(&app, &format!("daily?{query}"), 200)
                .await
                .as_array()
                .unwrap()
                .len(),
            count
        );
    }
}

#[tokio::test]
async fn only_the_four_get_routes_are_exposed() {
    let app = demo_router(|| panic!("unexpected observation"), || 0);
    for route in ["summary", "daily", "history", "breakdown"] {
        for method in ["POST", "HEAD"] {
            let request = Request::builder()
                .method(method)
                .uri(format!("/api/earnings/{route}"))
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[header::ALLOW], "GET");
        }
    }
    let request = Request::get("/api/earnings/daily/?days=1")
        .body(Body::empty())
        .unwrap();
    let redirect = app.clone().oneshot(request).await.unwrap();
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redirect.headers()[header::LOCATION],
        "/api/earnings/daily?days=1"
    );
    let request = Request::get("/api/earnings").body(Body::empty()).unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[test]
fn inconsistent_or_nonlegacy_snapshots_are_rejected() {
    let mut row = usd("a", 0, 1.0);
    assert_eq!(
        Snapshot::new(&[row.clone(), row.clone()], Context::default()).err(),
        Some(SnapshotError::DuplicateClose)
    );
    row.1.day = i64::MAX;
    assert_eq!(
        Snapshot::new(std::slice::from_ref(&row), Context::default()).err(),
        Some(SnapshotError::InvalidDate)
    );
    row.1.day = 0;
    row.1.balance = f64::NAN;
    assert_eq!(
        Snapshot::new(std::slice::from_ref(&row), Context::default()).err(),
        Some(SnapshotError::InvalidReading)
    );
    row.0 = Stream::new("a", "server", Some("01234567-89ab-4cde-8123-456789abcdef")).unwrap();
    assert_eq!(
        Snapshot::new(&[row], Context::default()).err(),
        Some(SnapshotError::TaggedAccount)
    );
}

// CashPilot 254ec12, tests/test_account_mapping.py and the four earnings views.
mod v22 {
    use super::*;
    use cashpilot_earnings::{Ledger, Scope, Selection};

    fn account(source: &str) -> Stream {
        // The same local ID on two sources does not link their accounts.
        Stream::new("node", source, Some("01234567-89ab-4cde-8123-456789abcdef")).unwrap()
    }

    fn report(ledger: &Ledger, context: Context<'_>) -> Router {
        let snapshot = Arc::new(
            Snapshot::from_ledger(ledger, &["node", "absent", "node"], 2, context).unwrap(),
        );
        // The supplied report day, January 3, anchors every window.
        demo_router(move || Some(snapshot.clone()), || 40 * 86_400)
    }

    fn context() -> Context<'static> {
        let mut context = Context {
            payouts: Some(&[]),
            ..Default::default()
        };
        context.services.insert(
            "node".into(),
            Service {
                signup_bonus: Some("2"),
                cashout: Some(Cashout {
                    min_amount: Some(20.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        context
    }

    #[tokio::test]
    async fn only_confirmed_history_changes_all_four_views() {
        let mut ledger = Ledger::default();
        let selection = Selection {
            streams: vec![account("server"), account("mac")],
            scope: Scope::History,
        };
        for stream in &selection.streams {
            for (day, balance) in [(0, 10.0), (1, 11.0), (2, 12.0), (3, 99.0)] {
                ledger.upsert(stream, usd("node", day, balance).1).unwrap();
            }
        }
        let (other, row) = usd("excluded", 2, 50.0);
        ledger.upsert(&other, row).unwrap();
        let now = 2 * 86_400;
        let preview = ledger.preview(7, now, &selection).unwrap();
        let distinct = report(&ledger, context());
        ledger.confirm(&preview, 7, now, &selection, true).unwrap();
        let linked = report(&ledger, context());

        for (app, total, month, gain) in [(&distinct, 24.0, 4.0, 2.0), (&linked, 12.0, 2.0, 1.0)] {
            let summary = get(app, "summary", 200).await;
            assert_eq!(summary["total"], total);
            assert_eq!(summary["month"], month);
            assert_eq!(summary["today"], gain);
            assert_eq!(summary["latest_reading"], "1970-01-03");
            assert_eq!(summary["total_bonus"], 2.0);
            assert_eq!(summary["earned_all_time"], total - 2.0);
            assert_eq!(
                get(app, "daily?days=3", 200).await,
                json!([
                    {"date":"Jan 01","amount":0.0},
                    {"date":"Jan 02","amount":gain},
                    {"date":"Jan 03","amount":gain}
                ])
            );
            let rows = get(app, "breakdown", 200).await;
            assert_eq!(rows.as_array().unwrap().len(), 1);
            assert_eq!(rows[0]["balance"], total);
            assert_eq!(rows[0]["delta"], gain);
            assert_eq!(rows[0]["cashout"]["eligible"], false);
            assert_eq!(
                get(app, "history", 200).await,
                json!([
                    {"date":"1970-01-03","platform":"node","currency":"USD","balance":total},
                    {"date":"1970-01-02","platform":"node","currency":"USD","balance":total - gain},
                    {"date":"1970-01-01","platform":"node","currency":"USD","balance":total - month}
                ])
            );
        }
    }

    #[tokio::test]
    async fn missing_quotes_keep_known_value_and_cached_prices_only_change_holdings() {
        let mut ledger = Ledger::default();
        for (source, day, balance, rate) in [
            ("server", 1, 3.0, Some(1.0)),
            ("server", 2, 4.0, Some(2.0)),
            ("mac", 1, 5.0, Some(3.0)),
            ("mac", 2, 6.0, None),
        ] {
            ledger
                .upsert(&account(source), close("node", day, balance, "TOK", rate).1)
                .unwrap();
        }
        let partial = report(&ledger, context());
        let summary = get(&partial, "summary", 200).await;
        assert_eq!(summary["total"], 8.0);
        assert_eq!(summary["total_adjusted"], 6.4);
        assert_eq!(summary["total_bonus"], 0.0);
        assert_eq!(summary["unpriced_platforms"], json!(["node"]));
        assert_eq!(summary["today"], 2.0);
        assert_eq!(get(&partial, "breakdown", 200).await[0]["delta"], 2.0);
        assert_eq!(get(&partial, "history", 200).await[0]["balance"], 10.0);

        let mut cached = context();
        cached.rates.crypto_usd.insert("TOK".into(), 4.0);
        let live = report(&ledger, cached);
        let summary = get(&live, "summary", 200).await;
        assert_eq!(summary["total"], 40.0);
        assert_eq!(summary["total_adjusted"], 32.0);
        assert_eq!(summary["total_bonus"], 8.0);
        assert_eq!(summary["unpriced_platforms"], json!([]));
        assert_eq!(get(&live, "daily?days=1", 200).await[0]["amount"], 2.0);
    }

    #[tokio::test]
    async fn mapped_partial_bonus_reduces_the_displayed_balance_and_lifetime() {
        let mut ledger = Ledger::account_mapping();
        for (source, rate) in [("server", Some(0.1)), ("mac", None)] {
            ledger
                .upsert(&account(source), close("node", 2, 10.0, "MYST", rate).1)
                .unwrap();
        }
        for (bonus, expected_bonus, adjusted) in [("4", 0.2, 0.8), ("30", 1.0, 0.0)] {
            let mut inputs = context();
            inputs.services.get_mut("node").unwrap().signup_bonus = Some(bonus);
            let snapshot =
                Arc::new(Snapshot::from_mapped_ledger(&ledger, &["node"], 2, inputs).unwrap());
            let app = demo_router(move || Some(snapshot.clone()), || 0);
            let summary = get(&app, "summary", 200).await;
            assert_eq!(summary["total"], 1.0);
            assert_eq!(summary["total_bonus"], expected_bonus);
            assert_eq!(summary["total_adjusted"], adjusted);
            assert_eq!(summary["earned_all_time"], adjusted);
            assert_eq!(summary["unpriced_platforms"], json!(["node"]));
        }
    }

    #[tokio::test]
    async fn mapped_breakdown_excludes_opening_balances_and_projects_per_account() {
        let mut ledger = Ledger::account_mapping();
        for source in ["server", "mac"] {
            ledger
                .upsert(&account(source), usd("node", 2, 6.0).1)
                .unwrap();
        }
        let mut inputs = context();
        inputs.services.get_mut("node").unwrap().cashout = Some(Cashout {
            min_amount: Some(10.0),
            currency: "USD",
            ..Default::default()
        });
        let reports = [("node".to_owned(), ledger.report("node", 2))].into();
        let snapshot = Arc::new(Snapshot::from_mapped_reports(&reports, 2, inputs).unwrap());
        let app = demo_router(move || Some(snapshot.clone()), || 0);
        let rows = get(&app, "breakdown", 200).await;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        let row = &rows[0];
        assert_eq!(row["balance"], 12.0);
        assert_eq!(row["delta"], 0.0);
        assert_eq!(row["cashout"]["projection_balance"], 6.0);
        assert_eq!(row["cashout"]["min_amount_comparable"], 10.0);
        assert_eq!(row["cashout"]["eligible"], false);

        // A signed drop belongs in the trend. A sibling switching units
        // cannot contribute a comparable step.
        ledger
            .upsert(&account("server"), usd("node", 1, 8.0).1)
            .unwrap();
        ledger
            .upsert(&account("mac"), close("node", 1, 12.0, "MYST", None).1)
            .unwrap();
        let snapshot =
            Arc::new(Snapshot::from_mapped_ledger(&ledger, &["node"], 2, context()).unwrap());
        let app = demo_router(move || Some(snapshot.clone()), || 0);
        assert_eq!(get(&app, "breakdown", 200).await[0]["delta"], -2.0);
    }

    #[tokio::test]
    async fn a_zero_balance_uses_the_maximum_rate_only_with_complete_quotes() {
        for (quote, expected_bonus) in [(Some(2.0), 8.0), (None, 0.0)] {
            let mut ledger = Ledger::default();
            for (source, rate) in [("mac", Some(4.0)), ("server", quote)] {
                ledger
                    .upsert(&account(source), close("node", 2, 0.0, "TOK", rate).1)
                    .unwrap();
            }
            let summary = get(&report(&ledger, context()), "summary", 200).await;
            assert_eq!(summary["total"], 0.0);
            assert_eq!(summary["total_bonus"], expected_bonus);
            assert_eq!(summary["total_adjusted"], 0.0);
            assert_eq!(
                summary["unpriced_platforms"],
                if quote.is_some() {
                    json!([])
                } else {
                    json!(["node"])
                }
            );
        }
    }

    #[tokio::test]
    async fn weighted_recorded_price_values_the_bonus_once_per_currency() {
        let mut ledger = Ledger::default();
        for (source, balance, rate) in [("mac", 2.0, 4.0), ("server", 6.0, 2.0)] {
            ledger
                .upsert(
                    &account(source),
                    close("node", 2, balance, "TOK", Some(rate)).1,
                )
                .unwrap();
        }
        let summary = get(&report(&ledger, context()), "summary", 200).await;
        assert_eq!(summary["total"], 20.0);
        assert_eq!(summary["total_bonus"], 5.0);
        assert_eq!(summary["total_adjusted"], 15.0);
        assert_eq!(summary["unpriced_platforms"], json!([]));
    }

    #[test]
    fn cannot_pair_an_earlier_cutoff_or_incomplete_holdings_with_a_saved_report() {
        let mut ledger = Ledger::default();
        ledger
            .upsert(&account("server"), usd("node", 2, 10.0).1)
            .unwrap();
        let mut reports =
            std::collections::BTreeMap::from([("node".to_owned(), ledger.report("node", 2))]);
        assert_eq!(
            Snapshot::from_reports(&reports, 1, Context::default()).err(),
            Some(SnapshotError::InvalidDate)
        );
        reports.get_mut("node").unwrap().largest.clear();
        assert_eq!(
            Snapshot::from_reports(&reports, 2, Context::default()).err(),
            Some(SnapshotError::InvalidReading)
        );
    }

    #[test]
    fn invalid_cutoff_and_selected_close_fail_construction() {
        let mut ledger = Ledger::default();
        assert_eq!(
            Snapshot::from_ledger(&ledger, &[], i64::MAX, Context::default()).err(),
            Some(SnapshotError::InvalidDate)
        );
        ledger
            .upsert(&account("mac"), usd("node", i64::MIN, 1.0).1)
            .unwrap();
        assert_eq!(
            Snapshot::from_ledger(&ledger, &["node"], 0, Context::default()).err(),
            Some(SnapshotError::InvalidDate)
        );
    }

    #[tokio::test]
    async fn current_dates_exclude_retired_closes_and_follow_each_currency() {
        let mut ledger = Ledger::default();
        let old = account("old");
        ledger.upsert(&old, usd("node", 2, 90.0).1).unwrap();
        ledger.retire(&old).unwrap();
        ledger
            .upsert(&account("server"), usd("node", 0, 7.0).1)
            .unwrap();
        ledger
            .upsert(&account("mac"), close("node", 1, 3.0, "TOK", None).1)
            .unwrap();
        let app = report(&ledger, Context::default());
        let summary = get(&app, "summary", 200).await;
        assert_eq!(summary["total"], 7.0);
        assert_eq!(summary["latest_reading"], "1970-01-02");
        assert_eq!(summary["unpriced_platforms"], json!(["node"]));
        let rows = get(&app, "breakdown", 200).await;
        assert_eq!(rows[0]["last_updated"], "1970-01-01");
        assert_eq!(rows[1]["last_updated"], "1970-01-02");
        assert_eq!(get(&app, "history", 200).await[0]["balance"], 90.0);
    }
}
