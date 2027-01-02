//! Live server tests closing the remaining `tests/test_custom_services.py` gaps:
//! - Unticking `secret` on a blank edit keeps the stored secret; blanking a plain value clears it.
//! - Read-only bearer token receives 403 on `GET /api/custom-services`.
//! - `DELETE /api/remove/custom-...` leaves malformed `workers.containers` untouched.
//! - Custom deploy builds hardened spec (labels, named volume, mem_limit, no forbidden keys, no
//!   `custom_image` in saved spec), refuses typed env vars, accepts blank form values, and lets
//!   the edited definition beat an old recorded spec without `kept_from_previous_deployment`.

use super::live_helpers::call;
use super::*;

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

fn stored_def(env: &TestEnv, slug: &str) -> Value {
    let enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT definition_encrypted FROM custom_services WHERE slug = ?1",
            [slug],
            |r| r.get(0),
        )
        .unwrap()
    });
    serde_json::from_str(&env.store.fernet().decrypt_value(&enc).unwrap()).unwrap()
}

#[tokio::test]
async fn clearing_secret_tick_on_blank_box_keeps_secret_and_blank_plain_clears() {
    let env = setup_server();
    let secret = runtime_secret("cs-secret", 77);
    let (code, created) = call(
        &env,
        Method::POST,
        "/api/custom-services",
        json!({
            "name": "My Node",
            "image": "example/node:1.2",
            "env": [
                {"key": "TOKEN", "value": secret, "secret": true},
                {"key": "MODE", "value": "fast", "secret": false}
            ],
            "command": "",
            "data_path": "",
            "mem_limit": ""
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{created}");
    let slug = created["slug"].as_str().unwrap();

    // Unticking secret on a blank box preserves the stored secret; blanking plain MODE clears it.
    let (code, updated) = call(
        &env,
        Method::PUT,
        &format!("/api/custom-services/{slug}"),
        json!({
            "name": "My Node",
            "image": "example/node:1.2",
            "env": [
                {"key": "TOKEN", "value": "", "secret": false},
                {"key": "MODE", "value": "", "secret": false}
            ],
            "command": "",
            "data_path": "",
            "mem_limit": ""
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{updated}");
    let def = stored_def(&env, slug);
    assert_eq!(
        def["env"],
        json!([
            {"key": "TOKEN", "value": secret, "secret": false},
            {"key": "MODE", "value": "", "secret": false}
        ])
    );
}

#[tokio::test]
async fn reader_bearer_cannot_list_custom_services() {
    let env = setup_server();
    let (code, _) = call(
        &env,
        Method::POST,
        "/api/custom-services",
        json!({"name": "My Node", "image": "example/node:1.2"}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    let ro_key = runtime_secret("ro", 1);
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/custom-services")
                .header(header::AUTHORIZATION, format!("Bearer {ro_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn remove_leaves_malformed_worker_containers_untouched() {
    for raw in ["not json", r#"{"slug": "x"}"#, "5"] {
        let env = setup_server();
        let _st = worker(&env).await;
        let (code, created) = call(
            &env,
            Method::POST,
            "/api/custom-services",
            json!({"name": "My Node", "image": "example/node:1.2"}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{created}");
        let slug = created["slug"].as_str().unwrap();

        env.store.with_connection(|c| {
            c.execute("UPDATE workers SET containers = ?1 WHERE id = 1", [raw])
                .unwrap();
        });
        let (code, body) = call(
            &env,
            Method::DELETE,
            &format!("/api/remove/{slug}?worker_id=1"),
            Value::Null,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "raw={raw}: {body}");
        assert_eq!(body["status"], "removed", "raw={raw}: {body}");
        let left: String = env.store.with_connection(|c| {
            c.query_row("SELECT containers FROM workers WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap()
        });
        assert_eq!(left, raw, "malformed containers row must stay untouched");
    }
}

#[tokio::test]
async fn custom_deploy_spec_hardening_typed_refusals_and_edited_definition_wins() {
    let env = setup_server();
    let st = worker(&env).await;
    let secret = runtime_secret("deploy-sec", 88);

    // 1. Definition with data_path, command with ${TOKEN}, mem_limit 1g, secret + plain env.
    let (code, created) = call(
        &env,
        Method::POST,
        "/api/custom-services",
        json!({
            "name": "My Node",
            "image": "example/node:1.2",
            "data_path": "/data",
            "command": "run --token ${TOKEN}",
            "mem_limit": "1g",
            "env": [
                {"key": "TOKEN", "value": secret, "secret": true},
                {"key": "MODE", "value": "fast", "secret": false}
            ]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{created}");
    let slug = created["slug"].as_str().unwrap().to_owned();

    // 1a. Typed variable on deploy is refused (400).
    let (code, err) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/{slug}?worker_id=1"),
        json!({"env": {"TOKEN": "other"}}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{err}");

    // 1b. Blank form values (whitespace env / empty image) are not a change -> 200.
    let (code, resp) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/{slug}?worker_id=1"),
        json!({"env": {"TOKEN": "  "}, "image": ""}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{resp}");
    let sent = st.lock().unwrap().last_body.clone().unwrap();
    assert_eq!(sent["image"], "example/node:1.2");
    assert_eq!(sent["env"], json!({"TOKEN": secret, "MODE": "fast"}));
    assert_eq!(sent["command"], format!("run --token {secret}"));
    assert_eq!(sent["ports"], json!({}));
    assert!(sent["cap_add"].is_null());
    assert!(sent["devices"].is_null());
    assert_eq!(sent["privileged"], false);
    assert!(sent["network_mode"].is_null());
    assert_eq!(
        sent["volumes"],
        json!({format!("cashpilot-{slug}-data"): {"bind": "/data", "mode": "rw"}})
    );
    assert_eq!(sent["resources"], json!({"mem_limit": "1g"}));
    assert_eq!(sent["labels"], json!({"cashpilot.custom": "true"}));

    let recorded_enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = 1",
            [&slug],
            |r| r.get(0),
        )
        .unwrap()
    });
    let recorded: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&recorded_enc).unwrap()).unwrap();
    assert!(
        recorded.get("custom_image").is_none(),
        "custom deploy must not record custom_image: {recorded}"
    );

    // 2. Edit definition to drop data_path/command/mem_limit and change TOKEN;
    //    old recorded spec must not bring back old mount/command/env.
    let (code, upd) = call(
        &env,
        Method::PUT,
        &format!("/api/custom-services/{slug}"),
        json!({
            "name": "My Node",
            "image": "example/node:1.2",
            "data_path": "",
            "command": "",
            "mem_limit": "",
            "env": [{"key": "TOKEN", "value": "new", "secret": false}]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{upd}");

    let (code, resp2) = call(
        &env,
        Method::POST,
        &format!("/api/deploy/{slug}?worker_id=1"),
        json!({"env": {}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{resp2}");
    let sent2 = st.lock().unwrap().last_body.clone().unwrap();
    assert_eq!(sent2["env"], json!({"TOKEN": "new"}));
    assert_eq!(sent2["volumes"], json!({}));
    assert_eq!(sent2["resources"], json!({"mem_limit": "512m"}));
    assert!(
        sent2.get("command").is_none() || sent2["command"].is_null(),
        "old command must not survive edit: {sent2}"
    );
    assert!(
        resp2.get("kept_from_previous_deployment").is_none(),
        "edited custom definition must not report kept_from_previous_deployment: {resp2}"
    );
}
