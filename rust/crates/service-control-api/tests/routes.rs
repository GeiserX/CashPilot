use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_service_control_api::{Caller, Fixture, Records, Replay, decode_workers, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    router: &Router,
    input: &Value,
    role: &str,
    method: &str,
    path: &str,
    status: u16,
) -> Value {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(input.clone()));
    if !role.is_empty() {
        req = req.extension(Caller {
            uid: if role == "key" { 0 } else { 5 },
            role: if role == "key" { "owner" } else { role }.into(),
        });
    }
    let response = router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let actual = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(actual, status, "{method} {path} {bytes:?}");
    serde_json::from_slice(&bytes).unwrap()
}

fn direct() -> Value {
    json!({"now":4000,"workers":[{"id":2,"name":"alpha","url":"synthetic","status":"online","key_confirmed":true,
        "last_heartbeat":3950,"system_info":{"docker_available":true,"containers_listed":true,
        "proxied":[],"proxied_listed":true,"routes_read":true},
        "containers":[{"slug":"demo"},{"slug":"demo","instance":2}]}],
        "deployments":[{"slug":"demo","deployed_at":100}],
        "placements":[{"slug":"demo","worker_id":2,"deployed_at":100}]})
}

fn routed() -> Value {
    let mut f = direct();
    f["workers"][0]["containers"] = json!([]);
    f["placements"][0]["route"] = json!({"proxy_id":8});
    f["proxies"] =
        json!([{"id":8,"definition":{"kind":"http","host":"proxy.invalid","port":8080}}]);
    f["proxied_copies"] = json!([{"worker_id":2,"slug":"demo","proxy_id":8}]);
    f["workers"][0]["proxied"] = json!({"copies":[{"slug":"demo","proxy_id":8,"container_id":"first","routed":true,
        "logs":[{"text":"old\n"},{"text":"tail\n"}]}]});
    f
}

#[tokio::test]
async fn role_guards_and_query_precedence() {
    let r = routes();
    let f = direct();
    for (role, status) in [("", 401), ("reader", 403), ("fleet", 403), ("viewer", 200)] {
        call(&r, &f, role, "GET", "/api/status", status).await;
    }
    call(&r, &f, "viewer", "GET", "/api/services/demo/logs", 403).await;
    call(
        &r,
        &f,
        "reader",
        "POST",
        "/api/services/demo/stop?instance=11",
        400,
    )
    .await;
    call(
        &r,
        &f,
        "reader",
        "POST",
        "/api/services/demo/start?instance=11",
        403,
    )
    .await;
    call(
        &r,
        &f,
        "writer",
        "DELETE",
        "/api/remove/demo?allow_delete_critical=1",
        403,
    )
    .await;
    let malformed = call(
        &r,
        &f,
        "",
        "GET",
        "/api/services/demo/logs?worker_id=x&instance=q&lines=bad",
        422,
    )
    .await;
    assert_eq!(malformed["detail"][0]["loc"], json!(["query", "lines"]));
    assert_eq!(malformed["detail"][2]["loc"], json!(["query", "instance"]));
    let malformed = call(
        &r,
        &f,
        "writer",
        "DELETE",
        "/api/services/demo?delete_volumes=maybe",
        422,
    )
    .await;
    assert_eq!(malformed["detail"][0]["type"], "bool_parsing");
}

#[tokio::test]
async fn scoped_query_errors_redact_every_input_in_parameter_order() {
    let replay = Replay::default();
    let r = replay.routes();
    let f = direct();
    let integer = |key: &str| {
        json!({"type":"int_parsing","loc":["query",key],
            "msg":"Input should be a valid integer, unable to parse string as an integer"})
    };
    let boolean = |key: &str| {
        json!({"type":"bool_parsing","loc":["query",key],
            "msg":"Input should be a valid boolean, unable to interpret input"})
    };
    for (method, path) in [
        ("POST", "/api/services/demo/start"),
        ("POST", "/api/services/demo/stop"),
        ("POST", "/api/services/demo/restart"),
        ("GET", "/api/services/demo/logs"),
        ("DELETE", "/api/services/demo"),
    ] {
        let uri = format!("{path}?worker_id=no");
        assert_eq!(
            call(&r, &f, "owner", method, &uri, 422).await,
            json!({"detail":[integer("worker_id")]}),
            "{path}"
        );
    }
    let logs = "/api/services/demo/logs?instance=x&worker_id=&lines=abc";
    assert_eq!(
        call(&r, &f, "owner", "GET", logs, 422).await,
        json!({"detail":[integer("lines"), integer("worker_id"), integer("instance")]})
    );
    let remove = "/api/services/demo?only_if_restore_unfinished=x&allow_delete_critical=&delete_volumes=bad&worker_id=no";
    assert_eq!(
        call(&r, &f, "owner", "DELETE", remove, 422).await,
        json!({"detail":[integer("worker_id"), boolean("delete_volumes"),
            boolean("allow_delete_critical"), boolean("only_if_restore_unfinished")]})
    );
    assert!(replay.records().await.is_none());
}

