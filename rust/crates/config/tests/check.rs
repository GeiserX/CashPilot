//! `check` (§3.9), the secrets order (§3.2) and matrix row 5 of §5.3: a
//! customised install keeps every value it sets.
use cashpilot_config::{
    Egress, Env, IpChecks, Level, Source,
    check::{self, Report, Role},
    schema::{self, Kind},
    secrets,
};
use serde_json::Value;
use std::{fs, path::PathBuf};

const FERNET_A: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const FERNET_B: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";

struct Host {
    dir: tempfile::TempDir,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("data")).unwrap();
        fs::create_dir(dir.path().join("fleet")).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) -> String {
        let path = self.path(name);
        fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    fn env(&self, pairs: &[(&str, &str)]) -> Env {
        let mut all = vec![
            (
                "CASHPILOT_DATA_DIR".to_owned(),
                self.path("data").display().to_string(),
            ),
            (
                "CASHPILOT_FLEET_DIR".to_owned(),
                self.path("fleet").display().to_string(),
            ),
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

fn source(report: &Report, key: &str) -> Source {
    report
        .entry(key)
        .unwrap_or_else(|| panic!("{key}"))
        .source
        .clone()
}

#[test]
fn a_fresh_install_is_ready() {
    let host = Host::new();
    let (report, settings) = check::server(&host.env(&[]));
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    let data = host.path("data");
    assert_eq!(
        source(&report, "CASHPILOT_SECRET_KEY"),
        Source::Generated(data.join(".secret_key"))
    );
    assert_eq!(
        source(&report, "CASHPILOT_ENCRYPTION_KEY"),
        Source::Generated(data.join(".fernet_key"))
    );
    assert_eq!(
        source(&report, "CASHPILOT_API_KEY"),
        Source::Generated(host.path("fleet").join(".fleet_key"))
    );
    assert_eq!(source(&report, "CASHPILOT_IP_CHECKS"), Source::Dashboard);
    assert_eq!(
        source(&report, "CASHPILOT_COLLECT_INTERVAL"),
        Source::Default
    );
    let (report, settings) = check::worker(&host.env(&[]), "node");
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    // A worker never makes up the shared fleet key.
    assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Unset);
    // Nothing was written.
    assert_eq!(fs::read_dir(host.path("data")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(host.path("fleet")).unwrap().count(), 0);
}

#[test]
fn the_data_folder_must_be_a_readable_folder() {
    let host = Host::new();
    let file = host.write("plain-file", "x");
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_DATA_DIR", &file)]));
    assert!(settings.is_none());
    assert_eq!(report.exit_code(), 1);
    assert_eq!(
        messages(&report, Level::Refuse),
        [format!("CASHPILOT_DATA_DIR: {file} is not a folder")]
    );
    let missing = host.path("missing").display().to_string();
    let (report, settings) = check::worker(&host.env(&[("CASHPILOT_DATA_DIR", &missing)]), "n");
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 2);
    let (report, _) = check::server(&host.env(&[("CASHPILOT_FLEET_DIR", &missing)]));
    assert_eq!(
        messages(&report, Level::Warn),
        [format!(
            "CASHPILOT_FLEET_DIR: {missing} does not exist; no shared fleet key can be stored there, so set CASHPILOT_API_KEY or fix the folder"
        )]
    );
}

#[test]
fn a_secret_file_wins_and_a_bad_one_refuses() {
    let host = Host::new();
    let file = host.write("session", " from-file \n");
    let (report, _) = check::server(&host.env(&[
        ("CASHPILOT_SECRET_KEY_FILE", &file),
        ("CASHPILOT_SECRET_KEY", "from-env"),
    ]));
    assert_eq!(
        source(&report, "CASHPILOT_SECRET_KEY"),
        Source::File(file.clone().into())
    );
    assert_eq!(
        messages(&report, Level::Warn),
        [
            "CASHPILOT_SECRET_KEY and CASHPILOT_SECRET_KEY_FILE are both set and differ; the file wins"
        ]
    );
    let missing = host.path("nope").display().to_string();
    let empty = host.write("empty", " \n");
    for path in [&missing, &empty] {
        let (report, settings) =
            check::server(&host.env(&[("CASHPILOT_TELEGRAM_BOT_TOKEN_FILE", path)]));
        assert!(settings.is_none(), "{path}");
        let refused = messages(&report, Level::Refuse);
        assert_eq!(refused.len(), 1);
        assert!(
            refused[0].starts_with("CASHPILOT_TELEGRAM_BOT_TOKEN_FILE: expected a "),
            "{refused:?}"
        );
    }
}

#[test]
fn the_session_key_ignores_placeholders() {
    let host = Host::new();
    for placeholder in secrets::PLACEHOLDERS {
        let (report, _) = check::server(&host.env(&[("CASHPILOT_SECRET_KEY", placeholder)]));
        assert!(matches!(
            source(&report, "CASHPILOT_SECRET_KEY"),
            Source::Generated(_)
        ));
        assert_eq!(report.exit_code(), 2);
    }
    host.write("data/.secret_key", "stored\n");
    let (report, _) = check::server(&host.env(&[("CASHPILOT_SECRET_KEY", "changeme")]));
    assert_eq!(
        source(&report, "CASHPILOT_SECRET_KEY"),
        Source::Stored(host.path("data/.secret_key"))
    );
    // The variable wins over the stored session key.
    let (report, _) = check::server(&host.env(&[("CASHPILOT_SECRET_KEY", "mine")]));
    assert_eq!(source(&report, "CASHPILOT_SECRET_KEY"), Source::Environment);
}

#[test]
fn the_stored_encryption_key_wins_over_the_variable() {
    let host = Host::new();
    let (report, _) = check::server(&host.env(&[("CASHPILOT_ENCRYPTION_KEY", FERNET_A)]));
    assert_eq!(
        source(&report, "CASHPILOT_ENCRYPTION_KEY"),
        Source::Environment
    );
    assert_eq!(report.exit_code(), 0);
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_ENCRYPTION_KEY", "not-a-key")]));
    assert!(settings.is_none());
    assert_eq!(
        messages(&report, Level::Refuse),
        [
            "CASHPILOT_ENCRYPTION_KEY: expected a urlsafe-base64 32-byte Fernet key (from the environment)"
        ]
    );
    host.write("data/.fernet_key", FERNET_B);
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_ENCRYPTION_KEY", FERNET_A)]));
    assert!(settings.is_some());
    assert_eq!(
        source(&report, "CASHPILOT_ENCRYPTION_KEY"),
        Source::Stored(host.path("data/.fernet_key"))
    );
    assert_eq!(report.exit_code(), 2);
    assert!(
        messages(&report, Level::Warn)[0].contains("the stored key wins"),
        "{:?}",
        report.findings
    );
    let external = host.write("fernet", FERNET_A);
    let (report, _) = check::server(&host.env(&[("CASHPILOT_ENCRYPTION_KEY_FILE", &external)]));
    assert_eq!(
        source(&report, "CASHPILOT_ENCRYPTION_KEY"),
        Source::File(external.into())
    );
}

#[test]
fn the_fleet_key_variable_wins_with_a_warning() {
    let host = Host::new();
    host.write("fleet/.fleet_key", "stored-fleet-key\n");
    for role in [Role::Server, Role::Worker] {
        let env = host.env(&[]);
        let report = match role {
            Role::Server => check::server(&env).0,
            Role::Worker => check::worker(&env, "n").0,
        };
        assert_eq!(
            source(&report, "CASHPILOT_API_KEY"),
            Source::Stored(host.path("fleet/.fleet_key"))
        );
        let env = host.env(&[("CASHPILOT_API_KEY", "other-key")]);
        let report = match role {
            Role::Server => check::server(&env).0,
            Role::Worker => check::worker(&env, "n").0,
        };
        assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Environment);
        assert_eq!(report.exit_code(), 2);
    }
}

#[test]
fn no_message_or_output_shows_a_secret() {
    let host = Host::new();
    let mut pairs: Vec<(String, String)> = schema::keys()
        .iter()
        .filter(|k| k.secret && k.name != "CASHPILOT_ENCRYPTION_KEY")
        .map(|k| (k.name.to_owned(), format!("MARK-{}", k.name)))
        .collect();
    pairs.push(("CASHPILOT_ENCRYPTION_KEY".into(), "MARK-not-fernet".into()));
    pairs.push((
        "CASHPILOT_BASE_URL".into(),
        "https://u:MARK-pw@ui.lan".into(),
    ));
    let pairs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for role in [Role::Server, Role::Worker] {
        let (out, code) = check::run(role, &[], &host.env(&pairs), "n");
        let (json, _) = check::run(role, &["--json".into()], &host.env(&pairs), "n");
        assert!(
            !out.contains("MARK-") && !json.contains("MARK-"),
            "{out}\n{json}"
        );
        assert_eq!(code, if role == Role::Server { 1 } else { 0 }, "{out}");
    }
}

#[test]
fn check_reports_sources_and_exit_codes() {
    let host = Host::new();
    let env = host.env(&[
        ("CASHPILOT_IP_CHECKS", "off"),
        ("CASHPILOT_COLLECT_INTERVAL", "15"),
        ("CASHPILOT_TYPO_KEY", "1"),
        ("CASHPILOT_INSTALL", "1"),
    ]);
    let (out, code) = check::run(Role::Server, &["--json".into()], &env, "n");
    assert_eq!(code, 2);
    let json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["role"], "server");
    assert_eq!(json["exit"], 2);
    assert_eq!(json["warnings"][0]["key"], "CASHPILOT_TYPO_KEY");
    assert_eq!(json["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(json["environment_owned"][0]["key"], "CASHPILOT_IP_CHECKS");
    assert!(json.get("upgrade").is_none());
    let setting = |key: &str| -> Value {
        json["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == key)
            .cloned()
            .unwrap()
    };
    let ip = setting("CASHPILOT_IP_CHECKS");
    assert_eq!(
        (ip["value"].as_str(), ip["source"].as_str()),
        (Some("off"), Some("environment"))
    );
    assert_eq!(ip["read_only"], true);
    let interval = setting("CASHPILOT_COLLECT_INTERVAL");
    assert_eq!(interval["value"], "15");
    let secret = setting("CASHPILOT_SECRET_KEY");
    assert_eq!(
        (secret["secret"].as_bool(), secret["value"].is_null()),
        (Some(true), true)
    );
    let (_, settings) = check::server(&env);
    assert_eq!(settings.unwrap().ip_checks(Some("online")), IpChecks::Off);
    // A dashboard setting the environment leaves alone stays editable.
    let (report, _) = check::server(&host.env(&[]));
    assert!(!report.entry("CASHPILOT_IP_CHECKS").unwrap().read_only);
    let (out, code) = check::run(
        Role::Worker,
        &["--upgrade".into(), "--json".into()],
        &host.env(&[]),
        "n",
    );
    assert_eq!(code, 0);
    let json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        json["upgrade"],
        serde_json::json!({"steps": [], "writes": []})
    );
    let (out, code) = check::run(Role::Worker, &["--bogus".into()], &host.env(&[]), "n");
    assert_eq!(
        (out.as_str(), code),
        ("usage: cashpilot check [--upgrade] [--json]\n", 64)
    );
    let (out, code) = check::run(Role::Server, &[], &host.env(&[]), "n");
    assert_eq!(code, 0);
    assert!(out.starts_with("CashPilot server check: ready\n"), "{out}");
    assert!(
        out.contains("  CASHPILOT_IP_CHECKS = local   [dashboard, else default]\n"),
        "{out}"
    );
}

#[test]
fn old_names_are_listed_without_failing_the_check() {
    let host = Host::new();
    let (report, settings) = check::worker(
        &host.env(&[
            ("CASHPILOT_ALLOWED_VOLUME_ROOTS", "/mnt/user/a"),
            ("CASHPILOT_VERSION", "3.7.0"),
            ("CASHPILOT_PROXY_POLICY", "abc"),
            ("CASHPILOT_IROH", "1"),
        ]),
        "n",
    );
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    assert_eq!(messages(&report, Level::Legacy).len(), 1);
    assert_eq!(messages(&report, Level::Ignored).len(), 2);
    // The start logs only the ignored names, one line each.
    let logged: Vec<_> = report.startup_lines().map(|f| f.key.as_str()).collect();
    assert_eq!(logged, ["CASHPILOT_IROH", "CASHPILOT_PROXY_POLICY"]);
    // The old port still feeds the address while CASHPILOT_WORKER_URL is unset.
    let (report, _) = check::worker(&host.env(&[("CASHPILOT_PORT", "9000")]), "n");
    assert_eq!(messages(&report, Level::Ignored), Vec::<String>::new());
    assert_eq!(messages(&report, Level::Warn).len(), 1);
    let (report, _) = check::worker(
        &host.env(&[
            ("CASHPILOT_PORT", "9000"),
            ("CASHPILOT_WORKER_URL", "http://b:1/"),
        ]),
        "n",
    );
    assert_eq!(messages(&report, Level::Ignored).len(), 1);
    assert_eq!(report.exit_code(), 0);
}

// 4.0 offered CASHPILOT_LOG in its templates and never used it. An install that still sets it,
// to anything, starts and logs one line; the empty value a compose file passes logs nothing.
#[test]
fn a_leftover_log_setting_logs_one_line_and_refuses_nothing() {
    let host = Host::new();
    let run = |role, value| {
        let env = host.env(&[("CASHPILOT_LOG", value)]);
        let report = match role {
            Role::Server => check::server(&env).0,
            Role::Worker => check::worker(&env, "n").0,
        };
        let lines: Vec<_> = report.startup_lines().map(|f| f.to_string()).collect();
        (report.exit_code(), lines)
    };
    for role in [Role::Server, Role::Worker] {
        for value in ["info", "debug,json", "verbose,xml"] {
            let line =
                "CASHPILOT_LOG is no longer used and is harmless to keep: it never changed the log";
            assert_eq!(run(role, value), (0, vec![line.to_owned()]), "{value}");
        }
        assert_eq!(run(role, ""), (0, vec![]));
    }
}

// Matrix row 5: every key set to its own example value, plus the legacy
// names, `_FILE` secrets and a mismatched encryption key. Nothing refuses,
// and every value set in the environment is the value in effect.
#[test]
fn row_5_a_customised_install_keeps_every_value() {
    let host = Host::new();
    host.write("data/.fernet_key", FERNET_B);
    host.write("fleet/.fleet_key", "stored-fleet-key");
    for role in [Role::Server, Role::Worker] {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for key in schema::keys() {
            if !role.reads(key) || !key.current() || key.kind == Kind::Hidden {
                continue;
            }
            if key.name.ends_with("_DIR") && key.name.starts_with("CASHPILOT_") {
                continue;
            }
            // TLS Docker env vars are explicitly refused in 4.0 (not supported yet).
            if matches!(key.name, "DOCKER_TLS_VERIFY" | "DOCKER_CERT_PATH") {
                continue;
            }
            if key.secret {
                let file = host.write(&format!("secret-{}", key.name), key.example);
                let value = if key.name == "CASHPILOT_ENCRYPTION_KEY" {
                    // The env key differs from the stored one; the stored one wins.
                    pairs.push((key.name.into(), FERNET_A.into()));
                    continue;
                } else {
                    file
                };
                pairs.push((format!("{}_FILE", key.name), value));
                continue;
            }
            assert!(!key.example.is_empty(), "{} has no example", key.name);
            pairs.push((key.name.into(), key.example.into()));
        }
        match role {
            Role::Worker => pairs.push((
                "CASHPILOT_ALLOWED_VOLUME_ROOTS".into(),
                "/mnt/user/legacy".into(),
            )),
            Role::Server => {
                pairs.retain(|(name, _)| name != "CASHPILOT_FLEET_PORT");
                pairs.push(("CASHPILOT_FLEET_PORT".into(), "9443".into()));
            }
        }
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let env = host.env(&refs);
        let report = match role {
            Role::Server => {
                let (report, settings) = check::server(&env);
                let s = settings.expect("a customised server starts");
                assert_eq!(s.fleet_port, Ok(Some(9443)));
                assert_eq!(s.ip_checks(Some("online")), IpChecks::Off);
                report
            }
            Role::Worker => {
                let (report, settings) = check::worker(&env, "n");
                let w = settings.expect("a customised worker starts");
                let roots = w
                    .containers
                    .mounts
                    .allowed_volume_roots(|path| Some(path.to_owned()));
                assert!(
                    roots.contains("/mnt/user/legacy"),
                    "the legacy name still works"
                );
                report
            }
        };
        assert!(
            messages(&report, Level::Refuse).is_empty(),
            "{:?}",
            report.findings
        );
        // Only the server's two disagreements with stored keys warn. The worker
        // enrols with a token, so it never reads its stored key.
        let warned: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.level == Level::Warn)
            .map(|f| f.key.as_str())
            .collect();
        let expected: &[&str] = match role {
            Role::Server => &["CASHPILOT_ENCRYPTION_KEY", "CASHPILOT_API_KEY"],
            Role::Worker => &[],
        };
        assert_eq!(warned, expected, "{} {:?}", role.name(), report.findings);
        for (name, value) in &pairs {
            let Some(key) = schema::lookup(name) else {
                continue;
            };
            if !key.current() {
                continue;
            }
            let entry = report.entry(key.name).unwrap();
            if key.secret {
                let expected = if key.name == "CASHPILOT_ENCRYPTION_KEY" {
                    Source::Stored(host.path("data/.fernet_key"))
                } else {
                    Source::File(value.into())
                };
                assert_eq!(entry.source, expected, "{name}");
            } else {
                // The examples turn egress detection off, so the start reads
                // neither egress setting, and the Docker worker never reads
                // the dashboard identity. The report says so.
                let unread = [
                    "CASHPILOT_EGRESS_IP",
                    "CASHPILOT_EGRESS_IP_URL",
                    "CASHPILOT_UI_KEY",
                ];
                let expected = if unread.contains(&key.name) {
                    Source::Unused
                } else {
                    Source::Environment
                };
                assert_eq!(entry.source, expected, "{name}");
                assert!(entry.read_only, "{name}");
            }
        }
    }
}

// q7: as in 3.x, an empty CASHPILOT_ACTIVITY_ASN_URL turns the download off,
// so no fetch is attempted, and `check` says nothing about it.
#[test]
fn an_empty_asn_url_turns_the_download_off() {
    let host = Host::new();
    for empty in ["", "  "] {
        let (report, settings) = check::server(&host.env(&[("CASHPILOT_ACTIVITY_ASN_URL", empty)]));
        let s = settings.unwrap();
        assert_eq!(s.activity_asn_url, None, "{empty:?}: no URL, so no fetch");
        assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
        let entry = report.entry("CASHPILOT_ACTIVITY_ASN_URL").unwrap();
        assert_eq!(
            (entry.value.as_deref(), &entry.source),
            (Some("off"), &Source::Off)
        );
    }
    let (_, settings) = check::server(&host.env(&[]));
    assert_eq!(
        settings.unwrap().activity_asn_url.as_deref(),
        Some("https://iptoasn.com/data/ip2asn-combined.tsv.gz")
    );
}

// app/onchain.py::endpoint: an empty CASHPILOT_ONCHAIN_URL_<CHAIN> turned that
// chain's lookups off. It still does, for all six chains.
#[test]
fn an_empty_onchain_url_turns_that_chain_off() {
    let host = Host::new();
    let chains: Vec<_> = schema::keys()
        .iter()
        .filter(|k| k.name.starts_with("CASHPILOT_ONCHAIN_URL_"))
        .collect();
    assert_eq!(chains.len(), 6);
    for key in &chains {
        let (report, settings) = check::server(&host.env(&[(key.name, "")]));
        let s = settings.unwrap();
        assert_eq!(s.onchain[key.name], None, "{}", key.name);
        assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
        assert_eq!(source(&report, key.name), Source::Off);
        for other in chains.iter().filter(|o| o.name != key.name) {
            assert!(s.onchain[other.name].is_some(), "{} stays on", other.name);
        }
    }
    // A _FILE still wins over an empty variable.
    let file = host.write("rpc", "https://rpc.example/v2/abc");
    let name = chains[0].name;
    let (report, settings) =
        check::server(&host.env(&[(name, ""), (&format!("{name}_FILE"), &file)]));
    assert_eq!(
        settings.unwrap().onchain[name]
            .as_ref()
            .map(|s| s.expose().to_owned()),
        Some("https://rpc.example/v2/abc".into())
    );
    assert_eq!(source(&report, name), Source::File(file.into()));
    // 3.x refused credentials, a query or a fragment and turned the chain off.
    for bad in [
        "https://u:hunter2@rpc.example",
        "https://rpc.example/?key=hunter2",
        "ftp://rpc.example",
    ] {
        let (report, settings) = check::server(&host.env(&[(name, bad)]));
        assert_eq!(settings.unwrap().onchain[name], None, "{bad}");
        assert_eq!(messages(&report, Level::Warn).len(), 1, "{bad}");
        let (out, _) = check::run(
            Role::Server,
            &["--json".into()],
            &host.env(&[(name, bad)]),
            "n",
        );
        assert!(!out.contains("hunter2") && !report.text().contains("hunter2"));
    }
}

// Review item 1: the reputation URL carries its key in the query, so it is a
// secret, accepts _FILE, and only an https URL is used (app/ipgeo.py).
#[test]
fn the_reputation_url_is_a_secret_and_https_only() {
    const KEY: &str = "CASHPILOT_IP_REPUTATION_URL";
    let host = Host::new();
    assert!(schema::lookup(KEY).unwrap().secret);
    assert!(schema::lookup("CASHPILOT_IP_REPUTATION_URL_FILE").is_some());
    let good = "https://api.ipapi.is/?q={ip}&key=hunter2";
    let (report, settings) = check::server(&host.env(&[(KEY, good)]));
    assert_eq!(
        settings
            .unwrap()
            .ip_reputation_url
            .map(|s| s.expose().to_owned()),
        Some(good.to_owned())
    );
    assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    let entry = report.entry(KEY).unwrap();
    assert!(entry.secret && entry.value.is_none());
    let file = host.write("reputation", &format!("{good}\n"));
    let (report, settings) = check::server(&host.env(&[(&format!("{KEY}_FILE"), &file)]));
    assert!(settings.unwrap().ip_reputation_url.is_some());
    assert_eq!(source(&report, KEY), Source::File(file.into()));
    // ipgeo.py refused each lookup on a non-https URL and kept the address unknown.
    for bad in [
        "http://api.ipapi.is/?q={ip}&key=hunter2",
        "https:///?q={ip}&key=hunter2",
        "api.ipapi.is/?q={ip}&key=hunter2",
        // urlsplit finds no host without exactly two slashes (CR 4909564477).
        "https:api.ipapi.is/?q={ip}&key=hunter2",
        "https:/api.ipapi.is/?q={ip}&key=hunter2",
        "https:///api.ipapi.is/?q={ip}&key=hunter2",
    ] {
        let env = host.env(&[(KEY, bad)]);
        let (report, settings) = check::server(&env);
        assert_eq!(settings.unwrap().ip_reputation_url, None, "{bad}");
        assert_eq!(
            messages(&report, Level::Warn),
            [
                "CASHPILOT_IP_REPUTATION_URL: expected an https URL with a host (from environment); reputation lookups are off, so every address stays unknown"
            ],
            "{bad}"
        );
        let lines: Vec<_> = report
            .startup_lines()
            .map(|f| f.message.to_string())
            .collect();
        let (text, _) = check::run(Role::Server, &[], &env, "n");
        let (json, _) = check::run(Role::Server, &["--json".into()], &env, "n");
        for output in [lines.join("\n"), text, json] {
            assert!(!output.contains("hunter2"), "{output}");
        }
    }
}

// Review item 4: an unreadable fleet folder warns. 3.x caught the error and
// started, as on Unraid with an explicit --user (app/fleet_key.py).
#[cfg(unix)]
#[test]
fn an_unreadable_fleet_folder_only_warns() {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::new();
    let fleet = host.path("fleet");
    fs::set_permissions(&fleet, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read_dir(&fleet).is_ok();
    let (report, settings) = check::server(&host.env(&[]));
    let (out, code) = check::run(Role::Server, &[], &host.env(&[]), "n");
    fs::set_permissions(&fleet, fs::Permissions::from_mode(0o700)).unwrap();
    if readable {
        // Root reads any folder, so there is nothing to test.
        return;
    }
    assert!(settings.is_some(), "{:?}", report.findings);
    assert_eq!((report.exit_code(), code), (2, 2), "{out}");
    assert!(messages(&report, Level::Refuse).is_empty());
    assert!(
        messages(&report, Level::Warn)
            .iter()
            .any(|m| m.starts_with("CASHPILOT_FLEET_DIR: ") && m.contains("cannot be read")),
        "{:?}",
        report.findings
    );
    let file = host.write("plain", "x");
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_FLEET_DIR", &file)]));
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 2);
}

// Review item 5: app/worker_api.py uses no shared key on a worker that enrols
// with a token and has no key set, even when a key file exists.
#[test]
fn an_enrolling_worker_uses_no_shared_key() {
    let host = Host::new();
    host.write("fleet/.fleet_key", "stored-fleet-key");
    let token = host.write("token", "enrol-token");
    for pairs in [
        vec![("CASHPILOT_ENROLL_TOKEN", "enrol-token")],
        vec![("CASHPILOT_ENROLL_TOKEN_FILE", token.as_str())],
        vec![
            ("CASHPILOT_ENROLL_TOKEN", "enrol-token"),
            ("CASHPILOT_API_KEY", "  "),
        ],
    ] {
        let (report, _) = check::worker(&host.env(&pairs), "n");
        assert_eq!(
            source(&report, "CASHPILOT_API_KEY"),
            Source::Unset,
            "{pairs:?}"
        );
        assert_eq!(report.exit_code(), 0, "{:?}", report.findings);
    }
    let (report, _) = check::worker(
        &host.env(&[
            ("CASHPILOT_ENROLL_TOKEN", "t"),
            ("CASHPILOT_API_KEY", "shared"),
        ]),
        "n",
    );
    assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Environment);
    let key = host.write("key", "shared");
    let (report, _) = check::worker(
        &host.env(&[
            ("CASHPILOT_ENROLL_TOKEN", "t"),
            ("CASHPILOT_API_KEY_FILE", &key),
        ]),
        "n",
    );
    assert_eq!(
        source(&report, "CASHPILOT_API_KEY"),
        Source::File(key.into())
    );
    let (report, _) = check::worker(&host.env(&[]), "n");
    assert_eq!(
        source(&report, "CASHPILOT_API_KEY"),
        Source::Stored(host.path("fleet/.fleet_key"))
    );
}

