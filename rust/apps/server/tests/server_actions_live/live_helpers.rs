use super::*;
pub(super) use crate::common::{count, honey, local_ip};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::hmac;
use sha2::{Digest, Sha256};

pub(super) async fn call(
    env: &TestEnv,
    method: Method,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let res = env
        .app
        .clone()
        .oneshot(req(method, path, &env.owner_cookie, Some(body)))
        .await
        .unwrap();
    let code = res.status();
    let bytes = to_bytes(res.into_body(), 2_000_000).await.unwrap();
    (
        code,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
    )
}

async fn worker(env: &TestEnv) -> Arc<Mutex<FakeWorkerState>> {
    let state = Arc::new(Mutex::new(FakeWorkerState::default()));
    let url = spawn_fake_worker(state.clone()).await;
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    state
}

#[tokio::test]
async fn url_policy() {
    let env = setup_server();
    let st = Arc::new(Mutex::new(FakeWorkerState::default()));
    let addr = spawn_fake_worker(st.clone()).await;
    let port = addr.rsplit(':').next().unwrap();
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &format!("http://127.0.0.1:{port}"),
        "online",
        None,
        "[]",
    );
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/services/honeygain/start?worker_id=1",
            json!({})
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"Worker URL points to loopback/link-local/unspecified address"})
        )
    );
    assert!(st.lock().unwrap().last_auth.is_none());
}

#[tokio::test]
async fn step_up_refusal() {
    let env = setup_server();
    let st = worker(&env).await;
    let path = "/api/remove/honeygain?worker_id=1&delete_volumes=true&allow_delete_critical=true";
    let mut request = req(
        Method::DELETE,
        path,
        "",
        Some(json!({"step_up_password":runtime_pw()})),
    );
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", runtime_secret("adm", 2))
            .parse()
            .unwrap(),
    );
    let resp = env.app.clone().oneshot(request).await.unwrap();
    let value: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(value["detail"]["error"], "step_up_api_key");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE actor_uid=0 AND outcome='refused' AND detail='an API key cannot confirm with a password'"
        ),
        1
    );
    for _ in 0..5 {
        assert_eq!(
            call(
                &env,
                Method::DELETE,
                path,
                json!({"step_up_password":"wrong"})
            )
            .await,
            (
                StatusCode::FORBIDDEN,
                json!({"detail":{"error":"step_up_failed","message":"The password is not correct."}})
            )
        );
    }
    assert_eq!(
        call(
            &env,
            Method::DELETE,
            path,
            json!({"step_up_password":runtime_pw()})
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE actor_uid=1 AND outcome='failed' AND target='honeygain|1' AND detail='wrong password'"
        ),
        5
    );
    assert!(st.lock().unwrap().last_method.is_none());
}

pub(super) fn approval(token: &str) -> Value {
    let (body, mac) = token.split_once('.').unwrap();
    let outer = hmac::Key::new(hmac::HMAC_SHA256, runtime_secret("wk", 88).as_bytes());
    let key = hmac::Key::new(
        hmac::HMAC_SHA256,
        hmac::sign(&outer, b"cashpilot-step-up-v1").as_ref(),
    );
    hmac::verify(&key, body.as_bytes(), &hex::decode(mac).unwrap()).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap()
}

#[tokio::test]
async fn image_approval() {
    let env = setup_server();
    let state = worker(&env).await;
    let (status, response) = call(
        &env,
        Method::POST,
        "/api/deploy/proxybase-xyz",
        json!({"image":"other/image","step_up_password":runtime_pw()}),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='deploy-custom-image' AND target='proxybase-xyz|other/image' AND outcome='confirmed' AND actor_uid=1"
        ),
        1
    );
    let guard = state.lock().unwrap();
    let spec = guard.last_body.as_ref().unwrap();
    let signed = approval(spec["approval"].as_str().unwrap());
    let canonical = json!({"command":spec["command"],"env":spec["env"],"volumes":spec["volumes"]});
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&canonical).unwrap()));
    assert_eq!(signed["a"], "deploy-custom-image");
    assert_eq!(signed["t"], format!("proxybase-xyz|other/image|{digest}"));
}

#[tokio::test]
async fn route_guard() {
    let env = setup_server();
    let st = worker(&env).await;
    let mut body = honey();
    body["route"] = json!(1);
    let (status, value) = call(&env, Method::POST, "/api/deploy/honeygain", body.clone()).await;
    assert_eq!(status, 400, "{value}");
    assert_eq!(value["detail"]["needs"], json!(["account_risk"]));
    body["route_acknowledged"] = json!(["account_risk"]);
    assert_eq!(
        call(&env, Method::POST, "/api/deploy/honeygain", body).await,
        (StatusCode::NOT_FOUND, json!({"detail":"No such proxy"}))
    );
    assert!(st.lock().unwrap().last_method.is_none());
}