#[tokio::test]
async fn flat_query_errors_keep_rejected_inputs() {
    let path = "/api/remove/demo?allow_delete_critical=&worker_id=no";
    assert_eq!(
        call(&routes(), &direct(), "", "DELETE", path, 422).await,
        json!({"detail":[
            {"type":"int_parsing","loc":["query","worker_id"],"input":"no",
             "msg":"Input should be a valid integer, unable to parse string as an integer"},
            {"type":"bool_parsing","loc":["query","allow_delete_critical"],"input":"",
             "msg":"Input should be a valid boolean, unable to interpret input"}
        ]})
    );
}

#[tokio::test]
async fn heartbeat_projection_keeps_order_unknowns_and_only_public_fields() {
    let f = json!({"workers":[
        {"id":1,"status":"offline","containers":[{"slug":"gone"}]},
        {"id":2,"status":"online","name":"alpha","system_info":{"docker_available":true,"arch":"arm",
            "isolation":{"mode":"on","fence":{"state":"applied"}},
            "layers":{"runtimes":[{"name":"custom","gvisor":true}]},
            "proxied":[{"slug":"skip"},{"slug":"routed","routed":true,"proxy_id":3,"held":true}]},
            "containers":[{"slug":"a","deployed_by":"external","network":"cashpilot-isolated","runtime":"custom","internal":"omit","held_reason":{"code":"reason.held.exited_after_start","params":{}}}]},
        {"id":3,"status":"online","system_info":"{\"os\":\" Android \"}","apps":"[{\"slug\":\"phone\",\"running\":null}]"},
        {"id":4,"status":"online","system_info":{"device_type":"desktop"},"containers":[{"slug":"desktop"}]}
    ]});
    let list = call(&routes(), &f, "viewer", "GET", "/api/status", 200).await;
    assert_eq!(list.as_array().unwrap().len(), 4);
    assert_eq!(list[0]["_layers"], json!({"runtime":"gvisor","fence":true}));
    assert_eq!(list[0]["deployed_by"], "external");
    assert_eq!(list[0]["held"], "it exited right after its start");
    assert!(list[0].get("internal").is_none());
    assert_eq!(list[1]["route"]["proxy_id"], 3);
    assert_eq!(list[1]["cpu_percent"], Value::Null);
    assert_eq!(list[2]["status"], "unknown");
    assert_eq!(list[3]["_desktop_report_only"], true);
    assert_eq!(list[3]["_can_command"], false);
}

#[tokio::test]
async fn worker_selection_flat_defaults_and_scoped_instances() {
    let r = routes();
    let mut f = direct();
    f["workers"].as_array_mut().unwrap().push(json!({"id":4,"url":"local","status":"online",
        "system_info":{"device_type":"desktop"},"key_confirmed":true,"containers":[{"slug":"other"}]}));
    for (path, status) in [
        ("/api/stop/demo?instance=10", "stopped"),
        ("/api/restart/demo?instance=no", "restarted"),
        ("/api/services/demo/stop?instance=2", "stopped"),
        ("/api/services/demo/start?instance=2", "started"),
        ("/api/services/demo/restart?instance=2", "restarted"),
        ("/api/services/other/start?worker_id=4", "started"),
    ] {
        assert_eq!(
            call(&r, &f, "writer", "POST", path, 200).await,
            json!({"status":status})
        );
    }
    call(
        &r,
        &f,
        "writer",
        "POST",
        "/api/services/demo/start?worker_id=44",
        404,
    )
    .await;
    f["workers"][1]["system_info"] = json!({});
    call(&r, &f, "writer", "POST", "/api/stop/demo", 400).await;
    f["workers"][0]["status"] = json!("offline");
    f["workers"][1]["url"] = json!("");
    call(&r, &f, "writer", "POST", "/api/stop/demo", 503).await;
    assert_eq!(
        call(&r, &f, "writer", "POST", "/api/stop/demo?worker_id=2", 503).await["detail"],
        "Worker is offline"
    );
    assert!(
        call(&r, &f, "writer", "POST", "/api/stop/demo?worker_id=4", 503).await["detail"]
            .as_str()
            .unwrap()
            .contains("only reports")
    );
}

