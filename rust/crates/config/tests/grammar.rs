//! The §3.4 grammar and fallback table, and matrix row 6 of §5.3: a bad
//! value refuses only where 3.x crashed, and otherwise warns and falls back.
use cashpilot_config::{
    Env, Isolation, Level,
    check::{self, Report},
    schema::{self, Invalid, Type},
};
use std::fs;

struct Box_ {
    dir: tempfile::TempDir,
}

impl Box_ {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("data")).unwrap();
        fs::create_dir(dir.path().join("fleet")).unwrap();
        Self { dir }
    }

    fn env(&self, pairs: &[(&str, &str)]) -> Env {
        let data = self.dir.path().join("data").display().to_string();
        let fleet = self.dir.path().join("fleet").display().to_string();
        let mut all = vec![
            ("CASHPILOT_DATA_DIR".to_owned(), data),
            ("CASHPILOT_FLEET_DIR".to_owned(), fleet),
        ];
        all.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Env::from_pairs(all)
    }
}

fn messages(report: &Report, level: Level) -> Vec<String> {
    report
        .findings
        .iter()
        .filter(|f| f.level == level)
        .map(|f| f.message.to_string())
        .collect()
}

#[test]
fn row_6_a_bad_worker_value_warns_and_falls_back() {
    let host = Box_::new();
    let (report, settings) = check::worker(
        &host.env(&[
            ("CASHPILOT_PIDS_LIMIT", "abc"),
            ("CASHPILOT_ISOLATION", "maybe"),
            ("CASHPILOT_UPGRADE_MODE", "  "),
        ]),
        "node",
    );
    let w = settings.expect("the worker still starts");
    assert_eq!(w.containers.pids_limit, 512);
    assert_eq!(w.isolation, Isolation::Auto);
    assert!(w.upgrade_locked);
    assert_eq!(report.exit_code(), 2);
    assert_eq!(
        messages(&report, Level::Warn),
        [
            "CASHPILOT_ISOLATION: expected auto, on or off, got \"maybe\" (from the environment); using auto",
            "CASHPILOT_PIDS_LIMIT: expected a whole number above 0, got \"abc\" (from the environment); using 512",
        ]
    );
    assert_eq!(
        messages(&report, Level::Meaning),
        ["CASHPILOT_UPGRADE_MODE=\"  \" still means locked, as in 3.x"]
    );
    // The start logs the warnings, not the meaning change.
    let logged: Vec<_> = report.startup_lines().map(|f| f.key.as_str()).collect();
    assert_eq!(logged, ["CASHPILOT_ISOLATION", "CASHPILOT_PIDS_LIMIT"]);
}

#[test]
fn row_6_a_bad_server_value_refuses_only_where_3x_crashed() {
    let host = Box_::new();
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_COLLECT_INTERVAL", "6o")]));
    assert!(settings.is_none());
    assert_eq!(report.exit_code(), 1);
    assert_eq!(
        messages(&report, Level::Refuse),
        [
            "CASHPILOT_COLLECT_INTERVAL: expected a whole number of minutes, got \"6o\" (from the environment)"
        ]
    );
    let (report, settings) = check::server(&host.env(&[
        ("CASHPILOT_METRICS_ENABLED", "on"),
        ("CASHPILOT_METRICS_TOKEN", "scrape-test"),
    ]));
    assert!(settings.expect("starts").metrics_enabled);
    assert_eq!(report.exit_code(), 2);
    assert_eq!(
        messages(&report, Level::Meaning),
        ["CASHPILOT_METRICS_ENABLED=\"on\" now means on; 3.x read it as off"]
    );
    assert_eq!(report.startup_lines().count(), 0);
}

