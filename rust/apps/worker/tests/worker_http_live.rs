//! Comprehensive 3.x parity tests for all 45 live worker HTTP routes against an in-memory
//! fake Docker Engine HTTP server (loopback TCP, Windows/macOS/Linux portable, no real daemon).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    step_up::{self, ACTION_DELETE_CRITICAL, ACTION_RESTORE, ACTION_REVEAL_WALLET_SEED},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

mod common;
use common::{FakeDockerState, spawn_fake_docker};

#[path = "worker_http_live/route_refusals.rs"]
mod route_refusals;

fn make_docker_frame(stream: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn default_auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new("worker-own-key-test")),
        fleet_key: Some(Secret::new("fleet-shared-key-test")),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    auth: Option<&str>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = auth {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let req_body = match body {
        Some(s) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(s.to_owned())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, json)
}

#[tokio::test]
async fn health_matches_3x_healthy_and_degraded_vectors() {
    let docker_state = Arc::new(Mutex::new(FakeDockerState::default()));
    let docker = spawn_fake_docker(docker_state).await;
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.ui_url = String::new();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());

    // 1. Healthy: 200 {"status": "ok", "worker": "box-1"}
    let (status, body) = send(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok", "worker": "box-1"}));

    // 2. Docker unreachable > 10 min -> 503 degraded with exact 3.x reason and fix text
    state.set_docker_unreachable_for(Duration::from_secs(11 * 60));
    let (status, body) = send(&app, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["reason"], "cannot reach Docker");
    assert!(
        body["docker_unreachable_for"]
            .as_str()
            .unwrap()
            .ends_with('s')
    );
    assert!(body["docker"].as_str().unwrap().contains("Docker socket"));

    // 3. Plain http:// to public host -> 503 degraded immediately
    let docker2 = spawn_fake_docker(Arc::new(Mutex::new(FakeDockerState::default()))).await;
    let mut ws2 = WorkerState::new(default_auth(), docker2);
    ws2.ui_url = "http://cashpilot.example.com:8080".to_owned();
    let app2 = build_worker_router_with_state(Arc::new(ws2));
    let (status, body) = send(&app2, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "degraded");
    assert_eq!(body["reason"], "not reporting to the UI");
    assert!(body["error"].as_str().unwrap().contains("plain http://"));
}

#[tokio::test]
async fn read_routes_match_3x_vectors_against_fake_docker() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into(), "runsc".into()],
        ..Default::default()
    };
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "abcdef1234567890",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:aaa",
            "State": "running",
            "Created": 1700000000,
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.deployed-by": "worker",
                "cashpilot.category": "bandwidth",
                "cashpilot.instance": "1"
            },
            "HostConfig": {"Runtime": "runc", "NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-honeygain-p7".into(),
        json!({
            "Id": "fedcba0987654321",
            "Names": ["/cashpilot-honeygain-p7"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:aaa",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.proxy": "7"
            },
            "HostConfig": {"NetworkMode": "container:tunnel7id"}
        }),
    );
    let mut framed_logs = make_docker_frame(1, b"2026-12-20T00:00:01Z INFO started\n");
    framed_logs.extend(make_docker_frame(
        2,
        b"2026-12-20T00:00:02Z WARN Balance: $1.23\n",
    ));
    fake.logs
        .insert("cashpilot-honeygain".into(), framed_logs.clone());
    fake.logs
        .insert("cashpilot-honeygain-p7".into(), framed_logs);

    let docker = spawn_fake_docker(Arc::new(Mutex::new(fake))).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state);
    let tok = Some("worker-own-key-test");

    // GET / (HTML status page)
    let (st, html) = send(&app, Method::GET, "/", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(html.as_str().unwrap().contains("CashPilotClub Worker"));
    assert!(html.as_str().unwrap().contains("honeygain"));

    // GET /api/status
    let (st, body) = send(&app, Method::GET, "/api/status", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["name"], "box-1");
    assert_eq!(body["docker_available"], true);
    assert_eq!(body["container_count"], 1); // proxied copy skipped
    assert_eq!(body["running_count"], 1);

    // GET /api/containers
    let (st, body) = send(&app, Method::GET, "/api/containers", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let arr = body.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["slug"], "honeygain");
    assert_eq!(arr[0]["container_id"], "abcdef123456");
    assert_eq!(arr[0]["deployed_by"], "worker");

    // GET /api/containers/{slug}/deploy-checked
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/deploy-checked",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["exists"], true);
    assert_eq!(body["expected_container"], "abcdef1234567890");

    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/missing/deploy-checked",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["exists"], false);
    assert_eq!(body["expected_container"], "none");

    // GET /api/proxied/{slug}/{proxy_id}/deploy
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/proxied/honeygain/7/deploy",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["expected_container"], "fedcba0987654321");

    // GET /api/containers/{slug}/logs (plain + filtered + invalid regex)
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["logs"].as_str().unwrap().contains("Balance: $1.23"));
    assert!(body.get("filtered").is_none());

    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs?match=Balance&since_hours=1",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["filtered"], true);
    assert_eq!(
        body["logs"].as_str().unwrap(),
        "2026-12-20T00:00:02Z WARN Balance: $1.23"
    );

    let (st, _) = send(
        &app,
        Method::GET,
        "/api/containers/honeygain/logs?match=%5B&since_hours=1",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // GET /api/proxied/{slug}/{proxy_id}/logs
    let (st, body) = send(
        &app,
        Method::GET,
        "/api/proxied/honeygain/7/logs",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["logs"].as_str().unwrap().contains("INFO started"));

    // GET /api/runtimes
    let (st, body) = send(&app, Method::GET, "/api/runtimes", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["available"], json!(["runc", "runsc"]));
    assert_eq!(body["supported"], false);

    // GET /api/payout-addresses, /api/node-earnings, /api/health-probes, /api/update/info.
    // No copy of a service that declares a reader runs here, so 3.x lists none; the reads
    // themselves are proven in worker_node_state_live.rs.
    let (st, body) = send(&app, Method::GET, "/api/payout-addresses", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"addresses": []}));

    let (st, body) = send(&app, Method::GET, "/api/node-earnings", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"nodes": []}));

    let (st, body) = send(&app, Method::GET, "/api/health-probes", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"probes": []}));

    // No own container visible: `self_update_info`'s defaults, in its exact shape.
    let (st, body) = send(&app, Method::GET, "/api/update/info", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "compose_managed": false,
            "working_dir": "",
            "project": "",
            "worker_image": "",
            "ui_image": "",
            "updater_running": false,
            "docker_access": "socket",
            "proxy_policy_current": null,
            "proxy_policy_fix": null,
            "upgrade_lock": false,
        })
    );
}

#[tokio::test]
async fn mutating_container_routes_and_step_up_match_3x_vectors() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "cid-old-111",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:oldimg",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            },
            "Mounts": []
        }),
    );
    fake.containers.insert(
        "cashpilot-honeygain-2".into(),
        json!({
            "Id": "cid-inst2",
            "Names": ["/cashpilot-honeygain-2"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:oldimg",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "2"
            }
        }),
    );
    fake.images.insert(
        "honeygain/honeygain:latest".into(),
        json!({
            "Id": "sha256:newimg",
            "RepoDigests": ["honeygain/honeygain@sha256:deadbeef"]
        }),
    );
    fake.images.insert(
        "sha256:oldimg".into(),
        json!({
            "Id": "sha256:oldimg",
            "RepoDigests": ["honeygain/honeygain@sha256:00001111"]
        }),
    );

    let docker_state = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(docker_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    ws.isolation_env = "off".to_owned();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());
    let tok = Some("worker-own-key-test");

    // start / stop / restart
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/stop",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "stopped"}));

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/start",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "started"}));

    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/restart",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "restarted"}));

    // image-check
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["floating"], true);
    assert_eq!(body["latest"]["digest"], "sha256:deadbeef");

    // deploy-checked: expected_container mismatch returns 409 deploy_target_changed.
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy-checked",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","expected_container":"wrong-id"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "deploy_target_changed");

    // deploy: privileged: true -> 403
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","privileged":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // deploy: lenient_json accepts NaN syntax and reports finite_number (422), NOT json_invalid!
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","settle_seconds":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"][0]["type"], "finite_number");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "settle_seconds"]));

    // deploy: pulls image; when the minimal fake returns no image inspect, refuses 409 without replacing.
    {
        let mut fake = docker_state.lock().unwrap();
        fake.images.remove("honeygain/honeygain:latest");
        fake.pulled_images.clear();
    }
    let stopped_before = docker_state.lock().unwrap().stopped.len();
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/deploy-checked",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","expected_container":"cid-old-111"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let detail_str = body["detail"].to_string();
    assert!(
        detail_str.contains("not available on this worker") || detail_str.contains("No such image"),
        "expected image-unavailable error, got: {body}"
    );
    {
        let fake = docker_state.lock().unwrap();
        assert_eq!(
            fake.stopped.len(),
            stopped_before,
            "deploy must not stop container when image is unavailable: {:?}",
            fake.stopped
        );
        assert!(fake.created.is_empty(), "{:?}", fake.created);
        assert!(fake.removed.is_empty(), "{:?}", fake.removed);
        assert!(
            fake.pulled_images
                .contains(&"honeygain/honeygain:latest".to_owned())
        );
    }

    // DELETE instance 2
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain/instances/2",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({"status": "removed", "container": "cashpilot-honeygain-2"})
    );
    assert_eq!(
        docker_state.lock().unwrap().removed,
        vec!["cashpilot-honeygain-2".to_owned()]
    );

    // DELETE missing instance -> 404 copy_not_found
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain/instances/2",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["detail"]["error"], "copy_not_found");
    assert_eq!(
        body["detail"]["message"],
        "Instance 2 of honeygain not found"
    );

    // wallet-seed without step-up -> 403 step_up_rejected
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/wallet-seed",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_rejected");

    // wallet-seed WITH valid step-up HMAC -> 404 wallet_none
    let approval = step_up::sign(
        "worker-own-key-test",
        ACTION_REVEAL_WALLET_SEED,
        &step_up::reveal_target("honeygain", &state.client_id),
        300,
        None,
        "nonce-reveal-1",
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/containers/honeygain/wallet-seed")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, approval)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // backup / backup/verify / restore
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup",
        tok,
        Some("{}"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup",
        tok,
        Some(r#"{"passphrase":"secret"}"#),
    )
    .await;
    // honeygain declares no critical_volumes: 3.x answers 400 before any read.
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let sample_b64 = STANDARD.encode(b"encrypted-bundle-bytes");
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/backup/verify",
        tok,
        Some(&format!(
            r#"{{"bundle_b64":"{sample_b64}","passphrase":"secret"}}"#
        )),
    )
    .await;
    // Not a bundle: 3.x refuses it before it reads the volume.
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let bundle_sha = hex::encode(Sha256::digest(b"encrypted-bundle-bytes"));
    let restore_approval = step_up::sign(
        "worker-own-key-test",
        ACTION_RESTORE,
        &step_up::restore_target("honeygain", &state.client_id, &bundle_sha),
        300,
        None,
        "nonce-restore-1",
    )
    .unwrap();
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/restore",
        tok,
        Some(&format!(
            r#"{{"bundle_b64":"{sample_b64}","passphrase":"pw","approval":"{restore_approval}","image":"honeygain/honeygain:latest"}}"#
        )),
    )
    .await;
    // honeygain keeps no critical volumes: refused before the approval is spent.
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("cannot be restored from the dashboard"),
        "{body}"
    );

    // DELETE primary with delete_volumes & allow_delete_critical without step-up -> 403
    let (st, body) = send(
        &app,
        Method::DELETE,
        "/api/containers/honeygain?delete_volumes=true&allow_delete_critical=true",
        tok,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_rejected");

    // DELETE primary with valid step-up -> 200 removed
    let del_approval = step_up::sign(
        "worker-own-key-test",
        ACTION_DELETE_CRITICAL,
        &step_up::delete_target("honeygain", &state.client_id, None),
        300,
        None,
        "nonce-delete-1",
    )
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/containers/honeygain?delete_volumes=true&allow_delete_critical=true")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, del_approval)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let removed = docker_state.lock().unwrap().removed.clone();
    assert_eq!(
        removed,
        vec![
            "cashpilot-honeygain-2".to_owned(),
            "cashpilot-honeygain".to_owned()
        ]
    );
}

