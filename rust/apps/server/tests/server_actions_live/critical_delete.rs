//! Deleting the data of a service that keeps a node identity: what the worker is asked, what is
//! written down about the outcome, and which refusals of the worker reach the owner.

use super::live_helpers::approval;
use super::scripted_box::{ScriptedBox, scripted_box};
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SET: &str = "/var/lib/mysterium-node=mysterium-data";
const WITH_DATA: &str =
    "/api/remove/mysterium?worker_id=1&delete_volumes=true&allow_delete_critical=true";

async fn delete(bx: &ScriptedBox, path: &str) -> (u16, Value) {
    bx.delete(path, json!({"step_up_password": runtime_pw()}))
        .await
}

fn outcomes(bx: &ScriptedBox) -> Vec<(String, String, i64)> {
    bx.env.store.with_connection(|c| {
        let sql = "SELECT target,outcome,worker_id FROM audit_events \
             WHERE action='delete_critical_volumes' ORDER BY id";
        let mut stmt = c.prepare(sql).unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

fn sent(query: &str) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

#[tokio::test]
async fn the_outcome_of_a_critical_delete_is_written_down() {
    let bx = scripted_box().await;
    let (data, old) = (json!(["mysterium-data"]), json!(["mysterium-old"]));
    for (answer, outcome) in [
        (json!({"deleted_volumes": data}), "deleted"),
        (
            json!({"deleted_volumes": data, "failed_volumes": old}),
            "partial",
        ),
        (
            json!({"deleted_volumes": data, "replaced_volumes": old}),
            "partial",
        ),
        (json!({"deleted_volumes": []}), "none_deleted"),
        (json!({"status": "removed"}), "none_deleted"),
    ] {
        bx.answer(200, answer.clone());
        let (status, body) = delete(&bx, WITH_DATA).await;
        assert_eq!((status, &body), (200, &answer));
        let all = outcomes(&bx);
        let expected = ("mysterium".to_owned(), outcome.to_owned(), 1);
        assert_eq!(all.last(), Some(&expected), "{answer}");
    }
    assert_eq!(outcomes(&bx).len(), 5);

    // A removal that keeps the data is no such event.
    let path = "/api/remove/mysterium?worker_id=1";
    assert_eq!(delete(&bx, path).await.0, 200);
    assert_eq!(outcomes(&bx).len(), 5);
}

#[tokio::test]
async fn the_approval_names_the_box_and_the_reviewed_volumes() {
    let bx = scripted_box().await;
    let set = url::form_urlencoded::byte_serialize(SET.as_bytes()).collect::<String>();
    let digest = hex::encode(Sha256::digest(SET.as_bytes()));
    for (path, reviewed, target) in [
        (
            format!("{WITH_DATA}&critical_set={set}"),
            Some(SET),
            format!("mysterium|box-1|{digest}"),
        ),
        (WITH_DATA.to_owned(), None, "mysterium|box-1".to_owned()),
    ] {
        assert_eq!(delete(&bx, &path).await.0, 200);
        let calls = bx.taken();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.method, Method::DELETE);
        assert_eq!(call.path, "/api/containers/mysterium");
        let query = sent(&call.query);
        assert_eq!(query["delete_volumes"], "true");
        assert_eq!(query["allow_delete_critical"], "true");
        assert_eq!(query.get("critical_set").map(String::as_str), reviewed);
        let claims = approval(call.approval.as_deref().unwrap());
        assert_eq!(claims["a"], "delete-critical-volumes", "{claims}");
        assert_eq!(claims["t"], target, "{claims}");
    }
}

#[tokio::test]
async fn a_set_without_the_choice_to_delete_it_is_not_sent() {
    let bx = scripted_box().await;
    let path = "/api/remove/mysterium?worker_id=1&delete_volumes=true&critical_set=x";
    assert_eq!(delete(&bx, path).await.0, 200);
    let calls = bx.taken();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].query, "delete_volumes=true");
    assert!(calls[0].approval.is_none());
}

#[tokio::test]
async fn an_unfinished_restore_comes_back_with_the_box_it_is_on() {
    let bx = scripted_box().await;
    let refusal = json!({"error": "restore_unfinished", "message": "The data is half there."});
    bx.answer(409, json!({"detail": refusal}));
    let (status, body) = delete(&bx, "/api/remove/mysterium?worker_id=1").await;
    assert_eq!(status, 409, "{body}");
    let mut expected = refusal;
    expected["worker_id"] = json!(1);
    expected["worker_name"] = json!("Box one");
    assert_eq!(body["detail"], expected);
}

#[tokio::test]
async fn clearing_an_unfinished_restore_asks_for_just_that() {
    let bx = scripted_box().await;
    let path = format!("{WITH_DATA}&only_if_restore_unfinished=true");
    let refusal = json!({"error": "restore_cleared", "message": "No restore is left."});
    bx.answer(409, json!({"detail": refusal}));
    let (status, body) = delete(&bx, &path).await;
    assert_eq!((status, &body["detail"]), (409, &refusal));
    let calls = bx.taken();
    assert_eq!(sent(&calls[0].query)["only_if_restore_unfinished"], "true");
    assert!(outcomes(&bx).is_empty());

    // Without the flag the worker is not told.
    assert_eq!(delete(&bx, WITH_DATA).await.0, 200);
    let calls = bx.taken();
    assert!(!calls[0].query.contains("only_if_restore_unfinished"));
}

#[tokio::test]
async fn a_refused_delete_keeps_the_list_to_review() {
    let bx = scripted_box().await;
    let refusal = json!({
        "error": "critical_volume",
        "message": "It holds the node identity.",
        "hint": "Back it up first.",
        "critical_set": SET,
        "blocked": [{
            "volume": "mysterium-data",
            "target": "/var/lib/mysterium-node",
            "holds": "the node identity",
        }],
    });
    bx.answer(409, json!({"detail": refusal}));
    let path = "/api/remove/mysterium?worker_id=1&delete_volumes=true";
    let (status, body) = delete(&bx, path).await;
    assert_eq!((status, &body["detail"]), (409, &refusal));
}

#[tokio::test]
async fn a_box_that_has_not_finished_enrolling_is_not_asked_to_delete_data() {
    let bx = scripted_box().await;
    bx.sql("UPDATE workers SET key_confirmed=0");
    let (status, body) = delete(&bx, WITH_DATA).await;
    assert_eq!(status, 409, "{body}");
    let text = body["detail"].as_str().unwrap();
    assert!(text.contains("has not finished enrolling"), "{text}");
    assert!(bx.taken().is_empty(), "the worker was asked");
    assert!(outcomes(&bx).is_empty());
}
