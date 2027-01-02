//! Containers of the owner's own services: which old container a deploy may replace, and when
//! the volumes Docker made for it without a name go with it.

use super::*;

/// A worker with these containers of `slug`: (id, copy). Copy 0 is a container without labels
/// that holds the name of copy 1.
async fn worker(slug: &str, copies: &[(&str, i64)]) -> (Arc<Mutex<FakeDockerState>>, Router, Keep) {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = FakeDockerState::new();
    for (id, copy) in copies {
        let name = match copy {
            0 | 1 => format!("cashpilot-{slug}"),
            n => format!("cashpilot-{slug}-{n}"),
        };
        fake.add_container(id, &name, slug, "running", json!([]));
        let container = fake.containers.get_mut(*id).unwrap();
        if *copy == 0 {
            container["Labels"] = json!({});
            container["Config"]["Labels"] = json!({});
        } else if *copy > 1 {
            container["Labels"]["cashpilot.instance"] = json!(copy.to_string());
            container["Config"]["Labels"]["cashpilot.instance"] = json!(copy.to_string());
        }
    }
    let docker = Arc::new(Mutex::new(fake));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let router = build_worker_router_with_state(make_worker_state(client, dir.path()));
    (docker, router, (dir, server))
}

type Keep = (tempfile::TempDir, tokio::task::JoinHandle<()>);

/// A deploy of this copy that means to replace the container `old`.
async fn redeploy(router: &Router, slug: &str, copy: i64, old: &str) -> (StatusCode, Value) {
    let path = format!("/api/containers/{slug}/deploy-checked");
    let body = json!({"image": "honeygain/honeygain:latest", "instance": copy,
        "expected_container": old});
    post_deploy(router, &path, body).await
}

async fn remove(router: &Router, rest: &str) {
    let request = Request::delete(format!("/api/containers/{rest}"))
        .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
        .body(Body::empty())
        .unwrap();
    let answer = router.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK, "{rest}");
}

/// The removals, each with "the volumes without a name went too".
fn removed(docker: &Arc<Mutex<FakeDockerState>>) -> Vec<(String, bool)> {
    docker.lock().unwrap().removed.clone()
}

#[tokio::test]
async fn a_deploy_replaces_the_same_copy_and_a_container_without_labels() {
    for (held, copy) in [(1, 1), (2, 2), (0, 1)] {
        let (docker, router, _keep) = worker("custom-foo", &[("old", held)]).await;
        let (status, body) = redeploy(&router, "custom-foo", copy, "old").await;
        assert_eq!(status, StatusCode::OK, "{held}: {body}");
        let fake = docker.lock().unwrap();
        assert!(!fake.containers.contains_key("old"), "{held}");
        assert_eq!(fake.create_bodies.len(), 1, "{held}");
    }
}

#[tokio::test]
async fn a_deploy_never_replaces_the_container_of_a_service_with_a_similar_name() {
    // Copy 2 of "custom-foo" and the service "custom-foo-2" want the same container name.
    let (docker, router, _keep) = worker("custom-foo-2", &[("other", 1)]).await;
    let (status, body) = redeploy(&router, "custom-foo", 2, "other").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("custom-foo-2"), "{body}");
    let fake = docker.lock().unwrap();
    assert_eq!(fake.containers["other"]["State"]["Status"], "running");
    assert!(fake.create_bodies.is_empty());
}

#[tokio::test]
async fn a_redeploy_drops_the_unnamed_volumes_of_the_owners_own_service_only() {
    for (slug, dropped) in [("custom-foo", true), ("honeygain", false)] {
        let (docker, router, _keep) = worker(slug, &[("old", 1)]).await;
        let (status, body) = redeploy(&router, slug, 1, "old").await;
        assert_eq!(status, StatusCode::OK, "{slug}: {body}");
        assert_eq!(removed(&docker), [("old".to_owned(), dropped)], "{slug}");
    }
}

#[tokio::test]
async fn removing_one_copy_drops_the_unnamed_volumes_of_the_owners_own_service_only() {
    for (slug, dropped) in [("custom-foo", true), ("honeygain", false)] {
        let (docker, router, _keep) = worker(slug, &[("first", 1), ("second", 2)]).await;
        remove(&router, &format!("{slug}/instances/2")).await;
        assert_eq!(removed(&docker), [("second".to_owned(), dropped)], "{slug}");
    }
}

#[tokio::test]
async fn removing_the_whole_service_keeps_the_unnamed_volumes_of_every_copy() {
    let (docker, router, _keep) = worker("custom-foo", &[("first", 1), ("second", 2)]).await;
    remove(&router, "custom-foo").await;
    let mut gone = removed(&docker);
    gone.sort();
    assert_eq!(
        gone,
        [("first".to_owned(), false), ("second".to_owned(), false)]
    );
}
