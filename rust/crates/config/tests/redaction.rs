//! No message, `check` line or debug output shows a credential from the
//! environment, whatever key it sits in and whatever shape it has.
use cashpilot_config::{
    Env, Miner, Redacted, ServerSettings, Source, WorkerSettings,
    check::{self, Role},
    schema,
    secrets::{Resolved, Secret},
};
use regex::Regex;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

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
    // Debug prints every field of every finding, refusal, read and secret
    // source, so a field added later is scanned too.
    let parsed = match role {
        Role::Server => {
            let l = cashpilot_config::ServerSettings::read(env);
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                l.findings, l.refusals, l.reads, l.resolved, l.settings
            )
        }
        Role::Worker => {
            let l = cashpilot_config::WorkerSettings::read(env, "n");
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                l.findings, l.refusals, l.reads, l.resolved, l.settings
            )
        }
    };
    format!(
        "{}\n{text}\n{json}\n{:?}\n{:?}\n{parsed}\n{env:?}",
        lines.join("\n"),
        report.findings,
        report.entries
    )
}

struct CaptureSubscriber(Arc<Mutex<String>>);

struct FieldVisitor<'a>(&'a mut String);

impl tracing::field::Visit for FieldVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = writeln!(self.0, "{}={value:?}", field.name());
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        use std::fmt::Write;
        let _ = writeln!(self.0, "{}={value}", field.name());
    }
}

