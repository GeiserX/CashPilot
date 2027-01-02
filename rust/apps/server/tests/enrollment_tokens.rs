//! One-time enrollment tokens over HTTP: which server a token may enrol, when a lost
//! reply may be asked again, and that no other key or request ever gets that server's key.
mod common;

use std::{
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_enrollment_api::command::{new_token, token_hash};
use cashpilot_store_server::ServerStore;
use common::{TestEnv, count, req, setup_server};
use serde_json::{Value, json};
use tower::ServiceExt;

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TOKENS: &str = "/api/fleet/enrollment-tokens";

fn exec(store: &ServerStore, sql: &str) {
    store.with_connection(|c| c.execute_batch(sql).unwrap());
}

fn make_token(store: &ServerStore, mode: &str) -> String {
    let token = new_token().unwrap();
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, expires_at) \
             VALUES (?1, 'server-b', ?2, datetime('now', '+1 hour'))",
            [token_hash(&token).as_str(), mode],
        )
        .unwrap();
    });
    token
}

fn worker_id(store: &ServerStore, cid: &str) -> i64 {
    store.with_connection(|c| {
        c.query_row("SELECT id FROM workers WHERE client_id = ?1", [cid], |r| {
            r.get(0)
        })
        .unwrap()
    })
}

/// (url, key, confirmed) of the worker that holds `cid` now.
fn stored(store: &ServerStore, cid: &str) -> (String, String, bool) {
    let (url, key, confirmed): (String, String, bool) = store.with_connection(|c| {
        c.query_row(
            "SELECT url, COALESCE(api_key_enc, ''), key_confirmed FROM workers WHERE client_id = ?1",
            [cid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    });
    (url, store.fernet().decrypt_value(&key).unwrap(), confirmed)
}

fn beat_request(bearer: &str, body: Body) -> Request<Body> {
    Request::post("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap()
}

fn beat_body(cid: &str, url: &str) -> String {
    json!({"name": "server-b", "client_id": cid, "url": url, "containers": [], "system_info": {}})
        .to_string()
}

async fn answer(env: &TestEnv, request: Request<Body>) -> (StatusCode, Value) {
    let response = env.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes).into_owned())),
    )
}

async fn beat(env: &TestEnv, bearer: &str, cid: &str) -> (StatusCode, Value) {
    answer(env, beat_request(bearer, Body::from(beat_body(cid, "")))).await
}

