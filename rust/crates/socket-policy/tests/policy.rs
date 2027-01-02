use cashpilot_socket_policy::{
    BROWSER_SECCOMP_PROFILE, BROWSER_VIEWER_COMMAND, Profile, catalog_commands,
    catalog_commands_from_dir, digest, digest_matches, digest_of, patch_compose, policy,
    policy_from_dir, read_digest_file, write_digest_file,
};
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn embedded_policy_matches_shipped_digest_and_compose_block() {
    let rendered = policy(Profile::Default).expect("render default policy");
    let got_digest = digest().expect("compute digest");

    // Must match the exact 16-hex-char fingerprint of the current catalog policy.
    assert_eq!(got_digest, "d31366bac61f55b5");

    // Must match reading services/ from disk identically.
    let from_disk = policy_from_dir(&repo_root().join("services"), Profile::Default).unwrap();
    assert_eq!(rendered, from_disk);
    assert_eq!(got_digest, digest_of(&from_disk));
    assert_eq!(
        catalog_commands().unwrap(),
        catalog_commands_from_dir(&repo_root().join("services")).unwrap()
    );
}

/// The proxy image carries the policy. A file that sets one too would run the proxy on old
/// rules, or stop it: it refuses every SOCKGUARD_* setting that changes its policy.
fn overrides_the_policy(text: &str) -> bool {
    let signs = [
        cashpilot_socket_policy::BEGIN_MARKER,
        "CASHPILOT_PROXY_POLICY",
        "SOCKGUARD_",
    ];
    signs.iter().any(|sign| text.contains(sign))
}

#[test]
fn no_install_file_overrides_the_policy_of_the_image() {
    for file in [
        "docker-compose.yml",
        "docker-compose.build.yml",
        "docker-compose.worker.yml",
        "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
        "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
        "unraid/cashpilot-socket-proxy.xml",
        "unraid/cashpilot-worker.xml",
    ] {
        let text = std::fs::read_to_string(repo_root().join(file)).unwrap();
        assert!(text.contains("cashpilot-socket-proxy"), "{file}");
        assert!(!overrides_the_policy(&text), "{file}");
        // The check sees each way a file did it up to 3.x.
        for old in [
            cashpilot_socket_policy::BEGIN_MARKER,
            "      - CASHPILOT_PROXY_POLICY=fd72eb5362d16ee2\n",
            "      - SOCKGUARD_LOG_LEVEL=debug\n",
        ] {
            assert!(overrides_the_policy(&format!("{text}{old}")), "{old}");
        }
    }
}

#[test]
fn ha_profile_narrows_devices_drops_gpu_and_uses_worker_gid_1001() {
    let ha = policy(Profile::Ha).expect("render ha policy");
    assert!(
        ha.contains("  socket_gid: 1001\n"),
        "HA profile must use worker GID 1001"
    );
    assert!(!ha.contains("  socket_gid: 1000\n"));
    assert!(
        ha.contains("    allowed_devices: [/dev/net/tun]\n"),
        "HA profile must narrow devices to /dev/net/tun"
    );
    assert!(
        ha.contains("    allowed_device_requests: []\n"),
        "HA profile must forbid GPU device requests"
    );
    assert!(
        !ha.contains("/dev/ttyUSB0"),
        "HA profile must not expose USB serial devices"
    );
    assert!(
        !ha.contains("/dev/dri/renderD128"),
        "HA profile must not expose GPU render nodes"
    );
    assert!(ha.contains("    allowed_bind_mounts: []\n"));
}

