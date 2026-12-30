//! No page of the worker loads anything from another host.
use std::sync::{Arc, Mutex};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{WorkerAuthConfig, WorkerState, build_worker_router_with_state};
use serde_json::Value;
use tower::ServiceExt;

mod common;
use common::{FakeDockerState, spawn_fake_docker};

#[path = "../../server/tests/common/outside_loads.rs"]
mod outside_loads;
use outside_loads::{outside_loads, outside_sources, prove_the_scan};

/// Every route that answers a page, from the route inventory.
fn page_routes() -> Vec<String> {
    let pages: Vec<String> = include_str!("../../../compat/http/routes.jsonl")
        .lines()
        .flat_map(|line| serde_json::from_str::<serde_json::Map<String, Value>>(line).unwrap())
        .filter(|(_, row)| {
            row["response_class"] == "HTMLResponse"
                || (row["module"] == "FastAPI" && row["output"] != "OpenAPI")
        })
        .filter_map(|(key, _)| key.strip_prefix("worker GET ").map(str::to_owned))
        .collect();
    assert_eq!(pages.len(), 4, "{pages:?}");
    pages
}

#[tokio::test]
async fn every_page_loads_nothing_from_another_host() {
    prove_the_scan();
    let dir = tempfile::tempdir().unwrap();
    let docker = spawn_fake_docker(Arc::new(Mutex::new(FakeDockerState::default()))).await;
    let key = uuid::Uuid::new_v4().to_string();
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(key.clone())),
        fleet_key: None,
        key_pending: false,
        worker_name: "box".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = dir.path().to_path_buf();
    state.raw_socket = dir.path().join("docker.sock");
    state.secure_vm_ask_dir = dir.path().join("vm-ask");
    state.proxy_digest_path = dir.path().join("proxy-digest");
    let app = build_worker_router_with_state(Arc::new(state));
    let mut found = Vec::new();
    for path in page_routes() {
        let request = Request::get(&path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers().clone();
        assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
        // The status page and the redirect document answer no policy.
        let policy = headers
            .get(header::CONTENT_SECURITY_POLICY)
            .map(|value| value.to_str().unwrap());
        if matches!(path.as_str(), "/docs" | "/redoc") && policy.is_none() {
            found.push(format!("{path} answers no policy"));
        }
        for source in outside_sources(policy.unwrap_or_default()) {
            found.push(format!("{path} policy allows {source}"));
        }
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        for load in outside_loads(std::str::from_utf8(&body).unwrap()) {
            found.push(format!("{path} loads {load}"));
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}
