//! Parity tests for deploy, redeploy, scale-down, wallet seed, and removal flows.
use super::live_helpers::{call, count, honey, local_ip};
use super::*;
use axum::body::Bytes;
use std::time::Duration;

type Log = Arc<Mutex<Vec<(String, String, Value)>>>;
const CID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn fake(running: bool, delay: u64) -> (Log, String) {
    let log: Log = Default::default();
    let l = log.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
        let l = l.clone();
        async move {
            let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            l.lock()
                .unwrap()
                .push((m.to_string(), uri.path().to_owned(), body.clone()));
            if m == Method::POST && delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let have = if running { CID } else { "none" };
            if m == Method::POST
                && uri.path().ends_with("deploy-checked")
                && uri.path().contains("honeygain")
                && body["expected_container"] != have
                && body["instance"].is_null()
            {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"detail":{"error":"deploy_target_changed","message":"x","current_container":have}})),
                )
                    .into_response();
            }
            if m == Method::GET && uri.path().ends_with("deploy-checked") {
                let q = uri.query().unwrap_or("");
                let v = if q.contains("instance=1") { have } else { "none" };
                return Json(json!({"expected_container": v})).into_response();
            }
            Json(json!({"status":"ok","container_id":CID})).into_response()
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (log, url)
}

async fn boxed(running: bool, delay: u64, info: Value, containers: Value) -> (TestEnv, Log, i64) {
    let env = setup_server();
    let (log, url) = fake(running, delay).await;
    let id = insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 88)),
        &containers.to_string(),
    );
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET system_info=?", [info.to_string()])
            .unwrap()
    });
    (env, log, id)
}

use crate::common::{ALL_WORKER_FEATURES, overlap_fake_worker, record, send_heartbeat};

fn posted(log: &Log) -> Value {
    log.lock()
        .unwrap()
        .iter()
        .find(|r| r.0 == "POST")
        .map(|r| r.2.clone())
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn redeploy_button_asks_for_confirmation() {
    let (env, _log, id) = boxed(true, 0, json!({}), json!([])).await;
    record(
        &env,
        id,
        "honeygain",
        json!({"image":"honeygain/honeygain","env":honey()["env"]}),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain",
        json!({"env":{},"replace_existing":true}),
    )
    .await;
    assert_eq!(
        (code, body["detail"]["error"].as_str()),
        (StatusCode::CONFLICT, Some("confirm_deploy_targets")),
        "{body}"
    );
}

#[tokio::test]
async fn redeploy_keeps_recorded_hostname_and_mounts() {
    let (env, log, id) = boxed(true, 0, json!({}), json!([])).await;
    record(
        &env,
        id,
        "honeygain",
        json!({
            "image":"honeygain/honeygain",
            "env":honey()["env"],
            "hostname":"my-old-name",
            "ports":{"9/tcp":9},
            "volumes":{"/mnt/own":{"bind":"/data","mode":"rw"}},
            "network_mode":"host"
        }),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain",
        json!({"env":{},"replace_existing":true,"expected_containers":{"1":CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let s = posted(&log);
    assert!(
        s["volumes"].get("/mnt/own").is_some(),
        "recorded mount lost: {}",
        s["volumes"]
    );
    assert_eq!(s["hostname"], "my-old-name");
    assert_eq!(s["network_mode"], "host");
    assert_eq!(s["ports"]["9/tcp"], 9);
}

#[tokio::test]
async fn scale_down_removes_extra_copies() {
    let list = json!([
        {"slug":"honeygain","instance":1,"status":"running"},
        {"slug":"honeygain","instance":2,"status":"running"},
        {"slug":"honeygain","instance":3,"status":"running"}
    ]);
    let (env, log, id) = boxed(true, 0, json!({"features":["instances"]}), list).await;
    record(
        &env,
        id,
        "honeygain",
        json!({"image":"honeygain/honeygain","env":honey()["env"],"instances":3}),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain",
        json!({"env":{},"instances":1,"replace_existing":true,"expected_containers":{"1":CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let gone: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.0 == "DELETE")
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(
        gone,
        [
            "/api/containers/honeygain/instances/2",
            "/api/containers/honeygain/instances/3"
        ]
    );
}

#[tokio::test]
async fn plain_deploy_sends_gvisor_choice() {
    let info = json!({
        "os":"Linux",
        "features":["runtime_choice"],
        "layers":{"runtimes":[{"name":"runsc","gvisor":true,"hostnet":true,"net_raw":true}]}
    });
    let (env, log, _) = boxed(false, 0, info, json!([])).await;
    env.store
        .set_config(
            "worker_box-id_runtime_choice",
            &json!({"default":"gvisor","earners":{"honeygain":"gvisor"}}).to_string(),
        )
        .unwrap();
    let (code, body) = call(&env, Method::POST, "/api/deploy/honeygain", honey()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(posted(&log)["runtime_choice"], "gvisor");
}

#[tokio::test]
async fn deploy_ignores_an_unsupported_saved_runtime_but_keeps_a_valid_default() {
    for (saved, expected) in [
        (json!({"default":"kata","earners":{}}), None),
        (json!({"earners":{"honeygain":"kata"}}), None),
        (
            json!({"default":"runc","earners":{"honeygain":"kata"}}),
            Some("runc"),
        ),
    ] {
        let info = json!({
            "os":"Linux", "features":["runtime_choice"],
            "layers":{"runtimes":[{"name":"runsc","gvisor":true,"hostnet":true}]}
        });
        let (env, log, _) = boxed(false, 0, info, json!([])).await;
        env.store
            .set_config("worker_box-id_runtime_choice", &saved.to_string())
            .unwrap();
        let (code, body) = call(&env, Method::POST, "/api/deploy/honeygain", honey()).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let request = posted(&log);
        assert!(request["image"].is_string(), "missing deploy request");
        assert_eq!(
            request.get("runtime_choice").cloned(),
            expected.map(Value::from),
            "{saved}"
        );
    }
}

#[tokio::test]
async fn command_and_import_deploy_send_gvisor_choice() {
    let info = json!({
        "os":"Linux",
        "features":["runtime_choice"],
        "layers":{"runtimes":[{"name":"runsc","gvisor":true,"hostnet":true,"net_raw":true}]}
    });
    let (env, log, id) = boxed(false, 0, info, json!([])).await;
    env.store
        .set_config(
            "worker_box-id_runtime_choice",
            &json!({"default":"gvisor","earners":{"honeygain":"gvisor"}}).to_string(),
        )
        .unwrap();
    // Worker command deploy
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command":"deploy","slug":"honeygain","spec":{"image":"honeygain/honeygain","env":honey()["env"]}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(posted(&log)["runtime_choice"], "gvisor");

    // Import deploy
    log.lock().unwrap().clear();
    let enc = env
        .store
        .fernet()
        .encrypt_value(&honey()["env"].to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO import_drafts(slug,source,env_encrypted) VALUES('honeygain','compose',?)",
            [&enc],
        )
        .unwrap();
    });
    let (code2, body2) = call(
        &env,
        Method::POST,
        &format!("/api/import/drafts/honeygain/deploy?worker_id={id}"),
        json!({}),
    )
    .await;
    assert_eq!(code2, StatusCode::OK, "{body2}");
    assert_eq!(posted(&log)["runtime_choice"], "gvisor");
}

#[tokio::test]
async fn wallet_seed_goes_to_the_file_not_the_env() {
    let (env, log, id) = boxed(
        false,
        0,
        json!({"features":["wallet_seed_file"]}),
        json!([]),
    )
    .await;
    let svc = call(&env, Method::GET, "/api/services/sia-hostd", Value::Null)
        .await
        .1;
    let mut vars = json!({});
    let sample_phrase = format!("{} about", ["abandon"; 11].join(" "));
    let key = svc["docker"]["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["seed_file"].is_object())
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    for v in svc["docker"]["env"].as_array().unwrap() {
        if v["required"] == true {
            let k = v["key"].as_str().unwrap();
            vars[k] = if v["seed_file"].is_object() {
                json!(sample_phrase)
            } else if k.contains("DIR") || k.contains("PATH") {
                json!("/mnt/sia-test")
            } else {
                json!("pass-val")
            };
        }
    }
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({"env":vars}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "deploy failed: {body}");
    let sent = posted(&log);
    assert!(sent.is_object(), "expected captured worker deploy POST");
    assert_eq!(sent["wallet_seed"]["phrase"], json!(sample_phrase));
    assert!(
        sent["env"].get(&key).is_none(),
        "status {code} {body}: phrase sent as container variable {key}"
    );
}

#[tokio::test]
async fn wallet_seed_generate_import_and_desktop_retain() {
    // 1. Generate path ("create a wallet")
    let (env, log, id) = boxed(
        false,
        0,
        json!({"features":["wallet_seed_file"]}),
        json!([]),
    )
    .await;
    let svc = call(&env, Method::GET, "/api/services/sia-hostd", Value::Null)
        .await
        .1;
    let mut base_vars = json!({});
    for v in svc["docker"]["env"].as_array().unwrap() {
        if v["required"] == true && !v["seed_file"].is_object() {
            let k = v["key"].as_str().unwrap();
            base_vars[k] = if k.contains("DIR") || k.contains("PATH") {
                json!("/mnt/sia-test")
            } else {
                json!(format!("{}-{}", "pass", "val"))
            };
        }
    }
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({"env":base_vars,"wallet_seed":{"mode":"generate"}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let sent = posted(&log);
    assert_eq!(sent["wallet_seed"]["mode"], "generate");
    assert!(sent["env"].get("HOSTD_WALLET_SEED").is_none());

    // 2. Valid BIP-39 import path: seed goes to wallet_seed, never env, never saved record
    let (env2, log2, id2) = boxed(
        false,
        0,
        json!({"features":["wallet_seed_file"]}),
        json!([]),
    )
    .await;
    let valid_phrase = format!("{} {}", ["abandon"; 11].join(" "), "about");
    let (code2, body2) = call(
        &env2,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id2}"),
        json!({
            "env":base_vars,
            "wallet_seed":{"mode":"import","phrase":valid_phrase}
        }),
    )
    .await;
    assert_eq!(code2, StatusCode::OK, "{body2}");
    let sent2 = posted(&log2);
    assert_eq!(sent2["wallet_seed"]["mode"], "import");
    assert!(sent2["env"].get("HOSTD_WALLET_SEED").is_none());
    let stored_enc: String = env2.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug='sia-hostd' AND worker_id=?",
            [id2],
            |r| r.get(0),
        )
        .unwrap()
    });
    let stored_plain = env2.store.fernet().decrypt_value(&stored_enc).unwrap();
    assert!(
        !stored_plain.contains("wallet_seed"),
        "wallet_seed leaked into record"
    );
    assert!(
        !stored_plain.contains("HOSTD_WALLET_SEED"),
        "seed key leaked into record"
    );
    assert!(
        !stored_plain.contains(&valid_phrase),
        "seed phrase leaked into record"
    );

    // 3. Desktop removal retains legacy wallet phrase
    let (env3, _log3, id3) = boxed(
        true,
        0,
        json!({"device_type":"desktop","docker_available":true}),
        json!([{"slug":"sia-hostd","status":"running"}]),
    )
    .await;
    record(
        &env3,
        id3,
        "sia-hostd",
        json!({"image":"ghcr.io/siafoundation/hostd","env":{"HOSTD_WALLET_SEED":valid_phrase}}),
    );
    let (code3, body3) = call(
        &env3,
        Method::DELETE,
        &format!("/api/services/sia-hostd?worker_id={id3}"),
        Value::Null,
    )
    .await;
    assert_eq!(code3, StatusCode::OK, "{body3}");
    assert_eq!(
        count(
            &env3,
            "SELECT count(*) FROM retained_wallet_phrases WHERE slug='sia-hostd'"
        ),
        1,
        "desktop removal did not retain legacy wallet phrase"
    );
}

#[tokio::test]
async fn remove_writes_tombstone() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"docker_available":true}),
        json!([{"slug":"honeygain","status":"running"}]),
    )
    .await;
    record(&env, id, "honeygain", json!({"image":"x","env":{}}));
    let (code, body) = call(
        &env,
        Method::DELETE,
        &format!("/api/services/honeygain?worker_id={id}"),
        Value::Null,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM config WHERE key='_removed_deployment:honeygain'"
        ),
        1,
        "no tombstone"
    );
}

#[tokio::test]
async fn remove_keeps_fleet_row_while_other_box_runs_it() {
    let (env, _log, id) = boxed(true, 0, json!({"docker_available":true}), json!([])).await;
    record(&env, id, "honeygain", json!({"image":"x","env":{}}));
    insert_worker(
        &env.store,
        "box-2",
        "Box 2",
        "http://10.0.0.9:1",
        "online",
        Some(&runtime_secret("k2", 2)),
        r#"[{"slug":"honeygain","status":"running"}]"#,
    );
    let (code, body) = call(
        &env,
        Method::DELETE,
        &format!("/api/services/honeygain?worker_id={id}"),
        Value::Null,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployments WHERE slug='honeygain'"
        ),
        1,
        "fleet row dropped while box 2 runs it"
    );
}

