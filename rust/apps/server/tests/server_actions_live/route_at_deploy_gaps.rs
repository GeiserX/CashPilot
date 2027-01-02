//! Live server tests closing the remaining `tests/test_route_at_deploy.py` gaps:
//! - Failed routed deploy with `routed_copy_may_exist` keeps both records, survives proxy username
//!   `"copy"`, drops copy record on plain 409, and keeps prior spec on redeploy.
//! - Route-left 504 says "did not answer" and "had already been removed" without "Route box",
//!   while a refusal before any removal keeps its own text.
//! - Routed start/restart needing approval points at "Proxies on the Fleet page" (not "Redeploy").
//! - Raw `/api/workers/{id}/command` falls back to routed copy on stop and strips `route_approval`
//!   and `route` on deploy.
//! - Adding a plain copy through the same proxy as an existing route is refused (409).
//! - Routed deploy with `rename_devices: true` marks a plain copy on another proxy `rename_pending=1`.

use super::live_helpers::{call, count, honey, local_ip};
use super::*;
use axum::body::Bytes;

type BoxCalls = Arc<Mutex<Vec<(String, String, Value)>>>;
type ReplyFn = Box<dyn Fn(&str, &str, &Value) -> (StatusCode, Value) + Send + Sync>;
type SharedReply = Arc<Mutex<ReplyFn>>;

struct RoutedBox {
    env: TestEnv,
    calls: BoxCalls,
    reply: SharedReply,
    _server: tokio::task::JoinHandle<()>,
}

async fn routed_box(proxy_def: Value) -> RoutedBox {
    let env = setup_server();
    let calls = BoxCalls::default();
    let calls_cb = calls.clone();
    let reply: SharedReply = Arc::new(Mutex::new(Box::new(|method, path, _| {
        if method == "GET" && path == "/api/status" {
            return (StatusCode::OK, json!({"proxied_only": false}));
        }
        if method == "GET" && path.contains("deploy") {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        if path.starts_with("/api/containers/") && !path.contains("deploy") {
            return (
                StatusCode::NOT_FOUND,
                json!({"detail": "Container not found"}),
            );
        }
        (
            StatusCode::OK,
            json!({"container_id": "c1", "status": "ok", "exit": {"ip": "203.0.113.9"}}),
        )
    })));
    let reply_cb = reply.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, body: Bytes| {
        let calls_cb = calls_cb.clone();
        let reply_cb = reply_cb.clone();
        async move {
            let path = uri.path().to_owned();
            let val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            calls_cb
                .lock()
                .unwrap()
                .push((m.to_string(), path.clone(), val.clone()));
            let (st, ans) = (reply_cb.lock().unwrap())(m.as_str(), &path, &val);
            (st, Json(ans))
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let key = runtime_secret("wk-rt", 41);
    insert_worker(
        &env.store,
        "box-rt",
        "BoxRT",
        &url,
        "online",
        Some(&key),
        "[]",
    );
    let info = json!({"features": ["proxy_tunnel", "route_at_deploy", "proxied_isolation"]});
    let enc = env
        .store
        .fernet()
        .encrypt_value(&proxy_def.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = 1",
            [info.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, '{}')",
            [enc],
        )
        .unwrap();
    });
    RoutedBox {
        env,
        calls,
        reply,
        _server: server,
    }
}

fn saved_spec(env: &TestEnv, slug: &str) -> Option<Value> {
    use rusqlite::OptionalExtension;
    let enc: Option<String> = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = 1",
            [slug],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    });
    enc.map(|e| serde_json::from_str(&env.store.fernet().decrypt_value(&e).unwrap()).unwrap())
}

fn deploy_routed_body(pid: i64) -> Value {
    let mut b = honey();
    b["route"] = json!(pid);
    b["route_acknowledged"] = json!(["account_risk"]);
    b
}

