use cashpilot_socket_policy::{
    CUSTOM_POLICY_MARKER, Profile, digest, policy, read_digest_file, write_digest_file,
};
use cashpilot_socket_proxy::{
    BIND_MOUNTS_UNSET, COMPOSE_DIR_UNSET, CliMode, LaunchConfig, SOCKGUARD_BIND_MOUNTS_ENV,
    UNRAID_POST_ARGS_HINT, build_allowed_bind_mounts, parse_cli_mode, prepare, prepare_with_args,
    refuse_with_custom_policy_using, reject_sockguard_env, remove_digest_marker,
    validate_and_publish, validate_bind_mount,
};
use std::path::PathBuf;

enum Validation {
    Accept,
    InvalidLogLevel,
}

fn write_stub_sockguard(dir: &std::path::Path, validation: Validation) -> PathBuf {
    // Command launches batch files via cmd.exe on Windows. Keep both variants
    // checking the same validate invocation and emitting the same diagnostic.
    let path = if cfg!(windows) {
        let path = dir.join("sockguard.cmd");
        let result = match validation {
            Validation::Accept => "exit /b 0",
            Validation::InvalidLogLevel => "echo invalid log level 1>&2\r\nexit /b 2",
        };
        std::fs::write(
            &path,
            format!("@echo off\r\nif not \"%~1\"==\"validate\" exit /b 3\r\nif not \"%~2\"==\"--strict\" exit /b 3\r\nif not \"%~3\"==\"--config\" exit /b 3\r\nif not exist \"%~4\" exit /b 3\r\n{result}\r\n"),
        ).unwrap();
        path
    } else {
        let path = dir.join("sockguard");
        let result = match validation {
            Validation::Accept => "exit 0",
            Validation::InvalidLogLevel => "echo 'invalid log level' >&2; exit 2",
        };
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1 $2 $3\" = 'validate --strict --config' ] && [ -f \"$4\" ] || exit 3\n{result}\n"),
        ).unwrap();
        path
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

fn write_valid_policy_files(dir: &std::path::Path) -> (PathBuf, PathBuf, String) {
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
        "/data,/data/sub",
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

/// The whole message: the inner path contains the outer one, so a part of it proves nothing.
fn nested(outer: &str, inner: &str) -> String {
    format!("nested bind mount paths \"{outer}\" and \"{inner}\" are not allowed; keep only one")
}

#[test]
fn build_allowed_bind_mounts_refuses_nested_paths_and_allows_disjoint_or_duplicate() {
    // Nested paths inside CASHPILOT_PROXY_BIND_MOUNTS (both orders).
    for raw in ["/data,/data/sub", "/data/sub,/data"] {
        let err = build_allowed_bind_mounts(None, Some(raw))
            .expect_err("expected nested paths to be refused");
        assert_eq!(err, nested("/data", "/data/sub"), "{raw:?}");
    }

    // Nested paths across CASHPILOT_COMPOSE_DIR and CASHPILOT_PROXY_BIND_MOUNTS (both orders).
    for (compose, extra, outer, inner) in [
        (
            "/opt/cashpilot",
            "/opt/cashpilot/data",
            "/opt/cashpilot",
            "/opt/cashpilot/data",
        ),
        (
            "/opt/cashpilot/stack",
            "/opt/cashpilot",
            "/opt/cashpilot",
            "/opt/cashpilot/stack",
        ),
    ] {
        let err = build_allowed_bind_mounts(Some(compose), Some(extra))
            .expect_err("expected nested compose/extra paths to be refused");
        assert_eq!(err, nested(outer, inner));
    }

    // Trailing slash and `.` / `..` segments are refused before serving.
    assert!(build_allowed_bind_mounts(None, Some("/data/,/data/sub")).is_err());
    assert!(build_allowed_bind_mounts(None, Some("/data,/data/./sub")).is_err());
    assert!(build_allowed_bind_mounts(None, Some("/data,/data/a/../sub")).is_err());

    // The same path listed twice is deduplicated and allowed.
    assert_eq!(
        build_allowed_bind_mounts(None, Some("/data,/data")).unwrap(),
        format!("{COMPOSE_DIR_UNSET},/data")
    );
    assert_eq!(
        build_allowed_bind_mounts(Some("/data"), Some("/data")).unwrap(),
        "/data"
    );

    // Names that only share a string prefix are not nested and must be allowed.
    assert_eq!(
        build_allowed_bind_mounts(None, Some("/data,/data2")).unwrap(),
        format!("{COMPOSE_DIR_UNSET},/data,/data2")
    );
    assert_eq!(
        build_allowed_bind_mounts(Some("/data"), Some("/data2")).unwrap(),
        "/data,/data2"
    );
}

#[test]
fn prepare_refuses_nested_bind_mounts_at_start_and_clears_stale_digest() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    write_digest_file(&runtime_digest, &want_digest).unwrap();
    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        env_vars: vec![
            (
                "CASHPILOT_COMPOSE_DIR".to_owned(),
                "/opt/cashpilot".to_owned(),
            ),
            (
                "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
                "/opt/cashpilot/data".to_owned(),
            ),
        ],
    };
    let err = prepare(&cfg).expect_err("prepare must refuse nested bind mounts");
    assert_eq!(
        err,
        format!(
            "invalid CASHPILOT_PROXY_BIND_MOUNTS / CASHPILOT_COMPOSE_DIR: {}",
            nested("/opt/cashpilot", "/opt/cashpilot/data")
        )
    );
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        CUSTOM_POLICY_MARKER
    );
}