// Review item 2: no address a log or `check` shows carries a password or a
// key, whatever shape the value has.
#[test]
fn no_address_shown_carries_a_password() {
    let host = Host::new();
    let tricky = [
        "socks5:user:hunter2@proxy:1080",
        "socks5://user:hunter2@proxy:1080",
        "http://user:hunter2@proxy",
        "HTTP://USER:hunter2@Proxy",
        "  http://:hunter2@proxy  ",
        "hunter2@proxy",
        "user:hunter2@proxy:1080",
        "http://user:hunter2",
        "http://user:hunter2@",
        "socks_5:user:hunter2@://proxy.example",
        "a_b://user:hunter2@proxy",
        "1http://user:hunter2@proxy",
        "user:hunter2@://proxy",
        "http ://user:hunter2@proxy",
        "http://proxy/?key=hunter2",
        "http://proxy/#hunter2",
        "ssh://admin:hunter2@nas.lan",
        "tcp://admin:hunter2@nas.lan:2376",
        "unix:///var/run/docker.sock?hunter2",
        "mailto:x?hunter2",
        "http://[::1:hunter2@proxy",
        "ht tp://user:hunter2@proxy",
    ];
    let keys: Vec<_> = schema::keys()
        .iter()
        .filter(|k| !k.secret && matches!(k.ty, schema::Type::Url(_) | schema::Type::DockerHost))
        .collect();
    assert!(keys.len() >= 9, "{}", keys.len());
    let mut seen = 0;
    for role in [Role::Server, Role::Worker] {
        for key in keys.iter().filter(|k| role.reads(k)) {
            for raw in tricky {
                let env = host.env(&[(key.name, raw)]);
                let report = match role {
                    Role::Server => check::server(&env).0,
                    Role::Worker => check::worker(&env, "n").0,
                };
                let lines: Vec<_> = report
                    .startup_lines()
                    .map(|f| f.message.to_string())
                    .collect();
                let (text, _) = check::run(role, &[], &env, "n");
                let (json, _) = check::run(role, &["--json".into()], &env, "n");
                for output in [lines.join("\n"), text, json, report.json().to_string()] {
                    assert!(
                        !output.contains("hunter2"),
                        "{}={raw:?}: {output}",
                        key.name
                    );
                }
                seen += 1;
            }
        }
    }
    assert!(seen >= 9 * tricky.len(), "{seen}");
}

