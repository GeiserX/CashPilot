//! HTTP counterparts to CashPilot c3c833f4 tests/test_income_export.py.
//! All requests run in process and all earnings come from the real ledger.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use cashpilot_earnings::{Day, Ledger, Reading, Report, Stream};
use cashpilot_income_api::{AuditEvent, AuditUnavailable, Caller, Fixture, routes};
use cashpilot_income_export::{Payout, Rates, Service, parse_day};
use futures_util::StreamExt;
use tower::ServiceExt;

const PATH: &str = "/api/earnings/income.csv";
const OWNER: Caller = Caller::Owner {
    uid: 1,
    name: "owner",
};
const HEADER: &str = "date,period_start,kind,service,coin,amount,usd_rate,usd_value,local_currency,local_rate,local_value,method\r\n";
const KOINLY: &str = concat!(
    "Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,",
    "Net Worth Amount,Net Worth Currency,Tag,Description,TxHash\r\n"
);

fn day(date: &str) -> Day {
    parse_day(date).unwrap()
}

fn empty() -> Fixture {
    Fixture::new(day("2026-01-15"))
}

fn service(slug: &'static str) -> Service<'static> {
    Service {
        slug,
        category: match slug {
            "ocean" => "mining",
            "presearch" => "depin",
            _ => "",
        },
        pool: slug == "ocean",
    }
}

fn history(
    slug: &'static str,
    coin: &str,
    closes: &[(&str, f64, Option<f64>)],
) -> (Service<'static>, Report) {
    let mut ledger = Ledger::default();
    let stream = Stream::new(slug, "server", None).unwrap();
    for &(date, balance, fx_rate_usd) in closes {
        ledger
            .upsert(
                &stream,
                Reading {
                    day: day(date),
                    balance,
                    currency: coin.into(),
                    earned: None,
                    fx_rate_usd,
                },
            )
            .unwrap();
    }
    (service(slug), ledger.report(slug, Day::MAX))
}

fn payout() -> Payout<'static> {
    Payout {
        service: service("mysterium"),
        id: 1,
        confirmed: true,
        at: "2025-11-17 12:00:00",
        currency: "MYST",
        amount: 8.,
        fx_rate_usd: Some(0.25),
        method: "crypto",
    }
}

fn record(fixture: Fixture) -> (Router, Arc<Mutex<Vec<AuditEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    let app = routes(fixture, move |event| {
        log.lock().unwrap().push(event);
        Ok(())
    });
    (app, events)
}

async fn get_as(app: &Router, query: &str, caller: Option<Caller>) -> Response {
    let mut req = Request::get(format!("{PATH}{query}"))
        .body(Body::empty())
        .unwrap();
    if let Some(role) = caller {
        req.extensions_mut().insert(role);
    }
    app.clone().oneshot(req).await.unwrap()
}

async fn get(app: &Router, query: &str) -> Response {
    get_as(app, query, Some(OWNER)).await
}

async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap()
        .to_vec()
}

async fn download(response: Response, filename: &str, expected: &str) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/csv; charset=utf-8"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        response.headers()["content-disposition"],
        format!("attachment; filename=\"{filename}\"")
    );
    assert!(!response.headers().contains_key("content-length"));
    assert_eq!(bytes(response).await, expected.as_bytes());
}

