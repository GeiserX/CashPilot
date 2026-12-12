use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_service_settings_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const CONFIG: &str = "/api/config";
const HEALTH: &str = "/api/credentials/health";

fn seed() -> Value {
    json!({
        "config":{"demo_signup_bonus":"2.5","ip_checks":"local"},
        "services":[
            {"slug":"demo","fields":[
                {"name":"primary","present":true,"health":{"status":"fresh","age_hours":2.36,"expected_lifetime_hours":24}},
                {"name":"backup","present":false,"durable":true}
            ]},
            {"slug":"alpha","fields":[{"name":"slot","present":true}]}
        ]
    })
}

async fn call(
    app: &Router,
    role: &str,
    method: &str,
    path: &str,
    fixture: Value,
    body: Value,
) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .extension(Fixture(fixture));
    if !role.is_empty() {
        request = request.extension(Caller {
            uid: 7,
            role: role.into(),
        });
    }
    let res = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn owner(app: &Router, method: &str, path: &str, body: Value) -> (u16, Value) {
    call(app, "owner", method, path, seed(), body).await
}

async fn save(app: &Router, data: Value) -> (u16, Value) {
    owner(app, "POST", CONFIG, json!({"data":data})).await
}

async fn get(app: &Router) -> Value {
    let (code, response) = owner(app, "GET", CONFIG, Value::Null).await;
    assert_eq!(code, 200);
    response
}

#[tokio::test]
async fn roles_precede_body_and_fixture_validation() {
    let app = routes();
    for (method, path) in [
        ("GET", CONFIG),
        ("POST", CONFIG),
        ("DELETE", "/api/config/demo"),
        ("GET", HEALTH),
    ] {
        for (role, status, msg) in [
            ("", 401, "Not authenticated"),
            ("reader", 403, "Read-only token"),
            ("fleet", 403, "The fleet key only enrolls workers"),
        ] {
            assert_eq!(
                call(
                    &app,
                    role,
                    method,
                    path,
                    json!({"unexpected":true}),
                    json!({})
                )
                .await,
                (status, json!({"detail":msg}))
            );
        }
        if path != HEALTH {
            assert_eq!(
                call(&app, "writer", method, path, json!({}), json!({})).await,
                (403, json!({"detail":"Owner access required"}))
            );
        }
    }
    assert_eq!(owner(&app, "POST", CONFIG, json!({})).await.0, 422);
    assert_eq!(
        owner(&app, "PUT", CONFIG, json!({})).await,
        (405, json!({"detail":"Method Not Allowed"}))
    );
    assert_eq!(get(&app).await["demo_signup_bonus"], "2.5");
}

#[tokio::test]
async fn only_boolean_flags_are_visible_and_delete_is_scoped_and_repeatable() {
    let app = routes();
    assert_eq!(
        get(&app).await,
        json!({"demo_signup_bonus":"2.5","ip_checks":"local",
        "_secrets":{"demo_primary":true,"demo_backup":false,"alpha_slot":true}})
    );
    assert_eq!(
        owner(&app, "DELETE", "/api/config/missing", Value::Null).await,
        (404, json!({"detail":"Unknown service"}))
    );
    assert_eq!(
        save(
            &app,
            json!({"demo_signup_bonus":" 4 ","alpha_signup_bonus":"8"})
        )
        .await,
        (200, json!({"status":"saved"}))
    );
    assert_eq!(get(&app).await["demo_signup_bonus"], "4");
    for _ in 0..2 {
        assert_eq!(
            owner(&app, "DELETE", "/api/config/demo", Value::Null).await,
            (200, json!({"status":"cleared"}))
        );
    }
    assert_eq!(
        get(&app).await,
        json!({"alpha_signup_bonus":"8","ip_checks":"local","_secrets":{"alpha_slot":true}})
    );
    assert_eq!(
        owner(&app, "GET", HEALTH, Value::Null).await,
        (200, json!([]))
    );
    assert_eq!(get(&routes()).await["demo_signup_bonus"], "2.5");
}