fn setting(report: &Report, key: &str) -> Value {
    report.json()["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == key)
        .unwrap_or_else(|| panic!("{key}"))
        .clone()
}

// CR 4909564420: a worker that relies on the stored key says when the fleet
// folder is missing. An empty folder and token enrolment stay quiet.
#[test]
fn a_worker_without_a_key_warns_when_its_fleet_folder_is_missing() {
    let host = Host::new();
    let missing = host.path("nowhere").display().to_string();
    let (report, settings) = check::worker(&host.env(&[("CASHPILOT_FLEET_DIR", &missing)]), "n");
    assert!(settings.is_some());
    assert_eq!(report.exit_code(), 2, "{:?}", report.findings);
    assert!(
        messages(&report, Level::Warn)
            .iter()
            .any(|m| m.starts_with("CASHPILOT_FLEET_DIR: ") && m.contains("does not exist")),
        "{:?}",
        report.findings
    );
    let (report, _) = check::worker(&host.env(&[]), "n");
    assert_eq!(
        report.exit_code(),
        0,
        "an empty folder: {:?}",
        report.findings
    );
    for pairs in [
        vec![
            ("CASHPILOT_FLEET_DIR", missing.as_str()),
            ("CASHPILOT_ENROLL_TOKEN", "t"),
        ],
        vec![
            ("CASHPILOT_FLEET_DIR", missing.as_str()),
            ("CASHPILOT_API_KEY", "k"),
        ],
    ] {
        let (report, _) = check::worker(&host.env(&pairs), "n");
        assert_eq!(report.exit_code(), 0, "{pairs:?}: {:?}", report.findings);
    }
}

// CR 4909564431: a folder the process cannot reach is not reported missing.
#[cfg(unix)]
#[test]
fn an_unreachable_data_folder_is_not_called_missing() {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::new();
    let parent = host.path("locked");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
    let data = parent.join("data").display().to_string();
    let reachable = fs::metadata(parent.join("data"))
        .map_err(|e| e.kind() == std::io::ErrorKind::NotFound)
        .err()
        .unwrap_or(true);
    let (report, settings) = check::server(&host.env(&[("CASHPILOT_DATA_DIR", &data)]));
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    if reachable {
        return; // root reaches every folder
    }
    assert!(settings.is_none(), "{:?}", report.findings);
    let refused = messages(&report, Level::Refuse);
    assert!(
        refused
            .iter()
            .any(|m| m.starts_with("CASHPILOT_DATA_DIR: ") && m.contains("cannot be reached")),
        "{:?}",
        report.findings
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.message.contains("does not exist")),
        "{:?}",
        report.findings
    );
}