#[tokio::test]
async fn logs_use_the_selected_copy_and_mask_device_ids_for_every_non_session_owner() {
    let r = routes();
    let mut f = direct();
    f["device_ids"] = json!({"demo":["abcdefgh12345678"]});
    f["workers"][0]["lifecycle"] =
        json!({"demo":{"copies":[{"instance":2,"logs":[{"text":"old\nabcdefgh12345678\n"}]}]}});
    for (role, expected) in [
        ("writer", "...5678\n"),
        ("key", "...5678\n"),
        ("owner", "abcdefgh12345678\n"),
    ] {
        let logs = call(
            &r,
            &f,
            role,
            "GET",
            "/api/services/demo/logs?instance=2&lines=1",
            200,
        )
        .await;
        assert_eq!(logs, json!({"logs":expected}));
    }
    let text = "row\n".repeat(1010);
    f["workers"][0]["lifecycle"]["demo"]["copies"][0]["logs"][0]["text"] = json!(text);
    for (suffix, n) in [("", 50), ("&lines=1100", 1000), ("&lines=0", 0)] {
        let logs = call(
            &r,
            &f,
            "writer",
            "GET",
            &format!("/api/services/demo/logs?instance=2{suffix}"),
            200,
        )
        .await;
        assert_eq!(logs["logs"].as_str().unwrap().lines().count(), n);
    }
}

#[tokio::test]
async fn direct_removal_updates_clones_until_a_new_heartbeat() {
    let r = routes();
    let mut f = direct();
    let answer = call(&r, &f, "writer", "DELETE", "/api/services/demo", 200).await;
    assert_eq!(answer["extra_instances"], json!(["cashpilot-demo-2"]));
    assert_eq!(
        call(&r, &f, "viewer", "GET", "/api/status", 200).await,
        json!([])
    );
    call(&r, &f, "writer", "POST", "/api/stop/demo", 404).await;
    call(&r, &f, "writer", "DELETE", "/api/remove/demo", 404).await;
    f["workers"][0]["last_heartbeat"] = json!(4001);
    assert_eq!(
        call(&r, &f, "viewer", "GET", "/api/status", 200).await[1]["instance"],
        2
    );
    call(&r, &f, "writer", "DELETE", "/api/remove/demo", 200).await;
}

#[tokio::test]
async fn restore_refusal_names_the_worker_and_critical_delete_binds_the_exact_set() {
    let r = routes();
    let mut f = direct();
    f["workers"][0]["lifecycle"] = json!({"demo":{"restore_unfinished":true,"critical_targets":{"/data":"identity"},
        "copies":[{"volumes":[{"name":"node","target":"/data","created":"old+1"}]}]}});
    let refusal = call(&r, &f, "writer", "DELETE", "/api/remove/demo", 409).await;
    assert_eq!(refusal["detail"]["error"], "restore_unfinished");
    assert_eq!(refusal["detail"]["worker_id"], 2);
    assert_eq!(refusal["detail"]["worker_name"], "alpha");
    let request = "/api/services/demo?delete_volumes=yes&only_if_restore_unfinished=1";
    let review = call(&r, &f, "owner", "DELETE", request, 409).await;
    assert_eq!(review["detail"]["critical_set"], "node@old+1");
    let approved = format!("{request}&allow_delete_critical=true");
    assert_eq!(
        call(&r, &f, "owner", "DELETE", &approved, 403).await["detail"]["error"],
        "step_up_required"
    );
    f["step_up"] = json!("confirmed");
    assert_eq!(
        call(&r, &f, "key", "DELETE", &approved, 403).await["detail"]["error"],
        "step_up_api_key"
    );
    assert_eq!(
        call(&r, &f, "owner", "DELETE", &approved, 409).await["detail"]["error"],
        "critical_volume"
    );
    let removed = call(
        &r,
        &f,
        "owner",
        "DELETE",
        &format!("{approved}&critical_set=node%40old%2B1"),
        200,
    )
    .await;
    assert_eq!(removed["deleted_volumes"], json!(["node"]));
}