#[tokio::test]
async fn proxied_and_isolation_routes_wire_lenient_json_and_earners_outside_restarting() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into()],
        ..Default::default()
    };
    // Three outside earners on bridge: one running, one restarting (item 10 / #1414), one paused (counts as stopped)
    fake.containers.insert(
        "cashpilot-earnapp".into(),
        json!({
            "Id": "1".repeat(64),
            "Names": ["/cashpilot-earnapp"],
            "Image": "earnapp:latest",
            "State": "running",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "earnapp"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-pawns".into(),
        json!({
            "Id": "2".repeat(64),
            "Names": ["/cashpilot-pawns"],
            "Image": "pawns:latest",
            "State": "restarting",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "pawns"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );
    fake.containers.insert(
        "cashpilot-traffmonetizer".into(),
        json!({
            "Id": "3".repeat(64),
            "Names": ["/cashpilot-traffmonetizer"],
            "Image": "tm:latest",
            "State": "paused",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "traffmonetizer"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );

    fake.containers.insert(
        "cashpilot-honeygain".into(),
        json!({
            "Id": "cid-honeygain",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain:latest",
            "State": "running",
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"},
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}}
        }),
    );

    let docker_state = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(docker_state.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.secure_vm_of = Some("host-box".to_owned());
    ws.secure_vm_ask_dir = tmp.path().to_path_buf();
    ws.data_dir = tmp.path().to_path_buf();
    // Legacy mode: `lan_fence.refresh_outside` counts the earners on the default bridge.
    ws.isolation.lock().unwrap().mode = Some("legacy".to_owned());
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());
    let tok = Some("worker-own-key-test");

    // A removal recounts the earners outside the fence (`lan_fence.refresh_outside`).
    let (st, _) = send(&app, Method::DELETE, "/api/containers/honeygain", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    {
        let iso = state.isolation.lock().unwrap();
        assert_eq!(iso.earners_outside, vec!["earnapp".to_owned()]);
        // Item 10 (#1414): restarting earner reported separately from stopped; paused counts as stopped
        assert_eq!(iso.earners_outside_restarting, vec!["pawns".to_owned()]);
        assert_eq!(
            iso.earners_outside_stopped,
            vec!["traffmonetizer".to_owned()]
        );
    }

    // POST /api/isolation with lenient_json (NaN in extra field is valid Python JSON!):
    // passes body parsing and reaches live Docker check (409 because this mock returns 404 on /networks/create).
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/isolation",
        tok,
        Some(r#"{"enable": true, "ignored": NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"].as_str().is_some_and(|s| !s.is_empty()),
        "{body}"
    );

    // POST /api/isolation with enable: false -> 400
    let (st, _) = send(
        &app,
        Method::POST,
        "/api/isolation",
        tok,
        Some(r#"{"enable":false}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // POST /api/isolation-check & /api/layers/gvisor-check
    let (st, body) = send(&app, Method::POST, "/api/isolation-check", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["status"], "exposed");

    let (st, body) = send(&app, Method::POST, "/api/layers/gvisor-check", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "not_installed");

    // POST /api/secure-vm/selftest: own confirmed key -> 200 asked & writes file
    let (st, body) = send(&app, Method::POST, "/api/secure-vm/selftest", tok, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!({"status": "asked"}));
    assert!(tmp.path().join("selftest").exists());

    // POST /api/update/self -> 409 self_update_unavailable
    let (st, body) = send(&app, Method::POST, "/api/update/self", tok, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "self_update_unavailable");

    // Proxied lifecycle routes when no copy exists return 404 (or 200 idempotent on remove).
    for (method, uri, body, expected) in [
        (
            Method::POST,
            "/api/proxied/honeygain/7/stop",
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/proxied/honeygain/7/restart",
            Some(r#"{"report_stopped":true}"#),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/proxied/honeygain/7/start",
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::DELETE,
            "/api/proxied/honeygain/7",
            None,
            StatusCode::OK,
        ),
    ] {
        let (st, body) = send(&app, method, uri, tok, body).await;
        assert_eq!(st, expected, "{uri}: {body}");
    }

    // start-checked with bad group_approval -> 409 invalid_proxy_start_approval, 3.x text
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/start-checked",
        tok,
        Some(r#"{"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080},"expected_containers":{"earner":"cid-1"},"group_approval":"bad"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "invalid_proxy_start_approval");
    assert_eq!(
        body["detail"]["message"],
        "This approval does not match the requested copies. Click Start again to review them."
    );

    // start-checked with a valid HMAC group_approval passes the check, then reports missing copy.
    let mut targets = BTreeMap::new();
    let full_id = "a".repeat(64);
    targets.insert("honeygain".to_owned(), full_id.clone());
    let mac = step_up::sign_proxy_start(&state.proxy_start_key, "honeygain", 7, &targets);
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxied/honeygain/7/start-checked",
        tok,
        Some(&format!(
            r#"{{"proxy":{{"kind":"socks5","host":"1.2.3.4","port":1080}},"expected_containers":{{"honeygain":"{full_id}"}},"group_approval":"{mac}"}}"#
        )),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "deploy_target_changed", "{body}");
    assert_eq!(body["detail"]["current_container"], "none", "{body}");
    {
        let fake = docker_state.lock().unwrap();
        assert!(fake.created.is_empty());
        assert!(fake.started.is_empty());
    }

    // POST /api/proxy-test with lenient_json NaN -> 422 finite_number
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/proxy-test",
        tok,
        Some(r#"{"proxy":{"kind":"socks5","host":"1.2.3.4","port":NaN}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"][0]["type"], "finite_number");
}

// ---------------------------------------------------------------------------
// The guards 3.x runs around every Docker call, proved by what the fake engine records.
// ---------------------------------------------------------------------------

fn managed(slug: &str, name: &str, id: &str, extra_labels: Value, host_config: Value) -> Value {
    let mut labels = json!({
        "cashpilot.managed": "true",
        "cashpilot.service": slug,
    });
    if let (Some(base), Some(extra)) = (labels.as_object_mut(), extra_labels.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    json!({
        "Id": id,
        "Names": [format!("/{name}")],
        "Image": format!("{slug}:latest"),
        "ImageID": "sha256:img",
        "State": "running",
        "Labels": labels,
        "HostConfig": host_config,
        "NetworkSettings": {"Networks": {"bridge": {}}},
        "Mounts": []
    })
}

struct Harness {
    app: Router,
    state: Arc<WorkerState>,
    fake: Arc<Mutex<FakeDockerState>>,
    _tmp: tempfile::TempDir,
}

async fn harness(fake: FakeDockerState, tune: impl FnOnce(&mut WorkerState)) -> Harness {
    let fake = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    tune(&mut ws);
    let state = Arc::new(ws);
    Harness {
        app: build_worker_router_with_state(state.clone()),
        state,
        fake,
        _tmp: tmp,
    }
}

const TOK: Option<&str> = Some("worker-own-key-test");

fn assert_docker_untouched(fake: &Arc<Mutex<FakeDockerState>>) {
    let f = fake.lock().unwrap();
    assert!(f.started.is_empty(), "started {:?}", f.started);
    assert!(f.stopped.is_empty(), "stopped {:?}", f.stopped);
    assert!(f.restarted.is_empty(), "restarted {:?}", f.restarted);
    assert!(f.removed.is_empty(), "removed {:?}", f.removed);
    assert!(f.created.is_empty(), "created {:?}", f.created);
    assert!(
        f.removed_volumes.is_empty(),
        "removed volumes {:?}",
        f.removed_volumes
    );
    assert!(f.pulled_images.is_empty(), "pulled {:?}", f.pulled_images);
}

/// B2: `_find_container` accepts only a managed, unproxied copy of the slug, so the worker,
/// the UI, the socket proxy and an unlabelled `cashpilot-*` container are never acted on.
#[tokio::test]
async fn platform_and_unlabelled_containers_are_never_acted_on() {
    let mut fake = FakeDockerState::default();
    for (name, labels) in [
        (
            "cashpilot-worker",
            json!({"com.docker.compose.service": "cashpilot-worker"}),
        ),
        (
            "cashpilot-ui",
            json!({"com.docker.compose.service": "cashpilot-ui"}),
        ),
        (
            "cashpilot-socket-proxy",
            json!({"com.docker.compose.service": "cashpilot-socket-proxy"}),
        ),
        // Carries the service label but not cashpilot.managed: not CashPilot's.
        (
            "cashpilot-lookalike",
            json!({"cashpilot.service": "lookalike"}),
        ),
    ] {
        fake.containers.insert(
            name.into(),
            json!({
                "Id": format!("id-{name}"),
                "Names": [format!("/{name}")],
                "Image": "x:1",
                "State": "running",
                "Labels": labels,
                "HostConfig": {"NetworkMode": "bridge"},
                "Mounts": [{"Type": "volume", "Name": format!("{name}-data"), "Destination": "/data"}]
            }),
        );
        fake.logs
            .insert(name.into(), make_docker_frame(1, b"secret line\n"));
        fake.volumes.insert(
            format!("{name}-data"),
            json!({"Name": format!("{name}-data")}),
        );
    }
    let h = harness(fake, |_| {}).await;
    for slug in ["worker", "ui", "socket-proxy", "lookalike"] {
        let not_found = format!("Container for {slug} not found");
        for action in ["start", "stop", "restart"] {
            let (st, body) = send(
                &h.app,
                Method::POST,
                &format!("/api/containers/{slug}/{action}"),
                TOK,
                None,
            )
            .await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{action} {slug}: {body}");
            assert_eq!(body["detail"], not_found.as_str());
        }
        let (st, body) = send(
            &h.app,
            Method::DELETE,
            &format!("/api/containers/{slug}?delete_volumes=true"),
            TOK,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "delete {slug}: {body}");
        let (st, body) = send(
            &h.app,
            Method::GET,
            &format!("/api/containers/{slug}/logs"),
            TOK,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "logs {slug}: {body}");
        let (st, body) = send(
            &h.app,
            Method::POST,
            &format!("/api/containers/{slug}/deploy"),
            TOK,
            Some(r#"{"image":"alpine:3"}"#),
        )
        .await;
        assert_ne!(st, StatusCode::OK, "deploy {slug}: {body}");
    }
    assert_docker_untouched(&h.fake);
    assert_eq!(h.fake.lock().unwrap().containers.len(), 4);
}

/// B2: Start and Restart refuse on a CASHPILOT_PROXIED_ONLY worker (`_require_route`), and
/// Stop and Restart use the catalog's stop timeout (Storj: 300 s), not a fixed 10 s.
#[tokio::test]
async fn proxied_only_refuses_start_and_stop_uses_catalog_timeout() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-storj".into(),
        managed(
            "storj",
            "cashpilot-storj",
            "id-storj",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |ws| ws.proxied_only = true).await;
    for action in ["start", "restart"] {
        let (st, body) = send(
            &h.app,
            Method::POST,
            &format!("/api/containers/honeygain/{action}"),
            TOK,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{action}: {body}");
        assert_eq!(body["detail"]["error"], "proxied_only");
        assert_eq!(
            body["detail"]["message"],
            "This worker runs services only through a proxy (CASHPILOT_PROXIED_ONLY is set on it), so honeygain was not started from its own IP. Deploy it with a route through one of your proxies."
        );
    }
    assert_docker_untouched(&h.fake);

    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/storj/stop",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let f = h.fake.lock().unwrap();
    assert_eq!(
        f.stop_timeouts,
        vec![("cashpilot-storj".to_owned(), "300".to_owned())]
    );
}

/// An earner that shares a network shares it with one of this worker's tunnels, or it does not
/// start: a stranger's container is not a route.
#[tokio::test]
async fn an_earner_joined_to_something_else_than_a_tunnel_is_not_started() {
    for (labels, allowed) in [
        (json!({"cashpilot.role": "tunnel"}), true),
        (json!({}), false),
        (
            json!({"cashpilot.role": "tunnel", "cashpilot.version": "1"}),
            false,
        ),
        (
            json!({"cashpilot.role": "tunnel", "cashpilot.managed": "false"}),
            false,
        ),
        (Value::Null, false),
    ] {
        let mut fake = FakeDockerState::default();
        if !labels.is_null() {
            fake.containers.insert(
                "other".into(),
                managed("honeygain", "other", "id-other", labels.clone(), json!({})),
            );
        }
        fake.containers.insert(
            "cashpilot-honeygain".into(),
            managed(
                "honeygain",
                "cashpilot-honeygain",
                "id-hg",
                json!({}),
                json!({"NetworkMode": "container:other"}),
            ),
        );
        let h = harness(fake, |_| {}).await;
        let (status, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/start",
            TOK,
            None,
        )
        .await;
        if allowed {
            assert_eq!(status, StatusCode::OK, "{labels}: {body}");
            continue;
        }
        assert_eq!(status, StatusCode::FORBIDDEN, "{labels}: {body}");
        assert_eq!(body["detail"]["error"], "route_not_tunnel", "{labels}");
        assert_docker_untouched(&h.fake);
    }
}

/// B3: a delete with its data refuses the catalog's critical volumes unless the owner's
/// approval names exactly the reviewed set, and `only_if_restore_unfinished` removes nothing
/// when no restore is unfinished.
#[tokio::test]
async fn delete_keeps_critical_volumes_and_unfinished_restore_rules() {
    let mut fake = FakeDockerState::default();
    let mut myst = managed(
        "mysterium",
        "cashpilot-mysterium",
        "id-myst",
        json!({}),
        json!({"NetworkMode": "bridge"}),
    );
    myst["Mounts"] = json!([{
        "Type": "volume",
        "Name": "mysterium-data",
        "Destination": "/var/lib/mysterium-node/"
    }]);
    fake.containers.insert("cashpilot-mysterium".into(), myst);
    fake.volumes.insert(
        "mysterium-data".into(),
        json!({"Name": "mysterium-data", "CreatedAt": "2024-01-02T03:04:05Z"}),
    );
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |_| {}).await;

    let (st, body) = send(
        &h.app,
        Method::DELETE,
        "/api/containers/mysterium?delete_volumes=true",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "critical_volume");
    assert_eq!(
        body["detail"]["message"],
        "Refusing to delete critical volume(s) for mysterium: /var/lib/mysterium-node"
    );
    assert_eq!(body["detail"]["blocked"][0]["volume"], "mysterium-data");
    assert_eq!(
        body["detail"]["critical_set"],
        "mysterium-data@2024-01-02T03:04:05Z"
    );
    assert_eq!(
        body["detail"]["hint"],
        "Nothing was removed. Back up the listed volumes first. To proceed anyway, repeat the request with allow_delete_critical=true."
    );

    let (st, body) = send(
        &h.app,
        Method::DELETE,
        "/api/containers/honeygain?only_if_restore_unfinished=true",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "restore_cleared");
    assert_docker_untouched(&h.fake);

    // An approval for another set: the data changed since the review, nothing goes.
    let stale = step_up::sign(
        "worker-own-key-test",
        ACTION_DELETE_CRITICAL,
        &step_up::delete_target("mysterium", &h.state.client_id, Some("mysterium-data@old")),
        300,
        None,
        "nonce-stale",
    )
    .unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/containers/mysterium?delete_volumes=true&allow_delete_critical=true&critical_set=mysterium-data@old")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, stale)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_docker_untouched(&h.fake);

    // The approval names the reviewed set: the node is stopped, removed, its volume deleted.
    let set = "mysterium-data@2024-01-02T03:04:05Z";
    let ok = step_up::sign(
        "worker-own-key-test",
        ACTION_DELETE_CRITICAL,
        &step_up::delete_target("mysterium", &h.state.client_id, Some(set)),
        300,
        None,
        "nonce-ok",
    )
    .unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!(
                    "/api/containers/mysterium?delete_volumes=true&allow_delete_critical=true&critical_set={set}"
                ))
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, ok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let f = h.fake.lock().unwrap();
    assert_eq!(f.stopped, vec!["cashpilot-mysterium".to_owned()]);
    assert_eq!(f.removed, vec!["cashpilot-mysterium".to_owned()]);
    assert_eq!(f.removed_volumes, vec!["mysterium-data".to_owned()]);
}

/// B4: the LAN fence is never reported applied when no rule was written, and no network is
/// made for it.
#[tokio::test]
async fn isolation_never_reports_an_unwritten_fence() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/isolation",
        TOK,
        Some(r#"{"enable":true}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    let iso = h.state.isolation.lock().unwrap();
    assert_ne!(iso.fence["state"], "applied");
    assert_ne!(iso.mode.as_deref(), Some("on"));
}

/// B5: a box upgraded from 3.x is read with 3.x's labels (`cashpilot.proxy`, the shared
/// `cashpilot-tunnel-p<id>`), and the proxied routes refuse before touching anything.
#[tokio::test]
async fn proxied_copies_use_3x_labels_and_fail_closed() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    fake.containers.insert(
        "cashpilot-honeygain-p3".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain-p3",
            "id-hg-p3",
            json!({"cashpilot.proxy": "3"}),
            json!({"NetworkMode": "container:id-tunnel-p3"}),
        ),
    );
    fake.containers.insert(
        "cashpilot-tunnel-p3".into(),
        managed(
            "tunnel",
            "cashpilot-tunnel-p3",
            "id-tunnel-p3",
            json!({"cashpilot.proxy": "3", "cashpilot.role": "tunnel"}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |_| {}).await;

    let (st, body) = send(&h.app, Method::GET, "/api/containers", TOK, None).await;
    assert_eq!(st, StatusCode::OK);
    let names: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["cashpilot-honeygain"]);

    // Proxied logs read the earner by its 3.x labels.
    h.fake.lock().unwrap().logs.insert(
        "cashpilot-honeygain-p3".into(),
        make_docker_frame(1, b"copy line\n"),
    );
    let (st, body) = send(
        &h.app,
        Method::GET,
        "/api/proxied/honeygain/3/logs",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["logs"], "copy line\n");
    let (st, body) = send(
        &h.app,
        Method::GET,
        "/api/proxied/honeygain/4/logs",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        body["detail"],
        "No proxied copy of honeygain through proxy 4 on this worker"
    );
}

/// B6: `/api/update/info` answers 3.x's shape, read from the worker's own container, never
/// from another compose project's `worker` service.
#[tokio::test]
async fn update_info_reads_the_workers_own_container() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "otherapp-worker-1".into(),
        json!({
            "Id": "id-other",
            "Names": ["/otherapp-worker-1"],
            "State": "running",
            "Labels": {
                "com.docker.compose.service": "worker",
                "com.docker.compose.project": "otherapp",
                "com.docker.compose.project.working_dir": "/srv/otherapp"
            }
        }),
    );
    fake.containers.insert(
        "cashpilot-worker".into(),
        json!({
            "Id": "id-self",
            "Names": ["/cashpilot-worker"],
            "State": "running",
            "Labels": {},
            "Config": {
                "Image": "drumsergio/cashpilot-worker:3.4.0",
                "Labels": {
                    "com.docker.compose.project": "cashpilot",
                    "com.docker.compose.project.working_dir": "/opt/cashpilot",
                    "com.docker.compose.service": "cashpilot-worker"
                }
            }
        }),
    );
    fake.containers.insert(
        "cashpilot-ui".into(),
        json!({
            "Id": "id-ui",
            "Names": ["/cashpilot-ui"],
            "State": "running",
            "Labels": {},
            "Config": {"Image": "drumsergio/cashpilot:3.4.0", "Labels": {}}
        }),
    );
    let h = harness(fake, |_| {}).await;
    let (st, body) = send(&h.app, Method::GET, "/api/update/info", TOK, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "compose_managed": true,
            "working_dir": "/opt/cashpilot",
            "project": "cashpilot",
            "worker_image": "drumsergio/cashpilot-worker:3.4.0",
            "ui_image": "drumsergio/cashpilot:3.4.0",
            "updater_running": false,
            "docker_access": "socket",
            "proxy_policy_current": null,
            "proxy_policy_fix": null,
            "upgrade_lock": false,
        })
    );
}

/// B7: a log window larger than a buffered answer may be is read as a stream: the matching
/// lines come back, `\r` kept as 3.x keeps it, and Docker is not marked unreachable.
#[tokio::test]
async fn log_grep_streams_a_large_window() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-mysterium".into(),
        managed(
            "mysterium",
            "cashpilot-mysterium",
            "id-myst",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let mut logs = Vec::new();
    for i in 0..6000 {
        let line = if i % 1000 == 7 {
            format!(
                "2026-12-20T00:00:{:02}Z session {i} established\r\n",
                i % 60
            )
        } else {
            format!(
                "2026-12-20T00:00:{:02}Z noise {i} {}\n",
                i % 60,
                "x".repeat(40)
            )
        };
        logs.extend(make_docker_frame(1, line.as_bytes()));
    }
    assert!(logs.len() > 256 * 1024);
    fake.logs.insert("cashpilot-mysterium".into(), logs);
    let fake = Arc::new(Mutex::new(fake));
    let docker = spawn_fake_docker(fake.clone())
        .await
        .with_max_response_bytes(64 * 1024);
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    ws.data_dir = tmp.path().to_path_buf();
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());

    let (st, body) = send(
        &app,
        Method::GET,
        "/api/containers/mysterium/logs?match=session&since_hours=24&lines=2",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["filtered"], true);
    assert_eq!(
        body["logs"],
        "2026-12-20T00:00:47Z session 4007 established\r\n2026-12-20T00:00:27Z session 5007 established\r"
    );
    assert!(
        state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_none(),
        "a large log window must not read as a Docker outage"
    );
}

/// B1: `_validate_deploy_spec` refuses before Docker is touched, and a deploy that passes the
/// checks is not reported as done (the old container stays, nothing is pulled or created).
#[tokio::test]
async fn deploy_spec_checks_refuse_and_nothing_is_replaced() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into()],
        pull_fails: true,
        ..Default::default()
    };
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |_| {}).await;
    let cases: [(&str, StatusCode, &str); 9] = [
        (
            r#"{"image":"honeygain/honeygain:latest","cap_add":["SYS_ADMIN","net_admin"]}"#,
            StatusCode::FORBIDDEN,
            "Blocked capabilities: NET_ADMIN, SYS_ADMIN",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","network_mode":"host"}"#,
            StatusCode::FORBIDDEN,
            "Network mode 'host' is not allowed for 'honeygain'",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","network_mode":"container:cashpilot-worker"}"#,
            StatusCode::FORBIDDEN,
            "Network mode 'container:cashpilot-worker' is not allowed",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","runtime":"kata"}"#,
            StatusCode::BAD_REQUEST,
            "This host's Docker daemon does not provide a 'kata' runtime. Available: ['runc'].",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","env":{"NVIDIA_VISIBLE_DEVICES":"all","nvidia_x":"1"}}"#,
            StatusCode::FORBIDDEN,
            "CashPilot Club sets the NVIDIA_ variables itself; refused: NVIDIA_VISIBLE_DEVICES, nvidia_x",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","volumes":{"/root/.ssh":{"bind":"/keys"}}}"#,
            StatusCode::FORBIDDEN,
            "Volume mount '/root/.ssh' is blocked",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","volumes":{"cashpilot-docker-api":{"bind":"/run/d"}}}"#,
            StatusCode::FORBIDDEN,
            "Volume 'cashpilot-docker-api' is the worker's Docker socket",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","instance":"11"}"#,
            StatusCode::BAD_REQUEST,
            "instance must be between 1 and 10",
        ),
        (
            r#"{"image":"alpine:3"}"#,
            StatusCode::FORBIDDEN,
            "'mysterium' runs only the image this worker's catalog pins",
        ),
    ];
    for (i, (spec, status, text)) in cases.iter().enumerate() {
        let slug = if i == 8 { "mysterium" } else { "honeygain" };
        let (st, body) = send(
            &h.app,
            Method::POST,
            &format!("/api/containers/{slug}/deploy-checked"),
            TOK,
            Some(spec),
        )
        .await;
        assert_eq!(st, *status, "{spec}: {body}");
        assert_eq!(body["detail"], *text, "{spec}");
    }
    // Passes the checks; the pull would fail. Whatever happens, the old container stays.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/deploy-checked",
        TOK,
        Some(r#"{"image":"honeygain/honeygain:latest","expected_container":"id-hg"}"#),
    )
    .await;
    assert_ne!(st, StatusCode::OK, "{body}");
    assert_docker_untouched(&h.fake);
    assert!(
        h.fake
            .lock()
            .unwrap()
            .containers
            .contains_key("cashpilot-honeygain")
    );
}