/// A settings file outside the Compose folder: list its full path (`/opt/stack/.env`), not its
/// folder. The folder here contains the Compose folder, so the two cannot be listed together.
#[test]
fn a_settings_file_outside_the_compose_folder_is_listed_by_its_full_path() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, _) = write_valid_policy_files(dir.path());
    let start = |binds: &str| {
        prepare(&LaunchConfig {
            baked_digest_path: baked_digest_path.clone(),
            runtime_digest_path: dir.path().join("run/policy.digest"),
            policy_path: policy_path.clone(),
            sockguard_bin: PathBuf::from("/sockguard"),
            env_vars: vec![
                (
                    "CASHPILOT_COMPOSE_DIR".to_owned(),
                    "/opt/stack/cashpilot".to_owned(),
                ),
                ("CASHPILOT_PROXY_BIND_MOUNTS".to_owned(), binds.to_owned()),
            ],
        })
    };

    let launch = start("/opt/stack/.env").expect("the proxy must start");
    assert_eq!(
        launch.allowed_bind_mounts,
        "/opt/stack/cashpilot,/opt/stack/.env"
    );

    let err = start("/opt/stack").expect_err("the folder contains the Compose folder");
    assert!(
        err.ends_with(&nested("/opt/stack", "/opt/stack/cashpilot")),
        "{err}"
    );
}

/// `CASHPILOT_COMPOSE_DIR` is one folder. A value with a comma would become several entries in
/// sockguard's list, so it is left out. The proxy still starts and says what to change.
#[test]
fn a_compose_folder_with_a_comma_is_left_out_and_the_proxy_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, _) = write_valid_policy_files(dir.path());
    for value in ["/data,/data/sub", "/data,/other"] {
        assert!(build_allowed_bind_mounts(Some(value), None).is_err());
        for (binds, list) in [
            (None, BIND_MOUNTS_UNSET),
            (Some("/mnt/storj"), "/mnt/storj"),
        ] {
            // A 3.x Compose file also joins both values itself.
            for joined in [None, Some(format!("{value},{list}"))] {
                let vars = [
                    ("CASHPILOT_COMPOSE_DIR", Some(value.to_owned())),
                    ("CASHPILOT_PROXY_BIND_MOUNTS", binds.map(str::to_owned)),
                    (SOCKGUARD_BIND_MOUNTS_ENV, joined),
                ];
                let launch = prepare(&LaunchConfig {
                    baked_digest_path: baked_digest_path.clone(),
                    runtime_digest_path: dir.path().join("run/policy.digest"),
                    policy_path: policy_path.clone(),
                    sockguard_bin: PathBuf::from("/sockguard"),
                    env_vars: vars
                        .into_iter()
                        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
                        .collect(),
                })
                .expect("the proxy must start");
                assert_eq!(
                    launch.allowed_bind_mounts,
                    format!("{COMPOSE_DIR_UNSET},{list}")
                );
                assert_eq!(
                    launch.log_lines,
                    [format!(
                        "cashpilot-socket-proxy: CASHPILOT_COMPOSE_DIR={value} is not used, \
                         because it has a comma and takes one folder. Set it to the folder of your \
                         Compose file, and list other folders in CASHPILOT_PROXY_BIND_MOUNTS"
                    )]
                );
            }
        }
    }
}

