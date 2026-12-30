//! A database read that fails answers 500, apart from a read that finds no row.
use super::*;

const TOKEN: &str = "enroll-token-0123456789";
/// An enrollment token is accepted from a client ID of this shape only.
const BOX: &str = "0123456789abcdef0123456789abcdef";

fn heartbeat(cid: &str) -> Value {
    json!({"name": cid, "client_id": cid, "url": "http://10.0.0.9:8081", "containers": []})
}

fn keyed_worker(e: &Env, cid: &str, key: &str) {
    let enc = e.store.fernet().encrypt_value(key).unwrap();
    e.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, client_id, url, key_confirmed, api_key_enc, system_info) \
             VALUES (?1, ?1, '', 1, ?2, '{\"secure_vm\":{}}')",
            [cid, &enc],
        )
        .unwrap();
    });
}

fn enrollment_token(e: &Env) {
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(TOKEN));
    exec(
        &e.store,
        &format!(
            "INSERT INTO enrollment_tokens (token_hash, name, expires_at) \
             VALUES ('{hash}', 'box', datetime('now', '+1 hour'))"
        ),
    );
}

async fn beat(e: &Env, key: &str, cid: &str) -> StatusCode {
    let url = "/api/workers/heartbeat";
    let who = Who::Bearer(key);
    send(&e.app, "POST", url, who, Some(heartbeat(cid)))
        .await
        .status
}

#[tokio::test]
async fn heartbeat_answers_500_when_its_key_lookup_fails() {
    // The table that says whether a token enrolled this worker cannot be read.
    let e = env();
    exec(&e.store, "DROP TABLE enrollment_tokens");
    assert_eq!(beat(&e, FLEET_KEY, "box-1").await, 500);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM workers"), 0);
    assert_eq!(beat(&e, "no-such-key", "box-1").await, 500);

    // The worker's own row cannot be read, for a shared key and for an enrollment token.
    let e = env();
    keyed_worker(&e, BOX, "own-key-1");
    enrollment_token(&e);
    exec(&e.store, "UPDATE workers SET key_confirmed='x'");
    assert_eq!(beat(&e, FLEET_KEY, BOX).await, 500);
    assert_eq!(beat(&e, TOKEN, BOX).await, 500);
    assert_eq!(
        count(
            &e.store,
            "SELECT COUNT(*) FROM enrollment_tokens WHERE used_at IS NULL"
        ),
        1
    );

    // An answered lookup still says 401.
    let e = env();
    keyed_worker(&e, "box-1", "own-key-1");
    assert_eq!(beat(&e, "own-key-1", "box-1").await, 200);
    assert_eq!(beat(&e, FLEET_KEY, "box-1").await, 401);
    assert_eq!(beat(&e, "no-such-key", "box-1").await, 401);
}

#[tokio::test]
async fn retire_answers_500_when_the_worker_row_cannot_be_read() {
    let e = env();
    keyed_worker(&e, "box-1", "own-key-1");
    exec(&e.store, "UPDATE workers SET system_info=x'ff'");
    let r = send(
        &e.app,
        "POST",
        "/api/workers/retire",
        Who::Bearer("own-key-1"),
        Some(json!({"client_id": "box-1"})),
    )
    .await;
    assert_eq!(r.status, 500, "{}", r.text);
}

#[tokio::test]
async fn first_run_pages_need_an_answered_user_count() {
    let e = env();
    exec(&e.store, "ALTER TABLE users RENAME TO users_away");
    for page in ["/login", "/register", "/onboarding"] {
        let r = send(&e.app, "GET", page, Who::Anon, None).await;
        assert_eq!(r.status, 500, "{page}");
    }
}

#[tokio::test]
async fn sign_in_answers_500_when_the_user_row_cannot_be_read() {
    let e = env();
    let sign_in = async |name: &str| {
        let form = format!("username={name}&password=wrong");
        let kind = Some("application/x-www-form-urlencoded");
        let body = Some(form.as_bytes());
        let r = send_full(&e.app, "POST", "/login", Who::Anon, body, kind, &[]).await;
        r.status
    };
    assert_eq!(sign_in("nobody").await, 401);
    exec(&e.store, "ALTER TABLE users RENAME TO users_away");
    assert_eq!(sign_in("nobody").await, 500);
}

#[tokio::test]
async fn the_first_page_answers_500_when_the_users_cannot_be_read() {
    let e = env();
    let page = async || {
        send(&e.app, "GET", "/", Who::Anon, None)
            .await
            .status
            .as_u16()
    };
    assert_eq!(page().await, 303);
    exec(&e.store, "ALTER TABLE users RENAME TO users_away");
    assert_eq!(page().await, 500);
}

/// The password was right and the store fails after it: not a wrong password.
#[test]
fn sign_in_answers_500_when_the_session_cannot_be_written() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            for (change, status) in [
                ("UPDATE users SET role=role", 303),
                ("ALTER TABLE users RENAME TO users_away", 500),
            ] {
                let e = env();
                let name = text(&e.store, "SELECT username FROM users WHERE id=1").unwrap();
                let form = format!("username={name}&password={pw}", pw = "StrongPass123%21");
                let kind = Some("application/x-www-form-urlencoded");
                let body = Some(form.as_bytes());
                let request = send_full(&e.app, "POST", "/login", Who::Anon, body, kind, &[]);
                tokio::pin!(request);
                tokio::select! { biased; _ = &mut request => panic!("expected a bcrypt await"), () = std::future::ready(()) => {} }
                tokio::task::spawn_blocking(|| {}).await.unwrap();
                exec(&e.store, change);
                assert_eq!(request.await.status, status, "{change}");
            }
        });
}