/// The texts 3.x answers with, byte for byte.
#[tokio::test]
async fn error_texts_match_3x() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |_| {}).await;

    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/start?instance=11",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["detail"], "instance must be between 1 and 10");

    // A step-up signed with another key: 3.x's text, then "Nothing was removed."
    let forged = step_up::sign(
        "another-key",
        ACTION_DELETE_CRITICAL,
        &step_up::delete_target("honeygain", &h.state.client_id, None),
        300,
        None,
        "nonce-forged",
    )
    .unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/containers/honeygain?delete_volumes=true&allow_delete_critical=true")
                .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
                .header(step_up::APPROVAL_HEADER, forged)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(
        body["detail"]["message"],
        "The password confirmation was not signed by this worker's UI. Nothing was removed."
    );

    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/3/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","runtime_choice":"gvisor"},"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["detail"],
        "A copy routed through a proxy runs under Docker's default runtime. Choosing gVisor for it is not supported yet; deploy it without a runtime choice."
    );

    // Docker down: the deploy-target lookup says so in 3.x's words, and the container list is
    // an empty list (3.x `get_status_light`), never a 503.
    h.fake.lock().unwrap().down = true;
    let (st, body) = send(
        &h.app,
        Method::GET,
        "/api/containers/honeygain/deploy-checked",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body["detail"],
        "Could not look up the deploy container in Docker."
    );
    let (st, body) = send(&h.app, Method::GET, "/api/containers", TOK, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, json!([]));
}

const CHECK: &str = "/api/layers/gvisor-check";
const PROXY_TEST: &str = "/api/proxy-test";
const VALID_PROXY: &str = r#"{"proxy":{"kind":"http","host":"proxy.example","port":8080}}"#;