#[test]
fn finding_2a_and_3_refuse_sockguard_env_vars_and_record_custom_policy() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, d) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    write_digest_file(&runtime_digest, &d).unwrap();

    let cfg_priv = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: PathBuf::from("/sockguard"),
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

    write_digest_file(&runtime_digest, &d).unwrap();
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

    assert!(
        reject_sockguard_env(&[(
            "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
            "/srv/a".to_owned()
        )])
        .is_ok()
    );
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
    write_digest_file(&runtime_digest, &d).unwrap();

    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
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

    let stub = write_stub_sockguard(dir.path(), Validation::Accept);
    let cfg_allowed = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: stub,
        env_vars: vec![
            (
                "SOCKGUARD_UPSTREAM_SOCKET".to_owned(),
                "/run/docker.sock".to_owned(),
            ),
            ("SOCKGUARD_LOG_LEVEL".to_owned(), "info".to_owned()),
            (
                "CASHPILOT_COMPOSE_DIR".to_owned(),
                "/srv/cashpilot".to_owned(),
            ),
            (
                "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
                "/mnt/storj".to_owned(),
            ),
        ],
    };
    let launch = prepare(&cfg_allowed).expect("allowed SOCKGUARD_* vars should start");
    assert_eq!(launch.policy_digest, want_digest);
    // P1-6: digest is not written until validate_and_publish succeeds.
    assert!(!runtime_digest.exists());
    validate_and_publish(&launch, &cfg_allowed.env_vars)
        .expect("validate_and_publish should succeed");
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        want_digest
    );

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
    write_digest_file(&runtime_digest, &d).unwrap();

    let tampered = std::fs::read_to_string(&policy_path)
        .unwrap()
        .replace("allow_privileged: false", "allow_privileged: true");
    std::fs::write(&policy_path, tampered).unwrap();

    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        env_vars: vec![],
    };
    let err = prepare(&cfg).unwrap_err();
    assert!(
        err.contains("not byte-equal to the baked policy"),
        "unexpected err: {err}"
    );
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

    write_digest_file(&runtime_digest, &want_digest).unwrap();
    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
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

    write_digest_file(&runtime_digest, &want_digest).unwrap();
    assert!(runtime_digest.exists());
    let err_io = refuse_with_custom_policy_using(&runtime_digest, "refused".to_owned(), |_| {
        Err(std::io::Error::other("injected disk full"))
    });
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
fn f5_unset_compose_dir_always_uses_deny_placeholder_and_explicit_dir_is_honored() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    let stub = write_stub_sockguard(dir.path(), Validation::Accept);
    // F5: when CASHPILOT_COMPOSE_DIR is unset/empty (e.g. Umbrel), never
    // auto-detect compose working_dir; always use COMPOSE_DIR_UNSET.
    let cfg_unset = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: stub,
        env_vars: vec![
            ("CASHPILOT_COMPOSE_DIR".to_owned(), "".to_owned()),
            ("CASHPILOT_PROXY_BIND_MOUNTS".to_owned(), "".to_owned()),
        ],
    };
    let launch_unset = prepare(&cfg_unset).expect("prepare should succeed");
    assert_eq!(
        launch_unset.allowed_bind_mounts,
        format!("{COMPOSE_DIR_UNSET},{BIND_MOUNTS_UNSET}")
    );
    assert_eq!(launch_unset.policy_digest, want_digest);
    validate_and_publish(&launch_unset, &cfg_unset.env_vars)
        .expect("validate_and_publish should succeed");
    assert_eq!(
        read_digest_file(&runtime_digest).unwrap().as_deref(),
        Some(want_digest.as_str())
    );

    // Explicit CASHPILOT_COMPOSE_DIR + CASHPILOT_PROXY_BIND_MOUNTS is honored.
    let cfg_explicit = LaunchConfig {
        env_vars: vec![
            (
                "CASHPILOT_COMPOSE_DIR".to_owned(),
                "/srv/cashpilot".to_owned(),
            ),
            (
                "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
                "/mnt/storj".to_owned(),
            ),
        ],
        ..cfg_unset
    };
    let launch_explicit = prepare(&cfg_explicit).expect("prepare should succeed");
    assert_eq!(
        launch_explicit.allowed_bind_mounts,
        "/srv/cashpilot,/mnt/storj"
    );
}

#[test]
fn item_5_refusal_removes_stale_digest_and_surfaces_marker_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());

    let runtime_digest = dir.path().join("run/policy.digest");
    write_digest_file(&runtime_digest, &want_digest).unwrap();
    let cfg = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: PathBuf::from("/sockguard"),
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

    let blocked_path = dir.path().join("blocked-digest");
    std::fs::create_dir_all(blocked_path.join("nested")).unwrap();
    let cfg_blocked = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: blocked_path,
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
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

