use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header, request::Builder},
    response::Response,
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn caller(uid: i64, role: &str) -> Caller {
    Caller {
        uid,
        role: role.into(),
    }
}

async fn send(app: &Router, builder: Builder, body: &'static str, status: u16) -> Response {
    let request = builder.body(Body::from(body)).unwrap();
    let method = request.method().clone();
    let uri = request.uri().clone();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), status, "{method} {uri}");
    response
}

async fn json_body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn every_canonical_method_reaches_its_group_guard() {
    let app = routes();
    for (method, path) in [
        ("GET", "/api/services"),
        ("GET", "/api/services/available"),
        ("GET", "/api/services/deployed"),
        ("GET", "/api/services/demo"),
        ("GET", "/api/collectors/meta"),
        ("GET", "/api/earnings"),
        ("GET", "/api/exchange-rates"),
        ("GET", "/api/services/demo/per-node-earnings"),
        ("GET", "/api/services/demo/producer-state"),
        ("POST", "/api/reminders/tax-export/done"),
        ("GET", "/api/audit"),
        ("GET", "/api/activity/summary"),
        ("GET", "/api/activity/container?container=demo"),
        ("POST", "/api/activity/settings"),
        ("POST", "/api/activity/delete"),
        ("POST", "/api/activity/asn/refresh"),
        ("GET", "/api/update-status"),
        ("GET", "/api/update-info"),
        ("POST", "/api/update"),
        ("GET", "/api/env-info"),
        ("GET", "/api/image-updates"),
        ("PUT", "/api/image-updates"),
        ("POST", "/api/image-updates/run"),
        ("GET", "/api/payout-registry"),
        ("GET", "/api/payout-balances"),
        ("GET", "/api/payout-receipts"),
        ("POST", "/api/payout-registry/demo/backup-confirm"),
        (
            "DELETE",
            "/api/payout-registry/demo/backup-confirm?worker_id=1",
        ),
        ("GET", "/api/fleet/summary"),
        ("GET", "/api/fleet/economics"),
        ("GET", "/api/usage"),
        ("GET", "/api/fleet/egress-groups"),
        ("GET", "/api/fleet/isolation-guide"),
    ] {
        // The activity writes validate their body before the inline owner
        // check, as FastAPI does, so they need a valid body to reach it.
        let body = match path {
            "/api/activity/settings" => r#"{"worker_id":1,"enabled":true}"#,
            "/api/activity/delete" => r#"{"worker_id":1}"#,
            _ => "",
        };
        let request = || {
            let builder = Request::builder().method(method).uri(path);
            if body.is_empty() {
                builder
            } else {
                builder.header(header::CONTENT_TYPE, "application/json")
            }
        };
        send(&app, request(), body, 401).await;
        send(&app, request().extension(caller(2, "fleet")), body, 403).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn paths_select_static_detail_and_nested_views_with_independent_inputs() {
    let app = routes();
    let observations = Observations(json!({
        "catalog":{"custom_services":{"custom-demo":{"name":"Example","image":"demo:1"}}},
        "readings":{"services":{"available":{}}},
        "fleet-summary":{"workers":[{"id":1,"status":"online"}]},
        "activity":{"audit_events":[{"id":42}]}
    }));
    let get = |path: &'static str| {
        Request::get(path)
            .extension(caller(1, "owner"))
            .extension(observations.clone())
    };
    for path in ["/api/services/available", "/api/services/deployed"] {
        assert!(
            json_body(send(&app, get(path), "", 200).await)
                .await
                .is_array()
        );
    }
    for (path, pointer, expected) in [
        ("/api/services/custom-demo", "/name", json!("Example")),
        (
            "/api/services/available/producer-state",
            "/slug",
            json!("available"),
        ),
        ("/api/fleet/summary", "/online_workers", json!(1)),
        ("/api/audit?group=catalog", "/0/id", json!(42)),
    ] {
        let body = json_body(send(&app, get(path), "", 200).await).await;
        assert_eq!(body.pointer(pointer), Some(&expected), "{path}");
    }
    send(&app, get("/api/unknown?group=activity"), "", 404).await;
    let response = send(&app, Request::post("/api/earnings"), "", 405).await;
    assert_eq!(response.headers()[header::ALLOW], "GET");
    let response = send(&app, get("/api/audit/?limit=2"), "", 307).await;
    assert_eq!(response.headers()[header::LOCATION], "/api/audit?limit=2");
}

#[tokio::test(flavor = "current_thread")]
async fn identity_and_observations_belong_to_one_request() {
    let app = routes();
    let path = "/api/services/custom-demo";
    let fixture = Observations(json!({"catalog":{"custom_services":{
        "custom-demo":{"name":"Example","image":"demo:1","command":"owner-only"}
    }}}));
    for (who, expected) in [
        (caller(1, "owner"), "owner-only"),
        (caller(2, "viewer"), ""),
    ] {
        let request = Request::get(path).extension(who).extension(fixture.clone());
        let body = json_body(send(&app, request, "", 200).await).await;
        assert_eq!(body["definition"]["command"], expected);
    }
    send(
        &app,
        Request::get(path).extension(caller(2, "viewer")),
        "",
        404,
    )
    .await;
    let request = || {
        Request::post("/api/activity/asn/refresh?uid=1&role=owner")
            .header("x-role", "owner")
            .extension(Observations(json!({"activity":{"uid":1,"role":"owner"}})))
            .extension(cashpilot_activity_api::Caller {
                uid: 1,
                role: "owner".into(),
            })
    };
    for uid in [0, 12] {
        let response = send(&app, request().extension(caller(uid, "owner")), "", 200).await;
        assert_eq!(
            response
                .extensions()
                .get::<cashpilot_activity_api::RefreshIntent>()
                .unwrap()
                .uid,
            uid
        );
    }
    let body = r#"{"uid":1,"role":"owner"}"#;
    send(&app, request(), body, 401).await;
    send(&app, request().extension(caller(2, "viewer")), body, 403).await;
}

#[tokio::test(flavor = "current_thread")]
async fn put_preserves_body_validation_and_settings_across_clones() {
    let app = routes();
    let path = "/api/image-updates";
    let put = || {
        Request::put(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(caller(1, "owner"))
            .extension(Observations(
                json!({"updates":{"config":{"image_updates":{"last_run":"2026-01-02"}}}}),
            ))
    };
    let saved = json_body(send(&app, put(), r#"{"mode":"notify","hour":19}"#, 200).await).await;
    assert_eq!(saved["settings"]["hour"], 19);
    assert_eq!(saved["settings"]["last_run"], "2026-01-02");
    let error = json_body(send(&app, put(), "{", 422).await).await;
    assert_eq!(error["detail"][0]["type"], "json_invalid");
    let get = || Request::get(path).extension(caller(1, "owner"));
    let page = send(&app, get(), "", 200).await;
    assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(json_body(page).await["settings"], saved["settings"]);
    let fresh = json_body(send(&routes(), get(), "", 200).await).await;
    assert_eq!(fresh["settings"]["mode"], "off");
}

#[tokio::test(flavor = "current_thread")]
async fn post_and_delete_share_one_confirmation_path_and_registry_state() {
    let app = routes();
    let path = "/api/payout-registry/demo/backup-confirm";
    let request = |builder: Builder| {
        builder
            .extension(caller(1, "owner"))
            .extension(Observations(json!({"payout-registry":{
                "services":[{"slug":"demo","docker":{"critical_volumes":[{"target":"/example"}]}}],
                "workers":[{"id":7,"containers":[{"slug":"demo","status":"running"}]}]
            }})))
    };
    send(&app, request(Request::post(path)), "{", 400).await;
    send(
        &app,
        request(Request::post(path)),
        r#"{"worker_id":7}"#,
        200,
    )
    .await;
    for confirmed in [true, false] {
        if !confirmed {
            send(
                &app,
                request(Request::delete(format!("{path}?worker_id=7"))),
                "",
                200,
            )
            .await;
        }
        let page = send(&app, request(Request::get("/api/payout-registry")), "", 200).await;
        assert_eq!(
            json_body(page).await["entries"][0]["backup"]["confirmed"],
            confirmed
        );
    }
}