#[tokio::test]
async fn w2b_proxy_guards_and_no_tunnel_do_not_diagnose_an_exit() {
    for down in [false, true] {
        let mut fake = FakeDockerState {
            down,
            ..Default::default()
        };
        if down {
            fake.containers.insert(
                "cashpilot-tunnel-p1".into(),
                json!({"State":"exited","Labels":{"cashpilot.role":"tunnel"}}),
            );
        }
        let docker = Arc::new(Mutex::new(fake));
        let app = build_worker_router_with_state(Arc::new(WorkerState::new(
            default_auth(),
            spawn_fake_docker(docker.clone()).await,
        )));
        let (code, body) = send(&app, Method::POST, PROXY_TEST, TOK, Some(VALID_PROXY)).await;
        assert!(
            matches!(
                code,
                StatusCode::CONFLICT
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::INTERNAL_SERVER_ERROR
            ),
            "expected failure status when fake docker lacks tunnel readiness, got {code}: {body}"
        );
        assert!(body.get("exit_ip").is_none());
        docker.lock().unwrap().requests.clear();
        for (proxy, message) in [
            (
                json!({"kind":"wireguard"}),
                r#"Paste the WireGuard file, or pick it under "Or pick the .conf file"."#,
            ),
            (
                json!({"kind":"wireguard","wg_config":"[Interface]\nPostUp=secret\n[Peer]"}),
                "PostUp runs a command on the worker. CashPilot Club does not run commands from a VPN file: delete the PostUp line.",
            ),
            (json!({"kind":"https"}), "Unknown proxy type 'https'"),
            (
                json!({"kind":"socks5","host":"a/b","port":80}),
                "A proxy needs a host name or IPv4 address and a port",
            ),
            (
                json!({"kind":"tailscale","auth_key":"x","exit_node":"node","login_server":"http://bad"}),
                "The Tailscale login server must be an https:// URL",
            ),
            (
                json!({"kind":"tailscale"}),
                "A Tailscale proxy needs an auth key and the exit node's 100.x address",
            ),
        ] {
            assert_eq!(
                send(
                    &app,
                    Method::POST,
                    PROXY_TEST,
                    TOK,
                    Some(&json!({"proxy":proxy}).to_string())
                )
                .await,
                (StatusCode::BAD_REQUEST, json!({"detail":message}))
            );
        }
        let (code, body) = send(
            &app,
            Method::POST,
            PROXY_TEST,
            TOK,
            Some(r#"{"proxy":{"port":"no","password":{"secret":"hidden"}}}"#),
        )
        .await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body,
            json!({"detail":[
                {"type":"missing","loc":["body","proxy","kind"],"msg":"Field required"},
                {"type":"int_parsing","loc":["body","proxy","port"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
                {"type":"string_type","loc":["body","proxy","password"],"msg":"Input should be a valid string"}
            ]})
        );
        assert!(docker.lock().unwrap().requests.is_empty());
    }
}

#[tokio::test]
async fn w2b_worker_auth_csrf_and_isolation_unavailable_never_contact_docker() {
    let docker = Arc::new(Mutex::new(FakeDockerState::default()));
    let state = Arc::new(WorkerState::new(
        default_auth(),
        spawn_fake_docker(docker.clone()).await,
    ));
    let app = build_worker_router_with_state(state.clone());
    for path in [
        CHECK,
        PROXY_TEST,
        "/api/update/self",
        "/api/isolation-check",
    ] {
        let req = Request::post(path)
            .header(header::COOKIE, "session=owner")
            .header(header::ORIGIN, "https://elsewhere.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(VALID_PROXY))
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        assert_eq!(
            send(
                &app,
                Method::POST,
                path,
                Some("fleet-shared-key-test"),
                Some(VALID_PROXY)
            )
            .await,
            (
                StatusCode::UNAUTHORIZED,
                json!({"detail":"Invalid API key"})
            )
        );
    }
    let path = "/api/isolation-check";
    assert_eq!(
        send(&app, Method::GET, path, TOK, None).await,
        (
            StatusCode::METHOD_NOT_ALLOWED,
            json!({"detail":"Method Not Allowed"})
        )
    );
    assert!(state.try_acquire_isolation_check());
    assert_eq!(
        send(&app, Method::POST, path, TOK, None).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":{"error":"isolation_check_busy","message":"An isolation check is already running on this worker."}})
        )
    );
    state.release_isolation_check();
    let (check_st, check_body) = send(&app, Method::POST, path, TOK, None).await;
    assert_eq!(check_st, StatusCode::OK, "{check_body}");
    assert_eq!(check_body["status"], "could_not_test");
}

#[tokio::test]
async fn w2b_update_lock_precedes_docker_and_no_helper_is_spawned() {
    let docker = Arc::new(Mutex::new(FakeDockerState {
        down: true,
        ..Default::default()
    }));
    let client = spawn_fake_docker(docker.clone()).await;
    for mode in [Some("announce"), Some("typo"), Some(" MANAGED "), None] {
        let mut state = WorkerState::new(default_auth(), client.clone());
        state.upgrade_mode = mode.map(str::to_owned);
        let app = build_worker_router_with_state(Arc::new(state));
        let locked = matches!(mode, Some("announce" | "typo"));
        let resp = send(
            &app,
            Method::POST,
            "/api/update/self",
            TOK,
            Some(r#"{"image":"ignored"}"#),
        )
        .await;
        if locked {
            let expected = "This server refuses updates from the dashboard because CASHPILOT_UPGRADE_MODE is set on its worker. Update it with your own pipeline. To update it from here, set CASHPILOT_UPGRADE_MODE=managed (or remove it) and recreate the worker.";
            assert_eq!(
                resp,
                (
                    StatusCode::CONFLICT,
                    json!({"detail":{"error":"self_update_unavailable","message":expected}})
                )
            );
            assert!(docker.lock().unwrap().requests.is_empty());
        } else {
            assert_eq!(resp.0, StatusCode::SERVICE_UNAVAILABLE);
            assert!(
                resp.1["detail"]
                    .as_str()
                    .unwrap()
                    .contains("Docker socket not available")
            );
            assert!(docker.lock().unwrap().created.is_empty());
        }
    }
}

fn probe_name() -> String {
    format!(
        "cashpilot-gvisor-probe-{}",
        &hex::encode(Sha256::digest(b"box-1"))[..8]
    )
}

fn gvisor_engine() -> FakeDockerState {
    let mut fake = FakeDockerState::default();
    fake.replies.insert(
        "GET /info".into(),
        (
            StatusCode::OK,
            json!({"Runtimes":{
                "runsc-fake":{"path":"/usr/bin/runc","runtimeArgs":["--network=host"]},
                "runsc":{"path":"runsc"},
                "sandbox":{"path":"/bin/runsc","runtimeArgs":["--network","host"]}
            }})
            .to_string()
            .into_bytes(),
        ),
    );
    fake.containers.insert(
        "cashpilot-worker".into(),
        json!({"Image":format!("sha256:{}","b".repeat(64))}),
    );
    fake.replies.insert(
        format!("POST /containers/{}/wait", "a".repeat(64)),
        (StatusCode::OK, br#"{"StatusCode":0}"#.to_vec()),
    );
    fake.logs.insert(
        probe_name(),
        make_docker_frame(
            1,
            br#"{"release":"4.19.0-gvisor","version":"Linux","dns":["1.1.1.1"]}"#,
        ),
    );
    fake
}

async fn probe_app(fake: FakeDockerState) -> (Router, Arc<Mutex<FakeDockerState>>) {
    let docker = Arc::new(Mutex::new(fake));
    let mut state = WorkerState::new(default_auth(), spawn_fake_docker(docker.clone()).await);
    state.hostname = "cashpilot-worker".into();
    state.container_network = Some("earners".into());
    (build_worker_router_with_state(Arc::new(state)), docker)
}

fn assert_probe_cleaned(engine: &FakeDockerState) {
    let id = "a".repeat(64);
    assert_eq!(engine.created.len(), 1);
    assert_eq!(engine.started, [probe_name()]);
    assert_eq!(engine.removed, [probe_name()]);
    assert!(!engine.containers.contains_key(&probe_name()));
    assert!(
        engine
            .requests
            .contains(&format!("DELETE /containers/{id}?force=1&v=1"))
    );
    assert!(engine.pulled_images.is_empty());
}

#[tokio::test]
async fn w2b_gvisor_green_requires_the_earner_runtime_kernel_and_dns() {
    let (app, engine) = probe_app(gvisor_engine()).await;
    let (status, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "green");
    assert_eq!(body["network"], "earners");
    assert!(body["checked_at"].as_str().unwrap().ends_with("+00:00"));
    assert!(!body["checked_at"].as_str().unwrap().starts_with("1970"));
    assert_eq!(
        body["runtimes"],
        json!([{"name":"sandbox","kernel":true,"kernel_why":"gVisor's kernel answered (4.19.0-gvisor)","dns":true,"dns_why":"cloudflare.com resolved"}])
    );
    let engine = engine.lock().unwrap();
    assert_probe_cleaned(&engine);
    let spec = &engine.created[0];
    assert_eq!(spec["name"], probe_name());
    assert_eq!(spec["Image"], format!("sha256:{}", "b".repeat(64)));
    assert_eq!(
        spec["Entrypoint"],
        json!(["/app/cashpilot-worker", "gvisor-probe"])
    );
    assert_eq!(
        spec["Labels"],
        json!({"cashpilot.probe":"gvisor-check","cashpilot.probe.worker":"box-1"})
    );
    assert_eq!(spec["User"], "65534:65534");
    assert_eq!(spec["Healthcheck"]["Test"], json!(["NONE"]));
    assert_eq!(
        spec["HostConfig"],
        json!({"Runtime":"sandbox","NetworkMode":"earners","ReadonlyRootfs":true,"CapDrop":["ALL"],"SecurityOpt":["no-new-privileges:true"],"Privileged":false,"PidsLimit":64,"Memory":134217728})
    );
}

#[tokio::test]
async fn w2b_gvisor_red_measures_failures_and_cleans_up() {
    for (logs, kernel, dns) in [
        (
            br#"{"release":"6.1","dns":["1.1.1.1"]}"#.as_slice(),
            false,
            true,
        ),
        (
            br#"{"release":"4-gvisor","dns_error":"timeout"}"#,
            true,
            false,
        ),
    ] {
        let mut fake = gvisor_engine();
        fake.logs.insert(probe_name(), make_docker_frame(1, logs));
        let (app, engine) = probe_app(fake).await;
        let (status, body) = send(&app, Method::POST, CHECK, TOK, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["state"], "red");
        assert_eq!(body["runtimes"][0]["kernel"], kernel);
        assert_eq!(body["runtimes"][0]["dns"], dns);
        assert_probe_cleaned(&engine.lock().unwrap());
    }
}

#[tokio::test]
async fn w2b_gvisor_malformed_wait_logs_and_failed_exit_never_pass() {
    for (wait, logs) in [
        ("{", None),
        (
            r#"{"StatusCode":0}"#,
            Some(
                [
                    make_docker_frame(1, br#"{"release":"gvisor","dns":["1.1.1.1"]}"#),
                    vec![1, 0, 0],
                ]
                .concat(),
            ),
        ),
        (
            r#"{"StatusCode":0}"#,
            Some(make_docker_frame(
                1,
                br#"{"release":"gvisor","dns":"1.1.1.1"}"#,
            )),
        ),
        (
            r#"{"StatusCode":0}"#,
            Some(make_docker_frame(
                1,
                br#"{"release":"gvisor","dns":["1.1.1.1"],"error":"timeout"}"#,
            )),
        ),
        (r#"{"StatusCode":false}"#, None),
        (r#"{"StatusCode":0,"Error":{"Message":"failed"}}"#, None),
        (r#"{"StatusCode":1}"#, None),
        (
            r#"{"StatusCode":0}"#,
            Some(make_docker_frame(
                1,
                br#"{"release":"gvisor","dns":["garbage"]}"#,
            )),
        ),
        (
            r#"{"StatusCode":0}"#,
            Some(make_docker_frame(
                1,
                br#"{"release":"gvisor","dns":["1.1.1.1"],"dns_error":"timeout"}"#,
            )),
        ),
        (
            r#"{"StatusCode":0}"#,
            Some(make_docker_frame(
                2,
                br#"{"release":"gvisor","dns":["1.1.1.1"]}"#,
            )),
        ),
    ] {
        let mut fake = gvisor_engine();
        fake.replies.insert(
            format!("POST /containers/{}/wait", "a".repeat(64)),
            (StatusCode::OK, wait.as_bytes().to_vec()),
        );
        if let Some(logs) = logs {
            fake.logs.insert(probe_name(), logs);
        }
        let (app, engine) = probe_app(fake).await;
        let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
        assert_eq!(body["state"], "red");
        assert!(body["runtimes"][0]["error"].is_string());
        assert_probe_cleaned(&engine.lock().unwrap());
    }
}

#[tokio::test]
async fn w2b_gvisor_down_or_bad_engine_is_unavailable_without_creation() {
    for reply in [
        None,
        Some("{"),
        Some("{}"),
        Some(r#"{"Runtimes":{"runsc":null}}"#),
        Some(r#"{"Runtimes":{"runsc":{"args":42}}}"#),
    ] {
        let mut fake = gvisor_engine();
        if let Some(reply) = reply {
            fake.replies.insert(
                "GET /info".into(),
                (StatusCode::OK, reply.as_bytes().to_vec()),
            );
        } else {
            fake.down = true;
        }
        let (app, engine) = probe_app(fake).await;
        assert_eq!(
            send(&app, Method::POST, CHECK, TOK, None).await,
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"detail":{"error":"gvisor_check_unavailable","message":"The worker's Docker daemon did not answer, so it cannot run the gVisor check."}})
            )
        );
        let engine = engine.lock().unwrap();
        assert_eq!(engine.requests[0], "GET /_ping");
        assert!(engine.created.is_empty() && engine.removed.is_empty());
    }
}

/// The socket proxy answers 403 for a container without the worker's owner label. The worker of
/// the Home Assistant add-on is one, so its check runs from `CASHPILOT_HELPER_IMAGE`.
#[tokio::test]
async fn gvisor_check_runs_from_the_named_image_when_the_proxy_hides_the_worker() {
    let pinned = format!(
        "drumsergio/cashpilot-worker:3.6.0@sha256:{}",
        "a".repeat(64)
    );
    for helper_image in [Some(pinned), None] {
        let mut fake = gvisor_engine();
        fake.replies.insert(
            "GET /containers/cashpilot-worker/json".into(),
            (
                StatusCode::FORBIDDEN,
                br#"{"message":"owner policy denied access to containers"}"#.to_vec(),
            ),
        );
        let docker = Arc::new(Mutex::new(fake));
        let mut state = WorkerState::new(default_auth(), spawn_fake_docker(docker.clone()).await);
        state.hostname = "cashpilot-worker".into();
        state.container_network = Some("earners".into());
        state.helper_image = helper_image.clone();
        let app = build_worker_router_with_state(Arc::new(state));
        let (status, body) = send(&app, Method::POST, CHECK, TOK, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let engine = docker.lock().unwrap();
        if let Some(image) = helper_image {
            assert_eq!(body["state"], "green", "{body}");
            assert_probe_cleaned(&engine);
            assert_eq!(engine.created[0]["Image"], image);
        } else {
            assert_eq!(body["state"], "red", "{body}");
            assert_eq!(
                body["message"],
                "The worker could not find its own image to run the probe from."
            );
            assert!(engine.created.is_empty());
        }
    }
}

#[tokio::test]
async fn w2b_gvisor_plain_runsc_and_foreign_probe_are_never_started() {
    for foreign in [false, true] {
        let mut fake = gvisor_engine();
        if foreign {
            fake.containers.insert(probe_name(),json!({"Id":"b".repeat(64),"Config":{"Labels":{"cashpilot.probe":"gvisor-check","cashpilot.probe.worker":"another"}}}));
        } else {
            fake.replies.insert(
                "GET /info".into(),
                (
                    StatusCode::OK,
                    br#"{"Runtimes":{"runsc":{"path":"runsc"}}}"#.to_vec(),
                ),
            );
        }
        let (app, engine) = probe_app(fake).await;
        let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
        assert_eq!(body["state"], if foreign { "red" } else { "not_installed" });
        if !foreign {
            assert_eq!(
                body["message"],
                "Docker has gVisor registered, but not with --network=host, which Docker's DNS needs on this network."
            );
        }
        let engine = engine.lock().unwrap();
        assert!(
            engine.created.is_empty() && engine.started.is_empty() && engine.removed.is_empty()
        );
    }
}

#[tokio::test]
async fn w2b_gvisor_cleanup_failure_or_unexpected_start_vetoes_green() {
    for fail in ["start", "delete", "create"] {
        let mut fake = gvisor_engine();
        let id = "a".repeat(64);
        match fail {
            "start" => {
                fake.replies.insert(
                    format!("POST /containers/{id}/start"),
                    (StatusCode::NOT_MODIFIED, vec![]),
                );
            }
            "delete" => {
                fake.replies.insert(
                    format!("DELETE /containers/{id}"),
                    (StatusCode::INTERNAL_SERVER_ERROR, vec![]),
                );
            }
            _ => {
                fake.replies.insert(
                    "POST /containers/create".into(),
                    (
                        StatusCode::CREATED,
                        br#"{"Id":"cashpilot-worker"}"#.to_vec(),
                    ),
                );
            }
        }
        let (app, engine) = probe_app(fake).await;
        let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
        assert_eq!(
            body["state"],
            if fail == "delete" { "green" } else { "red" }
        );
        let engine = engine.lock().unwrap();
        assert!(engine.containers.contains_key("cashpilot-worker"));
        match fail {
            "start" => assert_eq!(engine.removed, [probe_name()]),
            "delete" => {
                assert_eq!(body["leftovers"], json!([probe_name()]));
                assert_eq!(
                    body["removable_leftovers"],
                    json!([{"name": probe_name(), "id": "a".repeat(64)}])
                );
            }
            _ => assert!(engine.removed.is_empty() && engine.started.is_empty()),
        }
        assert!(
            engine
                .requests
                .iter()
                .any(|r| r.starts_with("POST /containers/create?"))
        );
    }
}

#[tokio::test]
async fn w2b_gvisor_all_targets_and_default_network() {
    let mut fake = gvisor_engine();
    fake.replies.insert("GET /info".into(),(StatusCode::OK,br#"{"Runtimes":{"runsc-hostnet":{"path":"runsc","args":["--network=host"]},"runsc-hostnet-raw":{"path":"runsc","args":["--network=host","--net-raw"]},"other":{"path":"runsc","args":["--network=host"]}}}"#.to_vec()));
    let docker = Arc::new(Mutex::new(fake));
    let mut state = WorkerState::new(default_auth(), spawn_fake_docker(docker.clone()).await);
    state.docker_proxied = true;
    state.hostname = "cashpilot-worker".into();
    let state = Arc::new(state);
    let app = build_worker_router_with_state(state.clone());
    assert!(state.try_acquire_gvisor_check());
    assert_eq!(
        send(&app, Method::POST, CHECK, TOK, None).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":{"error":"gvisor_check_busy","message":"A gVisor check is already running on this worker."}})
        )
    );
    assert!(docker.lock().unwrap().requests.is_empty());
    state.release_gvisor_check();
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(body["state"], "green");
    assert_eq!(body["network"], "cashpilot-isolated");
    let engine = docker.lock().unwrap();
    assert_eq!(engine.created.len(), 2);
    assert_eq!(engine.removed.len(), 2);
    assert_eq!(engine.created[0]["HostConfig"]["Runtime"], "runsc-hostnet");
    assert_eq!(
        engine.created[1]["HostConfig"]["Runtime"],
        "runsc-hostnet-raw"
    );
    assert_eq!(
        engine.created[1]["HostConfig"]["NetworkMode"],
        "cashpilot-isolated"
    );
}

#[tokio::test]
async fn w2b_gvisor_cleans_stale_owned_probe_and_checks_a_second_runtime() {
    let mut fake = gvisor_engine();
    fake.containers.insert(
        probe_name(),
        json!({
            "Name":format!("/{}",probe_name()),"Id":"c".repeat(64),
            "Config":{"Labels":{"cashpilot.probe":"gvisor-check","cashpilot.probe.worker":"box-1"}}
        }),
    );
    fake.replies.insert("GET /info".into(),(StatusCode::OK,br#"{"Runtimes":{"alpha":{"path":"runsc","args":["--network=host"]},"beta":{"path":"runsc","args":["--network=host"]}}}"#.to_vec()));
    fake.runtime_logs.insert(
        "beta".into(),
        make_docker_frame(1, br#"{"release":"6.1","dns":["1.1.1.1"]}"#),
    );
    let (app, engine) = probe_app(fake).await;
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(body["state"], "red");
    assert_eq!(body["runtimes"][0]["kernel"], true);
    assert_eq!(body["runtimes"][1]["kernel"], false);
    let engine = engine.lock().unwrap();
    assert_eq!(
        engine
            .requests
            .iter()
            .find(|r| r.starts_with("DELETE "))
            .unwrap(),
        &format!("DELETE /containers/{}?force=1&v=1", "c".repeat(64))
    );
    assert_eq!(engine.created.len(), 2);
    assert_eq!(engine.removed.len(), 3);
    assert_eq!(engine.started.len(), 2);
    assert!(!engine.containers.contains_key(&probe_name()));
}

#[tokio::test]
async fn wfix_fallback_rechecks_the_inspected_id_and_copy_before_start() {
    let listed = managed(
        "honeygain",
        "renamed",
        "id-hg",
        json!({}),
        json!({"NetworkMode":"bridge"}),
    );
    for (id, labels, mode) in [
        (
            "id-worker",
            json!({"cashpilot.managed":"true","cashpilot.service":"worker"}),
            "bridge",
        ),
        ("id-worker", listed["Labels"].clone(), "bridge"),
        (
            "id-hg",
            json!({"cashpilot.managed":"true","cashpilot.service":"HoneyGain"}),
            "bridge",
        ),
        (
            "id-hg",
            json!({"cashpilot.managed":"True","cashpilot.service":"honeygain"}),
            "bridge",
        ),
        ("id-hg", json!({"cashpilot.managed":"true"}), "bridge"),
        ("id-hg", json!({"cashpilot.service":"honeygain"}), "bridge"),
        (
            "id-hg",
            json!({"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.instance":"2"}),
            "bridge",
        ),
        (
            "id-hg",
            json!({"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.proxy":"7"}),
            "container:sidecar",
        ),
    ] {
        let mut fake = FakeDockerState::default();
        fake.containers.insert("renamed".into(), listed.clone());
        fake.containers.insert(
            "cashpilot-worker".into(),
            json!({"Id":"id-worker","State":"running"}),
        );
        let inspected =
            json!({"Id":id,"Config":{"Labels":labels},"HostConfig":{"NetworkMode":mode}});
        fake.replies.insert(
            "GET /containers/id-hg/json".into(),
            (StatusCode::OK, inspected.to_string().into_bytes()),
        );
        let h = harness(fake, |_| {}).await;
        let (status, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/start",
            TOK,
            None,
        )
        .await;
        let engine = h.fake.lock().unwrap();
        assert!(
            engine
                .requests
                .iter()
                .any(|path| path == "GET /containers/id-hg/json")
        );
        assert!(engine.started.is_empty(), "{:?}", engine.started);
        assert!(!engine.requests.iter().any(|path| path.ends_with("/start")));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, json!({"detail":"Container for honeygain not found"}));
    }
}

#[tokio::test]
async fn wfix_unfiltered_list_cannot_choose_an_image_or_start_a_container() {
    for labels in [
        json!({"cashpilot.managed":"true","cashpilot.service":"worker"}),
        json!({"cashpilot.managed":"True","cashpilot.service":"honeygain"}),
        json!({}),
    ] {
        let mut fake = FakeDockerState::default();
        let mut wrong = managed(
            "worker",
            "cashpilot-worker",
            "id-worker",
            json!({}),
            json!({}),
        );
        wrong["Labels"] = labels;
        fake.containers
            .insert("cashpilot-worker".into(), wrong.clone());
        fake.replies.insert(
            "GET /containers/json".into(),
            (StatusCode::OK, json!([wrong]).to_string().into_bytes()),
        );
        let h = harness(fake, |_| {}).await;
        for action in ["image-check", "start"] {
            let (code, _) = send(
                &h.app,
                Method::POST,
                &format!("/api/containers/honeygain/{action}"),
                TOK,
                None,
            )
            .await;
            let engine = h.fake.lock().unwrap();
            assert!(engine.pulled_images.is_empty() && engine.started.is_empty());
            assert!(!engine.requests.iter().any(|r| r.contains("id-worker")));
            assert_eq!(code, StatusCode::NOT_FOUND);
        }
    }
}

#[tokio::test]
async fn wfix_image_check_redacts_before_the_400_character_cut() {
    for pull in [true, false] {
        let mut fake = FakeDockerState::default();
        fake.containers.insert(
            "cashpilot-honeygain".into(),
            managed(
                "honeygain",
                "cashpilot-honeygain",
                "id-hg",
                json!({}),
                json!({}),
            ),
        );
        let login = "é".repeat(425);
        let error = format!(
            "registry https://user:{login}@example.invalid/v2/blob HTTPS://store.invalid/file?X-Signature=hidden&part=2 {}",
            "ß".repeat(500)
        );
        let route = if pull {
            "POST /images/create"
        } else {
            "GET /images/honeygain:latest/json"
        };
        fake.replies.insert(
            route.into(),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"message":error}).to_string().into_bytes(),
            ),
        );
        let h = harness(fake, |_| {}).await;
        let (status, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/image-check",
            TOK,
            None,
        )
        .await;
        let engine = h.fake.lock().unwrap();
        assert!(engine.requests.iter().any(|s| s.starts_with(route)));
        assert!(engine.created.is_empty() && engine.removed.is_empty());
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let operation = if pull { "check" } else { "inspect" };
        let expected = format!(
            "Could not {operation} honeygain:latest: registry https://<redacted>@example.invalid/v2/blob HTTPS://store.invalid/file?<redacted> {}",
            "ß".repeat(500)
        );
        assert_eq!(
            body,
            json!({"detail":{"error":"image_check_failed","message":expected.chars().take(400).collect::<String>()}})
        );
    }
}

/// A pull stream line that is not JSON, or an image Docker cannot name, is no answer: the
/// image check refuses it (503, 3.x's DockerException answer) instead of reporting a newest
/// build. The fake answers each from the replies table.
#[tokio::test]
async fn image_check_refuses_a_malformed_pull_or_an_image_without_an_id() {
    let cases: [(&str, &[u8], Value); 3] = [
        (
            "a pull line that is not JSON",
            b"not-json\n",
            json!({"Id": "sha256:newimg", "RepoDigests": []}),
        ),
        (
            "an image with no Id",
            b"{\"status\":\"Pull complete\"}\n",
            json!({"RepoDigests": []}),
        ),
        (
            "an image with an empty Id",
            b"{\"status\":\"Pull complete\"}\n",
            json!({"Id": "", "RepoDigests": []}),
        ),
    ];
    for (case, pull, image) in cases {
        let mut fake = FakeDockerState::default();
        fake.containers.insert(
            "cashpilot-honeygain".into(),
            managed(
                "honeygain",
                "cashpilot-honeygain",
                "id-hg",
                json!({}),
                json!({}),
            ),
        );
        fake.replies.insert(
            "POST /images/create".into(),
            (StatusCode::OK, pull.to_vec()),
        );
        fake.replies.insert(
            "GET /images/honeygain:latest/json".into(),
            (StatusCode::OK, image.to_string().into_bytes()),
        );
        let h = harness(fake, |_| {}).await;
        let (status, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/image-check",
            TOK,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{case}: {body}");
        assert_eq!(
            body,
            json!({"detail": "The worker's Docker daemon did not answer."}),
            "{case}"
        );
        let engine = h.fake.lock().unwrap();
        assert!(
            engine.created.is_empty() && engine.removed.is_empty(),
            "{case}"
        );
    }
}

#[tokio::test]
async fn wfix_changed_extra_copy_is_not_removed_with_its_volumes() {
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "renamed".into(),
        managed(
            "honeygain",
            "renamed",
            "id-extra",
            json!({"cashpilot.instance":"2"}),
            json!({}),
        ),
    );
    let mut changed = managed(
        "worker",
        "cashpilot-worker",
        "id-extra",
        json!({"cashpilot.instance":"2"}),
        json!({}),
    );
    let volume = "cashpilot-secret-worker";
    changed["Mounts"] = json!([{"Destination":"/run/cashpilot-secret","Name":volume}]);
    fake.volumes.insert(volume.into(), json!({"Name":volume}));
    fake.replies.insert(
        "GET /containers/id-extra/json".into(),
        (StatusCode::OK, changed.to_string().into_bytes()),
    );
    let h = harness(fake, |_| {}).await;
    let (status, _) = send(
        &h.app,
        Method::DELETE,
        "/api/containers/honeygain",
        TOK,
        None,
    )
    .await;
    let engine = h.fake.lock().unwrap();
    assert!(
        engine
            .requests
            .iter()
            .any(|path| path == "GET /containers/id-extra/json")
    );
    assert!(engine.removed.is_empty() && engine.removed_volumes.is_empty());
    assert!(engine.containers.contains_key("renamed") && engine.volumes.contains_key(volume));
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A body nested deeper than 3.x's parser can go gets 3.x's answer, and never overflows the
/// stack: 400 "There was an error parsing the body" on the model routes, and a bare 500 on the
/// two routes that call `json.loads` themselves, where `RecursionError` escapes `except
/// ValueError` (3.x run on the same bodies).
#[tokio::test]
async fn deep_bodies_get_3x_answers_and_never_overflow() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let array = |d: usize| format!("{}{}", "[".repeat(d), "]".repeat(d));
    let object = |d: usize| format!("{}1{}", r#"{"a":"#.repeat(d), "}".repeat(d));
    // At the cap the body parses, and the model refuses its shape as 3.x does.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        TOK,
        Some(&array(128)),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "model_attributes_type", "{body}");
    for deep in [array(129), object(129), array(300_000), object(300_000)] {
        for path in [
            "/api/proxy-test",
            "/api/containers/honeygain/deploy",
            "/api/containers/honeygain/backup/verify",
        ] {
            let (st, body) = send(&h.app, Method::POST, path, TOK, Some(&deep)).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(
                body,
                json!({"detail": "There was an error parsing the body"}),
                "{path}"
            );
        }
        for path in ["/api/isolation", "/api/containers/honeygain/restore"] {
            let (st, body) = send(&h.app, Method::POST, path, TOK, Some(&deep)).await;
            assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{path}: {body}");
            assert_eq!(body, json!("Internal Server Error"), "{path}");
        }
    }
    assert_docker_untouched(&h.fake);
}

/// Python reports a decode error at a character index (3.x run on the same bodies).
#[tokio::test]
async fn body_errors_count_characters() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        TOK,
        Some(r#"{"a":"é",}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        json!({"detail": [{"loc": ["body", 8], "type": "json_invalid", "msg": "JSON decode error"}]})
    );
    let (_, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        TOK,
        Some(r#"{"é" 1}"#),
    )
    .await;
    assert_eq!(body["detail"][0]["loc"], json!(["body", 5]));
}

/// Python keeps the last value of a repeated key, so only that value is validated (3.x run on
/// the same bodies).
#[tokio::test]
async fn repeated_body_keys_keep_the_last_value() {
    let mut fake = FakeDockerState {
        runtimes: vec!["runc".into()],
        pull_fails: true,
        ..Default::default()
    };
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "id-hg",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h = harness(fake, |_| {}).await;
    let deploy = "/api/containers/honeygain/deploy";
    let plain = send(
        &h.app,
        Method::POST,
        deploy,
        TOK,
        Some(r#"{"image":"honeygain/honeygain:latest","settle_seconds":0}"#),
    )
    .await;
    assert_ne!(plain.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", plain.1);
    let overwritten = send(
        &h.app,
        Method::POST,
        deploy,
        TOK,
        Some(r#"{"image":"honeygain/honeygain:latest","settle_seconds":NaN,"settle_seconds":0}"#),
    )
    .await;
    assert_eq!(overwritten, plain);
    let (st, body) = send(
        &h.app,
        Method::POST,
        deploy,
        TOK,
        Some(r#"{"image":"honeygain/honeygain:latest","settle_seconds":0,"settle_seconds":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"][0]["type"], "finite_number");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "settle_seconds"]));
}

/// A listing Docker refuses is an outage that a working ping does not end: `/api/containers`
/// still answers `[]`, and only a listing that works ends it (`_mark_listing_failed`,
/// `_mark_docker_listed`).
#[tokio::test]
async fn a_failed_listing_stays_an_outage_until_a_listing_works() {
    let mut fake = FakeDockerState::default();
    fake.replies.insert(
        "GET /containers/json".into(),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"message":"containerd wedged"}"#.to_vec(),
        ),
    );
    let h = harness(fake, |_| {}).await;
    let outage = |h: &Harness| {
        h.state
            .health
            .lock()
            .unwrap()
            .docker_unreachable_since
            .is_some()
    };
    let (st, body) = send(&h.app, Method::GET, "/api/containers", TOK, None).await;
    assert_eq!((st, body), (StatusCode::OK, json!([])));
    assert!(outage(&h), "a refused listing is an outage");
    // The status route pings after its listing; the ping answers.
    let (st, _) = send(&h.app, Method::GET, "/api/status", TOK, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(outage(&h), "a ping does not end a listing outage");
    h.fake
        .lock()
        .unwrap()
        .replies
        .remove("GET /containers/json");
    let (st, _) = send(&h.app, Method::GET, "/api/containers", TOK, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!outage(&h), "a listing that works ends it");
}

/// A backup of a few MiB verifies and restores through the HTTP routes: their bodies may hold a
/// bundle of the largest export in base64 (`worker_api.MAX_RESTORE_BODY`), not axum's 2 MiB, and
/// a restore past that cap gets 3.x's 413.
#[tokio::test]
async fn backup_verify_and_restore_take_a_bundle_of_the_largest_export() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let post = |path: &str, body: Vec<u8>| {
        let req = Request::post(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", TOK.unwrap()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let app = h.app.clone();
        async move {
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    let bundle = "A".repeat(3 * 1024 * 1024);
    let body = json!({"passphrase": "pw", "bundle_b64": bundle, "approval": "x", "image": "honeygain/honeygain:latest"}).to_string();
    for path in [
        "/api/containers/honeygain/backup/verify",
        "/api/containers/honeygain/restore",
    ] {
        let (st, text) = post(path, body.clone().into_bytes()).await;
        assert_ne!(st, StatusCode::PAYLOAD_TOO_LARGE, "{path}: {text}");
        assert!(text.starts_with("{\"detail\""), "{path}: {text}");
    }
    let (st, text) = post("/api/containers/honeygain/restore", body.into_bytes()).await;
    assert_eq!(st, StatusCode::CONFLICT, "{text}");
    let cap = cashpilot_worker::state_backup::MAX_RESTORE_BODY;
    assert_eq!(cap, (64 * 1024 * 1024 + 1024 * 1024) * 4 / 3 + 256 * 1024);
    let (st, text) = post("/api/containers/honeygain/restore", vec![b' '; cap + 1]).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"detail": "The restore request is larger than any backup can be"})
    );
    let (st, _) = post(
        "/api/containers/honeygain/backup/verify",
        vec![b' '; cap + 1],
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
}

/// The image check pulls a tagless reference as `latest`, reports only its own repository's
/// digest, and marks a running copy under its set-aside name (`check_image` on the same
/// inputs).
#[tokio::test]
async fn image_check_pulls_latest_matches_its_repository_and_marks_set_aside_copies() {
    let mut fake = FakeDockerState::default();
    let mut first = managed(
        "honeygain",
        "cashpilot-honeygain",
        "id-hg",
        json!({}),
        json!({}),
    );
    first["Image"] = json!("acme/node");
    let mut replaced = managed(
        "honeygain",
        "cashpilot-honeygain-2-replaced",
        "id-hg2",
        json!({"cashpilot.instance": "2"}),
        json!({}),
    );
    replaced["Image"] = json!("acme/node");
    replaced["ImageID"] = json!("sha256:img2");
    fake.containers.insert("cashpilot-honeygain".into(), first);
    fake.containers
        .insert("cashpilot-honeygain-2-replaced".into(), replaced);
    fake.images.insert(
        "acme/node".into(),
        json!({"Id": "sha256:new", "RepoDigests": [
            "acme/node-tools@sha256:wrong",
            "docker.io/acme/node@sha256:right",
        ]}),
    );
    fake.images.insert(
        "sha256:img".into(),
        json!({"Id": "sha256:img", "RepoDigests": ["acme/node-tools@sha256:other"]}),
    );
    fake.images.insert(
        "sha256:img2".into(),
        json!({"Id": "sha256:img2", "RepoDigests": ["acme/node@sha256:old"]}),
    );
    let h = harness(fake, |_| {}).await;
    let (status, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.fake.lock().unwrap().pulled_images, ["acme/node:latest"]);
    assert_eq!(
        body["latest"],
        json!({"id": "sha256:new", "digest": "sha256:right"})
    );
    let copies = body["containers"].as_array().unwrap();
    assert_eq!(copies.len(), 2, "{body}");
    assert_eq!(copies[0]["digest"], "", "{body}");
    assert!(copies[0].get("set_aside").is_none(), "{body}");
    assert_eq!(copies[1]["digest"], "sha256:old", "{body}");
    assert_eq!(copies[1]["set_aside"], true, "{body}");
}

/// A probe whose create failed and that the lookup cannot see is no leftover, as
/// `gvisor_check._remove` passes on `NotFound`: the check is red, and names nothing to clean.
#[tokio::test]
async fn gvisor_failed_create_the_lookup_cannot_see_leaves_no_leftover() {
    let mut fake = gvisor_engine();
    fake.replies.insert(
        "POST /containers/create".into(),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"message":"lost"}"#.to_vec(),
        ),
    );
    let (app, engine) = probe_app(fake).await;
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(body["state"], "red", "{body}");
    assert!(body.get("leftovers").is_none(), "{body}");
    assert!(engine.lock().unwrap().started.is_empty());
}

/// A probe Docker created but that its name no longer finds (renamed by another client) is
/// found by the ID the create returned, as 3.x keeps the `containers.run` handle, and removed
/// once its labels say it is ours: nothing is left behind and nothing is started.
#[tokio::test]
async fn gvisor_created_probe_the_name_lookup_misses_is_removed_by_its_id() {
    let mut fake = gvisor_engine();
    fake.replies.insert(
        format!("GET /containers/{}/json", probe_name()),
        (
            StatusCode::NOT_FOUND,
            br#"{"message":"No such container"}"#.to_vec(),
        ),
    );
    let (app, engine) = probe_app(fake).await;
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(body["state"], "red", "{body}");
    assert!(body.get("leftovers").is_none(), "{body}");
    let engine = engine.lock().unwrap();
    assert!(engine.started.is_empty());
    assert_eq!(engine.removed, [probe_name()]);
    assert!(engine.requests.contains(&format!(
        "DELETE /containers/{}?force=1&v=1",
        "a".repeat(64)
    )));
}

/// The same miss, but the container at the created ID does not carry our labels: it is never
/// deleted, and the probe name is reported as a leftover.
#[tokio::test]
async fn gvisor_created_probe_with_foreign_labels_is_reported_not_removed() {
    let mut fake = gvisor_engine();
    let id = "a".repeat(64);
    fake.replies.insert(
        format!("GET /containers/{}/json", probe_name()),
        (
            StatusCode::NOT_FOUND,
            br#"{"message":"No such container"}"#.to_vec(),
        ),
    );
    fake.replies.insert(
        format!("GET /containers/{id}/json"),
        (
            StatusCode::OK,
            json!({"Id": id, "Name": "/renamed", "Config": {"Labels": {"cashpilot.probe": "gvisor-check", "cashpilot.probe.worker": "another-worker"}}})
                .to_string()
                .into_bytes(),
        ),
    );
    let (app, engine) = probe_app(fake).await;
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(body["state"], "red", "{body}");
    assert_eq!(body["leftovers"], json!([probe_name()]), "{body}");
    assert!(body.get("removable_leftovers").is_none(), "{body}");
    let engine = engine.lock().unwrap();
    assert!(engine.started.is_empty());
    assert!(engine.removed.is_empty(), "{:?}", engine.removed);
}

/// `/api/health` refuses a `CASHPILOT_UI_URL` exactly as `cleartext.bearer_allowed` does: an
/// IP literal is judged as an address before a single-label name passes, and a scheme other
/// than http or https is refused.
#[tokio::test]
async fn health_refuses_the_ui_urls_3x_refuses() {
    for (url, refused) in [
        ("http://[2606:4700:4700::1111]:8080", true),
        ("http://[fd00::1]:8080", false),
        ("http://[::ffff:8.8.8.8]", true),
        ("http://2130706433", true),
        ("http://cashpilot-ui:8080", false),
        ("http://192.168.1.5", false),
        ("ftp://cashpilot-ui", true),
        ("https://ui.example.com", false),
        ("http://ui.example.com", true),
    ] {
        let h = harness(FakeDockerState::default(), |s| s.ui_url = url.to_owned()).await;
        let (st, body) = send(&h.app, Method::GET, "/api/health", None, None).await;
        assert_eq!(
            st == StatusCode::SERVICE_UNAVAILABLE,
            refused,
            "{url}: {body}"
        );
    }
}

#[tokio::test]
async fn gvisor_cleanup_not_found_leaves_no_leftover() {
    let mut fake = gvisor_engine();
    let id = "a".repeat(64);
    fake.replies.insert(
        format!("DELETE /containers/{id}"),
        (
            StatusCode::NOT_FOUND,
            br#"{"message":"No such container"}"#.to_vec(),
        ),
    );
    let (app, engine) = probe_app(fake).await;
    let (_, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert!(
        engine
            .lock()
            .unwrap()
            .requests
            .contains(&format!("DELETE /containers/{id}?force=1&v=1"))
    );
    assert!(body.get("leftovers").is_none(), "{body}");
    assert_eq!(body["state"], "green", "{body}");
}

#[tokio::test]
async fn lenient_json_ignored_fields_allow_nonfinite_and_consumed_fields_match_model() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let tok = TOK;

    // BackupRequest: ignored nonfinite field passes body validation (reaches container lookup -> 404).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/mysterium/backup",
        tok,
        Some(r#"{"ignored":NaN,"passphrase":"alpha"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // BackupRequest: consumed string field with NaN gets string_type (not finite_number).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/mysterium/backup",
        tok,
        Some(r#"{"passphrase":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "string_type", "{body}");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "passphrase"]));

    // VerifyRequest: ignored nonfinite field passes body validation (reaches base64 check -> 400).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/mysterium/backup/verify",
        tok,
        Some(r#"{"ignored":Infinity,"bundle_b64":"not-valid-base64!"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // VerifyRequest: consumed bundle_b64 with NaN gets string_type.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/mysterium/backup/verify",
        tok,
        Some(r#"{"bundle_b64":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "string_type", "{body}");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "bundle_b64"]));

    // Restore: ignored nonfinite field passes body validation and reaches the critical-volume refusal for honeygain.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        tok,
        Some(r#"{"ignored":-Infinity,"bundle_b64":"YWJj","passphrase":"pw","approval":"ok","image":"honeygain/honeygain:latest"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");

    // ProxyTestSpec: ignored top-level and nested proxy fields allow nonfinite numbers
    // and pass validation into the real proxy_test handler (failing only at fake Docker).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        tok,
        Some(r#"{"ignored":NaN,"proxy":{"kind":"http","host":"1.2.3.4","port":8080,"extra":-Infinity}}"#),
    )
    .await;
    assert!(
        !matches!(
            st,
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ),
        "ignored nonfinite fields must pass validation, got {st}: {body}"
    );

    // ProxyTestSpec: consumed string field with NaN gets string_type, consumed int port gets finite_number.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        tok,
        Some(r#"{"proxy":{"kind":"http","host":NaN,"port":8080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "string_type", "{body}");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "proxy", "host"]));

    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxy-test",
        tok,
        Some(r#"{"proxy":{"kind":"http","host":"1.2.3.4","port":1e400}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "finite_number", "{body}");
    assert_eq!(body["detail"][0]["loc"], json!(["body", "proxy", "port"]));

    // ProxiedDeploySpec: ignored fields at top-level, earner, resources, and proxy allow nonfinite.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/1/deploy",
        tok,
        Some(r#"{"ignored":NaN,"earner":{"image":"honeygain/honeygain:latest","extra":Infinity,"resources":{"cpus":NaN}},"proxy":{"kind":"http","host":"1.2.3.4","port":8080,"extra":-Infinity},"acknowledged":["account_risk"]}"#),
    )
    .await;
    assert_ne!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // ProxiedDeploySpec: consumed earner.settle_seconds with NaN gets finite_number.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/1/deploy",
        tok,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","settle_seconds":NaN},"proxy":{"kind":"http","host":"1.2.3.4","port":8080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"][0]["type"], "finite_number", "{body}");
    assert_eq!(
        body["detail"][0]["loc"],
        json!(["body", "earner", "settle_seconds"])
    );

    // ProxiedStartSpec: ignored fields allow nonfinite on both start and start-checked.
    for path in [
        "/api/proxied/honeygain/1/start",
        "/api/proxied/honeygain/1/start-checked",
    ] {
        let (st, body) = send(
            &h.app,
            Method::POST,
            path,
            tok,
            Some(r#"{"ignored":NaN,"proxy":{"kind":"http","host":"1.2.3.4","port":8080,"extra":Infinity}}"#),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{path}: {body}");
    }

    // DeploySpec: ignored field allows nonfinite (reaches deploy_raw, not 422).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/deploy",
        tok,
        Some(r#"{"image":"honeygain/honeygain:latest","ignored":NaN}"#),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn critical_volume_creation_time_keeps_fractional_seconds_at_two_second_boundary() {
    // Fixed clock at 1_700_000_002.100s with CreatedAt at 1_700_000_000.950s:
    // actual age is 1.150s (< 2.0s), while dropping fractional seconds yields 2.100s (>= 2.0s).
    let fixed_now_ns: i128 = 1_700_000_002_100_000_000;
    let young_dt =
        chrono::DateTime::<chrono::Utc>::from_timestamp(1_700_000_000, 950_000_000).unwrap();
    let young_ts = young_dt.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);

    let mut fake = FakeDockerState::default();
    let mut myst = managed(
        "mysterium",
        "cashpilot-mysterium",
        "id-myst-frac",
        json!({}),
        json!({"NetworkMode": "bridge"}),
    );
    myst["Mounts"] = json!([{
        "Type": "volume",
        "Name": "mysterium-data",
        "Destination": "/var/lib/mysterium-node"
    }]);
    fake.containers.insert("cashpilot-mysterium".into(), myst);
    fake.volumes.insert(
        "mysterium-data".into(),
        json!({"Name": "mysterium-data", "CreatedAt": young_ts}),
    );
    let h = harness(fake, move |ws| {
        ws.clock_override_ns = Some(fixed_now_ns);
    })
    .await;

    // 1. Volume review must treat the < 2.0s fractional CreatedAt as unreadable ("?").
    let (st, body) = send(
        &h.app,
        Method::DELETE,
        "/api/containers/mysterium?delete_volumes=true",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "critical_volume", "{body}");
    assert_eq!(body["detail"]["critical_set"], "mysterium-data@?", "{body}");

    // 2. Approved deletion with a valid step-up approval for that exact timestamp must also
    //    refuse as unreadable and keep the volume.
    let set = format!("mysterium-data@{young_ts}");
    let target = step_up::delete_target("mysterium", &h.state.client_id, Some(&set));
    let approval = step_up::sign(
        TOK.unwrap(),
        ACTION_DELETE_CRITICAL,
        &target,
        300,
        None,
        "nonce-frac-1",
    )
    .unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!(
                    "/api/containers/mysterium?delete_volumes=true&allow_delete_critical=true&critical_set={set}"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {}", TOK.unwrap()))
                .header(step_up::APPROVAL_HEADER, approval)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let raw = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["error"], "critical_volume", "{body}");
    assert_eq!(body["detail"]["critical_set"], "mysterium-data@?", "{body}");
    assert!(
        h.fake
            .lock()
            .unwrap()
            .volumes
            .contains_key("mysterium-data"),
        "volume must not be removed"
    );

    // 3. A volume > 2.0s old with fractional seconds binds to its exact CreatedAt string.
    let old_dt =
        chrono::DateTime::<chrono::Utc>::from_timestamp(1_700_000_002 - 3, 500_000_000).unwrap();
    let old_ts = old_dt.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    h.fake.lock().unwrap().volumes.insert(
        "mysterium-data".into(),
        json!({"Name": "mysterium-data", "CreatedAt": old_ts}),
    );
    let (st, body) = send(
        &h.app,
        Method::DELETE,
        "/api/containers/mysterium?delete_volumes=true",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["detail"]["critical_set"],
        format!("mysterium-data@{old_ts}"),
        "{body}"
    );
}

#[tokio::test]
async fn worker_proxy_types_refuse_https_and_openvpn_with_3x_validation_order() {
    let h = harness(FakeDockerState::default(), |_| {}).await;

    // 1. Refuse https and openvpn on deploy, start, and start-checked with 3.x message.
    for kind in ["https", "openvpn"] {
        let deploy_body = json!({
            "earner": {"image": "honeygain/honeygain:latest"},
            "proxy": {"kind": kind, "host": "1.2.3.4", "port": 8080},
            "acknowledged": ["account_risk"],
        })
        .to_string();
        let (st, body) = send(
            &h.app,
            Method::POST,
            "/api/proxied/honeygain/1/deploy",
            TOK,
            Some(&deploy_body),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "deploy {kind}: {body}");
        assert_eq!(body["detail"], format!("Unknown proxy type \x27{kind}\x27"));

        let start_body = json!({
            "proxy": {"kind": kind, "host": "1.2.3.4", "port": 8080},
        })
        .to_string();
        for path in [
            "/api/proxied/honeygain/1/start",
            "/api/proxied/honeygain/1/start-checked",
        ] {
            let (st, body) = send(&h.app, Method::POST, path, TOK, Some(&start_body)).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{path} {kind}: {body}");
            assert_eq!(body["detail"], format!("Unknown proxy type \x27{kind}\x27"));
        }
    }

    // 2. Validation order on deploy: runtime_choice is refused before proxy validation.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/1/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","runtime_choice":"gvisor"},"proxy":{"kind":"https","host":"1.2.3.4","port":8080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_ne!(body["detail"], "Unknown proxy type \x27https\x27", "{body}");

    // 3. Validation order on start and start-checked: invalid group_approval (409) precedes
    //    proxy type validation (400).
    for path in [
        "/api/proxied/honeygain/1/start",
        "/api/proxied/honeygain/1/start-checked",
    ] {
        let (st, body) = send(
            &h.app,
            Method::POST,
            path,
            TOK,
            Some(r#"{"expected_containers":{"earner":"cid-1"},"group_approval":"bad","proxy":{"kind":"https","host":"1.2.3.4","port":8080}}"#),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["detail"]["error"], "invalid_proxy_start_approval");
    }

    // 4. Tailscale/WireGuard validation runs via the shared 3.x validator on deploy/start/start-checked.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/1/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest"},"proxy":{"kind":"tailscale"},"acknowledged":["account_risk"]}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|s| s.contains("Tailscale")),
        "{body}"
    );
}

async fn spawn_streaming_pull_docker(
    mode: Arc<std::sync::atomic::AtomicU8>,
) -> cashpilot_worker_runtime::DockerClient {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let img_id = format!("sha256:{}", "2".repeat(64));
        let digest = format!("sha256:{}", "a".repeat(64));
        let container_list = serde_json::to_string(&json!([{
            "Id": "cid-stream-1",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": format!("sha256:{}", "1".repeat(64)),
            "State": "running",
            "Status": "Up 1 minute",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }
        }]))
        .unwrap();
        let img_json = serde_json::to_string(&json!({
            "Id": img_id,
            "RepoDigests": [format!("honeygain/honeygain@{digest}")]
        }))
        .unwrap();
        let container_inspect = serde_json::to_string(&json!({
            "Id": "cid-stream-1",
            "Name": "/cashpilot-honeygain",
            "Image": format!("sha256:{}", "1".repeat(64)),
            "Config": {
                "Image": "honeygain/honeygain:latest",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "honeygain",
                    "cashpilot.instance": "1"
                }
            },
            "State": {"Status": "running", "Running": true}
        }))
        .unwrap();

        for stream in listener.incoming() {
            let Ok(mut sock) = stream else {
                break;
            };
            let mode = mode.clone();
            let container_list = container_list.clone();
            let img_json = img_json.clone();
            let container_inspect = container_inspect.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                if method == "POST" && path.starts_with("/images/create") {
                    let m = mode.load(std::sync::atomic::Ordering::SeqCst);
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
                    if sock.write_all(hdr.as_bytes()).is_err() {
                        return;
                    }
                    let send_chunk = |line: &str| format!("{:x}\r\n{line}\r\n", line.len());
                    if m == 0 {
                        let pad = "p".repeat(1024);
                        for i in 0..80 {
                            let line = format!(
                                "{{\"status\":\"Downloading\",\"id\":\"{i}\",\"progress\":\"{pad}\"}}\n"
                            );
                            if sock.write_all(send_chunk(&line).as_bytes()).is_err() {
                                return;
                            }
                            if i % 10 == 0 {
                                std::thread::sleep(std::time::Duration::from_millis(400));
                            }
                        }
                        let _ = sock.write_all(b"0\r\n\r\n");
                    } else if m == 1 {
                        let _ = sock.write_all(send_chunk("{\"status\":\"Pulling\"}\n").as_bytes());
                        let _ = sock
                            .write_all(send_chunk("{\"error\":\"manifest unknown\"}\n").as_bytes());
                        let _ = sock.write_all(b"0\r\n\r\n");
                    } else {
                        let _ = sock.write_all(send_chunk("{\"status\":\"Pulling\"}\n").as_bytes());
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        let _ = sock.write_all(b"0\r\n\r\n");
                    }
                    return;
                }

                let body = if path.starts_with("/containers/json") {
                    container_list
                } else if path.starts_with("/containers/") && path.ends_with("/json") {
                    container_inspect
                } else if path.starts_with("/images/") {
                    img_json
                } else {
                    "{}".to_owned()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
            });
        }
    });
    cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
        .unwrap()
        .with_timeout(std::time::Duration::from_secs(2))
        .with_max_response_bytes(32 * 1024)
}

#[tokio::test]
async fn image_check_streams_pull_progress_uses_deadline_and_reports_stream_errors() {
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let docker = spawn_streaming_pull_docker(mode.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = WorkerState::new(default_auth(), docker);
    assert_eq!(ws.image_check_timeout, std::time::Duration::from_secs(900));
    ws.data_dir = tmp.path().to_path_buf();
    let app = build_worker_router_with_state(Arc::new(ws));

    // Mode 0: streaming pull > 64 KiB over 3.2 s must succeed despite 2 s request timeout & 32 KiB cap.
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["floating"], true, "{body}");

    // Mode 1: error inside pull stream -> 502 image_check_failed with stream error text.
    mode.store(1, std::sync::atomic::Ordering::SeqCst);
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["detail"]["error"], "image_check_failed", "{body}");
    assert_eq!(
        body["detail"]["message"], "Could not check honeygain/honeygain:latest: manifest unknown",
        "{body}"
    );

    // Mode 2: pull stalling past image_check_timeout -> 502 with 3.x deadline message.
    mode.store(2, std::sync::atomic::Ordering::SeqCst);
    let docker2 = spawn_streaming_pull_docker(mode.clone()).await;
    let mut ws2 = WorkerState::new(default_auth(), docker2);
    ws2.data_dir = tmp.path().to_path_buf();
    ws2.image_check_timeout = std::time::Duration::from_millis(120);
    let app2 = build_worker_router_with_state(Arc::new(ws2));
    let (st, body) = send(
        &app2,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["detail"]["error"], "image_check_failed", "{body}");
    assert_eq!(
        body["detail"]["message"],
        "Could not check honeygain/honeygain:latest: the pull took longer than 0 s",
        "{body}"
    );
}

#[tokio::test]
async fn image_check_reads_inspected_config_image_on_moved_tag_copy_selection_and_failed_inspect() {
    let old_id = format!("sha256:{}", "1".repeat(64));
    let new_id = format!("sha256:{}", "2".repeat(64));

    // 1. Moved tag + copy selection:
    //    - Primary copy has list Image = old sha256 (tag moved!), but inspected Config.Image = honeygain/honeygain:latest.
    //    - Stopped set-aside copy has a different Config.Image and must be excluded.
    //    - Proxied copy has a different Config.Image and must be excluded.
    let mut fake = FakeDockerState::default();
    let mut primary = managed(
        "honeygain",
        "cashpilot-honeygain",
        "id-hg-moved",
        json!({}),
        json!({}),
    );
    primary["Image"] = json!(old_id);
    primary["ImageID"] = json!(old_id);
    primary["Config"] = json!({
        "Image": "honeygain/honeygain:latest",
        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
    });
    let mut stopped_aside = managed(
        "honeygain",
        "cashpilot-honeygain-replaced",
        "id-hg-aside",
        json!({}),
        json!({}),
    );
    stopped_aside["State"] = json!("exited");
    stopped_aside["Image"] = json!("honeygain/honeygain:0.9");
    stopped_aside["Config"] = json!({
        "Image": "honeygain/honeygain:0.9",
        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
    });
    let mut proxied = managed(
        "honeygain",
        "cashpilot-honeygain-p1",
        "id-hg-proxied",
        json!({"cashpilot.proxy": "1"}),
        json!({"NetworkMode": "container:cashpilot-tunnel-p1"}),
    );
    proxied["Image"] = json!("honeygain/honeygain:other");
    proxied["Config"] = json!({
        "Image": "honeygain/honeygain:other",
        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain", "cashpilot.proxy": "1"}
    });

    fake.containers
        .insert("cashpilot-honeygain".into(), primary);
    fake.containers
        .insert("cashpilot-honeygain-replaced".into(), stopped_aside);
    fake.containers
        .insert("cashpilot-honeygain-p1".into(), proxied);
    fake.images.insert(
        "honeygain/honeygain:latest".into(),
        json!({"Id": new_id, "RepoDigests": []}),
    );
    fake.images
        .insert(old_id.clone(), json!({"Id": old_id, "RepoDigests": []}));

    let h = harness(fake, |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["floating"], true, "{body}");
    assert_eq!(body["ref"], "honeygain/honeygain:latest", "{body}");
    assert_eq!(body["latest"]["id"], new_id, "{body}");
    assert_eq!(
        body["containers"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert!(
        h.fake
            .lock()
            .unwrap()
            .pulled_images
            .iter()
            .any(|p| p.contains("honeygain")),
        "must pull Config.Image ref"
    );

    // 2. Two copies with different inspected Config.Image (even with matching list Image) -> not floating, no pull.
    let mut second = managed(
        "honeygain",
        "cashpilot-honeygain-2",
        "id-hg-2",
        json!({"cashpilot.instance": "2"}),
        json!({}),
    );
    second["Image"] = json!(old_id);
    second["Config"] = json!({
        "Image": "honeygain/honeygain:beta",
        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain", "cashpilot.instance": "2"}
    });
    h.fake.lock().unwrap().pulled_images.clear();
    h.fake
        .lock()
        .unwrap()
        .containers
        .insert("cashpilot-honeygain-2".into(), second);
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["floating"], false, "{body}");
    assert_eq!(body["reason"], "its copies run different images", "{body}");
    assert!(h.fake.lock().unwrap().pulled_images.is_empty());

    // 3. Failed container inspection -> 503 docker_did_not_answer, no pull.
    h.fake
        .lock()
        .unwrap()
        .containers
        .remove("cashpilot-honeygain-2");
    h.fake.lock().unwrap().replies.insert(
        "GET /containers/id-hg-moved/json".into(),
        (StatusCode::INTERNAL_SERVER_ERROR, b"inspect boom".to_vec()),
    );
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(h.fake.lock().unwrap().pulled_images.is_empty());
}

async fn spawn_cancel_backup_docker() -> (
    cashpilot_worker_runtime::DockerClient,
    Arc<Mutex<Vec<String>>>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    tokio::sync::watch::Sender<bool>,
) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (archive_tx, archive_rx) = tokio::sync::mpsc::unbounded_channel();
    let (unpause_tx, unpause_rx) = tokio::sync::mpsc::unbounded_channel();
    let (unpause_release_tx, unpause_release_rx) = tokio::sync::watch::channel(false);
    let events_bg = events.clone();

    std::thread::spawn(move || {
        let inspect = serde_json::to_string(&json!({
            "Id": "id-myst-cancel",
            "Name": "/cashpilot-mysterium",
            "Config": {
                "Image": "mysteriumnetwork/myst:latest",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "mysterium",
                    "cashpilot.instance": "1"
                }
            },
            "State": {"Status": "running", "Running": true},
            "Mounts": [{
                "Type": "volume",
                "Name": "mysterium-data",
                "Destination": "/var/lib/mysterium-node"
            }]
        }))
        .unwrap();

        for stream in listener.incoming() {
            let Ok(mut sock) = stream else {
                break;
            };
            let events = events_bg.clone();
            let archive_tx = archive_tx.clone();
            let unpause_tx = unpause_tx.clone();
            let unpause_release_rx = unpause_release_rx.clone();
            let inspect = inspect.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                if method == "POST" && path == "/containers/id-myst-cancel/pause" {
                    events.lock().unwrap().push("pause".into());
                    let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
                if method == "POST" && path == "/containers/id-myst-cancel/unpause" {
                    events.lock().unwrap().push("unpause".into());
                    let _ = unpause_tx.send(());
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while !*unpause_release_rx.borrow() && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
                if method == "GET" && path.starts_with("/containers/id-myst-cancel/archive") {
                    events.lock().unwrap().push("archive".into());
                    let _ = archive_tx.send(());
                    // Hold the archive response open so the client can cancel mid-read. Longer than
                    // the test waits for the unpause, so only the cancellation can cause it.
                    std::thread::sleep(std::time::Duration::from_secs(20));
                    return;
                }
                if method == "GET" && path == "/containers/cashpilot-mysterium/json" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{inspect}",
                        inspect.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    return;
                }
                if method == "GET" && path.starts_with("/containers/json") {
                    let body = "[]";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    return;
                }
                let _ = sock.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 23\r\n\r\n{\"message\":\"not found\"}",
                );
            });
        }
    });
    let client = cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
        .unwrap()
        .with_timeout(std::time::Duration::from_secs(20));
    (client, events, archive_rx, unpause_rx, unpause_release_tx)
}

#[tokio::test]
async fn cancelled_backup_and_verify_requests_always_unpause_and_keep_guards() {
    use base64::Engine as _;
    // Minimal header that passes `looks_like_bundle` so `/backup/verify` reaches `read_critical_state`.
    let pass_val = format!("pass-{}-123456", "cancel-test");
    let fake_bundle = cashpilot_backup::seal(
        b"placeholder",
        cashpilot_backup::SealTarget::Passphrase(&pass_val),
        serde_json::Map::new(),
    )
    .unwrap();
    let fake_bundle_b64 = base64::engine::general_purpose::STANDARD.encode(&fake_bundle);

    for (route, payload) in [
        (
            "/api/containers/mysterium/backup",
            json!({"passphrase": pass_val}),
        ),
        (
            "/api/containers/mysterium/backup/verify",
            json!({"passphrase": pass_val, "bundle_b64": fake_bundle_b64}),
        ),
    ] {
        let (docker, events, mut archive_rx, mut unpause_rx, unpause_release_tx) =
            spawn_cancel_backup_docker().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut ws = WorkerState::new(default_auth(), docker);
        ws.data_dir = tmp.path().to_path_buf();
        let state = Arc::new(ws);
        let app = build_worker_router_with_state(state.clone());

        let req = Request::builder()
            .method(Method::POST)
            .uri(route)
            .header(header::AUTHORIZATION, format!("Bearer {}", TOK.unwrap()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();

        let mut fut = Box::pin(app.clone().oneshot(req));
        // Drive the handler until `get_archive` has been reached (container is paused), then drop it!
        tokio::select! {
            _ = &mut fut => panic!("{route}: request unexpectedly finished before archive read"),
            got = archive_rx.recv() => {
                assert!(got.is_some(), "{route}: archive channel closed");
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {
                panic!("{route}: timed out waiting for archive read; events={:?}", events.lock().unwrap());
            }
        }
        // Dropping `fut` simulates client disconnect / cancellation.
        drop(fut);

        // Container MUST be unpaused even though the request future was dropped.
        let unpaused =
            tokio::time::timeout(std::time::Duration::from_secs(10), unpause_rx.recv()).await;
        assert!(
            unpaused.is_ok_and(|v| v.is_some()),
            "{route}: container remained PAUSED after request cancellation; events={:?}",
            events.lock().unwrap()
        );
        // While unpause is still in flight, BOTH guards (route_guard and slug operating)
        // must still be held: a second backup AND a removal must both get 409 Conflict.
        let (st_dup, body_dup) = send(
            &app,
            Method::POST,
            "/api/containers/mysterium/backup",
            TOK,
            Some(&json!({"passphrase": pass_val}).to_string()),
        )
        .await;
        assert_eq!(
            st_dup,
            StatusCode::CONFLICT,
            "{route}: route guard was released before unpause finished: {body_dup}"
        );
        let (st_rm, body_rm) =
            send(&app, Method::DELETE, "/api/containers/mysterium", TOK, None).await;
        assert_eq!(
            st_rm,
            StatusCode::CONFLICT,
            "{route}: slug operating guard was released before unpause finished: {body_rm}"
        );
        let _ = unpause_release_tx.send(true);
        // Guards must be released once cleanup completes. Wait for the state, not for a
        // fixed time: a busy machine needs longer than a few milliseconds.
        let released = || {
            state
                .slug_work
                .lock()
                .unwrap()
                .operating
                .get("mysterium")
                .copied()
                .unwrap_or(0)
                == 0
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !released() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(released(), "{route}: slug operating guard leaked");
    }
}

#[tokio::test]
async fn gvisor_pre_cleanup_warns_post_cleanup_reports_leftovers_and_never_removes_foreign() {
    // 1. Post-cleanup removal error reports leftovers separately without vetoing a green result.
    let mut fake = gvisor_engine();
    let id = "a".repeat(64);
    fake.replies.insert(
        format!("DELETE /containers/{id}"),
        (StatusCode::INTERNAL_SERVER_ERROR, b"cannot remove".to_vec()),
    );
    let (app, _engine) = probe_app(fake).await;
    let (st, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "green", "{body}");
    assert_eq!(body["runtimes"][0]["kernel"], true, "{body}");
    assert_eq!(body["runtimes"][0]["dns"], true, "{body}");
    assert_eq!(body["leftovers"], json!([probe_name()]), "{body}");

    // 2. Foreign container at probe name: pre-cleanup warns (does not stop before create)
    //    and NEVER removes the foreign container; post-cleanup reports it as a leftover without removing it.
    let mut fake = gvisor_engine();
    let pname = probe_name();
    let foreign_id = "f".repeat(64);
    fake.containers.insert(
        pname.clone(),
        json!({
            "Id": foreign_id,
            "Name": format!("/{pname}"),
            "Names": [format!("/{pname}")],
            "Config": {"Labels": {"cashpilot.probe": "someone-else"}},
            "Labels": {"cashpilot.probe": "someone-else"},
            "State": "running",
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {"bridge": {}}},
            "Mounts": []
        }),
    );
    fake.replies.insert(
        "POST /containers/create".into(),
        (
            StatusCode::CONFLICT,
            br#"{"message":"Conflict. The container name is already in use"}"#.to_vec(),
        ),
    );
    let (app, engine) = probe_app(fake).await;
    let (st, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "red", "{body}");
    assert_eq!(body["leftovers"], json!([pname.clone()]), "{body}");
    assert!(
        body.get("removable_leftovers").is_none(),
        "another container's name must never be offered for removal: {body}"
    );
    let engine = engine.lock().unwrap();
    // Pre-cleanup did not abort before attempting create.
    assert!(
        engine
            .requests
            .iter()
            .any(|r| r.starts_with("POST /containers/create?")),
        "pre-cleanup must warn and still attempt create; requests={:?}",
        engine.requests
    );
    // Foreign container was NEVER deleted.
    assert!(engine.removed.is_empty(), "removed={:?}", engine.removed);
    assert!(engine.containers.contains_key(&pname));
}

#[tokio::test]
async fn gvisor_create_warnings_do_not_fail_probe() {
    let mut fake = gvisor_engine();
    fake.create_warnings = vec![
        "Your kernel does not support swap limit capabilities or the cgroup is not mounted. Memory limited without swap.".into(),
    ];
    let (app, engine) = probe_app(fake).await;
    let (st, body) = send(&app, Method::POST, CHECK, TOK, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "green", "{body}");
    assert_probe_cleaned(&engine.lock().unwrap());
}

#[tokio::test]
async fn deploy_route_keeps_expected_container_and_replace_existing() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    for (field, expected_type) in [
        ("expected_container", "string_type"),
        ("replace_existing", "bool_type"),
    ] {
        let payload = format!(r#"{{"image":"honeygain/honeygain:latest","{field}":NaN}}"#);
        let (st, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/deploy",
            TOK,
            Some(&payload),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(body["detail"][0]["type"], expected_type, "{field}: {body}");
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["body", field]),
            "{field}: {body}"
        );
    }
}

#[tokio::test]
async fn proxied_deploy_checks_in_3x_order_before_proxy() {
    let h = harness(FakeDockerState::default(), |_| {}).await;

    // 1. Published ports must be refused before unknown proxy type (`https`).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","ports":{"80/tcp":8080}},"proxy":{"kind":"https","host":"1.2.3.4","port":443}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("cannot publish ports"),
        "expected ports refusal before proxy check, got: {body}"
    );

    // 2. UDP service (Mysterium) must report UDP/Tailscale/WireGuard refusal before unknown proxy type (`https`).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/mysterium/7/deploy",
        TOK,
        Some(r#"{"earner":{"image":"mysteriumnetwork/myst:latest"},"proxy":{"kind":"https","host":"1.2.3.4","port":443}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("UDP") || detail.contains("Tailscale") || detail.contains("WireGuard"),
        "expected UDP refusal before proxy check, got: {body}"
    );
}

#[tokio::test]
async fn wrong_types_in_consumed_fields_return_422_like_3x() {
    let h = harness(FakeDockerState::default(), |_| {}).await;

    // 1. Proxied start: kind: 5, missing kind, {}, [], expected_containers: 5 -> all 422.
    for (payload, expected_type) in [
        (r#"{"proxy":{"kind":5}}"#, "string_type"),
        (r#"{"proxy":{}}"#, "missing"),
        (r#"{}"#, "missing"),
        (r#"[]"#, "model_attributes_type"),
        (
            r#"{"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080},"expected_containers":5}"#,
            "dict_type",
        ),
    ] {
        let (st, body) = send(
            &h.app,
            Method::POST,
            "/api/proxied/honeygain/7/start",
            TOK,
            Some(payload),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{payload}: {body}");
        assert_eq!(
            body["detail"][0]["type"], expected_type,
            "{payload}: {body}"
        );
    }

    // 2. Deploy: env: 5 -> 422 dict_type, expect_image: "zzz" -> 422 string_pattern_mismatch.
    for (payload, expected_type) in [
        (
            r#"{"image":"honeygain/honeygain:latest","env":5}"#,
            "dict_type",
        ),
        (
            r#"{"image":"honeygain/honeygain:latest","expect_image":"zzz"}"#,
            "string_pattern_mismatch",
        ),
    ] {
        let (st, body) = send(
            &h.app,
            Method::POST,
            "/api/containers/honeygain/deploy",
            TOK,
            Some(payload),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{payload}: {body}");
        assert_eq!(
            body["detail"][0]["type"], expected_type,
            "{payload}: {body}"
        );
    }
}

#[tokio::test]
async fn restore_returns_400_for_invalid_json_or_bad_fields() {
    let h = harness(FakeDockerState::default(), |_| {}).await;

    // 1. Invalid JSON `{bad` -> 400 with 3.x text, not 422.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        TOK,
        Some("{bad"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"], "Expected a JSON object", "{body}");

    // 2. Non-object JSON `[]` -> 400.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        TOK,
        Some("[]"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"], "Expected a JSON object", "{body}");

    // 3. `passphrase: NaN` -> 400 with 3.x text, not 422.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        TOK,
        Some(r#"{"bundle_b64":"YWJj","passphrase":NaN,"approval":"ok","image":"honeygain/honeygain:latest"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("passphrase"),
        "expected 3.x restore 400 text, got: {body}"
    );

    // 4. Malformed DeploySpec field -> 400 with 3.x text, not 422.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        TOK,
        Some(r#"{"bundle_b64":"YWJj","passphrase":"pw","approval":"ok","image":5}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("malformed"),
        "expected 3.x malformed deploy spec 400 text, got: {body}"
    );
}

#[tokio::test]
async fn image_check_pull_continues_in_background_and_joins_across_checks_and_stops_on_shutdown() {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let pull_count = Arc::new(AtomicUsize::new(0));
    let pull_count_bg = pull_count.clone();
    let (pull_started_tx, mut pull_started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (pull_closed_tx, mut pull_closed_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (release_tx, release_rx) = tokio::sync::watch::channel(0usize);
    let release_rx_bg = release_rx.clone();

    std::thread::spawn(move || {
        let list_body = json!([{
            "Id": "cid-hg-join",
            "Names": ["/cashpilot-honeygain"],
            "Image": "sha256:old-id",
            "ImageID": "sha256:old-id",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }
        }])
        .to_string();
        let inspect_container = json!({
            "Id": "cid-hg-join",
            "Name": "/cashpilot-honeygain",
            "Image": "sha256:old-id",
            "Config": {
                "Image": "honeygain/honeygain:latest",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "honeygain",
                    "cashpilot.instance": "1"
                }
            },
            "State": {"Status": "running", "Running": true}
        })
        .to_string();
        let inspect_image = json!({
            "Id": "sha256:new-id",
            "RepoDigests": ["honeygain/honeygain@sha256:newdigest"]
        })
        .to_string();

        for stream in listener.incoming() {
            let Ok(mut sock) = stream else {
                break;
            };
            let pull_count = pull_count_bg.clone();
            let pull_started_tx = pull_started_tx.clone();
            let pull_closed_tx = pull_closed_tx.clone();
            let release_rx = release_rx_bg.clone();
            let list_body = list_body.clone();
            let inspect_container = inspect_container.clone();
            let inspect_image = inspect_image.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                if method == "GET" && path.starts_with("/containers/json") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
                        list_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    return;
                }
                if method == "GET" && path == "/containers/cid-hg-join/json" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inspect_container}",
                        inspect_container.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    return;
                }
                if method == "POST" && path.starts_with("/images/create") {
                    let seq = pull_count.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = pull_started_tx.send(());
                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n");
                    let line1 = b"{\"status\":\"Pulling\"}\n";
                    let _ = sock.write_all(format!("{:x}\r\n", line1.len()).as_bytes());
                    let _ = sock.write_all(line1);
                    let _ = sock.write_all(b"\r\n");
                    let _ = sock.flush();
                    // Hold stream until release_rx >= seq, or detect peer close via periodic keepalive chunk.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    while *release_rx.borrow() < seq && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                        let ping = b"{\"status\":\"Waiting\"}\n";
                        if sock
                            .write_all(format!("{:x}\r\n", ping.len()).as_bytes())
                            .is_err()
                            || sock.write_all(ping).is_err()
                            || sock.write_all(b"\r\n").is_err()
                            || sock.flush().is_err()
                        {
                            let _ = pull_closed_tx.send(());
                            return;
                        }
                    }
                    let line2 = b"{\"status\":\"Downloaded\"}\n";
                    let _ = sock.write_all(format!("{:x}\r\n", line2.len()).as_bytes());
                    let _ = sock.write_all(line2);
                    let _ = sock.write_all(b"\r\n0\r\n\r\n");
                    let _ = sock.flush();
                    return;
                }
                if method == "GET" && path.starts_with("/images/") && path.ends_with("/json") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inspect_image}",
                        inspect_image.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    return;
                }
                let _ = sock.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            });
        }
    });

    let docker = cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
        .unwrap()
        .with_timeout(std::time::Duration::from_secs(5));
    let mut ws = WorkerState::new(default_auth(), docker);
    // Long enough for a joined check to finish on a busy machine, shorter than the mock's hold.
    ws.image_check_timeout = std::time::Duration::from_secs(3);
    let state = Arc::new(ws);
    let app = build_worker_router_with_state(state.clone());

    // 1. First check hits deadline (502), but the pull continues in the background.
    let (st1, body1) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st1, StatusCode::BAD_GATEWAY, "{body1}");
    assert_eq!(pull_count.load(Ordering::SeqCst), 1);

    // 2. Second check joins the same in-flight pull rather than starting a second pull.
    let app2 = app.clone();
    let check2 = tokio::spawn(async move {
        send(
            &app2,
            Method::POST,
            "/api/containers/honeygain/image-check",
            TOK,
            None,
        )
        .await
    });
    // No signal shows the join, so give it a second; the check itself allows 3 s.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let _ = release_tx.send(1);
    let (st2, body2) = check2.await.unwrap();
    assert_eq!(st2, StatusCode::OK, "{body2}");
    assert_eq!(
        pull_count.load(Ordering::SeqCst),
        1,
        "second check must join the in-flight pull instead of pulling twice"
    );

    // 3. Caller disconnects mid-pull, next check joins it and succeeds with only 1 new pull (total 2).
    let _ = pull_started_rx.try_recv();
    let req3 = Request::builder()
        .method(Method::POST)
        .uri("/api/containers/honeygain/image-check")
        .header(header::AUTHORIZATION, format!("Bearer {}", TOK.unwrap()))
        .body(Body::empty())
        .unwrap();
    let mut fut3 = Box::pin(app.clone().oneshot(req3));
    tokio::select! {
        _ = &mut fut3 => panic!("check3 finished unexpectedly before pull started"),
        _ = pull_started_rx.recv() => {}
        _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => panic!("timed out waiting for pull 2"),
    }
    drop(fut3);
    let app4 = app.clone();
    let check4 = tokio::spawn(async move {
        send(
            &app4,
            Method::POST,
            "/api/containers/honeygain/image-check",
            TOK,
            None,
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let _ = release_tx.send(2);
    let (st4, body4) = check4.await.unwrap();
    assert_eq!(st4, StatusCode::OK, "{body4}");
    assert_eq!(
        pull_count.load(Ordering::SeqCst),
        2,
        "check after caller disconnect must join the background pull"
    );

    // 4. Shutdown stops an in-flight pull cleanly and closes the Docker pull connection.
    let _ = pull_started_rx.try_recv();
    while pull_closed_rx.try_recv().is_ok() {}
    let docker5 = cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
        .unwrap()
        .with_timeout(std::time::Duration::from_secs(5));
    let mut ws5 = WorkerState::new(default_auth(), docker5);
    // Longer than the waits below, so only the shutdown can end this check in time.
    ws5.image_check_timeout = std::time::Duration::from_secs(60);
    let state5 = Arc::new(ws5);
    let app5 = build_worker_router_with_state(state5.clone());
    let check5 = tokio::spawn(async move {
        send(
            &app5,
            Method::POST,
            "/api/containers/honeygain/image-check",
            TOK,
            None,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), pull_started_rx.recv())
        .await
        .expect("pull 3 started");
    state5.request_shutdown();
    let _ = state5
        .drain_cleanup_tasks(std::time::Duration::from_secs(2))
        .await;
    let (st5, _body5) = tokio::time::timeout(std::time::Duration::from_secs(10), check5)
        .await
        .expect("check5 ended on shutdown")
        .unwrap();
    assert_ne!(st5, StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(10), pull_closed_rx.recv())
        .await
        .expect("shutdown must close the in-flight Docker pull connection")
        .expect("pull_closed channel open");
}

#[tokio::test]
async fn image_check_preserves_404_registry_reason_and_returns_503_when_image_gone() {
    // 1. 404 on pull preserves registry's JSON message ("manifest unknown").
    let mut fake = FakeDockerState::default();
    fake.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "cid-hg-404",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    fake.replies.insert(
        "POST /images/create".into(),
        (
            StatusCode::NOT_FOUND,
            br#"{"message":"manifest for honeygain/honeygain:latest not found: manifest unknown"}"#
                .to_vec(),
        ),
    );
    let h = harness(fake, |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("manifest unknown"),
        "expected registry reason in 502 message, got: {body}"
    );

    // 2. Image missing on inspect right after pull returns 503 (matching 3.x), not 502.
    let mut fake2 = FakeDockerState::default();
    fake2.containers.insert(
        "cashpilot-honeygain".into(),
        managed(
            "honeygain",
            "cashpilot-honeygain",
            "cid-hg-gone",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        ),
    );
    let h2 = harness(fake2, |_| {}).await;
    let (st2, body2) = send(
        &h2.app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::SERVICE_UNAVAILABLE, "{body2}");
}

#[tokio::test]
async fn proxied_restart_accepts_null_body_like_3x() {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/restart",
        TOK,
        Some("null"),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn restore_refuses_non_first_instance_with_400() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
    let h = harness(FakeDockerState::default(), |_| {}).await;
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/containers/honeygain/restore",
        TOK,
        Some(r#"{"bundle_b64":"YWJj","passphrase":"pw","approval":"ok","image":"honeygain/honeygain:latest","instance":2}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("first copy"),
        "expected first-copy 400 refusal, got: {body}"
    );
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn image_check_returns_503_when_docker_unreachable_during_pull() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let list_body = json!([{
            "Id": "cid-hg-conn",
            "Names": ["/cashpilot-honeygain"],
            "Image": "honeygain/honeygain:latest",
            "ImageID": "sha256:old",
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "honeygain",
                "cashpilot.instance": "1"
            }
        }])
        .to_string();
        let inspect_body = json!({
            "Id": "cid-hg-conn",
            "Name": "/cashpilot-honeygain",
            "Image": "sha256:old",
            "Config": {
                "Image": "honeygain/honeygain:latest",
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "honeygain",
                    "cashpilot.instance": "1"
                }
            },
            "State": {"Status": "running", "Running": true}
        })
        .to_string();
        let mut served = 0;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /containers/json") {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
                    list_body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
                served += 1;
            } else if first.starts_with("GET /containers/cid-hg-conn/json") {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inspect_body}",
                    inspect_body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
                served += 1;
            }
            if served >= 2 {
                break;
            }
        }
        drop(listener);
    });
    let docker = cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
        .unwrap()
        .with_timeout(std::time::Duration::from_secs(5));
    let state = Arc::new(WorkerState::new(default_auth(), docker));
    let app = build_worker_router_with_state(state);
    let (st, body) = send(
        &app,
        Method::POST,
        "/api/containers/honeygain/image-check",
        TOK,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn proxied_deploy_enforces_cap_ack_account_risk_and_deploy_spec() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
    let h = harness(FakeDockerState::default(), |_| {}).await;

    // 1. NET_ADMIN capability without acknowledgement -> 400 acknowledge_reduced_isolation (net_admin).
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","cap_add":["NET_ADMIN"]},"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080},"acknowledged":["account_risk"]}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"]["error"], "acknowledge_reduced_isolation", "{body}");
    assert_eq!(body["detail"]["needs"], json!(["net_admin"]), "{body}");

    // 2. proxy_risk service (honeygain) without account_risk acknowledgement -> 400 acknowledge_reduced_isolation.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest"},"proxy":{"kind":"socks5","host":"1.2.3.4","port":1080}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"]["error"], "acknowledge_reduced_isolation", "{body}");
    assert_eq!(body["detail"]["needs"], json!(["account_risk"]), "{body}");

    // 3. Deploy spec check (privileged: true) runs before proxy validation -> 403.
    let (st, body) = send(
        &h.app,
        Method::POST,
        "/api/proxied/honeygain/7/deploy",
        TOK,
        Some(r#"{"earner":{"image":"honeygain/honeygain:latest","privileged":true},"proxy":{"kind":"https","host":"1.2.3.4","port":443},"acknowledged":["account_risk"]}"#),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn backup_pause_409_does_not_unpause_and_pause_timeout_attempts_unpause() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        for (mode, expect_unpause) in [
            ("409_paused", 0usize),
            ("409_stopped", 0usize),
            ("500_server_error", 1usize),
            ("dropped_connection", 1usize),
            ("timeout", 1usize),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let unpause_count = Arc::new(AtomicUsize::new(0));
            let unpause_bg = unpause_count.clone();
            let mode_str = mode.to_owned();

            std::thread::spawn(move || {
                let inspect = json!({
                    "Id": "id-myst-p409",
                    "Name": "/cashpilot-mysterium",
                    "Config": {
                        "Image": "mysteriumnetwork/myst:latest",
                        "Labels": {
                            "cashpilot.managed": "true",
                            "cashpilot.service": "mysterium",
                            "cashpilot.instance": "1"
                        }
                    },
                    "State": {"Status": "running", "Running": true},
                    "Mounts": [{
                        "Type": "volume",
                        "Name": "mysterium-data",
                        "Destination": "/var/lib/mysterium-node"
                    }]
                })
                .to_string();

                for stream in listener.incoming() {
                    let Ok(mut sock) = stream else {
                        break;
                    };
                    let unpause_bg = unpause_bg.clone();
                    let mode_str = mode_str.clone();
                    let inspect = inspect.clone();
                    std::thread::spawn(move || {
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first = req.lines().next().unwrap_or("");
                        if first.starts_with("GET /containers/cashpilot-mysterium/json") {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inspect}",
                                inspect.len()
                            );
                            let _ = sock.write_all(resp.as_bytes());
                        } else if first.starts_with("GET /containers/json") {
                            let _ = sock.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
                            );
                        } else if first.starts_with("POST /containers/id-myst-p409/pause") {
                            match mode_str.as_str() {
                                "409_paused" => {
                                    let b = r#"{"message":"Container id-myst-p409 is already paused"}"#;
                                    let r = format!(
                                        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                                        b.len()
                                    );
                                    let _ = sock.write_all(r.as_bytes());
                                }
                                "409_stopped" => {
                                    let b = r#"{"message":"Container id-myst-p409 is not running"}"#;
                                    let r = format!(
                                        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                                        b.len()
                                    );
                                    let _ = sock.write_all(r.as_bytes());
                                }
                                "500_server_error" => {
                                    let b = r#"{"message":"daemon internal error"}"#;
                                    let r = format!(
                                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                                        b.len()
                                    );
                                    let _ = sock.write_all(r.as_bytes());
                                }
                                "dropped_connection" => {
                                    drop(sock);
                                }
                                "timeout" => {
                                    // Longer than the whole test, so only the client timeout ends it.
                                    std::thread::sleep(std::time::Duration::from_secs(40));
                                }
                                _ => {}
                            }
                        } else if first.starts_with("POST /containers/id-myst-p409/unpause") {
                            unpause_bg.fetch_add(1, Ordering::SeqCst);
                            let _ = sock.write_all(
                                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        } else {
                            let _ = sock.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            );
                        }
                    });
                }
            });

            let docker = cashpilot_worker_runtime::DockerClient::from_host(&format!("tcp://{addr}"))
                .unwrap()
                .with_timeout(std::time::Duration::from_secs(2));
            let tmp = tempfile::tempdir().unwrap();
            let mut ws = WorkerState::new(default_auth(), docker);
            ws.data_dir = tmp.path().to_path_buf();
            let app = build_worker_router_with_state(Arc::new(ws));

            let pass_val = format!("pause-test-{mode}-123456");
            let (st, body) = send(
                &app,
                Method::POST,
                "/api/containers/mysterium/backup",
                TOK,
                Some(&json!({"passphrase": pass_val}).to_string()),
            )
            .await;
            assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{mode}: {body}");
            assert_eq!(
                unpause_count.load(Ordering::SeqCst),
                expect_unpause,
                "{mode}: unexpected unpause count"
            );
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn restore_refuses_missing_or_empty_approval_with_400() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let h = harness(FakeDockerState::default(), |_| {}).await;
        for payload in [
            r#"{"bundle_b64":"YWJj","passphrase":"pw","image":"honeygain/honeygain:latest"}"#,
            r#"{"bundle_b64":"YWJj","passphrase":"pw","approval":"","image":"honeygain/honeygain:latest"}"#,
            r#"{"bundle_b64":"YWJj","passphrase":"pw","approval":123,"image":"honeygain/honeygain:latest"}"#,
        ] {
            let (st, body) = send(
                &h.app,
                Method::POST,
                "/api/containers/honeygain/restore",
                TOK,
                Some(payload),
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{payload}: {body}");
            assert!(
                body["detail"].as_str().unwrap_or("").contains("approval"),
                "expected missing-approval 400 message, got: {body}"
            );
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn backup_and_verify_reject_null_and_empty_bodies_like_3x() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let h = harness(FakeDockerState::default(), |_| {}).await;
        for path in [
            "/api/containers/honeygain/backup",
            "/api/containers/honeygain/backup/verify",
        ] {
            let (st, body) = send(&h.app, Method::POST, path, TOK, Some("null")).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path} null: {body}");
            let first = &body["detail"][0];
            assert_eq!(
                first["type"], "model_attributes_type",
                "{path} null: {body}"
            );
            assert_eq!(first["loc"], json!(["body"]), "{path} null: {body}");

            let (st, body) = send(&h.app, Method::POST, path, TOK, None).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path} empty: {body}");
            let first = &body["detail"][0];
            assert_eq!(first["type"], "missing", "{path} empty: {body}");
            assert_eq!(first["loc"], json!(["body"]), "{path} empty: {body}");
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn ping_http_500_counts_as_docker_outage_in_health() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let h = harness(FakeDockerState::default(), |ws| {
            ws.ui_url = String::new();
        })
        .await;

        // 1. Healthy baseline: /_ping returns 200 OK.
        h.state.observe_docker().await;
        assert!(matches!(
            h.state.health_snapshot().docker,
            cashpilot_health::Docker::Reachable
        ));
        let (st, body) = send(&h.app, Method::GET, "/api/health", None, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");

        // 2. /_ping returns HTTP 500: real route GET /api/update/info fails with 503
        //    and MUST start a Docker outage in health_snapshot().
        h.fake.lock().unwrap().down = true;
        let (st, _) = send(&h.app, Method::GET, "/api/update/info", TOK, None).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            matches!(
                h.state.health_snapshot().docker,
                cashpilot_health::Docker::Unreachable { .. }
            ),
            "HTTP 500 on /_ping must record a Docker outage in health_snapshot()"
        );

        // 3. An aged outage (>10 min) must NOT be cleared by a 500 ping on observe_docker,
        //    and /api/health must report 503 degraded with docker_unreachable_for.
        h.state
            .set_docker_unreachable_for(Duration::from_secs(11 * 60));
        h.state.observe_docker().await;
        let (st, body) = send(&h.app, Method::GET, "/api/health", None, None).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["status"], "degraded", "{body}");
        assert_eq!(body["reason"], "cannot reach Docker", "{body}");
        assert!(body.get("docker_unreachable_for").is_some(), "{body}");

        // 4. Recovery once /_ping returns 200 OK again.
        h.fake.lock().unwrap().down = false;
        h.state.observe_docker().await;
        assert!(matches!(
            h.state.health_snapshot().docker,
            cashpilot_health::Docker::Reachable
        ));
        let (st, body) = send(&h.app, Method::GET, "/api/health", None, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert!(body.get("docker_unreachable_for").is_none(), "{body}");
    })
    .await
    .expect("test timed out");
}

/// What the worker's own page says under "Docker access".
#[cfg(unix)]
async fn docker_access_on_the_page(h: &Harness) -> String {
    let (status, html) = send(&h.app, Method::GET, "/", TOK, None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, rest) = html
        .as_str()
        .unwrap()
        .split_once("<label>Docker access</label><span>")
        .expect("the page names the way to Docker");
    rest.split_once("</span>").unwrap().0.to_owned()
}

/// A worker behind a proxy that runs this release's policy.
#[cfg(unix)]
fn behind_a_current_proxy(ws: &mut WorkerState) {
    ws.docker_proxied = true;
    ws.version = "4.1.0".to_owned();
    ws.raw_socket = ws.data_dir.join("docker.sock");
    ws.proxy_digest_path = ws.data_dir.join("policy.digest");
    let digest = cashpilot_socket_policy::digest().unwrap();
    std::fs::write(&ws.proxy_digest_path, digest).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn the_worker_page_warns_about_nothing_on_a_healthy_install() {
    let h = harness(FakeDockerState::default(), behind_a_current_proxy).await;
    assert_eq!(docker_access_on_the_page(&h).await, "socket proxy");

    let mut socket = None;
    let h = harness(FakeDockerState::default(), |ws| {
        ws.docker_proxied = false;
        ws.raw_socket = ws.data_dir.join("docker.sock");
        ws.proxy_digest_path = ws.data_dir.join("no-digest");
        socket = Some(std::os::unix::net::UnixListener::bind(&ws.raw_socket).unwrap());
    })
    .await;
    assert_eq!(
        docker_access_on_the_page(&h).await,
        "direct socket (root on this host)"
    );
    drop(socket);
}

#[cfg(unix)]
#[tokio::test]
async fn the_worker_page_says_to_remove_a_raw_socket_mounted_beside_the_proxy() {
    let (mut socket, mut path) = (None, String::new());
    let h = harness(FakeDockerState::default(), |ws| {
        behind_a_current_proxy(ws);
        socket = Some(std::os::unix::net::UnixListener::bind(&ws.raw_socket).unwrap());
        path = ws.raw_socket.display().to_string();
    })
    .await;
    assert_eq!(
        docker_access_on_the_page(&h).await,
        format!("socket proxy, but {path} is also mounted: remove that path from the worker")
    );
    drop(socket);
}

#[cfg(unix)]
#[tokio::test]
async fn the_worker_page_notes_a_raw_socket_that_the_worker_cannot_open() {
    use std::os::unix::fs::PermissionsExt;
    // Root can open a socket of any mode.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let (mut socket, mut path) = (None, std::path::PathBuf::new());
    let h = harness(FakeDockerState::default(), |ws| {
        behind_a_current_proxy(ws);
        socket = Some(std::os::unix::net::UnixListener::bind(&ws.raw_socket).unwrap());
        path = ws.raw_socket.clone();
    })
    .await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        docker_access_on_the_page(&h).await,
        format!(
            "socket proxy ({} is in this container, but the worker&#x27;s user cannot open it. \
             If your install lets you, remove that path from the worker&#x27;s container.)",
            path.display()
        )
    );
    drop(socket);
}

#[cfg(unix)]
#[tokio::test]
async fn the_worker_page_says_how_to_renew_a_proxy_with_an_old_policy() {
    let h = harness(FakeDockerState::default(), |ws| {
        behind_a_current_proxy(ws);
        std::fs::write(&ws.proxy_digest_path, "0123456789ab").unwrap();
    })
    .await;
    let text = docker_access_on_the_page(&h).await;
    assert!(
        text.starts_with(
            "socket proxy: its policy is not the one this worker image (v4.1.0) expects"
        ),
        "{text}"
    );
    assert!(
        text.contains("drumsergio/cashpilot-socket-proxy:4.1.0"),
        "{text}"
    );
    assert!(text.contains("compose"), "{text}");

    // Installed without Compose, as on Unraid: no compose command there.
    h.fake.lock().unwrap().containers.insert(
        "cashpilot-worker".into(),
        json!({"Id": "w1", "Name": "/cashpilot-worker", "Config": {"Labels": {}}}),
    );
    let text = docker_access_on_the_page(&h).await;
    assert!(text.contains("Unraid"), "{text}");
    assert!(!text.contains("docker compose"), "{text}");
}

#[tokio::test]
async fn proxy_policy_fix_uses_state_version_and_dev_fallback() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        // 1. Packaged release version ("4.0.0") on Compose and Unraid.
        let mut fake = FakeDockerState::default();
        fake.containers.insert(
            "cashpilot-worker".into(),
            json!({
                "Id": "w1",
                "Name": "/cashpilot-worker",
                "Config": {
                    "Image": "drumsergio/cashpilot-worker:4.0.0",
                    "Labels": {"com.docker.compose.project": "cashpilot"}
                }
            }),
        );
        let h = harness(fake, |ws| {
            ws.docker_proxied = true;
            ws.version = "4.0.0".to_owned();
            ws.proxy_digest_path = ws.data_dir.join("missing-digest");
        })
        .await;
        let (st, body) = send(&h.app, Method::GET, "/api/update/info", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["proxy_policy_current"], json!(false), "{body}");
        assert_eq!(body["proxy_policy_fix"]["kind"], "compose", "{body}");
        assert_eq!(body["proxy_policy_fix"]["release"], "v4.0.0", "{body}");
        assert!(
            body["proxy_policy_fix"]["url"]
                .as_str()
                .unwrap()
                .contains("/blob/v4.0.0/docker-compose.yml"),
            "{body}"
        );

        // Unraid (no compose label) with packaged version.
        h.fake
            .lock()
            .unwrap()
            .containers
            .get_mut("cashpilot-worker")
            .unwrap()["Config"]["Labels"] = json!({});
        let (st, body) = send(&h.app, Method::GET, "/api/update/info", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["proxy_policy_fix"]["kind"], "unraid", "{body}");
        assert_eq!(body["proxy_policy_fix"]["release"], "v4.0.0", "{body}");
        assert_eq!(
            body["proxy_policy_fix"]["command"], "drumsergio/cashpilot-socket-proxy:4.0.0",
            "{body}"
        );

        // 2. Pre-release version ("4.0.0-rc1") shows its `v` prefix, linking main / latest.
        let h_rc = harness(FakeDockerState::default(), |ws| {
            ws.docker_proxied = true;
            ws.version = "4.0.0-rc1".to_owned();
            ws.proxy_digest_path = ws.data_dir.join("missing-digest");
        })
        .await;
        let (st, body) = send(&h_rc.app, Method::GET, "/api/update/info", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["proxy_policy_fix"]["release"], "v4.0.0-rc1", "{body}");
        assert!(
            body["proxy_policy_fix"]["url"]
                .as_str()
                .unwrap()
                .contains("/blob/main/docker-compose.yml"),
            "{body}"
        );

        // 3. Fallback ("dev") uses main / latest.
        let h_dev = harness(FakeDockerState::default(), |ws| {
            ws.docker_proxied = true;
            ws.version = "dev".to_owned();
            ws.proxy_digest_path = ws.data_dir.join("missing-digest");
        })
        .await;
        let (st, body) = send(&h_dev.app, Method::GET, "/api/update/info", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["proxy_policy_fix"]["release"], "dev", "{body}");
        assert!(
            body["proxy_policy_fix"]["url"]
                .as_str()
                .unwrap()
                .contains("/blob/main/docker-compose.yml"),
            "{body}"
        );
    })
    .await
    .expect("test timed out");
}

#[cfg(not(windows))]
#[tokio::test]
async fn gvisor_check_ping_500_preserves_outage_clock() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fake = FakeDockerState {
            down: true,
            ..Default::default()
        };
        let h = harness(fake, |ws| {
            ws.ui_url = String::new();
        })
        .await;
        h.state
            .set_docker_unreachable_for(Duration::from_secs(11 * 60));

        let (st, _) = send(&h.app, Method::POST, "/api/layers/gvisor-check", TOK, None).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

        let (st, body) = send(&h.app, Method::GET, "/api/health", None, None).await;
        assert_eq!(
            st,
            StatusCode::SERVICE_UNAVAILABLE,
            "gVisor check during outage must not reset outage clock: {body}"
        );
        assert_eq!(body["status"], "degraded", "{body}");
    })
    .await
    .expect("test timed out");
}

