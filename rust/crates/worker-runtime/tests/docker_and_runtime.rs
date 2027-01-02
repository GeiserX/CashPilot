use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::Uri;
use axum::routing::{get, post};
use cashpilot_config::{Env, WorkerSettings, check};
use cashpilot_worker_runtime::{
    DEFAULT_TIMEOUT, DockerClient, DockerEndpoint, DockerError, MIGRATOR_STOP_TIMEOUT,
    WorkerRuntime, WorkerRuntimeError, default_digest_path_for_endpoint, digest_path_for_endpoint,
};

#[test]
fn endpoint_parsing_refuses_https_ssh_npipe_and_missing_port() {
    // https:// (TLS), ssh://, and npipe:// must be refused as not supported in 4.0 yet.
    let err = DockerEndpoint::parse("https://docker.lan:2376").unwrap_err();
    assert!(
        matches!(err, DockerError::InvalidEndpoint(ref msg) if msg.contains("not supported in 4.0 yet")),
        "expected not-supported-in-4.0 refusal for https://, got {err:?}"
    );
    assert!(DockerEndpoint::parse("HTTPS://docker.lan").is_err());

    let ssh_err = DockerEndpoint::parse("ssh://root@box").unwrap_err();
    assert!(
        matches!(ssh_err, DockerError::InvalidEndpoint(ref msg) if msg.contains("not supported in 4.0 yet")),
        "expected not-supported-in-4.0 refusal for ssh://, got {ssh_err:?}"
    );

    let npipe_err = DockerEndpoint::parse("npipe:////./pipe/docker_engine").unwrap_err();
    assert!(
        matches!(npipe_err, DockerError::InvalidEndpoint(ref msg) if msg.contains("not supported in 4.0 yet")),
        "expected not-supported-in-4.0 refusal for npipe://, got {npipe_err:?}"
    );

    // tcp:// and http:// with no port must be refused (matching docker-py 7.2.0).
    let tcp_no_port = DockerEndpoint::parse("tcp://docker.lan").unwrap_err();
    assert!(
        matches!(tcp_no_port, DockerError::InvalidEndpoint(ref msg) if msg.contains("port is required")),
        "expected port-required refusal for tcp://docker.lan, got {tcp_no_port:?}"
    );
    let http_no_port = DockerEndpoint::parse("http://127.0.0.1").unwrap_err();
    assert!(
        matches!(http_no_port, DockerError::InvalidEndpoint(ref msg) if msg.contains("port is required")),
        "expected port-required refusal for http://127.0.0.1, got {http_no_port:?}"
    );

    // Explicit ports on tcp:// and http:// (including :80, uppercase scheme, and empty host -> 127.0.0.1) are accepted.
    assert_eq!(
        DockerEndpoint::parse("tcp://docker.lan:2376").unwrap(),
        DockerEndpoint::Tcp {
            host: "docker.lan".into(),
            port: 2376
        }
    );
    assert_eq!(
        DockerEndpoint::parse("HTTP://127.0.0.1:80").unwrap(),
        DockerEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 80
        }
    );
    assert_eq!(
        DockerEndpoint::parse("tcp://:2375").unwrap(),
        DockerEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 2375
        }
    );
    assert_eq!(
        DockerEndpoint::parse("http://:2375").unwrap(),
        DockerEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 2375
        }
    );
    // Port 0 must be refused as "port is required", matching docker-py 7.2.0.
    let port_zero_err = DockerEndpoint::parse("tcp://127.0.0.1:0").unwrap_err();
    assert!(
        matches!(port_zero_err, DockerError::InvalidEndpoint(ref msg) if msg.contains("port is required")),
        "expected port-required refusal for tcp://127.0.0.1:0, got {port_zero_err:?}"
    );
    let empty_host_port_zero_err = DockerEndpoint::parse("tcp://:0").unwrap_err();
    assert!(
        matches!(empty_host_port_zero_err, DockerError::InvalidEndpoint(ref msg) if msg.contains("port is required")),
        "expected port-required refusal for tcp://:0, got {empty_host_port_zero_err:?}"
    );
    #[cfg(unix)]
    {
        assert_eq!(
            DockerEndpoint::parse("unix:///var/run/docker.sock").unwrap(),
            DockerEndpoint::Unix("/var/run/docker.sock".into())
        );
        assert_eq!(
            DockerEndpoint::parse("UNIX:///var/run/docker.sock").unwrap(),
            DockerEndpoint::Unix("/var/run/docker.sock".into())
        );
        assert!(DockerEndpoint::parse("unix://relative.sock").is_err());
    }
}

