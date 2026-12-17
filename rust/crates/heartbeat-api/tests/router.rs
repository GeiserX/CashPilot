use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use cashpilot_fleet::worker::{Account, Registry};
use cashpilot_heartbeat::Attempt;
use cashpilot_heartbeat_api::{ActivityMode, Caller, Receipt, deliver, routes};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

fn app() -> Router {
    routes(
        Registry::new(7),
        "3.1.4".into(),
        Account {
            measured_usd: Default::default(),
            shared: Default::default(),
        },
    )
}

async fn post(app: &Router, id: Option<&str>, body: &Value) -> Response {
    let mut request = Request::post("/api/workers/heartbeat")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    if let Some(id) = id {
        request.extensions_mut().insert(Caller {
            client_id: id.into(),
            activity: ActivityMode::Disabled,
            key_kind: cashpilot_heartbeat_api::AuthKeyKind::OwnKey,
        });
    }
    app.clone().oneshot(request).await.unwrap()
}

async fn json_body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn replay_pinned_heartbeat_trace_through_tower() {
    let traces: Value =
        serde_json::from_str(include_str!("../../../compat/fleet/traces.json")).unwrap();
    let expected: Value =
        serde_json::from_str(include_str!("../../../compat/fleet/expected.json")).unwrap();
    let requests = traces["heartbeat"]["requests"].as_array().unwrap();
    let replies = expected["heartbeat"].as_array().unwrap();
    let callers = [
        "box", "box", "box", "other", "desk", "desk", "box", "box", "box", "box", "box",
    ];
    assert_eq!(requests.len(), callers.len());
    assert_eq!(requests.len(), replies.len());
    let fixture = &traces["heartbeat"];
    let app = routes(
        Registry::new(fixture["first_worker_id"].as_u64().unwrap()),
        fixture["ui_version"].as_str().unwrap().to_owned(),
        serde_json::from_value(fixture.clone()).unwrap(),
    );

    for ((request, expected), caller) in requests.iter().zip(replies).zip(callers) {
        let response = post(&app, Some(caller), request).await;
        assert_eq!(response.status().as_u16(), expected["http"]);
        if !response.status().is_success() {
            assert!(response.extensions().get::<Receipt>().is_none());
            continue;
        }
        let receipt = response.extensions().get::<Receipt>().unwrap();
        assert_eq!(receipt.client_id, expected["client_id"]);
        assert_eq!(receipt.complete, expected["complete"]);
        assert_eq!(
            json!(receipt.reference_version),
            expected["reference_version"]
        );
        assert_eq!(receipt.version_skew, expected["version_skew"]);

        let mut body = expected["body"].clone();
        // The fixture spells measured zero as 0. Fleet emits floating-point USD.
        if let Some(earnings) = body.get_mut("earnings") {
            if earnings["total_usd"] == 0 {
                earnings["total_usd"] = json!(0.0);
            }
            for platform in earnings["platforms"].as_array_mut().unwrap() {
                if platform["usd"] == 0 {
                    platform["usd"] = json!(0.0);
                }
            }
        }
        assert_eq!(json_body(response).await, body);
    }
}

#[tokio::test]
async fn rejected_and_cancelled_reports_never_allocate_ids() {
    let app = app();
    for (id, body, code) in [
        (
            None,
            json!({"name":"box","caller":"box"}),
            StatusCode::UNAUTHORIZED,
        ),
        (Some(" "), json!({"name":" "}), StatusCode::FORBIDDEN),
        (
            Some("box"),
            json!({"name":"box","client_id":"other"}),
            StatusCode::FORBIDDEN,
        ),
        (Some("box"), json!({"name":"other"}), StatusCode::FORBIDDEN),
        (
            Some("box"),
            json!({"name":"box","new_client_id":"other"}),
            StatusCode::FORBIDDEN,
        ),
        (Some("box"), json!({"name":""}), StatusCode::BAD_REQUEST),
        (
            Some("box"),
            json!(["box"]),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let response = post(&app, id, &body).await;
        assert_eq!(response.status(), code);
        assert!(response.extensions().get::<Receipt>().is_none());
    }
    let (respond, answer) = oneshot::channel();
    drop(answer);
    let report = serde_json::from_value(json!({"name":"cancelled"})).unwrap();
    let caller = Caller {
        client_id: "cancelled".into(),
        activity: ActivityMode::Disabled,
        key_kind: cashpilot_heartbeat_api::AuthKeyKind::OwnKey,
    };
    deliver(&app, Some(caller), Attempt { report, respond }).await;
    let valid = post(&app, Some("fresh"), &json!({"name":"fresh"})).await;
    assert_eq!(json_body(valid).await["worker_id"], 7);
}

#[tokio::test]
async fn partial_reads_override_listed_inventory_and_only_post_is_supported() {
    let app = app();
    for info in [
        json!({"containers_listed":true, "routes_read":false}),
        json!({"containers_listed":true, "proxied_listed":false}),
        json!({"containers_listed":false, "proxied":[]}),
    ] {
        let report = json!({"name":"box","containers":[{"slug":"a"}],"system_info":info});
        let response = post(&app, Some("box"), &report).await;
        assert!(!response.extensions().get::<Receipt>().unwrap().complete);
    }
    let request = Request::get("/api/workers/heartbeat")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn malformed_protocol_is_accepted_not_422() {
    let app = app();
    for bad in [
        json!("1"),
        json!(-1),
        json!(1.0),
        json!(4294967296_u64),
        json!({}),
    ] {
        let response = post(&app, Some("box"), &json!({"name": "box", "protocol": bad})).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "malformed protocol {bad} must not be rejected with 422"
        );
    }
}
