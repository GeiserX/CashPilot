//! Non-secret operating settings for the two CashPilot images.
//!
//! Supply a lookup over **public settings only**. It is never enumerated.
//! The worker's hostname is also an input. No files, process environment,
//! host interfaces, Docker state or credentials are consulted.

mod addresses;
mod containers;
mod miners;
mod server;
mod worker;

pub use addresses::{AllowedHosts, FenceExits};
pub use containers::{Containers, Mounts};
pub use miners::{Miner, MinerError, Miners};
pub use server::{CaptchaProvider, IpChecks, ServerSettings};
pub use worker::{Egress, FenceBackend, Isolation, NetworkType, WorkerSettings, migration_volumes};

use std::fmt;
use std::path::PathBuf;

/// Defaults in the Dockerfile commands. Host port mappings are outside this parser.
pub const SERVER_LISTEN_PORT: u16 = 8080;
pub const WORKER_LISTEN_PORT: u16 = 8081;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidSetting {
    pub key: &'static str,
    pub expected: &'static str,
}

impl fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} requires {}", self.key, self.expected)
    }
}

impl std::error::Error for InvalidSetting {}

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
opaque_debug!(
    Common,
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
    pub version: String,
    pub drift_warnings: bool,
}

impl Common {
    fn data_file(&self, file: &str) -> PathBuf {
        if self.data_dir == std::path::Path::new(".") {
            PathBuf::from(file)
        } else {
            self.data_dir.join(file)
        }
    }

    fn parse<'a>(get: &mut impl FnMut(&'static str) -> Option<&'a str>) -> Self {
        let version = get("CASHPILOT_VERSION").unwrap_or_default().trim();
        Self {
            data_dir: path(get("CASHPILOT_DATA_DIR").unwrap_or("/data")),
            fleet_dir: path(get("CASHPILOT_FLEET_DIR").unwrap_or("/fleet")),
            version: if version.is_empty() { "dev" } else { version }.into(),
            drift_warnings: enabled(get("CASHPILOT_DRIFT_WARNINGS")),
        }
    }
}

// pathlib.Path("") represents the current directory. Empty and unset differ.
fn path(raw: &str) -> PathBuf {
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

fn csv(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(',').map(str::trim).filter(|s| !s.is_empty())
}

fn normalized(raw: Option<&str>) -> String {
    raw.unwrap_or_default().trim().to_ascii_lowercase()
}

fn boolean(lowercase: &str) -> Option<bool> {
    match lowercase {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn opted_in(raw: Option<&str>) -> bool {
    boolean(&normalized(raw)) == Some(true)
}

fn enabled(raw: Option<&str>) -> bool {
    boolean(&normalized(raw)) != Some(false)
}

// Python's int and float accept separators only between two decimal digits.
fn number<T: std::str::FromStr>(
    raw: &str,
    key: &'static str,
    expected: &'static str,
) -> Result<T, InvalidSetting> {
    let failure = InvalidSetting { key, expected };
    let raw = raw.trim();
    if !raw.contains('_') {
        return raw.parse().map_err(|_| failure);
    }
    let bytes = raw.as_bytes();
    for (i, _) in raw.match_indices('_') {
        if i == 0
            || !bytes[i - 1].is_ascii_digit()
            || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            return Err(failure);
        }
    }
    raw.replace('_', "").parse().map_err(|_| failure)
}

/// Only public endpoints belong in the lookup. Reject common accidental
/// credential carriers before retaining a string, without echoing the input.
fn endpoint(raw: &str, key: &'static str) -> Result<String, InvalidSetting> {
    if raw.contains(['@', '?', '#']) {
        return Err(InvalidSetting {
            key,
            expected: "a public endpoint without userinfo, query or fragment",
        });
    }
    Ok(raw.to_owned())
}