#[tokio::test]
async fn unsupported_writes_and_observations_fail_closed() {
    let app = routes();
    for invalid in [
        json!({"config":{"unsupported":"omitted"}}),
        json!({"services":[{"slug":"demo","fields":[{"name":"primary","present":"yes"}]}]}),
        json!({"services":[{"slug":"demo","fields":[{"name":"primary","extra":true}]}]}),
        json!({"services":[{"slug":"ip","fields":[{"name":"checks","present":true}]}]}),
        json!({"services":[{"slug":"demo","fields":[{"name":"primary","health":{"status":"unknown","age_hours":1}}]}]}),
    ] {
        assert_eq!(
            call(&app, "owner", "GET", CONFIG, invalid, Value::Null)
                .await
                .0,
            400
        );
    }
    let before = get(&app).await;
    for data in [
        json!({"demo_primary":"unsupported","ip_checks":"off"}),
        json!({"_secrets":"unsupported"}),
        json!({"unknown_signup_bonus":"3"}),
        json!({"power_price_per_kwh":"unsupported"}),
        json!({"worker_x_watts":"NaN"}),
    ] {
        assert_eq!(
            save(&app, data).await,
            (400, json!({"detail":"Unsupported setting or value"}))
        );
    }
    assert_eq!(
        save(&app, json!({"_secrets":{"demo_primary":false}}))
            .await
            .0,
        422
    );
    assert_eq!(
        owner(&app, "POST", CONFIG, json!({"data":{},"test":true}))
            .await
            .0,
        422
    );
    assert_eq!(get(&app).await, before);
}

#[tokio::test]
async fn validate_modes_rent_and_merged_heat_before_any_write() {
    let app = routes();
    let before = get(&app).await;
    for (data, msg) in [
        (
            json!({"ip_checks":"bad","worker_c7_upgrade_mode":"\"managed\""}),
            "The update mode must be announce or managed.",
        ),
        (
            json!({"ip_checks":"bad","worker_c7_rent_currency":"1"}),
            "IP checks must be off, local or online",
        ),
        (
            json!({"worker_c7_rent":"","worker_c7_rent_currency":"AB1"}),
            "A rent currency must be a three-letter code, such as EUR.",
        ),
        (
            json!({"worker_c7_heat":"resistive"}),
            "Pick the months you heat.",
        ),
        (
            json!({"power_device_one_heat":"fuel","power_device_one_heat_months":"1,13"}),
            "Pick the months you heat.",
        ),
    ] {
        assert_eq!(save(&app, data).await, (400, json!({"detail":msg})));
        assert_eq!(get(&app).await, before);
    }
    assert_eq!(
        save(
            &app,
            json!({"ip_checks":" Online ","worker_c7_upgrade_mode":" Managed ",
        "worker_c7_rent":"7","worker_c7_rent_currency":" gbp ","worker_c7_heat_months":"01,11"})
        )
        .await
        .0,
        200
    );
    let cfg = get(&app).await;
    assert_eq!(cfg["ip_checks"], "online");
    assert_eq!(cfg["worker_c7_upgrade_mode"], "managed");
    assert_eq!(cfg["worker_c7_rent_currency"], "GBP");
    assert_eq!(
        save(
            &app,
            json!({"worker_c7_heat":"resistive","worker_c7_rent":""})
        )
        .await
        .0,
        200
    );
    assert_eq!(get(&app).await["worker_c7_rent_currency"], "");
    assert_eq!(
        save(&app, json!({"worker_c7_heat_months":"","ip_checks":"off"}))
            .await
            .0,
        400
    );
    assert_eq!(get(&app).await["ip_checks"], "online");
    assert_eq!(
        save(
            &app,
            json!({"worker_c7_heat":"none","worker_c7_heat_months":""})
        )
        .await
        .0,
        200
    );
}

