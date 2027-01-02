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

/// The command runs in its own process while the server keeps running.
fn reset_by_command(e: &Env, name: &str) {
    let dir = e._dir.path().to_string_lossy().into_owned();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cashpilot_server::users_cli::run_with_io(
        &cashpilot_config::Env::from_pairs([("CASHPILOT_DATA_DIR", dir)]),
        &["reset-password".to_owned(), name.to_owned()],
        std::time::Duration::from_secs(5),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
}

#[tokio::test]
async fn a_password_reset_ends_only_that_persons_open_sessions() {
    for by_command in [true, false] {
        let e = env();
        for cookie in [&e.owner, &e.writer, &e.viewer] {
            assert_eq!(page_and_api(&e, cookie).await, (200, 200));
        }
        if by_command {
            reset_by_command(&e, "writer");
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

#[tokio::test]
async fn an_own_password_change_that_cannot_be_made_says_why() {
    let e = env();
    let url = "/api/users/me/password";
    let change = |new: &str| json!({"current_password": RIGHT, "new_password": new});
    let before = hash_of(&e, 1);

    let r = post(&e, url, Who::Cookie(&e.owner), change(RIGHT)).await;
    let same = "New password must differ from the current password";
    assert_eq!((r.status.as_u16(), r.json()), (400, detail(same)));

    // The admin key belongs to no account.
    let r = post(&e, url, Who::Bearer(ADMIN_KEY), change("NewPassword123!")).await;
    let key = "API-key sessions cannot change a password";
    assert_eq!((r.status.as_u16(), r.json()), (400, detail(key)));
    assert!(hash_of(&e, 1) == before);

    exec(&e.store, "DELETE FROM users WHERE id=3");
    let r = post(&e, url, Who::Cookie(&e.viewer), change("NewPassword123!")).await;
    assert_eq!(
        (r.status.as_u16(), r.json()),
        (404, detail("User not found"))
    );
}

#[tokio::test]
async fn deleting_a_user_ends_only_that_persons_open_sessions() {
    let e = env();
    for cookie in [&e.owner, &e.writer, &e.viewer] {
        assert_eq!(page_and_api(&e, cookie).await, (200, 200));
    }
    let who = Who::Cookie(&e.owner);
    let r = send(&e.app, "DELETE", "/api/users/2", who, None).await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert_eq!(page_and_api(&e, &e.writer).await, (303, 401));
    for cookie in [&e.owner, &e.viewer] {
        assert_eq!(page_and_api(&e, cookie).await, (200, 200));
    }
}

#[tokio::test]
async fn the_fleet_key_is_shown_only_with_an_audit_row() {
    let e = env();
    let url = "/api/fleet/api-key/reveal";
    let who = Who::Cookie(&e.owner);
    let r = send(&e.app, "POST", url, who, None).await;
    assert_eq!(r.status, 200, "{}", r.text);
    assert!(r.json() == json!({ "api_key": FLEET_KEY }));
    let row = "SELECT action || '|' || outcome || '|' || actor || '|' || actor_uid || '|' || \
               target || detail FROM audit_events";
    assert_eq!(
        text(&e.store, row).as_deref(),
        Some("fleet_key_reveal|revealed|owner|1|")
    );

    exec(
        &e.store,
        "CREATE TRIGGER no_audit BEFORE INSERT ON audit_events \
         BEGIN SELECT RAISE(ABORT, 'disk'); END",
    );
    let r = send(&e.app, "POST", url, who, None).await;
    assert_eq!(r.status, 500, "{}", r.text);
    assert!(!r.text.contains(FLEET_KEY), "{}", r.text);
}
