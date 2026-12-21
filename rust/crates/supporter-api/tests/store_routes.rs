use std::collections::BTreeMap;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cashpilot_store_server::{OpenOptions, ServerStore};
use cashpilot_supporter_api::{Caller, routes_with_store_and_keys, verify};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use tower::ServiceExt;

fn encode_base32_nopad(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;
    for &byte in data {
        buf = (buf << 8) | byte as u64;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

fn issue_test_key(payload_json: &str) -> (String, BTreeMap<String, String>) {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let sig = kp.sign(payload_json.as_bytes());
    let mut blob = payload_json.as_bytes().to_vec();
    blob.extend_from_slice(sig.as_ref());
    let key = format!("CPC1{}", encode_base32_nopad(&blob));
    let mut keys = BTreeMap::new();
    keys.insert("k1".to_owned(), STANDARD.encode(kp.public_key().as_ref()));
    (key, keys)
}

async fn send(app: &axum::Router, method: &str, body: &str, expected: StatusCode) -> Value {
    let mut req = Request::builder()
        .method(method)
        .uri("/api/supporter-key")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    req.extensions_mut().insert(Caller {
        uid: 1,
        username: "owner".to_owned(),
        role: "owner".to_owned(),
    });
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), expected);
    let bytes = to_bytes(resp.into_body(), 1024 * 64).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn supporter_key_round_trips_through_server_store_with_ed25519() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    let (raw_key, keys) =
        issue_test_key(r#"{"v":1,"kid":"k1","iat":"2026-12-01","name":"  Alice\u202E  "}"#);
    // Add lowercase, dashes, spaces, and newlines to prove normalization parity.
    let pasted = format!(
        "  {}-{}\n{}  ",
        raw_key[..8].to_lowercase(),
        &raw_key[8..16],
        &raw_key[16..]
    );
    let app = routes_with_store_and_keys(store.clone(), keys.clone());

    // Initially empty.
    let initial = send(&app, "GET", "", StatusCode::OK).await;
    assert_eq!(
        initial,
        json!({"supporter": false, "name": null, "issued": null, "stored": false})
    );

    // Bad key is rejected with 400 and never persisted.
    let bad = send(
        &app,
        "PUT",
        r#"{"key":"CPC1INVALID"}"#,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        bad["detail"]
            .as_str()
            .unwrap()
            .contains("not a valid supporter key")
    );
    assert!(store.get_supporter_key().unwrap().is_none());

    // Valid pasted key is verified, normalized, encrypted in store, and returned as view.
    let saved = send(
        &app,
        "PUT",
        &json!({"key": pasted}).to_string(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        saved,
        json!({"supporter": true, "name": "Alice", "issued": "2026-12-01", "stored": true})
    );
    assert_eq!(
        store.get_supporter_key().unwrap().as_deref(),
        Some(raw_key.as_str())
    );

    // GET reads back from ServerStore.
    let fetched = send(&app, "GET", "", StatusCode::OK).await;
    assert_eq!(fetched, saved);

    // If a stored key fails verification (e.g. rotated/stale key), stored stays true and supporter false.
    let other_app = routes_with_store_and_keys(store.clone(), BTreeMap::new());
    let stale = send(&other_app, "GET", "", StatusCode::OK).await;
    assert_eq!(
        stale,
        json!({"supporter": false, "name": null, "issued": null, "stored": true})
    );

    // DELETE clears the key from ServerStore.
    let deleted = send(&app, "DELETE", "", StatusCode::OK).await;
    assert_eq!(
        deleted,
        json!({"supporter": false, "name": null, "issued": null, "stored": false})
    );
    assert!(store.get_supporter_key().unwrap().is_none());

    // Extra JSON keys on PUT are ignored as in 3.x (`body.get("key")`), and audit_events are recorded.
    let saved_extra = send(
        &app,
        "PUT",
        &json!({"key": raw_key, "extra": "ignored"}).to_string(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(saved_extra["supporter"], json!(true));
    let audit_rows: Vec<(String, String, i64)> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT action, actor, actor_uid FROM audit_events WHERE target = 'supporter_key' ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    });
    assert_eq!(
        audit_rows,
        vec![
            ("supporter_key_saved".to_owned(), "owner".to_owned(), 1),
            ("supporter_key_removed".to_owned(), "owner".to_owned(), 1),
            ("supporter_key_saved".to_owned(), "owner".to_owned(), 1),
        ]
    );
}

#[tokio::test]
async fn audit_failure_does_not_undo_a_committed_supporter_key_change() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let (raw_key, keys) = issue_test_key(r#"{"v":1,"kid":"k1","iat":"2026-12-01","name":"Alice"}"#);
    store
        .with_connection_mut(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER block_supporter_audit BEFORE INSERT ON audit_events BEGIN SELECT RAISE(FAIL, 'audit blocked'); END;",
            )
        })
        .unwrap();
    let app = routes_with_store_and_keys(store.clone(), keys);
    let saved = send(
        &app,
        "PUT",
        &json!({"key": raw_key}).to_string(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(saved["supporter"], json!(true));
    assert!(store.get_supporter_key().unwrap().is_some());
    let count: i64 = store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE target = 'supporter_key'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(count, 0);
}

#[tokio::test]
async fn delete_body_is_ignored_like_fastapi() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let app = routes_with_store_and_keys(store, BTreeMap::new());
    let body = send(&app, "DELETE", r#"{"ignored":true}"#, StatusCode::OK).await;
    assert_eq!(body["stored"], json!(false));
}

#[test]
fn verify_rejects_duplicate_json_keys_and_non_integer_version() {
    let (dup_key, dup_keys) = issue_test_key(r#"{"v":1,"v":1,"kid":"k1","iat":"2026-12-01"}"#);
    let dup_refs: BTreeMap<&str, &str> = dup_keys
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert!(verify::verify_with_keys(&dup_key, &dup_refs).is_none());

    let (bool_v_key, bool_keys) = issue_test_key(r#"{"v":true,"kid":"k1","iat":"2026-12-01"}"#);
    let bool_refs: BTreeMap<&str, &str> = bool_keys
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert!(verify::verify_with_keys(&bool_v_key, &bool_refs).is_none());
}