impl tracing::Subscriber for CaptureSubscriber {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut buf = self.0.lock().unwrap();
        event.record(&mut FieldVisitor(&mut buf));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn capture_debug<T: std::fmt::Debug>(out: &mut String, value: &T) {
    use std::fmt::Write;
    let _ = writeln!(out, "{value:?}");
    let _ = writeln!(out, "{value:#?}");
    tracing::info!(?value);
}

fn capture_debug_display<T: std::fmt::Debug + std::fmt::Display>(out: &mut String, value: &T) {
    use std::fmt::Write;
    let _ = writeln!(out, "{value:?}");
    let _ = writeln!(out, "{value:#?}");
    let _ = writeln!(out, "{value}");
    tracing::info!(?value, %value);
}

fn sentinel_env(dir: &Path) -> Env {
    Env::from_pairs([
        (
            "CASHPILOT_DATA_DIR".to_owned(),
            dir.join("data").display().to_string(),
        ),
        (
            "CASHPILOT_FLEET_DIR".to_owned(),
            dir.join("fleet").display().to_string(),
        ),
        (
            "CASHPILOT_SECRET_KEY".to_owned(),
            "SENTINEL-Env-secret_key".to_owned(),
        ),
        (
            "CASHPILOT_API_KEY".to_owned(),
            "SENTINEL-Env-api_key".to_owned(),
        ),
        (
            "CASHPILOT_ENCRYPTION_KEY".to_owned(),
            "SENTINEL-Env-encryption_key".to_owned(),
        ),
        (
            "CASHPILOT_CAPTCHA_SECRET_KEY".to_owned(),
            "SENTINEL-Env-captcha_secret_key".to_owned(),
        ),
        (
            "CASHPILOT_IP_REPUTATION_URL".to_owned(),
            "https://user:SENTINEL-ServerSettings-ip_reputation_url@reputation.example/{ip}"
                .to_owned(),
        ),
        (
            "CASHPILOT_ONCHAIN_URL_BITCOIN".to_owned(),
            "https://onchain.example/SENTINEL-ServerSettings-onchain".to_owned(),
        ),
        (
            "CASHPILOT_BASE_URL".to_owned(),
            "https://user:SENTINEL-ServerSettings-base_url@cp.example".to_owned(),
        ),
        (
            "DOCKER_HOST".to_owned(),
            "tcp://user:SENTINEL-Containers-docker_host@nas.lan:2376".to_owned(),
        ),
        (
            "CASHPILOT_UI_URL".to_owned(),
            "https://user:SENTINEL-WorkerSettings-ui_url@ui.example".to_owned(),
        ),
        (
            "CASHPILOT_WORKER_URL".to_owned(),
            "https://user:SENTINEL-WorkerSettings-worker_url@w.example".to_owned(),
        ),
        (
            "CASHPILOT_EGRESS_IP_URL".to_owned(),
            "https://user:SENTINEL-Egress-url@egress.example".to_owned(),
        ),
        (
            "CASHPILOT_MINERS".to_owned(),
            "axeos://user:SENTINEL-Miners-entry@192.168.1.50".to_owned(),
        ),
        (
            "CASHPILOT_TUNNEL_IMAGE".to_owned(),
            "user:SENTINEL-InvalidSetting-tunnel@registry.lan/tunnel:latest".to_owned(),
        ),
        (
            "CASHPILOT_COMPOSE_DIR".to_owned(),
            "/opt/SENTINEL-Mounts-compose@x".to_owned(),
        ),
        (
            "CASHPILOT_PROXY_BIND_MOUNTS".to_owned(),
            "/opt/SENTINEL-Mounts-bind@x".to_owned(),
        ),
        (
            "CASHPILOT_ALLOWED_VOLUME_ROOTS".to_owned(),
            "/opt/SENTINEL-Mounts-root@x".to_owned(),
        ),
        (
            "CASHPILOT_WORKER_ALLOWED_HOSTS".to_owned(),
            "sentinel-allowedhosts.example".to_owned(),
        ),
        (
            "CASHPILOT_FENCE_EXITS".to_owned(),
            "sentinel-fenceexits.example".to_owned(),
        ),
        (
            "CASHPILOT_http://u:SENTINEL-Env-varname@h".to_owned(),
            "SENTINEL-Env-unknown_val".to_owned(),
        ),
    ])
}

/// Every config, secret, and output type in `cashpilot-config` that can hold
/// environment or secret data, paired with a behavioural check that populates
/// it with `SENTINEL-...` values (with a positive control asserting the
/// sentinel is present before formatting) and formats it via Debug,
/// pretty-Debug, Display (where implemented), JSON (where serialized), and
/// tracing.
type CheckFn = fn(&Path, &mut String);

const REGISTRY: &[(&str, CheckFn)] = &[
    ("Secret", |_, out| {
        let s = Secret::new("SENTINEL-Secret-value");
        assert!(s.expose().contains("SENTINEL-Secret-value"));
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        capture_debug_display(out, &s);
    }),
    ("Resolved", |_, out| {
        let r = Resolved {
            secret: Some(Secret::new("SENTINEL-Resolved-secret")),
            source: Source::File(PathBuf::from("http://u:SENTINEL-Resolved-source@h/key")),
        };
        assert!(
            r.secret
                .as_ref()
                .unwrap()
                .expose()
                .contains("SENTINEL-Resolved-secret")
        );
        capture_debug(out, &r);
    }),
    ("Env", |dir, out| {
        let env = sentinel_env(dir);
        assert_eq!(
            env.raw("CASHPILOT_SECRET_KEY"),
            Some("SENTINEL-Env-secret_key")
        );
        capture_debug(out, &env);
    }),
    ("Source", |_, out| {
        for source in [
            Source::File(PathBuf::from("http://u:SENTINEL-Source-file@h")),
            Source::Stored(PathBuf::from("http://u:SENTINEL-Source-stored@h")),
            Source::Generated(PathBuf::from("http://u:SENTINEL-Source-generated@h")),
        ] {
            let has_sentinel = match &source {
                Source::File(p) | Source::Stored(p) | Source::Generated(p) => {
                    p.to_string_lossy().contains("SENTINEL-Source-")
                }
                _ => false,
            };
            assert!(has_sentinel);
            capture_debug(out, &source);
        }
    }),
    ("Common", |_, out| {
        let env = Env::from_pairs([
            ("CASHPILOT_DATA_DIR", "/tmp/SENTINEL-Common-data@x"),
            ("CASHPILOT_FLEET_DIR", "/tmp/SENTINEL-Common-fleet@x"),
        ]);
        let settings = ServerSettings::read(&env).settings.unwrap();
        assert!(
            settings
                .common
                .data_dir
                .to_string_lossy()
                .contains("SENTINEL-Common-data")
        );
        assert!(
            settings
                .common
                .fleet_dir
                .to_string_lossy()
                .contains("SENTINEL-Common-fleet")
        );
        capture_debug(out, &settings.common);
    }),
    ("Loaded", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        assert!(loaded.resolved.iter().any(|(_, r)| {
            r.secret
                .as_ref()
                .is_some_and(|s| s.expose().contains("SENTINEL-"))
        }));
        capture_debug(out, &loaded.settings);
        capture_debug(out, &loaded.findings);
        capture_debug(out, &loaded.refusals);
        capture_debug(out, &loaded.resolved);
        capture_debug(out, &loaded.reads);
        capture_debug(out, &loaded.used);
    }),
    ("ServerSettings", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        let settings = loaded.settings.as_ref().unwrap();
        assert!(
            settings
                .ip_reputation_url
                .as_ref()
                .unwrap()
                .expose()
                .contains("SENTINEL-ServerSettings-ip_reputation_url")
        );
        assert!(
            settings
                .onchain
                .get("CASHPILOT_ONCHAIN_URL_BITCOIN")
                .and_then(|o| o.as_ref())
                .unwrap()
                .expose()
                .contains("SENTINEL-ServerSettings-onchain")
        );
        capture_debug(out, settings);
        capture_debug(out, &loaded.resolved);
    }),
    ("WorkerSettings", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = WorkerSettings::read(&env, "node");
        let settings = loaded.settings.as_ref().unwrap();
        assert!(
            settings
                .ui_url
                .as_deref()
                .unwrap()
                .contains("SENTINEL-WorkerSettings-ui_url")
        );
        capture_debug(out, settings);
    }),
    ("AllowedHosts", |dir, out| {
        let env = sentinel_env(dir);
        let settings = ServerSettings::read(&env).settings.unwrap();
        assert!(
            settings
                .worker_allowed_hosts
                .exact
                .contains("sentinel-allowedhosts.example")
        );
        let mut local = String::new();
        capture_debug(&mut local, &settings.worker_allowed_hosts);
        assert!(
            !local.to_ascii_lowercase().contains("sentinel-"),
            "AllowedHosts leaked sentinel:\n{local}"
        );
        out.push_str(&local);
    }),
    ("FenceExits", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        assert!(
            settings
                .fence_exits
                .names
                .iter()
                .any(|n| n == "sentinel-fenceexits.example")
        );
        let mut local = String::new();
        capture_debug(&mut local, &settings.fence_exits);
        assert!(
            !local.to_ascii_lowercase().contains("sentinel-"),
            "FenceExits leaked sentinel:\n{local}"
        );
        out.push_str(&local);
    }),
    ("Containers", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        assert!(
            settings
                .containers
                .docker_host
                .contains("SENTINEL-Containers-docker_host")
        );
        capture_debug(out, &settings.containers);
    }),
    ("Mounts", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        let mounts = &settings.containers.mounts;
        assert!(mounts.compose_dir.contains("SENTINEL-Mounts-compose"));
        assert!(
            mounts
                .proxy_bind_mounts
                .iter()
                .any(|p| p.contains("SENTINEL-Mounts-bind"))
        );
        assert!(
            mounts
                .proxy_bind_roots
                .iter()
                .any(|p| p.contains("SENTINEL-Mounts-compose"))
        );
        capture_debug(out, mounts);
    }),
    ("Egress", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        let has_sentinel = match &settings.egress {
            cashpilot_config::Egress::Detect(urls) => {
                urls.iter().any(|u| u.contains("SENTINEL-Egress-url"))
            }
            _ => false,
        };
        assert!(has_sentinel);
        capture_debug(out, &settings.egress);
    }),
    ("Miner", |_, out| {
        let m = Miner {
            protocol: "axeos",
            host: "192.168.1.50".into(),
            port: 80,
            url: "axeos://u:SENTINEL-Miner-url@192.168.1.50".into(),
        };
        assert!(m.url.contains("SENTINEL-Miner-url"));
        capture_debug(out, &m);
    }),
    ("Miners", |_, out| {
        let m = cashpilot_config::Miners {
            targets: vec![Miner {
                protocol: "axeos",
                host: "192.168.1.50".into(),
                port: 80,
                url: "axeos://u:SENTINEL-Miners-entry@192.168.1.50".into(),
            }],
            errors: Vec::new(),
        };
        assert!(m.targets[0].url.contains("SENTINEL-Miners-entry"));
        capture_debug(out, &m);
    }),
    ("Entry", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(report.entry("CASHPILOT_SECRET_KEY").unwrap().secret);
        for entry in &report.entries {
            capture_debug(out, entry);
        }
    }),
    ("Report", |dir, out| {
        let env = sentinel_env(dir);
        for report in [check::server(&env).0, check::worker(&env, "node").0] {
            assert!(!report.entries.is_empty());
            let json = serde_json::to_string(&report.json()).unwrap();
            out.push_str(&json);
            out.push('\n');
            for line in report.startup_lines() {
                capture_debug_display(out, line);
            }
        }
    }),
    ("Finding", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(!report.findings.is_empty());
        for finding in &report.findings {
            capture_debug_display(out, finding);
        }
    }),
    ("InvalidSetting", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        let err = settings.containers.tunnel_image.unwrap_err();
        assert!(err.got.is_some());
        capture_debug_display(out, &err);
    }),
    ("Shown", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(!report.findings.is_empty());
        for finding in &report.findings {
            capture_debug_display(out, &finding.message);
        }
    }),
    ("Read", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        let read = loaded.reads.get("CASHPILOT_BASE_URL");
        assert!(read.set);
        capture_debug(out, &read);
    }),
    ("Reads", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        assert!(loaded.reads.set("CASHPILOT_BASE_URL"));
        capture_debug(out, &loaded.reads);
    }),
    ("Redacted", |_, out| {
        let raw = "http://user:SENTINEL-Redacted-raw@proxy";
        let r = Redacted(raw);
        assert!(r.0.contains("SENTINEL-Redacted-raw"));
        capture_debug_display(out, &r);
    }),
];

