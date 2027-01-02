use super::*;
use cashpilot_desktop_instances::{CheckId, CheckOutcome, SecurityPosture};

fn spec() -> BrowserSpec {
    BrowserSpec {
        id: InstanceId::new("default").unwrap(),
        image: format!("{IMAGE_REPO}:4.1"),
        network: Network::Fenced {
            name: "cashpilot-isolated".into(),
            dns: vec!["1.1.1.1".into(), "9.9.9.9".into()],
        },
        memory_mb: 1024,
        start_url: Some("https://example.com/".into()),
    }
}

/// From an inspect of Docker 29.5.
const MASKED_BY_DOCKER: [&str; 12] = [
    "/proc/acpi",
    "/proc/asound",
    "/proc/interrupts",
    "/proc/kcore",
    "/proc/keys",
    "/proc/latency_stats",
    "/proc/sched_debug",
    "/proc/scsi",
    "/proc/timer_list",
    "/proc/timer_stats",
    "/sys/devices/virtual/powercap",
    "/sys/firmware",
];
const READ_ONLY_BY_DOCKER: [&str; 5] = [
    "/proc/bus",
    "/proc/fs",
    "/proc/irq",
    "/proc/sys",
    "/proc/sysrq-trigger",
];

/// What Docker answers for the container `spec` creates.
fn inspect_of(spec: &BrowserSpec) -> Value {
    let body = create_body(spec).unwrap();
    let mut host = body["HostConfig"].clone();
    for (key, value) in [
        ("CapAdd", Value::Null),
        ("PortBindings", json!({})),
        ("Devices", json!([])),
        ("CgroupnsMode", json!("private")),
        ("MaskedPaths", json!(MASKED_BY_DOCKER)),
        ("ReadonlyPaths", json!(READ_ONLY_BY_DOCKER)),
    ] {
        host[key] = value;
    }
    let networks = match &spec.network {
        Network::Fenced { name, .. } => json!({ name: {} }),
        Network::Tunnel { .. } => json!({}),
    };
    json!({
        "State": {"Running": true, "Health": {"Status": "healthy", "Log": [{"Output":
            "cashpilot-browser display=1 browser=1 renderers=3 unsandboxed=0 debugging=0 listeners=0\n"}]}},
        "Config": {"Image": body["Image"], "User": body["User"], "Labels": body["Labels"],
            "Entrypoint": body["Entrypoint"], "Cmd": null,
            "Env": ["START_URL=https://example.com/", "PATH=/usr/bin"]},
        "HostConfig": host,
        "Mounts": [
            {"Type": "volume", "Name": profile_volume(&spec.id), "Destination": PROFILE_DIR},
            {"Type": "volume", "Name": "0af3", "Destination": WRITE_DIR},
        ],
        "NetworkSettings": {"Networks": networks, "Ports": {}},
    })
}

const SEEN: Observed = Observed {
    network_proven: Some(true),
    socket_proxy: Some(true),
    policy_matches: Some(true),
};

#[test]
fn an_untouched_container_has_no_drift_and_is_proven_safe() {
    let tunnel = BrowserSpec {
        network: Network::Tunnel {
            container_id: "a1".repeat(32),
        },
        ..spec()
    };
    for spec in [spec(), tunnel] {
        let inspect = inspect_of(&spec);
        assert_eq!(drift(&inspect, &spec), Ok(vec![]));
        let card = scorecard(&inspect, &spec, SEEN, 7).unwrap();
        assert_eq!(card.posture, SecurityPosture::ProvenSafe, "{card:?}");
    }
}

