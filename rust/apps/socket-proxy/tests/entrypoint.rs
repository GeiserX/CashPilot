use cashpilot_socket_policy::{CUSTOM_POLICY_MARKER, Profile, digest, policy, write_digest_file};
use cashpilot_socket_proxy::{
    BIND_MOUNTS_UNSET, COMPOSE_DIR_UNSET, CliMode, LaunchConfig, SOCKGUARD_BIND_MOUNTS_ENV,
    UNRAID_POST_ARGS_HINT, build_allowed_bind_mounts, extract_container_id_from_proc,
    parse_cli_mode, prepare, prepare_with_args, refuse_with_custom_policy_using,
    reject_sockguard_env, validate_bind_mount,
};
#[cfg(unix)]
use {
    cashpilot_socket_policy::read_digest_file,
    cashpilot_socket_proxy::{WorkingDirDetection, detect_compose_working_dir},
    std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        path::PathBuf,
        thread,
    },
};

const FAKE_CID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn write_valid_policy_files(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let policy_path = dir.join("sockguard.yaml");
    let baked_digest_path = dir.join("policy.digest");
    let text = policy(Profile::Default).unwrap();
    let d = digest().unwrap();
    std::fs::write(&policy_path, &text).unwrap();
    std::fs::write(&baked_digest_path, format!("{d}\n")).unwrap();
    (policy_path, baked_digest_path, d)
}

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

#[test]
fn finding_2a_and_3_refuse_sockguard_env_vars_and_record_custom_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, d) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    // Seed a stale baked digest to prove failure overwrites it with "custom policy".
    cashpilot_socket_policy::write_digest_file(&runtime_digest, &d).unwrap();

    // 2a: arbitrary SOCKGUARD_* policy weakening variable is refused and records "custom policy".
    let cfg_priv = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: std::path::PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![(
            "SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED".to_owned(),
            "true".to_owned(),
        )],
    };
    let err_priv = prepare(&cfg_priv).unwrap_err();
    assert!(err_priv.contains("SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED"));
    assert!(err_priv.contains("CASHPILOT_PROXY_BIND_MOUNTS"));
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );

    // 3: leftover Unraid SOCKGUARD_*_ALLOWED_BIND_MOUNTS is refused specifically naming CASHPILOT_PROXY_BIND_MOUNTS.
    cashpilot_socket_policy::write_digest_file(&runtime_digest, &d).unwrap();
    let cfg_bind = LaunchConfig {
        env_vars: vec![(
            SOCKGUARD_BIND_MOUNTS_ENV.to_owned(),
            "/mnt/user/storj".to_owned(),
        )],
        ..cfg_priv
    };
    let err_bind = prepare(&cfg_bind).unwrap_err();
    assert!(err_bind.contains(SOCKGUARD_BIND_MOUNTS_ENV));
    assert!(err_bind.contains("CASHPILOT_PROXY_BIND_MOUNTS"));
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );

    // Clean CASHPILOT_* env passes.
    assert!(reject_sockguard_env(&[("CASHPILOT_PROXY_BIND_MOUNTS".to_owned(), "/srv/a".to_owned())]).is_ok());
}

#[test]
fn finding_2b_refuses_extra_cli_args_and_records_custom_policy() {
    assert_eq!(parse_cli_mode(&[]).unwrap(), CliMode::Serve);
    assert_eq!(
        parse_cli_mode(&["verify".to_owned()]).unwrap(),
        CliMode::Verify
    );

    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, d) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");
    cashpilot_socket_policy::write_digest_file(&runtime_digest, &d).unwrap();

    let cfg = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: std::path::PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![],
    };
    let err = prepare_with_args(
        &cfg,
        &[
            "serve".to_owned(),
            "--config".to_owned(),
            "/config/sockguard.yaml".to_owned(),
        ],
    )
    .unwrap_err();
    assert_eq!(err, UNRAID_POST_ARGS_HINT);
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );

    let err_other = prepare_with_args(&cfg, &["--debug".to_owned()]).unwrap_err();
    assert!(err_other.contains("--debug") && err_other.contains("remove"));
}

