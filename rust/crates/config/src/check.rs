//! `check [--upgrade] [--json]` for the server and the worker (§3.9).
//!
//! The start runs the same evaluation, so a refusal here is a refusal there.
//! Exit codes: 0 ready, 1 the start would refuse, 2 warnings or meaning changes.
use crate::{
    Env, ServerSettings, Source, WorkerSettings,
    grammar::{self, Finding, Level},
    schema::{self, Kind, Status},
    secrets::{Reader, Resolved},
};
use serde_json::{Value, json};
use std::{fs, path::Path};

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
    pub value: Option<String>,
    pub source: Source,
    pub secret: bool,
    /// The dashboard cannot change it: a deploy setting, a box lock, or a
    /// dashboard setting that the environment set (§3.1 rule 2).
    pub read_only: bool,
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
                .map(|f| json!({"key": f.key, "message": f.message}))
                .collect();
            out.insert(level.label().into(), Value::Array(items));
        }
        let settings: Vec<_> = self
            .entries
            .iter()
            .map(|e| {
                json!({
                    "key": e.key,
                    "value": e.value,
                    "secret": e.secret,
                    "set": !matches!(e.source, Source::Unset),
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
        let status = match self.exit_code() {
            0 => "ready",
            1 => "the start would refuse",
            _ => "ready, with warnings",
        };
        let mut out = format!("CashPilot {} check: {status}\n", self.role.name());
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
                out.push_str(&format!("\n{title}:\n"));
                for finding in lines {
                    out.push_str(&format!("  - {}\n", finding.message));
                }
            }
        }
        if self.upgrade {
            out.push_str("\nUpgrade plan:\n  - Configuration: nothing to move; every value stays where it is.\n");
        }
        out.push_str("\nSettings:\n");
        for entry in &self.entries {
            let value = match (&entry.value, entry.secret, &entry.source) {
                (_, true, Source::Unset) => "(unset)".to_owned(),
                (_, true, Source::Off) => "off".to_owned(),
                (_, true, Source::Generated(_)) => "(not stored yet)".to_owned(),
                (_, true, _) => "(hidden)".to_owned(),
                (Some(value), false, _) => value.clone(),
                (None, false, _) => "(unset)".to_owned(),
            };
            out.push_str(&format!(
                "  {} = {value}   [{}]\n",
                entry.key,
                entry.source.describe()
            ));
        }
        out
    }
}

pub fn server(env: &Env) -> (Report, Option<ServerSettings>) {
    let loaded = ServerSettings::read(env);
    let mut findings = loaded.findings;
    let parsed_secrets = loaded.resolved;
    let mut secrets = Reader::new(env);
    let (data_dir, fleet_dir) = match &loaded.settings {
        Some(s) => (s.common.data_dir.clone(), s.common.fleet_dir.clone()),
        None => (
            crate::clean_path(nonblank(env, "CASHPILOT_DATA_DIR").unwrap_or("/data")),
            crate::clean_path(nonblank(env, "CASHPILOT_FLEET_DIR").unwrap_or("/fleet")),
        ),
    };
    folder(&mut findings, "CASHPILOT_DATA_DIR", &data_dir, true);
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
        folder(&mut findings, "CASHPILOT_FLEET_DIR", &fleet_dir, false);
    }
    resolved.extend(parsed_secrets);
    if let Some(s) = &loaded.settings
        && s.captcha_provider.is_some()
    {
        if s.captcha_site_key.is_none() {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SITE_KEY",
                "CASHPILOT_CAPTCHA_SITE_KEY: expected a site key, because CASHPILOT_CAPTCHA_PROVIDER is set (from the environment)",
            );
        }
        if secrets
            .plain(schema::key("CASHPILOT_CAPTCHA_SECRET_KEY"))
            .secret
            .is_none()
        {
            refuse(
                &mut findings,
                "CASHPILOT_CAPTCHA_SECRET_KEY",
                "CASHPILOT_CAPTCHA_SECRET_KEY: expected a secret key, because CASHPILOT_CAPTCHA_PROVIDER is set (from the environment)",
            );
        }
    }
    let report = finish(Role::Server, env, findings, &mut secrets, &mut resolved);
    let ready = report.exit_code() != 1;
    (report, loaded.settings.filter(|_| ready))
}