// The refusing keys are exactly the ones 3.x crashed on (§3.4), and the key a
// worker pins: a typo there must not leave it on plain HTTP unnoticed.
#[test]
fn the_fallback_table_refuses_only_the_3x_crashes() {
    let refusing: Vec<_> = schema::keys()
        .iter()
        .filter(|k| !k.secret && k.invalid == Invalid::Refuse)
        .map(|k| k.name)
        .collect();
    assert_eq!(
        refusing,
        [
            "CASHPILOT_SESSION_EPOCH",
            "CASHPILOT_COLLECT_INTERVAL",
            "CASHPILOT_COLLECT_TIMEOUT",
            "CASHPILOT_CAPTCHA_PROVIDER",
            "CASHPILOT_PORT",
            "CASHPILOT_UI_KEY",
        ]
    );
    let host = Box_::new();
    for key in &refusing[..4] {
        let (report, settings) = check::server(&host.env(&[(key, "x")]));
        assert!(settings.is_none(), "{key}");
        assert_eq!(report.exit_code(), 1, "{key}");
    }
    let (report, settings) = check::worker(&host.env(&[("CASHPILOT_PORT", "x")]), "node");
    assert!(settings.is_none());
    assert_eq!(
        messages(&report, Level::Refuse),
        ["CASHPILOT_PORT: expected a whole number, got \"x\" (from the environment)"]
    );
    for (key, raw, fallback) in [
        ("CASHPILOT_ISOLATION", "maybe", "auto"),
        ("CASHPILOT_UPGRADE_MODE", "sometimes", "locked"),
        ("CASHPILOT_PIDS_LIMIT", "-1", "512"),
        (
            "CASHPILOT_HELPER_IMAGE",
            "Not/An/IMAGE",
            "the worker's own image",
        ),
    ] {
        let (report, settings) = check::worker(&host.env(&[(key, raw)]), "node");
        assert!(settings.is_some(), "{key}");
        let warned = messages(&report, Level::Warn);
        assert_eq!(warned.len(), 1, "{key}: {warned:?}");
        assert!(
            warned[0].ends_with(&format!("; using {fallback}")),
            "{warned:?}"
        );
    }
    let (_, w) = check::worker(
        &host.env(&[("CASHPILOT_HELPER_IMAGE", "Not/An/IMAGE")]),
        "node",
    );
    let w = w.unwrap();
    assert_eq!(
        w.helper_image(Some("own/image:1"), true).as_deref(),
        Some("own/image:1")
    );
    let (_, w) = check::worker(
        &host.env(&[("CASHPILOT_UPGRADE_MODE", "sometimes")]),
        "node",
    );
    assert!(w.unwrap().upgrade_locked);
}

// Every boolean key takes the same eight words, in any case and with spaces.
#[test]
fn every_boolean_reads_one_grammar() {
    let host = Box_::new();
    let booleans: Vec<_> = schema::keys()
        .iter()
        .filter(|k| k.ty == Type::Bool && k.current() && (k.role.server() || k.role.worker()))
        .collect();
    assert!(booleans.len() >= 9, "{}", booleans.len());
    for key in booleans {
        for raw in ["1", "0", " TRUE ", "false", "Yes", "no", "ON", " off"] {
            // Without a token, metrics that are on get their own warning.
            let env = host.env(&[(key.name, raw), ("CASHPILOT_METRICS_TOKEN", "scrape-test")]);
            let report = if key.role.server() {
                check::server(&env).0
            } else {
                check::worker(&env, "node").0
            };
            let bad: Vec<_> = report
                .findings
                .iter()
                .filter(|f| f.key == key.name && matches!(f.level, Level::Warn | Level::Refuse))
                .collect();
            assert!(bad.is_empty(), "{}={raw:?}: {bad:?}", key.name);
        }
    }
}