#[tokio::test]
async fn heartbeat_retries_pending_copy_removal() {
    let (env, log, id) = boxed(false, 0, json!({"docker_available":true}), json!([])).await;
    let key = runtime_secret("wk", 88);
    let def_enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"protocol":"socks5","host":"10.0.0.5","port":1080}).to_string())
        .unwrap();
    let pid: i64 = env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted) VALUES(42,?)",
            [&def_enc],
        )
        .unwrap();
        let pid = c.last_insert_rowid();
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug,removing_since) VALUES(?,?,'honeygain',datetime('now'))",
            rusqlite::params![pid, id],
        )
        .unwrap();
        pid
    });
    let worker_url: String = env.store.with_connection(|c| {
        c.query_row("SELECT url FROM workers WHERE id=?", [id], |r| r.get(0))
            .unwrap()
    });
    let hb_body = json!({
        "client_id": "box-id",
        "name": "Box",
        "url": worker_url,
        "containers": [],
        "apps": [],
        "system_info": {"docker_available": true}
    });
    let hb_req = Request::builder()
        .method(Method::POST)
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(hb_body.to_string()))
        .unwrap();
    let resp = env.app.clone().oneshot(hb_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    for _ in 0..40 {
        if count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE slug='honeygain'",
        ) == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let deleted = log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.0 == "DELETE" && r.1 == format!("/api/proxied/honeygain/{pid}"));
    assert!(
        deleted,
        "heartbeat did not retry DELETE /api/proxied/honeygain/{pid}"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE slug='honeygain'"
        ),
        0,
        "pending copy row not cleared after heartbeat retry"
    );
}

#[tokio::test]
async fn migrate_scrubs_phrase_from_env_and_prior_and_stores_wallet_address() {
    let env = setup_server();
    let log: Log = Default::default();
    let l = log.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
        let l = l.clone();
        async move {
            let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            l.lock()
                .unwrap()
                .push((m.to_string(), uri.path().to_owned(), body.clone()));
            if m == Method::GET && uri.path().ends_with("deploy-checked") {
                return Json(json!({"expected_container": CID})).into_response();
            }
            Json(json!({
                "status": "ok",
                "container_id": CID,
                "wallet": {"created": false, "address": "addr:migrated-1234"}
            }))
            .into_response()
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let id = insert_worker(
        &env.store,
        "box-mig",
        "BoxMig",
        &url,
        "online",
        Some(&runtime_secret("wk", 91)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET system_info='{"features":["wallet_seed_file"]}' WHERE id=?"#,
            [id],
        )
        .unwrap();
    });
    let phrase = format!("{} {}", ["abandon"; 11].join(" "), "about");
    record(
        &env,
        id,
        "sia-hostd",
        json!({
            "image": "ghcr.io/siafoundation/hostd",
            "env": {
                "HOSTD_API_PASSWORD": format!("{}{}", "pass_", "mig"),
                "SIA_STORAGE_DIR": "/mnt/sia",
                "HOSTD_WALLET_SEED": phrase
            }
        }),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let sent = posted(&log);
    assert_eq!(sent["wallet_seed"]["mode"], "migrate");
    assert!(
        sent["env"].get("HOSTD_WALLET_SEED").is_none(),
        "m10env: migrated phrase leaked back into sent env"
    );
    let (cur_enc, prior_enc, fleet_enc): (String, Option<String>, String) =
        env.store.with_connection(|c| {
            let (cur, prior): (String, Option<String>) = c
                .query_row(
                    "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug='sia-hostd' AND worker_id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let fleet: String = c
                .query_row(
                    "SELECT spec_encrypted FROM deployments WHERE slug='sia-hostd'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (cur, prior, fleet)
        });
    let cur_plain = env.store.fernet().decrypt_value(&cur_enc).unwrap();
    let fleet_plain = env.store.fernet().decrypt_value(&fleet_enc).unwrap();
    assert!(
        !cur_plain.contains(&phrase),
        "phrase leaked into deployment_specs.spec_encrypted"
    );
    assert!(
        !fleet_plain.contains(&phrase),
        "phrase leaked into deployments.spec_encrypted"
    );
    if let Some(pe) = prior_enc {
        let prior_plain = env.store.fernet().decrypt_value(&pe).unwrap();
        assert!(
            !prior_plain.contains(&phrase),
            "D4: phrase still present in deployment_specs.prior_spec_encrypted after migrate"
        );
    }
    let cur_json: Value = serde_json::from_str(&cur_plain).unwrap();
    assert_eq!(
        cur_json["wallet_address"].as_str(),
        Some("addr:migrated-1234"),
        "D4: wallet_address not stored"
    );
}

#[tokio::test]
async fn d1_all_three_locks_concurrent_20_rounds() {
    let env = setup_server();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| async move {
        let p = uri.path().to_owned();
        if m == Method::GET && p.contains("deploy") {
            return Json(json!({"expected_container": "none"})).into_response();
        }
        tokio::time::sleep(std::time::Duration::from_millis(8)).await;
        Json(json!({"status": "ok", "container_id": CID, "containers": ["earner"]})).into_response()
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let id = insert_worker(
        &env.store,
        "box-3locks",
        "Box3Locks",
        &url,
        "online",
        Some(&runtime_secret("wk", 97)),
        "[]",
    );
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name":"Home","cap_gb":1.0,"kind":"http","host":"example.org","port":8080,"password":runtime_pw()})
                .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET last_heartbeat=datetime('now'), system_info='{"os":"Linux","docker_available":true,"features":["instances","proxy_tunnel","route_at_deploy","proxied_isolation","wallet_seed_file"]}' WHERE id=?"#,
            [id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,'{}')",
            [def],
        )
        .unwrap();
    });
    for _ in 0..20 {
        env.store.with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO proxied_copies(proxy_id,worker_id,slug,runs_alone,removing_since) VALUES(1,?,'honeygain',1,datetime('now'))",
                [id],
            )
            .unwrap();
        });
        let app1 = env.app.clone();
        let app2 = env.app.clone();
        let app3 = env.app.clone();
        let app4 = env.app.clone();
        let app5 = env.app.clone();
        let ck = env.owner_cookie.clone();
        let url_hb = url.clone();
        let d1 = tokio::spawn(async move {
            let r = req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &ck,
                Some(honey()),
            );
            app1.oneshot(r).await.unwrap().status()
        });
        let ck2 = env.owner_cookie.clone();
        let d2 = tokio::spawn(async move {
            let r = req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &ck2,
                Some(honey()),
            );
            app2.oneshot(r).await.unwrap().status()
        });
        let ck3 = env.owner_cookie.clone();
        let rem = tokio::spawn(async move {
            let r = req(
                Method::DELETE,
                &format!("/api/services/honeygain?worker_id={id}"),
                &ck3,
                None,
            );
            app3.oneshot(r).await.unwrap().status()
        });
        let ck4 = env.owner_cookie.clone();
        let routed_d = tokio::spawn(async move {
            let r = req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &ck4,
                Some(
                    json!({"env": honey()["env"], "route": 1, "route_acknowledged": ["account_risk", "reduced_isolation"]}),
                ),
            );
            app4.oneshot(r).await.unwrap().status()
        });
        let hb = tokio::spawn(async move {
            let r = Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {}", runtime_secret("wk", 97)))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "client_id": "box-3locks",
                        "name": "Box3Locks",
                        "url": url_hb,
                        "containers": [],
                        "apps": [],
                        "system_info": {"os": "Linux", "docker_available": true, "features": ["instances","proxy_tunnel","route_at_deploy","proxied_isolation"]}
                    })
                    .to_string(),
                ))
                .unwrap();
            app5.oneshot(r).await.unwrap().status()
        });
        let joined = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            (
                d1.await.unwrap(),
                d2.await.unwrap(),
                rem.await.unwrap(),
                routed_d.await.unwrap(),
                hb.await.unwrap(),
            )
        })
        .await;
        assert!(
            joined.is_ok(),
            "deadlock across claim + deploy_lock + copy_lock"
        );
    }
}

#[tokio::test]
async fn deploy_reports_kept_settings_and_route_left_on_failure() {
    let env = setup_server();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_cb = fail.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let fail_cb = fail_cb.clone();
        async move {
            if m == Method::GET && uri.path() == "/api/status" {
                return Json(json!({"proxied_only": false})).into_response();
            }
            if m == Method::GET && uri.path().contains("deploy") {
                return Json(json!({"expected_container": CID})).into_response();
            }
            if m == Method::POST && fail_cb.load(std::sync::atomic::Ordering::SeqCst) {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"detail": "worker refused direct deploy"})),
                )
                    .into_response();
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let id = insert_worker(
        &env.store,
        "box-m9",
        "BoxM9",
        &url,
        "online",
        Some(&runtime_secret("wk", 98)),
        "[]",
    );
    record(
        &env,
        id,
        "honeygain",
        json!({"image": "honeygain/honeygain", "env": honey()["env"], "hostname": "old-node"}),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({"env": honey()["env"], "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let kept = body["kept_from_previous_deployment"]
        .as_array()
        .expect("kept_from_previous_deployment array must be returned");
    assert!(
        kept.iter()
            .any(|v| v.as_str().unwrap_or("").contains("hostname")),
        "expected hostname divergence in kept_from_previous_deployment: {kept:?}"
    );

    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name":"HomeProxy","cap_gb":1.0,"kind":"http","host":"example.org","port":8080,"password":runtime_pw()})
                .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,'{}')",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(1,?,'honeygain',1)",
            [id],
        )
        .unwrap();
    });
    record(
        &env,
        id,
        "honeygain",
        json!({"image": "honeygain/honeygain", "env": honey()["env"], "route": {"proxy_id": 1}}),
    );
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({"env": {}, "route": 0, "step_up_password": runtime_pw()}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    let detail = body["detail"].to_string();
    assert!(
        detail.contains("HomeProxy"),
        "route_left error must name the proxy left: {detail}"
    );
}

