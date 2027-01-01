//! `check [--upgrade] [--json]` for the server and the worker (§3.9).
//!
//! The start runs the same evaluation, so a refusal here is a refusal there.
//! Exit codes: 0 ready, 1 the start would refuse, 2 warnings or meaning changes.
use crate::{
    Env, ServerSettings, Source, WorkerSettings,
    grammar::{self, Finding, Level, Reads, Shown, shown_path},
    schema::{self, Kind, Status},
    secrets::{Reader, Resolved, same_keys},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Server,
    Worker,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Worker => "worker",
        }
    }

    pub fn reads(self, key: &schema::Key) -> bool {
        match self {
            Self::Server => key.role.server(),
            Self::Worker => key.role.worker(),
        }
    }
}

/// One key's effective value and where it came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub key: &'static str,
    /// `None` for secrets and for unset keys without a default.
    pub value: Option<Shown>,
    pub source: Source,
    pub secret: bool,
    /// The dashboard cannot change it: a deploy setting, a box lock, or a
    /// dashboard setting that the environment set (§3.1 rule 2).
    pub read_only: bool,
    /// The environment set a value the start rejected. `value` and `source`
    /// then say what the start uses instead.
    pub rejected: bool,
}

impl Entry {
    /// Whether the start has a value for the key: the one shown, or a hidden
    /// secret. A feature turned off has none, whatever its source.
    pub fn set(&self) -> bool {
        !matches!(self.source, Source::Off | Source::Unused)
            && (self.value.is_some()
                || (self.secret && self.source != Source::Unset && !self.rejected))
    }
}

pub struct Report {
    pub role: Role,
    pub entries: Vec<Entry>,
    pub findings: Vec<Finding>,
    pub upgrade: bool,
}

impl Report {
    pub fn exit_code(&self) -> u8 {
        if self.has(Level::Refuse) {
            1
        } else if self.has(Level::Warn) || self.has(Level::Meaning) {
            2
        } else {
            0
        }
    }

    fn has(&self, level: Level) -> bool {
        self.findings.iter().any(|f| f.level == level)
    }

    /// The lines the start logs before it serves.
    pub fn startup_lines(&self) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(|f| f.level.logged_at_start())
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn json(&self) -> Value {
        let mut out = serde_json::Map::new();
        out.insert("role".into(), json!(self.role.name()));
        out.insert("exit".into(), json!(self.exit_code()));
        for level in [
            Level::Refuse,
            Level::Warn,
            Level::Meaning,
            Level::Legacy,
            Level::Ignored,
            Level::Environment,
        ] {
            let items: Vec<_> = self
                .findings
                .iter()
                .filter(|f| f.level == level)
                .map(|f| json!({"key": f.key.as_str(), "message": f.message.as_str()}))
                .collect();
            out.insert(level.label().into(), Value::Array(items));
        }
        let settings: Vec<_> = self
            .entries
            .iter()
            .map(|e| {
                json!({
                    "key": e.key,
                    "value": e.value.as_deref(),
                    "secret": e.secret,
                    "set": e.set(),
                    "rejected": e.rejected,
                    "source": e.source.kind(),
                    "from": e.source.describe(),
                    "read_only": e.read_only,
                })
            })
            .collect();
        out.insert("settings".into(), Value::Array(settings));
        if self.upgrade {
            // The data steps (backup, schema, keys) arrive with the upgrade itself.
            // Configuration moves nothing between stores, so it plans no writes.
            out.insert("upgrade".into(), json!({"steps": [], "writes": []}));
        }
        Value::Object(out)
    }

