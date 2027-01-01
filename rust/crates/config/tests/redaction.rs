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
    ("secrets::Secret", |_, out| {
        let s = Secret::new("SENTINEL-Secret-value");
        assert!(s.expose().contains("SENTINEL-Secret-value"));
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        capture_debug_display(out, &s);
    }),
    ("secrets::Resolved", |_, out| {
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
    ("env::Env", |dir, out| {
        let env = sentinel_env(dir);
        assert_eq!(
            env.raw("CASHPILOT_SECRET_KEY"),
            Some("SENTINEL-Env-secret_key")
        );
        capture_debug(out, &env);
    }),
    ("env::Source", |_, out| {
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
    ("server::ServerSettings", |dir, out| {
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
    ("worker::WorkerSettings", |dir, out| {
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
    ("addresses::AllowedHosts", |dir, out| {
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
    ("addresses::FenceExits", |dir, out| {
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
    ("containers::Containers", |dir, out| {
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
    ("containers::Mounts", |dir, out| {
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
    ("worker::Egress", |dir, out| {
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
    ("miners::Miner", |_, out| {
        let m = Miner {
            protocol: "axeos",
            host: "192.168.1.50".into(),
            port: 80,
            url: "axeos://u:SENTINEL-Miner-url@192.168.1.50".into(),
        };
        assert!(m.url.contains("SENTINEL-Miner-url"));
        capture_debug(out, &m);
    }),
    ("miners::Miners", |_, out| {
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
    ("check::Entry", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(report.entry("CASHPILOT_SECRET_KEY").unwrap().secret);
        for entry in &report.entries {
            capture_debug(out, entry);
        }
    }),
    ("check::Report", |dir, out| {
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
    ("grammar::Finding", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(!report.findings.is_empty());
        for finding in &report.findings {
            capture_debug_display(out, finding);
        }
    }),
    ("grammar::InvalidSetting", |dir, out| {
        let env = sentinel_env(dir);
        let settings = WorkerSettings::read(&env, "node").settings.unwrap();
        let err = settings.containers.tunnel_image.unwrap_err();
        assert!(err.got.is_some());
        capture_debug_display(out, &err);
    }),
    ("grammar::Shown", |dir, out| {
        let env = sentinel_env(dir);
        let (report, _) = check::server(&env);
        assert!(!report.findings.is_empty());
        for finding in &report.findings {
            capture_debug_display(out, &finding.message);
        }
    }),
    ("grammar::Read", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        let read = loaded.reads.get("CASHPILOT_BASE_URL");
        assert!(read.set);
        capture_debug(out, &read);
    }),
    ("grammar::Reads", |dir, out| {
        let env = sentinel_env(dir);
        let loaded = ServerSettings::read(&env);
        assert!(loaded.reads.set("CASHPILOT_BASE_URL"));
        capture_debug(out, &loaded.reads);
    }),
    ("grammar::Redacted", |_, out| {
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
    "server::CaptchaProvider",
    "grammar::Ctx",
    "schema::Default",
    "worker::FenceBackend",
    "secrets::FileError",
    "schema::Invalid",
    "server::IpChecks",
    "worker::Isolation",
    "schema::Key",
    "schema::Kind",
    "grammar::Level",
    "LogConfig",
    "LogFormat",
    "LogLevel",
    "miners::MinerError",
    "worker::NetworkType",
    "secrets::Reader",
    "check::Role",
    "schema::Role",
    "grammar::Safe",
    "schema::Status",
    "schema::Type",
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Delim {
    Brace,
    Paren,
    Bracket,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Token {
    Ident { name: String, raw: bool },
    Punct(char),
    Literal,
    Group(Delim, Vec<Token>),
}

impl Token {
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self, Token::Ident { name, raw: false } if name == kw)
    }

    fn ident_name(&self) -> Option<&str> {
        match self {
            Token::Ident { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn try_raw_string(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(chars.get(i), Some('b' | 'c')) && chars.get(i + 1) == Some(&'r') {
        i += 2;
    } else if chars.get(i) == Some(&'r') {
        i += 1;
    } else {
        return None;
    }
    let mut hashes = 0usize;
    while chars.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    while i < chars.len() {
        if chars[i] == '"' {
            let mut close = 0usize;
            while close < hashes && chars.get(i + 1 + close) == Some(&'#') {
                close += 1;
            }
            if close == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(chars.len())
}

fn skip_quoted(chars: &[char], i: &mut usize, quote: char) {
    while *i < chars.len() {
        if chars[*i] == '\\' {
            *i += 2;
        } else if chars[*i] == quote {
            *i += 1;
            break;
        } else {
            *i += 1;
        }
    }
}

fn tokenize_slice(chars: &[char], i: &mut usize, closing: Option<char>) -> Vec<Token> {
    let mut tokens = Vec::new();
    while *i < chars.len() {
        let c = chars[*i];
        if c.is_whitespace() {
            *i += 1;
            continue;
        }
        if Some(c) == closing {
            *i += 1;
            return tokens;
        }
        // Line comment.
        if c == '/' && chars.get(*i + 1) == Some(&'/') {
            *i += 2;
            while *i < chars.len() && chars[*i] != '\n' {
                *i += 1;
            }
            continue;
        }
        // Nested block comment.
        if c == '/' && chars.get(*i + 1) == Some(&'*') {
            *i += 2;
            let mut depth = 1usize;
            while *i < chars.len() && depth > 0 {
                if chars[*i] == '/' && chars.get(*i + 1) == Some(&'*') {
                    depth += 1;
                    *i += 2;
                } else if chars[*i] == '*' && chars.get(*i + 1) == Some(&'/') {
                    depth -= 1;
                    *i += 2;
                } else {
                    *i += 1;
                }
            }
            continue;
        }
        // Raw string / byte raw string / c raw string.
        if let Some(end) = try_raw_string(chars, *i) {
            *i = end;
            tokens.push(Token::Literal);
            continue;
        }
        // Raw identifier: r#ident.
        if c == 'r'
            && chars.get(*i + 1) == Some(&'#')
            && chars.get(*i + 2).copied().is_some_and(is_ident_start)
        {
            *i += 2;
            let start = *i;
            while *i < chars.len() && is_ident_continue(chars[*i]) {
                *i += 1;
            }
            let name: String = chars[start..*i].iter().collect();
            tokens.push(Token::Ident { name, raw: true });
            continue;
        }
        // Byte or c string literal: b"...", c"...".
        if matches!(c, 'b' | 'c') && chars.get(*i + 1) == Some(&'"') {
            *i += 2;
            skip_quoted(chars, i, '"');
            tokens.push(Token::Literal);
            continue;
        }
        // Byte char literal: b'a', b'\''...
        if c == 'b' && chars.get(*i + 1) == Some(&'\'') {
            *i += 2;
            skip_quoted(chars, i, '\'');
            tokens.push(Token::Literal);
            continue;
        }
        // Normal string literal.
        if c == '"' {
            *i += 1;
            skip_quoted(chars, i, '"');
            tokens.push(Token::Literal);
            continue;
        }
        // Char literal vs lifetime.
        if c == '\'' {
            if chars.get(*i + 1) == Some(&'\\') {
                *i += 2;
                skip_quoted(chars, i, '\'');
                tokens.push(Token::Literal);
                continue;
            }
            if chars.get(*i + 1).is_some() && chars.get(*i + 2) == Some(&'\'') {
                *i += 3;
                tokens.push(Token::Literal);
                continue;
            }
            *i += 1;
            tokens.push(Token::Punct('\''));
            continue;
        }
        // Delimited groups.
        if let Some((delim, close)) = match c {
            '{' => Some((Delim::Brace, '}')),
            '(' => Some((Delim::Paren, ')')),
            '[' => Some((Delim::Bracket, ']')),
            _ => None,
        } {
            *i += 1;
            let inner = tokenize_slice(chars, i, Some(close));
            tokens.push(Token::Group(delim, inner));
            continue;
        }
        // Identifier.
        if is_ident_start(c) {
            let start = *i;
            while *i < chars.len() && is_ident_continue(chars[*i]) {
                *i += 1;
            }
            let name: String = chars[start..*i].iter().collect();
            tokens.push(Token::Ident { name, raw: false });
            continue;
        }
        // Number literal.
        if c.is_ascii_digit() {
            while *i < chars.len() && is_ident_continue(chars[*i]) {
                *i += 1;
            }
            tokens.push(Token::Literal);
            continue;
        }
        *i += 1;
        tokens.push(Token::Punct(c));
    }
    tokens
}

fn tokenize(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    tokenize_slice(&chars, &mut i, None)
}

fn file_mod_path(rel: &str) -> Vec<String> {
    let stem = rel.strip_suffix(".rs").unwrap_or(rel);
    let mut parts: Vec<String> = stem
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if parts.as_slice() == ["lib"] || parts.as_slice() == ["main"] {
        return Vec::new();
    }
    if parts.last().is_some_and(|s| s == "mod") {
        parts.pop();
    }
    parts
}

fn qualify(mod_path: &[String], name: &str) -> String {
    if mod_path.is_empty() {
        name.to_owned()
    } else {
        format!("{}::{name}", mod_path.join("::"))
    }
}

fn split_top_level_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(tok, Token::Punct(',')) {
            parts.push(&tokens[start..idx]);
            start = idx + 1;
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn leading_path_segments(tokens: &[Token]) -> (Vec<&str>, usize, bool) {
    let mut i = 0;
    let mut leading_colons = false;
    if matches!(tokens.get(i), Some(Token::Punct(':')))
        && matches!(tokens.get(i + 1), Some(Token::Punct(':')))
    {
        leading_colons = true;
        i += 2;
    }
    let mut segs = Vec::new();
    while let Some(name) = tokens.get(i).and_then(Token::ident_name) {
        segs.push(name);
        i += 1;
        if matches!(tokens.get(i), Some(Token::Punct(':')))
            && matches!(tokens.get(i + 1), Some(Token::Punct(':')))
        {
            i += 2;
        } else {
            break;
        }
    }
    (segs, i, leading_colons)
}

fn is_debug_trait_path(segs: &[&str]) -> bool {
    segs.last() == Some(&"Debug")
}

fn check_attr_disallowed(file: &str, tokens: &[Token], disallowed: &mut Vec<String>) {
    let (segs, rest_idx, _) = leading_path_segments(tokens);
    if segs == ["path"] && matches!(tokens.get(rest_idx), Some(Token::Punct('='))) {
        disallowed.push(format!(
            "{file}: `#[path = ...]` hides source from the walk"
        ));
        return;
    }
    if segs == ["cfg_attr"] {
        if let Some(Token::Group(Delim::Paren, inner)) = tokens.get(rest_idx) {
            let parts = split_top_level_commas(inner);
            if parts.len() < 2 {
                disallowed.push(format!("{file}: malformed `cfg_attr`"));
                return;
            }
            // First argument to `cfg_attr(predicate, attr1, ...)` is the predicate;
            // only the emitted attributes after the first comma can be `path = ...`.
            for emitted in parts.into_iter().skip(1) {
                check_attr_disallowed(file, emitted, disallowed);
            }
        } else {
            disallowed.push(format!("{file}: malformed `cfg_attr`"));
        }
    }
}

fn attr_derives_debug(tokens: &[Token]) -> bool {
    let (segs, rest_idx, _) = leading_path_segments(tokens);
    let is_derive = matches!(
        segs.as_slice(),
        ["derive"] | ["core", "prelude", "v1", "derive"] | ["std", "prelude", "v1", "derive"]
    );
    if is_derive && let Some(Token::Group(Delim::Paren, inner)) = tokens.get(rest_idx) {
        for item in split_top_level_commas(inner) {
            let (trait_segs, _, _) = leading_path_segments(item);
            if is_debug_trait_path(&trait_segs) {
                return true;
            }
        }
    }
    if segs == ["cfg_attr"]
        && let Some(Token::Group(Delim::Paren, inner)) = tokens.get(rest_idx)
    {
        for emitted in split_top_level_commas(inner).into_iter().skip(1) {
            if attr_derives_debug(emitted) {
                return true;
            }
        }
    }
    false
}

fn attrs_derive_debug(attrs: &[&[Token]]) -> bool {
    attrs.iter().any(|attr| attr_derives_debug(attr))
}

fn attrs_is_cfg_test(attrs: &[&[Token]]) -> bool {
    attrs.iter().any(|attr| {
        let (segs, rest_idx, _) = leading_path_segments(attr);
        if segs == ["cfg"]
            && let Some(Token::Group(Delim::Paren, inner)) = attr.get(rest_idx)
        {
            return inner.len() == 1 && inner[0].is_kw("test");
        }
        false
    })
}

fn contains_type_keyword(tokens: &[Token]) -> bool {
    for tok in tokens {
        if tok.is_kw("struct") || tok.is_kw("enum") || tok.is_kw("union") {
            return true;
        }
        if let Token::Group(_, inner) = tok
            && contains_type_keyword(inner)
        {
            return true;
        }
    }
    false
}

fn parse_impl_debug(mod_path: &[String], header: &[Token]) -> Option<String> {
    let mut i = 0;
    // Skip optional generic parameters: `impl<...>`.
    if matches!(header.get(i), Some(Token::Punct('<'))) {
        let mut angle = 0usize;
        while i < header.len() {
            match header[i] {
                Token::Punct('<') => angle += 1,
                Token::Punct('>') => {
                    angle -= 1;
                    i += 1;
                    if angle == 0 {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
    }
    // Find top-level `for` outside `<...>`.
    let mut angle = 0usize;
    let mut for_idx = None;
    for (idx, tok) in header.iter().enumerate().skip(i) {
        match tok {
            Token::Punct('<') => angle += 1,
            Token::Punct('>') => angle = angle.saturating_sub(1),
            _ if angle == 0 && tok.is_kw("for") => {
                for_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let for_idx = for_idx?;
    let (trait_segs, _, _) = leading_path_segments(&header[i..for_idx]);
    if !is_debug_trait_path(&trait_segs) {
        return None;
    }
    let self_tokens = &header[for_idx + 1..];
    let (self_segs, _, leading_colons) = leading_path_segments(self_tokens);
    if self_segs.is_empty() {
        return None;
    }
    if leading_colons {
        return Some(self_segs.join("::"));
    }
    match self_segs[0] {
        "crate" => Some(self_segs[1..].join("::")),
        "self" => {
            let mut full: Vec<&str> = mod_path.iter().map(String::as_str).collect();
            full.extend_from_slice(&self_segs[1..]);
            Some(full.join("::"))
        }
        "super" => {
            let mut full: Vec<&str> = mod_path.iter().map(String::as_str).collect();
            let mut idx = 0;
            while self_segs.get(idx) == Some(&"super") {
                full.pop();
                idx += 1;
            }
            full.extend_from_slice(&self_segs[idx..]);
            Some(full.join("::"))
        }
        _ => {
            let mut full: Vec<&str> = mod_path.iter().map(String::as_str).collect();
            full.extend_from_slice(&self_segs);
            Some(full.join("::"))
        }
    }
}

#[derive(Default)]
struct ScanResult {
    pub_types: BTreeSet<String>,
    debug_types: BTreeSet<String>,
    disallowed: Vec<String>,
}

fn scan_items(file: &str, mod_path: &mut Vec<String>, tokens: &[Token], out: &mut ScanResult) {
    let mut pending_attrs: Vec<&[Token]> = Vec::new();
    let mut is_pub = false;
    let mut i = 0;
    while i < tokens.len() {
        // Inner attribute: #![...].
        if matches!(tokens[i], Token::Punct('#'))
            && matches!(tokens.get(i + 1), Some(Token::Punct('!')))
            && let Some(Token::Group(Delim::Bracket, attr_tokens)) = tokens.get(i + 2)
        {
            check_attr_disallowed(file, attr_tokens, &mut out.disallowed);
            i += 3;
            continue;
        }
        // Outer attribute: #[...].
        if matches!(tokens[i], Token::Punct('#'))
            && let Some(Token::Group(Delim::Bracket, attr_tokens)) = tokens.get(i + 1)
        {
            check_attr_disallowed(file, attr_tokens, &mut out.disallowed);
            pending_attrs.push(attr_tokens.as_slice());
            i += 2;
            continue;
        }
        // Renaming `Debug` (e.g. `use std::fmt::Debug as D`) hides Debug impls.
        if tokens[i].ident_name() == Some("Debug")
            && tokens.get(i + 1).is_some_and(|t| t.is_kw("as"))
        {
            out.disallowed.push(format!(
                "{file}: renaming `Debug` with `as` hides Debug impls from the walk"
            ));
            i += 2;
            continue;
        }
        // Visibility modifier: `pub` or `pub(...)`.
        if tokens[i].is_kw("pub") {
            is_pub = true;
            i += 1;
            if matches!(tokens.get(i), Some(Token::Group(Delim::Paren, _))) {
                i += 1;
            }
            continue;
        }
        // `unsafe` may precede `impl`, `fn`, `trait`, or `extern`.
        if tokens[i].is_kw("unsafe") {
            i += 1;
            continue;
        }
        // Type definitions: struct, enum, union.
        if (tokens[i].is_kw("struct") || tokens[i].is_kw("enum") || tokens[i].is_kw("union"))
            && let Some(name) = tokens.get(i + 1).and_then(Token::ident_name)
        {
            let qualified = qualify(mod_path, name);
            if is_pub {
                out.pub_types.insert(qualified.clone());
            }
            if attrs_derive_debug(&pending_attrs) {
                out.debug_types.insert(qualified);
            }
            pending_attrs.clear();
            is_pub = false;
            i += 2;
            continue;
        }
        // Module items: `mod foo { ... }` or `mod foo;`.
        if tokens[i].is_kw("mod")
            && let Some(name) = tokens.get(i + 1).and_then(Token::ident_name)
        {
            let skip_cfg_test = attrs_is_cfg_test(&pending_attrs);
            pending_attrs.clear();
            is_pub = false;
            if let Some(Token::Group(Delim::Brace, body)) = tokens.get(i + 2) {
                if !skip_cfg_test {
                    mod_path.push(name.to_owned());
                    scan_items(file, mod_path, body, out);
                    mod_path.pop();
                }
                i += 3;
                continue;
            }
            i += 2;
            continue;
        }
        // Manual `impl ... Debug for Type { ... }`.
        if tokens[i].is_kw("impl") {
            pending_attrs.clear();
            is_pub = false;
            let header_start = i + 1;
            let mut j = header_start;
            while j < tokens.len() && !matches!(tokens[j], Token::Group(Delim::Brace, _)) {
                j += 1;
            }
            if let Some(qualified) = parse_impl_debug(mod_path, &tokens[header_start..j]) {
                out.debug_types.insert(qualified);
            }
            if let Some(Token::Group(Delim::Brace, body)) = tokens.get(j) {
                scan_items(file, mod_path, body, out);
                i = j + 1;
                continue;
            }
            i = j;
            continue;
        }
        // `include!` macro invocation.
        if tokens[i].is_kw("include") && matches!(tokens.get(i + 1), Some(Token::Punct('!'))) {
            out.disallowed
                .push(format!("{file}: `include!` hides source from the walk"));
            pending_attrs.clear();
            is_pub = false;
            i += 2;
            continue;
        }
        // `macro_rules! name { ... }`, `macro_rules! name ( ... );`, `macro_rules! name [ ... ];`.
        // Note: a Debug impl generated by a macro (such as `opaque_debug!` in lib.rs)
        // is invisible to the scanner. Every type passed to `opaque_debug!` must be
        // public and registered.
        if tokens[i].is_kw("macro_rules")
            && matches!(tokens.get(i + 1), Some(Token::Punct('!')))
            && let Some(name) = tokens.get(i + 2).and_then(Token::ident_name)
            && let Some(Token::Group(_, body)) = tokens.get(i + 3)
        {
            if contains_type_keyword(body) {
                out.disallowed.push(format!(
                    "{file}: `macro_rules! {name}` defines a struct, enum or union"
                ));
            }
            pending_attrs.clear();
            is_pub = false;
            i += 4;
            continue;
        }
        if let Token::Group(_, inner) = &tokens[i] {
            scan_items(file, mod_path, inner, out);
            pending_attrs.clear();
            is_pub = false;
            i += 1;
            continue;
        }
        if matches!(tokens[i], Token::Punct(';'))
            || tokens[i].is_kw("fn")
            || tokens[i].is_kw("const")
            || tokens[i].is_kw("static")
            || tokens[i].is_kw("type")
            || tokens[i].is_kw("trait")
            || tokens[i].is_kw("use")
            || tokens[i].is_kw("extern")
            || tokens[i].is_kw("async")
        {
            pending_attrs.clear();
            is_pub = false;
        }
        i += 1;
    }
}

fn plain_secret_fields_in(file: &str, text: &str) -> Vec<String> {
    // Public by design (Type::Text in schema.rs, not secrets): the client-side
    // CAPTCHA site key, and the server's public id that a worker pins.
    const PUBLIC_KEY_FIELDS: &[(&str, &str)] =
        &[("server.rs", "captcha_site_key"), ("worker.rs", "ui_key")];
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
    let mut discovered_pub = BTreeSet::new();
    let mut discovered_debug = BTreeSet::new();
    let mut disallowed = Vec::new();
    for (rel, text) in &files {
        let mut mod_path = file_mod_path(rel);
        let tokens = tokenize(text);
        let mut scan = ScanResult::default();
        scan_items(rel, &mut mod_path, &tokens, &mut scan);
        discovered_pub.extend(scan.pub_types);
        discovered_debug.extend(scan.debug_types);
        disallowed.extend(scan.disallowed);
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
    let missing_pub: Vec<_> = discovered_pub
        .iter()
        .filter(|t| !registered.contains(t.as_str()))
        .collect();
    if !missing_pub.is_empty() {
        return Err(format!(
            "register these pub types in REGISTRY (or NON_CONFIG_PUB_TYPES if they hold no env data): {missing_pub:?}"
        ));
    }
    let missing_debug: Vec<_> = discovered_debug
        .iter()
        .filter(|t| !registered.contains(t.as_str()))
        .collect();
    if !missing_debug.is_empty() {
        return Err(format!(
            "uncovered Debug types (make pub/pub(crate) and register in REGISTRY, or remove Debug): {missing_debug:?}"
        ));
    }
    let stale: Vec<_> = registered
        .iter()
        .filter(|t| !discovered_pub.contains(**t) && !discovered_debug.contains(**t))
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
fn macro_rules_paren_and_bracket_delimiters_are_rejected() {
    for src in [
        "macro_rules! mk ( ($n:ident) => { pub struct $n; }; ); mk!(Added);",
        "macro_rules! mk [ ($n:ident) => { pub enum $n { A } }; ]; mk!(Added);",
        "macro_rules! mk { ($n:ident) => { pub union $n { a: u8 } }; }",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            err.contains("macro_rules! mk"),
            "missed macro_rules! delimiter form `{src}`: {err}"
        );
    }
}

#[test]
fn private_debug_types_are_caught() {
    for (src, needle) in [
        ("#[derive(Debug)] struct Hidden { value: String }", "Hidden"),
        (
            "#[cfg_attr(all(), derive(std::fmt::Debug))] enum HiddenEnum { A(String) }",
            "HiddenEnum",
        ),
        (
            "struct ManualHidden { value: String }\nimpl std::fmt::Debug for ManualHidden { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) } }",
            "ManualHidden",
        ),
        (
            "fn f() { #[derive(Debug)] struct Inner { value: String } }",
            "Inner",
        ),
        (
            "some_macro! { #[derive(Debug)] struct MacroInner { value: String } }",
            "MacroInner",
        ),
        (
            "const _: () = { #[derive(Debug)] struct ConstInner { value: String } };",
            "ConstInner",
        ),
        (
            "#[derive(derive_more::Debug)] struct CustomDerived { value: String }",
            "CustomDerived",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            err.contains(needle),
            "missed private Debug type `{needle}` in `{src}`: {err}"
        );
    }
}

#[test]
fn fn_body_private_debug_in_src_copy_is_caught() {
    let real_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let dir = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    rs_files_under(&real_src, &real_src, &mut files);
    for (rel, text) in files {
        let dest = dir.path().join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let content = if rel == "env.rs" {
            format!("{text}\nfn _leak() {{ #[derive(Debug)] struct Hidden {{ v: String }} }}\n")
        } else {
            text
        };
        fs::write(dest, content).unwrap();
    }
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(
        err.contains("env::Hidden"),
        "missed fn-local private Debug type in copied src/env.rs: {err}"
    );
}

#[test]
fn debug_rename_and_malformed_cfg_attr_are_rejected() {
    for (src, needle) in [
        (
            "use std::fmt::Debug as D; struct X; impl D for X { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) } }",
            "Debug",
        ),
        ("use std::fmt::{Debug as D};", "Debug"),
        (
            "#[cfg_attr(unix)] pub struct MalformedCfgAttr;",
            "malformed `cfg_attr`",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            err.contains(needle),
            "missed disallowed construct `{needle}` in `{src}`: {err}"
        );
    }
}

#[test]
fn pub_types_are_discovered_regardless_of_line_layout() {
    for (src, needle) in [
        (
            "#[derive(Debug)] pub struct Added { value: String }",
            "Added",
        ),
        (
            "mod inner { pub struct Added { value: String } }",
            "inner::Added",
        ),
        (
            "#[allow(dead_code)] pub(crate) enum InlineEnum { A }",
            "InlineEnum",
        ),
        (
            "pub mod inner {\n    pub struct InlineType;\n}",
            "inner::InlineType",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            err.contains(needle),
            "missed pub type `{needle}` in `{src}`: {err}"
        );
    }
}

#[test]
fn same_named_type_in_another_module_is_not_masked() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("env.rs"),
        "#[derive(Debug)] pub struct Source { pub value: String }",
    )
    .unwrap();
    fs::write(
        dir.path().join("extra.rs"),
        "#[derive(Debug)] pub struct Source { pub value: String }",
    )
    .unwrap();
    let err = check_coverage_dir(dir.path()).unwrap_err();
    assert!(
        err.contains("extra::Source"),
        "missed duplicate-named type in another module: {err}"
    );
    assert!(
        !err.contains("env::Source"),
        "registered env::Source should not be reported missing: {err}"
    );
}

#[test]
fn path_attributes_with_comments_and_cfg_attr_are_handled() {
    for src in [
        "#[path /* comment */ = \"../extra.rs\"] mod extra;",
        "#![path /* comment */ = \"../extra.rs\"]",
        "#[cfg_attr(unix, path /* comment */ = \"../extra.rs\")] mod extra;",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            err.contains("#[path"),
            "missed path attribute in `{src}`: {err}"
        );
    }

    // cfg_attr predicate (first arg) and cfg(path = ...) are predicates, not emitted path attributes.
    for (src, needle) in [
        (
            "#[cfg_attr(path = \"foo\", allow(dead_code))] pub struct PredicateOnly;",
            "PredicateOnly",
        ),
        (
            "#[cfg(path = \"foo\")] pub struct CfgPredicateOnly;",
            "CfgPredicateOnly",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("lib.rs"), src).unwrap();
        let err = check_coverage_dir(dir.path()).unwrap_err();
        assert!(
            !err.contains("#[path") && err.contains(needle),
            "predicate falsely rejected as #[path in `{src}`: {err}"
        );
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

/// An error that names the data directory keeps its own words and hides only the directory;
/// a credential-shaped piece anywhere else hides the whole message.
#[test]
fn message_naming_dir_hides_only_the_dir() {
    use cashpilot_config::{HIDDEN_URL, redact_message_naming_dir};
    use std::path::Path;
    let dir = Path::new("/nonexistent/u:secret-pw@host/data");
    let msg = format!("restore did not finish; clear {}/.marker", dir.display());
    let shown = redact_message_naming_dir(&msg, dir);
    assert!(!shown.contains("secret-pw"), "{shown}");
    assert!(
        shown.starts_with("restore did not finish; clear "),
        "{shown}"
    );
    assert!(shown.contains(HIDDEN_URL), "{shown}");
    let leaky = format!("{msg} via https://user:other-pw@example.com");
    assert_eq!(redact_message_naming_dir(&leaky, dir), HIDDEN_URL);
    // A delimiter-only or relative dir never masks: an unrelated credential hides it all.
    for bare in ["@", "?", "#", "://", "data@x"] {
        let msg = format!("restore failed for {bare} via admin:secret@host");
        assert_eq!(
            redact_message_naming_dir(&msg, Path::new(bare)),
            HIDDEN_URL,
            "dir {bare:?}"
        );
    }
    // A dir spelling inside a credential (not at a word boundary) is not masked there.
    let inner = Path::new("/d@host");
    assert_eq!(
        redact_message_naming_dir("clear /d@host/x; also user:pw/d@host", inner),
        HIDDEN_URL
    );
    let plain = Path::new("/srv/data");
    assert_eq!(
        redact_message_naming_dir("failed in /srv/data", plain),
        "failed in /srv/data"
    );
}