#[tokio::test]
async fn invalid_catalog() {
    let env = setup_server();
    let st = worker(&env).await;
    for (slug, vars, why) in [
        (
            "onocoy",
            json!({"SERIAL_DEVICE":"/dev/bad","ONOCOY_USERNAME":"name","ONOCOY_PASSWORD":runtime_pw()}),
            "GNSS Receiver Serial Device",
        ),
        (
            "mysterium",
            json!({"UDP_PORTS":"2000:1000"}),
            "UDP port range",
        ),
    ] {
        assert_eq!(
            call(
                &env,
                Method::POST,
                &format!("/api/deploy/{slug}"),
                json!({"env":vars})
            )
            .await,
            (
                StatusCode::BAD_REQUEST,
                json!({"detail":format!("Invalid value for: {why}")})
            )
        );
    }
    assert!(st.lock().unwrap().last_method.is_none());
}

#[tokio::test]
async fn gpu_preflight() {
    let env = setup_server();
    let st = worker(&env).await;
    let mut body = json!({"env":{"KRYPTEX_EMAIL":"a@example.org","WORKER_NAME":"cpu1"}});
    assert_eq!(
        call(&env, Method::POST, "/api/deploy/kryptex-etc", body.clone()).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"This worker did not report the catalog GPU grant for Kryptex Pool (Ethereum Classic). Update the worker and wait for its next heartbeat."})
        )
    );
    body["image"] = json!("another/image");
    assert_eq!(
        call(&env, Method::POST, "/api/deploy/kryptex-etc", body).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"kryptex-etc uses a GPU and runs only the catalog image."})
        )
    );
    assert!(st.lock().unwrap().last_method.is_none());
}

#[tokio::test]
async fn command_bookkeeping() {
    let env = setup_server();
    let _st = worker(&env).await;
    let spec = json!({"image":"honeygain/honeygain","env":{"HONEYGAIN_DEVICE_NAME":"node-one"},"approval":"ignored","route":3,"expected_container":"none"});
    let (code, v) = call(
        &env,
        Method::POST,
        "/api/workers/1/command",
        json!({"command":"deploy","slug":"honeygain","spec":spec}),
    )
    .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployments WHERE slug='honeygain' AND container_id='abc123def456'"
        ),
        1
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM health_events WHERE slug='honeygain' AND event='start' AND worker_id=1 AND instance=1"
        ),
        1
    );
    let enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE worker_id=1 AND slug='honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    let saved: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&enc).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"image":"honeygain/honeygain","env":{"HONEYGAIN_DEVICE_NAME":"node-one"}})
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM device_identities WHERE slug='honeygain' AND worker_id=1 AND status='active' AND name='HONEYGAIN_DEVICE_NAME' AND instance='1'"
        ),
        1
    );
}

#[tokio::test]
async fn compose_hostname() {
    let env = setup_server();
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    assert_eq!(
        call(&env, Method::GET, "/api/compose/honeygain", Value::Null)
            .await
            .1,
        json!(
            include_str!("honeygain.yaml")
                .replace("\r\n", "\n")
                .replace("{hostname}", host.trim())
        )
    );
}
#[tokio::test]
async fn compose_gpu_bytes() {
    let env = setup_server();
    assert_eq!(
        call(&env, Method::GET, "/api/compose/kryptex-etc", Value::Null)
            .await
            .1,
        json!(include_str!("kryptex-etc.yaml").replace("\r\n", "\n"))
    );
}

#[tokio::test]
async fn custom_service() {
    let env = setup_server();
    let st = worker(&env).await;
    let value = runtime_secret("custom", 3);
    let def = json!({"name":"Demo","image":"demo:v1","env":[{"key":"CONFIG","value":value,"secret":true}],"data_path":"/data","command":"go"});
    let enc = env.store.fernet().encrypt_value(&def.to_string()).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-demo',?)",
            [enc],
        )
        .unwrap()
    });
    let (code, detail) = call(&env, Method::GET, "/api/services/custom-demo", Value::Null).await;
    assert_eq!(code, 200);
    assert!(!detail.to_string().contains(&value));
    assert_eq!(detail["definition"]["env"][0]["is_set"], true);
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/deploy/custom-demo",
            json!({"image":"bad"})
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"Change the image by editing the custom service"})
        )
    );
    assert_eq!(
        call(&env, Method::POST, "/api/deploy/custom-demo", json!({}))
            .await
            .0,
        200
    );
    assert_eq!(
        st.lock().unwrap().last_body.as_ref().unwrap()["env"]["CONFIG"],
        value
    );
}

#[tokio::test]
async fn broken_detail() {
    let env = setup_server();
    assert_eq!(
        call(&env, Method::POST, "/api/deploy/gradient", json!({})).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"Service 'gradient' is no longer available for deployment (broken)"})
        )
    );
}