#[test]
fn p1_5_accepts_saved_unraid_3x_lone_bind_placeholder_as_unset() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");
    let stub = write_stub_sockguard(dir.path(), Validation::Accept);

    // Replay the saved 3.x Unraid XML environment (82c82299:unraid/cashpilot-socket-proxy.xml:41):
    // SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=/dev/null/cashpilot-bind-mounts-unset
    let cfg_unraid_3x = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: stub.clone(),
        env_vars: vec![(
            SOCKGUARD_BIND_MOUNTS_ENV.to_owned(),
            BIND_MOUNTS_UNSET.to_owned(),
        )],
    };
    let launch = prepare(&cfg_unraid_3x)
        .expect("saved 3.x Unraid lone bind placeholder must be accepted when no user binds set");
    assert_eq!(
        launch.allowed_bind_mounts,
        format!("{COMPOSE_DIR_UNSET},{BIND_MOUNTS_UNSET}")
    );
    assert_eq!(launch.policy_digest, want_digest);
    validate_and_publish(&launch, &cfg_unraid_3x.env_vars).unwrap();
    assert_eq!(
        read_digest_file(&runtime_digest).unwrap().as_deref(),
        Some(want_digest.as_str())
    );

    // When user paths ARE configured, the legacy lone placeholder is still refused.
    let cfg_conflict = LaunchConfig {
        env_vars: vec![
            (
                SOCKGUARD_BIND_MOUNTS_ENV.to_owned(),
                BIND_MOUNTS_UNSET.to_owned(),
            ),
            (
                "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
                "/mnt/user/storj".to_owned(),
            ),
        ],
        ..cfg_unraid_3x
    };
    assert!(prepare(&cfg_conflict).is_err());
}

#[test]
fn p1_6_sockguard_receives_private_verified_copy_and_no_digest_on_failed_validate_or_exec() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");

    // Seed a stale digest to prove prepare() clears it before validation.
    write_digest_file(&runtime_digest, &want_digest).unwrap();

    let stub_fail = write_stub_sockguard(dir.path(), Validation::InvalidLogLevel);
    let cfg_fail = LaunchConfig {
        baked_digest_path: baked_digest_path.clone(),
        runtime_digest_path: runtime_digest.clone(),
        policy_path: policy_path.clone(),
        sockguard_bin: stub_fail,
        env_vars: vec![("SOCKGUARD_LOG_LEVEL".to_owned(), "bogus".to_owned())],
    };
    let launch = prepare(&cfg_fail).expect("prepare should succeed");
    assert!(
        !runtime_digest.exists(),
        "prepare() must clear stale digest and not write a new one before validation"
    );
    assert_ne!(
        launch.verified_policy_path, policy_path,
        "sockguard must receive a private copy, not the original policy_path"
    );
    assert_eq!(
        launch.args,
        vec![
            std::ffi::OsString::from("serve"),
            "--config".into(),
            launch.verified_policy_path.clone().into_os_string(),
        ]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&launch.verified_policy_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o400, "private verified policy copy must be 0400");
    }

    // Mutate the original policy_path AFTER verification; the private copy must stay intact.
    let expected_bytes = policy(Profile::Default).unwrap();
    std::fs::write(&policy_path, "tampered: true\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&launch.verified_policy_path).unwrap(),
        expected_bytes
    );

    // Failed sockguard validation must NOT write policy.digest.
    let err = validate_and_publish(&launch, &cfg_fail.env_vars).unwrap_err();
    assert!(err.contains("invalid log level"), "got: {err}");
    assert!(
        !runtime_digest.exists(),
        "failed sockguard validation must leave no policy.digest"
    );

    // Nonexistent sockguard binary (failed spawn/exec) must also leave no policy.digest.
    let cfg_missing = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path: launch.verified_policy_path.clone(),
        sockguard_bin: dir.path().join("no-such-sockguard"),
        env_vars: vec![],
    };
    let launch_missing = prepare(&cfg_missing).expect("prepare against verified copy");
    let err_missing = validate_and_publish(&launch_missing, &[]).unwrap_err();
    assert!(err_missing.contains("failed to run"), "got: {err_missing}");
    assert!(!runtime_digest.exists());

    // Direct cleanup helper removes any digest marker on exec failure.
    write_digest_file(&runtime_digest, &want_digest).unwrap();
    assert!(runtime_digest.exists());
    remove_digest_marker(&runtime_digest).unwrap();
    assert!(!runtime_digest.exists());
    // A marker that is already gone is fine; one that cannot be removed is reported.
    remove_digest_marker(&runtime_digest).unwrap();
    std::fs::create_dir(&runtime_digest).unwrap();
    assert!(remove_digest_marker(&runtime_digest).is_err());
    std::fs::remove_dir(&runtime_digest).unwrap();
}

