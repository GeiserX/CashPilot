//! A worker that refuses to remove a copy still runs it, so the copy stays listed.

use super::*;

const COPY: &str = "/api/proxies/1/copies/1/honeygain";
const ON_WORKER: &str = "/api/proxied/honeygain/1";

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

/// Waits for the worker to be asked `times` times, then for the answer to be stored.
async fn asked(env: &TestEnv, seen: &Capture, times: usize, then: &[bool]) {
    let mut count = 0;
    for _ in 0..200 {
        count = {
            let seen = seen.0.lock().unwrap();
            let removals = seen
                .iter()
                .filter(|s| s.method == Method::DELETE && s.path == ON_WORKER);
            removals.count()
        };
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
    seed_proxy(&env, false);
    set_worker_mode(&seen, WorkerMode::Busy);
    let (status, body) = call(&env, Method::DELETE, COPY, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"], "busy");
    assert_eq!(removing(&env), [false]);

    // No removal waits, so the next heartbeat asks for none.
    heartbeat(&env).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    asked(&env, &seen, 1, &[false]).await;
}

#[tokio::test]
async fn a_refusal_on_the_retry_lists_the_copy_again() {
    for refusal in [WorkerMode::Busy, WorkerMode::KeyRefused] {
        let (env, seen) = setup().await;
        seed_proxy(&env, false);
        // 503: the worker may still be removing it.
        set_worker_mode(&seen, WorkerMode::Worker5xx);
        let (status, body) = call(&env, Method::DELETE, COPY, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["status"], "removing");
        assert_eq!(removing(&env), [true]);

        // Still no answer: it waits for the heartbeat after this one.
        heartbeat(&env).await;
        asked(&env, &seen, 2, &[true]).await;

        set_worker_mode(&seen, refusal);
        heartbeat(&env).await;
        asked(&env, &seen, 3, &[false]).await;
    }
}

#[tokio::test]
async fn a_proxy_says_whether_its_copies_run_or_are_being_removed() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    let delete = || call(&env, Method::DELETE, "/api/proxies/1", json!({}));
    let (status, body) = delete().await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["detail"],
        "Remove the copies running through this proxy first"
    );

    set_worker_mode(&seen, WorkerMode::Worker5xx);
    call(&env, Method::DELETE, COPY, json!({})).await;
    let (status, body) = delete().await;
    assert_eq!(status, StatusCode::CONFLICT);
    let text = body["detail"].as_str().unwrap();
    assert!(text.contains("still being removed"), "{text}");
    assert_eq!(count(&env, "SELECT count(*) FROM proxies"), 1);

    // One copy that stays is enough to ask for its removal.
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug) VALUES(1,1,'grass')",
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
    asked(&env, &seen, 2, &[]).await;
    assert_eq!(delete().await.0, StatusCode::OK);
    assert_eq!(count(&env, "SELECT count(*) FROM proxies"), 0);
}
