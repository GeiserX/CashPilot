//! Client-disconnect persistence, slug validation, shutdown drain, and routed cap tests.
use super::live_helpers::{count, local_ip};
use super::*;
use axum::body::Bytes;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Log = Arc<Mutex<Vec<(String, String, Option<String>)>>>;
const CID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn fake(delay: u64) -> (Log, u16) {
    let log: Log = Default::default();
    let l = log.clone();
    let app = Router::new().fallback(
        move |m: Method, uri: axum::http::Uri, h: HeaderMap, _b: Bytes| {
            let l = l.clone();
            async move {
                let auth = h
                    .get(header::AUTHORIZATION)
                    .map(|v| v.to_str().unwrap().to_owned());
                l.lock()
                    .unwrap()
                    .push((m.to_string(), uri.path().to_owned(), auth));
                if m != Method::GET && delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                if m == Method::GET && uri.path().ends_with("deploy-checked") {
                    return Json(json!({"expected_container": "none"}));
                }
                Json(json!({
                    "status":"ok",
                    "container_id":CID,
                    "containers":["earner"],
                    "exit_ip":"1.1.1.1",
                    "country":"AU",
                    "ms":5,
                    "logs":"x",
                    "phrase": format!("{} {}", ["abandon"; 11].join(" "), "about"),
                    "address": "addr:test"
                }))
            }
        },
    );
    let listener = TcpListener::bind(("0.0.0.0", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (log, port)
}

async fn boxed(delay: u64) -> (TestEnv, Log) {
    let env = setup_server();
    let (log, port) = fake(delay).await;
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &format!("http://{}:{port}", local_ip()),
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["proxy_tunnel","route_at_deploy","wallet_seed_file"]}'"#,
            [],
        )
        .unwrap();
    });
    (env, log)
}

fn seed_proxy(env: &TestEnv, capped: bool) {
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name":"Home",
                "cap_gb":1.0,
                "kind":"http",
                "host":"example.org",
                "port":8080,
                "password":runtime_pw()
            })
            .to_string(),
        )
        .unwrap();
    let state = if capped {
        json!({"capped_at":"y","cap_reason":"z","used_bytes":4})
    } else {
        json!({})
    };
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,?)",
            rusqlite::params![def, state.to_string()],
        )
        .unwrap();
        for s in ["honeygain", "grass"] {
            c.execute(
                "INSERT INTO proxied_copies(proxy_id,worker_id,slug,stopped_by_cap) VALUES(1,1,?,1)",
                [s],
            )
            .unwrap();
        }
    });
}