#[tokio::test]
async fn desktop_gets_projected_spec_and_refuses_wallet_command() {
    let env = setup_server();
    let log: Log = Default::default();
    let l = log.clone();
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
        let l = l.clone();
        async move {
            let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            l.lock()
                .unwrap()
                .push((m.to_string(), uri.path().to_owned(), body));
            if m == Method::GET && uri.path().ends_with("deploy-checked") {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let desk = insert_worker(
        &env.store,
        "box-desk",
        "Desk",
        &url,
        "online",
        Some(&runtime_secret("wk", 99)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            r#"UPDATE workers SET system_info='{"device_type":"desktop","docker_available":true}' WHERE id=?"#,
            [desk],
        )
        .unwrap();
    });

    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={desk}"),
        honey(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let sent = posted(&log);
    let keys: std::collections::BTreeSet<&str> = sent
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for k in &keys {
        assert!(
            matches!(*k, "image" | "env" | "instance" | "expected_container"),
            "Desktop deploy leaked extra field {k}: {sent}"
        );
    }

    let before_posts = log.lock().unwrap().iter().filter(|r| r.0 == "POST").count();
    let phrase = format!("{} {}", ["abandon"; 11].join(" "), "about");
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{desk}/command"),
        json!({
            "command": "deploy",
            "slug": "honeygain",
            "spec": {
                "image": "honeygain/honeygain",
                "env": {"HOSTD_WALLET_SEED": phrase}
            }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        log.lock().unwrap().iter().filter(|r| r.0 == "POST").count(),
        before_posts,
        "wallet payload POST reached Desktop worker"
    );
}

// ---------------------------------------------------------------------------
// 72-scenario 3.x differential comparison (`oracle_72_scenarios.json`)
// ---------------------------------------------------------------------------
//
// Fields not compared verbatim (and why):
// - `calls`: read-only `GET` pre-flight probes (`/api/status`, `.../deploy-checked`,
//   `.../deploy`) are excluded because they do not mutate worker state and may vary in count.
// - `approval` and `route_approval` fields: normalized to `"<tok>"` because they carry
//   per-request HMAC timestamps/nonces.
// - Brand display name: `"CashPilotClub"` and `"CashPilot"` are normalized to `"CP"`.
// - Empty `{}` / `[]` / `null` object entries are omitted during recursive normalization.
//
// Every other field in `res`, `calls`, and `db` (`deployments`, `specs`, `copies`,
// `retained`, `marks`, `ident`, `audit`, `health`) is compared verbatim.

/// Accepted differences from 3.x: `(scenario_name, field_path, reason)`.
const ACCEPTED_ORACLE_DIFFS: &[(&str, &str, &str)] = &[(
    "remove_routed_pending",
    ".res[0][1].note",
    "Rust translates the pending-removal note to Spanish when Accept-Language is es; 3.x returns English.",
)];

fn oracle_unscrub(v: Value) -> Value {
    let pw = runtime_pw();
    let p12 = format!("{} about", ["abandon"; 11].join(" "));
    let p12_bad = ["abandon"; 12].join(" ");
    let p24 = format!("{} art", ["abandon"; 23].join(" "));
    let p12_url = format!("{}%20about", ["abandon"; 11].join("%20"));
    let p12_a = format!("{} ", ["abandon"; 6].join(" "));
    let p12_b = format!("{} about", ["abandon"; 5].join(" "));
    fn walk(v: Value, subs: &[(&str, &str)]) -> Value {
        match v {
            Value::Object(m) => {
                Value::Object(m.into_iter().map(|(k, val)| (k, walk(val, subs))).collect())
            }
            Value::Array(a) => Value::Array(a.into_iter().map(|i| walk(i, subs)).collect()),
            Value::String(mut s) => {
                for (tok, rep) in subs {
                    if s.contains(tok) {
                        s = s.replace(tok, rep);
                    }
                }
                Value::String(s)
            }
            other => other,
        }
    }
    walk(
        v,
        &[
            ("__P24__", &p24),
            ("__P12_URL__", &p12_url),
            ("__P12_BAD__", &p12_bad),
            ("__P12_A__", &p12_a),
            ("__P12_B__", &p12_b),
            ("__P12__", &p12),
            ("__PW__", &pw),
        ],
    )
}

fn oracle_norm(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if val.is_null()
                    || val.as_object().is_some_and(|o| o.is_empty())
                    || val.as_array().is_some_and(|a| a.is_empty())
                {
                    continue;
                }
                if (k == "approval" || k == "route_approval")
                    && val.as_str().is_some_and(|s| !s.is_empty())
                {
                    out.insert(k.clone(), json!("<tok>"));
                } else {
                    let nv = oracle_norm(val);
                    if nv.is_null()
                        || nv.as_object().is_some_and(|o| o.is_empty())
                        || nv.as_array().is_some_and(|a| a.is_empty())
                    {
                        continue;
                    }
                    out.insert(k.clone(), nv);
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(oracle_norm).collect()),
        Value::String(s) => {
            Value::String(s.replace("CashPilotClub", "CP").replace("CashPilot", "CP"))
        }
        other => other.clone(),
    }
}

fn oracle_diff(a: &Value, b: &Value, path: &str, out: &mut Vec<(String, Value, Value)>) {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            let mut keys: std::collections::BTreeSet<&str> =
                ma.keys().map(String::as_str).collect();
            keys.extend(mb.keys().map(String::as_str));
            for k in keys {
                let p = format!("{path}.{k}");
                match (ma.get(k), mb.get(k)) {
                    (Some(va), Some(vb)) => oracle_diff(va, vb, &p, out),
                    (Some(va), None) => out.push((p, va.clone(), json!("-"))),
                    (None, Some(vb)) => out.push((p, json!("-"), vb.clone())),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(la), Value::Array(lb)) => {
            if la.len() != lb.len() {
                out.push((format!("{path}#"), json!(la), json!(lb)));
                return;
            }
            for (i, (xa, xb)) in la.iter().zip(lb.iter()).enumerate() {
                oracle_diff(xa, xb, &format!("{path}[{i}]"), out);
            }
        }
        _ => {
            if a != b {
                out.push((path.to_owned(), a.clone(), b.clone()));
            }
        }
    }
}

fn oracle_dec(env: &TestEnv, v: Option<String>) -> Value {
    let Some(v) = v.filter(|s| !s.is_empty()) else {
        return Value::Null;
    };
    let plain = env.store.fernet().decrypt_value(&v).unwrap_or(v);
    serde_json::from_str(&plain).unwrap_or(Value::String(plain))
}

fn oracle_dump(env: &TestEnv) -> Value {
    use rusqlite::types::ValueRef;
    let q = |sql: &str, enc_cols: &[usize]| -> Vec<Value> {
        let raw: Vec<Vec<Value>> = env.store.with_connection(|c| {
            let mut stmt = c.prepare(sql).unwrap();
            let n = stmt.column_count();
            stmt.query_map([], |r| {
                Ok((0..n)
                    .map(|i| match r.get_ref(i).unwrap() {
                        ValueRef::Integer(v) => json!(v),
                        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                        _ => Value::Null,
                    })
                    .collect())
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
        });
        raw.into_iter()
            .map(|row| {
                Value::Array(
                    row.into_iter()
                        .enumerate()
                        .map(|(i, v)| {
                            if enc_cols.contains(&i) {
                                oracle_dec(env, v.as_str().map(str::to_owned))
                            } else {
                                v
                            }
                        })
                        .collect(),
                )
            })
            .collect()
    };
    json!({
        "deployments": q("SELECT slug,container_id,spec_encrypted FROM deployments ORDER BY 1", &[2]),
        "specs": q("SELECT slug,worker_id,spec_encrypted,prior_spec_encrypted FROM deployment_specs ORDER BY 1,2", &[2, 3]),
        "copies": q("SELECT proxy_id,worker_id,slug,removing_since IS NOT NULL,coalesce(stopped_by_cap,0) FROM proxied_copies ORDER BY 1,2,3", &[]),
        "retained": q("SELECT slug,worker_id,phrases_encrypted FROM retained_wallet_phrases ORDER BY 1,2", &[2]),
        "marks": q("SELECT key FROM config WHERE key LIKE '\\_removed%' ESCAPE '\\' OR key LIKE '\\_import%' ESCAPE '\\' ORDER BY 1", &[])
            .into_iter()
            .map(|v| v[0].clone())
            .collect::<Vec<_>>(),
        "ident": q("SELECT slug,worker_id,instance,name,status,value_encrypted FROM device_identities ORDER BY 1,2,3,4,5", &[5]),
        "audit": q("SELECT action,target,outcome,worker_id FROM audit_events ORDER BY id", &[]),
        "health": q("SELECT slug,event,detail,worker_id,instance FROM health_events ORDER BY id", &[]),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn oracle_72_scenarios_match_3x() {
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/deploy_parity/oracle_72_scenarios.json");
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(&fixture_path).unwrap()).unwrap();
    let fixture = oracle_unscrub(raw);
    let sia = fixture["sia"].clone();
    let scenarios = fixture["scenarios"].as_array().unwrap();
    let expected_map = fixture["expected"].as_object().unwrap();
    assert_eq!(scenarios.len(), 96);

    let run = async {
        let sem = Arc::new(tokio::sync::Semaphore::new(6));
        let mut handles = Vec::with_capacity(scenarios.len());

        for s in scenarios.iter().cloned() {
            let sia = sia.clone();
            let exp_val = expected_map[s["name"].as_str().unwrap()].clone();
            let sem = sem.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.unwrap();
            let name = s["name"].as_str().unwrap();
            let env = setup_server();
            let calls: Arc<Mutex<Vec<Value>>> = Default::default();
            let (l, sc) = (calls.clone(), Arc::new(s.clone()));
            let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
                let (l, sc) = (l.clone(), sc.clone());
                async move {
                    let full = uri.path_and_query().unwrap().as_str()[2..].to_owned();
                    let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                    l.lock().unwrap().push(json!([m.as_str(), full, body]));
                    let p = &full[1..];
                    let key = format!("{p}#{}", body["instance"].as_i64().unwrap_or(1));
                    for r in sc["rules"].as_array().unwrap() {
                        if r[0] == m.as_str() && key.contains(r[1].as_str().unwrap()) {
                            return (
                                StatusCode::from_u16(r[2].as_u64().unwrap() as u16).unwrap(),
                                Json(r[3].clone()),
                            )
                                .into_response();
                        }
                    }
                    let q = p.split('?').next().unwrap();
                    Json(if m == Method::GET && q.contains("deploy") {
                        json!({"expected_container": sc["expected"]})
                    } else if q == "/api/status" {
                        json!({"proxied_only": false})
                    } else if m == Method::DELETE {
                        json!({"status": "removed", "containers": ["earner"]})
                    } else {
                        json!({"status": "ok", "container_id": CID})
                    })
                    .into_response()
                }
            });
            let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
            let url = format!("http://{}", li.local_addr().unwrap());
            let srv = tokio::spawn(async move { axum::serve(li, app).await.unwrap() });

            for (i, b) in s["boxes"].as_array().unwrap().iter().enumerate() {
                let id = insert_worker(
                    &env.store,
                    &format!("box-{}", i + 1),
                    &format!("Box{}", i + 1),
                    &format!("{url}/w{}", i + 1),
                    "online",
                    Some(&runtime_secret("wk", i as u32)),
                    &b["containers"].to_string(),
                );
                env.store.with_connection(|c| {
                    c.execute(
                        "UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?",
                        rusqlite::params![b["si"].to_string(), id],
                    )
                    .unwrap();
                });
            }
            for r in s["recs"].as_array().unwrap() {
                let e = env
                    .store
                    .fernet()
                    .encrypt_value(&r["spec"].to_string())
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployments(slug,container_id,spec_encrypted,status) VALUES(?,?,?,'running')",
                        rusqlite::params![r["slug"].as_str(), r["cid"].as_str(), e],
                    )
                    .unwrap();
                    if let Some(w) = r["wid"].as_i64() {
                        c.execute(
                            "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES(?,?,?)",
                            rusqlite::params![r["slug"].as_str(), w, e],
                        )
                        .unwrap();
                    }
                });
            }
            for p in s["proxies"].as_array().unwrap() {
                let mut p = p.clone();
                let st = p
                    .as_object_mut()
                    .unwrap()
                    .remove("_state")
                    .unwrap_or(json!({}));
                let e = env.store.fernet().encrypt_value(&p.to_string()).unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO proxies(definition_encrypted,state) VALUES(?,?)",
                        rusqlite::params![e, st.to_string()],
                    )
                    .unwrap();
                });
            }
            for cp in s["copies"].as_array().unwrap() {
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(?,?,?,1)",
                        rusqlite::params![cp[0].as_i64(), cp[1].as_i64(), cp[2].as_str()],
                    )
                    .unwrap();
                });
            }
            if let Some(sqls) = s.get("sql").and_then(Value::as_array) {
                for stmt in sqls {
                    let q = stmt[0].as_str().unwrap();
                    let v = stmt[1].as_str().unwrap();
                    let enc = env.store.fernet().encrypt_value(v).unwrap();
                    env.store.with_connection(|c| {
                        c.execute(q, [enc]).unwrap();
                    });
                }
            }

            let mut res = Vec::new();
            for step in s["steps"].as_array().unwrap() {
                let mut body = step["b"].clone();
                if body["env"] == "@sia" {
                    body["env"] = sia.clone();
                }
                let mut r = req(
                    step["m"].as_str().unwrap().parse().unwrap(),
                    step["p"].as_str().unwrap(),
                    &env.owner_cookie,
                    (!body.is_null()).then_some(body),
                );
                r.headers_mut().insert(
                    "accept-language",
                    step["l"].as_str().unwrap().parse().unwrap(),
                );
                let resp = tokio::time::timeout(
                    std::time::Duration::from_secs(40),
                    env.app.clone().oneshot(r),
                )
                .await
                .unwrap_or_else(|_| panic!("scenario {name} timed out"))
                .unwrap();
                let st = resp.status().as_u16();
                let bytes = to_bytes(resp.into_body(), 9_999_999).await.unwrap();
                let parsed = serde_json::from_slice::<Value>(&bytes)
                    .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
                res.push(json!([st, parsed]));
            }
            srv.abort();

            let mut actual = oracle_norm(&json!({
                "res": res,
                "calls": *calls.lock().unwrap(),
                "db": oracle_dump(&env),
            }));
            let mut expected = oracle_norm(&exp_val);
            for obj in [&mut actual, &mut expected] {
                if let Some(arr) = obj.get("calls").and_then(Value::as_array) {
                    let filtered: Vec<Value> = arr
                        .iter()
                        .filter(|c| c[0].as_str() != Some("GET"))
                        .cloned()
                        .collect();
                    if filtered.is_empty() {
                        obj.as_object_mut().unwrap().remove("calls");
                    } else {
                        obj["calls"] = Value::Array(filtered);
                    }
                }
            }

            let mut diffs = Vec::new();
            oracle_diff(&expected, &actual, "", &mut diffs);
            if diffs.is_empty() {
                return (0u8, String::new());
            }
            let unaccepted: Vec<_> = diffs
                .into_iter()
                .filter(|(path, _, _)| {
                    !ACCEPTED_ORACLE_DIFFS
                        .iter()
                        .any(|(sn, fp, _)| *sn == name && *fp == path)
                })
                .collect();
            if unaccepted.is_empty() {
                return (1u8, String::new());
            }
            let summary = unaccepted
                .iter()
                .take(4)
                .map(|(p, py, rs)| format!("  {p}: PY={py} | RS={rs}"))
                .collect::<Vec<_>>()
                .join("\n");
            (2u8, format!("## {name} ({} diffs)\n{summary}", unaccepted.len()))
            }));
        }

        let mut equal_count = 0usize;
        let mut accepted_count = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for h in handles {
            let (kind, msg) = h.await.unwrap();
            match kind {
                0 => equal_count += 1,
                1 => accepted_count += 1,
                _ => failures.push(msg),
            }
        }
        eprintln!(
            "oracle_72_scenarios_match_3x: equal={equal_count} accepted={accepted_count} failing={}",
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "3.x oracle mismatch in {} of 72 scenarios (equal={equal_count}, accepted={accepted_count}):\n{}",
            failures.len(),
            failures.join("\n")
        );
    };

    tokio::time::timeout(std::time::Duration::from_secs(300), run)
        .await
        .expect("oracle_72_scenarios_match_3x exceeded 300s timeout");
}

// ---------------------------------------------------------------------------
// Concurrency, lock-order, WAL scrub, and deploy edge-case live tests
// ---------------------------------------------------------------------------