#[tokio::test]
async fn routed_remove() {
    let env = setup_server();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let worker = Router::new().route(
        "/api/proxied/honeygain/1",
        delete(move || async move {
            if attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                return (
                    StatusCode::GATEWAY_TIMEOUT,
                    Json(json!({"detail":"timeout"})),
                );
            }
            (
                StatusCode::OK,
                Json(json!({"containers":["copy","tunnel"]})),
            )
        }),
    );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
    let worker_key = runtime_secret("box-remove", 402);
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&worker_key),
        "[]",
    );
    let def = env
        .store
        .fernet()
        .encrypt_value(&json!({"kind":"http","host":"example.org","port":80}).to_string())
        .unwrap();
    let spec = env
        .store
        .fernet()
        .encrypt_value(&json!({"route":{"proxy_id":1}}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute("INSERT INTO proxies(definition_encrypted) VALUES(?)", [def])
            .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES('honeygain',1,?)",
            [spec],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxied_copies(slug,worker_id,proxy_id) VALUES('honeygain',1,1)",
            [],
        )
        .unwrap();
    });
    let (code, out) = call(
        &env,
        Method::DELETE,
        "/api/services/honeygain?worker_id=1",
        json!({}),
    )
    .await;
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["status"], "removing");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE removing_since IS NOT NULL"
        ),
        1
    );
    assert_eq!(count(&env, "SELECT count(*) FROM deployment_specs"), 1);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM health_events WHERE event='remove' AND instance IS NULL"
        ),
        1
    );
    assert_eq!(
        call(
            &env,
            Method::DELETE,
            "/api/services/honeygain?worker_id=1",
            json!({})
        )
        .await,
        (
            StatusCode::OK,
            json!({"status":"removed","containers":["copy","tunnel"]})
        )
    );
    assert_eq!(count(&env, "SELECT count(*) FROM proxied_copies"), 0);
    assert_eq!(count(&env, "SELECT count(*) FROM deployment_specs"), 0);
}

#[tokio::test]
async fn routed_deployment_and_keep() {
    let env = setup_server();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captures = seen.clone();
    let worker = Router::new().route(
        "/api/proxied/honeygain/1/deploy",
        get(|| async { Json(json!({"expected_container":"none"})) }).post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                captures.lock().unwrap().push((headers, body));
                Json(json!({"container_id":"routed","exit":{"ip":"1.1.1.1","country":"AU"}}))
            },
        ),
    );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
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
    let definition = json!({"name":"Home","kind":"http","host":"example.org","port":8080,"password":runtime_pw()});
    let enc = env
        .store
        .fernet()
        .encrypt_value(&definition.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,?)",
            rusqlite::params![
                enc,
                json!({"capped_at":"now","cap_reason":"Over quota"}).to_string()
            ],
        )
        .unwrap();
    });
    let mut body = honey();
    body["route"] = json!(1);
    body["route_acknowledged"] = json!(["account_risk"]);
    let path = "/api/deploy/honeygain";
    assert_eq!(
        call(&env, Method::POST, path, body.clone()).await,
        (StatusCode::CONFLICT, json!({"detail":"Over quota"}))
    );
    env.store
        .with_connection(|c| c.execute("UPDATE proxies SET state='{}'", []).unwrap());
    assert_eq!(
        call(&env, Method::POST, path, body.clone()).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"This worker is too old to deploy a service through a proxy, or has no Docker socket. Update it first."})
        )
    );
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info=?",
            [json!({"features":["route_at_deploy","proxied_isolation"]}).to_string()],
        )
        .unwrap()
    });
    for payload in [body, honey()] {
        let (code, result) = call(&env, Method::POST, path, payload).await;
        assert_eq!(code, 200, "{result}");
        assert_eq!(
            result["route"],
            json!({"proxy_id":1,"name":"Home","exit_ip":"1.1.1.1","country":"AU"})
        );
    }
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE runs_alone=1 AND proxy_id=1 AND worker_id=1"
        ),
        1
    );
    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 2);
    for (headers, body) in sent.iter() {
        assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {key}"));
        assert_eq!(body["expected_container"], "none");
        assert_eq!(body["routed"], true);
        assert_eq!(body["acknowledged"], json!(["account_risk"]));
        assert_eq!(
            body["earner"]["env"]["HONEYGAIN_EMAIL"],
            "owner@example.org"
        );
        assert_eq!(body["proxy"]["password"], definition["password"]);
    }
}

#[tokio::test]
async fn copies_need_worker_support() {
    let env = setup_server();
    let st = worker(&env).await;
    let mut body = honey();
    body["instances"] = json!(2);
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info=?",
            [json!({"device_type":"desktop"}).to_string()],
        )
        .unwrap()
    });
    let (status, detail) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        body,
    )
    .await;
    assert_eq!(status, 409, "{detail}");
    assert!(detail["detail"].as_str().unwrap().contains("Desktop"));
    assert!(st.lock().unwrap().last_auth.is_none());
}

