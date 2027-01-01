//! Changing a password: how tries are counted and when the signed-in owner confirms.
use super::*;

const RIGHT: &str = "StrongPass123!";

async fn post(e: &Env, uri: &str, who: Who<'_>, body: Value) -> Reply {
    send(&e.app, "POST", uri, who, Some(body)).await
}

#[tokio::test]
async fn own_password_change_counts_wrong_tries() {
    let e = env();
    let url = "/api/users/me/password";
    let try_with = |current: &'static str| json!({"current_password": current, "new_password": "NewPassword123!"});
    let who = Who::Cookie(&e.viewer);

    // The right password starts the count again, even when the new one is refused.
    for _ in 0..4 {
        assert_eq!(post(&e, url, who, try_with("wrong")).await.status, 403);
    }
    let short = json!({"current_password": RIGHT, "new_password": "short"});
    assert_eq!(post(&e, url, who, short).await.status, 400);

    for n in 0..5 {
        let r = post(&e, url, who, try_with("wrong")).await;
        assert_eq!(r.status, 403, "try {n}");
        assert_eq!(r.json(), detail("Current password is incorrect"));
    }
    let r = post(&e, url, who, try_with(RIGHT)).await;
    assert_eq!(r.status, 429, "{}", r.text);
    assert!(r.retry_after.is_some_and(|s| s > 0));
    assert_eq!(
        r.json(),
        detail("Too many login attempts. Try again in a few minutes.")
    );

    // Another account still has its own tries.
    let r = post(&e, url, Who::Cookie(&e.writer), try_with(RIGHT)).await;
    assert_eq!(r.status, 200, "{}", r.text);
}

/// All password confirmations of one account share one count.
#[tokio::test]
async fn own_password_change_shares_the_confirmation_count() {
    let e = env();
    for _ in 0..5 {
        let body = json!({"current_password": "wrong", "new_password": "NewPassword123!"});
        let r = post(&e, "/api/users/me/password", Who::Cookie(&e.owner), body).await;
        assert_eq!(r.status, 403);
    }
    let r = post(
        &e,
        "/api/identities/export",
        Who::Cookie(&e.owner),
        json!({"step_up_password": RIGHT}),
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.text);
}

fn hash_of(e: &Env, id: i64) -> Option<String> {
    text(
        &e.store,
        &format!("SELECT password FROM users WHERE id={id}"),
    )
}

fn role_of(e: &Env, id: i64) -> Option<String> {
    text(&e.store, &format!("SELECT role FROM users WHERE id={id}"))
}

fn error_of(r: &Reply) -> Value {
    r.json()["detail"]["error"].clone()
}

#[tokio::test]
async fn an_owner_password_needs_the_signed_in_owners_password() {
    for id in [1, 2] {
        let e = env();
        exec(&e.store, "UPDATE users SET role='owner' WHERE id=2");
        let url = format!("/api/users/{id}/password");
        let who = Who::Cookie(&e.owner);
        let before = hash_of(&e, id);

        for missing in [json!(null), json!(""), json!(7)] {
            let body = json!({"new_password": "NewPassword123!", "step_up_password": missing});
            let r = post(&e, &url, who, body).await;
            assert_eq!(r.status, 403, "user {id}: {}", r.text);
            assert_eq!(
                r.json()["detail"],
                json!({"error": "step_up_required", "message": "Enter your password to continue."})
            );
        }
        let body = json!({"new_password": "NewPassword123!", "step_up_password": "wrong"});
        let r = post(&e, &url, who, body).await;
        assert_eq!(
            (r.status.as_u16(), error_of(&r)),
            (403, json!("step_up_failed"))
        );
        assert_eq!(hash_of(&e, id), before);

        let body = json!({"new_password": "NewPassword123!", "step_up_password": RIGHT});
        let r = post(&e, &url, who, body).await;
        assert_eq!(r.status, 200, "user {id}: {}", r.text);
        assert_ne!(hash_of(&e, id), before);
        assert_eq!(
            text(
                &e.store,
                "SELECT group_concat(outcome) FROM audit_events WHERE action='set-owner-password'"
            )
            .as_deref(),
            Some("failed,confirmed")
        );
    }
}