async fn assert_path_serializes_with_retry(pid: i64, mode: &str) {
    use std::sync::atomic::Ordering;
    let env = setup_server();
    let in_post = Arc::new(tokio::sync::Notify::new());
    let release_post = Arc::new(tokio::sync::Notify::new());
    let (url, max_in_flight, events) =
        overlap_fake_worker(in_post.clone(), release_post.clone(), Method::POST).await;
    let key = runtime_secret("wk", pid as u32);
    let cid_name = format!("box-{pid}");
    let id = insert_worker(
        &env.store,
        &cid_name,
        &cid_name,
        &url,
        "online",
        Some(&key),
        "[]",
    );
    let state_json = if mode == "cap_release" {
        json!({"capped_at": "2026-01-01", "cap_reason": "cap"}).to_string()
    } else {
        "{}".to_owned()
    };
    let def = env
        .store
        .fernet()
        .encrypt_value(&json!({"name":format!("P{pid}"),"cap_gb":1.0,"kind":"http","host":"new.example.org","port":8080,"password":runtime_pw()}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?",
            rusqlite::params![
                format!(
                    r#"{{"os":"Linux","docker_available":true,"proxied_listed":true,"proxied":[{{"slug":"honeygain","proxy_id":{pid},"held":false,"status":"running"}}],"features":{ALL_WORKER_FEATURES}}}"#
                ),
                id
            ],
        )
        .unwrap();
        c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(?,?,?)", rusqlite::params![pid, def, state_json]).unwrap();
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone,stopped_by_cap,rename_pending,removing_since,acknowledged) VALUES(?,?,'honeygain',0,?,?,NULL,?)",
            rusqlite::params![pid, id, i32::from(mode == "cap_release"), i32::from(mode == "rename"), r#"["account_risk","reduced_isolation"]"#],
        ).unwrap();
    });
    let mut h = honey();
    h["image"] = json!("honeygain/honeygain");
    record(&env, id, "honeygain", h);

    let (path, body) = match mode {
        "rename" => (
            format!("/api/deploy/honeygain/device-names/copies?worker_id={id}"),
            Some(json!({"expected_containers": {format!("p{pid}"): CID}})),
        ),
        "page_start" => (
            format!("/api/proxies/{pid}/copies/{id}/honeygain/start"),
            Some(json!({})),
        ),
        "page_stop" => (
            format!("/api/proxies/{pid}/copies/{id}/honeygain/stop"),
            Some(json!({})),
        ),
        _ => (format!("/api/proxies/{pid}/reset-usage"), Some(json!({}))),
    };
    let app_clone = env.app.clone();
    let ck = env.owner_cookie.clone();
    let op = tokio::spawn(async move {
        app_clone
            .oneshot(req(Method::POST, &path, &ck, body))
            .await
            .unwrap()
            .status()
    });
    in_post.notified().await;

    // While the POST is held at the fake worker, mark removing_since and trigger heartbeat retry.
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET removing_since=datetime('now') WHERE proxy_id=?",
            [pid],
        )
        .unwrap();
    });
    send_heartbeat(&env, &cid_name, &cid_name, &url, &key).await;
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    release_post.notify_waiters();
    let _ = op.await.unwrap();

    // Wait for retry DELETE to finish removing the row.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while count(
        &env,
        &format!("SELECT count(*) FROM proxied_copies WHERE proxy_id={pid}"),
    ) > 0
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let ev = events.lock().unwrap().clone();
    assert_eq!(
        max_in_flight.load(Ordering::SeqCst),
        1,
        "mode={mode}: worker calls overlapped without copy_lock: {ev:?}"
    );
    assert!(
        ev.iter().any(|e| e.starts_with("POST /api/proxied/")),
        "mode={mode}: missing POST: {ev:?}"
    );
    assert!(
        ev.iter().any(|e| e.starts_with("DELETE /api/proxied/")),
        "mode={mode}: missing retry DELETE: {ev:?}"
    );
}

#[tokio::test]
async fn rename_serializes_with_heartbeat_retry() {
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        assert_path_serializes_with_retry(202, "rename"),
    )
    .await
    .expect("rename_serializes_with_heartbeat_retry timed out");
}

#[tokio::test]
async fn page_start_stop_serialize_with_heartbeat_retry() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        assert_path_serializes_with_retry(203, "page_start").await;
        assert_path_serializes_with_retry(213, "page_stop").await;
    })
    .await
    .expect("page_start_stop_serialize_with_heartbeat_retry timed out");
}

#[tokio::test]
async fn cap_release_serializes_with_heartbeat_retry() {
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        assert_path_serializes_with_retry(204, "cap_release"),
    )
    .await
    .expect("cap_release_serializes_with_heartbeat_retry timed out");
}

#[tokio::test]
async fn service_remove_serializes_with_page_stop() {
    use std::sync::atomic::Ordering;
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let env = setup_server();
        let in_del = Arc::new(tokio::sync::Notify::new());
        let release_del = Arc::new(tokio::sync::Notify::new());
        let (url, max_in_flight, events) =
            overlap_fake_worker(in_del.clone(), release_del.clone(), Method::DELETE).await;
        let pid = 214i64;
        let key = runtime_secret("wk", pid as u32);
        let id = insert_worker(&env.store, "box-214", "Box214", &url, "online", Some(&key), "[]");
        let def = env
            .store
            .fernet()
            .encrypt_value(&json!({"name":"P214","cap_gb":1.0,"kind":"http","host":"new.example.org","port":8080,"password":runtime_pw()}).to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(?,?,?)", rusqlite::params![pid, def, "{}"]).unwrap();
            c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(?,?,'honeygain',1)", rusqlite::params![pid, id]).unwrap();
        });
        let mut h = honey();
        h["image"] = json!("honeygain/honeygain");
        h["route"] = json!({"proxy_id": pid, "acknowledged": ["account_risk"]});
        record(&env, id, "honeygain", h);

        let a1 = env.app.clone();
        let ck1 = env.owner_cookie.clone();
        let rem = tokio::spawn(async move {
            a1.oneshot(req(
                Method::DELETE,
                &format!("/api/services/honeygain?worker_id={id}"),
                &ck1,
                None,
            ))
            .await
            .unwrap()
            .status()
        });
        in_del.notified().await;

        let a2 = env.app.clone();
        let ck2 = env.owner_cookie.clone();
        let stop = tokio::spawn(async move {
            a2.oneshot(req(
                Method::POST,
                &format!("/api/proxies/{pid}/copies/{id}/honeygain/stop"),
                &ck2,
                Some(json!({})),
            ))
            .await
            .unwrap()
            .status()
        });
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        release_del.notify_waiters();
        assert_eq!(rem.await.unwrap(), StatusCode::OK);
        let _ = stop.await.unwrap();
        let ev = events.lock().unwrap().clone();
        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "service remove overlapped with page stop without copy_lock: {ev:?}"
        );
    })
    .await
    .expect("service_remove_serializes_with_page_stop timed out");
}

#[tokio::test]
async fn start_reads_proxy_again_under_copy_lock() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup_server();
        let log: Log = Default::default();
        let l = log.clone();
        let in_deploy = Arc::new(tokio::sync::Notify::new());
        let release_deploy = Arc::new(tokio::sync::Notify::new());
        let in_deploy_cb = in_deploy.clone();
        let release_deploy_cb = release_deploy.clone();
        let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
            let l = l.clone();
            let in_deploy_cb = in_deploy_cb.clone();
            let release_deploy_cb = release_deploy_cb.clone();
            async move {
                let p = uri.path().to_owned();
                let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                l.lock().unwrap().push((m.to_string(), p.clone(), body));
                if m == Method::GET {
                    return Json(json!({"expected_container": "none"})).into_response();
                }
                if p.starts_with("/api/containers/") && !p.contains("deploy") {
                    return (StatusCode::NOT_FOUND, Json(json!({"detail": "nf"}))).into_response();
                }
                if p.contains("/deploy") {
                    in_deploy_cb.notify_one();
                    release_deploy_cb.notified().await;
                }
                Json(json!({"status": "ok", "container_id": CID})).into_response()
            }
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(&env.store, "box-205", "Box205", &url, "online", Some(&runtime_secret("wk", 205)), "[]");
        let def = env
            .store
            .fernet()
            .encrypt_value(&json!({"name":"P205","cap_gb":1.0,"kind":"http","host":"old.example.org","port":8080,"password":runtime_pw()}).to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(205,?,'{}')", [def]).unwrap();
            c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(205,?,'honeygain',1)", [id]).unwrap();
        });
        let mut s = honey();
        s["image"] = json!("honeygain/honeygain");
        s["route"] = json!({"proxy_id": 205, "acknowledged": ["account_risk"]});
        record(&env, id, "honeygain", s);

        let a1 = env.app.clone();
        let ck1 = env.owner_cookie.clone();
        let d = tokio::spawn(async move {
            a1.oneshot(req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &ck1,
                Some(json!({"env": {}, "route": 205, "route_acknowledged": ["account_risk", "reduced_isolation"]})),
            ))
            .await
            .unwrap()
            .status()
        });
        in_deploy.notified().await;
        let a2 = env.app.clone();
        let ck2 = env.owner_cookie.clone();
        let st = tokio::spawn(async move {
            a2.oneshot(req(Method::POST, &format!("/api/services/honeygain/start?worker_id={id}"), &ck2, None))
                .await
                .unwrap()
                .status()
        });
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let (ec, _) = call(
            &env,
            Method::PATCH,
            "/api/proxies/205",
            json!({"name":"P205","kind":"http","host":"new.example.org","port":8080,"password":runtime_pw(),"cap_gb":1.0}),
        )
        .await;
        assert_eq!(ec, StatusCode::OK);
        release_deploy.notify_one();
        assert_eq!(d.await.unwrap(), StatusCode::OK);
        assert_eq!(st.await.unwrap(), StatusCode::OK);
        let hosts: Vec<Value> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.1.contains("start-checked"))
            .map(|r| r.2["proxy"]["host"].clone())
            .collect();
        assert_eq!(hosts, vec![json!("new.example.org")], "start sent stale proxy host after proxy edit");
    })
    .await
    .expect("r3 timed out");
}

#[tokio::test]
async fn routed_deploy_takes_deploy_lock_before_copy_lock() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup_server();
        let app = Router::new().fallback(|m: Method, uri: axum::http::Uri| async move {
            let p = uri.path().to_owned();
            if m == Method::GET {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            if p.starts_with("/api/containers/") && !p.contains("deploy") {
                return (StatusCode::NOT_FOUND, Json(json!({"detail": "nf"}))).into_response();
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(&env.store, "box-206", "Box206", &url, "online", Some(&runtime_secret("wk", 206)), "[]");
        let def = env
            .store
            .fernet()
            .encrypt_value(&json!({"name":"P206","cap_gb":1.0,"kind":"http","host":"new.example.org","port":8080,"password":runtime_pw()}).to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(206,?,'{}')", [def]).unwrap();
            c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(206,?,'honeygain',1)", [id]).unwrap();
        });
        let mut s = honey();
        s["image"] = json!("honeygain/honeygain");
        s["route"] = json!({"proxy_id": 206, "acknowledged": ["account_risk"]});
        record(&env, id, "honeygain", s);

        let held = cashpilot_server::deployment_forget::acquire_deploy_lock_waiting("honeygain", Some(id)).await.unwrap();
        let a1 = env.app.clone();
        let ck1 = env.owner_cookie.clone();
        let d = tokio::spawn(async move {
            a1.oneshot(req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &ck1,
                Some(json!({"env": {}, "route": 206, "route_acknowledged": ["account_risk", "reduced_isolation"]})),
            ))
            .await
            .unwrap()
            .status()
        });
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let a2 = env.app.clone();
        let ck2 = env.owner_cookie.clone();
        let st = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            a2.oneshot(req(Method::POST, &format!("/api/services/honeygain/start?worker_id={id}"), &ck2, None)),
        )
        .await;
        drop(held);
        assert!(st.is_ok(), "routed deploy held copy_lock while waiting for deploy_lock");
        assert_eq!(d.await.unwrap(), StatusCode::OK);
    })
    .await
    .expect("r4 timed out");
}

#[tokio::test]
async fn old_cipher_purged_from_wal_after_migrate() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let env = setup_server();
        let app = Router::new().fallback(|m: Method, uri: axum::http::Uri| async move {
            if m == Method::GET && uri.path().contains("deploy") {
                return Json(json!({"expected_container": CID})).into_response();
            }
            Json(json!({"status": "ok", "container_id": CID, "wallet": {"created": false, "address": "addr:wal"}})).into_response()
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(&env.store, "box-wal", "BoxWal", &url, "online", Some(&runtime_secret("wk", 207)), "[]");
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
        });
        let phrase = format!("{} about", ["abandon"; 11].join(" "));
        record(
            &env,
            id,
            "sia-hostd",
            json!({"image": "ghcr.io/siafoundation/hostd", "env": {"HOSTD_API_PASSWORD": format!("{}-wal", "pass"), "SIA_STORAGE_DIR": "/mnt/sia", "HOSTD_WALLET_SEED": phrase}}),
        );
        let old: String = env.store.with_connection(|c| {
            c.query_row("SELECT spec_encrypted FROM deployment_specs WHERE slug='sia-hostd'", [], |r| r.get(0)).unwrap()
        });
        let (st, body) = call(
            &env,
            Method::POST,
            &format!("/api/deploy/sia-hostd?worker_id={id}"),
            json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let needle = &old.as_bytes()[40..100];
        let mut hits = Vec::new();
        let mut scanned_db = false;
        for f in std::fs::read_dir(env._dir.path()).unwrap() {
            let f = f.unwrap();
            let name = f.file_name();
            if name == ".migrate.lock" {
                continue;
            }
            if f.path().is_file() {
                if name == cashpilot_store_server::SERVER_DB_FILENAME {
                    scanned_db = true;
                }
                if std::fs::read(f.path())
                    .unwrap()
                    .windows(needle.len())
                    .any(|w| w == needle)
                {
                    hits.push(name.into_string().unwrap());
                }
            }
        }
        assert!(
            scanned_db,
            "expected main database file to be scanned in data dir"
        );
        assert!(
            hits.is_empty(),
            "old encrypted phrase token remained in DB/WAL files: {hits:?}"
        );
    })
    .await
    .expect("r7 timed out");
}

const WALLET_PHRASE: &str =
    "legal winner thank year wave sausage worth useful legal winner thank yellow";

/// Every text in the database, decrypted where it is encrypted.
fn stored_text(env: &TestEnv) -> String {
    env.store.with_connection(|c| {
        let mut out = String::new();
        let tables: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for table in tables {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for i in 0..columns {
                    let Ok(text) = row.get::<_, String>(i) else {
                        continue;
                    };
                    if let Ok(plain) = env.store.fernet().decrypt_value(&text) {
                        out.push_str(&plain);
                        out.push('\n');
                    }
                    out.push_str(&text);
                    out.push('\n');
                }
            }
        }
        out
    })
}

/// A worker that keeps wallets in their file and answers as `reply` says.
async fn wallet_box(env: &TestEnv, reply: FakeWorkerState) -> (Arc<Mutex<FakeWorkerState>>, i64) {
    let state = Arc::new(Mutex::new(reply));
    let url = spawn_fake_worker(state.clone()).await;
    let key = runtime_secret("wk", 311);
    let id = insert_worker(
        &env.store,
        "wallet-box",
        "Box",
        &url,
        "online",
        Some(&key),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?",
            rusqlite::params![
                format!(
                    r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#
                ),
                id
            ],
        )
        .unwrap();
    });
    (state, id)
}