    pub fn text(&self) -> String {
        let status: &'static str = match self.exit_code() {
            0 => "ready",
            1 => "the start would refuse",
            _ => "ready, with warnings",
        };
        let mut out = String::new();
        out.push_str(&crate::shown!(
            "CashPilot {} check: {}\n",
            self.role.name(),
            status
        ));
        for (level, title) in [
            (Level::Refuse, "Refusals"),
            (Level::Warn, "Warnings"),
            (Level::Meaning, "Meaning changes since 3.x"),
            (Level::Legacy, "Legacy names"),
            (Level::Ignored, "No longer used"),
            (
                Level::Environment,
                "Set by the environment, read-only in the dashboard",
            ),
        ] {
            let lines: Vec<_> = self.findings.iter().filter(|f| f.level == level).collect();
            if !lines.is_empty() {
                out.push_str(&crate::shown!("\n{}:\n", title));
                for finding in lines {
                    out.push_str(&crate::shown!("  - {}\n", finding.message));
                }
            }
        }
        if self.upgrade {
            out.push_str("\nUpgrade plan:\n  - Configuration: nothing to move; every value stays where it is.\n");
        }
        out.push_str("\nSettings:\n");
        for entry in &self.entries {
            let value: Shown = match (&entry.value, entry.secret, &entry.source) {
                (_, true, _) if entry.rejected => "(rejected, off)".into(),
                (_, true, Source::Unset) => "(unset)".into(),
                (_, true, Source::Off) => "off".into(),
                (_, true, Source::Generated(_)) => "(not stored yet)".into(),
                (_, true, _) => "(hidden)".into(),
                (Some(value), false, _) => value.clone(),
                (None, false, _) if entry.rejected => "(rejected)".into(),
                (None, false, Source::Unused) => "(not read)".into(),
                (None, false, _) => "(unset)".into(),
            };
            out.push_str(&crate::shown!(
                "  {} = {}   [{}]\n",
                entry.key,
                value,
                entry.source
            ));
        }
        out
    }
}

pub fn server(env: &Env) -> (Report, Option<ServerSettings>) {
    let mut loaded = ServerSettings::read(env);
    let mut findings = loaded.findings;
    let parsed_secrets = loaded.resolved;
    let rejected = loaded.rejected;
    let mut secrets = Reader::new(env);
    let (data_dir, fleet_dir) = (loaded.data_dir.clone(), loaded.fleet_dir.clone());
    folder(&mut findings, "CASHPILOT_DATA_DIR", &data_dir, Folder::Data);
    let mut resolved = vec![
        ("CASHPILOT_SECRET_KEY", secrets.session_key(&data_dir)),
        (
            "CASHPILOT_ENCRYPTION_KEY",
            secrets.encryption_key(&data_dir),
        ),
        (
            "CASHPILOT_API_KEY",
            secrets.fleet_key(&fleet_dir, true, false),
        ),
    ];
    if matches!(resolved[2].1.source, Source::Generated(_)) {
        folder(
            &mut findings,
            "CASHPILOT_FLEET_DIR",
            &fleet_dir,
            Folder::ServerFleet,
        );
    }
    resolved.extend(parsed_secrets);
    if let Some(s) = &mut loaded.settings
        && s.captcha_provider.is_some()
    {
        if s.captcha_site_key.is_none() {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SITE_KEY",
                "CASHPILOT_CAPTCHA_SITE_KEY: expected a site key, because CASHPILOT_CAPTCHA_PROVIDER is set (from the environment)",
            );
        }
        const CAPTCHA_SECRET: &str = "CASHPILOT_CAPTCHA_SECRET_KEY";
        let captcha = secrets.plain(schema::key(CAPTCHA_SECRET));
        let refused = secrets
            .findings
            .iter()
            // Its own refusal, on the variable or on its _FILE name.
            .any(|f| f.key.starts_with(CAPTCHA_SECRET) && f.level == Level::Refuse);
        let missing = captcha.secret.is_none();
        // 3.x `load_config` (app/captcha.py:166-181): an example key cannot
        // work, so it is a startup error, naming the variable, never the value.
        if s.captcha_site_key
            .as_deref()
            .is_some_and(is_captcha_placeholder)
        {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SITE_KEY",
                "CASHPILOT_CAPTCHA_SITE_KEY: still an example value; set the provider's real site key",
            );
        }
        if captcha
            .secret
            .as_ref()
            .is_some_and(|k| is_captcha_placeholder(k.expose()))
        {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SECRET_KEY",
                "CASHPILOT_CAPTCHA_SECRET_KEY: still an example value; set the provider's real secret key",
            );
        }
        s.captcha_secret_key = captcha.secret.clone();
        // Read once, so a refusal of its own is not reported twice.
        resolved.push((CAPTCHA_SECRET, captcha));
        if missing && !refused {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SECRET_KEY",
                "CASHPILOT_CAPTCHA_SECRET_KEY: expected a secret key, because CASHPILOT_CAPTCHA_PROVIDER is set (from the environment)",
            );
        }
    }
    for name in ["CASHPILOT_ADMIN_API_KEY", "CASHPILOT_READONLY_API_KEY"] {
        resolved.push((name, secrets.plain(schema::key(name))));
    }
    let access_keys = [
        "CASHPILOT_READONLY_API_KEY",
        "CASHPILOT_ADMIN_API_KEY",
        "CASHPILOT_API_KEY",
    ]
    .map(|name| {
        let found = resolved.iter().find(|(key, _)| *key == name);
        (name, found.and_then(|(_, key)| key.secret.as_ref()))
    });
    for (first, second) in same_keys(&access_keys) {
        findings.push(Finding {
            key: first.into(),
            level: Level::Refuse,
            message: crate::shown!(
                "{} and {} have the same value, so the server cannot tell who is calling; give each key its own value",
                first,
                second
            ),
        });
    }
    if loaded.settings.as_ref().is_some_and(|s| s.metrics_enabled) && secrets.metrics_open() {
        findings.push(Finding {
            key: "CASHPILOT_METRICS_ENABLED".into(),
            level: Level::Warn,
            message: "CASHPILOT_METRICS_ENABLED: /metrics is on and needs no login, so anyone who can reach this port sees your earnings and health data. Set CASHPILOT_METRICS_TOKEN to require a token, or keep the port behind a reverse proxy with a login".into(),
        });
    }
    let report = finish(
        Role::Server,
        env,
        findings,
        &mut secrets,
        &mut resolved,
        (&rejected, &loaded.used, &loaded.reads),
    );
    let ready = report.exit_code() != 1;
    (report, loaded.settings.filter(|_| ready))
}

