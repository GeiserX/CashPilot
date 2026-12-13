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