async fn rejected(response: Response, status: u16, detail: &str) {
    assert_eq!(response.status().as_u16(), status);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert!(!response.headers().contains_key("content-disposition"));
    assert_eq!(
        bytes(response).await,
        format!(r#"{{"detail":"{detail}"}}"#).as_bytes()
    );
}

#[tokio::test]
async fn owner_download_headers_and_audit() {
    let (app, events) = record(empty());
    download(
        get(&app, "?start=2025-11-13&end=2025-11-17").await,
        "cashpilot-income-2025-11-13_2025-11-17-USD.csv",
        HEADER,
    )
    .await;
    assert_eq!(
        *events.lock().unwrap(),
        [AuditEvent {
            action: "income_export",
            target: "2025-11-13..2025-11-17".into(),
            outcome: "exported",
            actor: "owner",
            actor_uid: 1,
            detail: "USD".into(),
        }]
    );
}

#[tokio::test]
async fn export_auth_precedes_query_validation() {
    let (app, events) = record(empty());
    for (role, status, detail) in [
        (None, 401, "Not authenticated"),
        (Some(Caller::Viewer), 403, "Owner access required"),
        (Some(Caller::Writer), 403, "Owner access required"),
        (Some(Caller::Reader), 403, "Read-only token"),
        (
            Some(Caller::Fleet),
            403,
            "The fleet key only enrolls workers",
        ),
    ] {
        rejected(
            get_as(&app, "?format=bad&role=owner", role).await,
            status,
            detail,
        )
        .await;
    }
    assert!(events.lock().unwrap().is_empty());
    download(
        get_as(&app, "", Some(Caller::Admin)).await,
        "cashpilot-income-2026-01-15_2026-01-15-USD.csv",
        HEADER,
    )
    .await;
    let events = events.lock().unwrap();
    assert_eq!((events[0].actor, events[0].actor_uid), ("api", 0));
}

#[tokio::test]
async fn blank_dates_use_oldest_income_and_today_and_only_confirmed_payouts() {
    let mut fixture = empty();
    fixture.payouts = vec![
        Payout {
            id: 2,
            confirmed: false,
            at: "2025-11-01",
            ..payout()
        },
        payout(),
        Payout {
            id: 3,
            at: "2026-01-16",
            ..payout()
        },
    ];
    let (app, events) = record(fixture);
    for query in [
        "",
        "?start=&end=",
        "?start=bad&start=&currency=eur&currency=U%53D&unused=1",
    ] {
        download(
            get(&app, query).await,
            "cashpilot-income-2025-11-17_2026-01-15-USD.csv",
            &format!("{HEADER}2025-11-17,,payout,mysterium,MYST,8,0.25,2,USD,1,2,crypto\r\n"),
        )
        .await;
    }
    assert_eq!(events.lock().unwrap()[0].target, "2025-11-17..2026-01-15");
}

#[tokio::test]
async fn weekend_uses_previous_business_day_and_pre_range_baseline() {
    let mut fixture = empty();
    fixture.reports.push(history(
        "honeygain",
        "USD",
        &[
            ("2025-11-13", 7., None),
            ("2025-11-15", 9., None),
            ("2025-11-18", 99., None),
        ],
    ));
    fixture.payouts.push(payout());
    fixture.fx.insert(
        "EUR".into(),
        Rates::from([(day("2025-11-13"), 0.9), (day("2025-11-17"), 0.91)]),
    );
    let (app, _) = record(fixture);
    let expected = format!(
        "{HEADER}2025-11-15,2025-11-13,earned,honeygain,USD,2,1,2,EUR,0.9,1.8,\r\n\
         2025-11-17,,payout,mysterium,MYST,8,0.25,2,EUR,0.91,1.82,crypto\r\n"
    );
    for start in ["2025-11-15", "1998-12-30"] {
        download(
            get(&app, &format!("?start={start}&end=2025-11-17&currency=EUR")).await,
            &format!("cashpilot-income-{start}_2025-11-17-EUR.csv"),
            &expected,
        )
        .await;
    }
}

#[tokio::test]
async fn empty_history_needs_no_rates_and_returns_each_template() {
    let (app, _) = record(empty());
    for (format, name, start, end, header) in [
        ("cashpilot", "income", "2026-01-15", "2026-01-15", HEADER),
        (
            "koinly-cash",
            "koinly-cash",
            "2026-01-15",
            "2026-01-15",
            KOINLY,
        ),
        (
            "koinly-accrual",
            "koinly-accrual",
            "2025-01-01",
            "2025-12-31",
            KOINLY,
        ),
    ] {
        download(
            get(&app, &format!("?format={format}&currency=EUR")).await,
            &format!("cashpilot-{name}-{start}_{end}-EUR.csv"),
            header,
        )
        .await;
    }
}

#[tokio::test]
async fn bad_query_does_not_request_rates_or_export() {
    let mut fixture = empty();
    fixture.payouts.push(payout());
    let app = routes(fixture, |_| panic!("unexpected audit"));
    let format = "format must be one of cashpilot, koinly-cash, koinly-accrual.";
    let currency = "Currency must have three uppercase letters, such as USD.";
    let month = concat!(
        "No whole, finished UTC month in this range can go in the file. The current month is left out until it",
        " ends, and a month is left out if the 400-day deletion can remove one of its readings."
    );
    for (query, detail) in [
        ("?format=koinly&start=bad", format),
        ("?format=", format),
        ("?start=2025-11-15%0A", "start must use YYYY-MM-DD."),
        ("?end=+2025-11-15", "end must use YYYY-MM-DD."),
        (
            "?start=2026-13-01&end=bad",
            "start must be a real calendar date.",
        ),
        ("?start=0000-01-01", "start must be a real calendar date."),
        ("?end=2025-02-30", "end must be a real calendar date."),
        (
            "?end=2026-01-16&currency=eur",
            "The end date cannot be in the future (UTC).",
        ),
        ("?currency=", currency),
        ("?currency=eur1", currency),
        ("?currency=usd&start=2025-11-17&end=2025-11-13", currency),
        (
            "?start=2025-11-17&end=2025-11-13",
            "The start date must be on or before the end date.",
        ),
        (
            "?format=koinly-accrual&start=2026-01-01&currency=EUR",
            month,
        ),
        ("?format=koinly-accrual&end=2024-12-31", month),
    ] {
        rejected(get(&app, query).await, 400, detail).await;
    }
}

#[tokio::test]
async fn rate_failure_precedes_audit_and_stream() {
    let mut fixture = empty();
    fixture.payouts.push(payout());
    fixture.fx.insert("EUR".into(), Rates::new());
    fixture
        .fx
        .insert("GBP".into(), Rates::from([(day("2025-11-18"), 0.9)]));
    fixture
        .fx
        .insert("JPY".into(), Rates::from([(day("2025-11-17"), f64::NAN)]));
    let app = routes(fixture, |_| panic!("unexpected audit"));
    rejected(
        get(&app, "?currency=ZZZ").await, 400,
        "No daily ECB rate for ZZZ in this date range. Export in USD or choose a supported currency.",
    ).await;
    for query in [
        "?currency=EUR",
        "?currency=GBP",
        "?currency=JPY",
        "?currency=EUR&format=koinly-accrual",
    ] {
        rejected(
            get(&app, query).await,
            502,
            "Could not get the daily exchange rates. Try again or export in USD.",
        )
        .await;
    }
}

#[tokio::test]
async fn failed_audit_does_not_start_download() {
    let app = routes(empty(), |_| Err(AuditUnavailable));
    let response = get(&app, "").await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!response.headers().contains_key("content-disposition"));
    assert_eq!(bytes(response).await, b"Internal Server Error");
}