#[tokio::test]
async fn command_write_rolls_back() {
    let env = setup_server();
    let _worker = worker(&env).await;
    env.store.with_connection(|c|c.execute_batch("CREATE TRIGGER reject_spec BEFORE INSERT ON deployment_specs BEGIN SELECT RAISE(ABORT, 'test failure'); END;").unwrap());
    let response = call(
        &env,
        Method::POST,
        "/api/workers/1/command",
        json!({"command":"deploy","slug":"honeygain","spec":{"image":"honeygain/honeygain"}}),
    )
    .await;
    assert_eq!(response.0, 500);
    assert_eq!(count(&env, "SELECT count(*) FROM deployments"), 0);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM health_events WHERE event='start'"
        ),
        0
    );
}

#[tokio::test]
async fn action_and_compose_query_and_path_validation_matches_3x() {
    // Expected answers recorded from real 3.x FastAPI TestClient (app/main.py).
    // 64-bit integer overflow returns 422 int_parsing_size per PLAN.md.
    let env = setup_server();

    // 1. Auth vs validation order (unauthenticated caller).
    let unauth_cases: &[(Method, &str, StatusCode)] = &[
        (
            Method::GET,
            "/api/services/honeygain/logs?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::POST,
            "/api/services/honeygain/start?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::POST,
            "/api/stop/honeygain?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::DELETE,
            "/api/services/honeygain?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::DELETE,
            "/api/remove/honeygain?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::POST,
            "/api/deploy/honeygain?worker_id=abc",
            StatusCode::UNAUTHORIZED,
        ),
        (
            Method::POST,
            "/api/workers/abc/command",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::GET,
            "/api/compose?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            Method::GET,
            "/api/compose/honeygain?worker_id=abc",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ];
    for (method, path, expected) in unauth_cases {
        let req = Request::builder()
            .method(method.clone())
            .uri(*path)
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .body(Body::empty())
            .unwrap();
        let resp = env.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), *expected, "unauth {method} {path}");
    }

    // 2. Integer query and path parameters (owner caller).
    type IntCase<'a> = (Method, &'a str, Value, StatusCode, Option<(&'a str, Value)>);
    let int_cases: &[IntCase<'_>] = &[
        (
            Method::GET,
            "/api/services/honeygain/logs?worker_id=1.0",
            Value::Null,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            Method::GET,
            "/api/services/honeygain/logs?worker_id=1_0",
            Value::Null,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            Method::GET,
            "/api/services/honeygain/logs?worker_id=1.5",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::GET,
            "/api/services/honeygain/logs?worker_id=99999999999999999999",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing_size", json!(["query", "worker_id"]))),
        ),
        (
            Method::GET,
            "/api/services/honeygain/logs?lines=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "lines"]))),
        ),
        (
            Method::GET,
            "/api/services/honeygain/logs?instance=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "instance"]))),
        ),
        (
            Method::POST,
            "/api/services/honeygain/start?worker_id=1_0&instance=1_0",
            Value::Null,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            Method::POST,
            "/api/services/honeygain/start?worker_id=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::POST,
            "/api/stop/honeygain?worker_id=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::POST,
            "/api/deploy/honeygain?worker_id=abc",
            json!({}),
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::POST,
            "/api/workers/abc/command",
            json!({"command": "status"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["path", "worker_id"]))),
        ),
        (
            Method::POST,
            "/api/workers/99999999999999999999/command",
            json!({"command": "status"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing_size", json!(["path", "worker_id"]))),
        ),
        (
            Method::POST,
            "/api/workers/1_0/command",
            json!({"command": "start", "slug": "honeygain"}),
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            Method::GET,
            "/api/compose?worker_id=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::GET,
            "/api/compose?worker_id=1_0",
            Value::Null,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            Method::GET,
            "/api/compose/honeygain?worker_id=abc",
            Value::Null,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(("int_parsing", json!(["query", "worker_id"]))),
        ),
        (
            Method::GET,
            "/api/compose/honeygain?worker_id=1_0",
            Value::Null,
            StatusCode::NOT_FOUND,
            None,
        ),
    ];
    for (method, path, body, expected_status, expected_err) in int_cases {
        let (st, resp) = call(&env, method.clone(), path, body.clone()).await;
        assert_eq!(st, *expected_status, "{method} {path}: {resp}");
        if let Some((kind, loc)) = expected_err {
            assert_eq!(resp["detail"][0]["type"], *kind, "{method} {path}: {resp}");
            assert_eq!(resp["detail"][0]["loc"], *loc, "{method} {path}: {resp}");
        }
    }

    // 3. delete_volumes spellings against real 3.x: invalid values must return 422
    // and never call the worker or delete volumes.
    let st_worker = worker(&env).await;
    for raw in ["true", "True", "TRUE", "1", "yes", "y", "on", "t"] {
        let path = format!("/api/services/honeygain?worker_id=1&delete_volumes={raw}");
        let (st, body) = call(&env, Method::DELETE, &path, Value::Null).await;
        assert_eq!(st, StatusCode::OK, "delete_volumes={raw}: {body}");
        let req_query = st_worker
            .lock()
            .unwrap()
            .last_query
            .clone()
            .unwrap_or_default();
        assert!(
            req_query.contains("\"delete_volumes\": \"true\""),
            "delete_volumes={raw} must forward delete_volumes=true, got {req_query:?}"
        );
    }
    for raw in ["false", "False", "0", "no", "n", "off", "f"] {
        let path = format!("/api/services/honeygain?worker_id=1&delete_volumes={raw}");
        let (st, body) = call(&env, Method::DELETE, &path, Value::Null).await;
        assert_eq!(st, StatusCode::OK, "delete_volumes={raw}: {body}");
        let req_query = st_worker
            .lock()
            .unwrap()
            .last_query
            .clone()
            .unwrap_or_default();
        assert!(
            !req_query.contains("\"delete_volumes\": \"true\""),
            "delete_volumes={raw} must not forward delete_volumes=true, got {req_query:?}"
        );
    }
    for raw in ["maybe", "", "2", "1.0", "0.0", "%20true%20"] {
        st_worker.lock().unwrap().last_path = None;
        let path = format!("/api/services/honeygain?worker_id=1&delete_volumes={raw}");
        let (st, body) = call(&env, Method::DELETE, &path, Value::Null).await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "delete_volumes={raw}: {body}"
        );
        assert_eq!(
            body["detail"][0]["type"], "bool_parsing",
            "delete_volumes={raw}: {body}"
        );
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["query", "delete_volumes"]),
            "delete_volumes={raw}: {body}"
        );
        assert!(
            st_worker.lock().unwrap().last_path.is_none(),
            "invalid delete_volumes={raw} must never reach the worker"
        );
    }

    // Repeated delete_volumes keys: last value wins, and a trailing invalid value fails 422.
    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/services/honeygain?worker_id=1&delete_volumes=true&delete_volumes=false",
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "true then false: {body}");
    assert!(
        !st_worker
            .lock()
            .unwrap()
            .last_query
            .clone()
            .unwrap_or_default()
            .contains("\"delete_volumes\": \"true\"")
    );

    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/services/honeygain?worker_id=1&delete_volumes=false&delete_volumes=true",
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "false then true: {body}");
    assert!(
        st_worker
            .lock()
            .unwrap()
            .last_query
            .clone()
            .unwrap_or_default()
            .contains("\"delete_volumes\": \"true\"")
    );

    st_worker.lock().unwrap().last_path = None;
    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/services/honeygain?worker_id=1&delete_volumes=true&delete_volumes=maybe",
        Value::Null,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "true then maybe: {body}"
    );
    assert_eq!(body["detail"][0]["type"], "bool_parsing");
    assert!(st_worker.lock().unwrap().last_path.is_none());

    // Invalid allow_delete_critical and only_if_restore_unfinished return 422 bool_parsing.
    for flag in ["allow_delete_critical", "only_if_restore_unfinished"] {
        st_worker.lock().unwrap().last_path = None;
        let path = format!("/api/services/honeygain?worker_id=1&{flag}=maybe");
        let (st, body) = call(&env, Method::DELETE, &path, Value::Null).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{flag}: {body}");
        assert_eq!(body["detail"][0]["type"], "bool_parsing");
        assert_eq!(body["detail"][0]["loc"], json!(["query", flag]));
        assert!(st_worker.lock().unwrap().last_path.is_none());
    }

    // Legacy /api/remove/{slug} accepts 3.x bool spellings and rejects invalid ones (keeping input).
    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/remove/honeygain?worker_id=1&delete_volumes=True",
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "/api/remove True: {body}");
    assert!(
        st_worker
            .lock()
            .unwrap()
            .last_query
            .clone()
            .unwrap_or_default()
            .contains("\"delete_volumes\": \"true\"")
    );

    st_worker.lock().unwrap().last_path = None;
    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/remove/honeygain?worker_id=1&delete_volumes=maybe",
        Value::Null,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "/api/remove maybe: {body}"
    );
    assert_eq!(body["detail"][0]["type"], "bool_parsing");
    assert_eq!(body["detail"][0]["input"], "maybe");
    assert!(st_worker.lock().unwrap().last_path.is_none());
}

