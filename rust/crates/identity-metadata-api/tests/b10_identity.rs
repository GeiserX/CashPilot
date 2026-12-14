use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_identity_metadata_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const ROOT: &str = "/api/identities";
const OWNER: Option<(i64, &str)> = Some((1, "owner"));

fn scenario() -> Value {
    let example = include_str!("../README.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    serde_json::from_str(example).unwrap()
}

async fn send(
    app: &Router,
    fixture: &Value,
    caller: Option<(i64, &str)>,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(fixture.clone()));
    if let Some((uid, role)) = caller {
        req = req.extension(Caller {
            uid,
            role: role.into(),
        });
    }
    let payload = if body.is_null() {
        Body::empty()
    } else {
        req = req.header("content-type", "application/json");
        Body::from(body.to_string())
    };
    let response = app
        .clone()
        .oneshot(req.body(payload).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

async fn ids(app: &Router, fixture: &Value) -> Vec<i64> {
    let (status, rows) = send(app, fixture, OWNER, "GET", ROOT, Value::Null).await;
    assert_eq!(status, 200, "{rows}");
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn positional_array_bodies_never_change_the_ledger() {
    let app = routes();
    let fixture = scenario()["fixture"].clone();
    let before = ids(&app, &fixture).await;
    let (status, reply) = send(
        &app,
        &fixture,
        OWNER,
        "POST",
        ROOT,
        json!(["demo", "Public field", 1, null, 73]),
    )
    .await;
    assert_eq!(status, 400, "{reply}");
    let (status, reply) = send(
        &app,
        &fixture,
        OWNER,
        "POST",
        "/api/identities/7/change",
        json!([72, true, true, {"1": "7"}]),
    )
    .await;
    assert_eq!(status, 422, "{reply}");
    assert_eq!(ids(&app, &fixture).await, before);
    // The same requests as objects still work.
    let (status, reply) = send(
        &app,
        &fixture,
        OWNER,
        "POST",
        ROOT,
        json!({"slug":"demo","label":"Public field","worker_id":1,"record_id":73}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
}

#[tokio::test]
async fn manual_only_names_are_rejected_on_deploy_rows() {
    let mut fixture = scenario()["fixture"].clone();
    fixture["rows"].as_array_mut().unwrap().push(json!(
        {"id":20,"slug":"demo","worker_id":3,"key":"Extra label","kind":"env","status":"active"}
    ));
    let (status, reply) = send(&routes(), &fixture, OWNER, "GET", ROOT, Value::Null).await;
    assert_eq!(status, 422, "{reply}");
    let mut fixture = scenario()["fixture"].clone();
    fixture["rows"].as_array_mut().unwrap().push(json!(
        {"id":20,"slug":"demo","worker_id":3,"key":"Extra label","kind":"manual","status":"manual"}
    ));
    let (status, reply) = send(&routes(), &fixture, OWNER, "GET", ROOT, Value::Null).await;
    assert_eq!(status, 200, "{reply}");
}
