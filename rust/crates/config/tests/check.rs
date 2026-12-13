//! `check` (§3.9), the secrets order (§3.2) and matrix row 5 of §5.3: a
//! customised install keeps every value it sets.
use cashpilot_config::{
    Env, IpChecks, Level, Source,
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
        .map(|f| f.message.clone())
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
            "CASHPILOT_FLEET_DIR: {missing} does not exist, so no shared fleet key can be stored; set CASHPILOT_API_KEY or mount the folder"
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
        ("usage: cashpilot-worker check [--upgrade] [--json]\n", 64)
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
    assert_eq!(messages(&report, Level::Legacy).len(), 2);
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
        // Only the two disagreements with stored keys warn.
        let warned: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.level == Level::Warn)
            .map(|f| f.key.as_str())
            .collect();
        let expected: &[&str] = match role {
            Role::Server => &["CASHPILOT_ENCRYPTION_KEY", "CASHPILOT_API_KEY"],
            Role::Worker => &["CASHPILOT_API_KEY"],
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
                assert_eq!(entry.source, Source::Environment, "{name}");
                assert!(entry.read_only, "{name}");
            }
        }
    }
}
