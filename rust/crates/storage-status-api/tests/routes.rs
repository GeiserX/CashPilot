use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_storage_status_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const STATUS: &str = "/api/settings/encryption-key";
const EARNERS: &str = "/api/settings/earner-secrets";
const REMOVE: &str = "/api/settings/encryption-key/remove-data-copy";
const OWNER: Option<(i64, &str)> = Some((1, "owner"));

fn replay() -> Value {
    let block = include_str!("../README.md")
        .split_once("```json")
        .unwrap()
        .1;
    serde_json::from_str(block.split_once("\n```").unwrap().0).unwrap()
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    actor: Option<(i64, &str)>,
    fixture: &Value,
    body: Body,
) -> (u16, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some((uid, role)) = actor {
        req = req.extension(Caller {
            uid,
            role: role.into(),
        });
    }
    if !fixture.is_null() {
        req = req.extension(Fixture(fixture.clone()));
    }
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 16_384).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn owner(app: &Router, path: &str, fixture: &Value) -> (u16, Value) {
    let method = if path == REMOVE { "POST" } else { "GET" };
    send(app, method, path, OWNER, fixture, Body::empty()).await
}

#[tokio::test]
async fn replay_documented_responses_across_clones() {
    let app = routes();
    let data = replay();
    for step in data["steps"].as_array().unwrap() {
        let (status, response) = send(
            &app,
            step["method"].as_str().unwrap(),
            step["path"].as_str().unwrap(),
            Some((
                step["uid"].as_i64().unwrap(),
                step["role"].as_str().unwrap(),
            )),
            &data["fixtures"][step["fixture"].as_str().unwrap()],
            Body::empty(),
        )
        .await;
        assert_eq!(json!(status), step["status"]);
        assert_eq!(response, step["response"]);
    }
    let fresh = owner(&routes(), STATUS, &data["fixtures"]["ready"]).await;
    assert_eq!(fresh.0, 200);
    assert_eq!(fresh.1["removable"], true);
}

#[tokio::test]
async fn owner_check_precedes_input_and_zero_uid_cannot_confirm() {
    let app = routes();
    for (method, path) in [("GET", STATUS), ("GET", EARNERS), ("POST", REMOVE)] {
        for (actor, code, detail) in [
            (None, 401, "Not authenticated"),
            (Some((1, "reader")), 403, "Read-only token"),
            (
                Some((1, "fleet")),
                403,
                "The fleet key only enrolls workers",
            ),
            (Some((1, "writer")), 403, "Owner access required"),
            (Some((1, "other")), 403, "Owner access required"),
        ] {
            assert_eq!(
                send(&app, method, path, actor, &Value::Null, Body::empty()).await,
                (code, json!({"detail":detail}))
            );
        }
    }
    let data = replay();
    let ready = &data["fixtures"]["ready"];
    let zero = Some((0, "owner"));
    assert_eq!(
        send(&app, "GET", STATUS, zero, ready, Body::empty())
            .await
            .0,
        200
    );
    for uid in [0, -1] {
        let (status, body) = send(
            &app,
            "POST",
            REMOVE,
            Some((uid, "owner")),
            ready,
            Body::empty(),
        )
        .await;
        assert_eq!(status, 403);
        assert_eq!(body["detail"]["error"], "step_up_api_key");
    }
}

#[tokio::test]
async fn each_observation_is_required_on_both_checks() {
    let app = routes();
    let ready = replay()["fixtures"]["ready"].clone();
    for stage in ["storage", "recheck"] {
        for (field, unsafe_value) in [
            ("file_inside", true),
            ("file_matches", false),
            ("data_present", false),
            ("data_readable", false),
            ("data_matches", false),
        ] {
            let mut test = ready.clone();
            test[stage][field] = json!(unsafe_value);
            assert_eq!(owner(&app, REMOVE, &test).await.0, 409, "{stage}.{field}");
        }
        let mut missing = ready.clone();
        missing[stage]
            .as_object_mut()
            .unwrap()
            .remove("file_inside");
        assert_eq!(owner(&app, REMOVE, &missing).await.0, 409);
    }
    let mut test = ready.clone();
    test.as_object_mut().unwrap().remove("recheck");
    assert_eq!(owner(&app, REMOVE, &test).await.0, 409);
    test["recheck"] = json!({"source_data":true,"data_present":true,"data_readable":true,
        "data_matches":true,"env_matches":true});
    assert_eq!(owner(&app, REMOVE, &test).await.0, 409);
    assert_eq!(owner(&app, REMOVE, &ready).await.0, 200);
}

#[tokio::test]
async fn failed_attempts_leave_the_original_observation_intact() {
    let app = routes();
    let mut test = replay()["fixtures"]["ready"].clone();
    test["confirmed"] = json!(false);
    assert_eq!(
        owner(&app, REMOVE, &test).await,
        (
            403,
            json!({"detail":{
                "error":"step_up_failed","message":"The password is not correct."
            }})
        )
    );
    test["rate_limited"] = json!(true);
    assert_eq!(
        owner(&app, REMOVE, &test).await,
        (
            429,
            json!({"detail":"Too many login attempts. Try again in a few minutes."})
        )
    );
    test["confirmed"] = json!(true);
    test["rate_limited"] = json!(false);
    test["transition_failed"] = json!(true);
    assert_eq!(
        owner(&app, REMOVE, &test).await,
        (
            500,
            json!({"detail":"Could not delete the key file: synthetic failure"})
        )
    );
    assert_eq!(owner(&app, STATUS, &test).await.1["removable"], true);
}

