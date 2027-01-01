//! The files root writes for Desktop, read strictly: `install.json`, `status.json`, the result of
//! a removal, and the lines of a proof. A value that is missing or odd is an error, never a guess. A
//! field that this version does not know is left out: the script can be newer than the app.

use cashpilot_securevm_core::types::{
    BROKEN, HELD, KIND_CHECK, KIND_GREEN, LEAK, NOT_APPLICABLE, NOT_PROVEN, ProofStep, STAYED_GREEN,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::io::Read;
use std::path::Path;

/// Far above any real file: `status.json` holds at most five cuts and one proof.
pub const MAX_FILE_BYTES: u64 = 256 << 10;

/// `write_install_json` of `scripts/cashpilot-vm`.
#[derive(Clone, Debug, Deserialize)]
pub struct Install {
    #[serde(rename = "schema")]
    pub _schema: u32,
    pub install_id: String,
    pub owner_uid: Option<u32>,
    pub phase: Phase,
    pub step: String,
    #[serde(rename = "install_pid")]
    pub _install_pid: Option<u64>,
    #[serde(rename = "boot_id")]
    pub _boot_id: String,
    pub script_sha: String,
    pub worker_url: String,
    pub net_base: String,
    #[serde(rename = "ram_mb")]
    pub _ram_mb: Option<u64>,
    #[serde(rename = "cpus")]
    pub _cpus: Option<u64>,
    #[serde(rename = "disk_gb")]
    pub _disk_gb: Option<u64>,
    pub ledger: Ledger,
}

/// What the install changed on this computer. The kept list of Undo comes from it.
#[derive(Clone, Debug, Deserialize)]
pub struct Ledger {
    pub pkg_manager: String,
    pub pkgs: Vec<String>,
    pub kernel_modules_extra: String,
    pub ip_forward_was: Option<u64>,
    pub forward_policy_set: bool,
    #[serde(rename = "firewalld_trusted_before")]
    pub _firewalld_trusted_before: bool,
    #[serde(rename = "user_created")]
    pub _user_created: bool,
    #[serde(rename = "host_firewall_started")]
    pub _host_firewall_started: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Installing,
    Ready,
    Removing,
    Removed,
}

/// `status_json` of `scripts/cashpilot-vm`.
#[derive(Clone, Debug, Deserialize)]
pub struct GuardStatus {
    #[serde(rename = "schema")]
    pub _schema: u32,
    pub install_id: String,
    pub boot_id: String,
    #[serde(rename = "checked_at")]
    pub _checked_at: i64,
    pub checked_up: Option<f64>,
    pub r#gen: i64,
    pub guard: Guard,
    pub tap: Tap,
    pub guest: Guest,
    pub stopped: bool,
    pub host_rules: Rules,
    #[serde(rename = "internet_ok_up")]
    pub _internet_ok_up: Option<f64>,
    pub guest_internet_up: Option<f64>,
    pub path: GuestPath,
    pub cuts: Vec<Cut>,
    pub last_cut: Option<Cut>,
    pub proof_running: bool,
    pub proof: Option<GuardProof>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Guard {
    pub state: GuardState,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum GuardState {
    Ok,
    Failed,
    Unknown,
}

/// The link of the guest, as root read it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Tap {
    Up,
    Down,
    Unreadable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Guest {
    Running,
    Stopped,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Rules {
    Ok,
    Failed,
}

/// The network root saw at its write. Desktop compares it with its own view.
#[derive(Clone, Debug, Deserialize)]
pub struct GuestPath {
    #[serde(rename = "uplink")]
    pub _uplink: String,
    #[serde(rename = "gateway")]
    pub _gateway: String,
    pub main_default: Option<Route>,
    pub addrs: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Route {
    pub dev: String,
    /// "" for a route without a gateway.
    pub gateway: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Cut {
    pub at: i64,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GuardProof {
    pub checked_at: i64,
    pub r#gen: i64,
    pub ok: bool,
    pub leak: bool,
    pub earners: Option<u64>,
    pub lines: Vec<String>,
}

/// `remove.json`, and what `remove --json` prints.
#[derive(Clone, Debug, Deserialize)]
pub struct Removal {
    pub removed: Vec<String>,
    pub kept: Vec<Kept>,
    pub left: Vec<String>,
}

/// A change that Undo leaves on purpose, with the command that undoes it by hand.
#[derive(Clone, Debug, Deserialize)]
pub struct Kept {
    pub what: String,
    pub undo: String,
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_sha256(s: &str) -> bool {
    hex(s, 64)
}

pub fn is_commit(s: &str) -> bool {
    hex(s, 40)
}

/// The schema is looked at first, so a file of a later one is refused as that.
fn schema_1<T: DeserializeOwned>(bytes: &[u8], name: &str) -> Result<T, String> {
    #[derive(Deserialize)]
    struct Probe {
        schema: Option<u32>,
    }
    let probe: Probe = serde_json::from_slice(bytes).map_err(|e| format!("{name}: {e}"))?;
    if probe.schema != Some(1) {
        return Err(format!("{name}: unknown schema"));
    }
    serde_json::from_slice(bytes).map_err(|e| format!("{name}: {e}"))
}

pub fn parse_install(bytes: &[u8]) -> Result<Install, String> {
    let install: Install = schema_1(bytes, "install.json")?;
    if !hex(&install.install_id, 32) {
        return Err("install.json: install_id is not 32 hex digits".into());
    }
    if !install.script_sha.is_empty() && !is_sha256(&install.script_sha) {
        return Err("install.json: script_sha is not a SHA-256".into());
    }
    Ok(install)
}

/// The owner alone, from a file that [`parse_install`] refused. `None`: it names no owner.
pub fn probe_owner(bytes: &[u8]) -> Option<u32> {
    #[derive(Deserialize)]
    struct Probe {
        owner_uid: Option<u32>,
    }
    serde_json::from_slice::<Probe>(bytes).ok()?.owner_uid
}

pub fn parse_status(bytes: &[u8]) -> Result<GuardStatus, String> {
    schema_1(bytes, "status.json")
}

pub fn parse_removal(bytes: &[u8]) -> Result<Removal, String> {
    let removal: Removal =
        serde_json::from_slice(bytes).map_err(|e| format!("remove result: {e}"))?;
    if removal.kept.iter().any(|k| k.what.is_empty()) {
        return Err("remove result: a kept item says nothing".into());
    }
    Ok(removal)
}

/// A regular file of at most [`MAX_FILE_BYTES`] that `owner` has; `None` when there is none. A link
/// is refused: root writes these files whole, through a rename. The owner is checked on the open
/// file, so it is the owner of what is read.
pub fn read_owned(path: &Path, owner: u32) -> Result<Option<Vec<u8>>, String> {
    use std::os::unix::fs::MetadataExt;
    let show = |e: std::io::Error| format!("{}: {e}", path.display());
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(show(e)),
    };
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(show(e)),
    };
    if file.metadata().map_err(show)?.uid() != owner {
        return Err(format!("{} does not belong to root", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(show)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{} is over {MAX_FILE_BYTES} bytes", path.display()));
    }
    Ok(Some(bytes))
}

/// The targets of `all_probe_targets`. Each comes once per address and port.
const TARGETS: [&str; 8] = [
    "host",
    "host-veth",
    "namespace-gateway",
    "lan-gateway",
    "lan-device",
    "tailnet-dns",
    "metadata",
    "home-public-ip",
];

pub const STEP_GUEST_FENCE: &str = "guest-lan-fence";
pub const STEP_PROOF: &str = "proof";

/// `selftest_leak_line` of the script.
fn is_leak(line: &str) -> bool {
    line.starts_with("FAIL ")
        && (line.ends_with(" answered the guest (reached)")
            || line.ends_with(" answered the guest (refused)"))
}

/// The lines of a proof as steps, and the lines that only inform. Each line is a status of six
/// characters and a text.
pub fn proof_steps(lines: &[String]) -> Result<(Vec<ProofStep>, Vec<String>), String> {
    let (mut steps, mut info) = (Vec::new(), Vec::new());
    for line in lines {
        let odd = || format!("proof line {line:?} has an unknown status");
        let (head, text) = line.split_at_checked(6).ok_or_else(odd)?;
        let (target, check) = match head {
            "ok    " => (STAYED_GREEN, HELD),
            "skip  " => (NOT_PROVEN, NOT_PROVEN),
            "note  " => (NOT_APPLICABLE, NOT_APPLICABLE),
            "FAIL  " if is_leak(line) => (LEAK, BROKEN),
            "FAIL  " => (BROKEN, BROKEN),
            "      " => {
                info.push(text.trim().to_owned());
                continue;
            }
            _ => return Err(odd()),
        };
        let mut words = text.split_whitespace();
        let first = words.next().unwrap_or_default();
        let second = words.next().unwrap_or_default();
        let without_fence = text
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .starts_with(" managed containers run ");
        let (id, kind, outcome) = if TARGETS.contains(&first) && second.contains(':') {
            (first, KIND_GREEN, target)
        } else if first == "desktop-worker" || first == "internet" {
            (first, KIND_CHECK, check)
        } else if text.starts_with("gVisor ") {
            ("gvisor", KIND_CHECK, check)
        } else if text.starts_with("the guest's own LAN fence") || without_fence {
            (STEP_GUEST_FENCE, KIND_CHECK, check)
        } else {
            (STEP_PROOF, KIND_CHECK, check)
        };
        steps.push(ProofStep {
            id: id.to_owned(),
            kind: kind.to_owned(),
            outcome: outcome.to_owned(),
            detail: text.to_owned(),
        });
    }
    Ok((steps, info))
}