async fn over_tcp(env: &TestEnv, log: &Log, method: &str, path: &str, body: &str, hang_up: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = env.app.clone();
    tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let svc = hyper::service::service_fn(move |mut r: Request<hyper::body::Incoming>| {
            let app = app.clone();
            async move {
                r.extensions_mut().insert(ConnectInfo(peer));
                app.oneshot(r.map(Body::new)).await
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
            .await;
    });
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost:8080\r\nOrigin: http://localhost:8080\r\nCookie: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            env.owner_cookie,
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut got = false;
    for _ in 0..3000 {
        if log.lock().unwrap().iter().any(|r| r.0 != "GET") {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if !got {
        let mut b = vec![0; 4096];
        let n = tokio::time::timeout(Duration::from_secs(1), s.read(&mut b))
            .await
            .map(|r| r.unwrap_or(0))
            .unwrap_or(0);
        panic!(
            "worker never called; answer: {}",
            String::from_utf8_lossy(&b[..n])
        );
    }
    if hang_up {
        drop(s)
    } else {
        std::mem::forget(s)
    }
}

async fn assert_disconnect_persists(method: &str, path: &str, body: &str, capped: bool, sql: &str) {
    for hang_up in [false, true] {
        let (env, log) = boxed(400).await;
        seed_proxy(&env, capped);
        over_tcp(&env, &log, method, path, body, hang_up).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut n = count(&env, sql);
        while n != 1 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            n = count(&env, sql);
        }
        assert_eq!(
            n, 1,
            "hang_up={hang_up}: {method} {path}: worker did it, server did not record it within 20s"
        );
    }
}

#[tokio::test]
async fn slug_validation_matrix() {
    let (env, log) = boxed(0).await;
    seed_proxy(&env, false);
    let long = "a".repeat(3000);
    let slugs = [
        "..%2Fproxied%2Fhoneygain%2F5",
        "%2e%2e%2fproxied%2fhoneygain%2f5",
        "%252e%252e%2Fproxied%2Fhoneygain%2F5",
        "%252E%252E%2Fproxied%2Fhoneygain%2F5",
        ".%252e%2Fproxied%2Fhoneygain%2F5",
        ".%09.%2Fproxied%2Fhoneygain%2F5",
        ".%0A.%2Fproxied%2Fhoneygain%2F5",
        "..%5Cproxied%5Choneygain%5C5",
        "%252e%252e",
        "%2e%2e",
        "%252e",
        "honeygain%2Finstances%2F2",
        "x%3Fy",
        "x%23y",
        "caf%C3%A9",
        "%20",
        &long,
    ];
    let routes = [
        ("GET", "/api/services/{}/logs?worker_id=1", ""),
        ("POST", "/api/services/{}/start?worker_id=1", ""),
        ("POST", "/api/services/{}/stop?worker_id=1", ""),
        ("POST", "/api/services/{}/restart?worker_id=1", ""),
        ("POST", "/api/stop/{}?worker_id=1", ""),
        ("POST", "/api/restart/{}?worker_id=1", ""),
        ("DELETE", "/api/services/{}?worker_id=1", ""),
        ("DELETE", "/api/remove/{}?worker_id=1", ""),
        ("POST", "/api/proxies/1/copies/1/{}/start", "o"),
        ("POST", "/api/proxies/1/copies/1/{}/stop", "o"),
        ("DELETE", "/api/proxies/1/copies/1/{}", "o"),
        ("POST", "/api/deploy/{}?worker_id=1", "o"),
        ("POST", "/api/import/drafts/{}/deploy?worker_id=1", "o"),
        ("POST", "/api/payout-registry/{}/backup-export", "o"),
        ("POST", "/api/services/{}/wallet-seed/reveal", "o"),
        (
            "POST",
            "/api/deploy/{}/device-names/copies?worker_id=1",
            "o",
        ),
    ];
    let mut bad = Vec::new();
    for (m, route, owner) in routes {
        for slug in slugs {
            log.lock().unwrap().clear();
            let cookie = if owner == "o" {
                &env.owner_cookie
            } else {
                &env.writer_cookie
            };
            let _ = env
                .app
                .clone()
                .oneshot(req(
                    Method::from_bytes(m.as_bytes()).unwrap(),
                    &route.replace("{}", slug),
                    cookie,
                    if m == "POST" { Some(json!({})) } else { None },
                ))
                .await
                .unwrap();
            let seen: Vec<String> = log
                .lock()
                .unwrap()
                .iter()
                .map(|r| format!("{} {}", r.0, r.1))
                .collect();
            if !seen.is_empty() && slug != long {
                bad.push(format!("{m} {} -> {seen:?}", route.replace("{}", slug)));
            }
        }
    }

    // POST /api/workers/1/command with invalid service names in JSON body
    let plain_bad = [
        "../proxied/honeygain/5",
        "honeygain/instances/2",
        "honeygain\n",
        ".custom-my_app.v2",
        ".hidden",
        "x?y",
        "x#y",
        "..",
        ".",
        "a\\b",
        "a%2fb",
        "a\x01b",
    ];
    for cmd in ["start", "stop", "restart", "remove", "deploy"] {
        for slug in plain_bad {
            log.lock().unwrap().clear();
            let body = if cmd == "deploy" {
                json!({"command": cmd, "slug": slug, "spec": {"image": "i", "env": {}}})
            } else {
                json!({"command": cmd, "slug": slug})
            };
            let _ = env
                .app
                .clone()
                .oneshot(req(
                    Method::POST,
                    "/api/workers/1/command",
                    &env.owner_cookie,
                    Some(body),
                ))
                .await
                .unwrap();
            let seen: Vec<String> = log
                .lock()
                .unwrap()
                .iter()
                .map(|r| format!("{} {}", r.0, r.1))
                .collect();
            if !seen.is_empty() {
                bad.push(format!(
                    "POST /api/workers/1/command ({cmd}, {slug:?}) -> {seen:?}"
                ));
            }
        }
    }

    // Identity change with a non-canonical slug stored in device_identities
    let enc_val = env.store.fernet().encrypt_value("old-dev").unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO device_identities (id, slug, worker_id, instance, kind, name, value_encrypted, source, status) \
             VALUES (901, '../honeygain', 1, '1', 'env', 'HONEYGAIN_DEVICE_NAME', ?, 'deploy', 'active')",
            [enc_val],
        )
        .unwrap();
    });
    log.lock().unwrap().clear();
    let _ = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/identities/901/change",
            &env.owner_cookie,
            Some(json!({"value": "new-dev"})),
        ))
        .await
        .unwrap();
    if !log.lock().unwrap().is_empty() {
        bad.push(format!(
            "POST /api/identities/901/change -> {:?}",
            *log.lock().unwrap()
        ));
    }
    assert!(bad.is_empty(), "bad slugs reached worker: {bad:?}");

    // Legitimate canonical custom slug must still reach the worker
    log.lock().unwrap().clear();
    let r = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/custom-my-app-v2/logs?worker_id=1",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|h| h.1 == "/api/containers/custom-my-app-v2/logs")
    );
}