#[test]
fn drift_finds_every_changed_or_missing_setting() {
    let no_seccomp = json!(["no-new-privileges:true"]);
    let other_seccomp = json!([
        "no-new-privileges:true",
        "seccomp={\"defaultAction\":\"SCMP_ACT_ALLOW\"}"
    ]);
    let no_nnp = json!([format!("seccomp={BROWSER_SECCOMP_PROFILE}")]);
    let extra_bind = json!([
        {"Type": "volume", "Source": "cashpilot-browser-profile-default", "Target": PROFILE_DIR},
        {"Type": "volume", "Target": WRITE_DIR},
        {"Type": "bind", "Source": "/", "Target": "/host"},
    ]);
    let cases = [
        ("/HostConfig/SecurityOpt", no_seccomp, "SecurityOpt"),
        ("/HostConfig/SecurityOpt", other_seccomp, "SecurityOpt"),
        ("/HostConfig/SecurityOpt", no_nnp, "SecurityOpt"),
        ("/HostConfig/SecurityOpt", Value::Null, "SecurityOpt"),
        ("/HostConfig/CapAdd", json!(["NET_ADMIN"]), "CapAdd"),
        ("/HostConfig/CapDrop", Value::Null, "CapDrop"),
        ("/HostConfig/Privileged", json!(true), "Privileged"),
        ("/HostConfig/NetworkMode", json!("host"), "NetworkMode"),
        ("/NetworkSettings/Networks", json!({}), "Networks"),
        (
            "/NetworkSettings/Networks",
            json!({"cashpilot-isolated": {}, "bridge": {}}),
            "Networks",
        ),
        ("/HostConfig/Mounts", extra_bind, "Mounts"),
        ("/HostConfig/Mounts", json!([]), "Mounts"),
        ("/Mounts", json!([]), "Mounts"),
        ("/Mounts/0/Name", json!("another-profile"), "Mounts"),
        ("/HostConfig/Tmpfs", json!({}), "Tmpfs"),
        ("/Config/User", json!("0"), "User"),
        ("/Config/User", json!(""), "User"),
        (
            "/HostConfig/PortBindings",
            json!({"5900/tcp": [{"HostPort": "5900"}]}),
            "PortBindings",
        ),
        (
            "/NetworkSettings/Ports",
            json!({"5900/tcp": [{"HostPort": "5900"}]}),
            "Ports",
        ),
        ("/HostConfig/MaskedPaths", json!([]), "MaskedPaths"),
        (
            "/HostConfig/MaskedPaths",
            json!(["/proc/kcore"]),
            "MaskedPaths",
        ),
        (
            "/HostConfig/ReadonlyPaths",
            json!(READ_ONLY_BY_DOCKER[1..]),
            "MaskedPaths",
        ),
        ("/HostConfig/LogConfig/Type", json!("local"), "LogConfig"),
        ("/HostConfig/LogConfig/Config", json!({}), "LogConfig"),
        (
            "/HostConfig/LogConfig/Config/max-size",
            json!("1g"),
            "LogConfig",
        ),
        ("/HostConfig/IpcMode", json!("host"), "IpcMode"),
        ("/HostConfig/ReadonlyRootfs", json!(false), "ReadonlyRootfs"),
        ("/HostConfig/Dns", json!(["192.168.1.1"]), "Dns"),
        ("/Config/Image", json!("other:1"), "Image"),
        (
            "/Config/Entrypoint",
            json!(["/bin/sh", "-c", "exec /usr/local/bin/cashpilot-browser"]),
            "Entrypoint",
        ),
        ("/Config/Cmd", json!(["--extra"]), "Cmd"),
        ("/HostConfig/IpcMode", json!("shareable"), "IpcMode"),
        ("/HostConfig/MemorySwap", json!(-1), "MemorySwap"),
        ("/HostConfig/Memory", json!(0), "Memory"),
    ];
    let spec = spec();
    for (path, value, field) in cases {
        let mut inspect = inspect_of(&spec);
        *inspect.pointer_mut(path).unwrap() = value.clone();
        let found = drift(&inspect, &spec).unwrap();
        assert_eq!(
            found.iter().map(|d| d.field).collect::<Vec<_>>(),
            [field],
            "{path} = {value}"
        );
        let card = scorecard(&inspect, &spec, SEEN, 7).unwrap();
        assert_ne!(card.posture, SecurityPosture::ProvenSafe, "{path}");
        // The guard stops a running browser only for what breaks the fence.
        let waits = [
            "Image",
            "Labels",
            "Env",
            "Memory",
            "MemorySwap",
            "PidsLimit",
            "LogConfig",
        ];
        assert_eq!(found[0].breaks_fence, !waits.contains(&field), "{path}");
    }
}