#[test]
fn only_the_default_policy_grants_the_browser_profile_and_relay() {
    // Whitespace or a single quote would change the string inside the YAML quotes.
    assert!(
        !BROWSER_SECCOMP_PROFILE
            .chars()
            .any(|c| c.is_whitespace() || c == '\'')
    );
    let profile: serde_json::Value = serde_json::from_str(BROWSER_SECCOMP_PROFILE).unwrap();
    assert_eq!(profile["defaultAction"], "SCMP_ACT_ERRNO");

    let parse = |profile| -> serde_norway::Value {
        serde_norway::from_str(&policy(profile).unwrap()).unwrap()
    };
    let relay: serde_norway::Value =
        serde_norway::from_str(&format!("[{}]", BROWSER_VIEWER_COMMAND[0])).unwrap();
    let grants_relay = |doc: &serde_norway::Value| {
        doc["request_body"]["exec"]["allowed_commands"]
            .as_sequence()
            .unwrap()
            .contains(&relay)
    };

    let default = parse(Profile::Default);
    let create = &default["request_body"]["container_create"];
    assert!(grants_relay(&default));
    // The proxy only reads the list when this is false.
    assert_eq!(create["deny_unconfined_seccomp"].as_bool(), Some(false));
    let allowed: Vec<_> = create["allowed_seccomp_profiles"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(allowed, ["default", "builtin", BROWSER_SECCOMP_PROFILE]);

    let ha = parse(Profile::Ha);
    let create = &ha["request_body"]["container_create"];
    assert!(!grants_relay(&ha));
    assert_eq!(create["deny_unconfined_seccomp"].as_bool(), Some(true));
    assert!(create.get("allowed_seccomp_profiles").is_none());
}

#[test]
fn patch_compose_updates_legacy_3x_compose_and_is_idempotent() {
    let legacy = format!(
        "services:\n  cashpilot-socket-proxy:\n    environment:\n      - SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=/dev/null/a\n      - CASHPILOT_PROXY_POLICY=0000000000000000\n  cashpilot-worker:\n    environment:\n      - CASHPILOT_PROXY_POLICY=0000000000000000\nconfigs:\n  cashpilot_socket_policy:\n    content: |\n{}{}      # tail\n",
        cashpilot_socket_policy::BEGIN_MARKER,
        cashpilot_socket_policy::END_MARKER
    );
    let patched = patch_compose(&legacy, Some(1)).expect("patch legacy compose");
    let expected_digest = digest().unwrap();
    assert!(patched.contains(&format!("CASHPILOT_PROXY_POLICY={expected_digest}")));
    assert!(!patched.contains("0000000000000000"));
    assert_eq!(patch_compose(&patched, None).unwrap(), patched);
}

#[test]
fn digest_file_roundtrip_and_mismatch_detection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("policy.digest");
    let want = digest().unwrap();

    assert_eq!(read_digest_file(&path).unwrap(), None);
    assert!(!digest_matches(&path, &want).unwrap());

    write_digest_file(&path, &want).unwrap();
    assert_eq!(
        read_digest_file(&path).unwrap().as_deref(),
        Some(want.as_str())
    );
    assert!(digest_matches(&path, &want).unwrap());
    assert!(!digest_matches(&path, "0000000000000000").unwrap());

    // Invalid digest is refused.
    assert!(write_digest_file(&path, "not-a-digest").is_err());
}

#[test]
fn catalog_commands_deduplicates_identical_commands() {
    let dir = tempfile::tempdir().unwrap();
    let svc_yaml = "collector:\n  node_read:\n    command: [\"cat\", \"/run/node-id\"]\n";
    std::fs::write(dir.path().join("alpha.yml"), svc_yaml).unwrap();
    std::fs::write(dir.path().join("beta.yml"), svc_yaml).unwrap();

    let cmds = catalog_commands_from_dir(dir.path()).unwrap();
    assert_eq!(
        cmds,
        vec![
            vec!["cat".to_owned(), "/run/ready".to_owned()],
            vec![
                "test".to_owned(),
                "-e".to_owned(),
                "/run/tripped".to_owned()
            ],
            vec!["timeout".to_owned(), "45".to_owned(), "cp-probe".to_owned()],
            vec!["cat".to_owned(), "/run/node-id".to_owned()],
        ]
    );
}

#[cfg(unix)]
#[test]
fn write_digest_file_does_not_follow_preexisting_symlink() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    std::fs::write(&target, "untouched\n").unwrap();
    let digest_path = dir.path().join("policy.digest");
    symlink(&target, &digest_path).unwrap();

    let want = digest().unwrap();
    write_digest_file(&digest_path, &want).unwrap();

    // Symlink target must remain untouched and policy.digest must now be a regular file.
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched\n");
    assert!(
        !std::fs::symlink_metadata(&digest_path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        read_digest_file(&digest_path).unwrap().as_deref(),
        Some(want.as_str())
    );
}

#[test]
fn patch_compose_preserves_windows_line_endings() {
    let legacy = format!(
        "services:\n  proxy:\n    environment:\n      - SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=/dev/null/a\n      - CASHPILOT_PROXY_POLICY=0000000000000000\nconfigs:\n  proxy:\n    content: |\n{}{}",
        cashpilot_socket_policy::BEGIN_MARKER,
        cashpilot_socket_policy::END_MARKER
    );
    let crlf = legacy.replace('\n', "\r\n");
    let patched = patch_compose(&crlf, Some(1)).unwrap();
    let expected = patch_compose(&legacy, Some(1))
        .unwrap()
        .replace('\n', "\r\n");
    assert_eq!(patched, expected);
    assert_eq!(patch_compose(&patched, None).unwrap(), patched);
}
