//! No message, `check` line or debug output shows a credential from the
//! environment, whatever key it sits in and whatever shape it has.
use cashpilot_config::{
    Env,
    check::{self, Role},
    schema,
};
use std::fs;

const TRICKY: &[&str] = &[
    "http://user:hunter2@proxy",
    "socks5:user:hunter2@proxy:1080",
    "socks_5:user:hunter2@://proxy.example",
    // One slash: no host, the credential sits in the path (CR 4909564458).
    "tcp:/user:hunter2@nas.lan:2376",
    "ssh:/admin:hunter2@nas.lan",
    "unix:/user:hunter2@sock",
    "axeos://user:hunter2@192.168.1.50",
    // A list with one bad entry among good ones (CR 4909564441).
    "axeos://192.168.1.50,cgminer://u:hunter2@192.168.1.51:4028",
    "http://proxy/?key=hunter2",
    "http://proxy/#hunter2",
    "user:hunter2@host",
    "/data/user:hunter2@x",
    // A comma inside a password or a query, so a list split at commas
    // would show the tail (Gemini fix-diff check of afd0af5e, item 1).
    "http://proxy/?key=a,hunter2",
    "axeos://user:a,hunter2,b@192.168.1.50",
    "socks5://user:a,hunter2@proxy:1080",
    "http://user:a,hunter2@proxy",
    // The same with a colon, the separator of the colon lists.
    "http://proxy/?key=a:hunter2",
    "http://user:hunter2:more@proxy",
    "http://proxy/#a:hunter2",
    "/mnt/a:http://u:hunter2@x",
];

fn outputs(role: Role, env: &Env) -> String {
    let report = match role {
        Role::Server => check::server(env).0,
        Role::Worker => check::worker(env, "n").0,
    };
    let lines: Vec<_> = report.startup_lines().map(|f| f.to_string()).collect();
    let (text, _) = check::run(role, &[], env, "n");
    let (json, _) = check::run(role, &["--json".into()], env, "n");
    // Debug prints every field of every finding, refusal and read, so a
    // field added later is scanned too.
    let parsed = match role {
        Role::Server => {
            let l = cashpilot_config::ServerSettings::read(env);
            format!("{:?}\n{:?}\n{:?}", l.findings, l.refusals, l.reads)
        }
        Role::Worker => {
            let l = cashpilot_config::WorkerSettings::read(env, "n");
            format!("{:?}\n{:?}\n{:?}", l.findings, l.refusals, l.reads)
        }
    };
    format!(
        "{}\n{text}\n{json}\n{:?}\n{:?}\n{parsed}",
        lines.join("\n"),
        report.findings,
        report.entries
    )
}

// Every key either role reads, the `_FILE` names included.
#[test]
fn no_key_shows_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["data", "fleet"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let base = |name: &str| dir.path().join(name).display().to_string();
    let mut seen = 0;
    for role in [Role::Server, Role::Worker] {
        let mut names: Vec<String> = Vec::new();
        for key in schema::keys().iter().filter(|k| role.reads(k)) {
            names.push(key.name.to_owned());
            if let Some(file) = key.file_name() {
                names.push(file);
            }
        }
        for name in &names {
            for raw in TRICKY {
                let mut pairs = vec![
                    ("CASHPILOT_DATA_DIR".to_owned(), base("data")),
                    ("CASHPILOT_FLEET_DIR".to_owned(), base("fleet")),
                ];
                pairs.retain(|(k, _)| k != name);
                pairs.push((name.clone(), (*raw).to_owned()));
                let out = outputs(role, &Env::from_pairs(pairs));
                assert!(!out.contains("hunter2"), "{name}={raw:?}:\n{out}");
                seen += 1;
            }
        }
    }
    assert!(seen > 100 * TRICKY.len(), "{seen}");
}

// Gemini round 4, item 2: the name of a variable that is not a setting
// reaches a finding's key, so it goes through the gate too.
#[test]
fn no_variable_name_shows_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["data", "fleet"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let base = |name: &str| dir.path().join(name).display().to_string();
    for role in [Role::Server, Role::Worker] {
        for raw in TRICKY {
            let name = format!("CASHPILOT_{raw}");
            let env = Env::from_pairs([
                ("CASHPILOT_DATA_DIR".to_owned(), base("data")),
                ("CASHPILOT_FLEET_DIR".to_owned(), base("fleet")),
                (name.clone(), "x".to_owned()),
            ]);
            let out = outputs(role, &env);
            assert!(out.contains("<name hidden>"), "{name}:\n{out}");
            assert!(!out.contains("hunter2"), "{name}:\n{out}");
        }
    }
}