/// The body's folders in memory are the only ones that the browser can write to, next to its
/// two volumes. No program starts from them.
#[test]
fn nothing_runs_from_a_folder_in_memory() {
    for (folder, options) in TMPFS {
        for option in ["noexec", "nosuid", "nodev"] {
            assert!(
                options.split(',').any(|o| o == option),
                "{folder}: {option}"
            );
        }
    }
}

#[test]
fn a_log_option_of_the_docker_host_is_no_drift() {
    let spec = spec();
    let mut inspect = inspect_of(&spec);
    inspect["HostConfig"]["LogConfig"]["Config"]["compress"] = json!("true");
    assert_eq!(drift(&inspect, &spec), Ok(vec![]));
}

/// The worker's build of serde_json keeps the order of the keys, and Docker has its own.
#[test]
fn the_order_of_a_mounts_keys_is_no_drift() {
    let spec = spec();
    let mut inspect = inspect_of(&spec);
    let turned = format!(
        r#"[{{"Target":"{WRITE_DIR}","Type":"volume"}},
            {{"Target":"{PROFILE_DIR}","Source":"{}","Type":"volume","ReadOnly":false}}]"#,
        profile_volume(&spec.id)
    );
    inspect["HostConfig"]["Mounts"] = serde_json::from_str(&turned).unwrap();
    assert_eq!(drift(&inspect, &spec), Ok(vec![]));
}

/// The body names the image's own start command, and the image must still have it.
#[test]
fn the_image_starts_with_the_command_of_the_body() {
    let dockerfile = include_str!("../../../packaging/docker/browser/Dockerfile");
    let line = format!("ENTRYPOINT {}", json!(ENTRYPOINT)).replace("\",\"", "\", \"");
    assert!(dockerfile.lines().any(|l| l == line), "{line}");
}

#[test]
fn a_browser_never_gets_an_open_network_or_an_odd_start_page() {
    for name in ["host", "bridge", "default", "none", "", "container:x"] {
        let mut spec = spec();
        spec.network = Network::Fenced {
            name: name.into(),
            dns: vec![],
        };
        assert!(
            matches!(create_body(&spec), Err(SpecError::Network(_))),
            "{name}"
        );
    }
    let mut tunnel = spec();
    tunnel.network = Network::Tunnel {
        container_id: "cashpilot-tunnel".into(),
    };
    assert!(create_body(&tunnel).is_err());
    for url in [
        "http://example.com",
        "file:///etc/passwd",
        "chrome://policy",
        "javascript:alert(1)",
        "--no-sandbox",
        "https://user:secret@example.com",
        "",
    ] {
        let mut spec = spec();
        spec.start_url = Some(url.into());
        assert_eq!(create_body(&spec), Err(SpecError::StartUrl), "{url}");
    }
}

#[test]
fn only_a_browser_gets_the_browser_profile() {
    let body = create_body(&spec()).unwrap();
    assert_eq!(
        refuse_browser_profile(&body),
        Err(SpecError::BrowserProfileElsewhere)
    );
    let with =
        |options: Value| refuse_browser_profile(&json!({"HostConfig": {"SecurityOpt": options}}));
    assert!(with(json!([format!("seccomp:{BROWSER_SECCOMP_PROFILE}")])).is_err());
    assert!(with(json!(["seccomp=unconfined"])).is_err());
    assert!(with(json!("seccomp={}")).is_err());
    assert!(with(json!([1])).is_err());
    assert!(with(json!(["no-new-privileges:true", "seccomp=builtin"])).is_ok());
    assert!(with(Value::Null).is_ok());
    assert!(refuse_browser_profile(&json!({"HostConfig": {}})).is_ok());

    // Docker reads a key in any case.
    let profile = format!("seccomp={BROWSER_SECCOMP_PROFILE}");
    for (host, option) in [
        ("hostconfig", "securityopt"),
        ("HOSTCONFIG", "SecurityOpt"),
        ("HostConfig", "SECURITYOPT"),
        ("Ho\u{17f}tConfig", "\u{17f}ecurityOpt"),
    ] {
        let body = json!({ host: { option: [&profile] } });
        assert!(refuse_browser_profile(&body).is_err(), "{host}.{option}");
        let plain = json!({ host: { option: ["no-new-privileges:true"] } });
        assert!(refuse_browser_profile(&plain).is_ok(), "{host}.{option}");
    }
    // Twice, also when neither one asks for the profile.
    for body in [
        json!({"HostConfig": {}, "hostConfig": {}}),
        json!({"HostConfig": {"SecurityOpt": [], "securityOpt": []}}),
    ] {
        assert!(refuse_browser_profile(&body).is_err(), "{body}");
    }
}