/// What a program prints is its log, so this test starts itself again to read it.
#[tokio::test]
async fn no_log_line_of_the_server_holds_the_wallet_phrase() {
    const INSIDE: &str = "CASHPILOT_TEST_WALLET_LOG";
    let vars = json!({"HOSTD_API_PASSWORD": runtime_pw(), "SIA_STORAGE_DIR": "/mnt/sia"});
    if std::env::var_os(INSIDE).is_some() {
        let mut posted = vars.clone();
        posted["HOSTD_WALLET_SEED"] = json!(WALLET_PHRASE);
        let made = json!({
            "status": "deployed",
            "container_id": CID,
            "wallet": {"created": true, "address": "ab".repeat(38), "phrase": WALLET_PHRASE},
        });
        for (body, answer) in [
            (json!({"env": posted}), None),
            (
                json!({"env": vars, "wallet_seed": {"mode": "generate"}}),
                Some(made),
            ),
        ] {
            let env = setup_server();
            let new_wallet = answer.is_some();
            let (_state, id) = wallet_box(
                &env,
                FakeWorkerState {
                    deploy_response: answer,
                    ..Default::default()
                },
            )
            .await;
            let path = format!("/api/deploy/sia-hostd?worker_id={id}");
            let (code, reply) = call(&env, Method::POST, &path, body).await;
            assert_eq!(code, StatusCode::OK);
            // The owner sees a new phrase once, in the answer, and no record keeps it.
            assert_eq!(reply.to_string().contains(WALLET_PHRASE), new_wallet);
            assert!(!stored_text(&env).contains("legal winner"));
        }
        eprintln!("both wallets were deployed");
        return;
    }
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "deploy_parity::no_log_line_of_the_server_holds_the_wallet_phrase",
            "--nocapture",
        ])
        .env(INSIDE, "1")
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "{log}");
    assert!(log.contains("both wallets were deployed"), "{log}");
    assert!(!log.contains("legal winner"));
}

#[tokio::test]
async fn a_deploy_command_keeps_no_wallet_phrase_in_its_record() {
    let env = setup_server();
    let (state, id) = wallet_box(&env, FakeWorkerState::default()).await;
    let password = runtime_pw();
    let (code, reply) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "sia-hostd", "spec": {
            "image": "ghcr.io/siafoundation/hostd",
            "env": {"HOSTD_API_PASSWORD": password, "HOSTD_WALLET_SEED": WALLET_PHRASE},
            "wallet_seed": {"mode": "import", "phrase": WALLET_PHRASE},
        }}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{reply}");
    let sent = state.lock().unwrap().last_body.clone().unwrap();
    assert!(sent["wallet_seed"]["phrase"] == WALLET_PHRASE);

    let enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug='sia-hostd' AND worker_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let saved: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&enc).unwrap()).unwrap();
    assert!(saved["env"] == json!({"HOSTD_API_PASSWORD": password}));
    assert_eq!(saved.get("wallet_seed"), None);
    let stored = stored_text(&env);
    assert!(stored.contains(&password), "the records were read");
    assert!(!stored.contains("legal winner"));
}

#[tokio::test]
async fn a_remove_keeps_the_only_copy_of_a_desktops_phrase() {
    for (by_command, worker_goes) in [(true, false), (true, true), (false, true)] {
        let env = setup_server();
        let queries: Arc<Mutex<Vec<String>>> = Default::default();
        let (seen, store) = (queries.clone(), env.store.clone());
        let id_cell: Arc<Mutex<i64>> = Default::default();
        let id_seen = id_cell.clone();
        let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
            let (seen, store, id) = (seen.clone(), store.clone(), *id_seen.lock().unwrap());
            async move {
                if m == Method::DELETE {
                    seen.lock()
                        .unwrap()
                        .push(uri.query().unwrap_or("").to_owned());
                    if worker_goes {
                        // The owner deletes the worker while its Remove is on the way.
                        assert!(store.delete_worker_tx(id).unwrap());
                    }
                }
                Json(json!({"status": "removed"}))
            }
        });
        let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let id = insert_worker(
            &env.store,
            "desktop",
            "Desk",
            &url,
            "online",
            Some(&runtime_secret("wk", 312)),
            "[]",
        );
        *id_cell.lock().unwrap() = id;

        // The record of now has no phrase. Only the one before it does.
        record(
            &env,
            id,
            "sia-hostd",
            json!({"image": "ghcr.io/siafoundation/hostd", "env": {"SIA_STORAGE_DIR": "/mnt/sia"}}),
        );
        let before = json!({"env": {"HOSTD_WALLET_SEED": WALLET_PHRASE}}).to_string();
        let before = env.store.fernet().encrypt_value(&before).unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE deployment_specs SET prior_spec_encrypted=?", [before])
                .unwrap();
            c.execute(
                r#"UPDATE workers SET system_info='{"device_type":"desktop","docker_available":true}'"#,
                [],
            )
            .unwrap();
        });

        let (code, reply) = if by_command {
            call(
                &env,
                Method::POST,
                &format!("/api/workers/{id}/command"),
                json!({"command": "remove", "slug": "sia-hostd", "spec": {"delete_volumes": true}}),
            )
            .await
        } else {
            call(
                &env,
                Method::DELETE,
                &format!("/api/services/sia-hostd?worker_id={id}"),
                Value::Null,
            )
            .await
        };
        let case = format!("command {by_command}, worker deleted {worker_goes}");
        assert_eq!(code, StatusCode::OK, "{case}: {reply}");
        // A command never asks the worker to delete the data.
        assert_eq!(*queries.lock().unwrap(), [""], "{case}");
        assert_eq!(
            count(&env, "SELECT count(*) FROM workers"),
            i64::from(!worker_goes),
            "{case}"
        );
        assert_eq!(
            count(&env, "SELECT count(*) FROM deployment_specs"),
            0,
            "{case}"
        );
        assert!(stored_text(&env).contains(WALLET_PHRASE), "{case}");
    }
}

#[tokio::test]
async fn a_mount_that_the_worker_refuses_is_in_the_audit_log() {
    let env = setup_server();
    let refusal = json!({"detail": {
        "error": "critical_volume_mount",
        "message": "kept for its owner",
    }});
    let (_state, id) = wallet_box(
        &env,
        FakeWorkerState {
            fail_status: Some((StatusCode::FORBIDDEN, refusal)),
            ..Default::default()
        },
    )
    .await;
    let spec =
        json!({"image": "honeygain/honeygain", "volumes": {"proxybase-data": {"bind": "/w"}}});
    let (code, reply) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": spec}),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["detail"]["error"], "critical_volume_mount");
    let row: (String, String, String, i64) = env.store.with_connection(|c| {
        c.query_row(
            "SELECT action,target,outcome,worker_id FROM audit_events ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    });
    let expected = ("deploy", "honeygain", "refused: critical_volume_mount", id);
    assert_eq!(
        (row.0.as_str(), row.1.as_str(), row.2.as_str(), row.3),
        expected
    );
    assert_eq!(count(&env, "SELECT count(*) FROM deployments"), 0);
}

#[tokio::test]
async fn restart_falls_back_to_routed_copy_when_direct_container_missing() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let env = setup_server();
        let log: Log = Default::default();
        let l = log.clone();
        let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
            let l = l.clone();
            async move {
                let p = uri.path().to_owned();
                let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                l.lock().unwrap().push((m.to_string(), p.clone(), body));
                if p.starts_with("/api/containers/") {
                    return (StatusCode::NOT_FOUND, Json(json!({"detail": "nf"}))).into_response();
                }
                if p.ends_with("/restart") {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({"detail": {"error": "proxied_copy_stopped"}})),
                    )
                        .into_response();
                }
                Json(json!({"status": "started"})).into_response()
            }
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(&env.store, "box-209", "Box209", &url, "online", Some(&runtime_secret("wk", 209)), "[]");
        let def = env
            .store
            .fernet()
            .encrypt_value(&json!({"name":"P209","cap_gb":1.0,"kind":"http","host":"fb.example.org","port":8080,"password":runtime_pw()}).to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(209,?,'{}')", [def]).unwrap();
            c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(209,?,'honeygain',1)", [id]).unwrap();
        });
        record(&env, id, "honeygain", json!({"image": "x", "env": {}, "route": {"proxy_id": 209}}));
        let (st, body) = call(&env, Method::POST, &format!("/api/services/honeygain/restart?worker_id={id}"), json!({})).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let sc = log.lock().unwrap().iter().find(|r| r.1.ends_with("/start-checked")).cloned();
        assert_eq!(sc.as_ref().map(|r| &r.2["proxy"]["host"]), Some(&json!("fb.example.org")), "restartfb: fallback start-checked missing");
    })
    .await
    .expect("restart_falls_back_to_routed_copy_when_direct_container_missing timed out");
}

#[tokio::test]
async fn deploy_keeps_fence_gated_bridge_and_loopback_ports() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let env = setup_server();
        let log: Log = Default::default();
        let l = log.clone();
        let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri, b: Bytes| {
            let l = l.clone();
            async move {
                let body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                l.lock().unwrap().push((m.to_string(), uri.path().to_owned(), body));
                if m == Method::GET && uri.path().contains("deploy") {
                    return Json(json!({"expected_container": CID})).into_response();
                }
                Json(json!({"status": "ok", "container_id": CID})).into_response()
            }
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(&env.store, "box-210", "Box210", &url, "online", Some(&runtime_secret("wk", 210)), "[]");
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
        });
        record(&env, id, "mysterium", json!({"image": "mysteriumnetwork/myst", "env": {"UDP_PORTS": "23000:23002", "UI_ADDRESS": "127.0.0.1"}, "network_mode": "host"}));
        let (st, body) = call(
            &env,
            Method::POST,
            &format!("/api/deploy/mysterium?worker_id={id}"),
            json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let sent = posted(&log);
        assert_ne!(sent["network_mode"], json!("host"), "fence: host network sent for mysterium");
        assert_eq!(sent["ports"]["4449/tcp"], json!(["127.0.0.1", 4449]), "fenceports: missing 4449/tcp");
        assert_eq!(sent["ports"]["23000/udp"], json!(23000), "fenceports: missing 23000/udp");
        assert_eq!(sent["ports"]["23002/udp"], json!(23002), "fenceports: missing 23002/udp");
    })
    .await
    .expect("deploy_keeps_fence_gated_bridge_and_loopback_ports timed out");
}

#[tokio::test]
async fn copy_add_handles_proxy_removed_before_lock() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let env = setup_server();
        let in_del = Arc::new(tokio::sync::Notify::new());
        let release_del = Arc::new(tokio::sync::Notify::new());
        let in_del_cb = in_del.clone();
        let release_del_cb = release_del.clone();
        let app = Router::new().fallback(move |m: Method| {
            let in_del_cb = in_del_cb.clone();
            let release_del_cb = release_del_cb.clone();
            async move {
                if m == Method::DELETE {
                    in_del_cb.notify_one();
                    release_del_cb.notified().await;
                }
                Json(json!({"status": "removed", "containers": ["earner"]})).into_response()
            }
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let id = insert_worker(
            &env.store,
            "box-211",
            "Box211",
            &url,
            "online",
            Some(&runtime_secret("wk", 211)),
            "[]",
        );
        record(&env, id, "honeygain", json!({"image": "x", "env": {}}));
        let a1 = env.app.clone();
        let ck1 = env.owner_cookie.clone();
        let rem = tokio::spawn(async move {
            a1.oneshot(req(
                Method::DELETE,
                &format!("/api/services/honeygain?worker_id={id}"),
                &ck1,
                None,
            ))
            .await
            .unwrap()
            .status()
        });
        in_del.notified().await;
        env.store
            .with_connection(|c| c.execute("DELETE FROM workers WHERE id=?", [id]).unwrap());
        release_del.notify_one();
        assert_eq!(
            rem.await.unwrap(),
            StatusCode::OK,
            "vanish: remove failed when worker row vanished"
        );
        assert_eq!(
            count(
                &env,
                "SELECT count(*) FROM deployment_specs WHERE slug='honeygain'"
            ),
            0
        );
    })
    .await
    .expect("copy_add_handles_proxy_removed_before_lock timed out");
}

#[tokio::test]
async fn confirm_one_of_two_retained_phrases() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let phrase1 = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let phrase2 = "zoo zoo";
    let enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"phrases": [phrase1, phrase2]}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES ('sia-hostd', ?, ?)",
            rusqlite::params![id, enc],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({
            "env": {"HOSTD_API_PASSWORD": runtime_pw()},
            "wallet_seed": {"mode": "import", "phrase": phrase1}
        }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(log.lock().unwrap().is_empty(), "must not call worker");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("kept a saved seed phrase"),
        "expected remaining saved-phrase notice, got: {detail}"
    );
    let stored_enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT phrases_encrypted FROM retained_wallet_phrases WHERE slug='sia-hostd' AND worker_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let stored: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&stored_enc).unwrap()).unwrap();
    assert_eq!(stored["phrases"], json!([phrase2]));
}

#[tokio::test]
async fn confirm_one_of_three_retained_phrases_keeps_remaining_two() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let phrase1 = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let phrase2 = "zoo zoo";
    let phrase3 = "legal winner thank year wave sausage worth useful legal winner thank yellow";
    let enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"phrases": [phrase1, phrase2, phrase3]}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES ('sia-hostd', ?, ?)",
            rusqlite::params![id, enc],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({
            "env": {"HOSTD_API_PASSWORD": runtime_pw()},
            "wallet_seed": {"mode": "import", "phrase": phrase1}
        }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(log.lock().unwrap().is_empty(), "must not call worker");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("kept a saved seed phrase"),
        "expected remaining saved-phrase notice, got: {detail}"
    );
    let stored_enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT phrases_encrypted FROM retained_wallet_phrases WHERE slug='sia-hostd' AND worker_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let stored: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&stored_enc).unwrap()).unwrap();
    assert_eq!(stored["phrases"], json!([phrase2, phrase3]));
}

