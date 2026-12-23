//! Dedicated process for testing shutdown drain of a detached deploy, so the
//! process-wide detached task tracker is not shared with parallel tests.

mod common;

use std::time::Duration;

use axum::{body::Body, extract::ConnectInfo, http::Request};
use serde_json::json;
use tokio::{io::AsyncWriteExt, net::TcpListener};
use tower::ServiceExt;

use common::{boxed_disconnect, count};

#[tokio::test]
async fn shutdown_waits_for_detached_deploy() {
    let (env, log) = boxed_disconnect(500).await;
    let body =
        json!({"env":{"HONEYGAIN_EMAIL":"a@b.invalid","HONEYGAIN_PASSWORD":"pw"}}).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = env.app.clone();
    let scope = cashpilot_server::detached::Scope::new();
    let server_scope = scope.clone();
    tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let svc = hyper::service::service_fn(move |mut r: Request<hyper::body::Incoming>| {
            let app = app.clone();
            let scope = server_scope.clone();
            async move {
                r.extensions_mut().insert(ConnectInfo(peer));
                scope.run(app.oneshot(r.map(Body::new))).await
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
            .await;
    });
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!(
            "POST /api/deploy/honeygain?worker_id=1 HTTP/1.1
Host: localhost:8080
Origin: http://localhost:8080
Cookie: {}
Content-Type: application/json
Content-Length: {}

{body}",
            env.owner_cookie,
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    for _ in 0..3000 {
        if log.lock().unwrap().iter().any(|r| r.0 == "POST") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Browser disconnects mid-deploy, then shutdown drain runs immediately:
    drop(s);
    assert!(
        scope.drain(Duration::from_secs(5)).await,
        "shutdown drain timed out before detached deploy finished"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployment_specs WHERE slug='honeygain'"
        ),
        1,
        "record missing after shutdown drained detached deploy"
    );
}