#[test]
fn scorecard_says_what_was_not_seen() {
    let spec = spec();
    let inspect = inspect_of(&spec);
    let posture =
        |inspect: &Value, observed| scorecard(inspect, &spec, observed, 7).unwrap().posture;

    let mut stopped = inspect.clone();
    stopped["State"]["Running"] = json!(false);
    assert_eq!(scorecard(&stopped, &spec, SEEN, 7), None);

    let no_network = Observed {
        network_proven: None,
        ..SEEN
    };
    assert_eq!(posture(&inspect, no_network), SecurityPosture::Unverified);
    let failed = Observed {
        network_proven: Some(false),
        ..SEEN
    };
    assert_eq!(posture(&inspect, failed), SecurityPosture::Unfenced);
    for observed in [
        Observed {
            socket_proxy: None,
            ..SEEN
        },
        Observed {
            policy_matches: None,
            ..SEEN
        },
    ] {
        assert_eq!(
            posture(&inspect, observed),
            SecurityPosture::FencedUnverified
        );
    }

    let health = |status: &str, line: &str| {
        let mut inspect = inspect.clone();
        inspect["State"]["Health"] = json!({"Status": status, "Log": [{"Output": line}]});
        let card = scorecard(&inspect, &spec, SEEN, 7).unwrap();
        let sandbox = card
            .checks
            .iter()
            .find(|c| c.id == CheckId::Sandbox)
            .unwrap();
        (card.posture, sandbox.outcome)
    };
    let good =
        "cashpilot-browser display=1 browser=1 renderers=3 unsandboxed=0 debugging=0 listeners=0";
    assert_eq!(health("healthy", good).0, SecurityPosture::ProvenSafe);
    // Results from before the last start, a check that timed out, and an extra word.
    for (status, line) in [
        ("starting", good),
        ("unhealthy", "Health check exceeded timeout (20s)"),
        ("healthy", &format!("{good} extra=1")),
        ("healthy", &good.replace("renderers=3", "renderers=0")),
    ] {
        assert_eq!(
            health(status, line),
            (SecurityPosture::FencedUnverified, CheckOutcome::Unverified)
        );
    }
    assert_eq!(
        health("unhealthy", &good.replace("unsandboxed=0", "unsandboxed=1")).0,
        SecurityPosture::Unfenced
    );
    assert_eq!(
        health("unhealthy", &good.replace("debugging=0", "debugging=1")).0,
        SecurityPosture::Unfenced
    );
    assert_eq!(
        health("unhealthy", &good.replace("listeners=0", "listeners=1")).0,
        SecurityPosture::Degraded
    );
}

#[test]
fn extensions_tar_holds_one_root_owned_policy_file() {
    let id = ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").unwrap();
    for ids in [vec![], vec![id]] {
        let tar = extensions_tar(&ids);
        assert_eq!(tar.len() % 512, 0);
        assert!(tar.starts_with(b"extensions-policy.json\0"));
        assert_eq!(&tar[100..124], b"0000644\x000000000\x000000000\0");
        let size = usize::from_str_radix(std::str::from_utf8(&tar[124..135]).unwrap(), 8).unwrap();
        let policy: Value = serde_json::from_slice(&tar[512..512 + size]).unwrap();
        let list = policy["ExtensionInstallForcelist"].as_array().unwrap();
        assert_eq!(list.len(), ids.len());
        for (entry, id) in list.iter().zip(&ids) {
            assert_eq!(*entry, format!("{id};{WEB_STORE}"));
        }
        assert!(tar[tar.len() - 1024..].iter().all(|&b| b == 0));
    }
}