#[tokio::test]
async fn service_start_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/services/honeygain/start?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM health_events WHERE event='start'",
    )
    .await;
}
#[tokio::test]
async fn service_stop_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/services/honeygain/stop?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM health_events WHERE event='stop'",
    )
    .await;
}
#[tokio::test]
async fn service_restart_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/services/honeygain/restart?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM health_events WHERE event='restart'",
    )
    .await;
}
#[tokio::test]
async fn legacy_stop_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/stop/honeygain?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM health_events WHERE event='stop'",
    )
    .await;
}
#[tokio::test]
async fn legacy_restart_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/restart/honeygain?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM health_events WHERE event='restart'",
    )
    .await;
}
#[tokio::test]
async fn service_remove_persists_after_disconnect() {
    assert_disconnect_persists(
        "DELETE",
        "/api/services/honeygain?worker_id=1",
        "",
        false,
        "SELECT count(*) FROM health_events WHERE event='remove'",
    )
    .await;
}
#[tokio::test]
async fn copy_start_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/proxies/1/copies/1/honeygain/start",
        "{}",
        false,
        "SELECT count(*) FROM proxied_copies WHERE slug='honeygain' AND stopped_by_cap=0",
    )
    .await;
}
#[tokio::test]
async fn copy_stop_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/proxies/1/copies/1/honeygain/stop",
        "{}",
        false,
        "SELECT count(*) FROM proxied_copies WHERE slug='honeygain' AND stopped_by_cap=0",
    )
    .await;
}
#[tokio::test]
async fn copy_remove_persists_after_disconnect() {
    assert_disconnect_persists(
        "DELETE",
        "/api/proxies/1/copies/1/honeygain",
        "",
        false,
        "SELECT count(*)=0 FROM proxied_copies WHERE slug='honeygain'",
    )
    .await;
}
#[tokio::test]
async fn proxy_reset_usage_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/proxies/1/reset-usage",
        "{}",
        true,
        "SELECT count(*)=0 FROM proxied_copies WHERE stopped_by_cap=1",
    )
    .await;
}
#[tokio::test]
async fn proxy_edit_lifts_cap_after_disconnect() {
    assert_disconnect_persists(
        "PATCH",
        "/api/proxies/1",
        r#"{"cap_gb":10.0}"#,
        true,
        "SELECT count(*)=0 FROM proxied_copies WHERE stopped_by_cap=1",
    )
    .await;
}
#[tokio::test]
async fn proxy_test_persists_after_disconnect() {
    assert_disconnect_persists(
        "POST",
        "/api/proxies/1/test?worker_id=1",
        "{}",
        false,
        "SELECT count(*) FROM proxies WHERE json_extract(state,'$.last_test.ok')=1",
    )
    .await;
}
#[tokio::test]
async fn wallet_seed_reveal_persists_after_disconnect() {
    let pw = runtime_pw();
    let body = json!({"step_up_password": pw}).to_string();
    assert_disconnect_persists(
        "POST",
        "/api/services/sia-hostd/wallet-seed/reveal?worker_id=1",
        &body,
        false,
        "SELECT count(*) FROM audit_events WHERE action='wallet_seed_reveal' AND target='sia-hostd' AND outcome='revealed'",
    )
    .await;
}

