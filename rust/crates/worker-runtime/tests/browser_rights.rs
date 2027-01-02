//! What only a browser's container may have. The socket proxy allows it to any container and
//! cannot tell which image it is for, so the worker's Docker client is what keeps it there.

use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_socket_policy::{BROWSER_SECCOMP_PROFILE, BROWSER_VIEWER_COMMAND};
use cashpilot_worker_runtime::{DockerClient, DockerError};
use serde_json::{Value, json};

#[derive(Default)]
struct Docker {
    container: Value,
    /// The path and the body of each POST that arrived.
    posts: Vec<(String, Value)>,
}

type Shared = Arc<Mutex<Docker>>;

async fn inspect(State(docker): State<Shared>, Path(_): Path<String>) -> Json<Value> {
    Json(docker.lock().unwrap().container.clone())
}

async fn other(
    State(docker): State<Shared>,
    method: Method,
    uri: Uri,
    body: axum::body::Bytes,
) -> Response {
    assert_eq!(method, Method::POST);
    let body = serde_json::from_slice(&body).unwrap_or_default();
    let path = uri.path().to_owned();
    docker.lock().unwrap().posts.push((path, body));
    (StatusCode::CREATED, Json(json!({"Id": "made"}))).into_response()
}

async fn docker(container: Value) -> (DockerClient, Shared) {
    let shared = Arc::new(Mutex::new(Docker {
        container,
        posts: Vec::new(),
    }));
    let app = Router::new()
        .route("/containers/{name}/json", get(inspect))
        .route("/{*rest}", any(other))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("tcp://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (DockerClient::from_host(&host).unwrap(), shared)
}

fn browser() -> Value {
    json!({
        "Id": "b1",
        "Config": {
            "User": "1000:1000",
            "Labels": {"cashpilot.deployed-by": "worker", "cashpilot.browser": "default"},
        },
    })
}

#[tokio::test]
async fn no_create_carries_what_is_a_browser_s() {
    let (client, docker) = docker(Value::Null).await;
    let filter = format!("seccomp={BROWSER_SECCOMP_PROFILE}");
    for body in [
        json!({"HostConfig": {"SecurityOpt": ["no-new-privileges:true", filter]}}),
        json!({"Labels": {"cashpilot.browser": "default"}}),
        // Docker reads a key in any case, and nobody can say which of two counts.
        json!({"labels": {"cashpilot.browser": "default"}}),
        json!({"LABEL\u{17f}": {"cashpilot.browser": "default"}}),
        json!({"Labels": {}, "labels": {}}),
    ] {
        assert!(client.create_container("earner", &body).await.is_err());
        for path in ["/containers/create?name=probe", "/v1.44/containers/create"] {
            let sent = client.request(Method::POST, path, Some(&body)).await;
            assert!(sent.is_err(), "{path} {body}");
        }
    }
    assert!(docker.lock().unwrap().posts.is_empty());

    let plain = json!({"HostConfig": {"SecurityOpt": ["no-new-privileges:true"]}});
    client.create_container("earner", &plain).await.unwrap();
    assert_eq!(docker.lock().unwrap().posts.len(), 1);
}

#[tokio::test]
async fn no_other_exec_runs_the_viewer() {
    let (client, docker) = docker(browser()).await;
    let viewer = BROWSER_VIEWER_COMMAND[0];
    for cmd in [
        vec![viewer.to_owned()],
        vec!["sh".into(), "-c".into(), format!("exec {viewer}")],
    ] {
        assert!(client.exec_run("earner", &cmd).await.is_err());
        assert!(client.exec_create("earner", &cmd).await.is_err());
    }
    for body in [
        json!({"Cmd": [viewer]}),
        json!({"cmd": [viewer]}),
        json!({"CMD": viewer}),
        json!({"Cmd": ["id"], "cmd": ["id"]}),
    ] {
        let path = "/containers/earner/exec";
        let sent = client.request(Method::POST, path, Some(&body)).await;
        assert!(sent.is_err(), "{body}");
    }
    assert!(docker.lock().unwrap().posts.is_empty());
    client.exec_create("earner", &["id".into()]).await.unwrap();
}

/// The name alone proves nothing: a custom service can be called `browser-default`.
#[tokio::test]
async fn the_viewer_runs_only_in_our_browser_and_never_as_root() {
    let id = InstanceId::new("default").unwrap();
    let change = |path: &str, value: Value| {
        let mut container = browser();
        *container.pointer_mut(path).unwrap() = value;
        container
    };
    for container in [
        change("/Config/Labels", json!({"cashpilot.deployed-by": "worker"})),
        change("/Config/Labels/cashpilot.browser", json!("browser-2")),
        change("/Config/Labels/cashpilot.deployed-by", json!("someone")),
        change("/Config/User", json!("")),
        change("/Config/User", json!("0:0")),
    ] {
        let (client, docker) = docker(container.clone()).await;
        let Err(DockerError::Protocol(why)) = client.browser_viewer(&id).await else {
            panic!("the viewer ran in {container}");
        };
        assert!(why.contains("not a browser of this worker"), "{why}");
        assert!(docker.lock().unwrap().posts.is_empty());
    }

    let (client, docker) = docker(browser()).await;
    // This Docker opens no stream. What was asked of it is the point.
    assert!(client.browser_viewer(&id).await.is_err());
    let (path, body) = docker.lock().unwrap().posts[0].clone();
    assert_eq!(path, "/containers/b1/exec");
    assert_eq!(body["Cmd"], json!(BROWSER_VIEWER_COMMAND));
    assert_eq!(body["User"], "1000:1000");
}
