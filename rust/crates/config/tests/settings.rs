//! Offline cases from CashPilot c3c833f4. All inputs here are synthetic.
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

// tests/test_configuration_reference.py and compat/install/reference.yml.
// A lookup for any extra key (even one with no value) must fail this test.
#[test]
fn each_role_requests_only_its_public_keys() {
    let common = "DATA_DIR DRIFT_WARNINGS FLEET_DIR VERSION";
    let expected = |options: &str, extra: &[&str]| -> BTreeSet<String> {
        common
            .split_whitespace()
            .chain(options.split_whitespace())
            .map(|name| format!("CASHPILOT_{name}"))
            .chain(extra.iter().map(|s| s.to_string()))
            .collect()
    };
    let mut keys = BTreeSet::new();
    ServerSettings::parse(|key| {
        keys.insert(key.to_owned());
        (key == "CASHPILOT_CAPTCHA_PROVIDER").then_some("hcaptcha")
    })
    .unwrap();
    assert_eq!(
        keys,
        expected(
            "ACCEPT_UNREADABLE_CREDENTIALS ACTIVITY_ASN_URL ALLOW_EPHEMERAL_KEY
        BASE_PATH_PROXIES BASE_URL CAPTCHA_PROVIDER COLLECT_INTERVAL COLLECT_TIMEOUT
        ENCRYPTION_KEY_FILE FLEET_PORT HOSTNAME_PREFIX IP_CHECKS METRICS_ENABLED SECURE_COOKIE
        SESSION_EPOCH TRUSTED_PROXY UPDATE_CHECK WORKER_ALLOWED_HOSTS WORKER_ALLOW_METADATA
        WORKER_URL_POLICY",
            &["SSL_CERT_DIR", "SSL_CERT_FILE", "TZ"]
        )
    );
    keys.clear();
    WorkerSettings::parse("node", |key| {
        keys.insert(key.to_owned());
        None
    })
    .unwrap();
    assert_eq!(
        keys,
        expected(
            "ALLOWED_VOLUME_ROOTS COMPOSE_DIR CONTAINER_DNS CONTAINER_NETWORK
        CONTAINER_RUNTIME CONTAINER_RUNTIME_OVERRIDES EARNER_SECRETS EGRESS_DETECT EGRESS_IP
        EGRESS_IP_URL FENCE_BACKEND FENCE_EXITS HELPER_IMAGE ISOLATION MINERS PIDS_LIMIT PORT
        PROXIED_ONLY PROXY_BIND_MOUNTS PROXY_POLICY SECURE_VM_OF SHIM_BINARY TUNNEL_IMAGE UI_URL
        UPGRADE_MODE WORKER_NAME WORKER_NETWORK WORKER_URL",
            &["DOCKER_HOST"]
        )
    );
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
        assert_eq!(common.version, "dev");
        assert!(common.drift_warnings);
    }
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
        s.activity_asn_url,
        "https://iptoasn.com/data/ip2asn-combined.tsv.gz"
    );
    assert_eq!(w.name, "node");
    assert!(w.ui_url.is_empty());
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
    assert!(w.containers.tunnel_image.is_err());
    assert!(matches!(w.egress, Egress::Detect(ref urls) if urls.len() == 3));
}

