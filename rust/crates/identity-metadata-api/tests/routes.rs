use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_identity_metadata_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const ROOT: &str = "/api/identities";
const REUSE: &str = "/api/identities/reuse/demo?key=FIELD";
const CHANGE: &str = "/api/identities/7/change";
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

struct Replay {
    app: Router,
    fixture: Value,
}

impl Replay {
    fn new() -> Self {
        Self {
            app: routes(),
            fixture: scenario()["fixture"].clone(),
        }
    }

    async fn request(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let (status, response) = send(&self.app, &self.fixture, OWNER, method, path, body).await;
        assert_eq!(status, expected, "{method} {path} {response}");
        response
    }

    async fn get(&self, path: &str) -> Value {
        self.request("GET", path, Value::Null, 200).await
    }
}

#[tokio::test]
async fn replay_readme() {
    let replay = scenario();
    let app = routes();
    for step in replay["steps"].as_array().unwrap() {
        let caller = &step["caller"];
        let (status, response) = send(
            &app,
            &replay["fixture"],
            Some((
                caller["uid"].as_i64().unwrap(),
                caller["role"].as_str().unwrap(),
            )),
            step["method"].as_str().unwrap(),
            step["path"].as_str().unwrap(),
            step["body"].clone(),
        )
        .await;
        assert_eq!(step["status"], status, "{response}");
        if let Some(expected) = step.get("response") {
            assert_eq!(&response, expected);
        }
        if let Some(error) = step.get("error") {
            assert_eq!(&response["detail"]["error"], error);
        }
    }
}

#[tokio::test]
async fn all_routes_check_owner_before_fixture_or_body_errors() {
    let app = routes();
    for (method, path) in [
        ("GET", ROOT),
        ("POST", ROOT),
        ("DELETE", "/api/identities/7"),
        ("POST", CHANGE),
        ("GET", REUSE),
    ] {
        for caller in [
            None,
            Some((1, "reader")),
            Some((2, "writer")),
            Some((3, "viewer")),
            Some((4, "fleet")),
            Some((0, "owner")),
            Some((-1, "owner")),
            Some((1, "other")),
        ] {
            let (status, response) =
                send(&app, &json!({}), caller, method, path, Value::Null).await;
            assert_eq!(status, if caller.is_none() { 401 } else { 403 });
            assert!(response["detail"].is_string());
        }
    }
}

