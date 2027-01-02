use std::collections::BTreeMap;

use cashpilot_tunnel_spec::{
    INNER_DNS, SECRET_DIR, SidecarSpec, TunnelImageError, earner_name, gate_name, hostname_for,
    proxy_auth, public_ip, redact, secret_files_with_ip, shared_label, shared_tunnel_name,
    sidecar_create_body, tar::secret_tar, ts_hostname, tunnel_image, tunnel_name, wireguard,
    with_digest,
};
use serde_json::{Value, json};

#[test]
fn tunnel_image_rules() {
    assert_eq!(
        tunnel_image(Some("myreg/tunnel:3.7.0"), "dev").unwrap(),
        "myreg/tunnel:3.7.0"
    );
    assert_eq!(
        tunnel_image(Some("myreg/tunnel@sha256:abc123"), "dev").unwrap(),
        "myreg/tunnel@sha256:abc123"
    );
    assert!(matches!(
        tunnel_image(Some("myreg/tunnel:latest"), "3.7.0"),
        Err(TunnelImageError::FloatingOverride(_))
    ));
    assert!(matches!(
        tunnel_image(Some("myreg/tunnel"), "3.7.0"),
        Err(TunnelImageError::FloatingOverride(_))
    ));
    assert!(matches!(
        tunnel_image(None, "dev"),
        Err(TunnelImageError::DevelopmentBuild)
    ));
    assert!(matches!(
        tunnel_image(None, "latest"),
        Err(TunnelImageError::DevelopmentBuild)
    ));
    assert_eq!(
        tunnel_image(None, "v3.9.1").unwrap(),
        "drumsergio/cashpilot-tunnel:3.9.1"
    );
}

#[test]
fn naming_matches_3x() {
    assert_eq!(tunnel_name("honeygain", 7), "cashpilot-tunnel-honeygain-p7");
    assert_eq!(shared_tunnel_name(7, None), "cashpilot-tunnel-p7");
    assert_eq!(
        shared_tunnel_name(7, Some("honeygain")),
        "cashpilot-tunnel-p7-honeygain"
    );
    assert_eq!(
        shared_tunnel_name(7, Some("mysterium.own")),
        "cashpilot-tunnel-p7-mysterium.own"
    );
    assert_eq!(shared_label(7, None), "p7");
    assert_eq!(shared_label(7, Some("honeygain")), "honeygain-p7");
    assert_eq!(earner_name("honeygain", 7), "cashpilot-honeygain-p7");
    assert_eq!(
        gate_name("abcdef012345"),
        "cashpilot-tunnel-gate-abcdef012345"
    );
    assert_eq!(hostname_for("cashpilot-tunnel-p7"), "tunnel-p7");
    assert_eq!(
        ts_hostname("mysterium.own-p7"),
        "cashpilot-mysterium-own-p7"
    );
}

#[test]
fn redact_special_and_percent_encoded_secrets() {
    let raw_secret = "p@ss/w:o?r#d%20+ñ!";
    let auth = proxy_auth("user:1", raw_secret);
    assert_eq!(auth, "user%3A1:p%40ss%2Fw%3Ao%3Fr%23d%2520%2B%C3%B1%21@");
    let secrets = vec![raw_secret.to_owned(), "user:1".to_owned()];

    let msg = format!(
        "failed socks5://{auth}1.2.3.4:1080 raw={raw_secret} enc={}",
        cashpilot_tunnel_spec::percent_encode_strict(raw_secret)
    );
    let cleaned = redact::redact(&msg, &secrets);
    assert!(
        !cleaned.contains(raw_secret),
        "raw secret leaked: {cleaned}"
    );
    assert!(
        !cleaned.contains(&cashpilot_tunnel_spec::percent_encode_strict(raw_secret)),
        "encoded secret leaked: {cleaned}"
    );
    assert!(!cleaned.contains("user:1"), "raw user leaked: {cleaned}");
    assert!(
        !cleaned.contains("user%3A1"),
        "encoded user leaked: {cleaned}"
    );
    assert!(
        cleaned.contains("socks5://1.2.3.4:1080"),
        "url host lost: {cleaned}"
    );
}