#[test]
fn check_and_serve_agree_on_docker_host_accept_and_refuse() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    // Accepted hosts: unix / UNIX (on unix), tcp / http with explicit port (including empty host -> 127.0.0.1).
    #[cfg(unix)]
    let accepted = [
        "tcp://127.0.0.1:2375",
        "tcp://127.0.0.1:02375",
        "http://127.0.0.1:2375",
        "tcp://:2375",
        "http://:2375",
        "unix:///var/run/docker.sock",
        "UNIX:///var/run/docker.sock",
    ];
    #[cfg(not(unix))]
    let accepted = [
        "tcp://127.0.0.1:2375",
        "http://127.0.0.1:2375",
        "tcp://:2375",
        "http://:2375",
    ];

    for (idx, host) in accepted.into_iter().enumerate() {
        let sub_data = data_dir.join(format!("ok-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_ne!(
            report.exit_code(),
            1,
            "check unexpectedly refused {host}: {:?}",
            report.findings
        );
        let settings = settings.unwrap_or_else(|| panic!("check returned None for {host}"));
        let rt = WorkerRuntime::start(settings, host)
            .unwrap_or_else(|e| panic!("serve unexpectedly refused {host}: {e}"));
        drop(rt);
    }

    // Refused hosts: https (TLS), ssh, npipe, and tcp/http without a non-zero port.
    let refused_hosts = [
        ("https://127.0.0.1:2376", "not supported in 4.0 yet"),
        ("ssh://root@box", "not supported in 4.0 yet"),
        ("npipe:////./pipe/docker_engine", "not supported in 4.0 yet"),
        ("tcp://127.0.0.1", "port is required"),
        ("http://127.0.0.1", "port is required"),
        ("tcp://127.0.0.1:0", "port is required"),
        ("http://127.0.0.1:0", "port is required"),
        ("tcp://:0", "port is required"),
        ("/var/run/docker.sock", "unsupported Docker scheme"),
        ("ftp://docker.lan:2375", "unsupported Docker scheme"),
        ("unix://relative.sock", "unix socket path must be absolute"),
        ("unix:/var/run/docker.sock", "unsupported Docker scheme"),
    ];
    for (idx, (host, expected_msg)) in refused_hosts.into_iter().enumerate() {
        let sub_data = data_dir.join(format!("bad-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(
            report.exit_code(),
            1,
            "check should refuse {host}: {:?}",
            report.findings
        );
        assert!(
            settings.is_none(),
            "check should return None settings for {host}"
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.message.contains(expected_msg)),
            "check refusal for {host} should contain {expected_msg:?}: {:?}",
            report.findings
        );

        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        let err = match WorkerRuntime::start(raw_settings, host) {
            Ok(_) => panic!("serve unexpectedly accepted {host}"),
            Err(err) => err,
        };
        // Without unix sockets, serve refuses every unix:// host before it reads the path.
        let serve_msg = if cfg!(unix) || !host.starts_with("unix://") {
            expected_msg
        } else {
            "unix sockets are not supported on this platform"
        };
        assert!(
            matches!(
                err,
                WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(ref msg))
                    if msg.contains(serve_msg)
            ),
            "unexpected serve error for {host}: {err:?}"
        );
    }

    // Refused TLS env vars: non-empty DOCKER_TLS_VERIFY or DOCKER_CERT_PATH with an otherwise
    // valid tcp:// host must be refused by both check and serve.
    for (idx, (var, val)) in [
        ("DOCKER_TLS_VERIFY", "1"),
        ("DOCKER_TLS_VERIFY", "   "),
        ("DOCKER_CERT_PATH", "/certs"),
        ("DOCKER_CERT_PATH", " \t "),
    ]
    .into_iter()
    .enumerate()
    {
        let sub_data = data_dir.join(format!("tls-env-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let host = "tcp://127.0.0.1:2375";
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
            (var, val),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(
            report.exit_code(),
            1,
            "check should refuse {var}={val}: {:?}",
            report.findings
        );
        assert!(
            settings.is_none(),
            "check should return None settings for {var}={val}"
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.message.contains("not supported in 4.0 yet")),
            "check refusal for {var}={val} should say not supported in 4.0 yet: {:?}",
            report.findings
        );

        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        let err = match WorkerRuntime::start(raw_settings, host) {
            Ok(_) => panic!("serve unexpectedly accepted {var}={val}"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(ref msg))
                    if msg.contains("not supported in 4.0 yet")
            ),
            "unexpected serve error for {var}={val}: {err:?}"
        );
    }
}

