use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_import_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(app: &Router, method: &str, path: &str, body: Option<Value>, expected: u16) -> Value {
    let raw = body.map_or_else(String::new, |v| v.to_string());
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(raw))
        .unwrap();
    request.extensions_mut().insert(Fixture(Value::Null));
    request.extensions_mut().insert(Caller {
        uid: 7,
        role: "owner".into(),
    });
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, expected, "{method} {path} {parsed}");
    parsed
}

#[tokio::test]
async fn numeric_public_env_value_is_preserved_as_string() {
    let app = routes();
    let created = send(
        &app,
        "POST",
        "/api/custom-services",
        Some(json!({
            "name": "Numeric Env App",
            "image": "ghcr.io/example/app:1.0",
            "env": [
                {"key": "COUNT", "value": 123},
                {"key": "EMPTY", "value": null},
                {"key": "TEXT", "value": "ok"},
                {"key": "FLAG", "value": true},
                {"key": "SECRET_NUM", "value": 456, "secret": true}
            ]
        })),
        200,
    )
    .await;
    let slug = created["slug"].as_str().unwrap();

    let listed = send(&app, "GET", "/api/custom-services", None, 200).await;
    let svc = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["slug"] == slug)
        .expect("created custom service should be listed");
    let env = svc["definition"]["env"].as_array().unwrap();
    assert_eq!(
        env[0],
        json!({"key": "COUNT", "secret": false, "is_set": true, "value": "123"})
    );
    assert_eq!(
        env[1],
        json!({"key": "EMPTY", "secret": false, "is_set": false, "value": ""})
    );
    assert_eq!(
        env[2],
        json!({"key": "TEXT", "secret": false, "is_set": true, "value": "ok"})
    );
    assert_eq!(
        env[3],
        json!({"key": "FLAG", "secret": false, "is_set": true, "value": "True"})
    );
    assert_eq!(
        env[4],
        json!({"key": "SECRET_NUM", "secret": true, "is_set": true, "value": ""})
    );
}