/// The key a heartbeat was answered with. The heartbeat must have been accepted.
async fn key_from(env: &TestEnv, bearer: &str, cid: &str) -> String {
    let (status, body) = beat(env, bearer, cid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["worker_key"].as_str().expect("a key").to_owned()
}

async fn refused(env: &TestEnv, bearer: &str, cid: &str, why: &str) {
    let (status, body) = beat(env, bearer, cid).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{why}: {body}");
    assert!(body.get("worker_key").is_none(), "{why}: {body}");
}

#[tokio::test]
async fn a_token_enrols_one_server_and_its_own_key_ends_it() {
    let env = setup_server();
    let token = make_token(&env.store, "managed");
    let key = key_from(&env, &token, A).await;
    assert!(key != token && key != env.fleet_key);
    assert!(stored(&env.store, A).1 == key);
    assert!(!stored(&env.store, A).2, "not confirmed yet");
    assert_eq!(
        env.store
            .get_config(&format!("worker_{A}_upgrade_mode"))
            .unwrap()
            .as_deref(),
        Some("managed")
    );
    // A reply lost on the way does not lock the server out, also after the token's hour.
    assert!(key_from(&env, &token, A).await == key);
    exec(
        &env.store,
        "UPDATE enrollment_tokens SET expires_at = datetime('now', '-1 second')",
    );
    assert!(key_from(&env, &token, A).await == key);
    refused(&env, &token, B, "a second server").await;
    // A server still pending on its own does not get its key from someone else's token.
    let pending = key_from(&env, &env.fleet_key, B).await;
    refused(&env, &token, B, "another pending server").await;
    assert_eq!(stored(&env.store, B).1, pending);

    let (status, body) = beat(&env, &key, A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(stored(&env.store, A).2, "confirmed");
    refused(&env, &token, A, "the key is confirmed").await;
}

#[tokio::test]
async fn an_announce_token_writes_its_mode_too() {
    let env = setup_server();
    let token = make_token(&env.store, "announce");
    key_from(&env, &token, A).await;
    assert_eq!(
        env.store
            .get_config(&format!("worker_{A}_upgrade_mode"))
            .unwrap()
            .as_deref(),
        Some("announce")
    );
}

/// What ends a token that no server has used.
const TOKEN_ENDS: [(&str, &str); 3] = [
    (
        "expired",
        "UPDATE enrollment_tokens SET expires_at = datetime('now', '-1 minute')",
    ),
    (
        "revoked",
        "UPDATE enrollment_tokens SET revoked_at = datetime('now')",
    ),
    ("unknown", "DELETE FROM enrollment_tokens"),
];

/// A report with a token that is over is refused before it is read.
#[tokio::test]
async fn a_token_that_is_over_enrols_nothing() {
    for (why, sql) in TOKEN_ENDS {
        let env = setup_server();
        let token = make_token(&env.store, "announce");
        exec(&env.store, sql);
        let read = Arc::new(AtomicBool::new(false));
        let seen = read.clone();
        let body = Body::new(Slow(
            Some(Box::new(move || seen.store(true, Ordering::SeqCst))),
            Some(beat_body(A, "").into()),
        ));
        let (status, body) = answer(&env, beat_request(&token, body)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{why}: {body}");
        assert!(!read.load(Ordering::SeqCst), "{why}: the report was read");
        assert_eq!(count(&env, "SELECT COUNT(*) FROM workers"), 0, "{why}");
    }
}

/// The token is good when the report starts to arrive, and over when it has arrived.
#[tokio::test]
async fn a_token_that_ends_while_the_report_arrives_enrols_nothing() {
    for (why, sql) in TOKEN_ENDS {
        let env = setup_server();
        let token = make_token(&env.store, "announce");
        let store = env.store.clone();
        let read = Arc::new(AtomicBool::new(false));
        let seen = read.clone();
        let body = Body::new(Slow(
            Some(Box::new(move || {
                exec(&store, sql);
                seen.store(true, Ordering::SeqCst);
            })),
            Some(beat_body(A, "").into()),
        ));
        let (status, body) = answer(&env, beat_request(&token, body)).await;
        assert!(read.load(Ordering::SeqCst), "{why}: refused too early");
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{why}: {body}");
        assert!(body.get("worker_key").is_none(), "{why}: {body}");
        assert_eq!(count(&env, "SELECT COUNT(*) FROM workers"), 0, "{why}");
    }
}

#[tokio::test]
async fn a_lost_reply_is_not_repeated_past_the_window_or_after_removal() {
    let env = setup_server();
    let token = make_token(&env.store, "announce");
    key_from(&env, &token, A).await;
    exec(
        &env.store,
        "UPDATE workers SET key_issued_at = datetime('now', '-25 hours')",
    );
    refused(&env, &token, A, "past the window").await;

    let env = setup_server();
    let token = make_token(&env.store, "announce");
    key_from(&env, &token, A).await;
    assert!(
        env.store
            .delete_worker_tx(worker_id(&env.store, A))
            .unwrap()
    );
    refused(&env, &token, A, "the worker was removed").await;
    assert_eq!(count(&env, "SELECT COUNT(*) FROM workers"), 0);
}

#[tokio::test]
async fn a_token_never_takes_over_a_worker_and_stays_unused() {
    let env = setup_server();
    exec(
        &env.store,
        &format!("INSERT INTO workers (client_id, name) VALUES ('{A}', 'old')"),
    );
    let token = make_token(&env.store, "announce");
    refused(&env, &token, A, "the worker exists").await;
    for cid in ["server", "server-b", &A.to_uppercase(), "1", ""] {
        refused(&env, &token, cid, cid).await;
    }
    assert_eq!(
        count(
            &env,
            "SELECT COUNT(*) FROM enrollment_tokens WHERE used_at IS NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &env,
            "SELECT COUNT(*) FROM workers WHERE api_key_enc IS NULL AND name = 'old'"
        ),
        1
    );
    // The owner can still give it to the right server.
    key_from(&env, &token, B).await;
}

#[tokio::test]
async fn the_shared_key_never_gets_the_key_of_a_token_server() {
    let env = setup_server();
    let token = make_token(&env.store, "announce");
    let key = key_from(&env, &token, A).await;
    refused(&env, &env.fleet_key, A, "pending").await;
    beat(&env, &key, A).await;
    refused(&env, &env.fleet_key, A, "confirmed").await;
    // The dashboard can lose a stored key, for example after a new encryption key.
    exec(&env.store, "UPDATE workers SET api_key_enc = NULL");
    refused(&env, &env.fleet_key, A, "its stored key is gone").await;

    // A worker the shared key enrolled gets its key again, and a new one when it is gone.
    let first = key_from(&env, &env.fleet_key, B).await;
    assert!(key_from(&env, &env.fleet_key, B).await == first);
    beat(&env, &first, B).await;
    exec(&env.store, "UPDATE workers SET api_key_enc = NULL");
    assert!(key_from(&env, &env.fleet_key, B).await != first);
}

#[tokio::test]
async fn a_removed_server_starts_again_with_the_shared_key() {
    let env = setup_server();
    let token = make_token(&env.store, "managed");
    let key = key_from(&env, &token, A).await;
    beat(&env, &key, A).await;
    assert!(
        env.store
            .delete_worker_tx(worker_id(&env.store, A))
            .unwrap()
    );
    let later = key_from(&env, &env.fleet_key, A).await;
    assert!(later != key);
    assert_eq!(
        key_from(&env, &env.fleet_key, A).await,
        later,
        "a lost reply"
    );
    refused(&env, &token, A, "the old token").await;
    // Managed updates are a permission the owner gave that server. Removal takes it back.
    assert_eq!(
        env.store
            .get_config(&format!("worker_{A}_upgrade_mode"))
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn an_own_key_that_looks_like_a_token_still_confirms_its_worker() {
    let env = setup_server();
    let own = format!("cpe_{}", "y".repeat(40));
    exec(
        &env.store,
        &format!(
            "INSERT INTO workers (client_id, name, api_key_enc, key_issued_at) \
             VALUES ('{A}', 'w', '{}', datetime('now'))",
            env.store.fernet().encrypt_value(&own).unwrap()
        ),
    );
    let (status, body) = beat(&env, &own, A).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(stored(&env.store, A).2);
}

type Meanwhile = Box<dyn FnOnce() + Send>;

/// A request body that lets something else happen before its bytes arrive. The server has
/// then checked the key of the request, and has written nothing yet.
struct Slow(Option<Meanwhile>, Option<Bytes>);

impl hyper::body::Body for Slow {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
        if let Some(meanwhile) = self.0.take() {
            meanwhile();
        }
        Poll::Ready(self.1.take().map(|b| Ok(hyper::body::Frame::data(b))))
    }
}

/// Remove the worker that holds `A`, if any, and let a token enrol `A` again.
fn replace(store: &Arc<ServerStore>) -> Meanwhile {
    let store = store.clone();
    Box::new(move || {
        let old: Option<i64> = store.with_connection(|c| {
            c.query_row(
                "SELECT MAX(id) FROM workers WHERE client_id = ?1",
                [A],
                |r| r.get(0),
            )
            .unwrap()
        });
        if let Some(old) = old {
            assert!(store.delete_worker_tx(old).unwrap());
        }
        let key = store.fernet().encrypt_value("replacement-key").unwrap();
        exec(
            &store,
            &format!(
                "INSERT INTO enrollment_tokens (token_hash, name, expires_at, used_at, client_id) \
                 VALUES ('replacement', 'b', datetime('now', '+1 hour'), datetime('now'), '{A}'); \
                 INSERT INTO workers (client_id, name, url, api_key_enc, key_issued_at) \
                 VALUES ('{A}', 'b', 'http://192.168.1.22:8081', '{key}', datetime('now'))"
            ),
        );
    })
}

#[tokio::test]
async fn a_late_heartbeat_never_touches_the_server_that_replaced_it() {
    for who in [
        "own key",
        "shared key, pending",
        "shared key, first contact",
    ] {
        let env = setup_server();
        let bearer = match who {
            "own key" => key_from(&env, &env.fleet_key, A).await,
            "shared key, pending" => {
                key_from(&env, &env.fleet_key, A).await;
                env.fleet_key.clone()
            }
            _ => env.fleet_key.clone(),
        };
        let body = Body::new(Slow(
            Some(replace(&env.store)),
            Some(beat_body(A, "http://192.168.1.99:8081").into()),
        ));
        let (status, body) = answer(&env, beat_request(&bearer, body)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{who}: {body}");
        // This text comes after the key was accepted, so the change came in between.
        assert_eq!(
            body,
            json!({"detail": "Invalid or missing per-worker key"}),
            "{who}"
        );
        assert_eq!(
            stored(&env.store, A),
            (
                "http://192.168.1.22:8081".to_owned(),
                "replacement-key".to_owned(),
                false
            ),
            "{who}"
        );
    }
}

#[tokio::test]
async fn a_failed_removal_leaves_the_worker_and_its_token_as_they_were() {
    let env = setup_server();
    let token = make_token(&env.store, "announce");
    key_from(&env, &token, A).await;
    let id = worker_id(&env.store, A);
    exec(
        &env.store,
        &format!(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (1, {id}, 'x'); \
             CREATE TRIGGER stop_it BEFORE DELETE ON proxied_copies \
             BEGIN SELECT RAISE(ABORT, 'stopped'); END"
        ),
    );
    assert!(env.store.delete_worker_tx(id).is_err());
    // A later write on the same connection would save what the removal left behind.
    env.store.set_config("power_currency", "EUR").unwrap();
    assert_eq!(worker_id(&env.store, A), id);
    refused(&env, &env.fleet_key, A, "still enrolled by its token").await;
}

fn new_box(mode: &str) -> Value {
    json!({
        "name": "server-b",
        "ui_url": "http://192.168.1.10:8080",
        "address": "192.168.1.20",
        "upgrade_mode": mode,
    })
}

async fn create(env: &TestEnv, cookie: &str, mode: &str) -> (StatusCode, Value) {
    answer(env, req(Method::POST, TOKENS, cookie, Some(new_box(mode)))).await
}

#[tokio::test]
async fn the_owner_gets_the_token_once_with_its_command() {
    for (mode, managed) in [("managed", true), ("announce", false)] {
        let env = setup_server();
        let (status, made) = create(&env, &env.owner_cookie, mode).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let token = made["token"].as_str().unwrap();
        let command = made["command"].as_str().unwrap();
        assert!(token.starts_with("cpe_") && made["state"] == "live");
        assert!(command.contains(&format!("\nCASHPILOT_ENROLL_TOKEN={token}\n")));
        assert_eq!(command.contains("CASHPILOT_COMPOSE_DIR"), managed, "{mode}");

        let one = format!("{TOKENS}/{}", made["id"]);
        for path in [TOKENS, &one] {
            let (_, seen) = answer(&env, req(Method::GET, path, &env.owner_cookie, None)).await;
            assert!(!seen.to_string().contains(token), "{path} shows the token");
        }
        // Only its hash is stored, in no column and no audit row in clear.
        let hash = token_hash(token);
        assert_eq!(
            count(
                &env,
                &format!("SELECT COUNT(*) FROM enrollment_tokens WHERE token_hash = '{hash}'")
            ),
            1
        );
        assert_eq!(
            count(
                &env,
                &format!(
                    "SELECT (SELECT COUNT(*) FROM enrollment_tokens WHERE instr(token_hash || name, '{token}')) \
                     + (SELECT COUNT(*) FROM audit_events WHERE instr(target || detail, '{token}')) \
                     + (SELECT COUNT(*) FROM config WHERE instr(value, '{token}'))"
                )
            ),
            0
        );
        assert_eq!(
            count(
                &env,
                "SELECT COUNT(*) FROM audit_events WHERE action = 'enroll_token_create'"
            ),
            1
        );
    }
}

#[tokio::test]
async fn only_the_owner_makes_a_token_or_sees_the_form() {
    let env = setup_server();
    for (cookie, owner) in [
        (&env.owner_cookie, true),
        (&env.writer_cookie, false),
        (&env.viewer_cookie, false),
    ] {
        let (status, page) = answer(&env, req(Method::GET, "/fleet", cookie, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            page.as_str().unwrap().contains(r#"id="enroll-form""#),
            owner
        );
        let (status, body) = create(&env, cookie, "announce").await;
        let expected = if owner {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(status, expected, "{body}");
    }
    assert_eq!(count(&env, "SELECT COUNT(*) FROM enrollment_tokens"), 1);
}

#[tokio::test]
async fn expired_tokens_do_not_count_against_the_limit() {
    let env = setup_server();
    for _ in 0..20 {
        make_token(&env.store, "announce");
    }
    assert_eq!(
        create(&env, &env.owner_cookie, "announce").await.0,
        StatusCode::CONFLICT
    );
    exec(
        &env.store,
        "UPDATE enrollment_tokens SET expires_at = datetime('now', '-1 second')",
    );
    assert_eq!(
        create(&env, &env.owner_cookie, "announce").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_token_without_an_audit_row_is_not_given_out() {
    let env = setup_server();
    let (_, made) = create(&env, &env.owner_cookie, "announce").await;
    exec(
        &env.store,
        "CREATE TRIGGER no_audit BEFORE INSERT ON audit_events \
         BEGIN SELECT RAISE(ABORT, 'disk'); END",
    );
    let (status, body) = create(&env, &env.owner_cookie, "announce").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.to_string().contains("cpe_"));
    assert_eq!(
        count(
            &env,
            "SELECT COUNT(*) FROM enrollment_tokens WHERE revoked_at IS NULL"
        ),
        1,
        "only the first token is left"
    );

    // A revoke has already happened when its audit row fails: saying it failed would be false.
    let one = format!("{TOKENS}/{}", made["id"]);
    let (status, body) = answer(&env, req(Method::DELETE, &one, &env.owner_cookie, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    refused(&env, made["token"].as_str().unwrap(), A, "revoked").await;
}

#[tokio::test]
async fn the_status_of_a_token_follows_its_server() {
    let env = setup_server();
    let (_, made) = create(&env, &env.owner_cookie, "announce").await;
    let one = format!("{TOKENS}/{}?probe=1", made["id"]);
    let view = async || {
        answer(&env, req(Method::GET, &one, &env.owner_cookie, None))
            .await
            .1
    };
    assert!(view().await["worker"].is_null());

    let key = key_from(&env, made["token"].as_str().unwrap(), A).await;
    let pending = view().await;
    assert_eq!(pending["state"], "used");
    assert_eq!(pending["worker"]["enrollment"], "pending");
    // No call to the worker, and no verdict, before its key is confirmed.
    assert!(pending["worker"].get("reachable").is_none(), "{pending}");

    beat(&env, &key, A).await;
    assert_eq!(view().await["worker"]["enrollment"], "confirmed");
}