#[test]
fn unreadable_tls_environment_fails_closed_for_tcp_and_is_ignored_for_unix() {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    #[cfg(unix)]
    let unreadable = {
        let mut bytes = b"1".to_vec();
        bytes.push(0xff);
        OsString::from_vec(bytes)
    };
    #[cfg(not(unix))]
    let unreadable = OsString::from("1");

    let dir = tempfile::tempdir().unwrap();
    let fleet = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();

    let env = Env::from_os_pairs([
        (
            OsString::from("CASHPILOT_DATA_DIR"),
            OsString::from(data.as_os_str()),
        ),
        (
            OsString::from("CASHPILOT_FLEET_DIR"),
            OsString::from(fleet.as_os_str()),
        ),
        (
            OsString::from("DOCKER_HOST"),
            OsString::from("tcp://127.0.0.1:2375"),
        ),
        (OsString::from("DOCKER_TLS_VERIFY"), unreadable.clone()),
    ]);
    let (report, settings) = check::worker(&env, "test-box");
    assert_eq!(report.exit_code(), 1);
    assert!(settings.is_none());
    assert!(report.findings.iter().any(|finding| {
        finding.key == "DOCKER_TLS_VERIFY" && finding.message.contains("not supported")
    }));
    let settings = WorkerSettings::read(&env, "test-box")
        .into_result()
        .unwrap();
    assert!(WorkerRuntime::start(settings, "tcp://127.0.0.1:2375").is_err());

    let cert_env = Env::from_os_pairs([
        (
            OsString::from("CASHPILOT_DATA_DIR"),
            OsString::from(data.as_os_str()),
        ),
        (
            OsString::from("CASHPILOT_FLEET_DIR"),
            OsString::from(fleet.as_os_str()),
        ),
        (
            OsString::from("DOCKER_HOST"),
            OsString::from("http://127.0.0.1:2375"),
        ),
        (OsString::from("DOCKER_CERT_PATH"), unreadable.clone()),
    ]);
    let (report, settings) = check::worker(&cert_env, "test-box");
    assert_eq!(report.exit_code(), 1);
    assert!(settings.is_none());
    let settings = WorkerSettings::read(&cert_env, "test-box")
        .into_result()
        .unwrap();
    assert!(WorkerRuntime::start(settings, "http://127.0.0.1:2375").is_err());

    #[cfg(unix)]
    {
        let unix_env = Env::from_os_pairs([
            (
                OsString::from("CASHPILOT_DATA_DIR"),
                OsString::from(data.as_os_str()),
            ),
            (
                OsString::from("CASHPILOT_FLEET_DIR"),
                OsString::from(fleet.as_os_str()),
            ),
            (
                OsString::from("DOCKER_HOST"),
                OsString::from("unix:///var/run/docker.sock"),
            ),
            (OsString::from("DOCKER_TLS_VERIFY"), unreadable),
        ]);
        let (report, settings) = check::worker(&unix_env, "test-box");
        assert_ne!(report.exit_code(), 1, "{:?}", report.findings);
        let settings = settings.unwrap();
        assert!(WorkerRuntime::start(settings, "unix:///var/run/docker.sock").is_ok());
    }
}