#[tokio::test]
async fn routed_first_copy_uses_checked_start_after_stop_and_enforces_cap() {
    let mut f = routed();
    let r = routes();
    call(
        &r,
        &f,
        "writer",
        "POST",
        "/api/services/demo/stop?instance=2",
        404,
    )
    .await;
    let logs = call(
        &r,
        &f,
        "writer",
        "GET",
        "/api/services/demo/logs?lines=0",
        200,
    )
    .await;
    assert_eq!(logs["logs"], "tail\n");
    assert_eq!(
        call(&r, &f, "writer", "POST", "/api/stop/demo", 200).await["was_running"],
        true
    );
    f["proxies"][0]["state"] = json!({"capped_at":1,"cap_reason":"budget"});
    assert_eq!(
        call(&r, &f, "writer", "POST", "/api/restart/demo", 409).await["detail"],
        "budget"
    );
    f["proxies"][0]["state"] = json!({});
    assert_eq!(
        call(&r, &f, "writer", "POST", "/api/restart/demo", 200).await["status"],
        "started"
    );
    assert_eq!(
        call(&r, &f, "writer", "POST", "/api/restart/demo", 200).await["status"],
        "restarted"
    );
    call(
        &r,
        &f,
        "writer",
        "DELETE",
        "/api/remove/demo?only_if_restore_unfinished=1",
        409,
    )
    .await;
    let answer = call(&r, &f, "writer", "DELETE", "/api/remove/demo", 200).await;
    assert_eq!(answer["containers"][0], "cashpilot-demo-p8");
    call(&r, &f, "writer", "POST", "/api/restart/demo", 404).await;
}

#[tokio::test]
async fn routed_replacement_needs_review_and_non_404_never_falls_back() {
    let mut f = routed();
    f["workers"][0]["proxied"]["copies"][0]["container_id"] = json!("a".repeat(64));
    f["workers"][0]["proxied"]["copies"][0]["replace_on_start"] = json!(true);
    let refusal = call(
        &routes(),
        &f,
        "writer",
        "POST",
        "/api/services/demo/start",
        409,
    )
    .await;
    assert!(refusal["detail"].as_str().unwrap().contains("Fleet page"));
    f["workers"][0]["lifecycle"] = json!({"demo":{"failure":{"kind":"container_runtime","status":500,"message":"private diagnostic"}}});
    let refusal = call(&routes(), &f, "writer", "POST", "/api/stop/demo", 500).await;
    assert_eq!(
        refusal["detail"],
        "Worker request failed (HTTP 500); the worker's log has the reason"
    );
}

#[tokio::test]
async fn pending_proxy_removal_keeps_placement_and_retries_only_unconfirmed_copies() {
    let mut f = routed();
    let r = routes();
    f["proxies"].as_array_mut().unwrap().push(json!({"id":9}));
    f["proxied_copies"]
        .as_array_mut()
        .unwrap()
        .push(json!({"worker_id":2,"slug":"demo","proxy_id":9}));
    let proxy = &mut f["workers"][0]["proxied"];
    proxy["copies"]
        .as_array_mut()
        .unwrap()
        .push(json!({"slug":"demo","proxy_id":9,"container_id":"other"}));
    proxy["observations"] = json!({"demo/9":{"deploying":true}});
    let answer = call(&r, &f, "writer", "DELETE", "/api/remove/demo", 200).await;
    assert_eq!(answer["status"], "removing");
    assert_eq!(answer["containers"][0], "cashpilot-demo-p8");
    let refusal = call(&r, &f, "writer", "DELETE", "/api/deployments/demo", 409).await;
    assert_eq!(refusal["detail"], answer["note"]);
    f["workers"][0]["proxied"]["observations"] = json!({"demo/8":{"deploying":true}});
    let answer = call(&r, &f, "writer", "DELETE", "/api/services/demo", 200).await;
    assert_eq!(answer["status"], "removed");
    assert_eq!(answer["containers"][0], "cashpilot-demo-p9");
}