// CodeRabbit review 6329782319: "set" is whether the start has a value, so
// a chain turned off by an empty variable is not set, and keeps source off.
#[test]
fn a_disabled_endpoint_is_not_set() {
    let host = Host::new();
    let (report, _) = check::server(&host.env(&[
        ("CASHPILOT_ONCHAIN_URL_ETHEREUM", ""),
        ("CASHPILOT_ONCHAIN_URL_POLYGON", "https://polygon.example"),
        ("CASHPILOT_ACTIVITY_ASN_URL", ""),
    ]));
    for key in [
        "CASHPILOT_ONCHAIN_URL_ETHEREUM",
        "CASHPILOT_ACTIVITY_ASN_URL",
    ] {
        let entry = setting(&report, key);
        assert_eq!(
            (&entry["set"], &entry["source"]),
            (&false.into(), &"off".into()),
            "{entry}"
        );
    }
    let entry = setting(&report, "CASHPILOT_ONCHAIN_URL_POLYGON");
    assert_eq!(entry["set"], true, "{entry}");
}

// CodeRabbit review 6329782319: a bad URL the start keeps, to fail at use
// as in 3.x, shows as set with its value, not as dropped.
#[test]
fn a_kept_deferred_url_shows_as_set() {
    let mut seen = 0;
    for role in [Role::Server, Role::Worker] {
        for key in schema::keys().iter().filter(|k| {
            role.reads(k)
                && !k.secret
                && matches!(k.ty, schema::Type::Url(_) | schema::Type::DockerHost)
                && matches!(k.invalid, schema::Invalid::Deferred(_))
        }) {
            let host = Host::new();
            let (report, _) = run_role(role, &host.env(&[(key.name, "garbage")]));
            let entry = setting(&report, key.name);
            assert_eq!(
                (&entry["value"], &entry["set"], &entry["rejected"]),
                (&"garbage".into(), &true.into(), &true.into()),
                "{entry}"
            );
            seen += 1;
        }
    }
    assert!(seen >= 5, "{seen}");
}

// CodeRabbit review 6329782319: the marker for a value that is not UTF-8
// follows the last value given for a name.
#[test]
fn the_last_value_of_a_name_decides_its_encoding() {
    let key = || std::ffi::OsString::from("CASHPILOT_ADMIN_API_KEY");
    let good = || std::ffi::OsString::from("a-valid-key");
    let env = Env::from_os_pairs([(key(), not_utf8("x")), (key(), good())]);
    assert!(env.utf8("CASHPILOT_ADMIN_API_KEY"));
    let env = Env::from_os_pairs([(key(), good()), (key(), not_utf8("x"))]);
    assert!(!env.utf8("CASHPILOT_ADMIN_API_KEY"));
}

// CR 4909564436: a secret endpoint the reader rejected is not reported as set.
#[test]
fn a_rejected_secret_endpoint_is_reported_off() {
    let host = Host::new();
    let env = host.env(&[("CASHPILOT_IP_REPUTATION_URL", "http://ip.example/?q={ip}")]);
    let (report, _) = check::server(&env);
    let entry = setting(&report, "CASHPILOT_IP_REPUTATION_URL");
    assert_eq!(entry["set"], false, "{entry}");
    assert_eq!(entry["rejected"], true, "{entry}");
    assert_eq!(
        entry["source"], "environment",
        "the input's source stays: {entry}"
    );
    let line = report
        .text()
        .lines()
        .find(|l| l.trim_start().starts_with("CASHPILOT_IP_REPUTATION_URL ="))
        .unwrap()
        .to_owned();
    assert!(line.contains("(rejected, off)"), "{line}");
}

// CR 4909564441 (major): an entry shows the value the start uses, not the
// rejected input, and a rejected dashboard key is not environment-owned.
#[test]
fn check_reports_the_value_the_start_uses() {
    let host = Host::new();
    let (report, _) = check::worker(&host.env(&[("CASHPILOT_PIDS_LIMIT", "0")]), "n");
    let entry = setting(&report, "CASHPILOT_PIDS_LIMIT");
    assert_eq!(entry["value"], "512", "{entry}");
    assert_eq!(entry["source"], "fallback", "{entry}");
    assert_eq!(entry["rejected"], true, "{entry}");
    // "set": the start has a value for it, here the fallback (Gemini item 2).
    assert_eq!(entry["set"], true, "{entry}");
    for (key, raw) in [
        ("CASHPILOT_UPGRADE_MODE", "bogus"),
        ("CASHPILOT_UPGRADE_MODE", "announce"),
    ] {
        let (report, _) = check::worker(&host.env(&[(key, raw)]), "n");
        let entry = setting(&report, key);
        assert_eq!(entry["set"], true, "{raw}: {entry}");
    }
    for raw in ["maybe", "local"] {
        let (report, _) = check::server(&host.env(&[("CASHPILOT_IP_CHECKS", raw)]));
        let entry = setting(&report, "CASHPILOT_IP_CHECKS");
        assert_eq!(entry["set"], true, "{raw}: {entry}");
    }
    let (report, _) = check::server(&host.env(&[("CASHPILOT_IP_CHECKS", "maybe")]));
    let entry = setting(&report, "CASHPILOT_IP_CHECKS");
    assert_eq!(entry["source"], "dashboard", "{entry}");
    assert_eq!(entry["read_only"], false, "{entry}");
    assert!(
        messages(&report, Level::Environment).is_empty(),
        "{:?}",
        report.findings
    );
    // An accepted value is still the environment's.
    let (report, _) = check::server(&host.env(&[("CASHPILOT_IP_CHECKS", "off")]));
    let entry = setting(&report, "CASHPILOT_IP_CHECKS");
    assert_eq!(
        (
            entry["source"].as_str(),
            entry["read_only"].as_bool(),
            entry["rejected"].as_bool()
        ),
        (Some("environment"), Some(true), Some(false))
    );
}

// CR 4909564449: a value that is not UTF-8 is never taken as a secret. A
// plain value follows its key's policy (PIDS_LIMIT warns and uses 512).
#[test]
fn a_plain_value_that_is_not_utf8_follows_its_policy() {
    use std::ffi::OsString;
    let host = Host::new();
    let data = host.path("data").display().to_string();
    let env = Env::from_os_pairs([
        ("CASHPILOT_DATA_DIR".into(), OsString::from(data)),
        ("CASHPILOT_PIDS_LIMIT".into(), not_utf8("5")),
    ]);
    let (report, _) = check::worker(&env, "n");
    assert!(
        messages(&report, Level::Warn)
            .iter()
            .any(|m| m.starts_with("CASHPILOT_PIDS_LIMIT: expected UTF-8 text")),
        "{:?}",
        report.findings
    );
}

/// Secrets whose absence only turns one outbound feature off, so ignoring a
/// value that is not UTF-8 is no more open than 3.x, which failed each call.
const OFF_WHEN_NOT_UTF8: &[&str] = &[
    "CASHPILOT_NTFY_URL",
    "CASHPILOT_WEBHOOK_URL",
    "CASHPILOT_TELEGRAM_BOT_TOKEN",
    "CASHPILOT_ETHERSCAN_API_KEY",
    "CASHPILOT_IP_REPUTATION_URL",
    "CASHPILOT_ONCHAIN_URL_ETHEREUM",
    "CASHPILOT_ONCHAIN_URL_ETHEREUM_CLASSIC",
    "CASHPILOT_ONCHAIN_URL_POLYGON",
    "CASHPILOT_ONCHAIN_URL_SOLANA",
    "CASHPILOT_ONCHAIN_URL_BITCOIN",
    "CASHPILOT_ONCHAIN_URL_KASPA",
];

