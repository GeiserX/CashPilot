//! Exercise the merged router, including the access decision before handler extraction.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    fixture: Value,
    authorized: bool,
) -> (StatusCode, Vec<u8>) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(Fixture(fixture));
    if authorized {
        request = request.extension(Authorized);
    }
    let request = request.body(Body::from(r#"{"authorized":true}"#)).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn anonymous_access_matches_the_worker_route_inventory() {
    let app = routes();
    let mut protected = 0;
    let mut public = 0;
    for line in include_str!("../../../compat/http/routes.jsonl").lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let operation = record.as_object().unwrap().keys().next().unwrap();
        let Some(pair) = operation.strip_prefix("worker ") else {
            continue;
        };
        let (method, template) = pair.split_once(' ').unwrap();
        let path = template
            .replace("{slug}", "demo")
            .replace("{proxy_id}", "3")
            .replace("{instance}", "2");
        let input = json!({"authorized":true,"health":{"worker":"sample","heartbeat":{"state":"unconfigured"},"docker":{"state":"reachable"}}});
        let (status, body) = send(&app, method, &path, input, false).await;
        if matches!(
            template,
            "/openapi.json" | "/docs" | "/docs/oauth2-redirect" | "/redoc" | "/api/health"
        ) {
            public += 1;
            assert_eq!(status, StatusCode::OK, "{pair}");
            assert_eq!(body.is_empty(), method == "HEAD", "{pair}");
        } else {
            protected += 1;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{pair}");
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"detail": "Invalid API key"}),
                "{pair}"
            );
        }
    }
    assert_eq!((public, protected), (9, 36));
}

#[tokio::test]
async fn router_clones_keep_authorization_and_observations_request_local() {
    let app = routes();
    for (name, authorized) in [("first", true), ("hidden", false), ("last", true)] {
        let fixture = json!({"inventory": {"name": name}});
        let (status, body) = send(
            &app,
            "GET",
            "/api/status?authorized=true",
            fixture,
            authorized,
        )
        .await;
        let value: Value = serde_json::from_slice(&body).unwrap();
        if authorized {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(value["name"], name);
        } else {
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(value, json!({"detail": "Invalid API key"}));
        }
    }
}

#[tokio::test]
async fn unknown_paths_and_unsupported_methods_are_routing_errors() {
    let app = routes();
    for (method, path, expected) in [
        ("GET", "/api/health/unknown", StatusCode::NOT_FOUND),
        ("POST", "/api/status", StatusCode::METHOD_NOT_ALLOWED),
        ("HEAD", "/", StatusCode::METHOD_NOT_ALLOWED),
        ("HEAD", "/api/health", StatusCode::METHOD_NOT_ALLOWED),
        ("POST", "/docs", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let (status, _) = send(&app, method, path, json!({}), false).await;
        assert_eq!(status, expected, "{method} {path}");
    }
}

#[tokio::test]
async fn the_replay_cannot_reveal_wallet_material() {
    let (status, bytes) = send(
        &routes(),
        "POST",
        "/api/containers/demo/wallet-seed",
        json!({}),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"detail":{
            "error":"step_up_rejected","message":"The password confirmation is missing or malformed. Nothing was read."
        }})
    );
}

#[tokio::test]
async fn missing_health_observations_are_unavailable() {
    let (status, bytes) = send(&routes(), "GET", "/api/health", json!({}), false).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"status":"unavailable"})
    );
}