#[tokio::test]
async fn making_somebody_an_owner_needs_the_signed_in_owners_password() {
    let e = env();
    let who = Who::Cookie(&e.owner);
    let patch = |id: i64, body: Value| {
        let (app, owner) = (e.app.clone(), e.owner.clone());
        async move {
            let url = format!("/api/users/{id}");
            send(&app, "PATCH", &url, Who::Cookie(&owner), Some(body)).await
        }
    };

    let r = patch(2, json!({"role": "owner"})).await;
    assert_eq!(
        (r.status.as_u16(), error_of(&r)),
        (403, json!("step_up_required"))
    );
    let r = patch(2, json!({"role": "owner", "step_up_password": "wrong"})).await;
    assert_eq!(
        (r.status.as_u16(), error_of(&r)),
        (403, json!("step_up_failed"))
    );
    assert_eq!(role_of(&e, 2).as_deref(), Some("writer"));
    assert_eq!(patch(99, json!({"role": "owner"})).await.status, 404);

    let r = patch(2, json!({"role": "owner", "step_up_password": RIGHT})).await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(role_of(&e, 2).as_deref(), Some("owner"));

    // Every other change stays as it was.
    assert_eq!(patch(3, json!({"role": "writer"})).await.status, 200);
    let body = json!({"new_password": "NewPassword123!"});
    assert_eq!(
        post(&e, "/api/users/3/password", who, body).await.status,
        200
    );

    // The admin key can still do neither.
    let admin = Who::Bearer(ADMIN_KEY);
    let body = json!({"role": "owner", "step_up_password": RIGHT});
    let r = send(&e.app, "PATCH", "/api/users/3", admin, Some(body)).await;
    assert_eq!(r.status, 403);
    assert!(r.json()["detail"].is_string(), "{}", r.text);
    let body = json!({"new_password": "NewPassword123!", "step_up_password": RIGHT});
    let r = post(&e, "/api/users/1/password", admin, body).await;
    assert_eq!(r.status, 403);
    assert!(r.json()["detail"].is_string(), "{}", r.text);
}

#[tokio::test]
async fn confirming_answers_500_when_the_stored_password_cannot_be_read() {
    let e = env();
    exec(&e.store, "UPDATE users SET password=x'ff' WHERE id=1");
    let body = json!({"role": "owner", "step_up_password": RIGHT});
    let who = Who::Cookie(&e.owner);
    let r = send(&e.app, "PATCH", "/api/users/2", who, Some(body)).await;
    assert_eq!(r.status, 500, "{}", r.text);
    assert_eq!(role_of(&e, 2).as_deref(), Some("writer"));
}

/// The session ends, or the target becomes an owner, while a password is checked.
#[test]
fn account_changes_while_a_password_is_checked_are_seen() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let change = "UPDATE users SET role='viewer' WHERE id=1";
            let body = json!({"role": "owner", "step_up_password": RIGHT});
            let (e, r) = change_during("PATCH", "/api/users/2", body, change).await;
            assert_eq!(r.status, 401, "{}", r.text);
            assert_eq!(r.challenge.as_deref(), Some("Bearer"));
            assert_eq!(role_of(&e, 2).as_deref(), Some("writer"));

            let change = "UPDATE users SET role='owner' WHERE id=2";
            let body = json!({"new_password": "NewPassword123!"});
            let (e, r) = change_during("POST", "/api/users/2/password", body, change).await;
            assert_eq!(
                (r.status.as_u16(), error_of(&r)),
                (403, json!("step_up_required"))
            );
            assert_eq!(hash_of(&e, 2), hash_of(&e, 3));

            // A sign-out while the own password is checked: no new password, no new session.
            let own = "/api/users/me/password";
            let body = json!({"current_password": RIGHT, "new_password": "NewPassword123!"});
            let change = "INSERT INTO session_revocations (user_id, revoked_before) \
                          VALUES (1, CAST(strftime('%s','now') AS REAL) + 5)";
            let (e, r) = change_during("POST", own, body.clone(), change).await;
            assert_eq!(r.status, 401, "{}", r.text);
            assert_eq!(hash_of(&e, 1), hash_of(&e, 2));
            let change = "UPDATE users SET role=role";
            let (e, r) = change_during("POST", own, body, change).await;
            assert_eq!(r.status, 200, "{}", r.text);
            assert_ne!(hash_of(&e, 1), hash_of(&e, 2));
        });
}

async fn change_during(method: &str, url: &str, body: Value, change: &str) -> (Env, Reply) {
    let e = env();
    let r = {
        let request = send(&e.app, method, url, Who::Cookie(&e.owner), Some(body));
        tokio::pin!(request);
        tokio::select! { biased; _ = &mut request => panic!("expected a bcrypt await"), () = std::future::ready(()) => {} }
        tokio::task::spawn_blocking(|| {}).await.unwrap();
        exec(&e.store, change);
        request.await
    };
    (e, r)
}

async fn page_and_api(e: &Env, cookie: &str) -> (u16, u16) {
    let who = Who::Cookie(cookie);
    let page = send(&e.app, "GET", "/", who, None).await;
    let api = send(&e.app, "GET", "/api/preferences", who, None).await;
    (page.status.as_u16(), api.status.as_u16())
}

#[tokio::test]
async fn a_password_reset_ends_only_that_persons_open_sessions() {
    for by_command in [true, false] {
        let e = env();
        for cookie in [&e.owner, &e.writer, &e.viewer] {
            assert_eq!(page_and_api(&e, cookie).await, (200, 200));
        }
        if by_command {
            let (code, said) = users_command(&e, "reset-password writer");
            assert_eq!(code, 0, "{said}");
        } else {
            let body = json!({"new_password": "NewPassword123!"});
            let r = post(&e, "/api/users/2/password", Who::Cookie(&e.owner), body).await;
            assert_eq!(r.status, 200, "{}", r.text);
        }
        assert_eq!(
            page_and_api(&e, &e.writer).await,
            (303, 401),
            "by command: {by_command}"
        );
        for cookie in [&e.owner, &e.viewer] {
            assert_eq!(page_and_api(&e, cookie).await, (200, 200));
        }
    }
}