// Every secret of both roles, with bytes that are not UTF-8. A key that
// guards access or signs refuses to start: its fallback (unset, a stored or a
// generated key) could open access or bring back a key the owner replaced.
// A key whose absence turns one feature off warns, and that feature is off;
// it never falls back to a default endpoint.
#[test]
fn a_secret_that_is_not_utf8_refuses_unless_its_absence_is_off() {
    let mut refused = Vec::new();
    for role in [Role::Server, Role::Worker] {
        for key in schema::keys().iter().filter(|k| k.secret && role.reads(k)) {
            let host = Host::new();
            let env = Env::from_os_pairs([
                (
                    "CASHPILOT_DATA_DIR".into(),
                    host.path("data").into_os_string(),
                ),
                (
                    "CASHPILOT_FLEET_DIR".into(),
                    host.path("fleet").into_os_string(),
                ),
                (key.name.into(), not_utf8("abcd")),
            ]);
            let (report, started) = match role {
                Role::Server => {
                    let (report, settings) = check::server(&env);
                    let onchain = settings.as_ref().map(|s| {
                        (
                            s.onchain.get(key.name).cloned().flatten(),
                            s.ip_reputation_url.clone(),
                        )
                    });
                    if OFF_WHEN_NOT_UTF8.contains(&key.name) {
                        let (chain, reputation) = onchain.expect("the server starts");
                        assert!(chain.is_none() && reputation.is_none(), "{}", key.name);
                    }
                    (report, settings.is_some())
                }
                Role::Worker => {
                    let (report, settings) = check::worker(&env, "n");
                    (report, settings.is_some())
                }
            };
            let text = format!("{:?}", report.findings);
            assert!(!text.contains('\u{FFFD}'), "{}: {text}", key.name);
            let entry = setting(&report, key.name);
            assert_eq!(entry["set"], false, "{}: {entry}", key.name);
            if OFF_WHEN_NOT_UTF8.contains(&key.name) {
                assert!(started, "{}: {text}", key.name);
                assert_eq!(entry["rejected"], true, "{}: {entry}", key.name);
                assert!(
                    messages(&report, Level::Warn)
                        .iter()
                        .any(|m| m.starts_with(&format!(
                            "{}: expected UTF-8 text (from the environment); ",
                            key.name
                        )) && m.contains(" off")),
                    "{}: {text}",
                    key.name
                );
            } else {
                assert!(!started, "{} must refuse: {text}", key.name);
                assert_eq!(report.exit_code(), 1, "{}", key.name);
                let refusals: Vec<_> = report
                    .findings
                    .iter()
                    .filter(|f| f.level == Level::Refuse && f.key == key.name)
                    .collect();
                assert_eq!(refusals.len(), 1, "{}: {text}", key.name);
                refused.push(key.name);
            }
        }
    }
    refused.sort_unstable();
    refused.dedup();
    assert_eq!(
        refused,
        [
            "CASHPILOT_ADMIN_API_KEY",
            "CASHPILOT_API_KEY",
            "CASHPILOT_CAPTCHA_SECRET_KEY",
            "CASHPILOT_ENCRYPTION_KEY",
            "CASHPILOT_ENROLL_TOKEN",
            "CASHPILOT_METRICS_TOKEN",
            "CASHPILOT_READONLY_API_KEY",
            "CASHPILOT_SECRET_KEY",
            "CASHPILOT_UMBREL_SETUP_TOKEN",
        ]
    );
}

// The access keys name the problem, never the bytes, and the start refuses
// even when a stored key could stand in (CASHPILOT_API_KEY on a worker).
#[test]
fn an_access_key_that_is_not_utf8_refuses_even_with_a_stored_key() {
    let host = Host::new();
    host.write("fleet/.fleet_key", "stored-fleet-key");
    host.write("data/.secret_key", "stored-session-key");
    for (key, role) in [
        ("CASHPILOT_API_KEY", Role::Worker),
        ("CASHPILOT_API_KEY", Role::Server),
        ("CASHPILOT_SECRET_KEY", Role::Server),
        ("CASHPILOT_METRICS_TOKEN", Role::Server),
        ("CASHPILOT_ADMIN_API_KEY", Role::Server),
        ("CASHPILOT_ENROLL_TOKEN", Role::Worker),
    ] {
        let env = Env::from_os_pairs([
            (
                "CASHPILOT_DATA_DIR".into(),
                host.path("data").into_os_string(),
            ),
            (
                "CASHPILOT_FLEET_DIR".into(),
                host.path("fleet").into_os_string(),
            ),
            (key.into(), not_utf8("abcd")),
        ]);
        let (report, started) = match role {
            Role::Server => {
                let (r, s) = check::server(&env);
                (r, s.is_some())
            }
            Role::Worker => {
                let (r, s) = check::worker(&env, "n");
                (r, s.is_some())
            }
        };
        assert!(!started, "{key}");
        assert_eq!(
            messages(&report, Level::Refuse),
            [format!("{key}: expected UTF-8 text (from the environment)")],
            "{key}"
        );
    }
}

/// One `check --json` entry and every finding about its key, as text.
fn entry_of(role: Role, env: &Env, key: &str) -> (Value, String) {
    let (json, _) = check::run(role, &["--json".into()], env, "n");
    let all: Value = serde_json::from_str(&json).unwrap();
    let entry = all["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == key)
        .cloned()
        .unwrap();
    let (text, _) = check::run(role, &[], env, "n");
    (entry, format!("{json}\n{text}"))
}

// Gemini item 3: check reports exactly what the start uses. A dropped
// (Deferred) value has none, a skipped list shows the entries kept.
#[test]
fn check_shows_what_the_start_keeps_of_a_bad_value() {
    let host = Host::new();
    let many = (0..65)
        .map(|i| format!("axeos://192.168.1.{i}"))
        .collect::<Vec<_>>()
        .join(",");
    for (role, key, raw, value) in [
        (Role::Server, "CASHPILOT_FLEET_PORT", "abc", Value::Null),
        (
            Role::Worker,
            "CASHPILOT_CONTAINER_DNS",
            "not-an-ip",
            Value::Null,
        ),
        (
            Role::Worker,
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            "nope",
            Value::Null,
        ),
        (
            Role::Server,
            "CASHPILOT_BASE_PATH_PROXIES",
            "not-an-ip,10.0.0.0/8",
            "10.0.0.0/8".into(),
        ),
        (Role::Worker, "CASHPILOT_MINERS", many.as_str(), Value::Null),
        (
            Role::Worker,
            "CASHPILOT_MINERS",
            "axeos://192.168.1.5,bogus",
            "axeos://192.168.1.5".into(),
        ),
        (
            Role::Worker,
            "CASHPILOT_FENCE_EXITS",
            "10.0.0.1,1.1.1.1",
            "1.1.1.1".into(),
        ),
        (
            Role::Worker,
            "CASHPILOT_PROXY_BIND_MOUNTS",
            "relative,/mnt/a",
            "/mnt/a".into(),
        ),
        (
            Role::Worker,
            "CASHPILOT_MIGRATE_COMPOSE_VOLUMES",
            "a=b,bad",
            "a=b".into(),
        ),
    ] {
        let (entry, _) = entry_of(role, &host.env(&[(key, raw)]), key);
        assert_eq!(entry["value"], value, "{key}={raw}: {entry}");
        assert_eq!(entry["set"], !value.is_null(), "{key}={raw}: {entry}");
        assert_eq!(entry["rejected"], value.is_null(), "{key}={raw}: {entry}");
        assert_eq!(entry["source"], "environment", "{key}={raw}: {entry}");
    }
    // A dropped dashboard value still belongs to the environment: the
    // deployments fail on it, the dashboard does not take over.
    let key = "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES";
    let (entry, out) = entry_of(Role::Worker, &host.env(&[(key, "nope")]), key);
    assert_eq!(entry["read_only"], true, "{entry}");
    assert!(out.contains(&format!("{key} = (rejected)")), "{out}");
}

/// A check report and whether the start goes ahead, for one role.
fn run_role(role: Role, env: &Env) -> (Report, bool) {
    match role {
        Role::Server => {
            let (r, s) = check::server(env);
            (r, s.is_some())
        }
        Role::Worker => {
            let (r, s) = check::worker(env, "n");
            (r, s.is_some())
        }
    }
}

/// The errors the start keeps for a deferred key, as they are logged at use.
fn deferred_errors(role: Role, env: &Env) -> Vec<cashpilot_config::InvalidSetting> {
    let mut out = Vec::new();
    match role {
        Role::Server => {
            if let Some(s) = cashpilot_config::ServerSettings::read(env).settings
                && let Err(error) = &s.fleet_port
            {
                out.push(error.clone());
            }
        }
        Role::Worker => {
            if let Some(s) = cashpilot_config::WorkerSettings::read(env, "n").settings {
                let c = &s.containers;
                for error in [
                    c.runtime_overrides.as_ref().err(),
                    c.tunnel_image.as_ref().err(),
                    c.dns(Some("bridge")).err().as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    out.push(error.clone());
                }
            }
        }
    }
    out
}

/// `text` followed by one unit that is not text: a 0xFF byte on Unix, and an
/// unpaired surrogate on Windows, whose variables are UTF-16.
fn not_utf8(text: &str) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0xFF);
        std::ffi::OsString::from_vec(bytes)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0xD800);
        std::ffi::OsString::from_wide(&wide)
    }
}

fn env_with(host: &Host, key: &str, value: std::ffi::OsString) -> Env {
    env_of(host, key, Some(value))
}

/// The test folders, with `key` set to `value` or left out.
fn env_of(host: &Host, key: &str, value: Option<std::ffi::OsString>) -> Env {
    let mut pairs: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
        (
            "CASHPILOT_DATA_DIR".into(),
            host.path("data").into_os_string(),
        ),
        (
            "CASHPILOT_FLEET_DIR".into(),
            host.path("fleet").into_os_string(),
        ),
    ];
    pairs.retain(|(k, _)| k != key);
    pairs.extend(value.map(|value| (key.into(), value)));
    Env::from_os_pairs(pairs)
}

/// Everything the start and `check` derive for one key, compared as a whole
/// between two runs, so a property added to an entry or a finding is
/// compared too.
#[derive(Clone, Debug, PartialEq)]
struct Derived {
    started: bool,
    exit: u8,
    entry: Option<check::Entry>,
    /// Every finding of the run, by kind and key.
    findings: Vec<(Level, String)>,
    /// The keys whose deferred error the start keeps for use.
    deferred: Vec<String>,
}

