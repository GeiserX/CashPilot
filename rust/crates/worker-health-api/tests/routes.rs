use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_health_api::{Caller, Fixture, layers, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const LAYERS: &str = "/api/layers";
const CHOICE: &str = "/api/workers/7/runtime-choice";
const REPORTS: [(&str, u16); 4] = [
    ("/api/workers/7/isolation-check", 120),
    ("/api/workers/7/secure-vm/selftest", 15),
    ("/api/workers/7/gvisor-check", 180),
    ("/api/workers/7/isolation", 60),
];

async fn send(
    router: &Router,
    role: &str,
    path: &str,
    fixture: &Value,
    body: Value,
    expected: u16,
) -> Value {
    let mut request = Request::builder()
        .method(if path == LAYERS { "GET" } else { "POST" })
        .uri(path)
        .header("content-type", "application/json")
        .extension(Fixture(fixture.clone()));
    if !role.is_empty() {
        request = request.extension(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(status, expected, "{path} {bytes:?}");
    serde_json::from_slice(&bytes).unwrap()
}

fn input() -> Value {
    json!({
        "now":1000,
        "catalog":{"sample":{"name":"Sample"}, "second":{}},
        "custom_services":["custom-demo"],
        "workers":[{
            "id":7,"client_id":"sample-worker","status":"online","has_url":true,
            "system_info":{
                "os":"Linux","features":["runtime_choice","gvisor_check","secure_vm"],
                "layers":{"runtimes":[{"name":"alternate","gvisor":true,"hostnet":true}],
                    "kvm":true,"pins":{"default":null,"overrides":{},"extra":"hidden"},
                    "gvisor_check":{"state":"green","runtimes":[{"name":"alternate","kernel":true,"extra":"hidden"}]}},
                "isolation":{"mode":"on","fence":{"state":"applied"}},
                "secure_vm":{"host":"Demo","fence":{"state":"ok","checked_at":400}}
            },
            "containers":[
                {"slug":"sample","deployed_by":"external"},
                {"slug":"sample","runtime":"alternate","network":"cashpilot-isolated","status":"running"},
                {"slug":"sample","runtime":"runc"},
                {"slug":"second","runtime":"runc"},
                {"slug":"custom-demo"}
            ],
            "isolation":{
                "check":{"complete":true,"findings":[]},
                "selftest":{"confirmed_worker":true,"secure_vm":true,"accepted":true},
                "gvisor":{"observations":[{"name":"alternate","kernel":true,"dns":false}]},
                "enable":{"applied":true,"outside":[{"name":"z","running":false},{"name":"a","running":true}]}
            }
        },{"id":8,"system_info":{"os":" Android "}},{"id":9,"system_info":{"device_type":"desktop"}}]
    })
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_trusted_caller_supplies_roles() {
    let router = routes();
    let f = json!({"role":"owner"});
    for (role, status, message) in [
        ("", 401, "Not authenticated"),
        ("reader", 403, "Read-only token"),
        ("writer", 403, "Owner access required"),
        ("viewer", 403, "Owner access required"),
        ("fleet", 403, "The fleet key only enrolls workers"),
    ] {
        for path in REPORTS.map(|p| p.0).into_iter().chain([CHOICE]) {
            assert_eq!(
                send(
                    &router,
                    role,
                    path,
                    &f,
                    json!({"choice":null,"role":"owner"}),
                    status
                )
                .await["detail"],
                message
            );
        }
    }
    for (role, status) in [
        ("", 401),
        ("fleet", 403),
        ("reader", 200),
        ("viewer", 200),
        ("writer", 200),
    ] {
        send(&router, role, LAYERS, &f, Value::Null, status).await;
    }
    for (path, status) in [
        (REPORTS[0].0, 405),
        ("/api/workers/7/secure-vm/commands", 404),
    ] {
        let request = Request::get(path)
            .extension(Caller {
                uid: 1,
                role: "owner".into(),
            })
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router
                .clone()
                .oneshot(request)
                .await
                .unwrap()
                .status()
                .as_u16(),
            status
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn layer_view_filters_inventory_and_projects_only_public_facts() {
    let mut f = input();
    for key in ["containers", "system_info"] {
        f["workers"][0][key] = json!(f["workers"][0][key].to_string());
    }
    let view = send(&routes(), "reader", LAYERS, &f, Value::Null, 200).await;
    assert!(view["commands"]["error"].is_string());
    assert_eq!(view["workers"].as_object().unwrap().len(), 1);
    assert!(!view.to_string().contains("hidden"));
    let w = &view["workers"]["7"];
    assert_eq!(w["gvisor"], json!({"state":"installed","why":""}));
    assert_eq!(w["check"]["state"], "green");
    assert_eq!(w["can_check"], true);
    assert_eq!(w["earners"].as_array().unwrap().len(), 3);
    assert_eq!(
        w["earners"][0],
        json!({
            "slug":"sample","service":"Sample","runtime":"gvisor","runtime_name":"alternate",
            "status":"running","vm":true,"fence":true,"choice":null,"locked":null
        })
    );
    assert!(w["earners"][1]["fence"].is_null());
}

#[test]
fn incomplete_reports_and_vm_age_do_not_imply_success() {
    let f = input();
    let info = &f["workers"][0]["system_info"];
    for (now, state) in [
        (399.0, "unknown"),
        (400.0, "ok"),
        (1000.0, "ok"),
        (1000.1, "stale"),
    ] {
        assert_eq!(layers::secure_vm(info, now)["state"], state);
    }
    let mut info = info.clone();
    info["secure_vm"]["fence"] = json!({"state":"failed","reason":"é".repeat(201)});
    let vm = layers::secure_vm(&info, 0.0);
    assert_eq!(vm["state"], "failed");
    assert_eq!(vm["reason"].as_str().unwrap().chars().count(), 200);
    let c = json!({"network":"cashpilot-isolated"});
    for (state, result) in [
        ("applied", Some(true)),
        ("n/a", None),
        ("failed", Some(false)),
        ("reduced", Some(false)),
    ] {
        info["isolation"]["fence"]["state"] = json!(state);
        assert_eq!(layers::fence(&c, &info), result);
    }
    info["layers"]["proxy_runtimes"] = json!([]);
    assert_eq!(layers::gvisor_state(&info).0, "missing");
    info["layers"] = json!({"runtimes":null});
    assert_eq!(layers::gvisor_state(&info).0, "unknown");
    info["os"] = json!("Linux-Unraid");
    assert_eq!(layers::gvisor_state(&info).0, "unsupported");
    let report = json!({"runtimes":[null,{"name":"runsc-test","gvisor":false}]});
    assert_eq!(layers::kind(&json!("runsc-test"), &report), Some("runc"));
    assert_eq!(layers::kind(&json!("runsc-other"), &report), Some("gvisor"));
}

#[tokio::test(flavor = "current_thread")]
async fn gvisor_check_view_keeps_only_well_formed_removable_leftovers() {
    let router = routes();
    let mut f = input();
    let probe = json!({"name": "cashpilot-gvisor-probe-12345678", "id": "a".repeat(64)});
    let check = &mut f["workers"][0]["system_info"]["layers"]["gvisor_check"];
    check["leftovers"] = json!(["somebody-elses-container"]);
    check["removable_leftovers"] = json!([
        probe,
        42,
        "cashpilot-gvisor-probe-87654321",
        {"name": "no-id"},
        {"name": "bad-id", "id": 7},
        {"name": "short-id", "id": "a".repeat(12)},
        {"name": "not-hex", "id": "g".repeat(64)},
        {"name": "upper-case", "id": "A".repeat(64)}
    ]);
    let body = send(&router, "owner", "/api/layers", &f, json!({}), 200).await;
    assert_eq!(
        body["workers"]["7"]["check"]["removable_leftovers"],
        json!([probe]),
        "{body}"
    );
    assert!(
        body["workers"]["7"]["check"].get("leftovers").is_none(),
        "a name that may belong to another container must not reach the page: {body}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_resets_survive_default_changes_across_clones() {
    let router = routes();
    let mut f = input();
    f["config"] = json!({"worker_sample-worker_runtime_choice":{"default":"bad","earners":{"sample":"invalid","second":"gvisor"}}});
    send(
        &router,
        "owner",
        CHOICE,
        &f,
        json!({"slug":"second","choice":null}),
        200,
    )
    .await;
    send(
        &router,
        "owner",
        CHOICE,
        &f,
        json!({"slug":"custom-demo","choice":"runc"}),
        200,
    )
    .await;
    let saved = send(
        &router,
        "owner",
        CHOICE,
        &f,
        json!({"choice":"gvisor"}),
        200,
    )
    .await;
    assert_eq!(saved["default"], "gvisor");
    assert_eq!(saved["earners"][0]["choice"], "gvisor");
    assert!(saved["earners"][1]["choice"].is_null());
    assert_eq!(saved["earners"][2]["choice"], "runc");
    assert!(saved["earners"][2]["runtime"].is_null());
    let read = send(&router, "reader", LAYERS, &f, Value::Null, 200).await;
    assert_eq!(read["workers"]["7"], saved);
    let fresh = send(&routes(), "reader", LAYERS, &f, Value::Null, 200).await;
    assert!(fresh["workers"]["7"]["default"].is_null());
    assert_eq!(fresh["workers"]["7"]["earners"][1]["choice"], "gvisor");
}

#[tokio::test(flavor = "current_thread")]
async fn validation_and_lock_order_precede_all_writes() {
    let router = routes();
    let mut f = input();
    for body in [
        json!({}),
        json!({"slug":"sample"}),
        json!({"choice":5}),
        json!([]),
    ] {
        send(&router, "owner", CHOICE, &f, body, 422).await;
    }
    let excluded = "/api/workers/8/runtime-choice";
    send(
        &router,
        "owner",
        excluded,
        &f,
        json!({"choice":"other"}),
        400,
    )
    .await;
    send(&router, "owner", excluded, &f, json!({"choice":null}), 404).await;
    send(
        &router,
        "owner",
        CHOICE,
        &f,
        json!({"slug":"custom-other","choice":null}),
        404,
    )
    .await;
    let body = json!({"slug":"sample","choice":"gvisor"});
    f["catalog"]["sample"]["docker"] =
        json!({"runtime":"runc","runtime_reason":"Catalog constraint.","cap_add":["cap_net_raw"]});
    f["workers"][0]["system_info"]["layers"]["pins"]["overrides"] = json!({"sample":"runc"});
    let denied = send(&router, "owner", CHOICE, &f, body.clone(), 409).await;
    assert_eq!(
        denied["detail"],
        "Sample must run under runc: Catalog constraint."
    );
    f["catalog"]["sample"]["docker"]["runtime"] = Value::Null;
    let denied = send(&router, "owner", CHOICE, &f, body.clone(), 409).await;
    assert!(denied["detail"].as_str().unwrap().contains("sample=runc"));
    f["catalog"]["sample"]["docker"]["network_mode"] = json!("host");
    let denied = send(&router, "owner", CHOICE, &f, body.clone(), 409).await;
    assert!(denied["detail"].as_str().unwrap().contains("raw sockets"));
    let read = send(&router, "reader", LAYERS, &f, Value::Null, 200).await;
    assert!(read["workers"]["7"]["earners"][0]["choice"].is_null());
    f["workers"][0]["system_info"]["layers"]["runtimes"][0]["net_raw"] = json!(true);
    send(&router, "owner", CHOICE, &f, body, 200).await;
}

#[tokio::test(flavor = "current_thread")]
async fn worker_replay_ignores_submitted_observations_and_never_updates_heartbeat() {
    let router = routes();
    let f = input();
    let body = json!({"enable":false,"busy":true,"status":"made-up"});
    let mut reports = Vec::new();
    for (path, _) in REPORTS {
        reports.push(send(&router, "owner", path, &f, body.clone(), 200).await);
    }
    assert_eq!(reports[0]["status"], "isolated");
    assert_eq!(reports[1], json!({"status":"asked"}));
    assert_eq!(reports[2]["state"], "red");
    assert_eq!(reports[3]["earners_outside"], json!(["a"]));
    assert_eq!(reports[3]["earners_outside_restarting"], json!([]));
    assert_eq!(reports[3]["earners_outside_stopped"], json!(["z"]));
    assert_eq!(
        send(&router, "reader", LAYERS, &f, Value::Null, 200).await["workers"]["7"]["check"]["state"],
        "green"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn worker_errors_are_projected_by_the_server() {
    let router = routes();
    let mut f = input();
    f["workers"][0]["isolation"] =
        json!({"check":{"busy":true},"enable":{"conflict":"Pending\n  observation"}});
    for (index, status, code) in [
        (0, 409, "isolation_check_busy"),
        (2, 503, "gvisor_check_unavailable"),
    ] {
        let denied = send(&router, "owner", REPORTS[index].0, &f, Value::Null, status).await;
        assert_eq!(denied["detail"]["error"], code);
        assert!(denied["detail"]["message"].is_string());
    }
    let denied = send(&router, "owner", REPORTS[1].0, &f, Value::Null, 503).await;
    assert!(
        denied["detail"]
            .as_str()
            .unwrap()
            .starts_with("The worker refused")
    );
    let denied = send(&router, "owner", REPORTS[3].0, &f, Value::Null, 409).await;
    assert_eq!(denied["detail"], "Pending observation");
    f["workers"][0]["isolation"]["selftest"] = json!({"confirmed_worker":true,"secure_vm":false});
    let missing = send(&router, "owner", REPORTS[1].0, &f, Value::Null, 404).await;
    assert_eq!(missing["detail"], "This worker is not a Secure VM");
}

#[tokio::test(flavor = "current_thread")]
async fn readiness_order_and_timeout_are_specific_to_the_operation() {
    let router = routes();
    let mut f = input();
    send(
        &router,
        "owner",
        "/api/workers/invalid/isolation",
        &f,
        Value::Null,
        422,
    )
    .await;
    send(
        &router,
        "owner",
        "/api/workers/10/isolation",
        &f,
        Value::Null,
        404,
    )
    .await;
    send(
        &router,
        "owner",
        "/api/workers/9/isolation",
        &f,
        Value::Null,
        409,
    )
    .await;
    f["workers"][0]["transport"] = json!("timeout");
    for (path, seconds) in REPORTS {
        let denied = send(&router, "owner", path, &f, Value::Null, 504).await;
        assert!(
            denied["detail"]
                .as_str()
                .unwrap()
                .contains(&format!("within {seconds} s."))
        );
    }
    f["workers"][0]["status"] = json!("offline");
    let denied = send(&router, "owner", REPORTS[0].0, &f, Value::Null, 503).await;
    assert_eq!(denied["detail"], "Worker is offline");
    f["workers"][0]["has_url"] = json!(false);
    let denied = send(&router, "owner", REPORTS[0].0, &f, Value::Null, 503).await;
    assert!(
        denied["detail"]
            .as_str()
            .unwrap()
            .starts_with("This device only reports")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn documented_examples_replay() {
    let data = include_str!("../README.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let examples: Vec<Value> = serde_json::from_str(data).unwrap();
    assert_eq!(examples.len(), 2);
    let router = routes();
    for case in examples {
        let request = Request::builder()
            .method(case["method"].as_str().unwrap())
            .uri(case["path"].as_str().unwrap())
            .extension(Caller {
                uid: case["caller"]["uid"].as_i64().unwrap(),
                role: case["caller"]["role"].as_str().unwrap().to_owned(),
            })
            .extension(Fixture(case["fixture"].clone()))
            .body(if case["body"].is_null() {
                Body::empty()
            } else {
                Body::from(case["body"].to_string())
            })
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(case["status"], response.status().as_u16());
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(
            case["expected"],
            serde_json::from_slice::<Value>(&bytes).unwrap()
        );
    }
}
