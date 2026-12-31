//! Offline cases from CashPilot c3c833f4, read with the 4.x grammar (§3.4).
//! Where 4.x reads a value differently, the case says so. All inputs are synthetic.
use cashpilot_config::*;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn server(values: &[(&str, &str)]) -> ServerSettings {
    ServerSettings::parse(|key| values.iter().find(|item| item.0 == key).map(|item| item.1))
        .unwrap()
}

fn worker(values: &[(&str, &str)]) -> WorkerSettings {
    WorkerSettings::parse("node", |key| {
        values.iter().find(|item| item.0 == key).map(|item| item.1)
    })
    .unwrap()
}

fn consulted(loaded_keys: &[&'static str]) -> BTreeSet<&'static str> {
    loaded_keys.iter().copied().collect()
}

// Each role consults only schema keys it owns. The keys a parse does not
// consult are named here, so a key that drops out of the parse fails the test.
#[test]
fn each_role_consults_only_its_own_schema_keys() {
    let server_read = ServerSettings::read(&Env::default());
    let worker_read = WorkerSettings::read(&Env::default(), "node");
    for (keys, role) in [
        (consulted(&server_read.consulted), check::Role::Server),
        (consulted(&worker_read.consulted), check::Role::Worker),
    ] {
        for name in &keys {
            let key = schema::lookup(name).expect("every consulted key is in the schema");
            assert!(role.reads(key), "{name} is not a {} key", role.name());
            assert!(!key.secret, "{name}: secrets go through the secrets module");
        }
        let unread: BTreeSet<_> = schema::keys()
            .iter()
            .filter(|key| role.reads(key) && !key.secret && !keys.contains(key.name))
            .map(|key| key.name)
            .collect();
        // Ignored names are only listed by `check`.
        let mut expected: BTreeSet<_> = schema::keys()
            .iter()
            .filter(|key| role.reads(key) && !key.secret && !key.current())
            .map(|key| key.name)
            .collect();
        if role == check::Role::Worker {
            // A legacy name still works, and the old port still feeds the address.
            expected.remove("CASHPILOT_ALLOWED_VOLUME_ROOTS");
            expected.remove("CASHPILOT_PORT");
        }
        assert_eq!(unread, expected, "{} keys the parse skips", role.name());
    }
    let pairs = migration_volumes(|key| {
        assert_eq!(key, "CASHPILOT_MIGRATE_COMPOSE_VOLUMES");
        Some("a=b, =z,skip, a=c=d, old = new ")
    });
    assert_eq!(pairs, [("a", "b"), ("a", "c=d"), ("old ", " new")]);
}

#[test]
fn defaults_are_python_defaults_before_compose_interpolation() {
    let s = server(&[]);
    let w = worker(&[]);
    for common in [&s.common, &w.common] {
        assert_eq!(common.data_dir, Path::new("/data"));
        assert_eq!(common.fleet_dir, Path::new("/fleet"));
        assert!(common.drift_warnings);
    }
    assert_eq!(s.common.version, "dev");
    assert_eq!(w.common.version, VERSION);
    assert_eq!(s.database_path(), Path::new("/data/cashpilot.db"));
    assert_eq!(s.hostname_prefix, "cashpilot");
    assert_eq!(s.fleet_port, Ok(Some(8443)));
    assert_eq!(s.collect_interval_minutes, 60);
    assert_eq!(s.collect_timeout_seconds, None);
    assert_eq!(s.effective_timeout_seconds(), 600.);
    assert_eq!(s.session_epoch, 0.);
    assert!(!s.metrics_enabled && s.update_check && !s.trusted_proxy);
    assert!(!s.accept_unreadable_credentials && !s.allow_ephemeral_key);
    assert_eq!(s.ip_checks(None), IpChecks::Local);
    assert_eq!(
        s.activity_asn_url.as_deref(),
        Some("https://iptoasn.com/data/ip2asn-combined.tsv.gz")
    );
    assert_eq!(w.name, "node");
    assert_eq!(w.ui_url, None);
    assert_eq!(w.advertised_url("10.0.0.1"), "http://10.0.0.1:8081");
    assert_eq!(w.worker_id_path(), Path::new("/data/.worker_id"));
    assert_eq!(
        w.shim_binary,
        Path::new("/usr/local/lib/cashpilot/cashpilot-env")
    );
    assert_eq!(w.network, NetworkType::Unknown);
    assert_eq!(w.isolation, Isolation::Auto);
    assert_eq!(w.fence_backend, FenceBackend::Auto);
    assert!(!w.upgrade_locked && !w.proxied_only && !w.file_secrets);
    assert_eq!(w.containers.pids_limit, 512);
    assert_eq!(
        w.containers.dns(Some("bridge")).unwrap().unwrap(),
        ["1.1.1.1", "9.9.9.9"]
    );
    assert!(w.containers.local_endpoint() && !w.containers.proxied());
    assert_eq!(
        w.containers.tunnel_image.unwrap(),
        format!("drumsergio/cashpilot-tunnel:{VERSION}")
    );
    assert!(matches!(w.egress, Egress::Detect(ref urls) if urls.len() == 3));
}

// 3.x kept an explicit empty value; 4.x reads every empty value as unset (§3.4).
#[test]
fn empty_values_mean_unset() {
    let s = server(&[
        ("CASHPILOT_DATA_DIR", ""),
        ("CASHPILOT_HOSTNAME_PREFIX", ""),
        ("CASHPILOT_ACTIVITY_ASN_URL", "  "),
        ("CASHPILOT_FLEET_DIR", "relative"),
        ("CASHPILOT_VERSION", " v9.9.9 "),
        ("SSL_CERT_DIR", ""),
        ("TZ", " UTC "),
    ]);
    assert_eq!(s.common.data_dir, Path::new("/data"));
    assert_eq!(s.database_path(), Path::new("/data/cashpilot.db"));
    assert_eq!(s.common.fleet_dir, Path::new("relative"));
    assert_eq!(s.ssl_cert_dir, None);
    assert_eq!(s.timezone, None);
    assert_eq!(s.common.version, "v9.9.9");
    assert_eq!(s.hostname_prefix, "cashpilot");
    // A named exception, as in 3.x: an empty ASN URL turns the download off.
    assert_eq!(s.activity_asn_url, None);
    let w = worker(&[
        ("CASHPILOT_WORKER_NAME", ""),
        ("CASHPILOT_CONTAINER_DNS", " , "),
        ("CASHPILOT_SHIM_BINARY", ""),
        ("CASHPILOT_PORT", ""),
    ]);
    assert_eq!(w.name, "node");
    assert_eq!(
        w.shim_binary,
        Path::new("/usr/local/lib/cashpilot/cashpilot-env")
    );
    assert!(w.containers.dns(Some("bridge")).unwrap().is_none());
    assert_eq!(w.legacy_port, None);
    let w = worker(&[("CASHPILOT_SSL", ""), ("SSL_CERT_FILE", " /certs/a.pem ")]);
    assert_eq!(w.name, "node");
    let s = server(&[("SSL_CERT_FILE", " /certs/a.pem ")]);
    assert_eq!(s.ssl_cert_file, Some(PathBuf::from("/certs/a.pem")));
}

// tests/test_fleet_tls.py::test_fleet_port_setting and
// tests/test_configuration_reference.py::TestTheAdvertiseOnlyPortIsCalledOut
#[test]
fn only_the_fleet_listener_checks_the_port_range() {
    for (raw, port) in [
        (" ", Some(8443)),
        (" OFF ", None),
        ("1", Some(1)),
        ("+6_5535", Some(65535)),
    ] {
        assert_eq!(
            server(&[("CASHPILOT_FLEET_PORT", raw)]).fleet_port,
            Ok(port)
        );
    }
    for raw in ["nope", "0", "-1", "65536", "70000", "9__443"] {
        assert_eq!(
            server(&[("CASHPILOT_FLEET_PORT", raw)])
                .fleet_port
                .unwrap_err()
                .key,
            "CASHPILOT_FLEET_PORT"
        );
    }
    assert_eq!((SERVER_LISTEN_PORT, WORKER_LISTEN_PORT), (8080, 8081));
    let w = worker(&[
        ("CASHPILOT_PORT", "70000"),
        ("CASHPILOT_WORKER_URL", "http://box:9090/"),
    ]);
    assert_eq!(w.legacy_port, Some(70000));
    assert_eq!(w.advertised_url("10.0.0.1"), "http://box:9090/");
    let w = worker(&[("CASHPILOT_PORT", "9000")]);
    assert_eq!(w.advertised_url("10.0.0.1"), "http://10.0.0.1:9000");
    assert_eq!(
        WorkerSettings::parse("node", |k| (k == "CASHPILOT_PORT").then_some("80a"))
            .unwrap_err()
            .key,
        "CASHPILOT_PORT"
    );
}

// app/worker_api.py:922 advertises CASHPILOT_WORKER_URL, else the detected
// local address. 3.x never read the bind address, which only feeds the
// compose port mapping, so no bind address is ever advertised.
#[test]
fn a_bind_address_is_never_advertised() {
    for bind in [
        "192.168.1.20",
        " 100.64.0.7 ",
        "fd00::20",
        "0.0.0.0",
        "::",
        "127.0.0.1",
        "::1",
    ] {
        let w = worker(&[("CASHPILOT_WORKER_BIND_ADDR", bind)]);
        assert!(w.bind_address.is_some(), "{bind:?}");
        assert_eq!(
            w.advertised_url("10.0.0.1"),
            "http://10.0.0.1:8081",
            "{bind:?}"
        );
    }
    let w = worker(&[
        ("CASHPILOT_WORKER_BIND_ADDR", "192.168.1.20"),
        ("CASHPILOT_PORT", "9000"),
    ]);
    assert_eq!(w.advertised_url("10.0.0.1"), "http://10.0.0.1:9000");
    let w = worker(&[
        ("CASHPILOT_WORKER_BIND_ADDR", "192.168.1.20"),
        ("CASHPILOT_WORKER_URL", "https://box.lan/"),
    ]);
    assert_eq!(w.advertised_url("10.0.0.1"), "https://box.lan/");
    let w = worker(&[("CASHPILOT_WORKER_BIND_ADDR", "not-an-ip")]);
    assert_eq!(w.bind_address, None);
}

// app/main.py::_collection_timeout_seconds and tests/test_collection_run_timeout.py.
#[test]
fn timeouts_clamp_only_after_parsing() {
    for (minutes, timeout, expected) in [
        ("5", " ", 240.),
        ("5", "-1", 240.),
        ("5", "9999", 270.),
        ("5", "0.05", 0.05),
        ("0", "0", 0.8),
        ("-1", "3", 0.9),
    ] {
        let s = server(&[
            ("CASHPILOT_COLLECT_INTERVAL", minutes),
            ("CASHPILOT_COLLECT_TIMEOUT", timeout),
            ("CASHPILOT_SESSION_EPOCH", " 1_234.5 "),
        ]);
        assert_eq!(s.effective_timeout_seconds(), expected);
        assert_eq!(s.session_epoch, 1234.5);
    }
    for key in [
        "CASHPILOT_COLLECT_INTERVAL",
        "CASHPILOT_COLLECT_TIMEOUT",
        "CASHPILOT_SESSION_EPOCH",
        "CASHPILOT_CAPTCHA_PROVIDER",
    ] {
        let err = ServerSettings::parse(|k| (k == key).then_some("invalid-input")).unwrap_err();
        assert_eq!(err.key, key);
        assert_eq!(err.got.as_deref(), Some("invalid-input"));
        assert!(
            err.to_string()
                .ends_with(", got \"invalid-input\" (from the environment)")
        );
    }
}

// One boolean grammar for every switch (§3.4). The keys whose 3.x reading
// differs are listed by `check` as meaning changes (tests/grammar.rs).
#[test]
fn every_switch_reads_the_same_booleans() {
    for raw in ["1", "TRUE", "Yes", "on", " on ", " true ", "off", "unknown"] {
        let s = server(&[
            ("CASHPILOT_METRICS_ENABLED", raw),
            ("CASHPILOT_TRUSTED_PROXY", raw),
            ("CASHPILOT_SECURE_COOKIE", raw),
            ("CASHPILOT_WORKER_ALLOW_METADATA", raw),
            ("CASHPILOT_ALLOW_EPHEMERAL_KEY", raw),
            ("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS", raw),
        ]);
        let truthy = !matches!(raw, "off" | "unknown");
        assert_eq!(s.metrics_enabled, truthy);
        assert_eq!(s.worker_allow_metadata, truthy);
        assert_eq!(s.trusted_proxy, truthy);
        assert_eq!(s.allow_ephemeral_key, truthy);
        assert_eq!(s.accept_unreadable_credentials, truthy);
        assert_eq!(s.use_secure_cookie(None), truthy);
        assert_eq!(s.use_secure_cookie(Some("HTTPS")), truthy);
        assert_eq!(
            worker(&[("CASHPILOT_PROXIED_ONLY", raw)]).proxied_only,
            truthy
        );
    }
    for raw in ["0", " NO ", "False", "off", "", "unknown"] {
        let s = server(&[
            ("CASHPILOT_BASE_URL", "https://ui"),
            ("CASHPILOT_SECURE_COOKIE", raw),
            ("CASHPILOT_DRIFT_WARNINGS", raw),
            ("CASHPILOT_UPDATE_CHECK", raw),
        ]);
        let unset_or_bad = matches!(raw, "" | "unknown");
        assert_eq!(s.use_secure_cookie(None), unset_or_bad);
        assert_eq!(s.update_check, unset_or_bad);
        assert_eq!(s.common.drift_warnings, s.update_check);
        assert_eq!(
            matches!(
                worker(&[("CASHPILOT_EGRESS_DETECT", raw)]).egress,
                Egress::Disabled
            ),
            !s.update_check
        );
    }
}

// tests/test_base_path.py, test_main_routes.py, test_ip_quality.py and test_login_captcha.py.
#[test]
fn host_networks_and_mode_precedence() {
    let s = server(&[
        (
            "CASHPILOT_BASE_PATH_PROXIES",
            "172.30.32.2,10.1.2.3/8,bad,fd00::1/64,192.168.1.7/255.255.255.0",
        ),
        ("CASHPILOT_WORKER_URL_POLICY", " Strict "),
        (
            "CASHPILOT_WORKER_ALLOWED_HOSTS",
            "*.LAN, Box,BOX,192.168.1.7/255.255.255.0",
        ),
        ("CASHPILOT_IP_CHECKS", " ONLINE "),
        ("CASHPILOT_CAPTCHA_PROVIDER", " Recaptcha "),
    ]);
    assert_eq!(
        s.base_path_proxies
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "172.30.32.2/32",
            "10.0.0.0/8",
            "fd00::/64",
            "192.168.1.0/24"
        ]
    );
    assert!(s.strict_worker_urls);
    assert_eq!(s.worker_allowed_hosts.suffixes, ["lan"]);
    assert_eq!(s.worker_allowed_hosts.exact.len(), 1);
    assert!(s.worker_allowed_hosts.exact.contains("box"));
    assert_eq!(
        s.worker_allowed_hosts.networks[0].to_string(),
        "192.168.1.0/24"
    );
    // The environment wins over the dashboard (D1).
    assert_eq!(s.ip_checks(Some("off")), IpChecks::Online);
    assert_eq!(s.captcha_provider, Some(CaptchaProvider::Recaptcha));
    assert_eq!(
        server(&[("CASHPILOT_IP_CHECKS", "invalid")]).ip_checks(Some(" off ")),
        IpChecks::Off
    );
}

// tests/test_worker_resources.py, test_update_feature.py and test_lan_fence.py.
#[test]
fn worker_fallbacks_and_upgrade_lock() {
    for raw in ["512m", "", "abc", "1.5", "0", "-1"] {
        assert_eq!(
            worker(&[("CASHPILOT_PIDS_LIMIT", raw)])
                .containers
                .pids_limit,
            512
        );
    }
    for raw in [
        "announce",
        " ANNOUNCE ",
        "anounce",
        "off",
        "   ",
        "\u{a0}",
        "managed!",
        "",
        " Managed ",
    ] {
        assert_eq!(
            worker(&[("CASHPILOT_UPGRADE_MODE", raw)]).upgrade_locked,
            !matches!(raw, "" | " Managed "),
            "{raw:?}"
        );
    }
    let w = worker(&[
        ("CASHPILOT_PIDS_LIMIT", " +2_048 "),
        ("CASHPILOT_SECURE_VM_OF", &format!(" {} ", "é".repeat(65))),
        ("CASHPILOT_EARNER_SECRETS", " File "),
        ("CASHPILOT_ISOLATION", "typo"),
        ("CASHPILOT_FENCE_BACKEND", " NFT "),
        ("CASHPILOT_WORKER_NETWORK", " Hosting "),
        (
            "CASHPILOT_FENCE_EXITS",
            "A.EXAMPLE.,a.example,1.1.1.1,10.0.0.1,::1,bad,-bad.example",
        ),
    ]);
    assert_eq!(w.containers.pids_limit, 2048);
    assert_eq!(w.secure_vm_of, "é".repeat(64));
    assert!(w.file_secrets);
    assert_eq!(w.isolation, Isolation::Auto);
    assert_eq!(w.fence_backend, FenceBackend::Nft);
    assert_eq!(w.network, NetworkType::Hosting);
    assert_eq!(w.fence_exits.names, ["a.example"]);
    assert_eq!(
        w.fence_exits.addresses,
        [std::net::Ipv4Addr::new(1, 1, 1, 1)]
    );
}

#[test]
fn the_own_address_check_interval_keeps_to_its_range() {
    const NAME: &str = "CASHPILOT_OWN_IP_CHECK_SECONDS";
    assert_eq!(worker(&[]).own_ip_check_seconds, 600);
    for (raw, seconds) in [("10", 10), (" 300 ", 300), ("3600", 3600), ("", 600)] {
        let loaded = WorkerSettings::read(&Env::from_pairs([(NAME, raw)]), "box");
        assert!(!loaded.findings.iter().any(|f| f.key == NAME), "{raw:?}");
        assert_eq!(loaded.settings.unwrap().own_ip_check_seconds, seconds);
    }
    // No value turns the check off: each of these warns once and gives the default.
    for raw in ["0", "9", "3601", "-1", "off", "10.5"] {
        let loaded = WorkerSettings::read(&Env::from_pairs([(NAME, raw)]), "box");
        let warnings = loaded.findings.iter().filter(|f| f.key == NAME).count();
        assert_eq!(warnings, 1, "{raw:?}");
        assert_eq!(
            loaded.settings.unwrap().own_ip_check_seconds,
            600,
            "{raw:?}"
        );
    }
}

// tests/test_egress.py and app/worker_api.py::_detect_egress_ip.
#[test]
fn egress_override_precedes_the_custom_endpoint() {
    // A valid fixed address wins over a valid custom endpoint (CR nitpick).
    let w = worker(&[
        ("CASHPILOT_EGRESS_IP", " ::ffff:1.1.1.1 "),
        ("CASHPILOT_EGRESS_IP_URL", "https://ip.example"),
    ]);
    assert!(matches!(w.egress,Egress::Fixed(ip) if ip.to_string()=="1.1.1.1"));
    for raw in [
        "10.0.0.1",
        "100.64.0.1",
        "192.0.2.2",
        "203.0.113.1",
        "::1",
        "fc00::a",
        "2001:db8::1",
        "::192.168.1.1",
        "64:ff9b::808:808",
        "2002::1",
        "fec0::1",
        "invalid",
    ] {
        let w = worker(&[
            ("CASHPILOT_EGRESS_IP", raw),
            ("CASHPILOT_EGRESS_IP_URL", " https://echo.example "),
        ]);
        let Egress::Detect(urls) = w.egress else {
            panic!("expected lookup")
        };
        assert_eq!(urls, ["https://echo.example"]);
    }
}

// tests/test_container_dns.py and test_container_runtime.py.
#[test]
fn deployment_errors_leave_the_worker_available() {
    let c = worker(&[
        ("CASHPILOT_CONTAINER_DNS", "1.1.1.1,host"),
        ("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES", "a=runc,b="),
    ])
    .containers;
    assert_eq!(c.dns(None), Ok(None));
    assert_eq!(
        c.dns(Some("bridge")).unwrap_err().key,
        "CASHPILOT_CONTAINER_DNS"
    );
    assert_eq!(
        c.runtime_overrides.unwrap_err().key,
        "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES"
    );
    let c = worker(&[
        ("CASHPILOT_CONTAINER_NETWORK", " net "),
        ("CASHPILOT_CONTAINER_DNS", " ::1, ,1.1.1.1 "),
        ("CASHPILOT_CONTAINER_RUNTIME", " runsc "),
        (
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            " a=runc, a = test, , b=runsc ",
        ),
    ])
    .containers;
    assert_eq!((c.network.as_str(), c.runtime.as_str()), ("net", "runsc"));
    assert_eq!(c.dns(Some("net")).unwrap().unwrap(), ["::1", "1.1.1.1"]);
    assert_eq!(c.runtime_overrides.unwrap()["a"], "test");
}

// tests/test_proxy_tunnel.py and test_socket_proxy.py. The version is built
// in, so a server version override cannot redirect the worker to a different tunnel.
#[test]
fn helper_and_tunnel_have_distinct_image_rules() {
    let w = worker(&[
        ("CASHPILOT_VERSION", " v1.64.0 "),
        ("CASHPILOT_HELPER_IMAGE", " registry.example:5000/x:1 "),
    ]);
    assert_eq!(w.helper_image(Some("own"), true).as_deref(), Some("own"));
    assert_eq!(
        w.helper_image(None, false).as_deref(),
        Some("registry.example:5000/x:1")
    );
    assert_eq!(
        w.containers.tunnel_image.unwrap(),
        format!("drumsergio/cashpilot-tunnel:{VERSION}")
    );
    let w = worker(&[("CASHPILOT_HELPER_IMAGE", "a/UPPER")]);
    assert_eq!(w.helper_image(None, false), None);
    assert_eq!(
        w.helper_image(None, true),
        Some(format!("drumsergio/cashpilot-worker:{VERSION}"))
    );
    for tag in ["latest", "STABLE", "main", "edge", "master", ""] {
        assert!(
            worker(&[("CASHPILOT_TUNNEL_IMAGE", &format!("repo/tunnel:{tag}"))])
                .containers
                .tunnel_image
                .is_err()
        );
    }
    assert!(
        worker(&[("CASHPILOT_TUNNEL_IMAGE", "registry.example:5000/tunnel")])
            .containers
            .tunnel_image
            .is_err()
    );
    for image in [
        format!("example/tunnel@sha256:{}", "a".repeat(64)),
        "example/tunnel:1.64.0".to_owned(),
    ] {
        assert_eq!(
            worker(&[("CASHPILOT_TUNNEL_IMAGE", &image)])
                .containers
                .tunnel_image
                .unwrap(),
            image
        );
    }
}

// tests/test_worker_api_coverage.py and test_socket_proxy.py.
#[test]
fn volume_roots_need_both_lexical_and_resolved_checks() {
    let c = worker(&[
        ("DOCKER_HOST", " unix:///run/cashpilot-docker/docker.sock "),
        ("CASHPILOT_PROXY_POLICY", " test "),
        ("CASHPILOT_COMPOSE_DIR", "/project/"),
        (
            "CASHPILOT_PROXY_BIND_MOUNTS",
            "/mnt/user/service/, /srv/app/storage ,relative",
        ),
        (
            "CASHPILOT_ALLOWED_VOLUME_ROOTS",
            "/:/mnt:/mnt/user:/var/run:/etc/app/data:relative:/srv/a/link:/data/a/b:/missing",
        ),
    ])
    .containers;
    assert!(c.proxied() && c.local_endpoint());
    assert_eq!(c.mounts.proxy_bind_mounts, ["/mnt/user/service"]);
    assert_eq!(c.mounts.proxy_bind_roots, ["/project", "/mnt/user/service"]);
    assert!(c.mounts.allowed_volume_roots(|_| None).is_empty());
    let allowed = c.mounts.allowed_volume_roots(|path| match path {
        "/etc/app/data" => Some("/private/etc/app/data".into()),
        "/srv/a/link" => Some("/run/docker.sock".into()),
        "/missing" => None,
        _ => Some(path.to_owned()),
    });
    assert_eq!(
        allowed,
        BTreeSet::from([
            String::from("/mnt/user/service"),
            String::from("/srv/app/storage"),
            String::from("/data/a/b")
        ])
    );
    for host in ["ssh://user@box", "tcp://10.0.0.2:2376"] {
        let c = worker(&[("DOCKER_HOST", host)]).containers;
        assert_eq!(c.docker_host, host);
        assert!(!c.local_endpoint());
    }
}

#[test]
fn worker_paths_are_posix_even_when_the_client_is_on_windows() {
    let config = worker(&[(
        "CASHPILOT_ALLOWED_VOLUME_ROOTS",
        "/mnt/user/first:/srv/app/second:/data/app/third:/tmp/app/fourth:/media/app/fifth:/mnt/../etc/app",
    )]);
    let roots = config.containers.mounts.allowed_volume_roots(|path| {
        Some(
            match path {
                "/mnt/user/first" => r"C:\data\example",
                "/srv/app/second" => r"\data\app\example",
                "/data/app/third" => "/data/app/../example",
                "/tmp/app/fourth" => "relative/app/example",
                "/media/app/fifth" => "/media//app/./fifth/",
                _ => "/private/etc/app",
            }
            .into(),
        )
    });
    assert_eq!(roots, BTreeSet::from(["/media/app/fifth".to_owned()]));
}

// tests/test_miner_read.py. Failure details carry one-based positions only.
#[test]
fn miners_deduplicate_and_preserve_good_entries() {
    let raw = concat!(
        " axeos://192.168.1.50, cgminer://10.0.0.7:4028, axeos://[fd25::aa]:8080,",
        "axeos://[::ffff:192.168.1.50]:80,cgminer://unit.local.,bad,axeos://127.0.0.1"
    );
    let m = worker(&[("CASHPILOT_MINERS", raw)]).miners;
    assert_eq!(m.targets.len(), 4);
    assert_eq!(m.targets[0].port, 80);
    assert_eq!(m.targets[2].url, "axeos://[fd25::aa]:8080");
    assert_eq!(m.targets[3].port, 4028);
    assert_eq!(
        m.errors,
        [MinerError::Malformed(6), MinerError::AddressNotAllowed(7)]
    );
    for raw in [
        "axeos://host:0",
        "cgminer://unit.local..",
        "axeos://host:65536",
        "axeos://host?",
        "axeos://host/",
        "axeos://[fd00::1]junk:80",
        "axeos://name@host",
    ] {
        assert_eq!(
            worker(&[("CASHPILOT_MINERS", raw)]).miners.errors,
            [MinerError::Malformed(1)]
        );
    }
    let raw = ["axeos://box"; 65].join(",");
    assert_eq!(
        worker(&[("CASHPILOT_MINERS", &raw)]).miners.errors,
        [MinerError::TooMany]
    );
}

// Debug output never shows a value. A URL may carry a user name, a password,
// a query and a fragment (§3.4); messages hide the user name and password.
#[test]
fn diagnostics_omit_injected_values() {
    let w = worker(&[
        ("CASHPILOT_WORKER_NAME", "marker"),
        ("CASHPILOT_MINERS", "axeos://marker"),
        ("CASHPILOT_CONTAINER_NETWORK", "marker"),
    ]);
    let s = server(&[("CASHPILOT_HOSTNAME_PREFIX", "marker")]);
    assert!(!format!("{w:?} {:?} {:?} {s:?}", w.miners, w.containers).contains("marker"));
    for raw in [
        "https://marker:pw@example",
        "https://example/?query",
        "https://example/#fragment",
    ] {
        let w = worker(&[("CASHPILOT_UI_URL", raw)]);
        assert_eq!(w.ui_url.as_deref(), Some(raw));
    }
    let read = WorkerSettings::read(
        &Env::from_pairs([("CASHPILOT_UI_URL", "ftp://marker:secret@example")]),
        "node",
    );
    let text: Vec<_> = read.findings.iter().map(|f| f.message.as_str()).collect();
    assert_eq!(read.findings.len(), 1, "{text:?}");
    assert!(
        text[0].starts_with("CASHPILOT_UI_URL: expected "),
        "{text:?}"
    );
    assert!(
        !text[0].contains("marker") && !text[0].contains("secret"),
        "{text:?}"
    );
    assert_eq!(
        Redacted("https://user:pw@host/p?q#f").to_string(),
        "https://***@host/p?***#***"
    );
    assert_eq!(Redacted("not a url @ all").to_string(), HIDDEN_URL);
}

// Review item 6: a list that skips bad entries says so, entry by entry.
#[test]
fn skipped_list_entries_are_reported() {
    let warned = |pairs: &[(&str, &str)]| -> Vec<String> {
        WorkerSettings::read(&Env::from_pairs(pairs.iter().copied()), "node")
            .findings
            .into_iter()
            .filter(|f| f.level == Level::Warn)
            .map(|f| f.message.to_string())
            .collect()
    };
    let exits = warned(&[(
        "CASHPILOT_FENCE_EXITS",
        "1.1.1.1,10.0.0.1,bad_name!,a.example,A.EXAMPLE.",
    )]);
    assert_eq!(
        exits,
        [
            "CASHPILOT_FENCE_EXITS: expected a public IPv4 address or a DNS name, got \"10.0.0.1\" (from the environment); that entry is skipped",
            "CASHPILOT_FENCE_EXITS: expected a public IPv4 address or a DNS name, got \"bad_name!\" (from the environment); that entry is skipped",
        ]
    );
    let mounts = warned(&[(
        "CASHPILOT_PROXY_BIND_MOUNTS",
        "/mnt/user/a,relative,, /mnt/user/b",
    )]);
    assert_eq!(mounts.len(), 2, "{mounts:?}");
    assert!(mounts[0].contains("got \"relative\""), "{mounts:?}");
    assert!(mounts[1].contains("got \" /mnt/user/b\""), "{mounts:?}");
    let roots = warned(&[(
        "CASHPILOT_ALLOWED_VOLUME_ROOTS",
        "/mnt/user/a:relative:/etc/app:",
    )]);
    assert_eq!(roots.len(), 2, "{roots:?}");
    let pairs = warned(&[(
        "CASHPILOT_MIGRATE_COMPOSE_VOLUMES",
        "a=b, =z,skip, old = new ",
    )]);
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    // Good lists stay quiet.
    assert!(
        warned(&[
            ("CASHPILOT_FENCE_EXITS", "1.1.1.1,a.example"),
            ("CASHPILOT_PROXY_BIND_MOUNTS", "/mnt/user/a,/srv/b/"),
            ("CASHPILOT_ALLOWED_VOLUME_ROOTS", "/mnt/user/a:/srv/b"),
            ("CASHPILOT_MIGRATE_COMPOSE_VOLUMES", "a=b,c=d"),
        ])
        .is_empty()
    );
}

// Review item 3: debug output of the environment snapshot never shows a value.
#[test]
fn the_environment_snapshot_never_prints_a_value() {
    let env = Env::from_pairs([
        ("CASHPILOT_API_KEY", "hunter2"),
        ("HTTP_PROXY", "http://user:hunter2@proxy"),
    ]);
    for shown in [format!("{env:?}"), format!("{env:#?}")] {
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("CASHPILOT_API_KEY"), "{shown}");
    }
}