pub fn worker(env: &Env, hostname: &str) -> (Report, Option<WorkerSettings>) {
    let loaded = WorkerSettings::read(env, hostname);
    let mut findings = loaded.findings;
    let mut secrets = Reader::new(env);
    let data_dir = match &loaded.settings {
        Some(s) => s.common.data_dir.clone(),
        None => crate::clean_path(nonblank(env, "CASHPILOT_DATA_DIR").unwrap_or("/data")),
    };
    let fleet_dir = crate::clean_path(nonblank(env, "CASHPILOT_FLEET_DIR").unwrap_or("/fleet"));
    folder(&mut findings, "CASHPILOT_DATA_DIR", &data_dir, true);
    // A worker that enrols with a token and has no key set uses no shared key.
    let enroll = secrets.plain(schema::key("CASHPILOT_ENROLL_TOKEN"));
    let enrolling = enroll.secret.is_some();
    let mut resolved = vec![
        ("CASHPILOT_ENROLL_TOKEN", enroll),
        (
            "CASHPILOT_API_KEY",
            secrets.fleet_key(&fleet_dir, false, enrolling),
        ),
    ];
    let report = finish(Role::Worker, env, findings, &mut secrets, &mut resolved);
    let ready = report.exit_code() != 1;
    (report, loaded.settings.filter(|_| ready))
}

fn nonblank<'e>(env: &'e Env, name: &str) -> Option<&'e str> {
    env.raw(name).map(str::trim).filter(|v| !v.is_empty())
}

fn refuse(findings: &mut Vec<Finding>, key: &str, message: &str) {
    findings.push(Finding {
        key: key.to_owned(),
        level: Level::Refuse,
        message: message.to_owned(),
    });
}

/// The data folder must be a readable folder; a missing one is created at
/// start. A fleet folder problem only warns: 3.x caught it and started, as on
/// Unraid with an explicit `--user` (app/fleet_key.py).
fn folder(findings: &mut Vec<Finding>, key: &str, path: &Path, data: bool) {
    let (bad, effect) = if data {
        (Level::Refuse, "")
    } else {
        (
            Level::Warn,
            "; no shared fleet key can be stored there, so set CASHPILOT_API_KEY or fix the folder",
        )
    };
    let (level, message) = match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => match fs::read_dir(path) {
            Ok(_) => return,
            Err(error) => (
                bad,
                format!(
                    "{key}: {} cannot be read ({}){effect}",
                    path.display(),
                    error.kind()
                ),
            ),
        },
        Ok(_) => (
            bad,
            format!("{key}: {} is not a folder{effect}", path.display()),
        ),
        Err(_) if data => (
            Level::Warn,
            format!(
                "{key}: {} does not exist yet; the start creates it",
                path.display()
            ),
        ),
        Err(_) => (
            Level::Warn,
            format!("{key}: {} does not exist{effect}", path.display()),
        ),
    };
    findings.push(Finding {
        key: key.to_owned(),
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
) -> Report {
    let mut entries = Vec::new();
    for key in schema::keys() {
        if !role.reads(key) || key.status != Status::Keep {
            continue;
        }
        let raw = env
            .raw(key.name)
            .filter(|raw| !raw.trim().is_empty())
            // UPGRADE_MODE treats spaces alone as a value (§3.4).
            .or_else(|| {
                env.raw(key.name)
                    .filter(|raw| key.name == "CASHPILOT_UPGRADE_MODE" && !raw.is_empty())
            });
        if key.kind == Kind::Hidden && raw.is_none() {
            continue;
        }
        let off = key.empty_off && env.raw(key.name).is_some_and(|raw| raw.trim().is_empty());
        if off && !key.secret {
            entries.push(Entry {
                key: key.name,
                value: Some("off".into()),
                source: Source::Off,
                secret: false,
                read_only: true,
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
            });
            continue;
        }
        let (value, source) = match raw {
            Some(raw) => (grammar::shown(key, raw), Source::Environment),
            None => match key.default {
                schema::Default::Value("") | schema::Default::None => (None, Source::Unset),
                schema::Default::Value(value) => (Some(value.to_owned()), Source::Default),
                schema::Default::Dashboard(value) => (Some(value.to_owned()), Source::Dashboard),
                schema::Default::Derived(how) => (Some(how.to_owned()), Source::Derived),
                schema::Default::Generated(place) => (Some(place.to_owned()), Source::Derived),
            },
        };
        let from_env = source == Source::Environment;
        if key.kind == Kind::Dashboard && from_env {
            findings.push(Finding {
                key: key.name.to_owned(),
                level: Level::Environment,
                message: format!(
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
        });
    }
    findings.append(&mut secrets.findings);
    findings.extend(
        grammar::names(env, |key| role.reads(key))
            .into_iter()
            .filter(|f| {
                // While CASHPILOT_WORKER_URL is unset the old port is still used, with its own warning.
                !(f.key == "CASHPILOT_PORT" && nonblank(env, "CASHPILOT_WORKER_URL").is_none())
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
                    format!(
                        "usage: cashpilot-{} check [--upgrade] [--json]\n",
                        role.name()
                    ),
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
