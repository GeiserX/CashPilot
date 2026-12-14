use cashpilot_socket_proxy::{
    BIND_MOUNTS_UNSET, COMPOSE_DIR_UNSET, build_allowed_bind_mounts, detect_compose_working_dir,
    validate_bind_mount,
};
#[cfg(unix)]
use {
    cashpilot_socket_policy::{digest, read_digest_file},
    cashpilot_socket_proxy::{LaunchConfig, prepare},
    std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        path::PathBuf,
        thread,
    },
};

#[test]
fn bind_mount_validation_rejects_relative_trailing_slash_double_slash_and_dotdot() {
    assert!(validate_bind_mount("/srv/storj").is_ok());
    assert!(validate_bind_mount("/opt/cashpilot").is_ok());

    for bad in [
        "",
        "relative/path",
        "/",
        "/srv/storj/",
        "/srv//storj",
        "/srv/./storj",
        "/srv/../etc",
        "/srv/storj\n",
    ] {
        assert!(
            validate_bind_mount(bad).is_err(),
            "expected {bad:?} to be rejected"
        );
    }
}

#[test]
fn build_allowed_bind_mounts_uses_placeholders_when_unset_and_combines_when_set() {
    assert_eq!(
        build_allowed_bind_mounts(None, None).unwrap(),
        format!("{COMPOSE_DIR_UNSET},{BIND_MOUNTS_UNSET}")
    );
    assert_eq!(
        build_allowed_bind_mounts(Some("/opt/cashpilot"), None).unwrap(),
        format!("/opt/cashpilot,{BIND_MOUNTS_UNSET}")
    );
    assert_eq!(
        build_allowed_bind_mounts(None, Some("/mnt/storj,/mnt/identity")).unwrap(),
        format!("{COMPOSE_DIR_UNSET},/mnt/storj,/mnt/identity")
    );
    assert_eq!(
        build_allowed_bind_mounts(Some("/opt/cashpilot"), Some("/mnt/storj, /opt/cashpilot"))
            .unwrap(),
        "/opt/cashpilot,/mnt/storj"
    );
    assert!(build_allowed_bind_mounts(Some("/opt/cashpilot/"), None).is_err());
    assert!(build_allowed_bind_mounts(None, Some("/mnt/../etc")).is_err());
}

#[cfg(unix)]
#[test]
fn prepare_detects_compose_working_dir_from_docker_socket_and_writes_policy_digest() {
    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("docker.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(
            req.starts_with("GET /containers/abc123def456/json HTTP/1.0\r\n"),
            "unexpected Docker API request: {req:?}"
        );
        let body = r#"{"Config":{"Labels":{"com.docker.compose.project.working_dir":"/srv/cashpilot"}}}"#;
        let resp = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let baked_digest = dir.path().join("baked.digest");
    let want_digest = digest().unwrap();
    std::fs::write(&baked_digest, format!("{want_digest}\n")).unwrap();
    let runtime_digest = dir.path().join("run").join("policy.digest");

    let cfg = LaunchConfig {
        docker_sock: sock_path.clone(),
        baked_digest_path: baked_digest,
        runtime_digest_path: runtime_digest.clone(),
        policy_path: PathBuf::from("/etc/sockguard/sockguard.yaml"),
        sockguard_bin: PathBuf::from("/sockguard"),
        container_id: Some("abc123def456".to_owned()),
        compose_dir_env: None,
        proxy_bind_mounts_env: Some("/mnt/storj".to_owned()),
    };

    let launch = prepare(&cfg).expect("prepare should succeed");
    server.join().unwrap();

    assert_eq!(launch.allowed_bind_mounts, "/srv/cashpilot,/mnt/storj");
    assert_eq!(launch.policy_digest, want_digest);
    assert_eq!(
        read_digest_file(&runtime_digest).unwrap().as_deref(),
        Some(want_digest.as_str())
    );
    assert_eq!(
        launch.args,
        vec!["serve", "--config", "/etc/sockguard/sockguard.yaml"]
    );
}

#[test]
fn detect_compose_working_dir_returns_none_when_socket_missing() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        detect_compose_working_dir(&dir.path().join("missing.sock"), "abc123def456"),
        None
    );
}