fn made_up_legacy_sia_phrase() -> String {
    // Valid 29-word made-up legacy Sia phrase for entropy bytes 1..=32.
    // Built deterministically from the first 32 positive integers; matches app/wallet_seed.py.
    let words: Vec<&str> = include_str!("../../src/action_routes/sia_legacy_english.txt")
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(words.len(), 1626);
    // Compute the 29 word indices for bytes(range(1, 33)) plus its 6-byte Blake2b-256 checksum (44 1e dc 56 ce bc).
    let mut ent = [0u8; 32];
    for (i, b) in ent.iter_mut().enumerate() {
        *b = (i + 1) as u8;
    }
    let mut d = [0u8; 38];
    d[..32].copy_from_slice(&ent);
    // Standard RFC 7693 Blake2b-256 on 32 bytes:
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    const SIGMA: [[usize; 16]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    ];
    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ 32;
    let mut block = [0u8; 128];
    block[..32].copy_from_slice(&ent);
    let mut m = [0u64; 16];
    for (i, word) in m.iter_mut().enumerate() {
        *word = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(&h);
    v[8..].copy_from_slice(&IV);
    v[12] ^= 32;
    v[14] = !v[14];
    for r in 0..12 {
        let s = &SIGMA[r % 10];
        for (a, b, c, e, x, y) in [
            (0, 4, 8, 12, m[s[0]], m[s[1]]),
            (1, 5, 9, 13, m[s[2]], m[s[3]]),
            (2, 6, 10, 14, m[s[4]], m[s[5]]),
            (3, 7, 11, 15, m[s[6]], m[s[7]]),
            (0, 5, 10, 15, m[s[8]], m[s[9]]),
            (1, 6, 11, 12, m[s[10]], m[s[11]]),
            (2, 7, 8, 13, m[s[12]], m[s[13]]),
            (3, 4, 9, 14, m[s[14]], m[s[15]]),
        ] {
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
            v[e] = (v[e] ^ v[a]).rotate_right(32);
            v[c] = v[c].wrapping_add(v[e]);
            v[b] = (v[b] ^ v[c]).rotate_right(24);
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
            v[e] = (v[e] ^ v[a]).rotate_right(16);
            v[c] = v[c].wrapping_add(v[e]);
            v[b] = (v[b] ^ v[c]).rotate_right(63);
        }
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
    let mut digest = [0u8; 32];
    for (i, w) in h[..4].iter().enumerate() {
        digest[i * 8..(i + 1) * 8].copy_from_slice(&w.to_le_bytes());
    }
    d[32..].copy_from_slice(&digest[..6]);
    let mut n = num_bigint::BigUint::ZERO;
    let b256 = num_bigint::BigUint::from(256u32);
    let base = num_bigint::BigUint::from(1626u32);
    let one = num_bigint::BigUint::from(1u32);
    for &b in d.iter().rev() {
        n = n * &b256 + num_bigint::BigUint::from(u32::from(b) + 1);
    }
    let mut out = Vec::new();
    while n > num_bigint::BigUint::ZERO {
        let shifted = &n - &one;
        let q = &shifted / &base;
        let r = &shifted % &base;
        let idx = r
            .to_bytes_le()
            .iter()
            .enumerate()
            .fold(0usize, |acc, (i, &b)| acc | ((b as usize) << (8 * i)));
        out.push(words[idx]);
        n = q;
    }
    out.join(" ")
}

#[tokio::test]
async fn desktop_blocks_legacy_sia_phrase_in_cmd_and_deploy() {
    let phrase = made_up_legacy_sia_phrase();
    assert_eq!(phrase.split_whitespace().count(), 29);

    // 1. Worker command
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i", "env": {"N": phrase}}}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "worker command: {body}");
    assert!(
        log.lock().unwrap().iter().all(|r| r.0 == "GET"),
        "worker command must not POST to worker: {:?}",
        *log.lock().unwrap()
    );

    // 2. Normal deploy
    let (code2, body2) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({"env": {"HONEYGAIN_EMAIL": "owner@example.org", "HONEYGAIN_PASSWORD": runtime_pw(), "HONEYGAIN_DEVICE_NAME": phrase}}),
    )
    .await;
    assert_eq!(code2, StatusCode::CONFLICT, "normal deploy: {body2}");
    assert!(
        log.lock().unwrap().iter().all(|r| r.0 == "GET"),
        "normal deploy must not POST to worker: {:?}",
        *log.lock().unwrap()
    );
}

#[tokio::test]
async fn desktop_blocks_saved_phrases_from_config_envvars_and_nested() {
    let phrase = "maple river quartz velvet lantern compass";
    let half_a = "maple river quartz ";
    let half_b = "velvet lantern compass";

    for source in [
        "config",
        "env_vars_encrypted",
        "deployments_spec_only",
        "deployment_specs_only",
        "prior_spec_encrypted",
        "retained_wallet_phrases",
        "list_in_spec",
    ] {
        let (env, log, id) = boxed(
            true,
            0,
            json!({"device_type": "desktop", "docker_available": true}),
            json!([]),
        )
        .await;
        match source {
            "config" => {
                let enc = env.store.fernet().encrypt_value(phrase).unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO config(key, value) VALUES('sia-hostd_hostd_wallet_seed', ?)",
                        [enc],
                    )
                    .unwrap();
                });
            }
            "env_vars_encrypted" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(&json!({"HOSTD_WALLET_SEED": phrase}).to_string())
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployments(slug, container_id, env_vars_encrypted, spec_encrypted) VALUES('sia-hostd', 'x', ?, '')",
                        [enc],
                    )
                    .unwrap();
                });
            }
            "deployments_spec_only" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(
                        &json!({"image": "i", "env": {}, "wallet_seed": {"mode": "import", "phrase": phrase}})
                            .to_string(),
                    )
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployments(slug, container_id, env_vars_encrypted, spec_encrypted) VALUES('sia-hostd', 'x', '', ?)",
                        [enc],
                    )
                    .unwrap();
                });
            }
            "deployment_specs_only" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(
                        &json!({"image": "i", "env": {}, "wallet_seed": {"mode": "import", "phrase": phrase}})
                            .to_string(),
                    )
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted) VALUES('sia-hostd', ?, ?)",
                        rusqlite::params![id, enc],
                    )
                    .unwrap();
                });
            }
            "prior_spec_encrypted" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(
                        &json!({"image": "i", "env": {"X": {"seed-phrase": {"phrase": phrase}}}})
                            .to_string(),
                    )
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted, prior_spec_encrypted) VALUES('sia-hostd', ?, '', ?)",
                        rusqlite::params![id, enc],
                    )
                    .unwrap();
                });
            }
            "retained_wallet_phrases" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(&json!({"phrases": ["zoo zoo", phrase]}).to_string())
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO retained_wallet_phrases(slug, worker_id, phrases_encrypted) VALUES('sia-hostd', ?, ?)",
                        rusqlite::params![id, enc],
                    )
                    .unwrap();
                });
            }
            "list_in_spec" => {
                let enc = env
                    .store
                    .fernet()
                    .encrypt_value(
                        &json!({"image": "i", "items": [{"deep": {"Mnemonic": phrase}}]})
                            .to_string(),
                    )
                    .unwrap();
                env.store.with_connection(|c| {
                    c.execute(
                        "INSERT INTO deployment_specs(slug, worker_id, spec_encrypted) VALUES('sia-hostd', ?, ?)",
                        rusqlite::params![id, enc],
                    )
                    .unwrap();
                });
            }
            _ => unreachable!(),
        }

        // 1. Worker command with split phrase
        let (code, body) = call(
            &env,
            Method::POST,
            &format!("/api/workers/{id}/command"),
            json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i", "env": {"A": half_a, "B": half_b}}}),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "source={source} cmd: {body}");
        assert!(
            body["detail"].as_str().unwrap_or("").contains("Desktop"),
            "source={source} cmd expected Desktop refusal, got: {body}"
        );
        assert!(
            log.lock().unwrap().iter().all(|r| r.0 == "GET"),
            "source={source} cmd called worker: {:?}",
            *log.lock().unwrap()
        );

        // 2. Normal deploy with saved non-BIP39 phrase in a regular env var
        let (code2, body2) = call(
            &env,
            Method::POST,
            &format!("/api/deploy/honeygain?worker_id={id}"),
            json!({"env": {"HONEYGAIN_EMAIL": "owner@example.org", "HONEYGAIN_PASSWORD": runtime_pw(), "HONEYGAIN_DEVICE_NAME": phrase}}),
        )
        .await;
        assert_eq!(
            code2,
            StatusCode::CONFLICT,
            "source={source} deploy: {body2}"
        );
        assert!(
            body2["detail"].as_str().unwrap_or("").contains("Desktop"),
            "source={source} deploy expected Desktop refusal, got: {body2}"
        );
        assert!(
            log.lock().unwrap().iter().all(|r| r.0 == "GET"),
            "source={source} deploy called worker: {:?}",
            *log.lock().unwrap()
        );
    }
}

#[tokio::test]
async fn desktop_propagates_db_error_on_saved_phrase_lookup() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    env.store.with_connection(|c| {
        c.execute("DROP TABLE retained_wallet_phrases", []).unwrap();
    });

    // 1. Worker command
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i", "env": {"A": "hello"}}}),
    )
    .await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "cmd: {body}");
    assert!(
        log.lock().unwrap().iter().all(|r| r.0 == "GET"),
        "cmd must not POST to worker: {:?}",
        *log.lock().unwrap()
    );

    // 2. Normal deploy (check plain-text 500 body matching 3.x)
    let resp2 = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/deploy/honeygain?worker_id={id}"),
            &env.owner_cookie,
            Some(json!({"env": {"HONEYGAIN_EMAIL": "owner@example.org", "HONEYGAIN_PASSWORD": runtime_pw()}})),
        ))
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let ct = resp2
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.starts_with("text/plain"),
        "expected text/plain 500 content-type, got {ct:?}"
    );
    let raw2 = to_bytes(resp2.into_body(), 65536).await.unwrap();
    assert_eq!(raw2.as_ref(), b"Internal Server Error");
    assert!(
        log.lock().unwrap().iter().all(|r| r.0 == "GET"),
        "deploy must not POST to worker: {:?}",
        *log.lock().unwrap()
    );
}

#[tokio::test]
async fn forget_env_value_failure_returns_500() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"os": "Linux", "docker_available": true, "features": ["wallet_seed_file"]}),
        json!([]),
    )
    .await;
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let old_spec = json!({
        "image": "ghcr.io/siafoundation/hostd",
        "env": {
            "HOSTD_API_PASSWORD": runtime_pw(),
            "SIA_STORAGE_DIR": "/mnt/sia",
            "HOSTD_WALLET_SEED": phrase
        }
    });
    record(&env, id, "sia-hostd", old_spec.clone());
    let enc = env
        .store
        .fernet()
        .encrypt_value(&old_spec.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE deployment_specs SET prior_spec_encrypted = ? WHERE slug = 'sia-hostd' AND worker_id = ?",
            rusqlite::params![enc, id],
        )
        .unwrap();
        c.execute_batch(
            "CREATE TRIGGER fail_forget BEFORE UPDATE OF prior_spec_encrypted ON deployment_specs \
             WHEN NEW.prior_spec_encrypted IS NOT NULL \
             BEGIN SELECT RAISE(ABORT, 'forced forget failure'); END;",
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
}

#[tokio::test]
async fn health_rows_written_per_copy_before_send() {
    let env = setup_server();
    let count_post = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cp = count_post.clone();
    let app = Router::new().fallback(move |m: Method| {
        let cp = cp.clone();
        async move {
            if m == Method::GET {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            let n = cp.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if n == 2 {
                return (StatusCode::CONFLICT, Json(json!({"detail": "no room"}))).into_response();
            }
            Json(json!({"status": "ok", "container_id": CID})).into_response()
        }
    });
    let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", li.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
    let id = insert_worker(
        &env.store,
        "box-m2",
        "BoxM2",
        &url,
        "online",
        Some(&runtime_secret("wk", 220)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat=datetime('now'), system_info=? WHERE id=?",
            rusqlite::params![
                format!(
                    r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#
                ),
                id
            ],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/traffmonetizer?worker_id={id}"),
        json!({"env": {"TRAFFMONETIZER_TOKEN": "tok"}, "instances": 3}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    let instances: Vec<i64> = env.store.with_connection(|c| {
        let mut s = c
            .prepare(
                "SELECT instance FROM health_events WHERE slug='traffmonetizer' ORDER BY instance",
            )
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    });
    assert_eq!(
        instances,
        vec![1, 2],
        "copy 3 was never sent so must not have a health row"
    );
}

#[tokio::test]
async fn prior_spec_kept_when_stale_heartbeat_hides_extra_copy() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"os": "Linux", "docker_available": true, "features": ["instances", "copy_volumes"]}),
        json!([]),
    )
    .await;
    record(
        &env,
        id,
        "traffmonetizer",
        json!({
            "image": "traffmonetizer/cli_v2",
            "env": {"TRAFFMONETIZER_TOKEN": "tok", "TRAFFMONETIZER_DEVICE_NAME": "old-dev"},
            "hostname": "old-host",
            "instances": 3
        }),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/traffmonetizer?worker_id={id}"),
        json!({"env": {}, "instances": 1, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let prior: Option<String> = env.store.with_connection(|c| {
        c.query_row(
            "SELECT prior_spec_encrypted FROM deployment_specs WHERE slug='traffmonetizer' AND worker_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(
        prior.is_some(),
        "prior_spec_encrypted must be kept when copy 2/3 from prior spec was not confirmed deleted"
    );
}

#[tokio::test]
async fn command_divergence_note_on_direct_and_routed_redeploy() {
    let expected_note =
        "command: using the catalog's current command; this service last ran a different one";

    // 1. Direct redeploy
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"os": "Linux", "docker_available": true, "features": []}),
        json!([]),
    )
    .await;
    let mut rec = honey();
    rec["image"] = json!("honeygain/honeygain");
    rec["command"] = json!("-old thing");
    record(&env, id, "honeygain", rec.clone());
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let notes = body["kept_from_previous_deployment"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        notes.iter().any(|n| n.as_str() == Some(expected_note)),
        "direct redeploy missing command note: {body}"
    );

    // 2. Routed redeploy
    let env2 = setup_server();
    let app2 = Router::new().fallback(|m: Method| async move {
        if m == Method::GET {
            return Json(json!({"expected_container": CID})).into_response();
        }
        Json(json!({"status": "ok", "container_id": CID})).into_response()
    });
    let li2 = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url2 = format!("http://{}", li2.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(li2, app2).await.unwrap() });
    let id2 = insert_worker(
        &env2.store,
        "box-m4",
        "BoxM4",
        &url2,
        "online",
        Some(&runtime_secret("wk", 221)),
        "[]",
    );
    let def = env2
        .store
        .fernet()
        .encrypt_value(&json!({"name":"PM4","cap_gb":1.0,"kind":"http","host":"m4.example.org","port":8080,"password":runtime_pw()}).to_string())
        .unwrap();
    env2.store.with_connection(|c| {
        c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id2]).unwrap();
        c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(221,?,'{}')", [def]).unwrap();
        c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(221,?,'honeygain',1)", [id2]).unwrap();
    });
    rec["route"] = json!({"proxy_id": 221, "acknowledged": ["account_risk"]});
    record(&env2, id2, "honeygain", rec);
    let (code2, body2) = call(
        &env2,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id2}"),
        json!({"env": {}, "replace_existing": true, "expected_containers": {"p221": CID}}),
    )
    .await;
    assert_eq!(code2, StatusCode::OK, "{body2}");
    let notes2 = body2["kept_from_previous_deployment"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        notes2.iter().any(|n| n.as_str() == Some(expected_note)),
        "routed redeploy missing command note: {body2}"
    );
}