fn invented_history() -> Fixture {
    let mut fixture = empty();
    fixture.reports = vec![
        history(
            "honeygain",
            "USD",
            &[
                ("2025-10-30", 10., None),
                ("2025-11-03", 11.5, None),
                ("2025-11-20", 13., None),
                ("2025-12-02", 14., None),
            ],
        ),
        history(
            "mysterium",
            "MYST",
            &[
                ("2025-11-01", 20., Some(0.2)),
                ("2025-11-10", 25., Some(0.25)),
                ("2025-11-25", 28., None),
            ],
        ),
        history(
            "ocean",
            "BTC",
            &[
                ("2025-11-01", 0.001, Some(100_000.)),
                ("2025-11-15", 0.0015, Some(100_000.)),
            ],
        ),
        history(
            "presearch",
            "PRE",
            &[
                ("2025-11-28", 100., Some(0.01)),
                ("2025-12-03", 140., Some(0.012)),
            ],
        ),
    ];
    fixture.payouts = vec![
        payout(),
        Payout {
            service: service("honeygain"),
            id: 2,
            at: "2025-11-18 12:00:00",
            currency: "USD",
            amount: 12.5,
            fx_rate_usd: None,
            method: "paypal",
            ..payout()
        },
        Payout {
            service: service("ocean"),
            id: 3,
            at: "2025-12-01 12:00:00",
            currency: "BTC",
            amount: 0.0001,
            fx_rate_usd: None,
            method: "wallet",
            ..payout()
        },
    ];
    fixture.fx.insert(
        "EUR".into(),
        Rates::from([
            (day("2025-10-30"), 0.9),
            (day("2025-11-14"), 0.92),
            (day("2025-12-01"), 0.95),
        ]),
    );
    fixture
}

