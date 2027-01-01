//! `socket_proxy` in the heartbeat: a proxy that is too old for its worker is reported, and
//! nothing uncertain is.

use std::sync::Arc;

use axum::{Json, Router, http::StatusCode, routing::get};
use cashpilot_worker::{WorkerAuthConfig, WorkerState, heartbeat};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};

/// What the proxies of 3.7.7 and 4.0.7 answer to a call they do not list, word for word.
const OURS: &str = "the CashPilot worker does not use this Docker API call";
const COMPOSE: &str = "/srv/cashpilot/docker-compose.yml";

struct Box_ {
    /// `policy.digest` and `proxy.version` in the shared folder.
    digest: Option<&'static str>,
    version: Option<&'static str>,
    worker: &'static str,
    /// The worker's Compose file; `None` is a container that Compose did not make.
    file: Option<&'static str>,
    refusal: &'static str,
    proxied: bool,
}

impl Default for Box_ {
    fn default() -> Self {
        Self {
            digest: Some("fd72eb5362d16ee2"),
            version: None,
            worker: "4.1.0",
            file: Some(COMPOSE),
            refusal: OURS,
            proxied: true,
        }
    }
}

async fn reported(b: Box_) -> Value {
    let labels = match b.file {
        Some(file) => json!({
            "com.docker.compose.project": "cashpilot",
            "com.docker.compose.project.working_dir": "/srv/cashpilot",
            "com.docker.compose.project.config_files": file,
        }),
        None => json!({}),
    };
    let refusal = b.refusal;
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route("/info", get(|| async { Json(json!({})) }))
        .route(
            "/containers/{id}/json",
            get(move || async move { Json(json!({"Id": "w1", "Config": {"Labels": labels}})) }),
        )
        .route(
            "/swarm",
            get(move || async move {
                let body = json!({
                    "message": "request denied by sockguard policy",
                    "method": "GET",
                    "path": "/swarm",
                    "reason": refusal,
                });
                (StatusCode::FORBIDDEN, Json(body))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [("policy.digest", b.digest), ("proxy.version", b.version)] {
        if let Some(text) = text {
            std::fs::write(dir.path().join(name), format!("{text}\n")).unwrap();
        }
    }
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: addr.ip().to_string(),
        port: addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: None,
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    state.proxy_digest_path = dir.path().join("policy.digest");
    state.docker_proxied = b.proxied;
    state.version = b.worker.to_owned();
    state.egress_detect_off = true;
    let state = Arc::new(state);
    let mut beat = heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    server.abort();
    beat["system_info"]["socket_proxy"].take()
}

#[tokio::test]
async fn a_proxy_that_is_too_old_is_reported_with_the_way_to_renew_it() {
    let image = "drumsergio/cashpilot-socket-proxy:4.1";
    assert_eq!(
        reported(Box_::default()).await,
        json!({"version": "4.0", "image": image, "compose_args": ""})
    );
    let worker_only = Box_ {
        file: Some("/srv/cashpilot/docker-compose.worker.yml"),
        ..Default::default()
    };
    assert_eq!(
        reported(worker_only).await,
        json!({"version": "4.0", "image": image, "compose_args": "-f docker-compose.worker.yml "})
    );
    // A 3.x proxy writes no file; its words give it away.
    let three = Box_ {
        digest: None,
        ..Default::default()
    };
    assert_eq!(
        reported(three).await,
        json!({"version": "3", "image": image, "compose_args": ""})
    );
    // Unraid: no Compose file, so no commands.
    let unraid = Box_ {
        file: None,
        ..Default::default()
    };
    assert_eq!(
        reported(unraid).await,
        json!({"version": "4.0", "image": image, "compose_args": null})
    );
}

#[tokio::test]
async fn nothing_is_reported_when_the_proxy_is_good_or_not_known() {
    let quiet = [
        (
            "good",
            Box_ {
                digest: Some("0123456789abcdef"),
                version: Some("4.1.0 0123456789abcdef"),
                worker: "4.1.9",
                ..Default::default()
            },
        ),
        (
            "unknown policy",
            Box_ {
                digest: Some("0123456789abcdef"),
                ..Default::default()
            },
        ),
        (
            "custom policy",
            Box_ {
                digest: Some("custom policy"),
                ..Default::default()
            },
        ),
        (
            "someone else's proxy",
            Box_ {
                digest: None,
                refusal: "no",
                ..Default::default()
            },
        ),
        (
            "the Home Assistant add-on",
            Box_ {
                digest: None,
                file: None,
                ..Default::default()
            },
        ),
        (
            "no proxy",
            Box_ {
                proxied: false,
                ..Default::default()
            },
        ),
        (
            "a worker that is happy with 4.0",
            Box_ {
                worker: "4.0.8",
                ..Default::default()
            },
        ),
        (
            "a development build",
            Box_ {
                worker: "dev",
                ..Default::default()
            },
        ),
    ];
    for (name, b) in quiet {
        assert_eq!(reported(b).await, Value::Null, "{name}");
    }
}
