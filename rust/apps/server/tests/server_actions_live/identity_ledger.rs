//! The device id ledger around a deploy: what is saved before the worker is asked, what
//! each answer leaves of it, and which ids need the owner's yes or password first.

use super::live_helpers::{call, count};
use super::scripted_box::{Row, ScriptedBox, ledger, row, scripted_box};
use super::*;

const NAME: &str = "HONEYGAIN_DEVICE_NAME";
const COMMAND: &str = "/api/workers/1/command";
const DEPLOY: &str = "/api/deploy/honeygain?worker_id=1";
const RACK_DEPLOY: &str = "/api/deploy/proxyrack?worker_id=1";
const CATALOGUE_IMAGE: &str =
    "proxyrack/pop:latest@sha256:7de6719f37b31d5dd354f8cdd3ae601b4ed401832d0935ff460f968e0b6731bc";

fn env_named(name: &str) -> Value {
    json!({"HONEYGAIN_EMAIL": "a@b.invalid", "HONEYGAIN_PASSWORD": "pw", NAME: name})
}

fn raw(slug: &str, image: &str, env: Value) -> Value {
    json!({"command": "deploy", "slug": slug, "spec": {"image": image, "env": env}})
}

/// The same deploy through both routes that send one.
fn both_ways(name: &str) -> [(&'static str, Value); 2] {
    let env = env_named(name);
    [
        (DEPLOY, json!({ "env": env })),
        (COMMAND, raw("honeygain", "honeygain/honeygain:0.9.0", env)),
    ]
}

async fn deploy(bx: &ScriptedBox, name: &str) -> u16 {
    bx.post(DEPLOY, json!({"env": env_named(name)})).await.0
}

fn held(copy: &str, value: &str, holders: i64) -> Row {
    row(copy, NAME, value, "active", holders)
}

#[tokio::test]
async fn a_device_id_is_saved_before_the_worker_is_asked_and_ends_as_one_row() {
    for (path, body) in both_ways("attic") {
        let bx = scripted_box().await;
        let during: Arc<Mutex<Vec<Row>>> = Default::default();
        let seen = during.clone();
        bx.hook(move |store| *seen.lock().unwrap() = ledger(store, "honeygain", 1));
        let (status, answer) = bx.post(path, body).await;
        assert_eq!(status, 200, "{path}: {answer}");
        assert_eq!(*during.lock().unwrap(), [held("u1", "attic", 1)], "{path}");
        assert_eq!(bx.ledger("honeygain"), [held("1", "attic", 1)], "{path}");
    }
}

#[tokio::test]
async fn a_clear_refusal_leaves_no_row_and_a_missing_answer_keeps_the_id() {
    for (path, body) in both_ways("attic") {
        for (status, kept) in [(409, false), (500, false), (504, true), (524, true)] {
            let bx = scripted_box().await;
            bx.answer(status, json!({"detail": "no"}));
            let (got, answer) = bx.post(path, body.clone()).await;
            assert!(got >= 400, "{path} {status}: {answer}");
            let want = if kept {
                vec![held("u1", "attic", 1)]
            } else {
                vec![]
            };
            assert_eq!(bx.ledger("honeygain"), want, "{path} {status}");
        }
    }
}

#[tokio::test]
async fn nothing_is_deployed_when_the_device_id_cannot_be_saved() {
    for (path, body) in both_ways("attic") {
        let bx = scripted_box().await;
        bx.sql(
            "CREATE TRIGGER deny BEFORE INSERT ON device_identities \
             BEGIN SELECT RAISE(ABORT,'disk full');END;",
        );
        let (status, answer) = bx.post(path, body).await;
        assert_eq!(status, 503, "{path}: {answer}");
        assert_eq!(
            answer["detail"],
            "The device ids this deploy sends could not be recorded, so nothing was deployed.",
            "{path}"
        );
        assert!(bx.taken().is_empty(), "{path}: the worker was asked");
    }
}

#[tokio::test]
async fn unanswered_deploys_keep_each_their_own_id_and_count_the_same_one() {
    let bx = scripted_box().await;
    let no_answer = || bx.answer(504, json!({"detail": "no answer"}));
    no_answer();
    assert_eq!(deploy(&bx, "attic").await, 504);
    no_answer();
    assert_eq!(deploy(&bx, "cellar").await, 504);
    let both = [held("u1", "attic", 1), held("u1.2", "cellar", 1)];
    assert_eq!(bx.ledger("honeygain"), both);

    // The same id again: no new row, one more deploy that may still land.
    no_answer();
    assert_eq!(deploy(&bx, "attic").await, 504);
    let twice = [held("u1", "attic", 2), held("u1.2", "cellar", 1)];
    assert_eq!(bx.ledger("honeygain"), twice);

    // An answer ends only its own deploy: the two before it stay open.
    let during: Arc<Mutex<Vec<Row>>> = Default::default();
    let seen = during.clone();
    bx.hook(move |store| *seen.lock().unwrap() = ledger(store, "honeygain", 1));
    assert_eq!(deploy(&bx, "attic").await, 200);
    assert_eq!(during.lock().unwrap()[0], held("u1", "attic", 3));
    let mut after = twice.to_vec();
    after.push(held("1", "attic", 1));
    assert_eq!(bx.ledger("honeygain"), after);
}

/// The owner forgot the first hold, and another deploy took its name for other ids.
#[tokio::test]
async fn an_answer_leaves_a_hold_of_the_same_name_with_other_ids() {
    let bx = scripted_box().await;
    let other = bx.env.store.fernet().encrypt_value("cellar").unwrap();
    bx.hook(move |store| {
        store.with_connection(|c| {
            let sql = "UPDATE device_identities SET value_encrypted=? WHERE instance='u1'";
            assert_eq!(c.execute(sql, [&other]).unwrap(), 1);
        })
    });
    bx.answer(409, json!({"detail": "no"}));
    assert_eq!(deploy(&bx, "attic").await, 409);
    assert_eq!(bx.ledger("honeygain"), [held("u1", "cellar", 1)]);
}

#[tokio::test]
async fn removing_a_service_retires_its_copy_and_keeps_an_unanswered_deploy_held() {
    let bx = scripted_box().await;
    bx.answer(504, json!({"detail": "no answer"}));
    assert_eq!(deploy(&bx, "attic").await, 504);
    assert_eq!(deploy(&bx, "cellar").await, 200);
    let remove = "/api/remove/honeygain?worker_id=1";
    let (status, answer) = call(&bx.env, Method::DELETE, remove, json!({})).await;
    assert_eq!(status, 200, "{answer}");
    let want = [
        held("u1", "attic", 1),
        row("1", NAME, "cellar", "retired", 1),
    ];
    assert_eq!(bx.ledger("honeygain"), want);
}

fn rack(uuid: char) -> Value {
    json!({"UUID": uuid.to_string().repeat(64), "DEVICE_NAME": "rack"})
}

#[tokio::test]
async fn a_raw_deploy_of_a_device_id_to_another_image_needs_the_password() {
    let bx = scripted_box().await;
    let with = |image: &str, password: Option<String>| {
        let mut body = raw("proxyrack", image, rack('a'));
        if let Some(password) = password {
            body["step_up_password"] = json!(password);
        }
        body
    };
    for (password, error) in [
        (None, "step_up_required"),
        (Some("wrong".to_owned()), "step_up_failed"),
    ] {
        let (status, answer) = bx.post(COMMAND, with("mine/pop:1", password)).await;
        assert_eq!(status, 403, "{answer}");
        assert_eq!(answer["detail"]["error"], error);
        assert!(bx.taken().is_empty(), "the worker was asked");
        assert!(bx.ledger("proxyrack").is_empty());
    }
    // The catalogue's image asks nothing.
    let (status, answer) = bx.post(COMMAND, with(CATALOGUE_IMAGE, None)).await;
    assert_eq!(status, 200, "{answer}");
    // With the password it goes, and the image this box then runs asks nothing either.
    let (status, answer) = bx
        .post(COMMAND, with("mine/pop:1", Some(runtime_pw())))
        .await;
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = bx.post(COMMAND, with("mine/pop:1", None)).await;
    assert_eq!(status, 200, "{answer}");
    let images: Vec<_> = bx.taken().iter().map(|c| c.body["image"].clone()).collect();
    assert_eq!(images, [CATALOGUE_IMAGE, "mine/pop:1", "mine/pop:1"]);
}

#[tokio::test]
async fn an_id_another_box_runs_is_deployed_only_after_the_owners_yes() {
    let image = CATALOGUE_IMAGE;
    for (path, body) in [
        (RACK_DEPLOY, json!({"env": rack('a')})),
        (COMMAND, raw("proxyrack", image, rack('a'))),
    ] {
        let bx = scripted_box().await;
        bx.second_box();
        // The same id on this box is a redeploy, not a second device.
        bx.identity("proxyrack", 1, "1", "UUID", &"a".repeat(64));
        let (status, answer) = bx.post(path, body.clone()).await;
        assert_eq!(status, 200, "{path}: {answer}");
        assert_eq!(bx.taken().len(), 1, "{path}");

        bx.identity("proxyrack", 2, "1", "UUID", &"a".repeat(64));
        let (status, answer) = bx.post(path, body.clone()).await;
        assert_eq!(status, 409, "{path}: {answer}");
        assert_eq!(answer["detail"]["error"], "identity_in_use", "{path}");
        let message = answer["detail"]["message"].as_str().unwrap();
        assert!(
            message.contains("is already used on Box two."),
            "{path}: {message}"
        );
        assert!(bx.taken().is_empty(), "{path}: the worker was asked");

        let mut confirmed = body;
        confirmed["allow_shared_identity"] = json!(true);
        let (status, answer) = bx.post(path, confirmed).await;
        assert_eq!(status, 200, "{path}: {answer}");
        assert_eq!(bx.taken().len(), 1, "{path}");
    }
}

async fn listed(bx: &ScriptedBox, path: &str) -> Vec<Value> {
    let (status, list) = call(&bx.env, Method::GET, path, Value::Null).await;
    assert_eq!(status, 200, "{list}");
    list.as_array().unwrap().clone()
}

#[tokio::test]
async fn an_unanswered_deploys_id_can_be_forgotten_only_after_six_hours() {
    let bx = scripted_box().await;
    let id = bx.identity("honeygain", 1, "u1", NAME, "attic");
    let path = format!("/api/identities/{id}");
    for (age, forgettable) in [("-5 hours", false), ("-361 minutes", true)] {
        bx.sql(&format!(
            "UPDATE device_identities SET last_seen=datetime('now','{age}')"
        ));
        let list = listed(&bx, "/api/identities").await;
        assert_eq!(list[0]["pending"], true);
        assert_eq!(list[0]["forgettable"], forgettable, "{age}");
        let (status, answer) = call(&bx.env, Method::DELETE, &path, json!({})).await;
        if forgettable {
            assert_eq!(status, 200, "{answer}");
            assert!(bx.ledger("honeygain").is_empty());
        } else {
            assert_eq!(status, 409, "{answer}");
            let why = answer["detail"].as_str().unwrap();
            assert!(why.contains("may still start"), "{why}");
            assert_eq!(bx.ledger("honeygain").len(), 1);
        }
    }
}

#[tokio::test]
async fn a_device_id_is_shown_only_when_the_audit_row_is_written() {
    let bx = scripted_box().await;
    let id = bx.identity("honeygain", 1, "1", NAME, "attic");
    bx.sql(
        "CREATE TRIGGER deny BEFORE INSERT ON audit_events \
         WHEN NEW.action IN ('identity_reveal','identity_export') \
         BEGIN SELECT RAISE(ABORT,'disk full');END;",
    );
    let reveal = format!("/api/identities/{id}/reveal");
    let password = json!({"step_up_password": runtime_pw()});
    for path in [reveal.as_str(), "/api/identities/export"] {
        let (status, answer) = bx.post(path, password.clone()).await;
        assert_eq!(status, 500, "{path}: {answer}");
        assert!(!answer.to_string().contains("attic"), "{path}: {answer}");
    }
    bx.sql("DROP TRIGGER deny");
    for path in [reveal.as_str(), "/api/identities/export"] {
        let (status, answer) = bx.post(path, password.clone()).await;
        assert_eq!(status, 200, "{path}: {answer}");
        assert!(answer.to_string().contains("attic"), "{path}: {answer}");
    }
}

#[tokio::test]
async fn the_reuse_list_offers_retired_and_typed_ids_and_names_where_they_run() {
    let bx = scripted_box().await;
    bx.second_box();
    let uuid = |c: &str| c.repeat(64);
    let add = |worker, kind: &str, value: &str, source: &str, status: &str| {
        bx.identity_as(
            "proxyrack",
            worker,
            "1",
            kind,
            "UUID",
            value,
            source,
            status,
        );
    };
    add(1, "env", &uuid("a"), "deploy", "retired");
    add(1, "manual", &uuid("b"), "manual", "manual");
    add(1, "env", &uuid("c"), "deploy", "active");
    add(1, "node", &uuid("d"), "node", "retired");
    // Box two runs the retired one now.
    add(2, "env", &uuid("a"), "deploy", "active");

    let offers = |on: i64| format!("/api/identities/reuse/proxyrack?key=UUID&worker_id={on}");
    let mut seen: Vec<_> = listed(&bx, &offers(1))
        .await
        .iter()
        .map(|o| (o["masked"].clone(), o["in_use_on"].clone()))
        .collect();
    seen.sort_by_key(|o| o.0.to_string());
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].0.as_str().unwrap().ends_with("aaaa"), "{seen:?}");
    assert_eq!(seen[0].1, json!(["Box two"]));
    assert!(seen[1].0.as_str().unwrap().ends_with("bbbb"), "{seen:?}");
    assert_eq!(seen[1].1, json!([]));
    // Asked for box two, that box is not "another box".
    let for_two = listed(&bx, &offers(2)).await;
    assert!(for_two.iter().all(|o| o["in_use_on"] == json!([])));
    assert_eq!(count(&bx.env, "SELECT COUNT(*) FROM device_identities"), 5);
}
