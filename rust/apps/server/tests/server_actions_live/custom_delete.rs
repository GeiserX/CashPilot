//! A custom service is never deleted or edited under a deploy of it: that would leave a
//! container that no definition describes (3.x `_custom_deploying`).

use super::live_helpers::{call, count, local_ip};
use super::*;
use std::time::Duration;
use tokio::{sync::watch, task::JoinHandle};

const SLUG: &str = "custom-held";
const DEPLOY: &str = "/api/deploy/custom-held?worker_id=1";
const DEFINITION: &str = "/api/custom-services/custom-held";
const COMMAND: &str = "/api/workers/1/command";
const DEFINITIONS: &str = "SELECT COUNT(*) FROM custom_services";
const TOMBSTONES: &str = "SELECT COUNT(*) FROM custom_service_tombstones";

/// A box whose worker keeps every deploy open until the gate is opened, as a long image
/// pull does, and then answers it with `status`.
struct HeldBox {
    env: TestEnv,
    creates: watch::Receiver<usize>,
    gate: watch::Sender<bool>,
}

async fn held_box(status: StatusCode) -> HeldBox {
    let env = setup_server();
    let (arrived, creates) = watch::channel(0);
    let (gate, opened) = watch::channel(false);
    let arrived = Arc::new(arrived);
    let app = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let (arrived, mut opened) = (arrived.clone(), opened.clone());
        async move {
            if !uri.path().ends_with("deploy-checked") {
                return Json(json!({"status": "ok"})).into_response();
            }
            if m == Method::GET {
                return Json(json!({"expected_container": "none"})).into_response();
            }
            arrived.send_modify(|n| *n += 1);
            let _ = opened.wait_for(|open| *open).await;
            if status.is_success() {
                Json(json!({"status": "ok", "container_id": "c".repeat(64)})).into_response()
            } else {
                (status, Json(json!({"detail": "no such image"}))).into_response()
            }
        }
    });
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let key = runtime_secret("wk", 88);
    let id = insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&key),
        "[]",
    );
    assert_eq!(id, 1);
    let definition = json!({"name": "Held", "image": "nginx:1.27", "env": []});
    let definition = env
        .store
        .fernet()
        .encrypt_value(&definition.to_string())
        .unwrap();
    env.store.with_connection(|c| {
        let sql = "INSERT INTO custom_services(slug,definition_encrypted) VALUES(?,?)";
        c.execute(sql, [SLUG, definition.as_str()]).unwrap()
    });
    HeldBox { env, creates, gate }
}

impl HeldBox {
    /// Sends a request that is not waited for.
    fn start(&self, path: &str, body: Value) -> JoinHandle<(StatusCode, Value)> {
        let request = req(Method::POST, path, &self.env.owner_cookie, Some(body));
        let app = self.env.app.clone();
        tokio::spawn(async move {
            let resp = app.oneshot(request).await.unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        })
    }

    async fn reached_worker(&mut self) {
        let wait = self.creates.wait_for(|n| *n > 0);
        let reached = tokio::time::timeout(Duration::from_secs(10), wait).await;
        assert!(
            matches!(reached, Ok(Ok(_))),
            "the deploy never reached the worker"
        );
    }

    /// The answer must come while the deploy still runs, so a delete that waits fails here.
    async fn delete(&self) -> (StatusCode, Value) {
        let request = call(&self.env, Method::DELETE, DEFINITION, json!({}));
        tokio::time::timeout(Duration::from_secs(10), request)
            .await
            .expect("the delete waited for the deploy")
    }
}

fn raw_deploy() -> Value {
    json!({"command": "deploy", "slug": SLUG, "spec": {"image": "nginx:1.27", "env": {}}})
}

