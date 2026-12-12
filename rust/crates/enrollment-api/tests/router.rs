use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_enrollment_api::{
    Caller, Fixture,
    model::{record_state, valid_name},
    routes,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const LIST: &str = "/api/fleet/enrollment-tokens";
const ONE: &str = "/api/fleet/enrollment-tokens/1";
const STATUS: &str = "/api/fleet/api-key";

fn enabled() -> Value {
    json!({"now":0, "configured":true, "metadata_only":true, "audit_ok":true})
}

async fn send(
    app: &Router,
    caller: Option<Caller>,
    method: &str,
    path: &str,
    fixture: Value,
    data: Value,
    status: u16,
) -> Value {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .extension(Fixture(fixture));
    if let Some(caller) = caller {
        request = request.extension(caller);
    }
    let body = if data.is_null() {
        Body::empty()
    } else {
        Body::from(data.to_string())
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), status, "{method} {path}");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn caller(role: &str) -> Caller {
    Caller {
        uid: 1,
        role: role.into(),
    }
}

async fn owner(
    app: &Router,
    method: &str,
    path: &str,
    fixture: Value,
    body: Value,
    status: u16,
) -> Value {
    send(
        app,
        Some(caller("owner")),
        method,
        path,
        fixture,
        body,
        status,
    )
    .await
}

#[tokio::test]
async fn all_operations_check_role_before_body_or_record_lookup() {
    let app = routes();
    for (method, path) in [
        ("GET", STATUS),
        ("GET", LIST),
        ("POST", LIST),
        ("GET", ONE),
        ("DELETE", ONE),
    ] {
        for (role, status, message) in [
            (None, 401, "Not authenticated"),
            (Some("reader"), 403, "Read-only token"),
            (Some("fleet"), 403, "The fleet key only enrolls workers"),
            (Some("writer"), 403, "Owner access required"),
            (Some("viewer"), 403, "Owner access required"),
            (Some("unknown"), 403, "Owner access required"),
        ] {
            assert_eq!(
                send(
                    &app,
                    role.map(caller),
                    method,
                    path,
                    enabled(),
                    Value::Null,
                    status
                )
                .await,
                json!({"detail":message})
            );
        }
    }
}

#[tokio::test]
async fn status_is_exactly_two_public_fields() {
    let app = routes();
    for (configured, from_env, source) in [
        (false, false, "none"),
        (true, false, "file"),
        (true, true, "env"),
        (false, true, "env"),
    ] {
        let f = json!({"configured":configured,"from_env":from_env});
        assert_eq!(
            owner(&app, "GET", STATUS, f, Value::Null, 200).await,
            json!({"is_set":configured,"source":source})
        );
    }
    owner(&app, "POST", STATUS, enabled(), Value::Null, 405).await;
    owner(&app, "HEAD", LIST, enabled(), Value::Null, 405).await;
    owner(
        &app,
        "POST",
        "/api/fleet/api-key/reveal",
        enabled(),
        Value::Null,
        404,
    )
    .await;
}

#[tokio::test]
async fn metadata_lives_for_one_hour_then_can_still_be_revoked() {
    let app = routes();
    let row = owner(
        &app,
        "POST",
        LIST,
        enabled(),
        json!({"name":" box-1 "}),
        200,
    )
    .await;
    assert_eq!(
        row,
        json!({"id":1,"name":"box-1","upgrade_mode":"announce",
        "created_at":"1970-01-01 00:00:00","expires_at":"1970-01-01 01:00:00",
        "client_id":null,"used_at":null,"state":"live"})
    );
    assert_eq!(
        owner(&app, "GET", LIST, json!({"now":3599}), Value::Null, 200).await,
        json!([row])
    );
    let f = json!({"now":3600,"audit_ok":false});
    let detail = owner(&app, "GET", ONE, f.clone(), Value::Null, 200).await;
    assert_eq!(detail["state"], "expired");
    assert_eq!(detail.get("worker"), Some(&Value::Null));
    assert_eq!(
        owner(&app, "DELETE", ONE, f.clone(), Value::Null, 200).await,
        json!({"status":"revoked"})
    );
    owner(&app, "DELETE", ONE, f.clone(), Value::Null, 409).await;
    assert_eq!(
        owner(&app, "GET", ONE, f, Value::Null, 200).await["state"],
        "revoked"
    );
    for method in ["GET", "DELETE"] {
        assert_eq!(
            owner(&routes(), method, ONE, enabled(), Value::Null, 404).await,
            json!({"detail":"Enrollment token not found."})
        );
    }
}

#[tokio::test]
async fn guards_and_failed_audit_do_not_leave_a_live_record() {
    let app = routes();
    let body = json!({"name":"box-1"});
    for (fixture, code) in [
        (json!({}), 503),
        (json!({"configured":true}), 501),
        (json!({"configured":true,"metadata_only":true,"now":0}), 501),
    ] {
        owner(&app, "POST", LIST, fixture, body.clone(), code).await;
    }
    for bad in [
        json!({"name":"box-1","extra":true}),
        json!({"name":"box-1","address":"unsupported"}),
        json!({"name":"box-1","ui_url":"unsupported"}),
        json!({"name":1}),
        json!({}),
    ] {
        owner(&app, "POST", LIST, enabled(), bad, 422).await;
    }
    let bad_mode = owner(
        &app,
        "POST",
        LIST,
        enabled(),
        json!({"name":"","upgrade_mode":"auto","address":"","ui_url":""}),
        400,
    )
    .await;
    assert_eq!(
        bad_mode,
        json!({"detail":"The update mode must be announce or managed."})
    );
    let bad_name = owner(
        &app,
        "POST",
        LIST,
        enabled(),
        json!({"name":"two words","address":"","ui_url":""}),
        400,
    )
    .await;
    assert_eq!(bad_name["detail"]["field"], "name");
    let mut f = enabled();
    f["audit_ok"] = json!(false);
    owner(&app, "POST", LIST, f, body, 500).await;
    let rows = owner(&app, "GET", LIST, enabled(), Value::Null, 200).await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["state"], "revoked");
}

