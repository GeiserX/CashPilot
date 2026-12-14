use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use cashpilot_net_earnings::{Caller, Earning, Inventory, Snapshot, demo_router};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(app: &Router, role: Option<Caller>, method: Method, suffix: &str) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/earnings/net{suffix}"))
        .header("x-role", "owner")
        .body(Body::empty())
        .unwrap();
    if let Some(role) = role {
        request.extensions_mut().insert(role);
    }
    app.clone().oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 32768).await.unwrap()).unwrap()
}

#[tokio::test]
async fn reject_before_observing_and_never_take_role_from_headers() {
    let app = demo_router(|_| panic!("no observations expected"));
    for (role, code, detail) in [
        (None, 401, "Not authenticated"),
        (Some(Caller::Reader), 403, "Read-only token"),
        (
            Some(Caller::Fleet),
            403,
            "The fleet key only enrolls workers",
        ),
    ] {
        let response = request(&app, role, Method::GET, "").await;
        assert_eq!(response.status(), code);
        assert_eq!(body(response).await, json!({"detail": detail}));
    }
    let invalid = request(&app, None, Method::GET, "?days=x%20y").await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body(invalid).await,
        json!({"detail": [{
            "type": "int_parsing", "loc": ["query", "days"],
            "msg": "Input should be a valid integer, unable to parse string as an integer",
            "input": "x y"
        }]})
    );
    for method in [Method::HEAD, Method::POST] {
        let response = request(&app, Some(Caller::Owner), method, "").await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET");
    }
    let redirect = request(&app, None, Method::GET, "/?days=7").await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redirect.headers()[header::LOCATION],
        "/api/earnings/net?days=7"
    );
}

#[tokio::test]
async fn only_normalized_days_reach_the_provider_and_optional_keys_are_omitted() {
    let app = demo_router(|days| {
        Some(Snapshot {
            inventory: Some(Inventory::default()),
            earned: [(
                "item".into(),
                Earning {
                    usd: Some(days as f64),
                    measured: true,
                },
            )]
            .into(),
            ..Snapshot::default()
        })
    });
    for (role, suffix, expected) in [
        (Caller::Viewer, "", 30),
        (Caller::Owner, "?days=0", 1),
        (Caller::Writer, "?days=-3", 1),
        (Caller::Viewer, "?ignored=3&days=bad&days=%2B4_00.0", 400),
    ] {
        let response = request(&app, Some(role), Method::GET, suffix).await;
        assert_eq!(response.status(), StatusCode::OK);
        let doc = body(response).await;
        assert_eq!(doc["window_days"], expected);
        assert_eq!(doc["total_gross"], expected as f64);
        assert!(doc.get("fx_unavailable").is_none());
        assert!(doc.get("watts_unavailable").is_none());
        assert!(doc.get("cost_unavailable_reason").is_none());
        assert!(doc["services"][0].get("break_even_price_per_kwh").is_none());
        assert_eq!(doc["services"][0]["net"], Value::Null);
    }
}

#[tokio::test]
async fn unavailable_snapshot_is_distinct_from_failed_inventory() {
    let app = demo_router(|_| None);
    let response = request(&app, Some(Caller::Viewer), Method::GET, "").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let app = demo_router(|_| Some(Snapshot::default()));
    let response = request(&app, Some(Caller::Viewer), Method::GET, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["watts_unavailable"], true);
}
