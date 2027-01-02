//! What the server refuses before it asks a worker to run a service through a proxy, or to run a
//! routed service from its own IP again.
use super::live_helpers::{call, honey};
use super::*;
use axum::body::Bytes;

type Calls = Arc<Mutex<Vec<(String, String)>>>;

const DEPLOY: &str = "/api/deploy/honeygain?worker_id=1";

/// One worker and one proxy. `status` is the worker's answer to "how do you run?".
async fn box_with_proxy(info: Value, status: Value) -> (TestEnv, Calls) {
    let env = setup_server();
    let calls = Calls::default();
    let log = calls.clone();
    let app = Router::new().fallback(move |method: Method, uri: axum::http::Uri, _: Bytes| {
        let (log, status) = (log.clone(), status.clone());
        async move {
            let path = uri.path().to_owned();
            let answer = match (method.as_str(), path.as_str()) {
                ("GET", "/api/status") => status,
                ("GET", _) => json!({"expected_container": "none"}),
                _ => json!({"container_id": "c1", "exit": {}}),
            };
            log.lock().unwrap().push((method.to_string(), path));
            let code = if answer["down"] == true { 502 } else { 200 };
            (StatusCode::from_u16(code).unwrap(), Json(answer))
        }
    });
    let listener = TcpListener::bind((live_helpers::local_ip(), 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let key = runtime_secret("wk", 88);
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&key),
        "[]",
    );
    let proxy = json!({"name": "Home", "kind": "http", "host": "example.org", "port": 8080});
    let proxy = env
        .store
        .fernet()
        .encrypt_value(&proxy.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET system_info=?", [info.to_string()])
            .unwrap();
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,'{}')",
            [proxy],
        )
        .unwrap();
    });
    (env, calls)
}

fn able() -> Value {
    json!({"features": ["proxy_tunnel", "route_at_deploy", "proxied_isolation"]})
}

/// The service was deployed on the worker through this proxy, with these ticks.
fn routed(env: &TestEnv, slug: &str, proxy: i64, acknowledged: Option<Value>) {
    let mut route = json!({"proxy_id": proxy});
    if let Some(ticks) = acknowledged {
        route["acknowledged"] = ticks;
    }
    let spec = json!({"image": "honeygain/honeygain", "env": honey()["env"], "route": route});
    crate::common::record(env, 1, slug, spec);
}

fn through(proxy: i64) -> Value {
    let mut body = honey();
    body["route"] = json!(proxy);
    body["route_acknowledged"] = json!(["account_risk"]);
    body
}