#[test]
fn d2_allows_upstream_socket_log_level_and_equal_bind_mounts_refuses_unequal() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    // Two allowed SOCKGUARD_* vars start normally and write baked digest.
    let cfg_allowed = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: std::path::PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![
            (
                "SOCKGUARD_UPSTREAM_SOCKET".to_owned(),
                "/run/docker.sock".to_owned(),
            ),
            ("SOCKGUARD_LOG_LEVEL".to_owned(), "info".to_owned()),
            ("CASHPILOT_COMPOSE_DIR".to_owned(), "/srv/cashpilot".to_owned()),
            ("CASHPILOT_PROXY_BIND_MOUNTS".to_owned(), "/mnt/storj".to_owned()),
        ],
    };
    let launch = prepare(&cfg_allowed).expect("allowed SOCKGUARD_* vars should start");
    assert_eq!(launch.policy_digest, want_digest);
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        want_digest
    );

    // Equal SOCKGUARD_*_ALLOWED_BIND_MOUNTS starts normally.
    let mut env_equal = cfg_allowed.env_vars.clone();
    env_equal.push((
        SOCKGUARD_BIND_MOUNTS_ENV.to_owned(),
        "/srv/cashpilot,/mnt/storj".to_owned(),
    ));
    let cfg_equal = LaunchConfig {
        env_vars: env_equal,
        ..cfg_allowed.clone()
    };
    let launch_eq = prepare(&cfg_equal).expect("equal ALLOWED_BIND_MOUNTS should start");
    assert_eq!(launch_eq.policy_digest, want_digest);

    // Unequal SOCKGUARD_*_ALLOWED_BIND_MOUNTS refuses and writes "custom policy".
    let mut env_unequal = cfg_allowed.env_vars;
    env_unequal.push((
        SOCKGUARD_BIND_MOUNTS_ENV.to_owned(),
        "/mnt/other".to_owned(),
    ));
    let cfg_unequal = LaunchConfig {
        env_vars: env_unequal,
        ..cfg_allowed
    };
    let err = prepare(&cfg_unequal).unwrap_err();
    assert!(err.contains(SOCKGUARD_BIND_MOUNTS_ENV));
    assert!(err.contains("CASHPILOT_PROXY_BIND_MOUNTS"));
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );
}

#[test]
fn finding_2c_refuses_modified_or_mounted_over_policy_file_and_records_custom_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, d) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");
    cashpilot_socket_policy::write_digest_file(&runtime_digest, &d).unwrap();

    // Tamper with sockguard.yaml (simulating a bind mount over /etc/sockguard/sockguard.yaml).
    let tampered = std::fs::read_to_string(&policy_path)
        .unwrap()
        .replace("allow_privileged: false", "allow_privileged: true");
    std::fs::write(&policy_path, tampered).unwrap();

    let cfg = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: std::path::PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![],
    };
    let err = prepare(&cfg).unwrap_err();
    assert!(err.contains("not byte-equal to the baked policy"), "unexpected err: {err}");
    assert!(
        err.contains(
            "remove any mount or compose `configs:` entry over /etc/sockguard/sockguard.yaml; see UPGRADING.md (4.0)"
        ),
        "missing fix hint in policy mismatch error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );
}