#[tokio::test]
async fn shutdown_waits_for_detached_deploy() {
    let (env, log) = boxed(500).await;
    let body =
        json!({"env":{"HONEYGAIN_EMAIL":"a@b.invalid","HONEYGAIN_PASSWORD":"pw"}}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = env.app.clone();
    let scope = cashpilot_server::detached::Scope::new();
    let server_scope = scope.clone();
    tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let svc = hyper::service::service_fn(move |mut r: Request<hyper::body::Incoming>| {
            let app = app.clone();
            let scope = server_scope.clone();
            async move {
                r.extensions_mut().insert(ConnectInfo(peer));
                scope.run(app.oneshot(r.map(Body::new))).await
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
            .await;
    });
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!(
            "POST /api/deploy/honeygain?worker_id=1 HTTP/1.1
Host: localhost:8080
Origin: http://localhost:8080
Cookie: {}
Content-Type: application/json
Content-Length: {}

{body}",
            env.owner_cookie,
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    for _ in 0..3000 {
        if log.lock().unwrap().iter().any(|r| r.0 == "POST") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Browser disconnects mid-deploy, then shutdown drain runs immediately:
    drop(s);
    assert!(
        scope.drain(Duration::from_secs(5)).await,
        "shutdown drain timed out before detached deploy finished"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployment_specs WHERE slug='honeygain'"
        ),
        1,
        "record missing after shutdown drained detached deploy"
    );
}

#[tokio::test]
async fn routed_start_refuses_capped_clears_mark_and_masks_secret() {
    let fixture_raw = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/routed_start.json"),
    )
    .unwrap();
    let cases: Vec<Value> = serde_json::from_str(&fixture_raw).unwrap();
    assert_eq!(cases.len(), 4);

    // Build a fake worker that returns 404 on direct container start/stop,
    // 200 on uncapped proxied start, and 500 leaking proxy password on a special slug.
    let secret = runtime_pw();
    let secret_for_worker = secret.clone();
    let app = Router::new().fallback(move |_m: Method, uri: axum::http::Uri| {
        let sec = secret_for_worker.clone();
        async move {
            let p = uri.path();
            if p.starts_with("/api/containers/") {
                return (StatusCode::NOT_FOUND, Json(json!({"detail":"not found"})))
                    .into_response();
            }
            if p.contains("/grass/") {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"detail": format!("proxy failed with {sec}")})),
                )
                    .into_response();
            }
            Json(json!({"status":"started"})).into_response()
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let env = setup_server();
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &format!("http://{}:{port}", local_ip()),
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name":"Home","cap_gb":1.0,"kind":"http","host":"example.org","port":8080,"password":secret})
                .to_string(),
        )
        .unwrap();
    let spec_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"image":"honeygain/honeygain","env":{},"route":{"proxy_id":1}}).to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,?)",
            rusqlite::params![def, json!({"capped_at":"2026-01-01","cap_reason":"Monthly cap reached"}).to_string()],
        )
        .unwrap();
        for s in ["honeygain", "grass"] {
            c.execute(
                "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES(?,1,?)",
                rusqlite::params![s, &spec_enc],
            )
            .unwrap();
            c.execute(
                "INSERT INTO proxied_copies(proxy_id,worker_id,slug,stopped_by_cap) VALUES(1,1,?,1)",
                [s],
            )
            .unwrap();
        }
    });

    // 1. Capped start refused with 409 and exact 3.x cap_reason
    let r1 = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/services/honeygain/start?worker_id=1",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::CONFLICT);
    let b1: Value =
        serde_json::from_slice(&to_bytes(r1.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(b1["detail"], cases[0]["expected"]["detail"]);

    // 2. Capped stop allowed and clears stopped_by_cap
    let r2 = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/services/honeygain/stop?worker_id=1",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE slug='honeygain' AND stopped_by_cap=0"
        ),
        1
    );

    // 3. Uncap proxy: start succeeds and clears stopped_by_cap, and error masks proxy secret
    env.store.with_connection(|c| {
        c.execute("UPDATE proxies SET state='{}' WHERE id=1", [])
            .unwrap();
        c.execute(
            "UPDATE proxied_copies SET stopped_by_cap=1 WHERE slug='honeygain'",
            [],
        )
        .unwrap();
    });
    let r3 = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/services/honeygain/start?worker_id=1",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE slug='honeygain' AND stopped_by_cap=0"
        ),
        1
    );

    // 4. Error from worker on routed start masks proxy secret
    let r4 = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/services/grass/start?worker_id=1",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    let b4 = String::from_utf8_lossy(&to_bytes(r4.into_body(), 65536).await.unwrap()).into_owned();
    assert!(
        !b4.contains(&secret),
        "proxy secret leaked in routed start error: {b4}"
    );
}