pub fn worker(env: &Env, hostname: &str) -> (Report, Option<WorkerSettings>) {
    let loaded = WorkerSettings::read(env, hostname);
    let mut findings = loaded.findings;
    if let Some(s) = &loaded.settings {
        let host = s.containers.docker_host.trim();
        let host_lower = host.to_ascii_lowercase();
        let is_tcp = host_lower.starts_with("tcp://") || host_lower.starts_with("http://");
        if host.is_empty() {
            // The worker runtime substitutes its Unix-socket default for an
            // unset DOCKER_HOST.
        } else if host_lower.starts_with("https://") {
            refuse(
                &mut findings,
                "DOCKER_HOST",
                "DOCKER_HOST: https:// (TLS) Docker hosts are not supported in 4.0 yet",
            );
        } else if host_lower.starts_with("ssh://") {
            refuse(
                &mut findings,
                "DOCKER_HOST",
                "DOCKER_HOST: ssh:// Docker hosts are not supported in 4.0 yet",
            );
        } else if host_lower.starts_with("npipe://") {
            refuse(
                &mut findings,
                "DOCKER_HOST",
                "DOCKER_HOST: npipe:// Docker hosts are not supported in 4.0 yet",
            );
        } else if is_tcp && grammar::docker_host_has_extra_url_parts(host) {
            refuse(
                &mut findings,
                "DOCKER_HOST",
                "DOCKER_HOST: invalid Docker host URL: path, query, and fragment are not allowed for tcp:// or http:// Docker hosts",
            );
        } else if is_tcp && !grammar::docker_host_has_port(host) {
            refuse(
                &mut findings,
                "DOCKER_HOST",
                "DOCKER_HOST: invalid bind address format: port is required for tcp:// and http:// Docker hosts",
            );
        } else if is_tcp {
            // tcp:// or http:// with a port and no extra URL parts: accepted,
            // as docker-py `parse_host` accepts it (a user name is ignored).
        } else if host_lower.starts_with("unix://") {
            if !host[7..].starts_with('/') {
                refuse(
                    &mut findings,
                    "DOCKER_HOST",
                    "DOCKER_HOST: unix socket path must be absolute",
                );
            }
        } else {
            let message = if !host.contains("://")
                && host.contains(':')
                && !host_lower.starts_with("unix:")
            {
                "DOCKER_HOST: unsupported Docker scheme (bare host:port requires tcp:// or http://)"
            } else {
                "DOCKER_HOST: unsupported Docker scheme"
            };
            refuse(&mut findings, "DOCKER_HOST", message);
        }
        // Match docker-py: TLS env vars apply only to tcp:// and http:// endpoints (ignored for unix://).
        if is_tcp
            && (s.containers.docker_tls_verify.is_some()
                || s.containers.docker_tls_verify_unreadable)
        {
            refuse(
                &mut findings,
                "DOCKER_TLS_VERIFY",
                "DOCKER_TLS_VERIFY: TLS Docker hosts are not supported in 4.0 yet",
            );
        }
        if is_tcp
            && (s.containers.docker_cert_path.is_some() || s.containers.docker_cert_path_unreadable)
        {
            refuse(
                &mut findings,
                "DOCKER_CERT_PATH",
                "DOCKER_CERT_PATH: TLS Docker hosts are not supported in 4.0 yet",
            );
        }
    }
    let mut secrets = Reader::new(env);
    let (data_dir, fleet_dir) = (loaded.data_dir.clone(), loaded.fleet_dir.clone());
    folder(&mut findings, "CASHPILOT_DATA_DIR", &data_dir, Folder::Data);
    // A worker that enrols with a token and has no key set uses no shared key.
    let enroll = secrets.plain(schema::key("CASHPILOT_ENROLL_TOKEN"));
    let enrolling = enroll.secret.is_some();
    let api_key = secrets.fleet_key(&fleet_dir, false, enrolling);
    // A worker with no key set and no token relies on the stored key.
    if !enrolling && api_key.source == Source::Unset {
        folder(
            &mut findings,
            "CASHPILOT_FLEET_DIR",
            &fleet_dir,
            Folder::WorkerFleet,
        );
    }
    let mut resolved = vec![
        ("CASHPILOT_ENROLL_TOKEN", enroll),
        ("CASHPILOT_API_KEY", api_key),
    ];
    let mut report = finish(
        Role::Worker,
        env,
        findings,
        &mut secrets,
        &mut resolved,
        (&loaded.rejected, &loaded.used, &loaded.reads),
    );
    // The derived address names the port the start advertises, from the
    // same parse (§3.6).
    if let Some(s) = &loaded.settings
        && s.worker_url.is_none()
        && let Some(entry) = report
            .entries
            .iter_mut()
            .find(|e| e.key == "CASHPILOT_WORKER_URL" && e.source == Source::Derived)
    {
        entry.value = Some(crate::shown!(
            "this machine's address on port {}",
            s.advertised_port()
        ));
    }
    let ready = report.exit_code() != 1;
    (report, loaded.settings.filter(|_| ready))
}