#[tokio::test]
async fn failed_routed_deploy_with_routed_copy_may_exist_keeps_records_and_survives_proxy_login_copy()
 {
    let msg = "Docker refused the container: conflict. honeygain stays routed through proxy 1 on this worker";

    // 1. First routed deploy with username="copy" keeps both records and preserves error code.
    let bx = routed_box(json!({
        "name": "Home",
        "kind": "socks5",
        "host": "h.example",
        "port": 1080,
        "username": "copy",
        "password": "not-a-login"
    }))
    .await;
    *bx.reply.lock().unwrap() = Box::new(move |m, _, _| {
        if m == "GET" {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        (
            StatusCode::CONFLICT,
            json!({"detail": {"error": "routed_copy_may_exist", "message": msg}}),
        )
    });
    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "routed_copy_may_exist", "{body}");
    assert_eq!(
        count(
            &bx.env,
            "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id=1 AND slug='honeygain'"
        ),
        1
    );
    let rec = saved_spec(&bx.env, "honeygain").expect("deployment spec must stay");
    assert_eq!(rec["route"]["proxy_id"], 1);

    // 2. Control: plain 409 failure drops copy record and saves no deployment spec.
    let bx_plain =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    *bx_plain.reply.lock().unwrap() = Box::new(|m, _, _| {
        if m == "GET" {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        (
            StatusCode::CONFLICT,
            json!({"detail": "Docker refused the container: conflict"}),
        )
    });
    let (st, _) = call(
        &bx_plain.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        count(&bx_plain.env, "SELECT COUNT(*) FROM proxied_copies"),
        0
    );
    assert!(saved_spec(&bx_plain.env, "honeygain").is_none());

    // 3. Redeploy failing with routed_copy_may_exist keeps prior settings untouched.
    let bx_re =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    let (st, _) = call(
        &bx_re.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let before = saved_spec(&bx_re.env, "honeygain").unwrap();
    *bx_re.reply.lock().unwrap() = Box::new(move |m, _, _| {
        if m == "GET" {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        (
            StatusCode::CONFLICT,
            json!({"detail": {"error": "routed_copy_may_exist", "message": msg}}),
        )
    });
    let mut changed = deploy_routed_body(1);
    changed["env"]["HONEYGAIN_PASSWORD"] = json!("new-secret-pw");
    let (st, body) = call(
        &bx_re.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        changed,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "routed_copy_may_exist", "{body}");
    assert_eq!(saved_spec(&bx_re.env, "honeygain").unwrap(), before);
}

#[tokio::test]
async fn route_left_504_says_did_not_answer_without_route_box_and_early_refusal_keeps_own_text() {
    let not_touched =
        "gVisor is not installed on this worker any more. The running container was not touched.";

    // 1. Worker returns 504 after routed copy was removed -> 504 naming "did not answer" and "had already been removed", no "Route box".
    let bx =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    let (st, _) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    *bx.reply.lock().unwrap() = Box::new(|m, p, _| {
        if m == "GET" && p == "/api/status" {
            return (StatusCode::OK, json!({"proxied_only": false}));
        }
        if m == "GET" {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        if m == "POST" && p.starts_with("/api/containers/") {
            return (StatusCode::GATEWAY_TIMEOUT, json!({"detail": "timed out"}));
        }
        (
            StatusCode::OK,
            json!({"status": "removed", "containers": []}),
        )
    });
    let mut leave = honey();
    leave["route"] = json!(0);
    leave["step_up_password"] = json!(runtime_pw());
    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        leave,
    )
    .await;
    assert_eq!(st, StatusCode::GATEWAY_TIMEOUT, "{body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains("did not answer"), "{detail}");
    assert!(detail.contains("had already been removed"), "{detail}");
    assert!(!detail.contains("Route box"), "{detail}");

    // 2. Control: refusal before anything was removed keeps its own text verbatim.
    let bx2 =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    *bx2.reply.lock().unwrap() = Box::new(move |m, p, _| {
        if m == "GET" {
            return (StatusCode::OK, json!({"expected_container": "none"}));
        }
        if m == "POST" && p.starts_with("/api/containers/") {
            return (StatusCode::CONFLICT, json!({"detail": not_touched}));
        }
        (StatusCode::OK, json!({"status": "ok"}))
    });
    let (st, body) = call(
        &bx2.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        honey(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"], not_touched);
}

#[tokio::test]
async fn routed_start_needing_approval_points_at_fleet_page() {
    for action in ["start", "restart"] {
        for err_code in ["deploy_target_changed", "confirm_proxy_start_targets"] {
            let bx = routed_box(
                json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}),
            )
            .await;
            let (st, _) = call(
                &bx.env,
                Method::POST,
                "/api/deploy/honeygain?worker_id=1",
                deploy_routed_body(1),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            bx.calls.lock().unwrap().clear();

            let code_owned = err_code.to_owned();
            *bx.reply.lock().unwrap() = Box::new(move |_, p, _| {
                if p.starts_with("/api/containers/") {
                    return (
                        StatusCode::NOT_FOUND,
                        json!({"detail": "Container not found"}),
                    );
                }
                if p.ends_with("/restart") {
                    return (
                        StatusCode::CONFLICT,
                        json!({"detail": {"error": "proxied_copy_stopped", "message": "stopped"}}),
                    );
                }
                let detail = if code_owned == "confirm_proxy_start_targets" {
                    json!({
                        "error": code_owned,
                        "message": "needs approval",
                        "expected_containers": {"honeygain": "a".repeat(64)},
                        "group_approval": "b".repeat(64),
                    })
                } else {
                    json!({
                        "error": code_owned,
                        "message": "needs approval",
                        "current_container": "a".repeat(64),
                    })
                };
                (StatusCode::CONFLICT, json!({"detail": detail}))
            });

            let (st, body) = call(
                &bx.env,
                Method::POST,
                &format!("/api/services/honeygain/{action}?worker_id=1"),
                json!({}),
            )
            .await;
            assert_eq!(st, StatusCode::CONFLICT, "{action}/{err_code}: {body}");
            let detail = body["detail"].as_str().expect("detail must be string");
            assert!(
                detail.contains("Proxies on the Fleet page"),
                "{action}/{err_code}: {detail}"
            );
            assert!(
                !detail.contains("Redeploy"),
                "{action}/{err_code}: {detail}"
            );
            assert!(
                !bx.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, p, _)| p.ends_with("/stop")),
                "must not call /stop"
            );
        }
    }
}

#[tokio::test]
async fn raw_worker_command_falls_back_to_routed_copy_and_strips_route_approval() {
    let bx =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    let (st, _) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    bx.calls.lock().unwrap().clear();

    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/workers/1/command",
        json!({"command": "stop", "slug": "honeygain"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        bx.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p, _)| m == "POST" && p == "/api/proxied/honeygain/1/stop"),
        "raw stop must fall back to routed copy: {:?}",
        bx.calls.lock().unwrap()
    );

    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/workers/1/command",
        json!({
            "command": "deploy",
            "slug": "honeygain",
            "spec": {"image": "honeygain/honeygain:latest", "route_approval": "a.b", "route": {"proxy_id": 1}}
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let deploy_call = bx
        .calls
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(m, p, _)| m == "POST" && p.starts_with("/api/containers/honeygain/deploy"))
        .cloned()
        .expect("deploy call missing");
    assert!(
        deploy_call.2.get("route_approval").is_none(),
        "route_approval leaked: {}",
        deploy_call.2
    );
    assert!(
        deploy_call.2.get("route").is_none(),
        "route leaked: {}",
        deploy_call.2
    );
}

#[tokio::test]
async fn adding_plain_copy_through_same_proxy_as_route_is_refused() {
    let bx =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    let (st, _) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        deploy_routed_body(1),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    bx.calls.lock().unwrap().clear();

    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/proxies/1/copies",
        json!({"worker_id": 1, "slug": "honeygain", "acknowledged": ["account_risk"]}),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .to_string()
            .contains("already runs through this proxy"),
        "{body}"
    );
    assert!(bx.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn routed_rename_marks_plain_copy_on_other_proxy_rename_pending() {
    let bx =
        routed_box(json!({"name": "Home", "kind": "socks5", "host": "h.example", "port": 1080}))
            .await;
    let enc2 = bx
        .env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name": "Second", "kind": "socks5", "host": "h2.example", "port": 1080})
                .to_string(),
        )
        .unwrap();
    bx.env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, '{}')",
            [enc2],
        )
        .unwrap();
    });

    let legacy = "cashpilot-cashpilot";
    let mut initial = deploy_routed_body(1);
    initial["env"]["HONEYGAIN_DEVICE_NAME"] = json!(legacy);
    let (st, body) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        initial,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");

    bx.env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, runs_alone, rename_pending) VALUES (2, 1, 'honeygain', 0, 0)",
            [],
        )
        .unwrap();
    });

    let (st, res) = call(
        &bx.env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        json!({"env": {}, "rename_devices": true}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let rec = saved_spec(&bx.env, "honeygain").unwrap();
    assert_eq!(rec["route"]["proxy_id"], 1);
    assert_ne!(rec["env"]["HONEYGAIN_DEVICE_NAME"], legacy);
    assert_eq!(
        count(
            &bx.env,
            "SELECT rename_pending FROM proxied_copies WHERE proxy_id=2 AND worker_id=1 AND slug='honeygain'"
        ),
        1
    );
    assert_eq!(
        count(
            &bx.env,
            "SELECT rename_pending FROM proxied_copies WHERE proxy_id=1 AND worker_id=1 AND slug='honeygain'"
        ),
        0
    );
    let kept = res["kept_from_previous_deployment"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        kept.iter()
            .any(|n| n.as_str().is_some_and(|s| s.contains("p2"))),
        "expected p2 note in kept_from_previous_deployment: {res}"
    );
}
