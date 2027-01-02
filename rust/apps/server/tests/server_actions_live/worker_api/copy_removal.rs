//! A worker that refuses to remove a copy still runs it, so the copy stays listed.

use super::*;

/// The proxy `seed_proxy` makes, with its copy, as proxy `id`. Running removals are kept per proxy
/// for the whole process, so every test here has its own `id`. Returns the path of the copy.
fn seed(env: &TestEnv, id: i64) -> String {
    seed_proxy(env, false);
    env.store.with_connection(|c| {
        c.execute("DELETE FROM proxied_copies", []).unwrap();
        c.execute("UPDATE proxies SET id=?", [id]).unwrap();
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug) VALUES(?,1,'honeygain')",
            [id],
        )
        .unwrap();
    });
    format!("/api/proxies/{id}/copies/1/honeygain")
}

fn removing(env: &TestEnv) -> Vec<bool> {
    env.store.with_connection(|c| {
        let mut rows = c
            .prepare("SELECT removing_since IS NOT NULL FROM proxied_copies")
            .unwrap();
        let rows = rows.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    })
}

async fn heartbeat(env: &TestEnv) {
    let url: String = env.store.with_connection(|c| {
        c.query_row("SELECT url FROM workers WHERE id=1", [], |r| r.get(0))
            .unwrap()
    });
    let key = runtime_secret("wk", 88);
    crate::common::send_heartbeat(env, "box-id", "Demo box", &url, &key).await;
}

/// How often the worker was asked to remove the copy.
fn asks(seen: &Capture, id: i64) -> usize {
    let path = format!("/api/proxied/honeygain/{id}");
    let seen = seen.0.lock().unwrap();
    let removals = seen
        .iter()
        .filter(|s| s.method == Method::DELETE && s.path == path);
    removals.count()
}

/// Waits for the worker to be asked `times` times, then for the answer to be stored.
async fn asked(env: &TestEnv, seen: &Capture, id: i64, times: usize, then: &[bool]) {
    let mut count = 0;
    for _ in 0..200 {
        count = asks(seen, id);
        if count == times && removing(env) == then {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!(
        "asked {count} times, left {:?}, expected {then:?}",
        removing(env)
    );
}

#[tokio::test]
async fn a_refusal_lists_the_copy_as_it_was() {
    let (env, seen) = setup().await;
    let copy = seed(&env, 61);
    set_worker_mode(&seen, WorkerMode::Busy);
    let (status, body) = call(&env, Method::DELETE, &copy, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"], "busy");
    assert_eq!(removing(&env), [false]);

    // No removal waits, so the next heartbeat asks for none.
    heartbeat(&env).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    asked(&env, &seen, 61, 1, &[false]).await;
}

#[tokio::test]
async fn a_refusal_on_the_retry_lists_the_copy_again() {
    for (id, refusal) in [(62, WorkerMode::Busy), (63, WorkerMode::KeyRefused)] {
        let (env, seen) = setup().await;
        let copy = seed(&env, id);
        // 503: the worker may still be removing it.
        set_worker_mode(&seen, WorkerMode::Worker5xx);
        let (status, body) = call(&env, Method::DELETE, &copy, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["status"], "removing");
        assert_eq!(removing(&env), [true]);

        // Still no answer: it waits for the heartbeat after this one.
        heartbeat(&env).await;
        asked(&env, &seen, id, 2, &[true]).await;

        set_worker_mode(&seen, refusal);
        // The server can still be busy with the retry before, and then a heartbeat starts none.
        for _ in 0..200 {
            heartbeat(&env).await;
            if asks(&seen, id) > 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        asked(&env, &seen, id, 3, &[false]).await;
    }
}

#[tokio::test]
async fn a_proxy_says_whether_its_copies_run_or_are_being_removed() {
    let (env, seen) = setup().await;
    let copy = seed(&env, 64);
    let delete = || call(&env, Method::DELETE, "/api/proxies/64", json!({}));
    let (status, body) = delete().await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["detail"],
        "Remove the copies running through this proxy first"
    );

    set_worker_mode(&seen, WorkerMode::Worker5xx);
    call(&env, Method::DELETE, &copy, json!({})).await;
    let (status, body) = delete().await;
    assert_eq!(status, StatusCode::CONFLICT);
    let text = body["detail"].as_str().unwrap();
    assert!(text.contains("still being removed"), "{text}");
    assert_eq!(count(&env, "SELECT count(*) FROM proxies"), 1);

    // One copy that stays is enough to ask for its removal.
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug) VALUES(64,1,'grass')",
            [],
        )
        .unwrap();
    });
    let (_, body) = delete().await;
    assert_eq!(
        body["detail"],
        "Remove the copies running through this proxy first"
    );

    env.store.with_connection(|c| {
        c.execute("DELETE FROM proxied_copies WHERE slug='grass'", [])
            .unwrap()
    });
    set_worker_mode(&seen, WorkerMode::Normal);
    heartbeat(&env).await;
    asked(&env, &seen, 64, 2, &[]).await;
    assert_eq!(delete().await.0, StatusCode::OK);
    assert_eq!(count(&env, "SELECT count(*) FROM proxies"), 0);
}