#[tokio::test]
async fn mounts_note_precedes_volumes_note() {
    let env = setup_server();
    let app = Router::new().fallback(|m: Method, uri: axum::http::Uri| async move {
        if m == Method::GET {
            return Json(json!({"expected_container": CID})).into_response();
        }
        if m == Method::DELETE && uri.path().contains("/instances/2") {
            return Json(json!({"status": "removed", "failed_volumes": ["vol-2"]})).into_response();
        }
        Json(json!({
            "status": "ok",
            "container_id": CID,
            "kept_mounts": [{"target": "/d", "kept": "/a", "requested": "/b"}]
        }))
        .into_response()
    });
    let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", li.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
    let containers = json!([
        {"slug": "traffmonetizer", "container_id": &CID[..12], "instance": 1, "status": "running"},
        {"slug": "traffmonetizer", "container_id": &CID[..12], "instance": 2, "status": "running"}
    ])
    .to_string();
    let id = insert_worker(
        &env.store,
        "box-n3",
        "BoxN3",
        &url,
        "online",
        Some(&runtime_secret("wk", 222)),
        &containers,
    );
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat=datetime('now'), system_info=? WHERE id=?",
            rusqlite::params![
                format!(
                    r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#
                ),
                id
            ],
        )
        .unwrap();
    });
    record(
        &env,
        id,
        "traffmonetizer",
        json!({"image": "traffmonetizer/cli_v2", "env": {"TRAFFMONETIZER_TOKEN": "tok"}, "hostname": "old", "instances": 2}),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/traffmonetizer?worker_id={id}"),
        json!({"env": {}, "instances": 1, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let notes: Vec<&str> = body["kept_from_previous_deployment"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mounts_idx = notes
        .iter()
        .position(|n| n.starts_with("mounts:"))
        .expect("mounts note");
    let vols_idx = notes
        .iter()
        .position(|n| n.starts_with("volumes:"))
        .expect("volumes note");
    assert!(
        mounts_idx < vols_idx,
        "mounts must come before volumes: {notes:?}"
    );
}

#[tokio::test]
async fn saving_same_spec_keeps_older_prior_spec() {
    let env = setup_server();
    let app = Router::new().fallback(|m: Method| async move {
        if m == Method::GET {
            return Json(json!({"expected_container": "none"})).into_response();
        }
        Json(json!({"status": "ok", "container_id": CID})).into_response()
    });
    let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", li.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
    let id = insert_worker(
        &env.store,
        "box-n7",
        "BoxN7",
        &url,
        "online",
        Some(&runtime_secret("wk", 223)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat=datetime('now'), system_info=? WHERE id=?",
            rusqlite::params![
                r#"{"os":"Linux","docker_available":true,"features":[]}"#,
                id
            ],
        )
        .unwrap();
    });
    let spec_a = json!({"image": "honeygain/honeygain", "env": {"HONEYGAIN_EMAIL": "a@example.org", "HONEYGAIN_PASSWORD": "pw1"}});
    let spec_b = json!({"image": "honeygain/honeygain", "env": {"HONEYGAIN_EMAIL": "a@example.org", "HONEYGAIN_PASSWORD": "pw2"}});
    // 1. Deploy A via worker command -> spec=A, prior=NULL
    let (c1, b1) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": spec_a}),
    )
    .await;
    assert_eq!(c1, StatusCode::OK, "{b1}");
    // 2. Deploy B -> spec=B, prior=A
    let (c2, b2) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": spec_b}),
    )
    .await;
    assert_eq!(c2, StatusCode::OK, "{b2}");
    // 3. Deploy B again -> spec=B, prior MUST still be A (not overwritten with B)
    let (c3, b3) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": spec_b}),
    )
    .await;
    assert_eq!(c3, StatusCode::OK, "{b3}");
    let prior_enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT prior_spec_encrypted FROM deployment_specs WHERE slug='honeygain' AND worker_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    let prior: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&prior_enc).unwrap()).unwrap();
    assert_eq!(
        prior["env"]["HONEYGAIN_PASSWORD"],
        json!("pw1"),
        "priorsame: saving the same spec overwrote prior_spec_encrypted"
    );
}

#[tokio::test]
async fn confirm_clears_unknown_owner_retained_phrase() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"phrases": [phrase]}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES ('sia-hostd', 0, ?)",
            [enc],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/sia-hostd?worker_id={id}"),
        json!({"env": {"HOSTD_API_PASSWORD": runtime_pw()}, "wallet_seed": {"mode": "import", "phrase": phrase}}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM retained_wallet_phrases WHERE slug='sia-hostd' AND worker_id=0"
        ),
        0,
        "unknown owner retained phrase row was not cleared"
    );
}

#[tokio::test]
async fn desktop_blocks_json_escaped_phrase_worker_command() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let bip39 = format!("{} about", ["abandon"; 11].join(" "));
    let sia = made_up_legacy_sia_phrase();
    for val in [
        bip39.replace(' ', r"\n"),
        bip39.replace(' ', r"\t"),
        bip39.replace('a', r"\u0061"),
        bip39.replace(' ', r"\u0020"),
        sia.replace(' ', r"\n"),
    ] {
        log.lock().unwrap().clear();
        let (code, body) = call(
            &env,
            Method::POST,
            &format!("/api/workers/{id}/command"),
            json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i", "env": {"N": val}}}),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "worker command: {body}");
        assert!(
            log.lock().unwrap().iter().all(|r| r.0 == "GET"),
            "worker command must not POST to worker: {:?}",
            *log.lock().unwrap()
        );
    }
}

#[tokio::test]
async fn desktop_blocks_json_escaped_phrase_normal_deploy() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let bip39 = format!("{} about", ["abandon"; 11].join(" "));
    let sia = made_up_legacy_sia_phrase();
    for val in [
        bip39.replace(' ', r"\n"),
        bip39.replace(' ', r"\t"),
        bip39.replace('a', r"\u0061"),
        bip39.replace(' ', r"\u0020"),
        sia.replace(' ', r"\n"),
    ] {
        log.lock().unwrap().clear();
        let (code, body) = call(
            &env,
            Method::POST,
            &format!("/api/deploy/honeygain?worker_id={id}"),
            json!({"env": {"HONEYGAIN_EMAIL": "owner@example.org", "HONEYGAIN_PASSWORD": runtime_pw(), "HONEYGAIN_DEVICE_NAME": val}}),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "normal deploy: {body}");
        assert!(
            log.lock().unwrap().iter().all(|r| r.0 == "GET"),
            "normal deploy must not POST to worker: {:?}",
            *log.lock().unwrap()
        );
    }
}

#[tokio::test]
async fn desktop_blocks_json_escaped_saved_phrase_split_vars() {
    let (env, log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true}),
        json!([]),
    )
    .await;
    let saved = "maple\\nriver\\nquartz\\nvelvet\\nlantern\\ncompass";
    let half_a = "maple river quartz ";
    let half_b = "velvet lantern compass";
    let enc = env.store.fernet().encrypt_value(saved).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO config(key, value) VALUES('sia-hostd_hostd_wallet_seed', ?)",
            [enc],
        )
        .unwrap();
    });

    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/workers/{id}/command"),
        json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i", "env": {"A": half_a, "B": half_b}}}),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "split cmd: {body}");
    assert!(log.lock().unwrap().iter().all(|r| r.0 == "GET"));

    log.lock().unwrap().clear();
    let (code2, body2) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({"env": {"HONEYGAIN_EMAIL": half_a, "HONEYGAIN_PASSWORD": half_b}}),
    )
    .await;
    assert_eq!(code2, StatusCode::CONFLICT, "split deploy: {body2}");
    assert!(log.lock().unwrap().iter().all(|r| r.0 == "GET"));
}

#[tokio::test]
async fn prior_spec_cleared_when_extra_copies_have_active_identities() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"docker_available": true}),
        json!([{"slug": "traffmonetizer", "container_id": CID, "instance": 1}]),
    )
    .await;
    let rec_spec = json!({
        "image": "traffmonetizer/cli_v2",
        "env": {"TRAFFMONETIZER_TOKEN": "tok-1", "TRAFFMONETIZER_DEVICE_NAME": "box-1"},
        "instances": 3
    });
    record(&env, id, "traffmonetizer", rec_spec.clone());
    let prior_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "image": "traffmonetizer/cli_v2",
                "env": {"TRAFFMONETIZER_TOKEN": "tok-1", "TRAFFMONETIZER_DEVICE_NAME": "box-1"},
                "instances": 3
            })
            .to_string(),
        )
        .unwrap();
    let val2 = env.store.fernet().encrypt_value("box-1-2").unwrap();
    let val3 = env.store.fernet().encrypt_value("box-1-3").unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE deployment_specs SET prior_spec_encrypted = ? WHERE slug = 'traffmonetizer' AND worker_id = ?",
            rusqlite::params![prior_enc, id],
        )
        .unwrap();
        for (inst, val) in [("2", val2), ("3", val3)] {
            c.execute(
                "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status) \
                 VALUES ('traffmonetizer', ?, ?, 'env', 'TRAFFMONETIZER_DEVICE_NAME', ?, 'deploy', 'active')",
                rusqlite::params![id, inst, val],
            )
            .unwrap();
        }
    });
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/traffmonetizer?worker_id={id}"),
        json!({"env": {}, "instances": 1, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let prior_after: Option<String> = env.store.with_connection(|c| {
        c.query_row(
            "SELECT prior_spec_encrypted FROM deployment_specs WHERE slug = 'traffmonetizer' AND worker_id = ?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(
        prior_after.is_none(),
        "prior_spec_encrypted must be cleared when all extra copies already have active identity rows"
    );
}

#[tokio::test]
async fn redeploy_command_note_uses_recorded_env_not_new_env() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"docker_available": true}),
        json!([{"slug": "honeygain", "container_id": CID, "instance": 1}]),
    )
    .await;
    let rec_spec = json!({
        "image": "honeygain/honeygain",
        "env": {
            "HONEYGAIN_EMAIL": "owner@example.org",
            "HONEYGAIN_PASSWORD": "old-password",
            "HONEYGAIN_DEVICE_NAME": "dev1"
        },
        "command": "-tou-accept -email owner@example.org -pass old-password -device dev1"
    });
    record(&env, id, "honeygain", rec_spec);
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={id}"),
        json!({
            "env": {"HONEYGAIN_PASSWORD": "new-password"},
            "replace_existing": true,
            "expected_containers": {"1": CID}
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let kept = body
        .get("kept_from_previous_deployment")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        !kept
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.starts_with("command:"))),
        "changing a command-line env value must not emit a command divergence note: {kept:?}"
    );
}

#[tokio::test]
async fn redeploy_mysterium_note_order_network_mode_before_command() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"docker_available": true, "features": ["fence_gated"]}),
        json!([{"slug": "mysterium", "container_id": CID, "instance": 1}]),
    )
    .await;
    record(
        &env,
        id,
        "mysterium",
        json!({
            "image": "mysteriumnetwork/myst",
            "env": {},
            "command": "-old",
            "network_mode": "host",
            "ports": {"9/tcp": 9}
        }),
    );
    let (code, body) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/mysterium?worker_id={id}"),
        json!({"env": {}, "replace_existing": true, "expected_containers": {"1": CID}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let kept: Vec<&str> = body["kept_from_previous_deployment"]
        .as_array()
        .expect("kept_from_previous_deployment array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let net_idx = kept
        .iter()
        .position(|s| s.starts_with("network_mode:"))
        .expect("network_mode note missing");
    let cmd_idx = kept
        .iter()
        .position(|s| s.starts_with("command:"))
        .expect("command note missing");
    assert!(
        net_idx < cmd_idx,
        "expected network_mode note before command note, got: {kept:?}"
    );
}

#[tokio::test]
async fn a_starting_worker_is_not_called_too_old() {
    let deploy = |status: &'static str, info: Value| async move {
        let (env, log, id) = boxed(true, 0, info, json!([])).await;
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE workers SET status = ?1 WHERE id = ?2",
                rusqlite::params![status, id],
            )
            .unwrap();
        });
        let uri = format!("/api/deploy/mysterium?worker_id={id}");
        let (code, body) = call(&env, Method::POST, &uri, json!({"env": {}})).await;
        assert_eq!(posted(&log), Value::Null, "nothing may reach the worker");
        (code, body["detail"].as_str().unwrap().to_owned())
    };
    let starting = json!({"docker_available": false, "starting": true, "features": []});
    let (code, said) = deploy("online", starting.clone()).await;
    assert_eq!(code, StatusCode::CONFLICT, "{said}");
    assert!(said.contains("still starting"), "{said}");
    // It went away before its next report: "try again in a minute" would be wrong for good.
    let (code, said) = deploy("offline", starting).await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{said}");
    assert!(said.contains("offline"), "{said}");
    let (code, said) = deploy("online", json!({"docker_available": true, "features": []})).await;
    assert_eq!(code, StatusCode::CONFLICT, "{said}");
    assert!(said.contains("too old"), "{said}");
}