/// Public and `pub(crate)` types in `src/` that hold no environment or secret
/// text: fixed-variant enums, schema metadata, internal parsers without Debug,
/// and doc-hidden wrappers.
const NON_CONFIG_PUB_TYPES: &[&str] = &[
    "CaptchaProvider",
    "Ctx",
    "Default",
    "FenceBackend",
    "FileError",
    "Invalid",
    "IpChecks",
    "Isolation",
    "Key",
    "Kind",
    "Level",
    "MinerError",
    "NetworkType",
    "Reader",
    "Role",
    "Safe",
    "Status",
    "Type",
];

fn rs_files_under(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rs_files_under(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, fs::read_to_string(&path).unwrap()));
        }
    }
}

fn pub_types_in(text: &str) -> Vec<String> {
    let re = Regex::new(r"(?m)^\s*pub(?:\([^)]*\))?\s+(?:struct|enum|union)\s+(\w+)").unwrap();
    re.captures_iter(text).map(|c| c[1].to_owned()).collect()
}

fn disallowed_constructs_in(file: &str, text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let include_re = Regex::new(r"\binclude\s*!").unwrap();
    if include_re.is_match(text) {
        problems.push(format!("{file}: `include!` hides source from the walk"));
    }
    let path_re = Regex::new(r"#!?\[[^\]]*\bpath\s*=").unwrap();
    if path_re.is_match(text) {
        problems.push(format!(
            "{file}: `#[path = ...]` hides source from the walk"
        ));
    }
    let macro_re = Regex::new(r"\bmacro_rules\s*!\s*(\w+)\s*\{").unwrap();
    let type_re = Regex::new(r"\b(?:struct|enum|union)\b").unwrap();
    for cap in macro_re.captures_iter(text) {
        let name = &cap[1];
        let start = cap.get(0).unwrap().end();
        let mut depth = 1usize;
        let mut end = text.len();
        for (offset, ch) in text[start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        if type_re.is_match(&text[start..end]) {
            problems.push(format!(
                "{file}: `macro_rules! {name}` defines a struct, enum or union"
            ));
        }
    }
    problems
}

fn plain_secret_fields_in(file: &str, text: &str) -> Vec<String> {
    // Public client-side CAPTCHA site key (Type::Text in schema.rs, not a secret).
    const PUBLIC_KEY_FIELDS: &[(&str, &str)] = &[("server.rs", "captcha_site_key")];
    let re = Regex::new(
        r"(?mi)^\s*(?:pub(?:\([^)]*\))?\s+)?(\w*(?:key|secret|token|password|credential)\w*)\s*:\s*((?:Option\s*<\s*)?(?:(?:std::string::|alloc::string::)?String\b|Box\s*<\s*str\s*>|(?:std::borrow::)?Cow\s*<\s*(?:'\w+\s*,\s*)?str\s*>)\s*>?)",
    )
    .unwrap();
    re.captures_iter(text)
        .filter_map(|cap| {
            let field = &cap[1];
            if PUBLIC_KEY_FIELDS.contains(&(file, field)) {
                return None;
            }
            Some(format!("{file}: `{field}: {}`", cap[2].trim()))
        })
        .collect()
}

fn check_coverage_dir(root: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    rs_files_under(root, root, &mut files);
    let mut discovered = BTreeSet::new();
    let mut disallowed = Vec::new();
    for (rel, text) in &files {
        for name in pub_types_in(text) {
            discovered.insert(name);
        }
        disallowed.extend(disallowed_constructs_in(rel, text));
    }
    if !disallowed.is_empty() {
        return Err(format!("disallowed constructs:\n{}", disallowed.join("\n")));
    }
    let registered: BTreeSet<&str> = REGISTRY
        .iter()
        .map(|(n, _)| *n)
        .chain(NON_CONFIG_PUB_TYPES.iter().copied())
        .collect();
    if registered.len() != REGISTRY.len() + NON_CONFIG_PUB_TYPES.len() {
        return Err("duplicate entry in REGISTRY or NON_CONFIG_PUB_TYPES".into());
    }
    let missing: Vec<_> = discovered
        .iter()
        .filter(|t| !registered.contains(t.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "register these pub types in REGISTRY (or NON_CONFIG_PUB_TYPES if they hold no env data): {missing:?}"
        ));
    }
    let stale: Vec<_> = registered
        .iter()
        .filter(|t| !discovered.contains(**t))
        .collect();
    if !stale.is_empty() {
        return Err(format!("registered but gone from src/: {stale:?}"));
    }
    Ok(())
}