#[test]
fn item_3_invalid_bind_mounts_clears_stale_digest_and_remove_precedes_write() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    // Case A: invalid CASHPILOT_PROXY_BIND_MOUNTS routes through refuse_with_custom_policy
    // (clears stale baked digest, writes "custom policy", and names the variable).
    write_digest_file(&runtime_digest, &want_digest).unwrap();
    let cfg = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: std::path::PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![(
            "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
            "relative/path".to_owned(),
        )],
    };
    let err = prepare(&cfg).unwrap_err();
    assert!(
        err.contains("CASHPILOT_PROXY_BIND_MOUNTS"),
        "expected variable name in error, got: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );

    // Case B: remove_file happens BEFORE writing "custom policy", so even when
    // the marker write fails (e.g. ENOSPC), the stale baked digest is gone.
    write_digest_file(&runtime_digest, &want_digest).unwrap();
    assert!(runtime_digest.exists());
    let err_io = refuse_with_custom_policy_using(
        &runtime_digest,
        "refused".to_owned(),
        |_| Err(std::io::Error::other("injected disk full")),
    );
    assert!(
        !runtime_digest.exists(),
        "stale baked digest survived failed custom-policy write!"
    );
    assert!(
        err_io.contains("injected disk full"),
        "expected injected write error to be surfaced, got: {err_io}"
    );
}

#[test]
fn finding_4_extracts_container_id_from_proc_and_ignores_hostname() {
    let mountinfo = format!(
        "123 99 8:1 /var/lib/docker/containers/{FAKE_CID}/resolv.conf /etc/resolv.conf rw - ext4 /dev/sda1 rw\n"
    );
    assert_eq!(
        extract_container_id_from_proc(Some(&mountinfo), None).as_deref(),
        Some(FAKE_CID)
    );

    let cgroup = format!("0::/system.slice/docker-{FAKE_CID}.scope\n");
    assert_eq!(
        extract_container_id_from_proc(None, Some(&cgroup)).as_deref(),
        Some(FAKE_CID)
    );
    assert_eq!(extract_container_id_from_proc(Some("no hex here"), Some("0::/")), None);
}

#[cfg(unix)]
#[test]
fn prepare_detects_compose_working_dir_from_proc_cid_ignoring_colliding_hostname() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let mountinfo_path = dir.path().join("mountinfo");
    std::fs::write(
        &mountinfo_path,
        format!("10 1 8:1 /var/lib/docker/containers/{FAKE_CID}/hostname /etc/hostname rw - ext4 /dev/sda1 rw\n"),
    )
    .unwrap();

    let sock_path = dir.path().join("docker.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        // Must query FAKE_CID from mountinfo, NEVER the colliding HOSTNAME "other-container"!
        assert!(
            req.starts_with(&format!("GET /containers/{FAKE_CID}/json HTTP/1.0\r\n")),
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

    let runtime_digest = dir.path().join("run").join("policy.digest");
    let cfg = LaunchConfig {
        docker_sock: sock_path,
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        mountinfo_path,
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![
            ("HOSTNAME".to_owned(), "other-container".to_owned()),
            ("CASHPILOT_PROXY_BIND_MOUNTS".to_owned(), "/mnt/storj".to_owned()),
        ],
    };

    let launch = prepare(&cfg).expect("prepare should succeed");
    server.join().unwrap();

    assert_eq!(launch.allowed_bind_mounts, "/srv/cashpilot,/mnt/storj");
    assert_eq!(launch.policy_digest, want_digest);
    assert_eq!(
        read_digest_file(&runtime_digest).unwrap().as_deref(),
        Some(want_digest.as_str())
    );
    assert!(
        launch.log_lines.iter().any(|l| l.contains("detected compose working_dir=/srv/cashpilot")),
        "missing detection log: {:?}",
        launch.log_lines
    );
}

#[cfg(unix)]
#[test]
fn finding_4_non_200_docker_inspect_logs_reason_and_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, _want_digest) = write_valid_policy_files(dir.path());
    let cgroup_path = dir.path().join("cgroup");
    std::fs::write(&cgroup_path, format!("0::/docker/{FAKE_CID}\n")).unwrap();

    let sock_path = dir.path().join("docker.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let _ = stream.read(&mut buf);
        let body = r#"{"message":"No such container"}"#;
        let resp = format!(
            "HTTP/1.0 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let cfg = LaunchConfig {
        docker_sock: sock_path,
        baked_digest_path,
        runtime_digest_path: dir.path().join("run/policy.digest"),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path,
        env_vars: vec![],
    };

    let launch = prepare(&cfg).expect("fallback to deny placeholder should succeed");
    server.join().unwrap();

    assert_eq!(
        launch.allowed_bind_mounts,
        format!("{COMPOSE_DIR_UNSET},{BIND_MOUNTS_UNSET}")
    );
    assert!(
        launch.log_lines.iter().any(|l| l.contains("HTTP 404") && l.contains("deny placeholder")),
        "expected HTTP 404 fallback reason in logs, got: {:?}",
        launch.log_lines
    );
}