#[tokio::test]
async fn gvisor_check_publishes_to_heartbeat_and_isolation_on_survives_restart() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        // Fresh WorkerState simulating a restart with isolation_env="auto" and persisted
        // .isolation_on marker in data_dir: gvisor-check must probe on cashpilot-isolated
        // and publish its result into system_info.layers.gvisor_check.
        // A managed earner on the default bridge makes the marker decide the network.
        let mut fake = FakeDockerState {
            runtimes: vec!["runc".into()],
            ..Default::default()
        };
        fake.containers.insert(
            "cashpilot-honeygain".into(),
            json!({
                "Id": "c".repeat(64),
                "Name": "/cashpilot-honeygain",
                "Names": ["/cashpilot-honeygain"],
                "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"},
                "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}},
                "State": {"Status": "running", "Running": true},
                "HostConfig": {"NetworkMode": "bridge"},
                "NetworkSettings": {"Networks": {"bridge": {}}}
            }),
        );
        let h = harness(fake, |ws| {
            ws.isolation_env = "auto".to_owned();
        })
        .await;
        let (st, body) = send(&h.app, Method::POST, "/api/layers/gvisor-check", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["network"], "bridge", "without the marker: {body}");
        std::fs::write(h.state.data_dir.join(".isolation_on"), "on\n").unwrap();

        let (st, body) = send(&h.app, Method::POST, "/api/layers/gvisor-check", TOK, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "not_installed", "{body}");
        assert_eq!(
            body["network"], "cashpilot-isolated",
            "persisted .isolation_on must survive restart and select cashpilot-isolated: {body}"
        );

        let report = h.state.layers.report(&h.state).await;
        assert_eq!(
            report["gvisor_check"], body,
            "POST /api/layers/gvisor-check must publish its result to layers.report(): {report}"
        );
    })
    .await
    .expect("test timed out");
}