#[test]
fn explicit_empty_values_and_paths() {
    let s = server(&[
        ("CASHPILOT_DATA_DIR", ""),
        ("CASHPILOT_HOSTNAME_PREFIX", ""),
        ("CASHPILOT_ACTIVITY_ASN_URL", "  "),
        ("CASHPILOT_ENCRYPTION_KEY_FILE", " /external/key "),
        ("CASHPILOT_FLEET_DIR", "relative"),
        ("CASHPILOT_VERSION", " "),
        ("SSL_CERT_DIR", ""),
        ("TZ", " UTC "),
    ]);
    assert_eq!(s.common.data_dir, Path::new("."));
    assert_eq!(s.database_path(), Path::new("cashpilot.db"));
    assert_eq!(s.common.fleet_dir, Path::new("relative"));
    assert_eq!(
        s.encryption_key_file.as_deref(),
        Some(Path::new("/external/key"))
    );
    assert_eq!(s.ssl_cert_dir, Some(PathBuf::new()));
    assert_eq!(s.timezone, None);
    assert_eq!(s.common.version, "dev");
    assert!(s.hostname_prefix.is_empty() && s.activity_asn_url.is_empty());
    let w = worker(&[
        ("CASHPILOT_WORKER_NAME", ""),
        ("CASHPILOT_CONTAINER_DNS", " , "),
        ("CASHPILOT_SHIM_BINARY", ""),
    ]);
    assert_eq!(w.name, "");
    assert_eq!(w.shim_binary, Path::new("."));
    assert!(w.containers.dns(Some("bridge")).unwrap().is_none());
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
    assert_eq!(w.advertised_port, 70000);
    assert_eq!(w.advertised_url("10.0.0.1"), "http://box:9090/");
    assert_eq!(
        WorkerSettings::parse("node", |k| (k == "CASHPILOT_PORT").then_some(""))
            .unwrap_err()
            .key,
        "CASHPILOT_PORT"
    );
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
        assert!(!format!("{err:?} {err}").contains("invalid-input"));
    }
}

// app/auth.py, app/metrics.py, app/worker_proxy.py, app/database.py and tests/test_main_routes.py.
#[test]
fn different_switches_keep_their_own_aliases_and_whitespace_rules() {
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
        assert_eq!(s.metrics_enabled, matches!(raw, "1" | "TRUE" | "Yes"));
        assert_eq!(s.worker_allow_metadata, matches!(raw, "TRUE" | " true "));
        assert_eq!(s.trusted_proxy, truthy);
        assert_eq!(s.allow_ephemeral_key, truthy);
        assert_eq!(s.accept_unreadable_credentials, truthy);
        assert_eq!(
            s.use_secure_cookie(None),
            matches!(raw, "1" | "TRUE" | "Yes" | "on")
        );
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
        assert_eq!(
            s.use_secure_cookie(None),
            matches!(raw, " NO " | "" | "unknown")
        );
        assert_eq!(s.update_check, matches!(raw, "" | "unknown"));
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
            "172.30.32.2,10.1.2.3/8,bad,fd00::1/64",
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
        ["172.30.32.2/32", "10.0.0.0/8", "fd00::/64"]
    );
    assert!(s.strict_worker_urls);
    assert_eq!(s.worker_allowed_hosts.suffixes, ["lan"]);
    assert_eq!(s.worker_allowed_hosts.exact.len(), 1);
    assert!(s.worker_allowed_hosts.exact.contains("box"));
    assert_eq!(
        s.worker_allowed_hosts.networks[0].to_string(),
        "192.168.1.0/24"
    );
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
            !matches!(raw, "" | " Managed ")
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

// tests/test_egress.py and app/worker_api.py::_detect_egress_ip.
#[test]
fn egress_override_precedes_the_custom_endpoint() {
    let w = WorkerSettings::parse("node", |key| {
        assert_ne!(key, "CASHPILOT_EGRESS_IP_URL");
        (key == "CASHPILOT_EGRESS_IP").then_some(" ::ffff:1.1.1.1 ")
    })
    .unwrap();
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

// tests/test_proxy_tunnel.py and test_socket_proxy.py.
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
        "drumsergio/cashpilot-tunnel:1.64.0"
    );
    let w = worker(&[("CASHPILOT_HELPER_IMAGE", "a/UPPER")]);
    assert_eq!(w.helper_image(None, false), None);
    assert_eq!(
        w.helper_image(None, true).as_deref(),
        Some("drumsergio/cashpilot-worker:dev")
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
    let digest = format!("example/tunnel@sha256:{}", "a".repeat(64));
    assert_eq!(
        worker(&[("CASHPILOT_TUNNEL_IMAGE", &digest)])
            .containers
            .tunnel_image
            .unwrap(),
        digest
    );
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
    assert_eq!(c.proxy_policy, "test");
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
        "https://marker@example",
        "https://example/?marker",
        "https://example/#marker",
    ] {
        let err = WorkerSettings::parse("node", |k| (k == "CASHPILOT_UI_URL").then_some(raw))
            .unwrap_err();
        assert_eq!(err.key, "CASHPILOT_UI_URL");
        assert!(!format!("{err} {err:?}").contains("marker"));
    }
}