#[test]
fn settings_digest_matches_3x_python_json_dumps() {
    // Python: hashlib.sha256(json.dumps({"a": "1", "b": "ñ"}, sort_keys=True).encode()).hexdigest()
    // json.dumps({"a": "1", "b": "ñ"}, sort_keys=True) == '{"a": "1", "b": "\\u00f1"}'
    let mut files = BTreeMap::new();
    files.insert("a".into(), "1".into());
    files.insert("b".into(), "ñ".into());
    files.insert("own_ip".into(), "1.2.3.4".into());
    files.insert("proxy_ip".into(), "5.6.7.8".into());
    files.insert("empty".into(), String::new());
    let out = with_digest(&files);
    // SHA-256 of '{"a": "1", "b": "\\u00f1"}'
    let expected = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(br#"{"a": "1", "b": "\u00f1"}"#))
    };
    assert_eq!(out["settings"], expected);

    // Changing own_ip or proxy_ip must not change settings digest.
    files.insert("own_ip".into(), "9.9.9.9".into());
    files.insert("proxy_ip".into(), "8.8.8.8".into());
    assert_eq!(with_digest(&files)["settings"], expected);
}

#[test]
fn wireguard_parse_and_setconf_parity() {
    let priv_key = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
    let pub_key = "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";
    let psk = "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=";
    let conf = format!(
        "[Interface]\nPrivateKey = {priv_key}\nAddress = 10.64.0.2/32, fc00::2/128\nDNS = 10.64.0.1\nMTU = 1380\n\n[Peer]\nPublicKey = {pub_key}\nPresharedKey = {psk}\nEndpoint = vpn.example.com:51820\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 30\n"
    );
    let wg = wireguard::parse_wireguard(&conf).expect("valid wg conf");
    assert_eq!(wg.address, "10.64.0.2/32");
    assert_eq!(wg.dns, "10.64.0.1");
    assert_eq!(wg.mtu, 1380);
    assert_eq!(wg.endpoint_host, "vpn.example.com");
    assert_eq!(wg.endpoint_port, 51820);
    assert_eq!(wg.keepalive, 30);

    let setconf = wg.setconf();
    assert!(!setconf.contains("Endpoint"));
    assert!(setconf.contains(&format!("PrivateKey = {priv_key}")));
    assert!(setconf.contains(&format!("PublicKey = {pub_key}")));
    assert!(setconf.contains(&format!("PresharedKey = {psk}")));
    assert!(setconf.contains("AllowedIPs = 0.0.0.0/0, ::/0"));
    assert!(setconf.contains("PersistentKeepalive = 30"));

    // Hook refusal never leaks key value
    let bad = format!(
        "[Interface]\nPrivateKey = {priv_key}\nPostUp = echo hi\n[Peer]\nPublicKey = {pub_key}\nEndpoint = 1.2.3.4:51820\nAllowedIPs = 0.0.0.0/0\n"
    );
    let err = wireguard::parse_wireguard(&bad).unwrap_err();
    assert_eq!(err.code, "runs_command");
    assert_eq!(err.params["key"], "PostUp");

    // Redaction extracts keys even from malformed config
    let secrets = wireguard::secret_values(&bad);
    assert!(secrets.contains(&priv_key.to_owned()));
}

#[test]
fn secret_tar_mode_and_owner() {
    let mut files = BTreeMap::new();
    files.insert("kind".into(), "socks5".into());
    files.insert("proxy_auth".into(), "u:p@".into());
    let archive = secret_tar(&files, 1_700_000_000);
    assert_eq!(archive.len() % 512, 0);
    // First header: "kind"
    assert!(archive[..4] == *b"kind");
    assert_eq!(&archive[100..107], b"0000400");
    assert_eq!(&archive[108..115], b"0000000");
    assert_eq!(&archive[116..123], b"0000000");
    assert_eq!(archive[156], b'0');
    assert_eq!(&archive[257..263], b"ustar\0");
    assert_eq!(&archive[512..518], b"socks5");
}