fn derived(role: Role, env: &Env, key: &str) -> Derived {
    let (report, started) = run_role(role, env);
    let mut findings: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.level, f.key.to_string()))
        .collect();
    findings.sort();
    Derived {
        started,
        exit: report.exit_code(),
        entry: report.entry(key).cloned(),
        findings,
        deferred: deferred_errors(role, env)
            .iter()
            .map(|e| e.key.to_string())
            .collect(),
    }
}

// A value that is not UTF-8 is a bad value, never an unset one, for every
// key the start reads. The parse reads the environment only through its
// grammar, which hands a key with a grammar the stand-in "\u{FFFD}". So the
// start and check must match a run with that stand-in set as UTF-8 text, and
// that run must reject it. A key that takes any text applies its policy.
// Wherever the start then uses what it uses for an unset key, everything
// else must match a run with the key unset: check must not say the
// environment owns a key the start handed back (Gemini round 4, item 1).
// No output shows the stand-in.
#[test]
fn every_key_treats_bytes_that_are_not_utf8_as_a_bad_value() {
    use std::ffi::OsString;
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for file in [
        "server.rs",
        "worker.rs",
        "containers.rs",
        "lib.rs",
        "addresses.rs",
        "miners.rs",
    ] {
        let text = fs::read_to_string(src.join(file)).unwrap();
        assert!(
            !text.contains(".raw("),
            "{file} reads the environment past the grammar"
        );
    }
    let (mut checked, mut as_unset) = (0, 0);
    for role in [Role::Server, Role::Worker] {
        let consulted = match role {
            Role::Server => {
                cashpilot_config::ServerSettings::read(&Env::from_pairs(
                    Vec::<(String, String)>::new(),
                ))
                .consulted
            }
            Role::Worker => {
                cashpilot_config::WorkerSettings::read(
                    &Env::from_pairs(Vec::<(String, String)>::new()),
                    "n",
                )
                .consulted
            }
        };
        for key in schema::keys()
            .iter()
            .filter(|k| role.reads(k) && !k.secret && consulted.contains(&k.name))
        {
            let host = Host::new();
            let bytes = env_with(&host, key.name, not_utf8("abcd"));
            let (report, _) = run_role(role, &bytes);
            let (json, _) = check::run(role, &["--json".into()], &bytes, "n");
            let (text, _) = check::run(role, &[], &bytes, "n");
            // The errors a deferred key logs at use say the same.
            let deferred: Vec<_> = deferred_errors(role, &bytes)
                .iter()
                .map(ToString::to_string)
                .collect();
            let out = format!("{json}\n{text}\n{:?}\n{deferred:?}", report.findings);
            assert!(!out.contains('\u{FFFD}'), "{}: {out}", key.name);
            let mine = derived(role, &bytes, key.name);
            let stand_in = env_with(&host, key.name, OsString::from("\u{FFFD}"));
            // Rejected by the parse itself, under any policy.
            let grammar_rejects = match role {
                Role::Server => cashpilot_config::ServerSettings::read(&stand_in).rejected,
                Role::Worker => cashpilot_config::WorkerSettings::read(&stand_in, "n").rejected,
            }
            .contains(&key.name);
            if grammar_rejects {
                // The same bad value as far as the start and check go.
                let mut theirs = derived(role, &stand_in, key.name);
                // Excluded by name, and why: a deferred URL the start keeps
                // shows its text, and only the stand-in run has text to show.
                if let Some(e) = &mut theirs.entry
                    && e.value.as_deref() == Some("\u{FFFD}")
                {
                    e.value = None;
                }
                assert_eq!(mine, theirs, "{}", key.name);
            } else {
                // Any text is valid, so the policy applies: never a refusal
                // 3.x did not have, and a warning.
                assert!(
                    matches!(key.invalid, schema::Invalid::Fallback(_)),
                    "{}: a key that takes any text falls back",
                    key.name
                );
                assert!(
                    messages(&report, Level::Warn)
                        .iter()
                        .any(|m| m.starts_with(&format!("{}: expected UTF-8 text", key.name))),
                    "{}: {out}",
                    key.name
                );
            }
            let unset = derived(role, &env_of(&host, key.name, None), key.name);
            let value = |d: &Derived| d.entry.as_ref().map(|e| e.value.clone());
            let falls_back_to_unset = matches!(key.invalid, schema::Invalid::Fallback(_))
                && (!grammar_rejects
                    || (key.kind != Kind::Hidden && value(&mine) == value(&unset)));
            if falls_back_to_unset {
                let mut mine = mine.clone();
                // Excluded by name, and why: `rejected` and `source` say the
                // value was rejected and name the fallback; that key's own
                // warning says why, and raises the exit code to 2.
                if key.kind == Kind::Hidden {
                    // Excluded too: check lists a hidden key only while it is set.
                    mine.entry.clone_from(&unset.entry);
                } else if let (Some(m), Some(u)) = (&mut mine.entry, &unset.entry) {
                    assert!(m.rejected, "{}", key.name);
                    m.rejected = u.rejected;
                    m.source = u.source.clone();
                }
                mine.exit = unset.exit;
                let own = (Level::Warn, key.name.to_owned());
                let at = mine.findings.iter().position(|f| *f == own);
                mine.findings
                    .remove(at.unwrap_or_else(|| panic!("{}: no warning", key.name)));
                assert_eq!(mine, unset, "{}", key.name);
                as_unset += 1;
            }
            checked += 1;
        }
    }
    assert!(checked >= 70, "{checked}");
    assert!(as_unset >= 10, "{as_unset}");
}

// Gemini round 4, item 3: the start and check decide whether the old
// CASHPILOT_PORT is still used from the same read of CASHPILOT_WORKER_URL,
// so exactly one of its warning and its "no longer used" line shows.
#[test]
fn the_old_port_follows_the_worker_url_the_start_reads() {
    for (url, used) in [
        (None, true),
        (
            Some(std::ffi::OsString::from("http://worker.lan:8081")),
            false,
        ),
        (Some(std::ffi::OsString::from("not an address")), false),
        (Some(not_utf8("http://worker.lan")), false),
    ] {
        let host = Host::new();
        let mut pairs: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            (
                "CASHPILOT_DATA_DIR".into(),
                host.path("data").into_os_string(),
            ),
            (
                "CASHPILOT_FLEET_DIR".into(),
                host.path("fleet").into_os_string(),
            ),
            ("CASHPILOT_PORT".into(), "9000".into()),
        ];
        pairs.extend(url.clone().map(|url| ("CASHPILOT_WORKER_URL".into(), url)));
        let (report, _) = check::worker(&Env::from_os_pairs(pairs), "n");
        let has = |level| {
            report
                .findings
                .iter()
                .any(|f| f.key == "CASHPILOT_PORT" && f.level == level)
        };
        let (warned, ignored) = (has(Level::Warn), has(Level::Ignored));
        assert_eq!(
            (warned, ignored),
            (used, !used),
            "{url:?}: {:?}",
            report.findings
        );
    }
}

// Gemini round 3, item 3: a refused key that is not UTF-8 is not "set": it
// shows as rejected, and the start refuses.
#[test]
fn a_refused_value_that_is_not_utf8_is_not_set() {
    let mut seen = 0;
    for role in [Role::Server, Role::Worker] {
        for key in schema::keys().iter().filter(|k| {
            role.reads(k)
                && !k.secret
                && k.invalid == schema::Invalid::Refuse
                && k.status == schema::Status::Keep
        }) {
            let host = Host::new();
            let env = env_with(&host, key.name, not_utf8("abcd"));
            let (report, started) = run_role(role, &env);
            let Some(entry) = report.entry(key.name) else {
                continue;
            };
            if !report.findings.iter().any(|f| f.key == key.name) {
                continue; // not read by this role's parse
            }
            assert!(!started, "{}", key.name);
            assert_eq!(report.exit_code(), 1, "{}", key.name);
            assert!(
                entry.rejected && entry.value.is_none(),
                "{}: {entry:?}",
                key.name
            );
            let (json, _) = check::run(role, &["--json".into()], &env, "n");
            let json: Value = serde_json::from_str(&json).unwrap();
            let shown = json["settings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["key"] == key.name)
                .unwrap();
            assert_eq!(shown["set"], false, "{}: {shown}", key.name);
            let (text, _) = check::run(role, &[], &env, "n");
            assert!(
                text.contains(&format!("{} = (rejected)", key.name)),
                "{text}"
            );
            seen += 1;
        }
    }
    assert!(seen >= 4, "{seen}");
}

// Gemini round 3, item 5: one refusal for a CAPTCHA secret whose _FILE is
// missing, not a second "expected a secret key" on top.
#[test]
fn a_missing_captcha_secret_file_is_refused_once() {
    let host = Host::new();
    let env = host.env(&[
        ("CASHPILOT_CAPTCHA_PROVIDER", "turnstile"),
        ("CASHPILOT_CAPTCHA_SITE_KEY", "site"),
        ("CASHPILOT_CAPTCHA_SECRET_KEY_FILE", "/nonexistent/captcha"),
    ]);
    let (report, started) = check::server(&env);
    assert!(started.is_none());
    let refusals: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.level == Level::Refuse && f.key.starts_with("CASHPILOT_CAPTCHA"))
        .collect();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
}