#[cfg(unix)]
#[test]
fn detect_compose_working_dir_reports_connect_error_when_socket_missing() {
    let dir = tempfile::tempdir().unwrap();
    let res = detect_compose_working_dir(&dir.path().join("missing.sock"), FAKE_CID);
    match res {
        WorkingDirDetection::Fallback { reason } => {
            assert!(reason.contains("could not connect"), "unexpected reason: {reason}");
        }
        other => panic!("expected Fallback, got {other:?}"),
    }
}

#[test]
fn item_2_mountinfo_matches_only_containers_segment_not_overlay2_layer_id() {
    let layer_id = "1111111111111111111111111111111111111111111111111111111111111111";
    let work_id = "2222222222222222222222222222222222222222222222222222222222222222";
    let overlay2_then_container = format!(
        "980 960 0:55 / / rw,relatime master:1 - overlay overlay rw,lowerdir=/var/lib/docker/overlay2/l/ABC,upperdir=/var/lib/docker/overlay2/{layer_id}/diff,workdir=/var/lib/docker/overlay2/{work_id}/work\n\
         981 980 259:2 /docker/containers/{FAKE_CID}/hostname /etc/hostname rw,relatime - ext4 /dev/nvme0n1p2 rw\n"
    );
    assert_eq!(
        extract_container_id_from_proc(Some(&overlay2_then_container), None).as_deref(),
        Some(FAKE_CID),
        "must skip overlay2 layer IDs and extract /containers/<64hex>/"
    );

    let overlay2_only = format!(
        "980 960 0:55 / / rw,relatime - overlay overlay rw,upperdir=/var/lib/docker/overlay2/{layer_id}/diff\n"
    );
    assert_eq!(
        extract_container_id_from_proc(Some(&overlay2_only), None),
        None,
        "overlay2 layer id alone must not be returned as container id"
    );
}

#[test]
fn item_5_refusal_removes_stale_digest_and_surfaces_marker_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());

    // Case A: stale baked digest is replaced with "custom policy" on refusal.
    let runtime_digest = dir.path().join("run/policy.digest");
    write_digest_file(&runtime_digest, &want_digest).unwrap();
    let cfg = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![(
            "SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED".to_owned(),
            "true".to_owned(),
        )],
    };
    let err = prepare(&cfg).unwrap_err();
    assert!(err.contains("SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED"));
    assert_eq!(
        read_digest_file(&runtime_digest).unwrap().as_deref(),
        Some(CUSTOM_POLICY_MARKER)
    );

    // Case B: when writing "custom policy" fails (path is a non-empty directory),
    // the failure is surfaced in the refusal error rather than silently ignored.
    let blocked_path = dir.path().join("blocked-digest");
    std::fs::create_dir_all(blocked_path.join("nested")).unwrap();
    let cfg_blocked = LaunchConfig {
        docker_sock: dir.path().join("missing.sock"),
        baked_digest_path,
        runtime_digest_path: blocked_path,
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        mountinfo_path: dir.path().join("missing-mountinfo"),
        cgroup_path: dir.path().join("missing-cgroup"),
        env_vars: vec![(
            "SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED".to_owned(),
            "true".to_owned(),
        )],
    };
    let err_blocked = prepare(&cfg_blocked).unwrap_err();
    assert!(
        err_blocked.contains("failed to record \"custom policy\""),
        "marker write failure must be surfaced, got: {err_blocked}"
    );
}