#[test]
fn sidecar_create_body_has_no_secrets_and_hardening() {
    let body = sidecar_create_body(&SidecarSpec {
        image: "drumsergio/cashpilot-tunnel:3.9.0",
        slug: "proxy-tunnel",
        proxy_id: Some(7),
        network: Some("cashpilot-isolated"),
        dns: Some(&[INNER_DNS.to_owned()]),
        hostname: "tunnel-p7",
        tunnel_for: None,
        gate_tag: None,
        gate_of: None,
        isolated_inner: false,
    });
    assert_eq!(body["HostConfig"]["CapDrop"], json!(["ALL"]));
    assert_eq!(body["HostConfig"]["CapAdd"], json!(["NET_ADMIN"]));
    assert_eq!(body["HostConfig"]["Privileged"], json!(false));
    assert_eq!(
        body["HostConfig"]["SecurityOpt"],
        json!(["no-new-privileges:true"])
    );
    assert_eq!(body["HostConfig"]["PidsLimit"], json!(64));
    assert_eq!(body["HostConfig"]["ReadonlyRootfs"], json!(true));
    assert_eq!(
        body["HostConfig"]["Mounts"],
        json!([{"Target": SECRET_DIR, "Type": "volume"}])
    );
    assert_eq!(body["HostConfig"]["RestartPolicy"]["Name"], json!("no"));
    assert_eq!(body["HostConfig"]["Init"], json!(true));
    assert_eq!(
        body["HostConfig"]["Sysctls"]["net.ipv6.conf.all.disable_ipv6"],
        json!("1")
    );
    assert_eq!(
        body["HostConfig"]["Sysctls"]["net.ipv4.conf.all.route_localnet"],
        json!("1")
    );
}

#[test]
fn public_ip_filters_private_cgnat_and_translation() {
    assert_eq!(public_ip(Some("8.8.8.8")), Some("8.8.8.8".into()));
    assert_eq!(public_ip(Some("::ffff:8.8.8.8")), Some("8.8.8.8".into()));
    assert_eq!(public_ip(Some("::8.8.8.8")), Some("8.8.8.8".into()));
    assert_eq!(public_ip(Some("192.168.1.1")), None);
    assert_eq!(public_ip(Some("::ffff:192.168.1.1")), None);
    assert_eq!(public_ip(Some("100.64.0.1")), None);
    assert_eq!(public_ip(Some("64:ff9b::8.8.8.8")), None);
    assert_eq!(public_ip(Some("2002:0808:0808::1")), None);
    assert_eq!(public_ip(Some("fec0::1")), None);
    assert_eq!(public_ip(Some("2001:40::1")), None);
    assert_eq!(public_ip(Some("2001:41::1")), None);
    assert_eq!(public_ip(Some("2001:1ff::1")), None);
    assert_eq!(public_ip(Some("2001:20::1")), Some("2001:20::1".into()));
    assert_eq!(public_ip(Some("2001:3f::1")), Some("2001:3f::1".into()));
    assert_eq!(public_ip(Some("2001:200::1")), Some("2001:200::1".into()));
    assert_eq!(
        public_ip(Some("2606:4700:4700::1111")),
        Some("2606:4700:4700::1111".into())
    );
}

#[test]
fn secret_files_for_all_kinds() {
    let socks = json!({"kind": "socks5", "host": "proxy.example", "port": 1080, "username": "u", "password": "p"});
    let files = secret_files_with_ip(
        socks.as_object().unwrap(),
        Some("1.2.3.4"),
        "p7",
        Some("5.6.7.8"),
    )
    .unwrap();
    assert_eq!(files["kind"], "socks5");
    assert_eq!(files["proxy_scheme"], "socks5");
    assert_eq!(files["proxy_ip"], "5.6.7.8");
    assert_eq!(files["proxy_auth"], "u:p@");
    assert_eq!(files["settings"].len(), 64);

    let ts = json!({"kind": "tailscale", "auth_key": "tskey-abc", "exit_node": "100.64.0.5", "login_server": "https://hs.example"});
    let files = secret_files_with_ip(ts.as_object().unwrap(), None, "p7", None).unwrap();
    assert_eq!(files["kind"], "tailscale");
    assert_eq!(files["hostname"], "cashpilot-p7");
    assert_eq!(files["login_server"], "https://hs.example");
}