#[tokio::test]
async fn a_custom_service_is_not_deleted_while_its_first_deploy_runs() {
    for (path, body) in [(DEPLOY, json!({"env": {}})), (COMMAND, raw_deploy())] {
        let mut held = held_box(StatusCode::OK).await;
        let deploy = held.start(path, body);
        held.reached_worker().await;

        let (status, answer) = held.delete().await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {answer}");
        assert_eq!(
            answer["detail"],
            "custom-held is being deployed right now. Try again when it is done."
        );
        assert_eq!(count(&held.env, DEFINITIONS), 1, "{path}");
        assert_eq!(count(&held.env, TOMBSTONES), 0, "{path}");

        held.gate.send_replace(true);
        let (status, answer) = deploy.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        // Deployed now, so the older refusal names the box.
        let (status, answer) = held.delete().await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {answer}");
        assert_eq!(
            answer["detail"],
            "custom-held is still deployed on Box. Remove it from every box first."
        );

        let remove = "/api/remove/custom-held?worker_id=1";
        let (status, answer) = call(&held.env, Method::DELETE, remove, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        let (status, answer) = held.delete().await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        assert_eq!(count(&held.env, DEFINITIONS), 0, "{path}");
    }
}

/// The copies of a first deploy are recorded when it is done. An edit before that could not
/// know that they would share the folder.
#[tokio::test]
async fn a_custom_service_is_not_edited_while_its_first_deploy_runs() {
    let mut held = held_box(StatusCode::OK).await;
    held.env.store.with_connection(|c| {
        let info = json!({"docker_available": true, "features": ["instances"]}).to_string();
        c.execute("UPDATE workers SET system_info=?", [info])
            .unwrap()
    });
    let deploy = held.start(DEPLOY, json!({"env": {}, "instances": 3}));
    held.reached_worker().await;
    let edit = json!({"name": "Held", "image": "nginx:1.27", "env": [], "data_path": "/data"});
    let put = call(&held.env, Method::PUT, DEFINITION, edit.clone());
    let (status, answer) = tokio::time::timeout(Duration::from_secs(10), put)
        .await
        .expect("the edit waited for the deploy");
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(
        answer["detail"],
        "custom-held is being deployed right now. Try again when it is done."
    );

    held.gate.send_replace(true);
    let (status, answer) = deploy.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(*held.creates.borrow(), 3);
    let (status, answer) = call(&held.env, Method::PUT, DEFINITION, edit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let why = answer["detail"].as_str().unwrap();
    assert!(why.contains("Scale it to one copy"), "{why}");
}

#[tokio::test]
async fn a_custom_service_can_be_deleted_after_its_deploy_failed() {
    let mut held = held_box(StatusCode::BAD_REQUEST).await;
    let deploy = held.start(DEPLOY, json!({"env": {}}));
    held.reached_worker().await;
    assert_eq!(held.delete().await.0, StatusCode::CONFLICT);
    held.gate.send_replace(true);
    assert!(!deploy.await.unwrap().0.is_success());

    let (status, answer) = held.delete().await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(count(&held.env, DEFINITIONS), 0);
    assert_eq!(count(&held.env, TOMBSTONES), 1);
}

/// Each of these waits behind a first deploy that then fails. The definition is gone when
/// its turn comes, so it creates nothing.
#[tokio::test]
async fn a_deploy_that_waited_for_a_delete_creates_nothing() {
    let mut held = held_box(StatusCode::BAD_REQUEST).await;
    let first = held.start(DEPLOY, json!({"env": {}}));
    held.reached_worker().await;
    let rename = "/api/deploy/custom-held/device-names/copies?worker_id=1";
    let waiting = [
        (DEPLOY, held.start(DEPLOY, json!({"env": {}}))),
        (COMMAND, held.start(COMMAND, raw_deploy())),
        (rename, held.start(rename, json!({}))),
    ];
    // Nothing outside the server shows that a request waits for its turn. The raw command has to
    // read the definition before it goes, so a slow machine gets plenty of time.
    tokio::time::sleep(Duration::from_secs(2)).await;
    // Stands for the delete that got the service before them.
    held.env.store.with_connection(|c| {
        c.execute("DELETE FROM custom_services WHERE slug=?", [SLUG])
            .unwrap()
    });
    held.gate.send_replace(true);
    assert!(!first.await.unwrap().0.is_success());
    for (path, request) in waiting {
        let (status, answer) = request.await.unwrap();
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {answer}");
        assert_eq!(
            answer["detail"], "Service 'custom-held' not found",
            "{path}"
        );
    }
    assert_eq!(*held.creates.borrow(), 1, "only the first deploy may run");
}

/// Every copy would write into the same folder of the host.
#[tokio::test]
async fn a_data_path_is_added_only_while_every_box_runs_one_copy() {
    let held = held_box(StatusCode::OK).await;
    let update = json!({"name": "Held", "image": "nginx:1.27", "env": [], "data_path": "/data"});
    let stored = "SELECT definition_encrypted FROM custom_services";
    let data_path = || {
        let store = &held.env.store;
        let blob: String =
            store.with_connection(|c| c.query_row(stored, [], |r| r.get(0)).unwrap());
        let plain = store.fernet().decrypt_value(&blob).unwrap();
        serde_json::from_str::<Value>(&plain).unwrap()["data_path"].clone()
    };
    for (copies, saved) in [(3, false), (1, true)] {
        let spec = json!({"image": "nginx:1.27", "env": {}, "instances": copies});
        common::record(&held.env, 1, SLUG, spec);
        let (status, answer) = call(&held.env, Method::PUT, DEFINITION, update.clone()).await;
        if saved {
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer["deployed"], true, "{answer}");
            assert_eq!(data_path(), "/data");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{answer}");
            let why = answer["detail"].as_str().unwrap();
            assert!(why.contains("Scale it to one copy"), "{why}");
            assert_eq!(data_path(), Value::Null);
        }
    }
}