// A valid local socket still shows, so the owner can read their own setting.
#[test]
fn a_plain_socket_or_url_still_shows() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    fs::create_dir(dir.path().join("fleet")).unwrap();
    for (key, raw) in [
        ("DOCKER_HOST", "unix:///var/run/docker.sock"),
        ("DOCKER_HOST", "npipe:////./pipe/docker_engine"),
        ("DOCKER_HOST", "tcp://nas.lan:2376"),
        ("CASHPILOT_UI_URL", "http://ui.lan:8080"),
    ] {
        let env = Env::from_pairs([
            (
                "CASHPILOT_DATA_DIR",
                dir.path().join("data").display().to_string(),
            ),
            (
                "CASHPILOT_FLEET_DIR",
                dir.path().join("fleet").display().to_string(),
            ),
            (key, raw.to_owned()),
        ]);
        let (report, _) = check::worker(&env, "n");
        assert_eq!(
            report.entry(key).unwrap().value.as_deref(),
            Some(raw),
            "{key}"
        );
    }
}

fn worker_out(key: &str, raw: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    fs::create_dir(dir.path().join("fleet")).unwrap();
    let env = Env::from_pairs([
        (
            "CASHPILOT_DATA_DIR",
            dir.path().join("data").display().to_string(),
        ),
        (
            "CASHPILOT_FLEET_DIR",
            dir.path().join("fleet").display().to_string(),
        ),
        (key, raw.to_owned()),
    ]);
    outputs(Role::Worker, &env)
}

// CR 4909564441: a rejected miner address keeps its credentials hidden. A
// comma can sit inside a password, so one hidden entry hides the whole list;
// a list without credentials still shows as it is.
#[test]
fn a_miner_list_hides_credentials() {
    for raw in [
        "axeos://192.168.1.50,cgminer://u:hunter2@192.168.1.51:4028",
        "axeos://user:a,hunter2,b@192.168.1.50",
    ] {
        let out = worker_out("CASHPILOT_MINERS", raw);
        assert!(!out.contains("hunter2"), "{out}");
    }
    let clean = "axeos://192.168.1.50,cgminer://192.168.1.51:4028";
    assert!(worker_out("CASHPILOT_MINERS", clean).contains(clean));
}

// A comma in a query of a list key: the startup warning, check and the
// deferred error all hide the whole value.
#[test]
fn a_comma_in_a_list_value_hides_the_tail() {
    let out = worker_out("CASHPILOT_CONTAINER_DNS", "http://proxy/?token=a,hunter2");
    assert!(!out.contains("hunter2"), "{out}");
    let settings = cashpilot_config::WorkerSettings::parse("n", |k| {
        (k == "CASHPILOT_CONTAINER_DNS").then_some("http://proxy/?token=a,hunter2")
    })
    .unwrap();
    let error = settings.containers.dns(Some("bridge")).unwrap_err();
    assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
}

// CR 4909564458: one slash after the scheme puts the credential in a path.
#[test]
fn a_malformed_docker_host_hides_credentials() {
    for raw in [
        "tcp:/user:hunter2@nas.lan:2376",
        "ssh:/admin:hunter2@nas.lan",
    ] {
        let out = worker_out("DOCKER_HOST", raw);
        assert!(!out.contains("hunter2"), "{raw}: {out}");
    }
}

// A deferred error (shown when the setting is used, not at start) hides
// credentials the same way the start's own message does.
#[test]
fn a_deferred_error_hides_credentials() {
    use cashpilot_config::{ServerSettings, WorkerSettings};
    let raw = "user:hunter2@registry.lan/tunnel:latest";
    let worker = |key: &str, value: &str| {
        WorkerSettings::parse("n", |k| (k == key).then_some(value)).unwrap()
    };
    let mut errors = vec![
        worker("CASHPILOT_TUNNEL_IMAGE", raw)
            .containers
            .tunnel_image
            .unwrap_err(),
        worker("CASHPILOT_CONTAINER_DNS", "http://u:hunter2@dns")
            .containers
            .dns(Some("bridge"))
            .unwrap_err(),
        worker(
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            "http://u:hunter2@x",
        )
        .containers
        .runtime_overrides
        .unwrap_err(),
    ];
    let server =
        ServerSettings::parse(|k| (k == "CASHPILOT_FLEET_PORT").then_some("http://u:hunter2@x"))
            .unwrap();
    errors.push(server.fleet_port.unwrap_err());
    for error in errors {
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