/// The tunnel reads the keys from its own files: `wg setconf` takes nothing but keys, and the
/// server's address is a file of its own, so a server that moves is followed.
#[test]
fn a_wireguard_tunnel_gets_its_files_and_every_private_key_is_masked() {
    let [private, public, shared] = [1u8, 2, 3].map(|n| {
        let pair = ["AQEB", "AgIC", "AwMD"][usize::from(n) - 1];
        format!("{}{}=", pair.repeat(10), &pair[..3])
    });
    let config = format!(
        "[Interface]\nPrivateKey = {private}\nAddress = 10.64.12.7/32\nDNS = 10.64.0.1\n\
         [Peer]\nPublicKey = {public}\nPresharedKey = {shared}\nAllowedIPs = 0.0.0.0/0, ::/0\n\
         Endpoint = vpn.example.net:51820\n"
    );
    let proxy = json!({"kind": "wireguard", "wg_config": config});
    let proxy = proxy.as_object().unwrap();
    let files =
        secret_files_with_ip(proxy, Some("198.51.100.4"), "p7", Some("203.0.113.9")).unwrap();
    for (name, value) in [
        ("kind", "wireguard"),
        ("own_ip", "198.51.100.4"),
        ("proxy_host", "vpn.example.net"),
        ("proxy_ip", "203.0.113.9"),
        ("proxy_port", "51820"),
        ("wg_peer_pub", public.as_str()),
        ("wg_address", "10.64.12.7/32"),
        ("wg_mtu", "1420"),
        ("wg_dns", "10.64.0.1"),
    ] {
        assert_eq!(files[name], value, "{name}");
    }
    let conf = &files["wg_conf"];
    assert!(conf.contains(&private) && conf.contains(&shared));
    for gone in ["Address", "DNS", "Endpoint", "vpn.example.net"] {
        assert!(!conf.contains(gone), "{gone}");
    }

    // Each key on its own, not only the whole file: an error can quote one line of it.
    let from_proxy = redact::proxy_secret_values(proxy);
    assert!(from_proxy.contains(&config));
    for secrets in [from_proxy, redact::file_secrets(&files)] {
        let line = format!("bad line: {private} {shared} {public}");
        assert_eq!(
            redact::redact(&line, &secrets),
            format!("bad line: *** *** {public}")
        );
    }
    assert!(wireguard::secret_values("").is_empty());
    let socks = BTreeMap::from([("kind".to_owned(), "socks5".to_owned())]);
    assert!(redact::file_secrets(&socks).is_empty());
}

#[test]
fn wireguard_partial_allowed_ips_refused_with_valid_key() {
    let pub_key = format!("{}A=", "B".repeat(42));
    let partial = format!(
        "[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.64.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = {pub_key}\nEndpoint = 8.8.8.8:51820\nAllowedIPs = 10.0.0.0/8\n"
    );
    let err = cashpilot_tunnel_spec::wireguard::parse_wireguard(&partial)
        .expect_err("partial AllowedIPs must be refused");
    assert_eq!(err.code, "not_full_tunnel");
}

/// The server tests its own reader against the same files.
#[test]
fn every_wireguard_file_is_read_or_refused_with_its_reason() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/wireguard_files.json")).unwrap();
    let file = cases["file"].as_str().unwrap();
    let edited = |case: &Value| {
        let old = case["replace"].as_str().unwrap();
        assert_eq!(file.matches(old).count(), 1, "{old}");
        file.replace(old, case["with"].as_str().unwrap())
    };
    for case in cases["accepted"].as_array().unwrap() {
        let text = edited(case);
        for text in [format!("\u{feff}{}", text.replace('\n', "\r\n")), text] {
            let wg = wireguard::parse_wireguard(&text).unwrap();
            assert_eq!(wg.summary(), case["summary"], "{text}");
            assert_eq!(json!(wg.keepalive), case["keepalive"], "{text}");
        }
    }
    for case in cases["refused"].as_array().unwrap() {
        let err = wireguard::parse_wireguard(&edited(case)).unwrap_err();
        let wanted = (case["code"].as_str().unwrap(), &case["params"]);
        assert_eq!((err.code, &err.params), wanted, "{}", case["with"]);
    }
    for (text, code) in [
        (String::new(), "empty"),
        ("   \n".into(), "empty"),
        (file.split("[Peer]").next().unwrap().into(), "one_peer"),
        (
            format!("{file}{}", "#".repeat(wireguard::MAX_BYTES)),
            "too_long",
        ),
    ] {
        assert_eq!(wireguard::parse_wireguard(&text).unwrap_err().code, code);
    }
    let plain = file.replace(
        "PresharedKey = AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=\n",
        "",
    );
    let setconf = wireguard::parse_wireguard(&plain).unwrap().setconf();
    assert!(!setconf.contains("PresharedKey"), "{setconf}");
}