/// A volume this worker cannot judge is kept, and a slash at the end of a catalog target never
/// hides the volume it names.
#[tokio::test]
async fn a_volume_that_may_be_critical_is_kept() {
    let catalog = |files: Vec<(&str, String)>| {
        let entries = files.iter().map(|(p, y)| ((*p).into(), y.as_bytes()));
        Arc::new(
            cashpilot_catalog::Catalog::load_entries(
                entries,
                cashpilot_bundled_assets::ratings_yml(),
            )
            .unwrap(),
        )
    };
    let storj = include_str!("../../../../services/storage/storj.yml").replacen(
        "- target: \"/app/config\"",
        "- target: \"/app/config/\"",
        1,
    );
    let slashed = catalog(vec![("storage/storj.yml", storj)]);
    assert_eq!(
        slashed.get("storj").unwrap().data()["docker"]["critical_volumes"][1]["target"],
        "/app/config/"
    );
    for (catalog, holds) in [
        (
            catalog(vec![]),
            "'storj' is not in the catalog on this worker",
        ),
        (slashed, "Stored customer data and the node's held amount"),
    ] {
        let mut fake = FakeDockerState::default();
        let mut node = managed(
            "storj",
            "cashpilot-storj",
            "id-storj",
            json!({}),
            json!({"NetworkMode": "bridge"}),
        );
        node["Mounts"] = json!([{
            "Type": "volume", "Name": "storj_config", "Destination": "/app/config"
        }]);
        fake.containers.insert("cashpilot-storj".into(), node);
        fake.volumes.insert(
            "storj_config".into(),
            json!({"Name": "storj_config", "CreatedAt": "2024-01-02T03:04:05Z"}),
        );
        let h = harness(fake, |ws| ws.catalog = catalog).await;
        let (st, body) = send(
            &h.app,
            Method::DELETE,
            "/api/containers/storj?delete_volumes=true",
            TOK,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["detail"]["error"], "critical_volume", "{body}");
        let blocked = &body["detail"]["blocked"][0];
        assert_eq!(blocked["volume"], "storj_config");
        assert!(blocked["holds"].as_str().unwrap().contains(holds), "{body}");
        assert_docker_untouched(&h.fake);
    }
}