/// 3.x `app/captcha.py:_is_placeholder`: a value with `<` or `>`, the example
/// keys of docs/security-defaults.md, the variables' own names, or a whole
/// unexpanded `$NAME` / `${...}` reference.
pub fn is_captcha_placeholder(value: &str) -> bool {
    if value.contains(['<', '>']) {
        return true;
    }
    let bare = value.trim().trim_matches(['"', '\'']).trim().to_lowercase();
    if matches!(
        bare.as_str(),
        "your site key"
            | "your secret key"
            | "cashpilot_captcha_site_key"
            | "cashpilot_captcha_secret_key"
    ) {
        return true;
    }
    let Some(rest) = bare.strip_prefix('$') else {
        return false;
    };
    if let Some(inner) = rest.strip_prefix('{') {
        // `\{[^}]*\}` as the whole rest.
        return inner.find('}').is_some_and(|i| i + 1 == inner.len());
    }
    let mut chars = rest.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn refuse(findings: &mut Vec<Finding>, key: &'static str, message: &'static str) {
    findings.push(Finding {
        key: key.into(),
        level: Level::Refuse,
        message: message.into(),
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Folder {
    Data,
    ServerFleet,
    WorkerFleet,
}

/// The data folder must be a readable folder; a missing one is created at
/// start. A fleet folder problem only warns: 3.x caught it and started, as on
/// Unraid with an explicit `--user` (app/fleet_key.py).
fn folder(findings: &mut Vec<Finding>, key: &'static str, path: &Path, kind: Folder) {
    let (bad, effect) = match kind {
        Folder::Data => (Level::Refuse, ""),
        Folder::ServerFleet => (
            Level::Warn,
            "; no shared fleet key can be stored there, so set CASHPILOT_API_KEY or fix the folder",
        ),
        Folder::WorkerFleet => (
            Level::Warn,
            "; this worker has no shared fleet key, so set CASHPILOT_API_KEY or CASHPILOT_ENROLL_TOKEN, or mount the fleet folder",
        ),
    };
    let shown = shown_path(path);
    let (level, message) = match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => match fs::read_dir(path) {
            Ok(_) => return,
            Err(error) => (
                bad,
                crate::shown!(
                    "{}: {} cannot be read ({}){}",
                    key,
                    shown,
                    error.kind(),
                    effect
                ),
            ),
        },
        Ok(_) => (
            bad,
            crate::shown!("{}: {} is not a folder{}", key, shown, effect),
        ),
        // The disposable start does not create the folder, so promise nothing.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            Level::Warn,
            crate::shown!("{}: {} does not exist{}", key, shown, effect),
        ),
        // The path exists but cannot be looked at, such as a parent without
        // search permission, so the start cannot create or use it either.
        Err(error) => (
            bad,
            crate::shown!(
                "{}: {} cannot be reached ({}){}",
                key,
                shown,
                error.kind(),
                effect
            ),
        ),
    };
    findings.push(Finding {
        key: key.into(),
        level,
        message,
    });
}

fn finish(
    role: Role,
    env: &Env,
    mut findings: Vec<Finding>,
    secrets: &mut Reader<'_>,
    resolved: &mut Vec<(&'static str, Resolved)>,
    (rejected, used, reads): (
        &[&'static str],
        &BTreeMap<&'static str, Option<Shown>>,
        &Reads,
    ),
) -> Report {
    let mut entries = Vec::new();
    for key in schema::keys() {
        if !role.reads(key) || key.status != Status::Keep {
            continue;
        }
        // Every decision below comes from how the start read the key.
        let read = reads.get(key.name);
        if key.kind == Kind::Hidden && !read.set {
            continue;
        }
        // Recorded for this report but never read by the start: no default
        // applies, and a value set there has no effect.
        if !read.consulted && !key.secret {
            entries.push(Entry {
                key: key.name,
                value: read.shown.clone(),
                source: Source::Unused,
                secret: false,
                read_only: key.kind != Kind::Dashboard,
                rejected: false,
            });
            continue;
        }
        if read.off && !key.secret {
            entries.push(Entry {
                key: key.name,
                value: Some("off".into()),
                source: Source::Off,
                secret: false,
                read_only: true,
                rejected: false,
            });
            continue;
        }
        if key.secret {
            let at = resolved.iter().position(|(name, _)| *name == key.name);
            let result = match at {
                Some(at) => resolved.remove(at).1,
                None => secrets.plain(key),
            };
            entries.push(Entry {
                key: key.name,
                value: None,
                source: result.source,
                secret: true,
                read_only: true,
                rejected: rejected.contains(&key.name) || secrets.rejected.contains(&key.name),
            });
            continue;
        }
        let is_rejected = read.set && rejected.contains(&key.name);
        // What the start uses: the entries it kept, nothing for a dropped
        // value, the fallback for a rejected one, else the value as set.
        let (value, source) = if !read.set {
            default(key)
        } else if let Some(kept) = used.get(key.name) {
            (kept.clone(), Source::Environment)
        } else if is_rejected {
            fallback(key)
        } else {
            (read.shown.clone(), Source::Environment)
        };
        // A rejected value wins over the dashboard only when the start's
        // fallback differs from what it does with the key unset: a bad
        // UPGRADE_MODE still locks, but a bad CONTAINER_RUNTIME or
        // ISOLATION is the same as unset, so the dashboard keeps it.
        let as_unset = is_rejected
            && matches!(key.invalid, schema::Invalid::Fallback(_))
            && fallback(key).0 == default(key).0;
        let from_env = read.set && !as_unset;
        if key.kind == Kind::Dashboard && from_env {
            findings.push(Finding {
                key: key.name.into(),
                level: Level::Environment,
                message: crate::shown!(
                    "{} is set by the environment, so it wins and the dashboard shows it read-only",
                    key.name
                ),
            });
        }
        entries.push(Entry {
            key: key.name,
            value,
            source,
            secret: false,
            read_only: key.kind != Kind::Dashboard || from_env,
            rejected: is_rejected,
        });
    }
    findings.append(&mut secrets.findings);
    findings.extend(
        grammar::names(env, |key| role.reads(key))
            .into_iter()
            .filter(|f| {
                // While CASHPILOT_WORKER_URL is unset the old port is still
                // used, with its own warning. Presence through the shared read.
                !(f.key == "CASHPILOT_PORT" && !reads.set("CASHPILOT_WORKER_URL"))
            }),
    );
    findings.sort_by_key(|f| f.level);
    findings.dedup();
    Report {
        role,
        entries,
        findings,
        upgrade: false,
    }
}

/// The fallback that hands a rejected value back to the dashboard.
const DASHBOARD_FALLBACK: &str = "the dashboard's setting";

/// What the start uses for an unset key.
fn default(key: &schema::Key) -> (Option<Shown>, Source) {
    match key.default {
        schema::Default::Value("") | schema::Default::None => (None, Source::Unset),
        schema::Default::Value(value) => (Some(value.into()), Source::Default),
        schema::Default::Dashboard(value) => (Some(value.into()), Source::Dashboard),
        schema::Default::Derived(how) => (Some(how.into()), Source::Derived),
        schema::Default::Generated(place) => (Some(place.into()), Source::Derived),
    }
}

/// What the start uses when it rejected the environment's value: the key's
/// fallback, which for a dashboard setting is the dashboard's value.
fn fallback(key: &schema::Key) -> (Option<Shown>, Source) {
    match key.invalid {
        schema::Invalid::Fallback(DASHBOARD_FALLBACK) => default(key),
        // Treated as unset, so the default applies.
        schema::Invalid::Fallback("unset") => (default(key).0, Source::Fallback),
        schema::Invalid::Fallback(used) => (Some(used.into()), Source::Fallback),
        // Refused, deferred or skipped: the start uses none of it.
        _ => (None, Source::Environment),
    }
}

/// The `check` subcommand. Returns the output and the exit code.
pub fn run(role: Role, args: &[String], env: &Env, hostname: &str) -> (String, u8) {
    let mut json = false;
    let mut upgrade = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--upgrade" => upgrade = true,
            _ => {
                return (
                    "usage: cashpilot check [--upgrade] [--json]\n".to_owned(),
                    64,
                );
            }
        }
    }
    let mut report = match role {
        Role::Server => server(env).0,
        Role::Worker => worker(env, hostname).0,
    };
    report.upgrade = upgrade;
    let output = if json {
        format!("{}\n", report.json())
    } else {
        report.text()
    };
    (output, report.exit_code())
}

/// This machine's host name, for the worker's default name.
pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".into())
}
