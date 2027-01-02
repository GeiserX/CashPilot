//! One device id on two boxes: the provider sees one device on two connections and may
//! block the account. A deploy must ask first, and an id nothing runs any more must be free.

use super::*;
use crate::common::{ALL_WORKER_FEATURES, count, local_ip, record};
use crate::live_helpers::call;

const ID: &str = "3fa9c0de1b2a4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5";

/// Two boxes, "Alpha" and "Beta", each with a worker that accepts a deploy.
async fn two_boxes() -> (TestEnv, [i64; 2], Arc<Mutex<FakeWorkerState>>) {
    let env = setup_server();
    let worker = Arc::new(Mutex::new(FakeWorkerState::default()));
    let url = spawn_fake_worker(worker.clone()).await;
    let ids = ["Alpha", "Beta"].map(|name| {
        let key = runtime_secret("wk", 88);
        insert_worker(&env.store, name, name, &url, "online", Some(&key), "[]")
    });
    (env, ids, worker)
}

fn ledger(env: &TestEnv, worker: i64, instance: &str, value: &str) -> i64 {
    let value = env.store.fernet().encrypt_value(value).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) \
             VALUES('proxyrack',?,?,'env','UUID',?,'deploy')",
            rusqlite::params![worker, instance, value],
        )
        .unwrap();
        c.last_insert_rowid()
    })
}

/// Deploys `id` to `worker` through both routes that can send one.
async fn deploy(env: &TestEnv, worker: i64, id: &str, shared_ok: bool) -> [(u16, Value); 2] {
    let (button, one) = call(
        env,
        Method::POST,
        &format!("/api/deploy/proxyrack?worker_id={worker}"),
        json!({"env":{"UUID":id},"allow_shared_identity":shared_ok}),
    )
    .await;
    let (command, two) = call(
        env,
        Method::POST,
        &format!("/api/workers/{worker}/command"),
        json!({"command":"deploy","slug":"proxyrack","allow_shared_identity":shared_ok,
               "spec":{"env":{"UUID":id}}}),
    )
    .await;
    [(button.as_u16(), one), (command.as_u16(), two)]
}

/// Both routes ask, name only box Alpha, never print the id, and send nothing.
fn assert_asks(replies: &[(u16, Value); 2], worker: &Arc<Mutex<FakeWorkerState>>) {
    for (code, reply) in replies {
        assert_eq!(
            (*code, reply["detail"]["error"].as_str()),
            (409, Some("identity_in_use")),
            "{reply}"
        );
        let says = reply["detail"]["message"].as_str().unwrap();
        assert!(says.contains("Alpha") && !says.contains("Beta"), "{says}");
        assert!(!says.to_lowercase().contains(ID), "{says}");
    }
    assert!(worker.lock().unwrap().last_body.is_none());
}

fn assert_deploys(replies: &[(u16, Value); 2]) {
    for (code, reply) in replies {
        assert_eq!(*code, 200, "{reply}");
    }
}

#[tokio::test]
async fn a_deploy_asks_when_the_id_differs_only_in_letter_case() {
    let (env, [one, two], worker) = two_boxes().await;
    ledger(&env, one, "1", ID);
    assert_asks(&deploy(&env, two, &ID.to_uppercase(), false).await, &worker);

    // An answered question deploys, and the other box's id stays as it was typed.
    assert_deploys(&deploy(&env, two, &ID.to_uppercase(), true).await);
    let kept: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT value_encrypted FROM device_identities WHERE worker_id=? AND status='active'",
            [one],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(env.store.fernet().decrypt_value(&kept).unwrap(), ID);
}

/// A box deployed before the list of device ids existed has only its deploy record.
#[tokio::test]
async fn a_deploy_asks_when_only_a_deploy_record_has_the_id() {
    let (env, [one, two], worker) = two_boxes().await;
    record(&env, one, "proxyrack", json!({"env":{"UUID":ID}}));
    assert_eq!(count(&env, "SELECT count(*) FROM device_identities"), 0);
    assert_asks(&deploy(&env, two, ID, false).await, &worker);
}