#[tokio::test]
async fn compare_resolved_tariff_and_commit_the_whole_update_or_nothing() {
    let app = routes();
    let seed = json!({"config":{"electricity_price_per_kwh":"0.25","power_currency":"GBP"}});
    assert_eq!(
        call(&app, "owner", "GET", CONFIG, seed, Value::Null)
            .await
            .0,
        200
    );
    let stale = json!({"price":"","currency":""});
    for data in [
        json!({}),
        json!({"power_currency":"USD","worker_c7_rent":"7"}),
    ] {
        let body = json!({"data":data,"expected_tariff":stale});
        assert_eq!(
            owner(&app, "POST", CONFIG, body).await,
            (
                200,
                json!({"status":"conflict","saved":false,
            "power_price_per_kwh":"0.25","power_currency":"GBP"})
            )
        );
    }
    assert_eq!(
        get(&app).await,
        json!({"electricity_price_per_kwh":"0.25","power_currency":"GBP","_secrets":{}})
    );
    let unrelated = json!({"data":{"worker_c7_rent":"7"},"expected_tariff":stale});
    assert_eq!(
        owner(&app, "POST", CONFIG, unrelated).await.1,
        json!({"status":"saved"})
    );
    assert_eq!(get(&app).await["worker_c7_rent"], "7");
    let clear = json!({"data":{"electricity_price_per_kwh":""},"expected_tariff":{"price":"0.25","currency":"GBP"}});
    assert_eq!(
        owner(&app, "POST", CONFIG, clear).await.1,
        json!({"status":"cleared"})
    );
    assert_eq!(save(&app, json!({"power_price_per_kwh":"1"})).await.0, 200);
    let both = json!({"power_price_per_kwh":"","electricity_price_per_kwh":""});
    assert_eq!(
        save(&app, both.clone()).await.1,
        json!({"status":"cleared"})
    );
    assert_eq!(save(&app, both).await.1, json!({"status":"saved"}));
}

#[tokio::test]
async fn injected_health_preserves_order_and_rejection_wins_over_coverage() {
    let app = routes();
    let mut fixture = seed();
    fixture["services"][1] = json!({"slug":"alpha","rejected":true,"fields":[
        {"name":"slot","present":true,"health":{"status":"fresh","age_hours":4,"expected_lifetime_hours":8}},
        {"name":"cover","present":true,"durable":true},
        {"name":"second","present":true,"health":{"status":"fresh","age_hours":1,"expires_at":"2030-01-01T00:00:00+00:00","expected_lifetime_hours":12}},
        {"name":"empty","present":false,"health":{"status":"fresh","age_hours":7}}
    ]});
    let (code, rows) = call(&app, "viewer", "GET", HEALTH, fixture, Value::Null).await;
    assert_eq!(code, 200);
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(
        rows[0],
        json!({"service":"demo","field":"primary","age_hours":2.4,
        "expected_lifetime_hours":24,"status":"fresh","durable_alternative_missing":["backup"]})
    );
    assert_eq!(rows[1]["field"], "slot");
    assert_eq!(rows[1]["status"], "likely_expired");
    assert!(rows[1]["expected_lifetime_hours"].is_null());
    assert!(rows[1]["why"].as_str().unwrap().contains("rejected"));
    assert_eq!(rows[2]["expected_lifetime_hours"], 12);
    assert_eq!(rows[2]["status"], "likely_expired");
    assert_eq!(rows[2]["expires_at"], "2030-01-01T00:00:00+00:00");
}

#[tokio::test]
async fn empty_replay_and_single_price_clear_match_the_unconditional_path() {
    let app = routes();
    assert_eq!(
        call(&app, "owner", "GET", CONFIG, json!({}), Value::Null).await,
        (200, json!({"_secrets":{}}))
    );
    assert_eq!(owner(&app, "POST", CONFIG, json!([{}, null])).await.0, 422);
    assert_eq!(
        save(&app, json!({"power_price_per_kwh":"0.73"})).await.0,
        200
    );
    assert_eq!(
        save(&app, json!({"power_price_per_kwh":""})).await,
        (200, json!({"status":"saved"}))
    );
    assert_eq!(
        get(&app).await,
        json!({"_secrets":{},"power_price_per_kwh":""})
    );
}