// Gemini item 4: the encryption key and its _FILE name are checked as UTF-8
// before use. A stored key still wins over a bad variable, as in 3.x.
#[test]
fn an_encryption_key_that_is_not_utf8_is_named() {
    let bad = || not_utf8("abcd");
    for (key, stored, level, message) in [
        (
            "CASHPILOT_ENCRYPTION_KEY_FILE",
            false,
            Level::Refuse,
            "CASHPILOT_ENCRYPTION_KEY_FILE: expected a UTF-8 path (from the environment)",
        ),
        (
            "CASHPILOT_ENCRYPTION_KEY",
            false,
            Level::Refuse,
            "CASHPILOT_ENCRYPTION_KEY: expected UTF-8 text (from the environment)",
        ),
        (
            "CASHPILOT_ENCRYPTION_KEY",
            true,
            Level::Warn,
            "CASHPILOT_ENCRYPTION_KEY is not UTF-8 text and is ignored; the key stored in ",
        ),
    ] {
        let host = Host::new();
        if stored {
            host.write("data/.fernet_key", FERNET_A);
        }
        let env = Env::from_os_pairs([
            (
                "CASHPILOT_DATA_DIR".into(),
                host.path("data").into_os_string(),
            ),
            (key.into(), bad()),
        ]);
        let (report, started) = check::server(&env);
        let text = format!("{:?}", report.findings);
        assert!(!text.contains('\u{FFFD}'), "{key}: {text}");
        assert!(
            messages(&report, level)
                .iter()
                .any(|m| m.starts_with(message)),
            "{key}: {text}"
        );
        assert_eq!(started.is_some(), stored, "{key}: {text}");
    }
}

// CR 4909564472: token enrolment never touches the stored key file, which
// could be a pipe with no writer. CodeRabbit review 6329782319: nor does a
// start with a key set, and no start opens a stored key that is not a
// regular file. Each runs in a child process that is killed after ten
// seconds, so a blocking open fails the test and never hangs its cleanup.
#[cfg(unix)]
#[test]
fn an_enrolling_worker_never_reads_the_stored_key() {
    in_child("an_enrolling_worker_never_reads_the_stored_key", || {
        let host = fifo_host();
        let (report, _) = check::worker(&host.env(&[("CASHPILOT_ENROLL_TOKEN", "t")]), "n");
        assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Unset);
    });
}

#[cfg(unix)]
#[test]
fn an_enrolling_worker_with_a_key_never_reads_the_stored_key() {
    in_child(
        "an_enrolling_worker_with_a_key_never_reads_the_stored_key",
        || {
            let host = fifo_host();
            let env = host.env(&[("CASHPILOT_ENROLL_TOKEN", "t"), ("CASHPILOT_API_KEY", "k")]);
            let (report, _) = check::worker(&env, "n");
            assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Environment);
        },
    );
}

#[cfg(unix)]
#[test]
fn a_stored_key_that_is_not_a_regular_file_is_never_opened() {
    in_child(
        "a_stored_key_that_is_not_a_regular_file_is_never_opened",
        || {
            let host = fifo_host();
            let (report, _) = check::worker(&host.env(&[]), "n");
            assert!(
                messages(&report, Level::Warn)
                    .iter()
                    .any(|m| m.contains("cannot be read (not a regular file)")),
                "{:?}",
                report.findings
            );
            let (report, _) = check::server(&host.env(&[("CASHPILOT_API_KEY", "k")]));
            assert_eq!(source(&report, "CASHPILOT_API_KEY"), Source::Environment);
            let (report, _) = check::server(&host.env(&[]));
            assert!(
                messages(&report, Level::Warn)
                    .iter()
                    .any(|m| m.contains("cannot be read (not a regular file)")),
                "{:?}",
                report.findings
            );
        },
    );
}

// CodeRabbit review 6329782319: the report names the port the start
// advertises, from the same parse.
#[test]
fn the_reported_worker_address_uses_the_advertised_port() {
    let host = Host::new();
    let value = |pairs: &[(&str, &str)]| {
        let (report, settings) = check::worker(&host.env(pairs), "n");
        let url = settings.map(|s| s.advertised_url("10.0.0.1"));
        let entry = report
            .entries
            .iter()
            .find(|e| e.key == "CASHPILOT_WORKER_URL")
            .unwrap();
        (entry.value.as_ref().map(|v| v.as_str().to_owned()), url)
    };
    assert_eq!(
        value(&[]),
        (
            Some("this machine's address on port 8081".into()),
            Some("http://10.0.0.1:8081".into())
        )
    );
    assert_eq!(
        value(&[("CASHPILOT_PORT", "9000")]),
        (
            Some("this machine's address on port 9000".into()),
            Some("http://10.0.0.1:9000".into())
        )
    );
    let explicit = "http://worker.lan:7000";
    assert_eq!(
        value(&[
            ("CASHPILOT_PORT", "9000"),
            ("CASHPILOT_WORKER_URL", explicit)
        ]),
        (Some(explicit.into()), Some(explicit.into()))
    );
}

// CodeRabbit review 6329782319: the socket proxy skips an entry with
// surrounding spaces, but the worker trims it and uses it. The report names
// both, and never calls that entry unused by the worker.
#[test]
fn a_bind_entry_only_the_proxy_skips_shows_for_both() {
    let host = Host::new();
    let env = host.env(&[("CASHPILOT_PROXY_BIND_MOUNTS", "/mnt/x/a, /mnt/x/b/c")]);
    let (report, settings) = check::worker(&env, "n");
    let mounts = settings.unwrap().containers.mounts;
    let roots = mounts.allowed_volume_roots(|path| Some(path.to_owned()));
    assert!(roots.contains("/mnt/x/b/c"), "{roots:?}");
    let entry = report.entry("CASHPILOT_PROXY_BIND_MOUNTS").unwrap();
    assert_eq!(
        entry.value.as_ref().map(|v| v.as_str()),
        Some("/mnt/x/a on the socket proxy; /mnt/x/a,/mnt/x/b/c on the worker"),
    );
    let warned = messages(&report, Level::Warn);
    assert!(
        warned
            .iter()
            .any(|m| m.contains("the worker uses it trimmed")),
        "{warned:?}"
    );
    assert!(
        !warned.iter().any(|m| m.contains("that entry is skipped")),
        "{warned:?}"
    );
    let text = report.text();
    assert!(text.contains("/mnt/x/b/c on the worker"), "{text}");
}

// CodeRabbit review 6329782319 found five places where `check` said what the
// start does not do. The whole-entry comparison above holds runs of the
// report against each other; this holds the report's JSON entry and its text
// to the start's own resolved settings, one case per finding.
#[test]
fn the_report_text_and_json_say_what_the_start_uses() {
    fn line(out: &str, key: &str) -> String {
        let at = format!("  {key} = ");
        out.lines()
            .find(|l| l.starts_with(&at))
            .unwrap_or_default()
            .to_owned()
    }
    type Case = (&'static str, Box<dyn Fn(&Host)>);
    let mut cases: Vec<Case> = Vec::new();

    // An empty on-chain endpoint: the start has none.
    cases.push((
        "on-chain endpoint",
        Box::new(|host: &Host| {
            const CHAIN: &str = "CASHPILOT_ONCHAIN_URL_ETHEREUM";
            let env = host.env(&[(CHAIN, "")]);
            let started = check::server(&env).1.unwrap().onchain[CHAIN].is_some();
            let (entry, out) = entry_of(Role::Server, &env, CHAIN);
            assert_eq!(
                (entry["set"].as_bool(), &entry["source"]),
                (Some(started), &Value::from("off")),
                "{out}"
            );
            assert!(line(&out, CHAIN).contains(" = off "), "{out}");
        }),
    ));

    // A fixed egress address: the start never reads the lookup URL.
    cases.push((
        "egress lookup",
        Box::new(|host: &Host| {
            const LOOKUP: &str = "CASHPILOT_EGRESS_IP_URL";
            for url in [None, Some("https://ip.example/")] {
                let mut pairs = vec![("CASHPILOT_EGRESS_IP", "1.1.1.1")];
                pairs.extend(url.map(|url| (LOOKUP, url)));
                let env = host.env(&pairs);
                let egress = check::worker(&env, "n").1.unwrap().egress;
                assert!(matches!(egress, Egress::Fixed(_)), "{egress:?}");
                let (entry, out) = entry_of(Role::Worker, &env, LOOKUP);
                assert_eq!(
                    (entry["set"].as_bool(), &entry["source"]),
                    (Some(false), &Value::from("unused")),
                    "{out}"
                );
                assert!(!out.contains("three public lookup services"), "{out}");
                assert!(line(&out, LOOKUP).contains("[not read"), "{out}");
            }
            // Detection that takes the lookup branch shows the services it asks.
            let env = host.env(&[]);
            let egress = check::worker(&env, "n").1.unwrap().egress;
            assert!(
                matches!(egress, Egress::Detect(ref urls) if urls.len() == 3),
                "{egress:?}"
            );
            let (entry, out) = entry_of(Role::Worker, &env, LOOKUP);
            assert_eq!(entry["value"], "three public lookup services", "{out}");
        }),
    ));

    // The advertised address: the port the start advertises.
    cases.push((
        "worker address",
        Box::new(|host: &Host| {
            const URL: &str = "CASHPILOT_WORKER_URL";
            for pairs in [&[][..], &[("CASHPILOT_PORT", "9000")][..]] {
                let env = host.env(pairs);
                let s = check::worker(&env, "n").1.unwrap();
                let port = s.advertised_port();
                assert!(s.advertised_url("h").ends_with(&format!(":{port}")));
                let shown = format!("this machine's address on port {port}");
                let (entry, out) = entry_of(Role::Worker, &env, URL);
                assert_eq!(entry["value"], shown.as_str(), "{out}");
                assert!(line(&out, URL).contains(&shown), "{out}");
            }
        }),
    ));

    // The bind list: every folder the worker uses from it shows.
    cases.push((
        "bind list",
        Box::new(|host: &Host| {
            const BINDS: &str = "CASHPILOT_PROXY_BIND_MOUNTS";
            let env = host.env(&[(BINDS, "/mnt/x/a, /mnt/x/b/c")]);
            let s = check::worker(&env, "n").1.unwrap();
            let roots = s
                .containers
                .mounts
                .allowed_volume_roots(|p| Some(p.to_owned()));
            let (entry, out) = entry_of(Role::Worker, &env, BINDS);
            for root in ["/mnt/x/a", "/mnt/x/b/c"] {
                assert!(roots.contains(root), "{roots:?}");
                assert!(entry["value"].as_str().unwrap().contains(root), "{out}");
                assert!(line(&out, BINDS).contains(root), "{out}");
            }
            assert!(!out.contains("that entry is skipped"), "{out}");
        }),
    ));

    // A missing data folder: the disposable start does not create it.
    cases.push((
        "data folder",
        Box::new(|host: &Host| {
            let missing = host.path("absent");
            let env = host.env(&[("CASHPILOT_DATA_DIR", missing.to_str().unwrap())]);
            for role in [Role::Server, Role::Worker] {
                let (_, out) = entry_of(role, &env, "CASHPILOT_DATA_DIR");
                assert!(out.contains("does not exist"), "{out}");
                assert!(!out.contains("creates"), "{out}");
                assert!(!missing.exists());
            }
        }),
    ));
    // Every case runs, so each one that disagrees is named.
    let failed: Vec<_> = cases
        .iter()
        .filter(|(_, case)| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(&Host::new()))).is_err()
        })
        .map(|(name, _)| *name)
        .collect();
    assert!(
        failed.is_empty(),
        "the report disagrees with the start on: {failed:?}"
    );
}