#[test]
fn n3_forty_consecutive_starts_succeed_and_leave_one_verified_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");
    let verified_dir = dir.path().join("run/.sockguard-verified");
    std::fs::create_dir_all(&verified_dir).unwrap();

    // Simulate 32 prior container starts (PID 1 restarting with seq resetting to 0)
    // leaving stale verified copies behind in the persistent socket volume.
    let pid = std::process::id();
    for seq in 0..64 {
        std::fs::write(
            verified_dir.join(format!("sockguard-{pid}-{seq}.yaml")),
            "stale",
        )
        .unwrap();
    }

    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest,
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        env_vars: vec![],
    };

    let mut last_path = None;
    for i in 0..40 {
        let launch = prepare(&cfg).unwrap_or_else(|e| panic!("start {i} failed: {e}"));
        assert_eq!(launch.policy_digest, want_digest);
        last_path = Some(launch.verified_policy_path);
    }

    let entries: Vec<_> = std::fs::read_dir(&verified_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected exactly one verified policy copy, found: {entries:?}"
    );
    assert_eq!(Some(entries[0].clone()), last_path);
}

#[cfg(unix)]
#[test]
fn verified_policy_refuses_a_symlink_before_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, _) = write_valid_policy_files(dir.path());
    let run = dir.path().join("run");
    let outside = dir.path().join("outside");
    std::fs::create_dir(&run).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let sentinel = outside.join("sockguard-1-2.yaml");
    std::fs::write(&sentinel, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, run.join(".sockguard-verified")).unwrap();
    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: run.join("policy.digest"),
        policy_path,
        sockguard_bin: PathBuf::from("/sockguard"),
        env_vars: vec![],
    };
    let result = prepare(&cfg);
    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep");
    assert!(result.unwrap_err().contains("private verified policy copy"));
    assert!(!outside.join("sockguard.yaml").exists());
}

// macOS refuses non-UTF-8 file names, so this runs where the image runs.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_runtime_dir_reaches_sockguard_byte_for_byte() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let run_dir = dir.path().join(std::ffi::OsStr::from_bytes(b"run-\xff"));
    let runtime_digest = run_dir.join("policy.digest");
    let cfg = LaunchConfig {
        baked_digest_path,
        runtime_digest_path: runtime_digest.clone(),
        policy_path,
        sockguard_bin: write_stub_sockguard(dir.path(), Validation::Accept),
        env_vars: vec![],
    };
    let launch = prepare(&cfg).expect("prepare should succeed");
    assert!(launch.verified_policy_path.starts_with(&run_dir));
    assert_eq!(
        launch.args[2].clone().into_vec(),
        launch.verified_policy_path.as_os_str().as_bytes()
    );
    // The stub validator exits 3 unless its --config path names an existing file.
    validate_and_publish(&launch, &cfg.env_vars).expect("validate with the exact path");
    assert_eq!(
        std::fs::read_to_string(&runtime_digest).unwrap().trim(),
        want_digest
    );
}

#[test]
fn a_started_proxy_says_its_version_for_the_policy_it_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (policy_path, baked_digest_path, want_digest) = write_valid_policy_files(dir.path());
    let runtime_digest = dir.path().join("run/policy.digest");
    let version_file = dir.path().join("run/proxy.version");
    for (env_vars, version) in [
        (
            vec![("CASHPILOT_VERSION".to_owned(), "4.1.0".to_owned())],
            "4.1.0",
        ),
        // Not a release, and it must say so: silence would look like a 4.0 proxy.
        (vec![], "dev"),
    ] {
        let config = LaunchConfig {
            baked_digest_path: baked_digest_path.clone(),
            runtime_digest_path: runtime_digest.clone(),
            policy_path: policy_path.clone(),
            sockguard_bin: write_stub_sockguard(dir.path(), Validation::Accept),
            env_vars,
        };
        let launch = prepare(&config).unwrap();
        validate_and_publish(&launch, &config.env_vars).unwrap();
        assert_eq!(
            std::fs::read_to_string(&version_file).unwrap(),
            format!("{version} {want_digest}\n")
        );
        // 4.0 workers compare this whole file, so it keeps its format.
        assert_eq!(
            std::fs::read_to_string(&runtime_digest).unwrap(),
            format!("{want_digest}\n")
        );
    }
}