#[test]
fn all_registered_config_types_redact_sentinels() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["data", "fleet"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let traced = Arc::new(Mutex::new(String::new()));
    let subscriber = CaptureSubscriber(Arc::clone(&traced));
    let mut formatted = String::new();
    tracing::subscriber::with_default(subscriber, || {
        for (name, check) in REGISTRY {
            let mut buf = String::new();
            check(dir.path(), &mut buf);
            assert!(
                !buf.contains("SENTINEL-"),
                "{name} leaked a sentinel in formatted/JSON output:\n{buf}"
            );
            formatted.push_str(&buf);
        }
    });
    let traced_out = traced.lock().unwrap();
    assert!(
        !traced_out.contains("SENTINEL-"),
        "a sentinel leaked into tracing output:\n{traced_out}"
    );
    assert!(
        formatted.contains("[REDACTED]") && traced_out.contains("[REDACTED]"),
        "expected [REDACTED] to appear in both formatted and tracing output"
    );
}

#[test]
fn every_pub_config_type_is_in_the_registry() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    if let Err(err) = check_coverage_dir(&src) {
        panic!("{err}");
    }
}

#[test]
fn coverage_check_catches_every_escape_shape() {
    // 1. Subfolder module
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/nested.rs"), "pub struct SubType;").unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(err.contains("SubType"), "missed subfolder type: {err}");

    // 2. Macro-made type
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("lib.rs"),
        "macro_rules! mk { () => { pub struct MacroMade; }; }",
    )
    .unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(
        err.contains("macro_rules! mk"),
        "missed macro-made type: {err}"
    );

    // 3. Inline pub mod
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("lib.rs"),
        "pub mod inner {\n    pub struct InlineType;\n}",
    )
    .unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(
        err.contains("InlineType"),
        "missed inline pub mod type: {err}"
    );

    // 4. pub(crate) type
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.rs"), "pub(crate) struct CrateOnly;").unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(err.contains("CrateOnly"), "missed pub(crate) type: {err}");

    // 5. Type in schema.rs (no longer skipped)
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("schema.rs"), "pub struct SchemaExtra;").unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(err.contains("SchemaExtra"), "missed schema.rs type: {err}");

    // 6. include! and #[path = ...]
    for (src, needle) in [
        ("include!(\"other.rs\");", "include!"),
        ("#[path = \"other.rs\"]\nmod hidden;", "#[path"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(err.contains(needle), "missed {needle}: {err}");
    }
}

#[test]
fn no_plain_string_secret_fields_in_config() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files_under(&src, &src, &mut files);
    let mut bad = Vec::new();
    for (file, text) in &files {
        bad.extend(plain_secret_fields_in(file, text));
    }
    assert!(
        bad.is_empty(),
        "use secrets::Secret instead of plain String for secret fields:\n{}",
        bad.join("\n")
    );
    // Probe: String, Option<String>, std::string::String, Box<str>, Cow<str>.
    for planted in [
        "pub api_key: String,",
        "pub secret_token: Option<String>,",
        "pub password: std::string::String,",
        "pub credential: Box<str>,",
        "pub auth_secret: Cow<'static, str>,",
    ] {
        assert!(
            !plain_secret_fields_in("planted.rs", planted).is_empty(),
            "missed plain secret field: {planted}"
        );
    }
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
                let out = format!(
                    "{}\n{:?}",
                    outputs(role, &Env::from_pairs(pairs)),
                    cashpilot_config::Redacted(raw)
                );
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
