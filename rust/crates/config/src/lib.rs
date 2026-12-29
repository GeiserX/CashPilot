//! The one settings reader for the CashPilot server and worker.
//!
//! Every key is declared once in [`schema`]. [`Env`] takes one snapshot of the
//! process environment, and each role's parser reads it with one grammar.
//! Secrets go through [`secrets`]; their values redact themselves.
//! [`check`] reports each key's effective value and source.

mod addresses;
pub mod check;
mod containers;
mod env;
pub mod generate;
mod grammar;
mod miners;
pub mod schema;
pub mod secrets;
mod server;
mod worker;

pub use addresses::{AllowedHosts, FenceExits};
pub use containers::{Containers, Mounts};
pub use env::{Env, Source};
/// The number grammar every setting is read with, for a caller that carries a setting
/// over from the environment and must read it the way the worker does.
pub use grammar::number;
pub use grammar::{
    Finding, HIDDEN_URL, InvalidSetting, Level, Read, Reads, Redacted, SafeText, Shown,
    redact_message_naming_dir,
};
#[doc(hidden)]
pub use grammar::{Safe, no_inline_args};
pub use miners::{Miner, MinerError, Miners};
pub use server::{CaptchaProvider, IpChecks, ServerSettings};
pub use worker::{Egress, FenceBackend, Isolation, NetworkType, WorkerSettings, migration_volumes};

use std::fmt;
use std::path::PathBuf;

/// Defaults in the image commands. Host port mappings are outside this parser.
pub const SERVER_LISTEN_PORT: u16 = 8080;
pub const WORKER_LISTEN_PORT: u16 = 8081;
/// `CASHPILOT_OWN_IP_CHECK_SECONDS` when it is unset or not usable.
pub const OWN_IP_CHECK_DEFAULT_SECONDS: u64 = 600;

/// Worker image selection uses the binary version, independent of the server release.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A parse of one role: the settings when nothing refused, and every finding.
///
/// `Loaded` intentionally does not implement `Debug`:
///
/// ```compile_fail
/// # use cashpilot_config::{Env, ServerSettings};
/// let loaded = ServerSettings::read(&Env::default());
/// let _ = format!("{loaded:?}");
/// ```
pub struct Loaded<T> {
    pub settings: Option<T>,
    pub findings: Vec<Finding>,
    pub refusals: Vec<InvalidSetting>,
    /// Keys the parse consulted, in order.
    pub consulted: Vec<&'static str>,
    /// Secrets the parse resolved, with their sources, for `check`.
    pub resolved: Vec<(&'static str, secrets::Resolved)>,
    /// Keys whose environment value the start does not use as it is.
    pub rejected: Vec<&'static str>,
    /// What the start uses instead of a dropped or partly skipped value.
    pub used: std::collections::BTreeMap<&'static str, Option<Shown>>,
    /// How the start read each key it consulted. `check` decides from this.
    pub reads: Reads,
    /// The folders the start uses, also when it refuses.
    pub data_dir: PathBuf,
    pub fleet_dir: PathBuf,
}

impl<T> Loaded<T> {
    /// The settings, or the first refusal.
    pub fn into_result(self) -> Result<T, InvalidSetting> {
        match self.settings {
            Some(settings) => Ok(settings),
            None => Err(self.refusals.into_iter().next().expect("a refusal")),
        }
    }
}

/// Keep input values out of debug output, including from nested configuration.
macro_rules! opaque_debug {
    ($($t:ty),+) => {
        $(
            impl fmt::Debug for $t {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct(stringify!($t)).finish_non_exhaustive()
                }
            }
        )+
    };
}
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct LogConfig {
    pub level: LogLevel,
    pub format: LogFormat,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            format: LogFormat::Text,
        }
    }
}

impl LogConfig {
    /// Parse `<level>[,json]` where `<level>` is one of `error`, `warn`, `info`, `debug`, `trace`.
    pub fn parse_raw(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (level_part, format) = match trimmed.split_once(',') {
            Some((lvl, fmt)) => {
                if !fmt.trim().eq_ignore_ascii_case("json") {
                    return None;
                }
                (lvl.trim(), LogFormat::Json)
            }
            None => (trimmed, LogFormat::Text),
        };
        let level = match level_part.to_ascii_lowercase().as_str() {
            "error" => LogLevel::Error,
            "warn" | "warning" => LogLevel::Warn,
            "info" => LogLevel::Info,
            "debug" => LogLevel::Debug,
            "trace" => LogLevel::Trace,
            _ => return None,
        };
        Some(Self { level, format })
    }
}

opaque_debug!(
    Common,
    LogLevel,
    LogFormat,
    LogConfig,
    ServerSettings,
    WorkerSettings,
    AllowedHosts,
    FenceExits,
    Containers,
    Mounts,
    Egress,
    Miner,
    Miners
);

pub struct Common {
    pub data_dir: PathBuf,
    pub fleet_dir: PathBuf,
    /// Server image release or worker binary version, with dev as the fallback.
    pub version: String,
    pub drift_warnings: bool,
    pub log: LogConfig,
}

impl Common {
    fn data_file(&self, file: &str) -> PathBuf {
        self.data_dir.join(file)
    }

    fn parse(ctx: &mut grammar::Ctx<'_>) -> Self {
        // Both roles make outbound calls through these; check them once here.
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            ctx.url(name);
        }
        ctx.consult("NO_PROXY");
        ctx.consult("TZ");
        let log = match ctx.value("CASHPILOT_LOG") {
            Some(raw) => match LogConfig::parse_raw(raw) {
                Some(parsed) => parsed,
                None => {
                    ctx.invalid(
                        "CASHPILOT_LOG",
                        raw,
                        "a log level (error, warn, info, debug or trace), optionally followed by ,json",
                    );
                    LogConfig::default()
                }
            },
            None => LogConfig::default(),
        };
        Self {
            data_dir: ctx.path("CASHPILOT_DATA_DIR"),
            fleet_dir: ctx.path("CASHPILOT_FLEET_DIR"),
            version: release().unwrap_or("dev").into(),
            drift_warnings: ctx.boolean("CASHPILOT_DRIFT_WARNINGS"),
            log,
        }
    }
}

/// The release this binary is, or `None` for a development build. The Rust
/// workspace stays below 1.0 until the default switch, so those builds are
/// development builds, as 3.x images without a version were.
pub fn release() -> Option<&'static str> {
    (!VERSION.starts_with("0.")).then_some(VERSION)
}

/// Drop `.` components. An empty path is the working folder.
pub(crate) fn clean_path(raw: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for part in std::path::Path::new(raw).components() {
        if part != std::path::Component::CurDir {
            path.push(part);
        }
    }
    if path.as_os_str().is_empty() {
        path.push(".");
    }
    path
}