// Empty means unset for every key; only UPGRADE_MODE keeps spaces as a lock.
#[test]
fn an_empty_value_is_the_default_everywhere() {
    let host = Box_::new();
    for role in [check::Role::Server, check::Role::Worker] {
        // The named exceptions keep their 3.x meaning; tests/check.rs covers them.
        let keys: Vec<_> = schema::keys()
            .iter()
            .filter(|k| role.reads(k) && !k.name.ends_with("_DIR") && !k.empty_off)
            .collect();
        let empty: Vec<_> = keys.iter().map(|k| (k.name, "")).collect();
        let run = |pairs: &[(&str, &str)]| match role {
            check::Role::Server => check::server(&host.env(pairs)).0,
            check::Role::Worker => check::worker(&host.env(pairs), "node").0,
        };
        let blank = run(&empty);
        let unset = run(&[]);
        assert_eq!(blank.entries, unset.entries, "{}", role.name());
        assert_eq!(
            blank.exit_code(),
            2,
            "{}: the 3.x readings of empty values",
            role.name()
        );
        for finding in &blank.findings {
            assert_eq!(finding.level, Level::Meaning, "{finding:?}");
            assert!(
                schema::lookup(&finding.key).unwrap().blank.is_some(),
                "{finding:?}"
            );
        }
    }
    let (report, w) = check::worker(&host.env(&[("CASHPILOT_UPGRADE_MODE", "")]), "node");
    assert!(!w.unwrap().upgrade_locked);
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn the_3x_reading_of_an_empty_value_is_called_out() {
    let host = Box_::new();
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_HOSTNAME_PREFIX", "")]));
    assert_eq!(settings.unwrap().hostname_prefix, "cashpilot");
    assert_eq!(
        messages(&report, Level::Meaning),
        [
            "CASHPILOT_HOSTNAME_PREFIX: an empty value now means unset, so the default (`cashpilot`); 3.x read it as no prefix"
        ]
    );
}

#[test]
fn the_switches_3x_read_differently_are_meaning_changes() {
    let host = Box_::new();
    for (key, raw, expected) in [
        (
            "CASHPILOT_METRICS_ENABLED",
            " 1 ",
            Some("now means on; 3.x read it as off"),
        ),
        ("CASHPILOT_METRICS_ENABLED", "yes", None),
        (
            "CASHPILOT_WORKER_ALLOW_METADATA",
            "1",
            Some("now means on; 3.x read it as off"),
        ),
        (
            "CASHPILOT_WORKER_ALLOW_METADATA",
            "yes",
            Some("now means on; 3.x read it as off"),
        ),
        (
            "CASHPILOT_WORKER_ALLOW_METADATA",
            "on",
            Some("now means on; 3.x read it as off"),
        ),
        ("CASHPILOT_WORKER_ALLOW_METADATA", " TRUE ", None),
        (
            "CASHPILOT_SECURE_COOKIE",
            " on ",
            Some("now means on; 3.x read it as auto"),
        ),
        ("CASHPILOT_SECURE_COOKIE", "on", None),
    ] {
        let report = check::server(&host.env(&[(key, raw)])).0;
        let found = messages(&report, Level::Meaning);
        match expected {
            Some(text) => {
                assert_eq!(found.len(), 1, "{key}={raw:?}");
                assert!(found[0].ends_with(text), "{found:?}");
            }
            None => assert!(found.is_empty(), "{key}={raw:?}: {found:?}"),
        }
    }
}

#[test]
fn plain_tcp_and_http_docker_hosts_with_a_port_are_accepted() {
    let host = Box_::new();
    for raw in [
        "tcp://nas.lan:2375",
        "http://10.0.0.5:2375",
        "TCP://docker:2376",
    ] {
        let (report, w) = check::worker(&host.env(&[("DOCKER_HOST", raw)]), "node");
        assert_eq!(report.exit_code(), 0, "{raw}: {:?}", report.findings);
        assert!(w.is_some(), "{raw}");
    }
}

#[test]
fn urls_take_credentials_queries_and_docker_addresses() {
    let host = Box_::new();
    let (report, w) = check::worker(
        &host.env(&[
            (
                "CASHPILOT_UI_URL",
                "https://user:hunter2@ui.lan:8443/base?x=1#top",
            ),
            ("DOCKER_HOST", "tcp://admin@nas.lan:2375"),
        ]),
        "node",
    );
    let w = w.unwrap();
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    assert_eq!(
        w.ui_url.as_deref(),
        Some("https://user:hunter2@ui.lan:8443/base?x=1#top")
    );
    assert_eq!(w.containers.docker_host, "tcp://admin@nas.lan:2375");
    let shown = report
        .entry("CASHPILOT_UI_URL")
        .unwrap()
        .value
        .clone()
        .unwrap();
    // Credentials, a query or a fragment hide the whole address.
    assert_eq!(shown, cashpilot_config::HIDDEN_URL);
    let text = format!("{}{}", report.text(), report.json());
    assert!(
        !text.contains("hunter2") && !text.contains("admin@"),
        "{text}"
    );
    // ssh:// and https:// are refused in 4.0 while still hiding credentials.
    for (unsupported, secret) in [
        ("ssh://admin@nas.lan", "admin@"),
        ("https://user:hunter2@nas.lan:2376", "hunter2"),
    ] {
        let (rep, w_opt) = check::worker(&host.env(&[("DOCKER_HOST", unsupported)]), "node");
        assert_eq!(rep.exit_code(), 1, "{unsupported}: {:?}", rep.findings);
        assert!(w_opt.is_none());
        let combined = format!("{}{}", rep.text(), rep.json());
        assert!(combined.contains("not supported in 4.0 yet"), "{combined}");
        assert!(!combined.contains(secret), "{combined}");
    }
    // A value that does not parse shows only as the placeholder.
    for (bad, shown) in [
        ("ui.lan:8080", "ui.lan:8080"),
        ("ftp://ui.lan", "ftp://ui.lan"),
        ("http://", "<address hidden>"),
    ] {
        let (report, _) = check::worker(&host.env(&[("CASHPILOT_UI_URL", bad)]), "node");
        assert_eq!(
            messages(&report, Level::Warn),
            [format!(
                "CASHPILOT_UI_URL: expected an http or https URL, got \"{shown}\" (from the environment); the worker cannot report"
            )]
        );
    }
    // The proxies also take SOCKS, and the error says so.
    let (report, _) = check::worker(&host.env(&[("ALL_PROXY", "ftp://proxy.lan")]), "node");
    assert_eq!(
        messages(&report, Level::Warn),
        [
            "ALL_PROXY: expected an http, https, socks5 or socks5h URL, got \"ftp://proxy.lan\" (from the environment); outbound calls fail"
        ]
    );
    let (report, _) = check::worker(
        &host.env(&[("ALL_PROXY", "socks5h://proxy.lan:1080")]),
        "node",
    );
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
}