#[tokio::test]
async fn d1_concurrent_deploy_and_remove_20_rounds_no_deadlock() {
    let (env, _log) = boxed(15).await;
    let payload = json!({"env":{"HONEYGAIN_EMAIL":"a@b.invalid","HONEYGAIN_PASSWORD":format!("{}{}", "pw_", "d1")}});
    for _ in 0..20 {
        let d1 = env.app.clone().oneshot(req(
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            &env.owner_cookie,
            Some(payload.clone()),
        ));
        let d2 = env.app.clone().oneshot(req(
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            &env.owner_cookie,
            Some(payload.clone()),
        ));
        let rm = env.app.clone().oneshot(req(
            Method::DELETE,
            "/api/services/honeygain?worker_id=1",
            &env.owner_cookie,
            None,
        ));
        let (r1, r2, r3) =
            tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(d1, d2, rm) })
                .await
                .expect("D1 deadlock between concurrent deploy and remove");
        assert!(r1.is_ok() && r2.is_ok() && r3.is_ok());
    }
}

#[tokio::test]
async fn d7_redeploy_clears_removed_tombstone_and_import_waiting() {
    let (env, _log) = boxed(0).await;
    env.store
        .set_config("_removed_deployment:honeygain", "2026-01-01")
        .unwrap();
    env.store
        .set_config("_import_waiting:honeygain", "2026-01-01")
        .unwrap();
    let payload = json!({"env":{"HONEYGAIN_EMAIL":"a@b.invalid","HONEYGAIN_PASSWORD":format!("{}{}", "pw_", "d7")}});
    let r = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            &env.owner_cookie,
            Some(payload),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM config WHERE key='_removed_deployment:honeygain'"
        ),
        0,
        "tombstone must be cleared after redeploy"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM config WHERE key='_import_waiting:honeygain'"
        ),
        0,
        "import_waiting must be cleared after redeploy"
    );
}

#[tokio::test]
async fn d8_save_preserves_legacy_fleet_wallet_phrase() {
    let (env, _log) = boxed(0).await;
    let phrase = format!("{} {}", ["abandon"; 11].join(" "), "about");
    let legacy_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"image":"ghcr.io/siafoundation/hostd","env":{"HOSTD_WALLET_SEED":phrase}})
                .to_string(),
        )
        .unwrap();
    let (_log2, port2) = fake(0).await;
    let wid2 = insert_worker(
        &env.store,
        "box-2",
        "Box 2",
        &format!("http://{}:{port2}", local_ip()),
        "online",
        Some(&runtime_secret("wk", 89)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET containers='[{"slug":"sia-hostd","container_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]' WHERE id=1"#,
            [],
        )
        .unwrap();
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["wallet_seed_file"]}' WHERE id=?"#,
            [wid2],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployments(slug,container_id,spec_encrypted,status) VALUES('sia-hostd',?,?,'running')",
            rusqlite::params![CID, &legacy_enc],
        )
        .unwrap();
    });
    let r = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/deploy/sia-hostd?worker_id={wid2}"),
            &env.owner_cookie,
            Some(json!({
                "env": {"HOSTD_API_PASSWORD": format!("{}{}", "pass_", "d8"), "SIA_STORAGE_DIR": "/mnt/sia"},
                "wallet_seed": {"mode": "generate"}
            })),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // Box 1's fleet-only legacy phrase must now be preserved in deployment_specs for box 1!
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployment_specs WHERE slug='sia-hostd' AND worker_id=1"
        ),
        1,
        "fleet-only wallet phrase was lost instead of preserved for box 1"
    );
}