#[test]
fn cashpilot_log_parses_level_and_json_format() {
    use cashpilot_config::{LogConfig, LogFormat, LogLevel};

    let default_server = ServerSettings::read(&Env::default()).into_result().unwrap();
    assert_eq!(default_server.common.log, LogConfig::default());

    let loaded = ServerSettings::read(&Env::from_pairs([("CASHPILOT_LOG", "debug,json")]));
    assert!(loaded.findings.is_empty(), "{:?}", loaded.findings);
    let settings = loaded.into_result().unwrap();
    assert_eq!(settings.common.log.level, LogLevel::Debug);
    assert_eq!(settings.common.log.format, LogFormat::Json);

    let worker = WorkerSettings::read(&Env::from_pairs([("CASHPILOT_LOG", "WARN")]), "box");
    assert!(worker.findings.is_empty(), "{:?}", worker.findings);
    let worker = worker.into_result().unwrap();
    assert_eq!(worker.common.log.level, LogLevel::Warn);
    assert_eq!(worker.common.log.format, LogFormat::Text);

    let bad = ServerSettings::read(&Env::from_pairs([("CASHPILOT_LOG", "verbose,xml")]));
    assert!(!bad.findings.is_empty());
    assert!(bad.refusals.is_empty());
    assert_eq!(bad.into_result().unwrap().common.log, LogConfig::default());
}

