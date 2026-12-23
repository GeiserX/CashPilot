use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_claims_api::{Caller, Fixture, rewards, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(app: &Router, fixture: &Value, role: &str, method: &str, path: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json")
        .extension(Fixture(fixture.clone()))
        .extension(Caller {
            uid: 4,
            role: role.into(),
        })
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn pool_fixture(status_obs: Value) -> Value {
    json!({
        "now": "2026-12-09T15:30:00+00:00",
        "local_now": "2026-12-09T16:30:00+01:00",
        "in_use": ["pool"],
        "services": [{
            "slug": "pool",
            "name": "Pool",
            "daily_reward": {
                "exists": true,
                "window": "month",
                "what": "MYST",
                "how": "click",
                "url": "https://example.test",
                "auto_claim": {"verdict": "allowed"}
            }
        }],
        "observations": {
            "pool": {
                "adapter": true,
                "account": 1,
                "status": status_obs
            }
        }
    })
}

#[tokio::test]
async fn boolean_award_amount_true_returns_due_and_preserves_rejections() {
    let due = rewards::award(&json!({"status": "awarded", "amount": true}));
    assert_eq!(due.result, "due");
    assert_eq!(due.amount, Some(1.0));
    assert_eq!(due.currency.as_deref(), Some("MYST"));

    let not_due = rewards::award(&json!({"status": "awarded", "amount": false}));
    assert_eq!(not_due.result, "not_due");
    assert_eq!(not_due.amount, None);

    let neg = rewards::award(&json!({"status": "awarded", "amount": -1}));
    assert_eq!(neg.result, "error");
    assert_eq!(neg.detail, "unexpected answer");

    let inf = rewards::award(&json!({"status": "awarded", "amount": "Infinity"}));
    assert_eq!(inf.result, "error");
    assert_eq!(inf.detail, "unexpected answer");

    let app = routes();
    let fixture = pool_fixture(json!({"status": "awarded", "amount": true}));
    let (status, body) = send(&app, &fixture, "owner", "POST", "/api/claims/pool/check").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "due");
    assert_eq!(body["due"], true);
    assert_eq!(body["amount"], 1.0);
    assert_eq!(body["currency"], "MYST");
    assert_eq!(body["last"], Value::Null);
}

#[tokio::test]
async fn oversized_limit_returns_422_int_parsing_size() {
    let app = routes();
    let fixture = pool_fixture(json!({"status": "claimed"}));

    let digits_5000 = "9".repeat(5000);
    let (status, body) = send(
        &app,
        &fixture,
        "reader",
        "GET",
        &format!("/api/claims/pool/log?limit={digits_5000}"),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["detail"][0]["type"], "int_parsing_size");
    assert_eq!(body["detail"][0]["loc"], json!(["query", "limit"]));
    assert_eq!(
        body["detail"][0]["msg"],
        "Unable to parse input string as an integer, exceeded maximum size"
    );

    let digits_4301 = "9".repeat(4301);
    let (status, body) = send(
        &app,
        &fixture,
        "reader",
        "GET",
        &format!("/api/claims/pool/log?limit={digits_4301}"),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["detail"][0]["type"], "int_parsing_size");

    let (status, body) = send(
        &app,
        &fixture,
        "reader",
        "GET",
        "/api/claims/pool/log?limit=7.0",
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let digits_4300 = "9".repeat(4300);
    let (status, body) = send(
        &app,
        &fixture,
        "reader",
        "GET",
        &format!("/api/claims/pool/log?limit={digits_4300}"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

#[test]
fn evaluate_in_uses_request_catalog_for_missing_reward_and_unavailable_errors() {
    use cashpilot_claims_api::{Memory, Op, Scene, evaluate_in};
    use cashpilot_i18n::{Catalog, source_hash};

    let en_no_reward = "This service has no daily reward in use here.";
    let en_unavailable = "Could not check";
    let es_no_reward = "Este servicio no tiene recompensa diaria en uso aquí.";
    let es_unavailable = "No se pudo comprobar";

    let english = json!({
        "claims.api.no_reward": en_no_reward,
        "api.could_not_check": en_unavailable,
    });
    let translated = json!({
        "claims.api.no_reward": {
            "text": es_no_reward,
            "source": source_hash(en_no_reward),
        },
        "api.could_not_check": {
            "text": es_unavailable,
            "source": source_hash(en_unavailable),
        },
    });
    let catalog = Catalog::web("es", &english, &translated);

    let caller = Caller {
        uid: 4,
        role: "owner".into(),
    };
    let mut scene: Scene =
        serde_json::from_value(pool_fixture(json!({"status": "claimed"}))).unwrap();
    assert!(scene.prepare().is_ok());

    // Desk::log missing-reward path uses the request catalog.
    let mut memory = Memory::default();
    let (res, _) = evaluate_in(
        &scene,
        &mut memory,
        &caller,
        Op::Log,
        "unknown-service",
        "",
        &json!({"limit": 10}),
        Some(&catalog),
    );
    let err = res.expect_err("unknown slug log must fail with not found");
    assert_eq!(err.0, axum::http::StatusCode::NOT_FOUND);
    assert_eq!(err.1, json!(es_no_reward));

    // Desk::item missing-reward path (via Op::Claim) uses the request catalog.
    let (res, _) = evaluate_in(
        &scene,
        &mut memory,
        &caller,
        Op::Claim,
        "unknown-service",
        "",
        &json!({}),
        Some(&catalog),
    );
    let err = res.expect_err("unknown slug claim must fail with not found");
    assert_eq!(err.0, axum::http::StatusCode::NOT_FOUND);
    assert_eq!(err.1, json!(es_no_reward));

    // Scene::local_in and Scene::now_in unavailable error paths use the request catalog.
    let mut unavailable_scene = scene.clone();
    unavailable_scene.unavailable = true;
    for op in [Op::Reminders, Op::Claims] {
        let (res, _) = evaluate_in(
            &unavailable_scene,
            &mut memory,
            &caller,
            op,
            "pool",
            "",
            &json!({}),
            Some(&catalog),
        );
        let err = res.expect_err("unavailable scene must fail with service unavailable");
        assert_eq!(err.0, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.1, json!(es_unavailable));
    }
}