#[tokio::test]
async fn a_route_that_cannot_work_is_refused_before_the_worker_is_asked() {
    let (env, calls) = box_with_proxy(able(), json!({})).await;
    let mut twice = through(1);
    twice["instances"] = json!(2);
    for (body, status, reason) in [
        (twice, 400_u16, "runs once per worker"),
        (through(99), 404, "No such proxy"),
        (through(-1), 400, ""),
    ] {
        let (code, answer) = call(&env, Method::POST, DEPLOY, body).await;
        let detail = answer["detail"].as_str().unwrap();
        assert!(code == status && detail.contains(reason), "{code} {answer}");
    }

    // It runs through proxy 1. Another one starts only after a removal.
    routed(&env, "honeygain", 1, Some(json!(["account_risk"])));
    let (code, answer) = call(&env, Method::POST, DEPLOY, through(2)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("through another proxy"),
        "{answer}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_service_that_runs_from_the_own_ip_of_the_box_gets_no_route_beside_it() {
    let (env, calls) = box_with_proxy(able(), json!({})).await;
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET containers='[{"slug":"honeygain","status":"running"}]'"#,
            [],
        )
        .unwrap()
    });
    let (code, answer) = call(&env, Method::POST, DEPLOY, through(1)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    let detail = answer["detail"].as_str().unwrap();
    assert!(detail.contains("already runs from this worker's own IP"));
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_joined_desktop_is_told_to_add_the_route_in_its_own_window() {
    let (env, calls) = box_with_proxy(json!({"device_type": "desktop"}), json!({})).await;
    let (code, answer) = call(&env, Method::POST, DEPLOY, through(1)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    let detail = answer["detail"].as_str().unwrap();
    assert!(
        detail.contains("only on that computer") && !detail.contains("too old"),
        "{detail}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_service_that_lowers_its_isolation_needs_its_tick_and_a_newer_worker() {
    let old = json!({"features": ["proxy_tunnel", "route_at_deploy"]});
    let (env, calls) = box_with_proxy(old, json!({})).await;
    let path = "/api/deploy/bitping?worker_id=1";
    let login = json!({"BITPING_EMAIL": "owner@example.org", "BITPING_PASSWORD": runtime_pw()});
    let mut body = json!({"env": login, "route": 1});
    let (code, answer) = call(&env, Method::POST, path, body.clone()).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["detail"]["needs"], json!(["net_raw"]));

    body["route_acknowledged"] = json!(["net_raw"]);
    let (code, answer) = call(&env, Method::POST, path, body).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("too old to run Bitping behind a proxy"),
        "{answer}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_route_from_before_its_tick_existed_asks_for_it_when_it_is_kept() {
    let (env, calls) = box_with_proxy(able(), json!({})).await;
    routed(&env, "honeygain", 1, None);
    let (_, page) = call(&env, Method::GET, "/api/services/honeygain", Value::Null).await;
    assert_eq!(page["route_acks_missing"], json!({"1": ["account_risk"]}));
    let (_, listed) = call(&env, Method::GET, "/api/services/available", Value::Null).await;
    for svc in listed.as_array().unwrap() {
        let expected = if svc["slug"] == "honeygain" {
            json!({"1": ["account_risk"]})
        } else {
            json!({})
        };
        assert_eq!(svc["route_acks_missing"], expected, "{}", svc["slug"]);
    }

    // "Keep" sends no route. The refusal names the field that holds the ticks.
    let (code, answer) = call(&env, Method::POST, DEPLOY, json!({"env": {}})).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(answer["detail"]["needs"], json!(["account_risk"]));
    let message = answer["detail"]["message"].as_str().unwrap();
    assert!(message.contains("Keep"), "{message}");
    assert!(calls.lock().unwrap().is_empty());

    let ticked = json!({"env": {}, "route_acknowledged": ["account_risk"]});
    let (code, answer) = call(&env, Method::POST, DEPLOY, ticked).await;
    assert_eq!(code, 200, "{answer}");
    let (_, page) = call(&env, Method::GET, "/api/services/honeygain", Value::Null).await;
    assert_eq!(page["route_acks_missing"], json!({}));
}

/// The worker itself is asked: its last heartbeat can be older than its setting.
#[tokio::test]
async fn a_worker_that_runs_only_proxied_services_keeps_the_route() {
    for (status, code, reason) in [
        (
            json!({"proxied_only": true}),
            403_u16,
            "only through a proxy",
        ),
        (json!({"name": "Box"}), 503, "did not say whether"),
        (json!({"down": true}), 503, "Could not ask Box"),
    ] {
        let (env, calls) = box_with_proxy(able(), status).await;
        routed(&env, "honeygain", 1, Some(json!(["account_risk"])));
        let mut body = honey();
        body["route"] = json!(0);
        body["step_up_password"] = json!(runtime_pw());
        let (got, answer) = call(&env, Method::POST, DEPLOY, body).await;
        assert_eq!(got, code, "{answer}");
        let text = answer["detail"].to_string();
        assert!(text.contains(reason) && text.contains("keeps its route"));
        if code == 403 {
            assert_eq!(answer["detail"]["error"], "proxied_only");
        }
        // Nothing was removed or deployed, and the record still has its route.
        let asked = calls.lock().unwrap().clone();
        assert!(asked.iter().all(|(method, _)| method == "GET"), "{asked:?}");
        let (_, page) = call(&env, Method::GET, "/api/services/honeygain", Value::Null).await;
        assert_eq!(page["routes"], json!({"1": 1}));
    }
}