// A typing error in the dashboard's key must not leave the box unpinned without a word.
#[test]
fn a_bad_dashboard_key_refuses_and_a_bad_fleet_address_warns() {
    let id = "5A".repeat(32);
    let good = worker(&[
        ("CASHPILOT_UI_KEY", &format!(" {id}\n")),
        ("CASHPILOT_UI_FLEET_URL", "https://192.168.1.10:8443"),
    ]);
    assert_eq!(good.ui_key, Some(id.to_lowercase()));
    assert_eq!(
        good.ui_fleet_url.as_deref(),
        Some("https://192.168.1.10:8443")
    );
    assert_eq!(worker(&[("CASHPILOT_UI_KEY", "")]).ui_key, None);

    for bad in [&id[..63], &format!("{id}0"), &format!("{}g", &id[..63])] {
        let loaded = WorkerSettings::read(&Env::from_pairs([("CASHPILOT_UI_KEY", bad)]), "box");
        assert!(!loaded.refusals.is_empty(), "{bad:?}");
        assert!(loaded.into_result().is_err());
    }
    // The block of the Fleet page with its placeholder still in it, and a plain address.
    for bad in ["https://<this host>:8443", "http://192.168.1.10:8443"] {
        let env = Env::from_pairs([("CASHPILOT_UI_FLEET_URL", bad)]);
        let loaded = WorkerSettings::read(&env, "box");
        assert!(!loaded.findings.is_empty(), "{bad:?}");
        assert_eq!(loaded.into_result().unwrap().ui_fleet_url, None);
    }
}