#[tokio::test]
async fn status_distinguishes_sources_and_copy_states() {
    let app = routes();
    for (storage, source, copy, outside) in [
        (
            json!({"source_env":true,"data_present":false}),
            "env",
            "none",
            true,
        ),
        (
            json!({"generated":true,"data_present":true}),
            "data",
            "unreadable",
            false,
        ),
        (
            json!({"source_file":true,"data_present":true,"data_readable":true,
            "file_inside":false,"file_matches":true}),
            "file",
            "different",
            false,
        ),
        (
            json!({"source_file":true,"data_present":false,"file_inside":true,
            "file_matches":true}),
            "file",
            "none",
            false,
        ),
        (
            json!({"source_env":true,"data_present":true,"data_readable":true,
            "data_matches":true,"env_matches":true}),
            "env",
            "same",
            false,
        ),
    ] {
        let (code, body) = owner(&app, STATUS, &json!({"storage":storage})).await;
        assert_eq!(code, 200);
        assert_eq!(body["source"], source);
        assert_eq!(body["data_copy"], copy);
        assert_eq!(body["outside"], outside);
        assert_eq!(body["env_same"], false);
        assert_eq!(body["removable"], false);
    }
    let data = json!({"source_data":true,"data_present":true,"data_readable":true,
        "data_matches":true,"env_matches":true});
    let test = json!({"storage":data,"confirmed":true,"recheck":data});
    assert_eq!(
        owner(&app, REMOVE, &test).await,
        (
            200,
            json!({
                "source":"data","file":null,"data_file":null,"file_inside":false,
                "data_copy":"none","env_same":true,"outside":false,"removable":false
            })
        )
    );
}

#[tokio::test]
async fn worker_shape_and_coverage_are_independent() {
    let app = routes();
    assert_eq!(owner(&app, EARNERS, &json!({})).await, (200, json!([])));
    let fixture = json!({"workers":[
        {"mode_unavailable":true,"desktop":true,"os_android":true,"containers":[
            {"shaped":true,"custom":true,"catalogued":true,"has_secret":true},
            {"shaped":true,"opted_out":true,"catalogued":true,"has_secret":true},
            {"shaped":true,"has_secret":true},
            {"catalogued":true,"has_secret":true,"secrets_file":true}
        ]},
        {"mode_env":true,"mode_file":true,"containers":[{},{"shaped":true,"catalogued":true,"has_secret":true}]}
    ]});
    assert_eq!(
        owner(&app, EARNERS, &fixture).await,
        (
            200,
            json!([
                {"worker_id":1,"worker":"","status":"","mode":"unavailable","kind":"android","in_file":0,"in_config":0},
                {"worker_id":2,"worker":"","status":"","mode":null,"kind":"docker","in_file":0,"in_config":1}
            ])
        )
    );
}

#[tokio::test]
async fn only_boolean_host_observations_are_accepted() {
    let app = routes();
    let ready = replay()["fixtures"]["ready"].clone();
    for invalid in [
        Value::Null,
        json!({}),
        json!({"storage":{"removable":true}}),
        json!({"storage":{"source_env":true,"source_data":true,"data_present":false}}),
        json!({"storage":{"source_file":true}}),
        json!({"confirmed":1}),
        json!({"confirmed":null}),
        json!({"workers":[{"containers":[{"extra":false}]}]}),
        json!({"storage":[]}),
        json!({"workers":[[]]}),
    ] {
        assert_eq!(
            owner(&app, REMOVE, &invalid).await,
            (422, json!({"detail":"Unsupported synthetic metadata"}))
        );
    }
    for (path, body) in [
        (REMOVE, Body::from(r#"{"confirmed":true}"#)),
        (
            "/api/settings/encryption-key/remove-data-copy?confirmed=true",
            Body::empty(),
        ),
    ] {
        assert_eq!(send(&app, "POST", path, OWNER, &ready, body).await.0, 422);
    }
    assert_eq!(owner(&app, REMOVE, &ready).await.0, 200);
}

#[tokio::test]
async fn only_authorized_status_can_show_host_labels_and_labels_never_decide_placement() {
    use cashpilot_storage_status_api::DisplayPaths;

    let app = routes().layer(axum::Extension(DisplayPaths {
        data_file: "sample/copy".to_owned(),
        external_file: Some("outside/other".to_owned()),
    }));
    let observation = json!({"storage": {
        "source_file":true, "data_present":true, "data_readable":true, "data_matches":true,
        "file_inside":true, "file_matches":true
    }});
    let (code, result) = owner(&app, STATUS, &observation).await;
    assert_eq!(code, 200);
    assert_eq!(result["file"], "outside/other");
    assert_eq!(result["data_file"], "sample/copy");
    assert_eq!(result["removable"], false);
    let (_, other) = owner(
        &app,
        STATUS,
        &json!({"storage":{"source_env":true,"data_present":false}}),
    )
    .await;
    assert_eq!(other["file"], Value::Null);
    let denied = send(
        &app,
        "GET",
        STATUS,
        Some((2, "viewer")),
        &observation,
        Body::empty(),
    )
    .await;
    assert_eq!(denied, (403, json!({"detail":"Owner access required"})));
}