#[test]
fn digest_path_is_checked_only_when_proxied() {
    #[cfg(unix)]
    {
        let proxied = DockerEndpoint::parse("unix:///run/cashpilot-docker/docker.sock").unwrap();
        assert_eq!(
            digest_path_for_endpoint(&proxied, None),
            Some(std::path::PathBuf::from(
                "/run/cashpilot-docker/policy.digest"
            ))
        );
        assert_eq!(
            digest_path_for_endpoint(&proxied, Some("")),
            Some(std::path::PathBuf::from(
                "/run/cashpilot-docker/policy.digest"
            ))
        );
        assert_eq!(
            digest_path_for_endpoint(&proxied, Some("/custom/policy.digest")),
            Some(std::path::PathBuf::from("/custom/policy.digest"))
        );

        let raw_sock = DockerEndpoint::parse("unix:///var/run/docker.sock").unwrap();
        assert_eq!(digest_path_for_endpoint(&raw_sock, None), None);
        assert_eq!(
            digest_path_for_endpoint(&raw_sock, Some("/custom/policy.digest")),
            None
        );

        let other_sock =
            DockerEndpoint::parse("unix:///run/cashpilot-docker-other/docker.sock").unwrap();
        assert_eq!(default_digest_path_for_endpoint(&other_sock), None);
    }
    let tcp = DockerEndpoint::parse("tcp://127.0.0.1:2375").unwrap();
    assert_eq!(default_digest_path_for_endpoint(&tcp), None);
    assert_eq!(
        digest_path_for_endpoint(&tcp, Some("/custom/policy.digest")),
        None
    );
}

