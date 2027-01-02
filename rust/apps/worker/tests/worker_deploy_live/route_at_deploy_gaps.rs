//! Worker integration tests closing the remaining `tests/test_route_at_deploy.py` gaps:
//! - `leave-route` approval is single-use and rejects wrong slug, wrong action, wrong key, or garbage.
//! - `GET /api/status` reports `proxied_only: true`/`false`.
//! - No earner can take a tunnel's name (`tunnel-p3`, `tunnel` instance 2 -> 409 before pull/run).

use super::*;

#[tokio::test]
async fn leave_route_approval_is_single_use_and_rejects_wrong_slug_action_key_or_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(client, dir.path()));

    std::fs::write(dir.path().join(".routed"), r#"{"honeygain":3}"#).unwrap();

    let wrong_slug = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_LEAVE_ROUTE,
        "traffmonetizer",
        300,
        None,
        "nonce-wrong-slug",
    )
    .unwrap();
    let wrong_action = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_CUSTOM_IMAGE,
        "honeygain",
        300,
        None,
        "nonce-wrong-action",
    )
    .unwrap();
    let wrong_key = step_up::sign(
        "another-workers-key",
        step_up::ACTION_LEAVE_ROUTE,
        "honeygain",
        300,
        None,
        "nonce-wrong-key",
    )
    .unwrap();

    for bad in [wrong_slug, wrong_action, wrong_key, "garbage".to_owned()] {
        let (st, body) = post_deploy(
            &router,
            "/api/containers/honeygain/deploy",
            json!({"image": "honeygain/honeygain:latest", "route_approval": bad}),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["detail"]["error"], "step_up_rejected", "{body}");
        assert_eq!(
            cashpilot_worker::guards::routed(dir.path())
                .unwrap()
                .get("honeygain"),
            Some(&3),
            "rejected approval must leave .routed intact"
        );
    }
    assert!(docker.lock().unwrap().create_bodies.is_empty());

    // Valid approval works once and clears .routed.
    let valid = step_up::sign(
        "worker-own-key-test",
        step_up::ACTION_LEAVE_ROUTE,
        "honeygain",
        300,
        None,
        "nonce-single-use",
    )
    .unwrap();
    let (st, body) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest", "route_approval": valid}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        cashpilot_worker::guards::routed(dir.path())
            .unwrap()
            .is_empty()
    );

    // Replaying the same approval after re-marking must fail with 403 step_up_rejected.
    std::fs::write(dir.path().join(".routed"), r#"{"honeygain":3}"#).unwrap();
    let (st2, body2) = post_deploy(
        &router,
        "/api/containers/honeygain/deploy",
        json!({"image": "honeygain/honeygain:latest", "route_approval": valid}),
    )
    .await;
    assert_eq!(st2, StatusCode::FORBIDDEN, "{body2}");
    assert_eq!(body2["detail"]["error"], "step_up_rejected", "{body2}");
    server.abort();
}

#[tokio::test]
async fn status_reports_proxied_only_flag() {
    for flag in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let docker = Arc::new(Mutex::new(FakeDockerState::new()));
        let (client, server) = spawn_fake_docker(docker).await;
        let mut state = Arc::try_unwrap(make_worker_state(client, dir.path()))
            .ok()
            .unwrap();
        state.proxied_only = flag;
        let router = build_worker_router_with_state(Arc::new(state));

        let resp = router
            .oneshot(
                Request::get("/api/status")
                    .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["proxied_only"], flag, "{body}");
        server.abort();
    }
}

#[tokio::test]
async fn no_earner_can_take_a_tunnels_name() {
    let dir = tempfile::tempdir().unwrap();
    let docker = Arc::new(Mutex::new(FakeDockerState::new()));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(client, dir.path()));

    for (slug, body, expected_name) in [
        (
            "tunnel-p3",
            json!({"image": "honeygain/honeygain:latest"}),
            "cashpilot-tunnel-p3",
        ),
        (
            "tunnel",
            json!({"image": "honeygain/honeygain:latest", "instance": 2}),
            "cashpilot-tunnel-2",
        ),
    ] {
        let (st, resp) =
            post_deploy(&router, &format!("/api/containers/{slug}/deploy"), body).await;
        assert_eq!(st, StatusCode::CONFLICT, "slug={slug}: {resp}");
        assert!(
            resp["detail"].to_string().contains(expected_name),
            "expected {expected_name} in {resp}"
        );
    }
    let fake = docker.lock().unwrap();
    assert!(fake.create_bodies.is_empty());
    assert!(
        fake.calls.iter().all(|(m, _)| m == "GET"),
        "tunnel-named earner must fail before pull or create: {:?}",
        fake.calls
    );
    server.abort();
}