#[tokio::test]
async fn inventory_order_copy_labels_and_delete_rules() {
    let mut r = Replay::new();
    r.fixture["rows"].as_array_mut().unwrap().extend([
        json!({"id":9,"worker_id":2,"slug":"demo","key":"FIELD","kind":"env","status":"active","instance":"u2.1"}),
        json!({"id":10,"worker_id":2,"slug":"demo","key":"FIELD","kind":"env","status":"active","instance":"u1","expired":true}),
        json!({"id":11,"worker_id":2,"slug":"demo","key":"FIELD","kind":"env","status":"active","instance":"p3"}),
        json!({"id":12,"worker_id":4,"slug":"demo","key":"FIELD","kind":"node","status":"active"}),
        json!({"id":13,"worker_id":1,"slug":"demo","key":"FIELD","kind":"env","status":"retired"}),
    ]);
    let rows = r.get(ROOT).await;
    let ids: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [7, 8, 11, 10, 9, 12, 13]);
    assert_eq!(rows[0]["changeable"], true);
    assert_eq!(rows[0]["forgettable"], false);
    assert_eq!(rows[0]["label"], "Public field");
    assert_eq!(rows[0]["masked"], "...");
    assert!(rows[0].get("record_id").is_none());
    assert_eq!(rows[2]["copy"], "through proxy 3");
    assert_eq!(rows[2]["changeable"], false);
    assert_eq!(rows[3]["copy"], "deploy not confirmed");
    assert_eq!(rows[3]["forgettable"], true);
    assert_eq!(rows[4]["copy"], "copy 2, deploy not confirmed");
    assert_eq!(rows[4]["pending"], true);
    assert_eq!(rows[4]["forgettable"], false);
    assert_eq!(rows[5]["worker"], "a removed worker (#4)");
    assert_eq!(rows[5]["label"], "Node identity");
    assert_eq!(r.get(REUSE).await, json!([]));
    for (id, status) in [
        (7, 409),
        (9, 409),
        (11, 409),
        (12, 200),
        (10, 200),
        (13, 200),
        (13, 404),
    ] {
        let reply = r
            .request("DELETE", &format!("{ROOT}/{id}"), Value::Null, status)
            .await;
        if id == 9 {
            assert!(reply["detail"].as_str().unwrap().contains("6 h"));
        }
    }
    assert_eq!(r.get(ROOT).await.as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn manual_creation_validates_scope_normalizes_and_deduplicates() {
    let r = Replay::new();
    let create = json!({"slug":"demo","label":"  PUBLIC   field ","worker_id":1,"record_id":73});
    for (field, bad, status) in [
        ("worker_id", json!(true), 400),
        ("worker_id", json!(4), 404),
        ("slug", json!("missing"), 404),
        ("copy", json!(0), 400),
        ("copy", json!(33), 400),
        ("copy", json!(true), 400),
        ("label", json!("Other"), 422),
        ("label", json!("Extra label"), 400),
        ("label", json!("bad!"), 400),
        ("record_id", json!(74), 400),
        ("record_id", json!(71), 409),
        ("unexpected", json!(true), 400),
    ] {
        let mut body = create.clone();
        body[field] = bad;
        r.request("POST", ROOT, body, status).await;
    }
    assert_eq!(
        r.request("POST", ROOT, create.clone(), 200).await,
        json!({"id":9})
    );
    let mut duplicate = create;
    duplicate["label"] = json!("field");
    duplicate["copy"] = json!("");
    r.request("POST", ROOT, duplicate.clone(), 409).await;
    duplicate["copy"] = json!(32);
    r.request("POST", ROOT, duplicate, 200).await;
    let rows = r.get(ROOT).await;
    assert_eq!(rows[2]["kind"], "manual");
    assert_eq!(rows[2]["source"], "manual");
    assert_eq!(rows[2]["copy"], "");
    assert_eq!(rows[3]["copy"], "copy 32");
    let offers = r.get(REUSE).await;
    assert_eq!(offers.as_array().unwrap().len(), 1);
    assert_eq!(offers[0]["key"], "FIELD");
    assert_eq!(offers[0]["in_use_on"], json!(["Box C"]));
    assert_eq!(
        r.get(&format!("{REUSE}&worker_id=3")).await[0]["in_use_on"],
        json!([])
    );
}

#[tokio::test]
async fn reuse_deduplicates_in_list_order_and_merges_existing_workers() {
    let mut r = Replay::new();
    r.fixture["records"]["72"]["used_by"] = json!([3, 2, 6]);
    r.fixture["rows"].as_array_mut().unwrap().extend([
        json!({"id":9,"worker_id":1,"slug":"demo","key":"FIELD","kind":"env","status":"retired","record_id":72}),
        json!({"id":10,"worker_id":1,"slug":"demo","key":"FIELD","kind":"manual","status":"manual","record_id":72}),
        json!({"id":11,"worker_id":1,"slug":"demo","key":"FIELD","kind":"manual","status":"manual","record_id":73}),
        json!({"id":12,"worker_id":1,"slug":"demo","key":"FIELD","kind":"node","status":"retired","record_id":71})
    ]);
    let offers = r.get(REUSE).await;
    assert_eq!(offers.as_array().unwrap().len(), 2);
    assert_eq!(offers[0]["id"], 11);
    assert_eq!(offers[1]["id"], 10);
    assert_eq!(offers[1]["in_use_on"], json!(["Box B", "Box C"]));
    r.request("GET", "/api/identities/reuse/demo", Value::Null, 404)
        .await;
    r.request("GET", &format!("{REUSE}&worker_id=x"), Value::Null, 422)
        .await;
}

#[tokio::test]
async fn change_requires_matching_target_and_independent_sharing_consent() {
    let r = Replay::new();
    let initial = r.get(ROOT).await;
    let mut body = json!({"record_id":72,"replace_existing":true,"expected_containers":{"1":"7"}});
    let shared = r.request("POST", CHANGE, body.clone(), 409).await;
    assert_eq!(shared["detail"]["error"], "identity_in_use");
    assert!(
        shared["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("Box B")
    );
    body["allow_shared_identity"] = json!(true);
    for (key, v, status) in [
        ("record_id", json!(71), 400),
        ("record_id", json!(74), 400),
        ("record_id", json!(99), 400),
        ("allow_shared_identity", json!(1), 422),
        ("replace_existing", json!(false), 409),
        ("expected_containers", Value::Null, 409),
        ("expected_containers", json!({"1":"8"}), 409),
        ("expected_containers", json!({"1":7}), 422),
        ("extra", json!(true), 422),
    ] {
        let mut attempt = body.clone();
        attempt[key] = v;
        let response = r.request("POST", CHANGE, attempt, status).await;
        if status == 409 {
            assert_eq!(response["detail"]["error"], "confirm_deploy_targets");
            assert_eq!(response["detail"]["expected_containers"], json!({"1":"7"}));
        }
    }
    assert_eq!(initial, r.get(ROOT).await);
    assert_eq!(
        r.request("POST", CHANGE, body.clone(), 200).await,
        json!({"id":9,"status":"metadata_changed"})
    );
    r.request("POST", CHANGE, body.clone(), 409).await;
    assert_eq!(r.get(REUSE).await[0]["id"], 7);
    body["record_id"] = json!(71);
    body["expected_containers"] = json!({"1":"9"});
    assert_eq!(
        r.request("POST", "/api/identities/9/change", body, 200)
            .await["id"],
        7
    );
    assert_eq!(r.get(REUSE).await[0]["in_use_on"], json!(["Box B"]));
}

#[tokio::test]
async fn unsupported_or_missing_evidence_fails_closed() {
    let body = json!({"record_id":72,"allow_shared_identity":true,"replace_existing":true,"expected_containers":{"1":"7"}});
    for (field, flag, status) in [
        ("recorded", false, 409),
        ("simple_change", false, 422),
        ("unexpected", true, 422),
    ] {
        let mut r = Replay::new();
        r.fixture["rows"][1][field] = json!(flag);
        r.request("POST", CHANGE, body.clone(), status).await;
    }
    let mut r = Replay::new();
    r.fixture["services"]["demo"]["deployable"] = json!(false);
    assert_eq!(r.get(ROOT).await[0]["changeable"], false);
    r.request("POST", CHANGE, body.clone(), 409).await;
    r.request("POST", "/api/identities/99/change", body, 404)
        .await;
    r.request("DELETE", "/api/identities/bad", Value::Null, 422)
        .await;
    r.fixture["workers"]["1"] = json!("Another box");
    r.request("GET", ROOT, Value::Null, 422).await;
}

#[tokio::test]
async fn rejects_unapproved_rows_and_incomplete_change_observations() {
    for (field, invalid) in [
        ("id", json!(7)),
        ("slug", json!("Other")),
        ("key", json!("Other")),
        ("instance", json!("u2.bad")),
        ("record_id", json!(74)),
        ("kind", json!("unknown")),
        ("status", json!("manual")),
    ] {
        let mut r = Replay::new();
        r.fixture["rows"][0][field] = invalid;
        let response = r.request("GET", ROOT, Value::Null, 422).await;
        assert_eq!(response, json!({"detail":"Unsupported synthetic metadata"}));
    }

    let mut r = Replay::new();
    r.fixture["rows"][0]["record_id"] = Value::Null;
    let before = r.get(ROOT).await;
    assert_eq!(before[1]["readable"], false);
    r.request(
        "POST",
        CHANGE,
        json!({
            "record_id":72, "allow_shared_identity":true,
            "replace_existing":true, "expected_containers":{"1":"7"}
        }),
        422,
    )
    .await;
    assert_eq!(before, r.get(ROOT).await);
}