#[tokio::test]
async fn a_deploy_does_not_ask_about_its_own_box_or_a_deleted_one() {
    let (env, [one, two], _worker) = two_boxes().await;
    ledger(&env, two, "1", ID);
    record(&env, two, "proxyrack", json!({"env":{"UUID":ID}}));
    assert_deploys(&deploy(&env, two, ID, false).await);
    assert_deploys(&deploy(&env, two, &ID.to_uppercase(), false).await);

    let (env, [gone, two], _worker) = two_boxes().await;
    assert_eq!(gone, one);
    ledger(&env, gone, "1", ID);
    record(&env, gone, "proxyrack", json!({"env":{"UUID":ID}}));
    env.store.with_connection(|c| {
        c.execute("DELETE FROM workers WHERE id=?", [gone]).unwrap();
    });
    assert_deploys(&deploy(&env, two, ID, false).await);
}

/// Removes ProxyRack from a box with a copy behind proxy 7. Returns the status of that
/// copy's id, of an unconfirmed deploy's id, and of the same proxy's id on another box,
/// then what "Forget" answers for the first.
async fn after_remove(answer: Value) -> (Vec<String>, u16) {
    let env = setup_server();
    let worker = Router::new().route(
        "/api/containers/proxyrack",
        delete(move || async move { Json(answer) }),
    );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
    let [one, two] = ["Alpha", "Beta"].map(|name| {
        let key = runtime_secret("wk", 88);
        insert_worker(&env.store, name, name, &url, "online", Some(&key), "[]")
    });
    let rows = [
        ledger(&env, one, "p7", ID),
        ledger(&env, one, "u1", "unconfirmed"),
        ledger(&env, two, "p7", "other-box"),
    ];
    let (code, reply) = call(
        &env,
        Method::DELETE,
        &format!("/api/services/proxyrack?worker_id={one}"),
        json!({}),
    )
    .await;
    assert_eq!(code, 200, "{reply}");
    let status = env.store.with_connection(|c| {
        rows.map(|id| {
            c.query_row(
                "SELECT status FROM device_identities WHERE id=?",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        })
    });
    let forget = format!("/api/identities/{}", rows[0]);
    let (code, _) = call(&env, Method::DELETE, &forget, json!({})).await;
    (status.to_vec(), code.as_u16())
}

#[tokio::test]
async fn removing_a_service_frees_the_ids_of_its_proxied_copies() {
    let (status, forget) = after_remove(json!({"status":"removed"})).await;
    assert_eq!(status, ["retired", "active", "active"]);
    assert_eq!(forget, 200);
}

/// The worker could not remove the copy, so it may still run with that id.
#[tokio::test]
async fn a_proxied_copy_that_stayed_keeps_its_id() {
    let answer = json!({"status":"removed","proxied_error":"a proxied copy is still there"});
    let (status, forget) = after_remove(answer).await;
    assert_eq!(status, ["active", "active", "active"]);
    assert_eq!(forget, 409);
}

/// Copy 1 already runs when saving the ids of copy 2 fails, so the answer must not say
/// that nothing was deployed. When copy 1 is the one that fails, it must.
#[tokio::test]
async fn a_later_copy_that_cannot_be_recorded_does_not_deny_the_first() {
    for (copy, says) in [
        (1, "nothing was deployed"),
        (2, "copy 2 and the copies after it were not deployed"),
    ] {
        let (env, [one, _], worker) = two_boxes().await;
        env.store.with_connection(|c| {
            c.execute_batch(&format!(
                "UPDATE workers SET system_info='{{\"docker_available\":true,\"features\":{ALL_WORKER_FEATURES}}}';
                 CREATE TRIGGER refuse_hold BEFORE INSERT ON device_identities
                 WHEN NEW.instance='u{copy}' BEGIN SELECT RAISE(ABORT,'refused'); END;"
            ))
            .unwrap()
        });
        let (code, reply) = call(
            &env,
            Method::POST,
            &format!("/api/deploy/traffmonetizer?worker_id={one}"),
            json!({"env":{"TRAFFMONETIZER_TOKEN":"token","TRAFFMONETIZER_DEVICE_NAME":"my-box"},
                   "instances":2}),
        )
        .await;
        assert_eq!(code, 503, "{reply}");
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.ends_with(&format!("so {says}.")), "{detail}");
        let sent = worker.lock().unwrap().last_body.clone();
        assert_eq!(sent.is_some(), copy == 2, "{sent:?}");
        if let Some(first) = sent {
            assert_eq!(first["env"]["TRAFFMONETIZER_DEVICE_NAME"], "my-box");
        }
    }
}
