//! Dedicated process for testing copy-add serialization with heartbeat retry
//! drain, so the process-wide detached task tracker is not shared with parallel tests.

mod common;

use std::sync::{Arc, atomic::Ordering};

use axum::http::{Method, StatusCode};
use serde_json::json;
use tower::ServiceExt;

use common::{
    ALL_WORKER_FEATURES, count, honey, insert_worker, overlap_fake_worker, record, req, runtime_pw,
    runtime_secret, send_heartbeat, setup_server,
};

#[tokio::test]
async fn copy_add_serializes_with_heartbeat_retry() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let env = setup_server();
        let in_del = Arc::new(tokio::sync::Notify::new());
        let release_del = Arc::new(tokio::sync::Notify::new());
        let (url, max_in_flight, events) =
            overlap_fake_worker(in_del.clone(), release_del.clone(), Method::DELETE).await;
        let key = runtime_secret("wk", 201);
        let id = insert_worker(&env.store, "box-201", "Box201", &url, "online", Some(&key), "[]");
        let def = env
            .store
            .fernet()
            .encrypt_value(&json!({"name":"P201","cap_gb":1.0,"kind":"http","host":"new.example.org","port":8080,"password":runtime_pw()}).to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET last_heartbeat=datetime('now'),system_info=? WHERE id=?", rusqlite::params![format!(r#"{{"os":"Linux","docker_available":true,"features":{ALL_WORKER_FEATURES}}}"#), id]).unwrap();
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(201,?,'{}')", [def]).unwrap();
            c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone,removing_since) VALUES(201,?,'honeygain',0,datetime('now'))", [id]).unwrap();
        });
        let mut h = honey();
        h["image"] = json!("honeygain/honeygain");
        record(&env, id, "honeygain", h);

        send_heartbeat(&env, "box-201", "Box201", &url, &key).await;
        in_del.notified().await;

        let app_clone = env.app.clone();
        let ck = env.owner_cookie.clone();
        let add_task = tokio::spawn(async move {
            let r = app_clone
                .oneshot(req(
                    Method::POST,
                    "/api/proxies/201/copies",
                    &ck,
                    Some(json!({"worker_id": id, "slug": "honeygain", "acknowledged": ["account_risk", "reduced_isolation"]})),
                ))
                .await
                .unwrap();
            r.status()
        });
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        release_del.notify_waiters();
        let st = add_task.await.unwrap();
        assert_eq!(st, StatusCode::OK);
        assert!(cashpilot_server::detached::drain(std::time::Duration::from_secs(10)).await);
        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "copy add overlapped with heartbeat retry: {:?}",
            *events.lock().unwrap()
        );
        assert_eq!(
            count(&env, "SELECT count(*) FROM proxied_copies WHERE proxy_id=201"),
            1,
            "copy add raced heartbeat retry and lost proxied_copies row"
        );
    })
    .await
    .expect("copy_add_serializes_with_heartbeat_retry timed out");
}