#[tokio::test]
async fn live_cap_and_newest_fifty_use_the_whole_store() {
    let app = routes();
    let records: Vec<_> = (1..=55)
        .map(|id| {
            json!({
                "id":id,"name":format!("box-{id}"),"created_at":0,
                "expires_at":"1970-01-01 01:00:00","revoked":id>20
            })
        })
        .collect();
    let rows = owner(
        &app,
        "GET",
        LIST,
        json!({"now":0,"records":records}),
        Value::Null,
        200,
    )
    .await;
    assert_eq!(rows.as_array().unwrap().len(), 50);
    assert_eq!(rows[0]["id"], 55);
    assert_eq!(rows[49]["id"], 6);
    let body = json!({"name":"box-56","upgrade_mode":"managed"});
    owner(&app, "POST", LIST, enabled(), body.clone(), 409).await;
    owner(&app, "DELETE", ONE, enabled(), Value::Null, 200).await;
    let new = owner(&app, "POST", LIST, enabled(), body.clone(), 200).await;
    assert_eq!(new["id"], 56);
    assert_eq!(new["upgrade_mode"], "managed");
    let mut f = enabled();
    f["now"] = json!(3600);
    owner(&app, "POST", LIST, f, body, 200).await;
}

#[tokio::test]
async fn used_records_follow_public_worker_observations_only() {
    let app = routes();
    let path = format!("{ONE}?probe=1");
    let seed = json!({"now":0,"records":[{"id":1,"name":"box-1","created_at":0,
        "used_at":0,"client_id":2,"expires_at":"invalid"}]});
    let row = owner(&app, "GET", ONE, seed, Value::Null, 200).await;
    assert_eq!(row["state"], "used");
    assert_eq!(row["client_id"], "client-2");
    assert!(row["worker"].is_null());
    assert!(row["expires_at"].is_null());
    owner(&app, "DELETE", ONE, enabled(), Value::Null, 409).await;
    let mut f = json!({"now":86400,"workers":[{"id":3,"client_id":2,"online":true,"confirmed":false,"issued_at":0}]});
    let pending = owner(&app, "GET", &path, f.clone(), Value::Null, 200).await;
    assert_eq!(
        pending["worker"],
        json!({"id":3,"name":"worker-3","status":"online","enrollment":"pending"})
    );
    f["now"] = json!(86401);
    assert_eq!(
        owner(&app, "GET", &path, f.clone(), Value::Null, 200).await["worker"]["enrollment"],
        "incomplete"
    );
    f["workers"][0]["confirmed"] = json!(true);
    owner(&app, "GET", &path, f.clone(), Value::Null, 501).await;
    let plain = owner(&app, "GET", ONE, f.clone(), Value::Null, 200).await;
    assert_eq!(plain["worker"]["enrollment"], "confirmed");
    assert!(plain["worker"].get("reachable").is_none());
    for reachable in [false, true] {
        f["workers"][0]["probe_ok"] = json!(reachable);
        let view = owner(&app, "GET", &path, f.clone(), Value::Null, 200).await;
        assert_eq!(view["worker"]["reachable"], reachable);
        assert!(view["worker"].get("url").is_none());
        assert_eq!(view["worker"].get("error").is_some(), !reachable);
    }
    owner(
        &app,
        "GET",
        &format!("{ONE}?probe=maybe"),
        f,
        Value::Null,
        422,
    )
    .await;
}

#[test]
fn precedence_invalid_dates_and_name_bounds() {
    assert_eq!(record_state(true, true, "invalid", 0), "revoked");
    assert_eq!(record_state(false, true, "invalid", 0), "used");
    assert_eq!(record_state(false, false, "invalid", 0), "expired");
    assert_eq!(
        record_state(false, false, "1970-01-01T00:00:01+01:00", 0),
        "live"
    );
    assert!(valid_name(&"a".repeat(64)));
    assert!(!valid_name(&"a".repeat(65)));
    assert!(!valid_name("á"));
}

#[tokio::test]
async fn replay_documented_scenario() {
    let (_, example) = include_str!("../README.md").split_once("```json").unwrap();
    let (example, _) = example.split_once("\n```").unwrap();
    let cases: Vec<Value> = serde_json::from_str(example).unwrap();
    let app = routes();
    for case in cases {
        let actual = send(
            &app,
            Some(Caller {
                uid: case["caller"]["uid"].as_i64().unwrap(),
                role: case["caller"]["role"].as_str().unwrap().into(),
            }),
            case["method"].as_str().unwrap(),
            case["path"].as_str().unwrap(),
            case["fixture"].clone(),
            case["body"].clone(),
            u16::try_from(case["status"].as_u64().unwrap()).unwrap(),
        )
        .await;
        assert_eq!(actual, case["response"]);
    }
}
