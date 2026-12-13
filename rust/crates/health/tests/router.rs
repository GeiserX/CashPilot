//! Mirrors test_ui_health_endpoint, test_worker_heartbeat_health,
//! test_worker_docker_health and test_cleartext_refusal without opening a socket.

use std::{
    future::ready,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_health::{Docker, Health, Heartbeat, HeartbeatError, Server, Worker, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn fixed<T: Health + Clone + Send + Sync + 'static>(state: T) -> Router {
    routes(move || ready(Some((state.clone(), Duration::ZERO))))
}

async fn check(app: Router, status: u16) -> Value {
    let response = app
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), status);
    assert_eq!(response.headers()["content-type"], "application/json");
    serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap()
}

fn server() -> Server {
    Server {
        scheduler_running: true,
        collection_interval_minutes: 60_u32.try_into().unwrap(),
        collection_age_ms: 9_000_000,
        database_readable: true,
    }
}

#[tokio::test]
async fn collection_staleness_is_strict_and_uses_the_configured_interval() {
    assert_eq!(check(fixed(server()), 200).await, json!({"status":"ok"}));
    let mut state = server();
    state.collection_interval_minutes = 1_u32.try_into().unwrap();
    state.collection_age_ms = 150_000;
    let app = routes(move || ready(Some((state.clone(), Duration::from_nanos(1)))));
    assert_eq!(
        check(app, 503).await,
        json!({
            "status":"degraded", "problems":["no collection completed in 2 minutes"]
        })
    );
}

#[tokio::test]
async fn server_emits_fixed_problems_in_order() {
    for (running, readable, age, expected) in [
        (false, true, 0, vec!["scheduler stopped"]),
        (true, false, 0, vec!["database unreadable"]),
        (
            false,
            false,
            9_000_001,
            vec![
                "scheduler stopped",
                "no collection completed in 150 minutes",
                "database unreadable",
            ],
        ),
    ] {
        let state = Server {
            scheduler_running: running,
            database_readable: readable,
            collection_age_ms: age,
            ..server()
        };
        assert_eq!(
            check(fixed(state), 503).await,
            json!({"status":"degraded","problems":expected})
        );
    }
}

fn worker(heartbeat: Heartbeat, docker: Docker) -> Worker {
    Worker {
        worker: "box".into(),
        heartbeat,
        docker,
    }
}

fn configured(
    consecutive_failures: u64,
    last_success_age_ms: u64,
    error: Option<HeartbeatError>,
) -> Heartbeat {
    Heartbeat::Configured {
        consecutive_failures,
        last_success_age_ms,
        last_heartbeat: "never".into(),
        error,
    }
}

#[tokio::test]
async fn standalone_fresh_and_short_outages_keep_the_healthy_shape() {
    for heartbeat in [
        Heartbeat::Unconfigured,
        configured(0, 0, None),
        configured(11, 960_000, Some(HeartbeatError::Connection)),
    ] {
        let state = worker(
            heartbeat,
            Docker::Unreachable {
                outage_ms: 600_000,
                proxied: false,
            },
        );
        assert_eq!(
            check(fixed(state), 200).await,
            json!({"status":"ok","worker":"box"})
        );
    }
}

#[tokio::test]
async fn counted_misses_and_a_hung_task_each_degrade_independently() {
    let state = worker(
        configured(12, 660_999, Some(HeartbeatError::Connection)),
        Docker::Reachable,
    );
    assert_eq!(
        check(fixed(state), 503).await,
        json!({
            "status":"degraded","worker":"box","reason":"not reporting to the UI","error":"connection failed",
            "last_heartbeat":"never","consecutive_failures":"12","last_success_age":"660s"
        })
    );
    let hung = worker(configured(0, 960_001, None), Docker::Reachable);
    assert_eq!(
        check(fixed(hung), 503).await,
        json!({
            "status":"degraded","worker":"box","reason":"not reporting to the UI",
            "last_heartbeat":"never","consecutive_failures":"0","last_success_age":"960s"
        })
    );
}

#[tokio::test]
async fn refusal_is_immediate_and_has_no_heartbeat_details_or_host_input() {
    let body = check(fixed(worker(Heartbeat::Refused, Docker::Reachable)), 503).await;
    assert_eq!(body["reason"], "not reporting to the UI");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("CASHPILOT_UI_URL is plain http:// to a host,")
    );
    assert!(body["error"].as_str().unwrap().contains("https://"));
    assert!(body.get("last_heartbeat").is_none());
    assert!(body.get("consecutive_failures").is_none());
}

#[tokio::test]
async fn docker_outage_and_recovery_are_observed_on_the_same_router() {
    let state = Arc::new(Mutex::new(worker(
        Heartbeat::Unconfigured,
        Docker::Unreachable {
            outage_ms: 600_001,
            proxied: true,
        },
    )));
    let source = state.clone();
    let app = routes(move || ready(Some((source.lock().unwrap().clone(), Duration::ZERO))));
    let body = check(app.clone(), 503).await;
    assert_eq!(body["reason"], "cannot reach Docker");
    assert_eq!(body["docker_unreachable_for"], "600s");
    assert!(
        body["docker"]
            .as_str()
            .unwrap()
            .contains("docker restart cashpilot-socket-proxy")
    );
    state.lock().unwrap().docker = Docker::Reachable;
    assert_eq!(check(app, 200).await, json!({"status":"ok","worker":"box"}));
}

#[tokio::test]
async fn reports_both_problems_and_the_raw_socket_fix() {
    let state = worker(
        configured(12, 0, Some(HeartbeatError::Preparation)),
        Docker::Unreachable {
            outage_ms: 660_000,
            proxied: false,
        },
    );
    let body = check(fixed(state), 503).await;
    assert_eq!(
        body["reason"],
        "not reporting to the UI; cannot reach Docker"
    );
    assert_eq!(body["error"], "internal error preparing the heartbeat");
    assert!(
        body["docker"]
            .as_str()
            .unwrap()
            .contains("restart this worker")
    );
}

#[tokio::test]
async fn missing_observations_cannot_pass_and_only_get_is_registered() {
    for app in [
        routes(|| ready(None::<(Server, Duration)>)),
        routes(|| ready(None::<(Worker, Duration)>)),
    ] {
        assert_eq!(
            check(app.clone(), 503).await,
            json!({"status":"unavailable"})
        );
        for method in ["HEAD", "POST", "OPTIONS"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/health")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()["allow"], "GET");
        }
        let response = app
            .oneshot(
                Request::get("/api/health-probes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
