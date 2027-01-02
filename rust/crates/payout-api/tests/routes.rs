use std::collections::BTreeMap;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_payout_api::{
    Caller, Context, Service, demo_router, demo_router_with_progress, router_with_connection,
};
use cashpilot_payout_store::server;
use cashpilot_payouts::{Cashout, Progress, Rates, detect};
use cashpilot_store_server::{CredentialMigration, migrate};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use tower::ServiceExt;

const BASE: &str = "/api/earnings/payouts";
const CONFIRM: &str = "/api/earnings/payouts/1/confirm";
const REJECT: &str = "/api/earnings/payouts/1/reject";
const DELETE: &str = "/api/earnings/payouts/1";

fn now() -> DateTime<Utc> {
    "2026-03-01T19:05:47Z".parse().unwrap()
}

fn fixture(seed: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Router {
    let mut context = Context::default();
    for (slug, currency) in [
        ("demo", "USD"),
        ("points", "USDC"),
        ("alias", "NEW"),
        ("fallback", ""),
    ] {
        context.services.insert(
            slug.into(),
            Service {
                cashout: Cashout {
                    min_amount: Some(20.0),
                    min_after_first: (slug == "demo").then_some(10.0),
                    currency,
                    currency_aliases: if slug == "alias" { &["OLD"] } else { &[] },
                    prefer_payout_currency: slug == "points",
                    ..Cashout::default()
                },
                ..Service::default()
            },
        );
    }
    context.rates.crypto_usd.insert("NEW".into(), 0.25);
    context.rates.crypto_usd.insert("USDC".into(), 0.9998);
    context.rates.crypto_usd.insert("GRASS".into(), 42.0);
    context.rates.fiat.insert("EUR".into(), 0.8);
    demo_router(context, now, |db| {
        let path: String = db.query_row(
            "SELECT coalesce(file,'') FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )?;
        assert!(path.is_empty());
        let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(version, cashpilot_store_server::LEGACY_3X_SCHEMA_PIN);
        seed(db)
    })
    .unwrap()
}

fn pending(db: &Connection) -> rusqlite::Result<()> {
    let drop = detect(Some(15.0), 3.0, None, "OLD", Some(10.0), Rates::default()).unwrap();
    let earlier = "2026-02-20T12:34:56Z".parse().unwrap();
    assert_eq!(
        server::record_probable(db, "alias", &drop, "OLD", Some(0.13), None, earlier).unwrap(),
        Some(1)
    );
    db.execute_batch(
        "INSERT INTO alerts(kind,subject,created_at) VALUES
         ('payout','alias','2026-02-20'),('other','alias','2026-02-20'),('payout','demo','2026-02-20');"
    )
}

async fn call(
    app: &Router,
    role: Option<Caller>,
    method: &str,
    path: &str,
    body: impl Into<Body>,
    status: u16,
) -> Value {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(caller) = role {
        builder = builder.extension(caller);
    }
    let response = app
        .clone()
        .oneshot(builder.body(body.into()).unwrap())
        .await
        .unwrap();
    let actual = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        actual.as_u16(),
        status,
        "{method} {path} {}",
        String::from_utf8_lossy(&bytes)
    );
    if bytes.is_empty() {
        assert_eq!(method, "HEAD");
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn get(app: &Router, path: &str) -> Value {
    call(app, Some(Caller::Viewer), "GET", path, "", 200).await
}

async fn add(app: &Router, body: Value, status: u16) -> Value {
    call(
        app,
        Some(Caller::Writer),
        "POST",
        BASE,
        body.to_string(),
        status,
    )
    .await
}

#[tokio::test]
async fn pending_is_scoped_and_confirmation_keeps_the_original_date_amount_and_fx() {
    let app = fixture(pending);
    let history = get(&app, BASE).await;
    assert_eq!(
        history,
        json!({"confirmed":[], "probable":[{
            "id":1,"platform":"alias","amount":12.0,"currency":"NEW","fx_rate_usd":0.13,
            "method":"","confirmed":0,"detected_at":"2026-02-20 12:34:56","confirmed_at":null
        }]})
    );
    let manual = json!({"platform":"alias","amount":5});
    assert!(
        add(&app, manual.clone(), 409).await["detail"]
            .as_str()
            .unwrap()
            .contains("Confirm or reject")
    );
    add(&app, json!({"platform":"demo","amount":1}), 200).await;
    let writer = Some(Caller::Writer);
    assert_eq!(
        call(&app, writer, "DELETE", DELETE, "", 404).await["detail"],
        "No confirmed payout with that id"
    );
    let answer = call(
        &app,
        writer,
        "POST",
        &format!("{CONFIRM}?method=first&method=+Cash%2BCard+"),
        "ignored",
        200,
    )
    .await;
    // The first confirmed payout arms the one-time star note, as 3.x app/main.py:13301-13303.
    assert_eq!(
        answer,
        json!({"ok":true,"id":1,"confirmed":true,"star_prompt":true})
    );
    for path in [CONFIRM, REJECT] {
        assert_eq!(
            call(&app, writer, "POST", path, "", 404).await["detail"],
            "No unconfirmed payout with that id"
        );
    }
    let filtered = get(&app, &format!("{BASE}?platform=demo&platform=alias")).await;
    assert_eq!(filtered["probable"], json!([]));
    let mut expected = history["probable"][0].clone();
    expected["confirmed"] = json!(1);
    expected["confirmed_at"] = json!("2026-03-01 19:05:47");
    expected["method"] = json!(" Cash+Card ");
    assert_eq!(filtered["confirmed"], json!([expected]));
    assert_eq!(
        get(&app, &format!("{BASE}?platform=")).await["confirmed"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&app, writer, "DELETE", DELETE, "", 200).await,
        json!({"ok":true,"id":1,"removed":true})
    );
    call(&app, writer, "DELETE", DELETE, "", 404).await;
    add(&app, manual, 200).await;
}

#[tokio::test]
async fn both_answers_retire_only_the_matching_alert_and_cleanup_is_best_effort() {
    for path in [REJECT, CONFIRM] {
        let app = fixture(|db| {
            pending(db)?;
            // A later insert witnesses the durable state after the HTTP answer.
            db.execute_batch(
                "CREATE TRIGGER check_alerts BEFORE INSERT ON payouts
                WHEN (SELECT count(*) FROM alerts) <> 2
                    OR EXISTS(SELECT 1 FROM alerts WHERE kind='payout' AND subject='alias')
                BEGIN SELECT RAISE(ABORT,'wrong alerts'); END;",
            )
        });
        let result = call(&app, Some(Caller::Owner), "POST", path, "", 200).await;
        if path == REJECT {
            assert_eq!(result, json!({"ok":true,"removed":true,"id":1}));
            assert_eq!(get(&app, BASE).await, json!({"confirmed":[],"probable":[]}));
        }
        add(&app, json!({"platform":"alias","amount":2}), 200).await;
    }
    let app = fixture(|db| {
        pending(db)?;
        db.execute_batch(
            "CREATE TRIGGER fail_cleanup BEFORE DELETE ON alerts
                         BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
    });
    call(&app, Some(Caller::Writer), "POST", CONFIRM, "", 200).await;
    assert_eq!(get(&app, BASE).await["confirmed"][0]["id"], 1);
}

#[tokio::test]
async fn calendar_days_are_noon_only_when_explicit_and_past_quotes_are_never_reused() {
    let app = fixture(|_| Ok(()));
    for (date, priced) in [
        (json!(" 2024-02-29 "), false),
        (json!("2026-03-01"), true),
        (json!(""), true),
    ] {
        let result = add(
            &app,
            json!({"platform":"alias","amount":"1.5","date":date,"currency":" old ","method":"  card  "}),
            200,
        ).await;
        assert_eq!(result["priced"], priced);
        assert_eq!(result["currency"], "NEW");
    }
    let rows = &get(&app, BASE).await["confirmed"];
    assert_eq!(rows[0]["detected_at"], "2026-03-01 19:05:47");
    assert_eq!(rows[1]["detected_at"], "2026-03-01 12:00:00");
    assert_eq!(rows[2]["detected_at"], "2024-02-29 12:00:00");
    assert_eq!(rows[2]["confirmed_at"], "2026-03-01 19:05:47");
    assert_eq!(rows[2]["method"], "card");
    assert_eq!(rows[0]["fx_rate_usd"], 0.25);
    assert!(rows[2]["fx_rate_usd"].is_null());
    assert_eq!(
        add(
            &app,
            json!({"platform":"fallback","amount":1,"date":"2020-02-29"}),
            200
        )
        .await,
        json!({"ok":true,"currency":"USD","priced":true,"id":4})
    );
}

#[tokio::test]
async fn currency_precedence_and_separate_points_do_not_mix_lifetime_units() {
    let app = fixture(|db| {
        db.execute_batch(
            "INSERT INTO earnings(platform,balance,currency,date,created_at) VALUES
        ('points',200,'GRASS','2026-02-28','2026-02-28'),
        ('demo',10,'EUR','2026-02-28','2026-02-28'),
        ('alias',12,'EUR','2002-01-01','2002-01-01');",
        )
    });
    add(
        &app,
        json!({"platform":"points","amount":5,"date":"2026-02-28"}),
        400,
    )
    .await;
    let result = add(
        &app,
        json!({"platform":"points","amount":5,"date":"2026-03-01"}),
        200,
    )
    .await;
    assert_eq!(
        result,
        json!({"ok":true,"id":1,"currency":"USDC","priced":true})
    );
    assert_eq!(
        add(
            &app,
            json!({"platform":"points","amount":5,"currency":"GRASS"}),
            200
        )
        .await["priced"],
        false
    );
    assert_eq!(
        add(
            &app,
            json!({"platform":"demo","amount":1,"currency":null,"date":null}),
            200
        )
        .await["currency"],
        "EUR"
    );
    assert_eq!(
        get(&app, &format!("{BASE}?platform=demo")).await["confirmed"][0]["fx_rate_usd"],
        1.25
    );
    assert_eq!(
        add(&app, json!({"platform":"alias","amount":1}), 200).await["currency"],
        "NEW"
    );
    let progress = get(&app, "/api/services/points/payout-progress").await;
    assert_eq!(progress["confirmed_payout_count"], 2);
    assert_eq!(progress["record_currency"], "USDC");
    assert_eq!(progress["balance_currency"], "GRASS");
    assert_eq!(progress["comparable"], false);
    assert!(progress["lifetime_earned"].is_null());
}

#[tokio::test]
async fn validation_precedes_role_and_lookup_and_never_writes() {
    let app = fixture(|_| Ok(()));
    for date in [" ", "2026-2-01", "2026-02-29", "0000-01-01", "2026-03-02"] {
        let response = add(
            &app,
            json!({"platform":"missing","amount":5,"date":date}),
            422,
        )
        .await;
        assert_eq!(response["detail"][0]["loc"], json!(["body", "date"]));
    }
    for amount in [
        json!(0),
        json!(-1),
        json!("NaN"),
        json!("Infinity"),
        json!(null),
    ] {
        let response = add(&app, json!({"platform":"demo","amount":amount}), 422).await;
        assert_eq!(response["detail"][0]["loc"], json!(["body", "amount"]));
    }
    let invalid =
        json!({"platform":"x".repeat(65),"currency":"x".repeat(13),"method":"é".repeat(41)});
    assert_eq!(
        add(&app, invalid, 422).await["detail"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    call(&app, None, "POST", BASE, "{", 422).await;
    call(&app, None, "POST", BASE, "{}", 422).await;
    let response = call(
        &app,
        None,
        "POST",
        "/api/earnings/payouts/no/confirm",
        "",
        422,
    )
    .await;
    assert_eq!(response["detail"][0]["loc"], json!(["path", "payout_id"]));
    add(&app, json!({"platform":"missing","amount":1}), 404).await;
    assert_eq!(get(&app, BASE).await, json!({"confirmed":[],"probable":[]}));
}

#[tokio::test]
async fn synthetic_callers_cannot_be_selected_by_query_and_viewers_cannot_mutate() {
    let app = fixture(pending);
    for (role, status) in [
        (None, 401),
        (Some(Caller::Fleet), 403),
        (Some(Caller::Reader), 403),
    ] {
        call(&app, role, "GET", &format!("{BASE}?role=owner"), "", status).await;
        call(
            &app,
            role,
            "GET",
            "/api/services/alias/payout-progress",
            "",
            status,
        )
        .await;
        call(&app, role, "POST", REJECT, "", status).await;
    }
    for (method, path) in [
        ("POST", REJECT),
        ("POST", CONFIRM),
        ("DELETE", DELETE),
        ("POST", BASE),
    ] {
        call(
            &app,
            Some(Caller::Viewer),
            method,
            path,
            r#"{"platform":"demo","amount":1}"#,
            403,
        )
        .await;
    }
    call(&app, Some(Caller::Owner), "HEAD", BASE, "", 405).await;
    assert_eq!(get(&app, BASE).await["probable"][0]["id"], 1);
}

#[tokio::test]
async fn payout_progress_prices_a_zero_token_quote() {
    assert_token_minimum(0.0, 0.0, "no_minimum_required").await;
}

#[tokio::test]
async fn payout_progress_prices_a_negative_token_quote() {
    assert_token_minimum(-2.0, -10.0, "reached").await;
}

async fn assert_token_minimum(quote: f64, expected: f64, state: &str) {
    let mut context = Context::default();
    context.services.insert(
        "sample".into(),
        Service {
            cashout: Cashout {
                min_amount: Some(5.0),
                currency: "TOKEN",
                ..Default::default()
            },
            ..Default::default()
        },
    );
    context.rates.crypto_usd.insert("TOKEN".into(), quote);
    let app = demo_router(context, now, |db| {
        db.execute(
            "INSERT INTO earnings(platform,balance,currency,date,created_at) \
             VALUES ('sample',1.0,'USD','2026-03-01','2026-03-01')",
            [],
        )
        .map(|_| ())
    })
    .unwrap();
    let data = get(&app, "/api/services/sample/payout-progress").await;
    assert_eq!(data["min_amount"], expected);
    assert_eq!(data["min_amount_currency"], "USD");
    assert_eq!(data["projection"]["state"], state);
}

#[tokio::test]
async fn mapped_progress_keeps_twelve_held_and_reports_sixty_percent_of_ten() {
    let mut context = Context::default();
    context.services.insert(
        "sample".into(),
        Service {
            cashout: Cashout {
                min_amount: Some(10.0),
                currency: "USD",
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let progress = Progress {
        current_balance: Some(12.0),
        currency: "USD".into(),
        largest_balance: Some(6.0),
        daily_rate: Some(2.0),
    };
    let app = demo_router_with_progress(
        context,
        now,
        |db| {
            db.execute_batch(
                "INSERT INTO payouts(platform,amount,confirmed,detected_at)
                 VALUES ('sample',3,1,'2026-02-28 12:00:00');",
            )
        },
        [("sample".into(), progress)].into(),
    )
    .unwrap();
    let data = get(&app, "/api/services/sample/payout-progress").await;
    assert_eq!(data["current_balance"], 12.0);
    assert_eq!(data["lifetime_earned"], 15.0);
    assert_eq!(data["comparable"], false);
    assert_eq!(data["projection_balance"], 6.0);
    assert_eq!(data["projection"]["remaining"], 4.0);
    assert_eq!(data["projection"]["state"], "not_enough_data");
    assert!(data["projection"]["days"].is_null());
    // The browser derives its threshold and fill from these two fields.
    let balance = data["projection_balance"].as_f64().unwrap();
    let threshold = balance + data["projection"]["remaining"].as_f64().unwrap();
    assert_eq!(threshold, 10.0);
    assert_eq!(balance / threshold * 100.0, 60.0);
}

#[tokio::test]
async fn progress_requires_a_strictly_later_detection_for_the_current_account_tier() {
    let app = fixture(|db| {
        db.execute_batch(
            "INSERT INTO config(key,value,updated_at)
                VALUES('demo_email','fixture','2026-02-28 12:00:00');
             INSERT INTO earnings(platform,balance,date,created_at) VALUES
                ('demo',1,'2026-02-27','2026-02-27'),('demo',2,'2026-02-28','2026-02-28'),
                ('demo',3,'2026-03-01','2026-03-01');
             INSERT INTO payouts(platform,amount,confirmed,detected_at,confirmed_at) VALUES
                ('demo',8,0,'2026-03-01 00:00:00',NULL),
                ('demo',2,1,'2026-02-28 12:00:00','2026-02-28 19:00:00');",
        )
    });
    let path = "/api/services/demo/payout-progress";
    let unknown = get(&app, "/api/services/alias/payout-progress").await;
    assert_eq!(unknown["balance_known"], false);
    assert!(unknown["current_balance"].is_null() && unknown["lifetime_earned"].is_null());
    assert_eq!(unknown["projection"]["state"], "not_enough_data");
    let before = get(&app, path).await;
    assert_eq!(before["min_amount"], 20.0);
    assert_eq!(before["confirmed_payout_count"], 1);
    assert_eq!(before["lifetime_earned"], 5.0);
    assert_eq!(before["projection"]["days"], 17.0);
    call(&app, Some(Caller::Writer), "POST", CONFIRM, "", 200).await;
    let after = get(&app, path).await;
    assert_eq!(after["min_amount"], 10.0);
    assert_eq!(after["confirmed_payout_count"], 2);
    assert_eq!(after["lifetime_earned"], 13.0);
    assert_eq!(after["projection"]["days"], 7.0);
}

#[tokio::test]
async fn history_preserves_unlisted_services_and_only_resolves_aliases_for_their_owner() {
    let app = fixture(|db| {
        db.execute_batch(
            "INSERT INTO payouts(platform,amount,currency,confirmed,detected_at) VALUES
             ('alias',4,'OLD',1,'2026-02-01 10:00:00'),
             ('retired',7,'OLD',1,'2026-02-02 10:00:00.100'),
             ('demo',8,'OLD',0,'2026-02-03 11:00:00');",
        )
    });
    let history = get(&app, BASE).await;
    let paid = &history["confirmed"];
    assert_eq!(paid[0]["platform"], "retired");
    assert_eq!(paid[0]["currency"], "OLD");
    assert_eq!(paid[0]["detected_at"], "2026-02-02 10:00:00.100");
    assert!(paid[0]["confirmed_at"].is_null());
    assert_eq!(paid[1]["currency"], "NEW");
    assert_eq!(history["probable"][0]["currency"], "OLD");
    assert_eq!(
        get(&app, &format!("{BASE}?platform=absent")).await,
        json!({"confirmed":[],"probable":[]})
    );
    call(
        &app,
        Some(Caller::Viewer),
        "GET",
        "/api/services/retired/payout-progress",
        "",
        404,
    )
    .await;
}

#[tokio::test]
async fn a_failed_write_is_never_reported_as_an_answer_or_exposed_as_sql() {
    let app = fixture(|db| {
        pending(db)?;
        db.execute_batch(
            "CREATE TRIGGER fail_answer BEFORE UPDATE ON payouts
             BEGIN SELECT RAISE(ABORT,'synthetic diagnostic'); END;",
        )
    });
    let error = call(&app, Some(Caller::Writer), "POST", CONFIRM, "", 503).await;
    assert_eq!(error, json!({"detail":"Payout ledger unavailable"}));
    assert_eq!(get(&app, BASE).await["probable"][0]["id"], 1);
}

#[tokio::test]
async fn pending_payout_refusal_uses_request_language() {
    let app = fixture(pending);
    for (lang, expected_fragment) in [
        ("es", "detectó para este servicio una retirada"),
        ("de", "hat für diesen Dienst eine Auszahlung erkannt"),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri(BASE)
            .header("content-type", "application/json")
            .header("accept-language", lang)
            .extension(Caller::Writer)
            .body(Body::from(
                json!({"platform": "alias", "amount": 2}).to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 409);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let detail = body["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains(expected_fragment),
            "lang={lang} expected localized refusal containing {expected_fragment:?}, got {detail:?}"
        );
    }
}

#[tokio::test]
async fn manual_payout_and_progress_succeed_for_active_custom_service_and_404_when_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("custom.db");
    migrate(&path, CredentialMigration::SkipForCompatibility).unwrap();
    let db = Connection::open(&path).unwrap();
    let admin_db = Connection::open(&path).unwrap();
    admin_db
        .execute(
            "INSERT INTO custom_services(slug, definition_encrypted) VALUES ('custom-my-app', 'enc')",
            [],
        )
        .unwrap();

    let mut context = Context::default();
    context.rates.fiat.insert("EUR".into(), 0.8);
    let app = router_with_connection(db, context, now, BTreeMap::new());

    add(
        &app,
        json!({"platform": "custom-ghost", "amount": 5.0, "currency": "USD"}),
        404,
    )
    .await;
    call(
        &app,
        Some(Caller::Viewer),
        "GET",
        "/api/services/custom-ghost/payout-progress",
        "",
        404,
    )
    .await;

    let before = get(&app, "/api/services/custom-my-app/payout-progress").await;
    assert_eq!(before["slug"], "custom-my-app");
    assert_eq!(before["balance_known"], false);
    assert_eq!(before["confirmed_payout_count"], 0);
    assert_eq!(before["record_currency"], "USD");

    let recorded = add(
        &app,
        json!({
            "platform": "custom-my-app",
            "amount": 20.0,
            "currency": "EUR",
            "method": "SEPA"
        }),
        200,
    )
    .await;
    assert_eq!(recorded["ok"], true);
    assert_eq!(recorded["currency"], "EUR");
    assert_eq!(recorded["priced"], true);
    let id = recorded["id"].as_i64().unwrap();

    let after = get(&app, "/api/services/custom-my-app/payout-progress").await;
    assert_eq!(after["confirmed_payout_count"], 1);
    assert_eq!(after["lifetime_earned"], 25.0);
    assert_eq!(after["record_currency"], "USD");

    // Adding an unpriced past-dated EUR cash-out keeps the count and turns the USD total unknown.
    let unpriced = add(
        &app,
        json!({
            "platform": "custom-my-app",
            "amount": 10.0,
            "currency": "EUR",
            "method": "SEPA",
            "date": "2026-02-15"
        }),
        200,
    )
    .await;
    assert_eq!(unpriced["ok"], true);
    assert_eq!(unpriced["currency"], "EUR");
    assert_eq!(unpriced["priced"], false);
    let unpriced_id = unpriced["id"].as_i64().unwrap();

    let mixed = get(&app, "/api/services/custom-my-app/payout-progress").await;
    assert_eq!(mixed["confirmed_payout_count"], 2);
    assert!(mixed["lifetime_earned"].is_null(), "mixed={mixed}");
    assert_eq!(mixed["record_currency"], "USD");

    let listed = get(&app, &format!("{BASE}?platform=custom-my-app")).await;
    assert_eq!(listed["confirmed"].as_array().unwrap().len(), 2);
    assert_eq!(listed["confirmed"][0]["id"], id);
    assert_eq!(listed["confirmed"][0]["platform"], "custom-my-app");
    assert_eq!(listed["confirmed"][0]["amount"], 20.0);
    assert_eq!(listed["confirmed"][0]["currency"], "EUR");
    assert_eq!(listed["confirmed"][0]["fx_rate_usd"], 1.25);
    assert_eq!(listed["confirmed"][0]["method"], "SEPA");
    assert_eq!(listed["confirmed"][1]["id"], unpriced_id);
    assert!(listed["confirmed"][1]["fx_rate_usd"].is_null());

    admin_db
        .execute(
            "DELETE FROM custom_services WHERE slug = 'custom-my-app'",
            [],
        )
        .unwrap();
    admin_db
        .execute(
            "INSERT INTO custom_service_tombstones(slug) VALUES ('custom-my-app')",
            [],
        )
        .unwrap();

    add(
        &app,
        json!({"platform": "custom-my-app", "amount": 5.0, "currency": "USD"}),
        404,
    )
    .await;
    call(
        &app,
        Some(Caller::Viewer),
        "GET",
        "/api/services/custom-my-app/payout-progress",
        "",
        404,
    )
    .await;

    let still_listed = get(&app, &format!("{BASE}?platform=custom-my-app")).await;
    assert_eq!(still_listed["confirmed"].as_array().unwrap().len(), 2);

    for row_id in [id, unpriced_id] {
        let removed = call(
            &app,
            Some(Caller::Writer),
            "DELETE",
            &format!("{BASE}/{row_id}"),
            "",
            200,
        )
        .await;
        assert_eq!(removed, json!({"ok": true, "id": row_id, "removed": true}));
    }
    assert_eq!(
        get(&app, &format!("{BASE}?platform=custom-my-app")).await,
        json!({"confirmed": [], "probable": []})
    );
}