#[tokio::test]
async fn forget_checks_all_reports_and_scopes_the_inventory_guard() {
    let mut f = direct();
    f["workers"].as_array_mut().unwrap().push(json!({"id":7,"name":"Beta","status":"offline","system_info":{"os":"Android"},"apps":[{"slug":"demo","running":false}]}));
    let refusal = call(
        &routes(),
        &f,
        "writer",
        "DELETE",
        "/api/deployments/demo",
        409,
    )
    .await;
    assert_eq!(
        refusal["detail"],
        "demo still runs on alpha, Beta. Remove it there instead."
    );
    f["workers"][0]["containers"] = json!([]);
    let path = "/api/deployments/demo?worker_id=2";
    assert_eq!(
        call(&routes(), &f, "writer", "DELETE", path, 200).await,
        json!({"status":"forgotten"})
    );
    f["placements"] = json!([]);
    call(&routes(), &f, "writer", "DELETE", path, 409).await;
}

#[tokio::test]
async fn forget_rejects_stale_partial_or_changed_evidence_and_inflight_moves() {
    let mut f = direct();
    f["workers"][0]["containers"] = json!([]);
    let path = "/api/deployments/demo";
    for (pointer, v) in [
        ("/workers/0/last_heartbeat", json!(3819)),
        ("/workers/0/system_info/proxied", json!(null)),
        ("/workers/0/system_info/containers_listed", json!(false)),
        ("/workers/0/system_info/routes_read", json!(false)),
        (
            "/workers/0/system_info/proxied",
            json!([{"slug":"demo","routed_move":true}]),
        ),
        ("/placements/0/deployed_at", json!(2201)),
    ] {
        let mut invalid = f.clone();
        *invalid.pointer_mut(pointer).unwrap() = v;
        call(&routes(), &invalid, "writer", "DELETE", path, 409).await;
    }
    f["snapshot_changed"] = json!(true);
    call(&routes(), &f, "writer", "DELETE", path, 409).await;
    f["snapshot_changed"] = json!(false);
    f["deploy_locks"] = json!([{"worker_id":2,"slug":"demo"}]);
    call(&routes(), &f, "writer", "DELETE", path, 409).await;
    f["deploy_locks"] = json!([]);
    f["workers"][0]["last_heartbeat"] = json!(3820);
    f["placements"][0]["deployed_at"] = json!(2200);
    call(&routes(), &f, "writer", "DELETE", path, 200).await;
    f["workers"][0]["status"] = json!("offline");
    f["workers"][0]["last_heartbeat"] = json!(2201);
    call(&routes(), &f, "writer", "DELETE", path, 200).await;
    let mut records = Records::new(&f);
    records
        .forget(&f, &decode_workers(&f), "demo", None)
        .unwrap();
    assert!(records.deployments.is_empty() && records.placements.is_empty());
}

#[tokio::test]
async fn unanswered_starts_and_restarts_are_recorded_but_unanswered_stops_only_mark_intent() {
    let harness = Replay::default();
    let r = harness.routes();
    let mut f = direct();
    f["workers"][0]["transport"] = json!("lost");
    for action in ["start", "stop", "restart"] {
        call(
            &r,
            &f,
            "writer",
            "POST",
            &format!("/api/services/demo/{action}?instance=2"),
            504,
        )
        .await;
    }
    f["workers"][0]["transport"] = json!("unreachable");
    call(&r, &f, "writer", "POST", "/api/restart/demo", 503).await;
    let db = harness.records().await.unwrap();
    assert_eq!(db.stops.len(), 1);
    assert_eq!(db.health_events.len(), 2);
    assert_eq!(db.health_events[0]["event"], "start");
    assert_eq!(db.health_events[1]["event"], "restart");
    assert_eq!(db.health_events[1]["instance"], 2);
}

#[tokio::test]
async fn forget_respects_proxy_ownership_and_worker_specific_records() {
    let f = routed();
    let refusal = call(
        &routes(),
        &f,
        "writer",
        "DELETE",
        "/api/deployments/demo",
        409,
    )
    .await;
    assert_eq!(
        refusal["detail"],
        "Remove the copies running through this proxy first"
    );
    let mut f = direct();
    f["workers"][0]["containers"] = json!([]);
    f["placements"]
        .as_array_mut()
        .unwrap()
        .push(json!({"slug":"demo","worker_id":6}));
    let harness = Replay::default();
    call(
        &harness.routes(),
        &f,
        "writer",
        "DELETE",
        "/api/deployments/demo?worker_id=2",
        200,
    )
    .await;
    let db = harness.records().await.unwrap();
    assert_eq!(db.deployments.len(), 1);
    assert_eq!(db.placements, vec![json!({"slug":"demo","worker_id":6})]);
}