#[tokio::test]
async fn stop_container_defaults_to_self_timeout_plus_t_and_migrator_can_request_900() {
    assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(60));
    assert_eq!(MIGRATOR_STOP_TIMEOUT, Duration::from_secs(900));

    let seen_t: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_t_clone = Arc::clone(&seen_t);

    let app = Router::new()
        .route(
            "/_ping",
            get(|| async {
                // Far past the 100 ms client timeout, so a late timer still sees no answer.
                tokio::time::sleep(Duration::from_secs(30)).await;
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
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    http::StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Default client: self.timeout (60 s) + t, or the docker-py 10 s default when t is absent.
    let default_client = DockerClient::from_host(&format!("http://{addr}")).unwrap();
    assert_eq!(
        default_client.stop_request_timeout(None),
        Duration::from_secs(70)
    );
    assert_eq!(
        default_client.stop_request_timeout(Some(10)),
        Duration::from_secs(70)
    );
    assert_eq!(
        default_client.stop_request_timeout(Some(300)),
        Duration::from_secs(360)
    );

    // Custom-timeout client: stop_request_timeout uses self.timeout + t.
    let client = default_client
        .clone()
        .with_timeout(Duration::from_millis(100));
    assert_eq!(
        client.stop_request_timeout(None),
        Duration::from_millis(10_100)
    );
    assert_eq!(
        client.stop_request_timeout(Some(1)),
        Duration::from_millis(1100)
    );

    // Migrator client explicitly requests 900 s floor.
    let migrator_client = default_client.with_stop_timeout(MIGRATOR_STOP_TIMEOUT);
    assert_eq!(
        migrator_client.stop_request_timeout(None),
        Duration::from_secs(900)
    );
    assert_eq!(
        migrator_client.stop_request_timeout(Some(10)),
        Duration::from_secs(900)
    );
    assert_eq!(
        migrator_client.stop_request_timeout(Some(1000)),
        Duration::from_secs(1060)
    );

    // Regular request hits the 100 ms custom timeout.
    assert!(matches!(client.ping().await, Err(DockerError::Timeout)));

    // Stop request with t=5 uses self.timeout + 5s (5.1s > 300ms) and succeeds.
    client.stop_container("storj", Some(5)).await.unwrap();
    // Stop request with default 60s timeout + the implicit 10s also succeeds.
    migrator_client.stop_container("storj", None).await.unwrap();

    assert_eq!(*seen_t.lock().unwrap(), vec![Some("t=5".to_owned()), None]);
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
    use axum::Json;
    use cashpilot_socket_policy::{digest as expected_policy_digest, write_digest_file};
    use cashpilot_worker_runtime::PolicyVerification;
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("docker.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_queries_clone = Arc::clone(&seen_queries);

    let app = Router::new().route("/_ping", get(|| async { "OK" })).route(
        "/containers/json",
        get(move |uri: Uri| {
            let queries = Arc::clone(&seen_queries_clone);
            async move {
                let q = uri.query().unwrap_or_default().to_owned();
                queries.lock().unwrap().push(q.clone());
                let filters_param = url::form_urlencoded::parse(q.as_bytes())
                    .find_map(|(k, v)| (k == "filters").then(|| v.into_owned()));
                let parsed: serde_json::Value =
                    serde_json::from_str(filters_param.as_deref().unwrap_or("")).unwrap();
                assert_eq!(parsed, json!({"label": ["cashpilot.managed=true"]}));
                Json(json!([
                    {"Id": "c1", "Labels": {"cashpilot.managed": "true", "cashpilot.deployed-by": "worker"}},
                    {"Id": "c2", "Labels": {"cashpilot.managed": "true", "cashpilot.deployed-by": "direct"}}
                ]))
            }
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

    // 0. Non-proxied (`None`) -> Skipped, silent (no warning).
    let summary = rt.startup_check(None).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert_eq!(summary.policy, PolicyVerification::Skipped);
    assert!(
        summary
            .policy
            .warning_message(&dir.path().join("unused.digest"))
            .is_none()
    );

    // 1. Missing digest file -> warns, does not refuse.
    let missing_path = dir.path().join("missing.digest");
    let summary = rt.startup_check(Some(&missing_path)).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert!(matches!(summary.policy, PolicyVerification::Missing { .. }));
    assert!(summary.policy.warning_message(&missing_path).is_some());

    // 2. Mismatched digest file -> warns, does not refuse.
    let mismatch_path = dir.path().join("mismatch.digest");
    write_digest_file(&mismatch_path, "0000000000000000").unwrap();
    let summary = rt.startup_check(Some(&mismatch_path)).await.unwrap();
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
    let summary = rt.startup_check(Some(&unreadable_path)).await.unwrap();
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
    let summary = rt.startup_check(Some(&matched_path)).await.unwrap();
    assert_eq!(summary.managed_containers, 2);
    assert_eq!(summary.policy, PolicyVerification::Matched { expected });
    assert!(summary.policy.warning_message(&matched_path).is_none());
}

#[test]
fn whitespace_tls_env_vars_are_refused_in_check_and_serve() {
    let dir = tempfile::tempdir().unwrap();
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    for (idx, (var, val)) in [("DOCKER_TLS_VERIFY", "   "), ("DOCKER_CERT_PATH", " \t ")]
        .into_iter()
        .enumerate()
    {
        let sub_data = dir.path().join(format!("ws-tls-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", "tcp://127.0.0.1:2375"),
            (var, val),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(
            report.exit_code(),
            1,
            "check must refuse whitespace-only {var}={val:?}: {:?}",
            report.findings
        );
        assert!(settings.is_none());
        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        assert!(
            WorkerRuntime::start(raw_settings, "tcp://127.0.0.1:2375").is_err(),
            "serve must refuse whitespace-only {var}={val:?}"
        );
    }
}

#[test]
fn port_zero_docker_host_is_refused_in_check_and_serve() {
    let dir = tempfile::tempdir().unwrap();
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    for (idx, host) in ["tcp://127.0.0.1:0", "http://127.0.0.1:0", "tcp://:0"]
        .into_iter()
        .enumerate()
    {
        let sub_data = dir.path().join(format!("port0-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(report.exit_code(), 1, "check must refuse {host}");
        assert!(settings.is_none());
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.message.contains("port is required")),
            "check refusal for {host} should say 'port is required': {:?}",
            report.findings
        );
        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        let err = match WorkerRuntime::start(raw_settings, host) {
            Ok(_) => panic!("serve unexpectedly accepted {host}"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(ref msg))
                    if msg.contains("port is required")
            ),
            "unexpected serve error for {host}: {err:?}"
        );
    }
}

#[test]
fn empty_host_with_port_defaults_to_loopback_like_docker_py() {
    let dir = tempfile::tempdir().unwrap();
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    for (idx, host) in ["tcp://:2375", "http://:2375"].into_iter().enumerate() {
        assert_eq!(
            DockerEndpoint::parse(host).unwrap(),
            DockerEndpoint::Tcp {
                host: "127.0.0.1".into(),
                port: 2375,
            }
        );
        let sub_data = dir.path().join(format!("empty-host-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_ne!(
            report.exit_code(),
            1,
            "check unexpectedly refused {host}: {:?}",
            report.findings
        );
        let settings = settings.unwrap_or_else(|| panic!("check returned None for {host}"));
        let rt = WorkerRuntime::start(settings, host)
            .unwrap_or_else(|e| panic!("serve unexpectedly refused {host}: {e}"));
        assert_eq!(
            rt.docker.endpoint(),
            &DockerEndpoint::Tcp {
                host: "127.0.0.1".into(),
                port: 2375,
            }
        );
    }
}

#[tokio::test]
async fn startup_check_and_create_refuse_invalid_json_wrong_shape_or_missing_id() {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { "{}" }))
        .route("/containers/create", post(|| async { "{}" }))
        .route("/networks/create", post(|| async { r#"{"Id": ""}"# }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);
    let settings = WorkerSettings::read(&env, "test-box")
        .into_result()
        .unwrap();
    let rt = WorkerRuntime::start(settings, &format!("http://{addr}")).unwrap();

    // 200 with `{}` on /containers/json must fail startup_check with DockerError::Protocol.
    let err = rt.startup_check(None).await.unwrap_err();
    assert!(
        matches!(err, WorkerRuntimeError::Docker(DockerError::Protocol(_))),
        "expected DockerError::Protocol on wrong shape /containers/json, got {err:?}"
    );

    // 200 with `{}` on /containers/create (missing Id) must fail with DockerError::Protocol.
    let create_err = rt
        .docker
        .create_container("demo", &serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(create_err, DockerError::Protocol(_)),
        "expected DockerError::Protocol on missing Id in create_container, got {create_err:?}"
    );

    // 200 with `{"Id": ""}` on /networks/create (empty Id) must fail with DockerError::Protocol.
    let net_err = rt
        .docker
        .create_network(&serde_json::json!({"Name": "net"}))
        .await
        .unwrap_err();
    assert!(
        matches!(net_err, DockerError::Protocol(_)),
        "expected DockerError::Protocol on empty Id in create_network, got {net_err:?}"
    );

    // Unparseable 200 body must also fail with DockerError::Protocol.
    let bad_app = Router::new().route("/containers/json", get(|| async { "not-json" }));
    let bad_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bad_addr = bad_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(bad_listener, bad_app).await;
    });
    let bad_client = DockerClient::from_host(&format!("http://{bad_addr}")).unwrap();
    let parse_err = bad_client.list_containers(true).await.unwrap_err();
    assert!(
        matches!(parse_err, DockerError::Protocol(_)),
        "expected DockerError::Protocol on invalid JSON body, got {parse_err:?}"
    );
}

#[tokio::test]
async fn list_and_inspect_container_require_nonempty_ids() {
    let list_app = Router::new().route("/containers/json", get(|| async { r#"[{}]"# }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, list_app).await;
    });
    let client = DockerClient::from_host(&format!("http://{addr}")).unwrap();
    let error = client.list_containers(true).await.unwrap_err();
    assert!(
        matches!(error, DockerError::Protocol(message) if message.contains("missing or empty Id"))
    );

    let inspect_app = Router::new().route("/containers/demo/json", get(|| async { r#"{}"# }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, inspect_app).await;
    });
    let client = DockerClient::from_host(&format!("http://{addr}")).unwrap();
    let error = client.inspect_container("demo").await.unwrap_err();
    assert!(
        matches!(error, DockerError::Protocol(message) if message.contains("missing or empty Id"))
    );
}

#[test]
fn tcp_and_http_refuse_path_query_fragment_and_bare_host_port() {
    let dir = tempfile::tempdir().unwrap();
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    for (idx, host) in [
        "tcp://127.0.0.1:2375/pre",
        "http://127.0.0.1:2375?q=1",
        "tcp://127.0.0.1:2375#frag",
        "127.0.0.1:2375",
    ]
    .into_iter()
    .enumerate()
    {
        let err = DockerEndpoint::parse(host).unwrap_err();
        assert!(
            matches!(err, DockerError::InvalidEndpoint(_)),
            "DockerEndpoint::parse should refuse {host}, got {err:?}"
        );
        let sub_data = dir.path().join(format!("extra-url-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(report.exit_code(), 1, "check must refuse {host}");
        assert!(settings.is_none());
        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        assert!(
            WorkerRuntime::start(raw_settings, host).is_err(),
            "serve must refuse {host}"
        );
    }

    // Trailing slash on tcp:// / http:// is accepted (docker-py strips it).
    let trailing_slash = "tcp://127.0.0.1:2375/";
    assert_eq!(
        DockerEndpoint::parse(trailing_slash).unwrap(),
        DockerEndpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 2375,
        }
    );
    let ok_data = dir.path().join("trailing-slash-ok");
    std::fs::create_dir_all(&ok_data).unwrap();
    let env = Env::from_pairs([
        ("CASHPILOT_DATA_DIR", ok_data.to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
        ("DOCKER_HOST", trailing_slash),
    ]);
    let (report, settings) = check::worker(&env, "test-box");
    assert_ne!(
        report.exit_code(),
        1,
        "check must accept {trailing_slash}: {:?}",
        report.findings
    );
    let settings = settings.expect("check must return settings for trailing-slash tcp://");
    let rt = WorkerRuntime::start(settings, trailing_slash)
        .expect("serve must accept trailing-slash tcp://");
    drop(rt);
}

#[test]
fn tls_env_vars_are_ignored_for_unix_and_refused_for_tcp_http() {
    let dir = tempfile::tempdir().unwrap();
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    #[cfg(unix)]
    {
        let sub_data = dir.path().join("unix-tls-ok");
        std::fs::create_dir_all(&sub_data).unwrap();
        let host = "unix:///var/run/docker.sock";
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
            ("DOCKER_TLS_VERIFY", "1"),
            ("DOCKER_CERT_PATH", "/certs"),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_ne!(
            report.exit_code(),
            1,
            "check must ignore TLS env vars for unix://: {:?}",
            report.findings
        );
        let settings = settings.expect("check must return settings for unix:// with TLS env");
        let rt = WorkerRuntime::start(settings, host)
            .expect("serve must ignore TLS env vars for unix://");
        drop(rt);
    }

    for (idx, host) in ["tcp://127.0.0.1:2375", "http://127.0.0.1:2375"]
        .into_iter()
        .enumerate()
    {
        let sub_data = dir.path().join(format!("tcp-tls-refused-{idx}"));
        std::fs::create_dir_all(&sub_data).unwrap();
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", sub_data.to_str().unwrap()),
            ("CASHPILOT_FLEET_DIR", fleet_dir.to_str().unwrap()),
            ("DOCKER_HOST", host),
            ("DOCKER_TLS_VERIFY", "1"),
        ]);
        let (report, settings) = check::worker(&env, "test-box");
        assert_eq!(report.exit_code(), 1, "check must refuse TLS on {host}");
        assert!(settings.is_none());
        let raw_settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();
        assert!(
            WorkerRuntime::start(raw_settings, host).is_err(),
            "serve must refuse TLS on {host}"
        );
    }
}

#[tokio::test]
async fn path_segments_are_percent_encoded_like_docker_py() {
    let seen_uris: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_uris);

    let app = Router::new().fallback(move |uri: Uri| {
        let seen = Arc::clone(&seen_clone);
        async move {
            seen.lock().unwrap().push(uri.to_string());
            // Container inspect refuses a reply without a non-empty Id, as docker-py callers do.
            axum::Json(serde_json::json!({"ok": true, "Id": "abc123"}))
        }
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = DockerClient::from_host(&format!("http://{addr}")).unwrap();
    let special = "my name?a=1#b%20c/sub:tag";
    let _ = client.inspect_container(special).await.unwrap();
    let _ = client.inspect_volume(special).await.unwrap();
    let _ = client.inspect_network(special).await.unwrap();

    let expected_seg = "my%20name%3Fa%3D1%23b%2520c/sub:tag";
    let uris = seen_uris.lock().unwrap().clone();
    assert_eq!(
        uris,
        vec![
            format!("/containers/{expected_seg}/json"),
            format!("/volumes/{expected_seg}"),
            format!("/networks/{expected_seg}"),
        ]
    );
}

/// A last frame cut short keeps the frames before it and the bytes it has, never the 8-byte
/// headers as text (docker-py reads frame by frame).
#[test]
fn demux_keeps_good_frames_when_the_last_is_cut_short() {
    let mut raw = Vec::new();
    for (stream, payload) in [(1u8, &b"first\n"[..]), (2u8, &b"second\n"[..])] {
        raw.push(stream);
        raw.extend_from_slice(&[0, 0, 0]);
        raw.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        raw.extend_from_slice(payload);
    }
    raw.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 20]);
    raw.extend_from_slice(b"thi");
    assert_eq!(
        cashpilot_worker_runtime::demux_docker_stream(&raw),
        "first\nsecond\nthi"
    );
    // A TTY stream has no frames and passes through as it is.
    assert_eq!(
        cashpilot_worker_runtime::demux_docker_stream(b"plain tty output\n"),
        "plain tty output\n"
    );
}

#[tokio::test]
async fn stop_container_was_running_distinguishes_204_from_304() {
    let app = Router::new()
        .route(
            "/containers/running/stop",
            post(|| async { axum::http::StatusCode::NO_CONTENT }),
        )
        .route(
            "/containers/stopped/stop",
            post(|| async { axum::http::StatusCode::NOT_MODIFIED }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = DockerClient::from_host(&format!("http://{addr}")).unwrap();
    assert!(
        client
            .stop_container_was_running("running", Some(5))
            .await
            .unwrap()
    );
    assert!(
        !client
            .stop_container_was_running("stopped", Some(5))
            .await
            .unwrap()
    );
}
