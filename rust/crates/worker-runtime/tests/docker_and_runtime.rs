use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::Uri;
use axum::routing::{get, post};
use axum::{Json, Router};
use cashpilot_config::{Env, WorkerSettings};
use cashpilot_socket_policy::{digest as expected_policy_digest, write_digest_file};
use cashpilot_worker_runtime::{
    DockerClient, DockerEndpoint, DockerError, PolicyVerification, STOP_TIMEOUT, WorkerRuntime,
    WorkerRuntimeError,
};
use serde_json::json;

#[test]
fn endpoint_parsing_refuses_https_and_defaults_tcp_to_2375() {
    // https:// must be refused, never silently downgraded to plaintext TCP.
    let err = DockerEndpoint::parse("https://docker.lan:2376").unwrap_err();
    assert!(
        matches!(err, DockerError::InvalidEndpoint(ref msg) if msg.contains("TLS")),
        "expected TLS refusal for https://, got {err:?}"
    );
    assert!(DockerEndpoint::parse("HTTPS://docker.lan").is_err());

    // tcp://host with no port means 2375 (Docker default), NOT 80.
    assert_eq!(
        DockerEndpoint::parse("tcp://docker.lan").unwrap(),
        DockerEndpoint::Tcp {
            host: "docker.lan".into(),
            port: 2375
        }
    );
    assert_eq!(
        DockerEndpoint::parse("tcp://docker.lan:2376").unwrap(),
        DockerEndpoint::Tcp {
            host: "docker.lan".into(),
            port: 2376
        }
    );
    assert_eq!(
        DockerEndpoint::parse("http://127.0.0.1").unwrap(),
        DockerEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 80
        }
    );
    assert!(DockerEndpoint::parse("ssh://root@box").is_err());
    #[cfg(unix)]
    {
        assert_eq!(
            DockerEndpoint::parse("unix:///var/run/docker.sock").unwrap(),
            DockerEndpoint::Unix("/var/run/docker.sock".into())
        );
        assert!(DockerEndpoint::parse("unix://relative.sock").is_err());
    }
}

#[test]
fn worker_runtime_serve_refuses_plaintext_tcp_and_https() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);

    for host in [
        "tcp://127.0.0.1:2375",
        "tcp://127.0.0.1",
        "http://127.0.0.1:2375",
        "https://127.0.0.1:2376",
    ] {
        let settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        let err = match WorkerRuntime::start(settings, host) {
            Ok(_) => panic!("expected serve to refuse {host}"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(_))
            ),
            "unexpected error for {host}: {err:?}"
        );
    }
}

#[tokio::test]
async fn stop_container_does_not_hit_short_default_timeout_and_passes_t() {
    assert_eq!(STOP_TIMEOUT, Duration::from_secs(900));

    let seen_t: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_t_clone = Arc::clone(&seen_t);

    let app = Router::new()
        .route(
            "/_ping",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                "OK"
            }),
        )
        .route(
            "/containers/storj/stop",
            post(move |uri: Uri| {
                let seen = Arc::clone(&seen_t_clone);
                async move {
                    seen.lock()
                        .unwrap()
                        .push(uri.query().map(ToOwned::to_owned));
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    http::StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Short regular request timeout (50 ms), default 900 s stop timeout.
    let client = DockerClient::from_host(&format!("http://{addr}"))
        .unwrap()
        .with_timeout(Duration::from_millis(50));

    // Regular request hits the 50 ms default timeout.
    assert!(matches!(client.ping().await, Err(DockerError::Timeout)));

    // Stop requests do NOT hit the 50 ms default timeout.
    client.stop_container("storj", None).await.unwrap();
    client.stop_container("storj", Some(300)).await.unwrap();

    assert_eq!(
        *seen_t.lock().unwrap(),
        vec![None, Some("t=300".to_owned())]
    );
}

#[tokio::test]
async fn response_body_size_is_capped() {
    let app = Router::new()
        .route("/small", get(|| async { "ok" }))
        .route("/huge", get(|| async { "x".repeat(4096) }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = DockerClient::from_host(&format!("http://{addr}"))
        .unwrap()
        .with_max_response_bytes(128);

    let small = client
        .request(http::Method::GET, "/small", None)
        .await
        .unwrap();
    assert_eq!(small.text(), "ok");

    let err = client
        .request(http::Method::GET, "/huge", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, DockerError::ResponseTooLarge { limit: 128 }),
        "expected ResponseTooLarge(128), got {err:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn startup_check_pings_inventories_and_warns_without_refusing_on_mismatch_or_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("docker.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

    let app = Router::new().route("/_ping", get(|| async { "OK" })).route(
        "/containers/json",
        get(|| async {
            Json(json!([
                {"Id": "c1", "Labels": {"cashpilot.deployed-by": "worker"}},
                {"Id": "c2", "Labels": {"cashpilot.deployed-by": "direct"}},
                {"Id": "c3", "Labels": {"other": "ignore"}}
            ]))
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);
    let settings = WorkerSettings::read(&env, "test-box")
        .into_result()
        .unwrap();
    let docker_host = format!("unix://{}", sock_path.display());

    let rt = WorkerRuntime::start(settings, &docker_host).unwrap();
    let expected = expected_policy_digest().unwrap();

    // 1. Missing digest file -> warns, does not refuse.
    let missing_path = dir.path().join("missing.digest");
    let summary = rt.startup_check(&missing_path).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert!(matches!(summary.policy, PolicyVerification::Missing { .. }));
    assert!(summary.policy.warning_message(&missing_path).is_some());

    // 2. Mismatched digest file -> warns, does not refuse.
    let mismatch_path = dir.path().join("mismatch.digest");
    write_digest_file(&mismatch_path, "0000000000000000").unwrap();
    let summary = rt.startup_check(&mismatch_path).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert_eq!(
        summary.policy,
        PolicyVerification::Mismatch {
            expected: expected.clone(),
            actual: "0000000000000000".into(),
        }
    );
    let warn = summary.policy.warning_message(&mismatch_path).unwrap();
    assert!(warn.contains("mismatch"), "{warn}");

    // 3. Unreadable digest path (a directory cannot be read as a file) -> warns, does not refuse.
    let unreadable_path = dir.path().join("unreadable.digest");
    std::fs::create_dir_all(&unreadable_path).unwrap();
    let summary = rt.startup_check(&unreadable_path).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert!(matches!(
        summary.policy,
        PolicyVerification::Unreadable { .. }
    ));
    let warn = summary.policy.warning_message(&unreadable_path).unwrap();
    assert!(warn.contains("could not read"), "{warn}");

    // 4. Matched digest file -> no warning.
    let matched_path = dir.path().join("matched.digest");
    write_digest_file(&matched_path, &expected).unwrap();
    let summary = rt.startup_check(&matched_path).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert_eq!(summary.policy, PolicyVerification::Matched { expected });
    assert!(summary.policy.warning_message(&matched_path).is_none());
}