#[tokio::test]
async fn koinly_universal_matches_golden_and_audits_effective_window() {
    let (app, events) = record(invented_history());
    // Reuse the export crate's verbatim copies of tests/fixtures/koinly/*.csv.
    for (format, start, end, golden) in [
        (
            "koinly-cash",
            "2025-11-01",
            "2025-12-31",
            include_str!("../../income-export/tests/fixtures/universal-cash.csv"),
        ),
        (
            "koinly-accrual",
            "2025-11-01",
            "2025-12-31",
            include_str!("../../income-export/tests/fixtures/universal-accrual.csv"),
        ),
        // Partial November expands and the still-open January drops.
        (
            "koinly-accrual",
            "2025-11-19",
            "2026-01-15",
            include_str!("../../income-export/tests/fixtures/universal-accrual.csv"),
        ),
    ] {
        download(
            get(
                &app,
                &format!("?start={start}&end={end}&currency=EUR&format={format}"),
            )
            .await,
            &format!("cashpilot-{format}-2025-11-01_2025-12-31-EUR.csv"),
            &golden.replace('\n', "\r\n"),
        )
        .await;
        let event = events.lock().unwrap().pop().unwrap();
        assert_eq!(event.target, "2025-11-01..2025-12-31");
        assert_eq!(event.detail, format!("EUR {format}"));
    }
}

#[tokio::test]
async fn large_download_streams_chunks() {
    let mut fixture = empty();
    fixture.payouts = (1..=25 * 199).map(|id| Payout { id, ..payout() }).collect();
    let app = routes(fixture, |_| Ok(()));
    let response = get(&app, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let mut counts = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        counts.push(std::str::from_utf8(&chunk).unwrap().matches("\r\n").count());
    }
    assert_eq!(counts, [501, 500, 500, 500, 500, 500, 500, 500, 500, 475]);
}

#[tokio::test]
async fn only_get_and_the_download_path_are_registered() {
    let app = routes(empty(), |_| panic!("unexpected audit"));
    for method in ["HEAD", "POST", "OPTIONS"] {
        let request = Request::builder()
            .method(method)
            .uri(PATH)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()["allow"], "GET");
    }
    let redirect = get(&app, "/?currency=EUR").await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redirect.headers()["location"],
        format!("{PATH}?currency=EUR")
    );
    rejected(get(&app, ".json").await, 404, "Not Found").await;
}

#[tokio::test]
async fn dangerous_fields_stay_text_and_utf8_survives_the_body() {
    let mut fixture = empty();
    fixture.payouts.push(Payout {
        currency: "=MYST",
        fx_rate_usd: None,
        method: "  ＝café,\"card\"\nline",
        ..payout()
    });
    let app = routes(fixture, |_| Ok(()));
    download(
        get(&app, "?start=2025-11-17&end=2025-11-17").await,
        "cashpilot-income-2025-11-17_2025-11-17-USD.csv",
        &format!("{HEADER}2025-11-17,,payout,mysterium,'=MYST,8,,,USD,1,,\"'  ＝café,\"\"card\"\"\nline\"\r\n"),
    ).await;
}