// A worker that does not enrol still reads its stored key and warns when the
// variable disagrees with it.
#[test]
fn a_worker_key_that_disagrees_with_the_stored_key_warns() {
    let host = Host::new();
    host.write("fleet/.fleet_key", "stored");
    let (report, _) = check::worker(&host.env(&[("CASHPILOT_API_KEY", "k")]), "n");
    assert!(
        messages(&report, Level::Warn)
            .iter()
            .any(|m| m.contains("differs from the key stored")),
        "{:?}",
        report.findings
    );
}

// Every key and secret file goes through one read that refuses a pipe: a
// `_FILE` and each stored key.
#[cfg(unix)]
#[test]
fn no_key_or_secret_file_that_is_a_pipe_is_opened() {
    in_child("no_key_or_secret_file_that_is_a_pipe_is_opened", || {
        let host = fifo_host();
        let fifo = host.path("fleet/.fleet_key");
        let fifo = fifo.to_str().unwrap();
        for name in [
            "CASHPILOT_SECRET_KEY_FILE",
            "CASHPILOT_ENCRYPTION_KEY_FILE",
            "CASHPILOT_API_KEY_FILE",
        ] {
            let (report, _) = check::server(&host.env(&[(name, fifo)]));
            assert!(
                messages(&report, Level::Refuse)
                    .iter()
                    .any(|m| m.contains(name) && m.contains("not a regular file")),
                "{name} {:?}",
                report.findings
            );
        }
        let (report, _) = check::worker(&host.env(&[("CASHPILOT_ENROLL_TOKEN_FILE", fifo)]), "n");
        assert!(
            messages(&report, Level::Refuse)
                .iter()
                .any(|m| m.contains("not a regular file")),
            "{:?}",
            report.findings
        );
        for stored in ["data/.secret_key", "data/.fernet_key"] {
            let made = std::process::Command::new("mkfifo")
                .arg(host.path(stored))
                .status()
                .unwrap();
            assert!(made.success());
        }
        let (report, _) = check::server(&host.env(&[("CASHPILOT_API_KEY", "k")]));
        assert!(
            messages(&report, Level::Refuse)
                .iter()
                .any(|m| m.contains(".fernet_key") && m.contains("not a regular file")),
            "{:?}",
            report.findings
        );
        assert!(
            matches!(
                source(&report, "CASHPILOT_SECRET_KEY"),
                Source::Generated(_)
            ),
            "{:?}",
            report.entries
        );
    });
}

/// Test folders with a pipe, which has no writer, as the stored fleet key.
#[cfg(unix)]
fn fifo_host() -> Host {
    let host = Host::new();
    let made = std::process::Command::new("mkfifo")
        .arg(host.path("fleet/.fleet_key"))
        .status()
        .unwrap();
    assert!(made.success());
    host
}

/// Runs `body` in a child copy of this test binary, filtered to the test
/// `name`, and kills the child after ten seconds. A blocking open then fails
/// the test, and nothing in this process waits on the pipe.
#[cfg(unix)]
fn in_child(name: &str, body: impl FnOnce()) {
    if std::env::var_os("CPTEST_CHILD").is_some_and(|v| v == name) {
        body();
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env("CPTEST_CHILD", name)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{name} failed in its child process");
            return;
        }
        if std::time::Instant::now() > deadline {
            child.kill().ok();
            child.wait().ok();
            panic!("{name} blocked on a key file");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

// The cases of 3.x app/captcha.py:_is_placeholder.
#[test]
fn captcha_placeholders_match_3x() {
    use cashpilot_config::check::is_captcha_placeholder;
    for value in [
        "<your site key>",
        "Your Secret Key",
        "'your site key'",
        "CASHPILOT_CAPTCHA_SITE_KEY",
        "$CASHPILOT_CAPTCHA_SECRET_KEY",
        "${SITE}",
        "${}",
        "a>b",
    ] {
        assert!(is_captcha_placeholder(value), "{value}");
    }
    for value in ["0x4AAAAAAA", "${a}b", "$", "${", "$1abc", "real-key-value"] {
        assert!(!is_captcha_placeholder(value), "{value}");
    }
}

// 3.x `app/metrics.py` setup() warned at start; the server's access rule is
// `read_metrics_token` in apps/server/src/listener.rs.
#[test]
fn open_metrics_are_called_out_at_start_and_in_the_check() {
    const ON: (&str, &str) = ("CASHPILOT_METRICS_ENABLED", "true");
    const TOKEN: &str = "CASHPILOT_METRICS_TOKEN";
    let host = Host::new();
    let file = host.write("metrics-token", "scrape-test\n");
    let warned = |pairs: &[(&str, &str)]| {
        let (report, settings) = check::server(&host.env(pairs));
        assert!(settings.is_some(), "{pairs:?}: {:?}", report.findings);
        let warnings = messages(&report, Level::Warn);
        assert_eq!(report.startup_lines().count(), warnings.len(), "{pairs:?}");
        assert_eq!(
            report.exit_code(),
            if warnings.is_empty() { 0 } else { 2 },
            "{pairs:?}"
        );
        warnings
    };
    for open in [
        &[ON][..],
        &[ON, (TOKEN, "")],
        &[ON, ("CASHPILOT_METRICS_TOKEN_FILE", " ")],
    ] {
        let warnings = warned(open);
        assert_eq!(warnings.len(), 1, "{open:?}: {warnings:?}");
        for part in ["needs no login", "earnings", TOKEN, "reverse proxy"] {
            assert!(warnings[0].contains(part), "{part}: {warnings:?}");
        }
    }
    for silent in [
        &[ON, (TOKEN, "scrape-test")][..],
        // The server asks for a token of only spaces too.
        &[ON, (TOKEN, "   ")],
        &[ON, ("CASHPILOT_METRICS_TOKEN_FILE", file.as_str())],
        &[],
        &[("CASHPILOT_METRICS_ENABLED", "false")],
        &[(TOKEN, "scrape-test")],
    ] {
        assert_eq!(warned(silent), [""; 0], "{silent:?}");
    }
}

#[test]
fn an_unreadable_metrics_token_file_refuses_without_the_open_warning() {
    let host = Host::new();
    let missing = host.path("nowhere").display().to_string();
    let (report, settings) = check::server(&host.env(&[
        ("CASHPILOT_METRICS_ENABLED", "true"),
        ("CASHPILOT_METRICS_TOKEN_FILE", missing.as_str()),
    ]));
    assert!(settings.is_none());
    assert_eq!(messages(&report, Level::Refuse).len(), 1);
    assert_eq!(messages(&report, Level::Warn), [""; 0]);
}

// 3.x started and took the first key that matched. The start refuses through the same
// function (server-auth's `BearerKeys::validate`).
#[test]
fn two_access_keys_with_one_value_are_refused_by_name_only() {
    const READ: &str = "CASHPILOT_READONLY_API_KEY";
    const ADMIN: &str = "CASHPILOT_ADMIN_API_KEY";
    const FLEET: &str = "CASHPILOT_API_KEY";
    const SAME: &str = "one-value-for-two";
    let host = Host::new();
    let file = host.write("key", &format!("{SAME}\n"));
    let refused = |host: &Host, pairs: &[(&str, &str)]| {
        let env = host.env(pairs);
        let (report, settings) = check::server(&env);
        let refused = messages(&report, Level::Refuse);
        assert_eq!(settings.is_none(), !refused.is_empty(), "{pairs:?}");
        for args in [&["--upgrade".to_owned()][..], &["--json".to_owned()], &[]] {
            let (text, code) = check::run(Role::Server, args, &env, "n");
            assert_eq!(code == 1, !refused.is_empty(), "{pairs:?}: {text}");
            assert!(!text.contains(SAME), "{text}");
        }
        refused
    };
    let says = |first: &str, second: &str| {
        format!(
            "{first} and {second} have the same value, so the server cannot tell who is calling; give each key its own value"
        )
    };
    for (first, second) in [(READ, ADMIN), (READ, FLEET), (ADMIN, FLEET)] {
        let from_file = format!("{second}_FILE");
        for other in [
            (second, SAME),
            (second, " one-value-for-two "),
            (from_file.as_str(), file.as_str()),
        ] {
            assert_eq!(
                refused(&host, &[(first, SAME), other]),
                [says(first, second)]
            );
        }
    }
    let all = [(READ, SAME), (ADMIN, SAME), (FLEET, SAME)];
    assert_eq!(refused(&host, &all).len(), 3);
    let differ = [(READ, "read"), (ADMIN, "admin"), (FLEET, "fleet")];
    assert_eq!(refused(&host, &differ), [""; 0]);
    assert_eq!(refused(&host, &[(READ, ""), (ADMIN, " ")]), [""; 0]);

    // The key that the server made itself at an earlier start.
    host.write("fleet/.fleet_key", SAME);
    assert_eq!(refused(&host, &[(ADMIN, SAME)]), [says(ADMIN, FLEET)]);
    assert_eq!(refused(&host, &[(ADMIN, "admin")]), [""; 0]);
}