#[tokio::test]
async fn viewer_worker_command_deploy_gets_owner_access_required() {
    let (env, _log, id) = boxed(true, 0, json!({"docker_available": true}), json!([])).await;

    // Viewer attempting command="deploy" gets 403 "Owner access required" (matching 3.x).
    let r_dep = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/workers/{id}/command"),
            &env.viewer_cookie,
            Some(json!({"command": "deploy", "slug": "honeygain", "spec": {"image": "i"}})),
        ))
        .await
        .unwrap();
    assert_eq!(r_dep.status(), StatusCode::FORBIDDEN);
    let b_dep: Value =
        serde_json::from_slice(&to_bytes(r_dep.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(b_dep["detail"], json!("Owner access required"));

    // Viewer attempting command="start" still gets 403 "Insufficient permissions".
    let r_start = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/workers/{id}/command"),
            &env.viewer_cookie,
            Some(json!({"command": "start", "slug": "honeygain"})),
        ))
        .await
        .unwrap();
    assert_eq!(r_start.status(), StatusCode::FORBIDDEN);
    let b_start: Value =
        serde_json::from_slice(&to_bytes(r_start.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(b_start["detail"], json!("Insufficient permissions"));
}

#[tokio::test]
async fn deploy_and_routed_deploy_db_error_returns_plain_text_500() {
    let (env, _log, id) = boxed(
        true,
        0,
        json!({"device_type": "desktop", "docker_available": true, "features": []}),
        json!([]),
    )
    .await;
    let proxy_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Home",
                "cap_gb": 1.0,
                "kind": "http",
                "host": "new.example.org",
                "port": 8080,
                "password": runtime_pw(),
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted, state) VALUES (?, '{}')",
            [proxy_enc],
        )
        .unwrap();
        c.execute_batch("ALTER TABLE deployment_specs RENAME TO zz_hidden")
            .unwrap();
    });

    for body in [
        json!({
            "env": {
                "HONEYGAIN_EMAIL": "owner@example.org",
                "HONEYGAIN_PASSWORD": "pw",
            }
        }),
        json!({
            "env": {
                "HONEYGAIN_EMAIL": "owner@example.org",
                "HONEYGAIN_PASSWORD": "pw",
            },
            "route": 1,
            "route_acknowledged": ["account_risk", "reduced_isolation"],
        }),
    ] {
        let resp = env
            .app
            .clone()
            .oneshot(req(
                Method::POST,
                &format!("/api/deploy/honeygain?worker_id={id}"),
                &env.owner_cookie,
                Some(body),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.starts_with("text/plain"),
            "expected text/plain 500 on deploy DB error, got content-type={ct:?}"
        );
        let raw = to_bytes(resp.into_body(), 65536).await.unwrap();
        assert_eq!(raw.as_ref(), b"Internal Server Error");
    }
}

const NODE: &str = "sdk-node-0123456789abcdef0123456789abcdef";

fn assert_claim_step(reply: &Value, id: &str, says: &str) {
    let link = &reply["device_link"];
    assert_eq!(link["id"], id, "{reply}");
    let steps = link["steps"].as_str().unwrap_or_default();
    assert!(steps.contains(says), "{reply}");
    assert_eq!(link["registered"], false, "{reply}");
}

/// 3.x `test_an_earnapp_deploy_returns_the_link_with_its_uuid` and
/// `test_a_blank_redeploy_links_the_recorded_uuid`. Without the step nobody claims the
/// node, and it earns for nobody.
#[tokio::test]
async fn a_deploy_says_how_to_claim_the_device() {
    let (env, _log, _id) = boxed(false, 0, json!({}), json!([])).await;
    for value in [NODE, ""] {
        let (code, reply) = call(
            &env,
            Method::POST,
            "/api/deploy/earnapp",
            json!({"env":{"EARNAPP_UUID":value}}),
        )
        .await;
        assert_eq!(code, 200, "{reply}");
        assert_claim_step(&reply, NODE, "signed in");
        // The account link shows only while the service is surely in use.
        let url = reply["device_link"]["url"].as_str().unwrap();
        let shown = format!("https://earnapp.com/r/{NODE}");
        assert_eq!(url, if reply["in_use"] == true { &shown } else { "" });
    }
    let (code, reply) = call(&env, Method::POST, "/api/deploy/honeygain", honey()).await;
    assert_eq!(code, 200, "{reply}");
    assert!(reply["device_link"].is_null(), "{reply}");
}

#[tokio::test]
async fn a_deploy_through_a_proxy_says_how_to_claim_the_device() {
    let env = setup_server();
    let worker = Router::new().route(
        "/api/proxied/proxyrack/1/deploy",
        get(|| async { Json(json!({"expected_container":"none"})) }).post(|| async {
            Json(json!({"container_id":"routed","exit":{"ip":"1.1.1.1","country":"AU"}}))
        }),
    );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    let definition = json!({"name":"Home","kind":"http","host":"example.org","port":8080});
    let enc = env
        .store
        .fernet()
        .encrypt_value(&definition.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(definition_encrypted,state) VALUES(?,'{}')",
            [enc],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET system_info=?",
            [json!({"features":["route_at_deploy","proxied_isolation"]}).to_string()],
        )
        .unwrap()
    });
    let id = "ab".repeat(32);
    let (code, reply) = call(
        &env,
        Method::POST,
        "/api/deploy/proxyrack",
        json!({"env":{"UUID":id},"route":1,"route_acknowledged":["account_risk","shared_bandwidth"]}),
    )
    .await;
    assert_eq!(code, 200, "{reply}");
    assert_claim_step(&reply, &id, "Add device");
}

/// A worker from before 3.0: no target check, and every answer in English. Only its "not found"
/// for this service starts a first deploy; any other error, in either language, stops it.
#[tokio::test]
async fn a_first_deploy_from_a_spanish_page_reaches_a_worker_that_answers_in_english() {
    for (status, answer_text, code, sent) in [
        (404, "Container for honeygain not found", 200, 1),
        (404, "No se encontró el contenedor de honeygain", 200, 1),
        (404, "Container for earnapp not found", 409, 0),
        (404, "No se encontró el contenedor de earnapp", 409, 0),
        (404, "Could not reach Docker", 409, 0),
        (404, "Not Found", 409, 0),
        (404, "No se encontró", 409, 0),
        (500, "Container for honeygain not found", 409, 0),
        (503, "No se encontró el contenedor de honeygain", 409, 0),
    ] {
        let env = setup_server();
        let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = posts.clone();
        let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
            let seen = seen.clone();
            async move {
                if m == Method::POST {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return Json(json!({"status": "ok", "container_id": CID})).into_response();
                }
                let (status, detail) = if uri.path().ends_with("/logs") {
                    (StatusCode::from_u16(status).unwrap(), answer_text)
                } else {
                    (StatusCode::NOT_FOUND, "Not Found")
                };
                (status, Json(json!({"detail": detail}))).into_response()
            }
        });
        let li = TcpListener::bind((local_ip(), 0)).await.unwrap();
        let url = format!("http://{}", li.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(li, app).await.unwrap() });
        let key = runtime_secret("wk", 221);
        let id = insert_worker(&env.store, "old", "Old", &url, "online", Some(&key), "[]");

        let mut request = req(
            Method::POST,
            &format!("/api/deploy/honeygain?worker_id={id}"),
            &env.owner_cookie,
            Some(
                json!({"env": {"HONEYGAIN_EMAIL": "a@example.com", "HONEYGAIN_PASSWORD": runtime_pw()}}),
            ),
        );
        request
            .headers_mut()
            .insert(header::ACCEPT_LANGUAGE, "es".parse().unwrap());
        let answer = env.app.clone().oneshot(request).await.unwrap();
        let got = answer.status().as_u16();
        let body = to_bytes(answer.into_body(), 2_000_000).await.unwrap();
        let body = String::from_utf8_lossy(&body);
        assert_eq!(got, code, "{status} {answer_text}: {body}");
        // The page's own sentence, in its language.
        assert_eq!(
            body.contains("no pudo comprobar"),
            code == 409,
            "{status} {answer_text}: {body}"
        );
        assert_eq!(
            posts.load(std::sync::atomic::Ordering::SeqCst),
            sent,
            "{status} {answer_text}"
        );
    }
}

async fn beat_as(env: &TestEnv, bearer: &str, cid: &str, name: &str) -> Value {
    let request = Request::post("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"client_id":cid,"name":name,"url":format!("http://10.0.0.9:8081/{name}"),
                   "containers":[],"apps":[],"system_info":{}})
            .to_string(),
        ))
        .unwrap();
    let response = env.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{name}");
    serde_json::from_slice(&to_bytes(response.into_body(), 2_000_000).await.unwrap()).unwrap()
}

/// Docker gives a recreated container a new ID, and a worker with no name set reports it.
#[tokio::test]
async fn a_recreated_worker_keeps_its_name() {
    let env = setup_server();
    let stored = |cid: &str| -> (String, String) {
        env.store.with_connection(|c| {
            c.query_row(
                "SELECT name, url FROM workers WHERE client_id = ?1",
                [cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        })
    };
    let name = |cid: &str| stored(cid).0;

    // First contact stores what it gets. The next ones cover each way a heartbeat is
    // accepted: the key asked for again, the worker's own key, a key that is lost.
    let cid = "a".repeat(32);
    beat_as(&env, &env.fleet_key, &cid, "35c04a0f43f5").await;
    assert_eq!(name(&cid), "35c04a0f43f5");
    let key = beat_as(&env, &env.fleet_key, &cid, "b69b686b7a2b").await["worker_key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(name(&cid), "35c04a0f43f5", "an ID does not replace an ID");
    for (reported, want) in [
        ("charlie", "charlie"),
        ("0111c4f0efd6", "charlie"),
        ("new-name", "new-name"),
        // Only the exact shape of a container ID is held back.
        ("35c04a0f43f", "35c04a0f43f"),
        ("35c04a0f43f5a", "35c04a0f43f5a"),
        ("ABCDEF012345", "ABCDEF012345"),
        ("my-host-12ab", "my-host-12ab"),
    ] {
        beat_as(&env, &key, &cid, reported).await;
        let (name, url) = stored(&cid);
        assert_eq!(name, want, "{reported}");
        assert!(url.ends_with(reported), "the rest is still stored: {url}");
    }
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET api_key_enc = 'enc:lost'", [])
            .unwrap()
    });
    beat_as(&env, &env.fleet_key, &cid, "35c04a0f43f5").await;
    assert_eq!(name(&cid), "my-host-12ab", "enrolled again");

    // The same for a worker that enrolled with a one-time token and lost the reply.
    let cid = "b".repeat(32);
    let token = cashpilot_enrollment_api::command::new_token().unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
             VALUES ('box', ?1, 'manual', datetime('now', '+1 hour'))",
            [cashpilot_enrollment_api::command::token_hash(&token)],
        )
        .unwrap()
    });
    beat_as(&env, &token, &cid, "delta").await;
    beat_as(&env, &token, &cid, "0111c4f0efd6").await;
    assert_eq!(name(&cid), "delta");
}

/// 1,000 ports took about 51 s to start, longer than a deploy can wait for.
#[tokio::test]
async fn a_recorded_port_range_too_wide_to_start_is_refused_until_a_narrower_one_is_typed() {
    let info = format!(r#"{{"docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#);
    let info: Value = serde_json::from_str(&info).unwrap();
    let (env, log, id) = boxed(true, 0, info, json!([])).await;
    record(
        &env,
        id,
        "mysterium",
        json!({
            "image": "mysteriumnetwork/myst",
            "env": {"UDP_PORTS": "23000:23999", "UI_ADDRESS": "127.0.0.1"},
            "volumes": {"mysterium-data": {"bind": "/var/lib/mysterium-node", "mode": "rw"}}
        }),
    );
    let path = format!("/api/deploy/mysterium?worker_id={id}");
    let redeploy = |typed: Value| {
        let body =
            json!({"env": typed, "replace_existing": true, "expected_containers": {"1": CID}});
        call(&env, Method::POST, &path, body)
    };
    let (status, body) = redeploy(json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let text = body["detail"].as_str().unwrap();
    assert!(text.contains("spans 1000 ports"), "{text}");
    assert!(
        text.contains("at most 300") && text.contains("23000:23299"),
        "{text}"
    );
    assert!(text.contains("was not touched"), "{text}");
    assert_eq!(posted(&log), Value::Null, "the worker was asked to deploy");

    let (status, body) = redeploy(json!({"UDP_PORTS": "23000:23299"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ports = posted(&log)["ports"].as_object().unwrap().clone();
    assert_eq!(ports.keys().filter(|p| p.ends_with("/udp")).count(), 300);
}
