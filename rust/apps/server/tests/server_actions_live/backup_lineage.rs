//! An exported backup names the node it came from, so that the same node identity is found
//! again after it moved to another box.

use super::scripted_box::{ScriptedBox, scripted_box};
use super::*;

/// A box that runs the node, with this history of backup files: (box, name).
async fn node(history: &[(i64, &str)]) -> ScriptedBox {
    let bx = scripted_box().await;
    bx.second_box();
    bx.sql(
        r#"UPDATE workers SET containers='[{"slug":"mysterium","status":"running"}]',
           system_info='{"features":["state_backup"]}' WHERE id=1"#,
    );
    for (worker, name) in history {
        bx.identity_as(
            "mysterium",
            *worker,
            "1",
            "backup",
            name,
            "file",
            "restore",
            "active",
        );
    }
    bx
}

/// Exports the node of box 1 and returns the name its file got.
async fn export(bx: &ScriptedBox, state_id: Option<&str>) -> String {
    let mut answer = json!({"bundle_b64": "QUJD"});
    if let Some(id) = state_id {
        answer["state_id"] = json!(id);
    }
    bx.answer(200, answer);
    let pw = runtime_pw();
    let body = json!({"worker_id": 1, "passphrase": pw, "passphrase_repeat": pw});
    let (status, body) = bx
        .post("/api/payout-registry/mysterium/backup-export", body)
        .await;
    assert_eq!(status, 200, "{body}");
    bx.env.store.with_connection(|c| {
        let sql = "SELECT name FROM device_identities \
             WHERE kind='backup' AND source='export' ORDER BY id DESC LIMIT 1";
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    })
}

#[tokio::test]
async fn a_node_that_moved_keeps_its_first_origin() {
    for (case, history, state_id, name) in [
        (
            "restored here",
            vec![
                (2, "state:2:first state:2:first"),
                (1, "state:2:first state:1:here"),
            ],
            Some("here"),
            "state:2:first state:1:here",
        ),
        (
            "moved away and back",
            vec![
                (1, "state:1:first state:1:first"),
                (2, "state:1:first state:2:away"),
                (1, "state:1:first state:1:back"),
            ],
            Some("back"),
            "state:1:first state:1:back",
        ),
        (
            "the restore did not say which volume it filled",
            vec![(1, "state:2:first")],
            Some("here"),
            "state:2:first state:1:here",
        ),
        (
            "the export does not say which volume it read",
            vec![
                (1, "state:1:older state:1:older"),
                (1, "state:2:first state:1:here"),
                (2, "state:2:other state:2:other"),
            ],
            None,
            "state:2:first",
        ),
        (
            "a fresh volume is another node",
            vec![(1, "state:1:first state:1:first")],
            Some("fresh"),
            "state:1:fresh state:1:fresh",
        ),
    ] {
        let bx = node(&history).await;
        assert_eq!(export(&bx, state_id).await, name, "{case}");
    }
}

#[tokio::test]
async fn a_first_export_that_names_no_volume_is_linked_to_the_next_one() {
    let bx = node(&[]).await;
    let first = export(&bx, None).await;
    let salt = first.strip_prefix("state:1:file:").unwrap();
    assert!(
        salt.len() == 16 && salt.bytes().all(|b| b.is_ascii_hexdigit()),
        "{first}"
    );
    assert_eq!(
        export(&bx, Some("here")).await,
        format!("{first} state:1:here")
    );
    // The link holds for the exports after it.
    assert_eq!(
        export(&bx, Some("here")).await,
        format!("{first} state:1:here")
    );
}