#[tokio::test]
async fn worker_command_and_whitespace_body_validation_matches_3x() {
    // Expected responses recorded from real 3.x FastAPI TestClient against
    // POST /api/workers/1/command, /api/proxies/1/copies, and
    // /api/services/honeygain/wallet-seed/reveal.
    let env = setup_server();

    let send_raw = |path: &str, cookie: Option<&str>, raw: &'static [u8]| {
        let app = env.app.clone();
        let path = path.to_owned();
        let cookie = cookie.map(str::to_owned);
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(&path)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, c);
            }
            let resp = app
                .oneshot(req.body(Body::from(raw)).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, body)
        }
    };

    type CmdCase<'a> = (
        &'a str,
        Option<&'a str>,
        &'static [u8],
        StatusCode,
        Option<Value>,
    );
    let owner = Some(env.owner_cookie.as_str());
    let cases: &[CmdCase<'_>] = &[
        (
            "empty",
            owner,
            b"",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"missing","loc":["body"],"msg":"Field required"}]})),
        ),
        (
            "spaces",
            owner,
            b"  ",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"json_invalid","loc":["body",2],"msg":"JSON decode error"}]})),
        ),
        (
            "null",
            owner,
            b"null",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}]})),
        ),
        (
            "list",
            owner,
            b"[]",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}]})),
        ),
        (
            "empty_obj",
            owner,
            b"{}",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"missing","loc":["body","command"],"msg":"Field required"}]})),
        ),
        (
            "cmd_int",
            owner,
            br#"{"command":1}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"string_type","loc":["body","command"],"msg":"Input should be a valid string"}]})),
        ),
        (
            "spec_list",
            owner,
            br#"{"command":"start","spec":[]}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"dict_type","loc":["body","spec"],"msg":"Input should be a valid dictionary"}]})),
        ),
        (
            "bad_json",
            owner,
            b"{bad",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"json_invalid","loc":["body",1],"msg":"JSON decode error"}]})),
        ),
        (
            "lax_bool_null_pw",
            owner,
            br#"{"command":"start","slug":"honeygain","allow_shared_identity":"yes","step_up_password":null}"#,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            "anon_empty_obj",
            None,
            b"{}",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(json!({"detail":[{"type":"missing","loc":["body","command"],"msg":"Field required"}]})),
        ),
    ];

    for &(label, cookie, payload, expected_status, ref expected_body) in cases {
        let (st, body) = send_raw("/api/workers/1/command", cookie, payload).await;
        assert_eq!(st, expected_status, "case {label}: {body}");
        if let Some(exp) = expected_body {
            assert_eq!(&body, exp, "case {label}");
        }
    }

    // Whitespace-only body is json_invalid (not missing) on required worker_routes::model routes.
    for path in [
        "/api/proxies/1/copies",
        "/api/services/honeygain/wallet-seed/reveal",
    ] {
        let (st, body) = send_raw(path, owner, b"  ").await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{path} spaces: {body}"
        );
        assert_eq!(
            body["detail"][0]["type"], "json_invalid",
            "{path} spaces: {body}"
        );
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["body", 2]),
            "{path} spaces: {body}"
        );
    }

    // Content-Type enforcement on POST /api/workers/1/command: text/plain or missing
    // Content-Type must return 422 model_attributes_type and never call the worker.
    let st_worker = worker(&env).await;
    for ct in [Some("text/plain"), None] {
        st_worker.lock().unwrap().last_path = None;
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/workers/1/command")
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::COOKIE, &env.owner_cookie);
        if let Some(ct_val) = ct {
            req = req.header(header::CONTENT_TYPE, ct_val);
        }
        let resp = env
            .app
            .clone()
            .oneshot(
                req.body(Body::from(r#"{"command":"start","slug":"honeygain"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "ct={ct:?}");
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body,
            json!({"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}]}),
            "ct={ct:?}"
        );
        assert!(
            st_worker.lock().unwrap().last_path.is_none(),
            "non-JSON Content-Type {ct:?} must never call the worker"
        );
    }

    // Multi-source error collection on POST /api/workers/abc/command: path + body together.
    for (payload, expected_body) in [
        (
            b"".as_slice(),
            json!({"detail":[
                {"type":"int_parsing","loc":["path","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
                {"type":"missing","loc":["body"],"msg":"Field required"}
            ]}),
        ),
        (
            b"{}".as_slice(),
            json!({"detail":[
                {"type":"int_parsing","loc":["path","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
                {"type":"missing","loc":["body","command"],"msg":"Field required"}
            ]}),
        ),
    ] {
        let (st, body) = send_raw("/api/workers/abc/command", owner, payload).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body, expected_body);
    }
}

#[tokio::test]
async fn deploy_request_body_validation_matches_3x() {
    // Expected answers recorded from real 3.x FastAPI TestClient against POST /api/deploy/honeygain.
    let env = setup_server();
    let st_worker = worker(&env).await;
    let phrase_marker = "wallet phrase secret marker never echo";

    // StrictBool replace_existing refuses lax spellings and null without calling the worker.
    for val in [
        json!("yes"),
        json!("true"),
        json!(1),
        json!(1.0),
        Value::Null,
    ] {
        st_worker.lock().unwrap().last_path = None;
        let (st, body) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            json!({"replace_existing": val}),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "replace_existing={val}: {body}"
        );
        assert_eq!(
            body,
            json!({"detail":[{"type":"bool_type","loc":["body","replace_existing"],"msg":"Input should be a valid boolean"}]}),
            "replace_existing={val}"
        );
        assert!(
            st_worker.lock().unwrap().last_path.is_none(),
            "invalid replace_existing={val} must never call the worker"
        );
    }

    // Invalid DeployRequest fields and two-bad-fields ordering.
    let invalid_cases: &[(&str, Value, Value)] = &[
        (
            "env_null",
            json!({"env": null}),
            json!({"detail":[{"type":"dict_type","loc":["body","env"],"msg":"Input should be a valid dictionary"}]}),
        ),
        (
            "allow_shared_null",
            json!({"allow_shared_identity": null}),
            json!({"detail":[{"type":"bool_type","loc":["body","allow_shared_identity"],"msg":"Input should be a valid boolean"}]}),
        ),
        (
            "instances_bad",
            json!({"instances": "abc"}),
            json!({"detail":[{"type":"int_parsing","loc":["body","instances"],"msg":"Input should be a valid integer, unable to parse string as an integer"}]}),
        ),
        (
            "route_bad",
            json!({"route": "abc"}),
            json!({"detail":[{"type":"int_parsing","loc":["body","route"],"msg":"Input should be a valid integer, unable to parse string as an integer"}]}),
        ),
        (
            "route_big",
            json!({"route": 1e30}),
            json!({"detail":[{"type":"int_parsing_size","loc":["body","route"],"msg":"Unable to parse input string as an integer, exceeded maximum size"}]}),
        ),
        (
            "wallet_seed_int",
            json!({"wallet_seed": 123}),
            json!({"detail":[{"type":"model_attributes_type","loc":["body","wallet_seed"],"msg":"Input should be a valid dictionary or object to extract fields from"}]}),
        ),
        (
            "wallet_seed_empty",
            json!({"wallet_seed": {}}),
            json!({"detail":[{"type":"missing","loc":["body","wallet_seed","mode"],"msg":"Field required"}]}),
        ),
        (
            "wallet_seed_bad_mode",
            json!({"wallet_seed": {"mode": "bogus", "phrase": phrase_marker}}),
            json!({"detail":[{"type":"literal_error","loc":["body","wallet_seed","mode"],"msg":"Input should be 'generate' or 'import'"}]}),
        ),
        (
            "wallet_seed_bad_phrase",
            json!({"wallet_seed": {"mode": "import", "phrase": 123}}),
            json!({"detail":[{"type":"string_type","loc":["body","wallet_seed","phrase"],"msg":"Input should be a valid string"}]}),
        ),
        (
            "two_bad",
            json!({"replace_existing": "yes", "instances": "abc"}),
            json!({"detail":[
                {"type":"bool_type","loc":["body","replace_existing"],"msg":"Input should be a valid boolean"},
                {"type":"int_parsing","loc":["body","instances"],"msg":"Input should be a valid integer, unable to parse string as an integer"}
            ]}),
        ),
    ];
    for (label, payload, expected) in invalid_cases {
        st_worker.lock().unwrap().last_path = None;
        let (st, body) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            payload.clone(),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{label}: {body}");
        assert_eq!(&body, expected, "{label}");
        assert!(
            !body.to_string().contains(phrase_marker),
            "{label} must never echo wallet phrase"
        );
        assert!(
            st_worker.lock().unwrap().last_path.is_none(),
            "{label} must never call the worker"
        );
    }

    // Valid lax spellings and nulls accepted in 3.x must pass validation (never 422).
    for (label, payload) in [
        ("allow_shared_yes", json!({"allow_shared_identity": "yes"})),
        ("instances_str", json!({"instances": "2"})),
        ("instances_float", json!({"instances": 2.0})),
        ("instances_null", json!({"instances": null})),
        ("route_str", json!({"route": "1_0"})),
        ("route_float", json!({"route": 1.0})),
        ("route_null", json!({"route": null})),
        ("expected_null", json!({"expected_containers": null})),
        ("route_ack_null", json!({"route_acknowledged": null})),
        ("wallet_seed_null", json!({"wallet_seed": null})),
        (
            "wallet_seed_ok",
            json!({"wallet_seed": {"mode": "generate"}}),
        ),
    ] {
        let (st, body) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=999",
            payload,
        )
        .await;
        assert_ne!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{label} must pass validation: {body}"
        );
    }
}

#[tokio::test]
async fn model_content_type_deploy_fields_large_422_and_utf8_match_3x() {
    let env = setup_server();
    let st_worker = worker(&env).await;

    let send_ct = |path: &str, ct: Option<&str>, raw: Vec<u8>| {
        let app = env.app.clone();
        let cookie = env.owner_cookie.clone();
        let path = path.to_owned();
        let ct = ct.map(str::to_owned);
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(&path)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::COOKIE, cookie);
            if let Some(c) = ct {
                req = req.header(header::CONTENT_TYPE, c);
            }
            let resp = app
                .oneshot(req.body(Body::from(raw)).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, body)
        }
    };

    // S1: Every worker_routes::model handler rejects non-JSON Content-Type with 422
    // model_attributes_type and never calls the worker.
    for path in [
        "/api/deploy/honeygain?worker_id=1",
        "/api/workers/1/command",
        "/api/import/drafts/honeygain/deploy?worker_id=1",
        "/api/deploy/honeygain/device-names/copies?worker_id=1",
        "/api/proxies/1/copies",
        "/api/proxies/1/copies/1/honeygain/start",
        "/api/services/sia-hostd/wallet-seed/reveal",
    ] {
        for ct in [Some("text/plain"), None] {
            st_worker.lock().unwrap().last_path = None;
            let (st, body) = send_ct(path, ct, b"{}".to_vec()).await;
            assert_eq!(
                st,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path} ct={ct:?}: {body}"
            );
            assert_eq!(
                body["detail"][0]["type"], "model_attributes_type",
                "{path} ct={ct:?}: {body}"
            );
            assert_eq!(
                body["detail"][0]["loc"],
                json!(["body"]),
                "{path} ct={ct:?}: {body}"
            );
            assert!(
                st_worker.lock().unwrap().last_path.is_none(),
                "{path} ct={ct:?} must never call the worker"
            );
        }
    }

    // Optional-body route with zero bytes and no Content-Type still passes validation.
    let (st, body) = send_ct(
        "/api/deploy/honeygain/device-names/copies?worker_id=1",
        None,
        Vec::new(),
    )
    .await;
    assert_ne!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "empty optional body must pass validation: {body}"
    );

    // S2: device-names/copies uses full DEPLOY_FIELDS (strict replace_existing + all 12 fields in order).
    let (st, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain/device-names/copies?worker_id=1",
        json!({"replace_existing": "yes"}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body,
        json!({"detail":[{"type":"bool_type","loc":["body","replace_existing"],"msg":"Input should be a valid boolean"}]})
    );

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain/device-names/copies?worker_id=1",
        json!({"instances": "abc", "env": null}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"dict_type","loc":["body","env"],"msg":"Input should be a valid dictionary"},
            {"type":"int_parsing","loc":["body","instances"],"msg":"Input should be a valid integer, unable to parse string as an integer"}
        ]})
    );

    // S3: Non-JSON invalid UTF-8 bytes return 422 model_attributes_type, never 500.
    for path in [
        "/api/deploy/honeygain?worker_id=1",
        "/api/workers/1/command",
    ] {
        let (st, body) = send_ct(path, Some("text/plain"), vec![0xff, 0xfe]).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path} utf8: {body}");
        assert_eq!(
            body,
            json!({"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}]})
        );
    }

    // S4: A rejected body larger than 1 MiB (~1.2 MB) still returns the sanitized 422 JSON body.
    let big = format!(r#"{{"env":"{}"}}"#, "x".repeat(1_200_000));
    let (st, body) = send_ct(
        "/api/deploy/honeygain?worker_id=1",
        Some("application/json"),
        big.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "large 422: {body}");
    assert_eq!(
        body,
        json!({"detail":[{"type":"dict_type","loc":["body","env"],"msg":"Input should be a valid dictionary"}]})
    );

    // S6: Remaining routes collect path/query + body errors together.
    let (st, body) = call(
        &env,
        Method::POST,
        "/api/proxies/x/test?worker_id=y",
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"].as_array().unwrap().len(), 2, "{body}");

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/proxies/x/copies/y/honeygain/start",
        json!({"expected_containers": 1}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"].as_array().unwrap().len(), 3, "{body}");

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain/device-names/copies?worker_id=abc",
        json!({"env": null}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"].as_array().unwrap().len(), 2, "{body}");

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/import/drafts/honeygain/deploy?worker_id=abc",
        json!({"step_up_password": 12}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"].as_array().unwrap().len(), 2, "{body}");
}

#[tokio::test]
async fn deploy_sends_the_worker_build_but_records_the_fleet_default() {
    let svc: Value = serde_norway::from_str(include_str!(
        "../../../../../services/bandwidth/traffmonetizer.yml"
    ))
    .unwrap();
    let docker = &svc["docker"];
    for (machine, family) in [
        ("aarch64", "arm64"),
        ("arm64", "arm64"),
        ("armv7l", "arm"),
        ("arm", "arm"),
        ("x86_64", "amd64"),
        ("amd64", "amd64"),
        ("riscv64", ""),
        ("", ""),
    ] {
        let env = setup_server();
        let st = worker(&env).await;
        let info = if machine.is_empty() {
            json!({})
        } else {
            json!({"arch":machine})
        };
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET system_info=?", [info.to_string()])
                .unwrap()
        });
        let (code, _) = call(
            &env,
            Method::POST,
            "/api/deploy/traffmonetizer",
            json!({"env":{"TRAFFMONETIZER_TOKEN":runtime_secret("tm",42)}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{machine}");
        let expected = match family {
            "arm64" | "arm" => &docker["image_by_arch"][family],
            _ => &docker["image"],
        };
        assert!(expected.is_string());
        assert_eq!(
            &st.lock().unwrap().last_body.as_ref().unwrap()["image"],
            expected,
            "{machine}"
        );
        let enc:String=env.store.with_connection(|c|c.query_row("SELECT spec_encrypted FROM deployment_specs WHERE slug='traffmonetizer' AND worker_id=1",[],|r|r.get(0)).unwrap());
        let saved: Value =
            serde_json::from_str(&env.store.fernet().decrypt_value(&enc).unwrap()).unwrap();
        assert_eq!(saved["image"], docker["image"], "{machine}");
    }
}