/// A cutoff that cannot be read never lets a session in.
#[tokio::test]
async fn an_unreadable_cutoff_refuses_the_session() {
    let e = env();
    exec(
        &e.store,
        "UPDATE users SET password_changed_at='garbage' WHERE id=2",
    );
    assert_eq!(page_and_api(&e, &e.writer).await, (500, 500));
    let login = send(&e.app, "GET", "/login", Who::Cookie(&e.writer), None).await;
    assert_eq!(login.status, 200);
    assert_eq!(page_and_api(&e, &e.owner).await, (200, 200));
}

/// Runs `cashpilot users ...` in its own process beside the server, as the console does.
fn users_command(e: &Env, args: &str) -> (u8, String) {
    let dir = e._dir.path().to_string_lossy().into_owned();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cashpilot_server::users_cli::run_with_io(
        &cashpilot_config::Env::from_pairs([("CASHPILOT_DATA_DIR", dir)]),
        &args.split(' ').map(str::to_owned).collect::<Vec<_>>(),
        std::time::Duration::from_secs(5),
        &mut out,
        &mut err,
    );
    out.append(&mut err);
    (code, String::from_utf8(out).unwrap())
}

/// Someone who lost the password sees this page only, so each command on it must work.
#[tokio::test]
async fn the_sign_in_page_names_recovery_commands_that_work() {
    let e = env();
    let page = send(&e.app, "GET", "/login", Who::Anon, None).await;
    assert_eq!(page.status, 200);
    for text in [
        "Forgot your password or username?",
        "Replace CONTAINER",
        "<code>cashpilot-ui</code> for Compose",
        "Do not delete the data volume",
        "https://github.com/GeiserX/CashPilot/blob/main/docs/faq.md#forgot-password",
    ] {
        assert!(page.text.contains(text), "{text}");
    }
    // Only an owner adds people, and the container has another name on other installs.
    for never in [
        r#"href="/register""#,
        "No account?",
        "docker exec -it cashpilot-ui",
    ] {
        assert!(!page.text.contains(never), "{never}");
    }
    // packaging/docker/compat-python.sh turns `python -m app.users` into this command.
    let shim = include_str!("../../../../packaging/docker/compat-python.sh");
    assert!(shim.contains(r#"exec "$SERVER_BIN" users "$@""#));
    for command in ["list", "reset-password USERNAME"] {
        for start in ["", "docker exec -it CONTAINER "] {
            let shown = format!("<code>{start}python -m app.users {command}</code>");
            assert!(page.text.contains(&shown), "{shown}");
        }
        let (code, out) = users_command(&e, &command.replace("USERNAME", "writer"));
        assert!(code == 0 && out.contains("writer"), "{command}: {out}");
    }
    assert_ne!(users_command(&e, "recover writer").0, 0);
}

/// The name in the old cookie is the one from before `cashpilot users rename`.
#[tokio::test]
async fn a_password_change_signs_a_renamed_user_in_with_the_new_name() {
    let e = env();
    assert_eq!(users_command(&e, "rename writer renamed").0, 0);
    let body = json!({"current_password": RIGHT, "new_password": "NewPassword123!"});
    let request = Request::post("/api/users/me/password")
        .header(header::COOKIE, &e.writer)
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = e.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap();
    let page = send(&e.app, "GET", "/", Who::Cookie(cookie), None).await;
    assert_eq!(page.status, 200);
    assert!(page.text.contains(r#"avatar-dropdown-name">renamed<"#));
}

/// Without a token the first visitor could become the owner. Each token goes to the log, so a
/// visitor from the internet must not fill the log with them.
#[tokio::test]
async fn an_emptied_user_list_needs_the_token_from_the_log() {
    let e = env();
    exec(
        &e.store,
        "DELETE FROM users; DELETE FROM config WHERE key='_setup_token'",
    );
    let token = || e.store.get_config("_setup_token").unwrap();
    let register = |ip: &str, token: &str| {
        let form = format!(
            "username=visitor&password={RIGHT}&password_confirm={RIGHT}&setup_token={token}"
        );
        let mut request = Request::post("/register")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap();
        let from: std::net::SocketAddr = format!("{ip}:40000").parse().unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(from));
        let app = e.app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }
    };
    assert_eq!(register("8.8.8.8", "").await.0, 403);
    assert_eq!(token(), None);

    let (status, text) = register("127.0.0.1", "").await;
    assert_eq!(status, 403);
    assert!(
        text.contains("A setup token was just written to the container log."),
        "{text}"
    );
    let armed = token().expect("a token");
    assert_eq!(register("127.0.0.1", "wrong").await.0, 403);
    assert_eq!(
        token().as_deref(),
        Some(&*armed),
        "the token in the log stays the right one"
    );
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM users"), 0);

    assert_eq!(register("127.0.0.1", &armed).await.0, 303);
    assert_eq!(count(&e.store, "SELECT COUNT(*) FROM users"), 1);
    assert_eq!(token(), None);
}
