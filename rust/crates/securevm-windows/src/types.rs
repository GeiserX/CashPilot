//! Core Windows Secure VM types, plan validation, network classification,
//! status/prefs parsing, own-IP tracking, and drop counters.
//!
//! Ported from Go `internal/winvm/{plan,status,networks,routes,ownip,counters,prefs,port_acl}.go`
//! at `9aeb83bc`.

use crate::names::{Names, product_names};
use cashpilot_securevm_core::GoTime;
use cashpilot_securevm_core::goflag::go_quote;
use cashpilot_securevm_core::gojson::marshal_indent;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

/// plan.go:19 `PlanVersion`.
pub const PLAN_VERSION: i32 = 1;
/// plan.go:22 `maxPlanBytes`.
pub const MAX_PLAN_BYTES: usize = 8 << 20;
/// plan.go:25 `GiB`.
pub const GIB: u64 = 1 << 30;
/// plan.go:28 `DefaultGuestMemory`.
pub const DEFAULT_GUEST_MEMORY: u64 = 6 * GIB;

/// status.go:15 `StatusVersion`.
pub const STATUS_VERSION: i32 = 1;
/// status.go:18 `maxStatusBytes`.
pub const MAX_STATUS_BYTES: usize = 256 << 10;

/// status.go:21-27 data folder files.
pub const PLAN_FILE: &str = "desired.json";
pub const STATE_FILE: &str = "state.json";
pub const STATUS_FILE: &str = "status.json";
pub const LOCK_FILE: &str = "proof.lock";
pub const PREFS_FILE: &str = "prefs.json";

/// status.go:30-43 network & fence values.
pub const NET_CONNECTED: &str = "connected";
pub const NET_DISCONNECTED: &str = "disconnected";
pub const NET_OFF: &str = "off";
pub const NET_ABSENT: &str = "absent";

pub const FENCE_HELD: &str = "held";
pub const FENCE_CUT: &str = "cut";
pub const FENCE_REPROVE: &str = "reprove-needed";
pub const FENCE_UNPROVEN: &str = "unproven";

/// networks.go:24-28 `NetworkOK` refusal reasons.
pub const NETWORK_METERED: &str = "metered";
pub const NETWORK_UNAPPROVED: &str = "unapproved";
pub const NETWORK_UNKNOWN: &str = "unknown";

/// prefs.go:14,17
pub const MAX_PREFS_BYTES: usize = 16 << 10;
pub const MAX_UPLOAD_MBPS: i32 = 100_000;

/// ownip.go:11 `OwnIPTTL`.
pub const OWN_IP_TTL_SECS: i64 = 24 * 3600;

/// routes.go:23 `ifTypeLoopback`.
pub const IF_TYPE_LOOPBACK: u32 = 24;
/// routes.go:82 `fullTunnelBits`.
pub const FULL_TUNNEL_BITS: u8 = 4;

/// plan.go:54-61 Integration service IDs.
pub const IS_GUEST_SERVICE: &str = "6C09BB55-D683-4DA0-8931-C9BF705F6480";
pub const IS_HEARTBEAT: &str = "84EAAE65-2F2E-45F5-9BB5-0E857DC8EB47";
pub const IS_KVP: &str = "2A34B1C2-FD73-4043-8A5B-DD2159BC743F";
pub const IS_SHUTDOWN: &str = "9F8233AC-BE49-4C79-8EE3-E7E1985B2077";
pub const IS_TIME_SYNC: &str = "2497F4DE-E9FA-4204-80E4-4B75C46419C0";
pub const IS_VSS: &str = "5CED1297-4598-4915-A5FC-AD21BB4D02A4";

/// plan.go:66 `Integration`.
pub fn default_integration() -> BTreeMap<String, bool> {
    BTreeMap::from([
        (IS_HEARTBEAT.to_owned(), true),
        (IS_SHUTDOWN.to_owned(), true),
        (IS_TIME_SYNC.to_owned(), true),
        (IS_GUEST_SERVICE.to_owned(), false),
        (IS_KVP.to_owned(), false),
        (IS_VSS.to_owned(), false),
    ])
}

/// plan.go:84 `BindingsOff`.
pub fn bindings_off() -> Vec<String> {
    [
        "ms_tcpip6",
        "ms_server",
        "ms_msclient",
        "ms_lltdio",
        "ms_rspndr",
        "ms_lldp",
        "ms_implat",
        "ms_pppoe",
        "ms_rdma_ndk",
        "ms_netbt",
        "ms_ndisuio",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

/// IPv4 or IPv6 CIDR prefix matching Go's `netip.Prefix`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Prefix {
    addr: IpAddr,
    bits: u8,
}

impl Prefix {
    pub fn new(addr: IpAddr, bits: u8) -> Option<Self> {
        let max = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if bits > max {
            return None;
        }
        Some(Self { addr, bits })
    }

    pub fn must(s: &str) -> Self {
        s.parse().expect("valid static prefix")
    }

    pub fn addr(self) -> IpAddr {
        self.addr
    }

    pub fn bits(self) -> u8 {
        self.bits
    }

    pub fn is_v4(self) -> bool {
        self.addr.is_ipv4()
    }

    pub fn is_single_ip(self) -> bool {
        match self.addr {
            IpAddr::V4(_) => self.bits == 32,
            IpAddr::V6(_) => self.bits == 128,
        }
    }

    pub fn masked(self) -> Self {
        match self.addr {
            IpAddr::V4(v4) => {
                let raw = u32::from(v4);
                let mask = if self.bits == 0 {
                    0
                } else {
                    !0u32 << (32 - self.bits)
                };
                Self {
                    addr: IpAddr::V4(Ipv4Addr::from(raw & mask)),
                    bits: self.bits,
                }
            }
            IpAddr::V6(v6) => {
                let raw = u128::from(v6);
                let mask = if self.bits == 0 {
                    0
                } else {
                    !0u128 << (128 - self.bits)
                };
                Self {
                    addr: IpAddr::V6(Ipv6Addr::from(raw & mask)),
                    bits: self.bits,
                }
            }
        }
    }

    pub fn contains(self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                if self.bits == 0 {
                    return true;
                }
                let mask = !0u32 << (32 - self.bits);
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                if self.bits == 0 {
                    return true;
                }
                let mask = !0u128 << (128 - self.bits);
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
            _ => false,
        }
    }

    pub fn overlaps(self, other: Self) -> bool {
        let a = self.masked();
        let b = other.masked();
        match (a.addr, b.addr) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                a.contains(b.addr) || b.contains(a.addr)
            }
            _ => false,
        }
    }

    /// plan.go:431 `unmapPrefix`.
    pub fn unmap(self) -> Option<Self> {
        match self.addr {
            IpAddr::V4(_) => Some(self.masked()),
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    if self.bits < 96 {
                        return None;
                    }
                    Self::new(IpAddr::V4(v4), self.bits - 96).map(Self::masked)
                } else {
                    Some(self.masked())
                }
            }
        }
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.bits)
    }
}

impl FromStr for Prefix {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (a, b) = s
            .split_once('/')
            .ok_or_else(|| format!("netip.ParsePrefix({}): no '/'", go_quote(s)))?;
        let addr: IpAddr = a
            .parse()
            .map_err(|_| format!("netip.ParsePrefix({}): invalid address", go_quote(s)))?;
        let bits: u8 = b
            .parse()
            .map_err(|_| format!("netip.ParsePrefix({}): invalid bits", go_quote(s)))?;
        Self::new(addr, bits).ok_or_else(|| {
            format!(
                "netip.ParsePrefix({}): prefix length out of range",
                go_quote(s)
            )
        })
    }
}

impl Serialize for Prefix {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Prefix {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Go's `netip.Addr.Compare`: IPv4 before IPv6, then byte order.
pub fn cmp_ip(a: IpAddr, b: IpAddr) -> std::cmp::Ordering {
    match (a, b) {
        (IpAddr::V4(x), IpAddr::V4(y)) => x.octets().cmp(&y.octets()),
        (IpAddr::V6(x), IpAddr::V6(y)) => x.octets().cmp(&y.octets()),
        (IpAddr::V4(_), IpAddr::V6(_)) => std::cmp::Ordering::Less,
        (IpAddr::V6(_), IpAddr::V4(_)) => std::cmp::Ordering::Greater,
    }
}

/// plan.go:520 `sortPrefixes`.
pub fn sort_prefixes(ps: &mut [Prefix]) {
    ps.sort_by(|a, b| cmp_ip(a.addr, b.addr).then_with(|| a.bits.cmp(&b.bits)));
}

pub fn next_ipv4(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        IpAddr::V4(v4) => u32::from(v4)
            .checked_add(1)
            .map(|n| IpAddr::V4(Ipv4Addr::from(n))),
        IpAddr::V6(_) => None,
    }
}

pub fn unmap_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        IpAddr::V4(_) => ip,
    }
}

/// plan.go:91 `StaticDeny`.
pub fn static_deny() -> Vec<Prefix> {
    [
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "224.0.0.0/4",
        "240.0.0.0/4",
        "::/0",
    ]
    .into_iter()
    .map(Prefix::must)
    .collect()
}

/// plan.go:109 `natSpace`, `firstSubnet`.
pub fn nat_space() -> Prefix {
    Prefix::must("172.16.0.0/12")
}

pub fn first_subnet() -> Prefix {
    Prefix::must("172.31.250.0/29")
}

/// plan.go:118 `PickSubnet`.
pub fn pick_subnet(in_use: &[Prefix]) -> Result<Prefix, String> {
    let base = match nat_space().addr() {
        IpAddr::V4(v4) => u32::from(v4),
        IpAddr::V6(_) => unreachable!(),
    };
    let start = match first_subnet().addr() {
        IpAddr::V4(v4) => u32::from(v4),
        IpAddr::V6(_) => unreachable!(),
    };
    let n: u32 = 1 << (32 - 12 - 3); // /29s in /12
    let off = (start - base) >> 3;
    for i in 0..n {
        let a = base + (((off + i) % n) << 3);
        let cand = Prefix::new(IpAddr::V4(Ipv4Addr::from(a)), 29).unwrap();
        if !in_use.iter().any(|p| p.overlaps(cand)) {
            return Ok(cand);
        }
    }
    Err("no free /29 left in 172.16.0.0/12".into())
}

/// routes.go:68 `EgressSamples`.
pub fn egress_samples() -> Vec<IpAddr> {
    [
        "1.1.1.1",
        "9.9.9.9",
        "23.0.0.1",
        "64.0.0.1",
        "104.16.0.1",
        "151.101.1.1",
        "185.1.1.1",
        "200.0.0.1",
    ]
    .into_iter()
    .map(|s| s.parse().unwrap())
    .collect()
}

/// plan.go:31 `ESPolicy`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum EsPolicy {
    #[default]
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "keep")]
    Keep,
}

impl EsPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Keep => "keep",
        }
    }
}

/// plan.go:42 `ACL`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Acl {
    pub action: String,
    pub direction: String,
    pub remote: Prefix,
}

impl fmt::Display for Acl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.action, self.direction, self.remote)
    }
}

/// port_acl.go:16 `PortACL`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortAcl {
    pub id: String,
    pub name: String,
    pub direction: u8,
    pub action: u8,
    pub applicability: u8,
    #[serde(rename = "type")]
    pub acl_type: u8,
    pub local: String,
    pub local_bits: u8,
    pub remote: String,
    pub remote_bits: u8,
}

impl PortAcl {
    pub fn prefix(&self) -> Option<Prefix> {
        let ip: IpAddr = self.remote.parse().ok()?;
        Prefix::new(ip, self.remote_bits).map(Prefix::masked)
    }

    /// port_acl.go:46 `valid`.
    pub fn valid(&self) -> bool {
        let Some(q) = self.prefix() else {
            return false;
        };
        !self.id.is_empty()
            && self.id.len() <= 512
            && !self.name.is_empty()
            && self.name.len() <= 64
            && (1..=2).contains(&self.direction)
            && (1..=2).contains(&self.action)
            && self.applicability == 2
            && self.local.is_empty()
            && self.local_bits == 0
            && ((q.is_v4() && self.acl_type == 2) || (!q.is_v4() && self.acl_type == 3))
    }
}

/// port_acl.go:36 `portACLDigest`.
pub fn port_acl_digest(rows: &[PortAcl]) -> String {
    let mut keys: Vec<String> = rows
        .iter()
        .map(|row| serde_json::to_string(row).unwrap_or_default())
        .collect();
    keys.sort();
    let joined = keys.join("\n");
    let digest = Sha256::digest(joined.as_bytes());
    hex::encode(digest)
}

static OWNER_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[0-9a-f]{32}$").unwrap());
static SID_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^S-1-[0-9]+(-[0-9]+){1,15}$").unwrap());
static MAC_HEX_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[0-9A-F]{12}$").unwrap());
static GUID_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$",
    )
    .unwrap()
});
static DISK_ID_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[0-9a-f]{48}$").unwrap());
static IDENTITY_DIGEST_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[0-9a-f]{64}$").unwrap());
static WIN_PATH_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"^[A-Za-z]:\\[^"'`$;&|<>*?\p{Cc}]*$"#).unwrap());
/// The longest path a role takes, in the UTF-16 units Windows counts.
const MAX_WIN_PATH: usize = 240;

/// An absolute path on a drive, with no control character and none that ends a
/// quoted argument or starts an expression.
pub fn is_win_path(p: &str) -> bool {
    WIN_PATH_RE.is_match(p) && !p.contains("..") && p.encode_utf16().count() <= MAX_WIN_PATH
}

pub fn is_valid_owner(s: &str) -> bool {
    OWNER_RE.is_match(s)
}

pub fn is_valid_guid(s: &str) -> bool {
    GUID_RE.is_match(s)
}

pub fn is_valid_sid(s: &str) -> bool {
    SID_RE.is_match(s)
}

pub fn is_valid_digest(s: &str) -> bool {
    IDENTITY_DIGEST_RE.is_match(s)
}

pub fn is_valid_nat_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 260 && !s.chars().any(|c| c.is_control())
}

pub fn check_win_path(label: &str, p: &str) -> Result<(), String> {
    if !is_win_path(p) {
        return Err(format!(
            "{label} {} is not a valid Windows path",
            go_quote(p)
        ));
    }
    Ok(())
}

/// plan.go:283 `NormalizeMAC`.
pub fn normalize_mac(s: &str) -> Result<String, String> {
    let m: String = s
        .trim()
        .chars()
        .filter(|c| !matches!(c, '-' | ':' | '.'))
        .collect::<String>()
        .to_ascii_uppercase();
    if !MAC_HEX_RE.is_match(&m) {
        return Err(format!("MAC {} is not 12 hex digits", go_quote(s)));
    }
    if m == "000000000000" {
        return Err(format!("MAC {} is all zeros", go_quote(s)));
    }
    if matches!(
        m.as_bytes()[1],
        b'1' | b'3' | b'5' | b'7' | b'9' | b'B' | b'D' | b'F'
    ) {
        return Err(format!("MAC {} is a multicast address", go_quote(s)));
    }
    Ok(m)
}

/// plan.go:146 `OwnedDisk`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedDisk {
    pub path: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder_id: String,
}

impl OwnedDisk {
    pub fn validate(&self) -> Result<(), String> {
        check_win_path("disk path", &self.path)?;
        if !self.path.to_ascii_lowercase().ends_with(".vhdx") || !DISK_ID_RE.is_match(&self.id) {
            return Err("the VM disk needs a VHDX path and a recorded file ID".into());
        }
        if !self.folder_id.is_empty() && !DISK_ID_RE.is_match(&self.folder_id) {
            return Err("the VM disk folder needs a recorded file ID".into());
        }
        Ok(())
    }
}

/// plan.go:168 `OwnedDVD`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedDvd {
    pub id: String,
    pub path: String,
}

/// plan.go:173 `Plan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub version: i32,
    pub names: Names,
    pub vm_id: String,
    pub adapter_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_acls: Vec<PortAcl>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub guard_task_id: String,
    pub switch_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub management_adapter_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_bindings: Option<BTreeMap<String, bool>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub firewall_identity: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub nat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<OwnedDisk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dvds: Vec<OwnedDvd>,

    pub subnet: Prefix,
    pub gateway: IpAddr,
    pub guest_ip: IpAddr,
    pub host_vnic_mac: String,
    pub guest_mac: String,

    pub static_deny: Vec<Prefix>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub extra_exits: Vec<IpAddr>,

    pub dhcp_guard: bool,
    pub router_guard: bool,
    pub mac_spoofing: bool,

    pub proc_count: i32,
    pub proc_max: i32,
    pub proc_weight: i32,
    pub memory_bytes: u64,
    pub expose_virt: bool,
    pub checkpoints: String,
    pub auto_start: String,

    pub integration: BTreeMap<String, bool>,
    pub bindings_off: Vec<String>,

    pub enhanced_session: EsPolicy,
    pub created_guardian: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub guardian_id: String,

    pub owner: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub admin_grants_tracked: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub added_admin_sids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_admin_sids: Vec<String>,

    #[serde(default, deserialize_with = "null_as_empty")]
    pub gcs_baseline: Vec<String>,
    pub host_build: String,
    pub proved_at: GoTime,
}

/// plan.go:237 `Options`.
#[derive(Clone, Debug, Default)]
pub struct PlanOptions {
    pub names: Names,
    pub guest_memory: u64,
    pub subnet: Option<Prefix>,
    pub host_vnic_mac: String,
    pub guest_mac: String,
    pub enhanced_session: Option<EsPolicy>,
    pub extra_exits: Vec<IpAddr>,
}

/// plan.go:251 `LabOverrides`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabOverrides {
    #[serde(default)]
    pub min_host_ram: u64,
    #[serde(default)]
    pub guest_memory: u64,
    #[serde(default)]
    pub keep_enhanced_session: bool,
    #[serde(default)]
    pub instance: u32,
}

impl LabOverrides {
    pub fn apply(&self, mut o: PlanOptions) -> Result<PlanOptions, String> {
        let n = crate::names::lab_names(self.instance)?;
        o.names = n;
        if self.guest_memory != 0 {
            o.guest_memory = self.guest_memory;
        }
        if self.keep_enhanced_session {
            o.enhanced_session = Some(EsPolicy::Keep);
        }
        Ok(o)
    }
}

/// plan.go:415 `GCSBaseline`.
pub fn gcs_baseline(keys: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for k in keys {
        let clean = k
            .trim()
            .trim_matches(|c| c == '{' || c == '}')
            .to_ascii_uppercase();
        if !clean.is_empty() {
            set.insert(clean);
        }
    }
    set.into_iter().collect()
}

pub fn check_subnet(s: Prefix) -> Result<(), String> {
    if !s.is_v4() || s.bits() != 29 || s.masked() != s || !nat_space().contains(s.addr()) {
        return Err(format!("subnet {s} is not a /29 inside {}", nat_space()));
    }
    Ok(())
}

/// plan.go:300 `NewPlan`.
pub fn new_plan(o: PlanOptions, prev: Option<&Plan>) -> Result<Plan, String> {
    o.names.validate()?;
    let subnet = o.subnet.ok_or_else(|| "subnet is required".to_owned())?;
    check_subnet(subnet)?;

    let host_mac = if !o.host_vnic_mac.is_empty() {
        normalize_mac(&o.host_vnic_mac).map_err(|e| format!("host vNIC: {e}"))?
    } else if prev.is_some_and(|p| {
        !p.switch_id.is_empty()
            || !p.management_adapter_id.is_empty()
            || !p.vm_id.is_empty()
            || !p.proved_at.is_zero()
    }) {
        return Err("host vNIC: missing the recorded MAC".into());
    } else {
        String::new()
    };

    let guest_mac = normalize_mac(&o.guest_mac).map_err(|e| format!("guest: {e}"))?;
    if host_mac == guest_mac {
        return Err("the guest and the host vNIC have the same MAC".into());
    }

    let mem = if o.guest_memory == 0 {
        DEFAULT_GUEST_MEMORY
    } else {
        o.guest_memory
    };
    if !(2 * GIB..=64 * GIB).contains(&mem) || mem % (2 << 20) != 0 {
        return Err(format!(
            "guest memory {mem} is outside 2..64 GiB or not a multiple of 2 MiB"
        ));
    }

    let es = o.enhanced_session.unwrap_or(EsPolicy::Off);
    if es == EsPolicy::Keep && o.names == product_names() {
        return Err("the product VM requires Enhanced Session off; keep is a lab setting".into());
    }

    let mut exits: Vec<IpAddr> = Vec::new();
    for a in o.extra_exits {
        let a = unmap_ip(a);
        if !a.is_ipv4() || a.is_unspecified() {
            return Err(format!("other line exit {a} is not an IPv4 address"));
        }
        if !exits.contains(&a) {
            exits.push(a);
        }
    }
    exits.sort_by(|a, b| cmp_ip(*a, *b));

    let gw = next_ipv4(subnet.addr()).ok_or_else(|| "invalid subnet gateway".to_owned())?;
    let guest_ip = next_ipv4(gw).ok_or_else(|| "invalid guest IP".to_owned())?;

    let mut p = Plan {
        version: PLAN_VERSION,
        names: o.names.clone(),
        vm_id: String::new(),
        adapter_id: String::new(),
        port_acls: Vec::new(),
        guard_task_id: String::new(),
        switch_id: String::new(),
        management_adapter_id: String::new(),
        management_bindings: None,
        firewall_identity: String::new(),
        nat_id: String::new(),
        disk: None,
        dvds: Vec::new(),
        subnet,
        gateway: gw,
        guest_ip,
        host_vnic_mac: host_mac,
        guest_mac,
        static_deny: static_deny(),
        extra_exits: exits,
        dhcp_guard: true,
        router_guard: true,
        mac_spoofing: false,
        proc_count: 2,
        proc_max: 75,
        proc_weight: 50,
        memory_bytes: mem,
        expose_virt: false,
        checkpoints: "Disabled".into(),
        auto_start: "Nothing".into(),
        integration: default_integration(),
        bindings_off: bindings_off(),
        enhanced_session: es,
        created_guardian: false,
        guardian_id: String::new(),
        owner: String::new(),
        admin_grants_tracked: false,
        added_admin_sids: Vec::new(),
        pending_admin_sids: Vec::new(),
        gcs_baseline: Vec::new(),
        host_build: String::new(),
        proved_at: GoTime::default(),
    };

    if let Some(prev) = prev {
        if prev.names != o.names {
            return Err(format!(
                "the earlier plan belongs to {}, not {}",
                go_quote(&prev.names.vm),
                go_quote(&o.names.vm)
            ));
        }
        p.vm_id = prev.vm_id.clone();
        p.adapter_id = prev.adapter_id.clone();
        p.switch_id = prev.switch_id.clone();
        p.dvds = prev.dvds.clone();
        p.management_adapter_id = prev.management_adapter_id.clone();
        p.management_bindings = prev.management_bindings.clone();
        p.port_acls = prev.port_acls.clone();
        p.guard_task_id = prev.guard_task_id.clone();
        p.disk = prev.disk.clone();
        p.created_guardian = prev.created_guardian;
        p.guardian_id = prev.guardian_id.clone();
        p.nat_id = prev.nat_id.clone();
        p.firewall_identity = prev.firewall_identity.clone();
        p.owner = prev.owner.clone();
        p.admin_grants_tracked = prev.admin_grants_tracked;
        p.added_admin_sids = prev.added_admin_sids.clone();
        p.pending_admin_sids = prev.pending_admin_sids.clone();
    }

    Ok(p)
}

/// Deserializes a JSON `null` as `Vec::new()` (matching Go's `nil` slice).
pub fn null_as_empty<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// plan.go:454 `Dynamic`. Uses `Option<Vec<Prefix>>` and Go's exact field names
/// (`HostAddrs`, `OnLink`, `OwnIPs`, `Tunnels`) so `vm-inspect` JSON matches Go
/// byte for byte (`null` for unset slices).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Dynamic {
    #[serde(rename = "HostAddrs", default)]
    pub host_addrs: Option<Vec<Prefix>>,
    #[serde(rename = "OnLink", default)]
    pub on_link: Option<Vec<Prefix>>,
    #[serde(rename = "OwnIPs", default)]
    pub own_ips: Option<Vec<Prefix>>,
    #[serde(rename = "Tunnels", default)]
    pub tunnels: Option<Vec<Prefix>>,
}

impl Dynamic {
    pub fn from_vecs(
        host_addrs: Vec<Prefix>,
        on_link: Vec<Prefix>,
        own_ips: Vec<Prefix>,
        tunnels: Vec<Prefix>,
    ) -> Self {
        Self {
            host_addrs: (!host_addrs.is_empty()).then_some(host_addrs),
            on_link: (!on_link.is_empty()).then_some(on_link),
            own_ips: (!own_ips.is_empty()).then_some(own_ips),
            tunnels: (!tunnels.is_empty()).then_some(tunnels),
        }
    }
}

impl Plan {
    pub fn set_gcs_baseline(&mut self, keys: &[String]) {
        self.gcs_baseline = gcs_baseline(keys);
    }

    /// plan.go:467 `WantACLs`.
    pub fn want_acls(&self, d: &Dynamic) -> Vec<Acl> {
        let mut fixed = BTreeSet::new();
        let mut rows: Vec<Prefix> = Vec::new();
        for &s in &self.static_deny {
            let s = s.masked();
            if fixed.insert((cmp_key(s.addr()), s.bits())) {
                rows.push(s);
            }
        }
        let static_rows = rows.clone();
        for &a in &self.extra_exits {
            if let Some(q) = Prefix::new(unmap_ip(a), 32) {
                let key = (cmp_key(q.addr()), q.bits());
                if fixed.contains(&key) || static_rows.iter().any(|r| r.contains(q.addr())) {
                    continue;
                }
                fixed.insert(key);
                rows.push(q);
            }
        }
        let mut dyn_rows: Vec<Prefix> = Vec::new();
        for items in [&d.host_addrs, &d.on_link, &d.own_ips, &d.tunnels]
            .into_iter()
            .flatten()
        {
            for &q in items {
                if let Some(u) = q.unmap() {
                    dyn_rows.push(u);
                }
            }
        }
        let mut all = rows.clone();
        all.extend_from_slice(&dyn_rows);
        for (i, &q) in dyn_rows.iter().enumerate() {
            let key = (cmp_key(q.addr()), q.bits());
            if fixed.contains(&key) || dyn_rows[..i].contains(&q) {
                continue;
            }
            let covered = all
                .iter()
                .any(|&r| r != q && r.bits() < q.bits() && r.contains(q.addr()));
            if !covered {
                rows.push(q);
            }
        }
        sort_prefixes(&mut rows);
        rows.into_iter()
            .map(|r| Acl {
                action: "Deny".into(),
                direction: "Both".into(),
                remote: r,
            })
            .collect()
    }

    /// plan.go:530 `Marshal`.
    pub fn marshal(&self) -> Result<Vec<u8>, String> {
        let mut s = marshal_indent(self)?;
        s.push('\n');
        Ok(s.into_bytes())
    }

    /// plan.go:574 `validate`.
    pub fn validate(&self) -> Result<(), String> {
        let o = PlanOptions {
            names: self.names.clone(),
            guest_memory: self.memory_bytes,
            subnet: Some(self.subnet),
            host_vnic_mac: self.host_vnic_mac.clone(),
            guest_mac: self.guest_mac.clone(),
            enhanced_session: Some(self.enhanced_session.clone()),
            extra_exits: self.extra_exits.clone(),
        };
        let mut want = new_plan(o, Some(self)).map_err(|e| format!("plan: {e}"))?;
        want.gcs_baseline = gcs_baseline(&self.gcs_baseline);
        want.host_build = self.host_build.clone();
        want.proved_at = self.proved_at;

        for id in [&self.vm_id, &self.adapter_id, &self.switch_id] {
            if !id.is_empty() && !is_valid_guid(id) {
                return Err(format!("plan: ID {} is not a GUID", go_quote(id)));
            }
        }
        if !self.guard_task_id.is_empty() && self.guard_task_id != self.names.guard_task {
            return Err("plan: invalid scheduled task identity".into());
        }
        if !self.management_adapter_id.is_empty() && !is_valid_nat_id(&self.management_adapter_id) {
            return Err("plan: invalid management adapter identity".into());
        }
        if !self.nat_id.is_empty() && !is_valid_nat_id(&self.nat_id) {
            return Err("plan: invalid NAT identity".into());
        }
        if !self.firewall_identity.is_empty()
            && !IDENTITY_DIGEST_RE.is_match(&self.firewall_identity)
        {
            return Err("plan: invalid firewall identity".into());
        }
        if !self.guardian_id.is_empty() && !is_valid_digest(&self.guardian_id) {
            return Err("plan: invalid guardian fingerprint".into());
        }
        if let Some(disk) = &self.disk {
            disk.validate()?;
        }
        for a in &self.port_acls {
            if !a.valid() || a.action != 2 || !a.name.starts_with(&self.owner) {
                return Err("plan: invalid recorded port ACL".into());
            }
        }
        if self.dvds.len() > 2 {
            return Err("plan: too many recorded DVD drives".into());
        }
        for dvd in &self.dvds {
            if dvd.id.is_empty()
                || dvd.id.len() > 512
                || dvd.path.is_empty()
                || dvd.path.len() > 512
            {
                return Err("plan: invalid DVD attachment".into());
            }
        }
        if !self.owner.is_empty() && !is_valid_owner(&self.owner) {
            return Err(format!(
                "plan: owner {} is not 32 lower-case hex digits",
                go_quote(&self.owner)
            ));
        }
        let mut sids: Vec<&str> = Vec::new();
        for sid in self
            .added_admin_sids
            .iter()
            .chain(self.pending_admin_sids.iter())
        {
            if !is_valid_sid(sid) {
                return Err(format!(
                    "plan: {} is not a Windows account SID",
                    go_quote(sid)
                ));
            }
            if sids.iter().any(|s| s.eq_ignore_ascii_case(sid)) {
                return Err(format!("plan: {} is recorded twice", go_quote(sid)));
            }
            sids.push(sid.as_str());
        }
        if self != &want {
            return Err("plan: a fence field differs from what this code writes".into());
        }
        Ok(())
    }
}

fn cmp_key(ip: IpAddr) -> (u8, [u8; 16]) {
    match ip {
        IpAddr::V4(v4) => {
            let mut buf = [0u8; 16];
            buf[..4].copy_from_slice(&v4.octets());
            (0, buf)
        }
        IpAddr::V6(v6) => (1, v6.octets()),
    }
}

/// Wire wrapper that tolerates retired Go plan fields (`vhdxDir`, etc.) while
/// rejecting unknown fields (`plan.go:547-554`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PlanWire {
    #[serde(flatten)]
    plan: Plan,
    #[serde(default, rename = "vhdxDir")]
    _storage: Option<serde_json::Value>,
    #[serde(default, rename = "enhancedSessionOriginal")]
    _enhanced_original: Option<serde_json::Value>,
    #[serde(default, rename = "enhancedSessionChanged")]
    _enhanced_changed: Option<serde_json::Value>,
    #[serde(default, rename = "revokedAdminSids")]
    _revoked_grants: Option<serde_json::Value>,
}

/// Decode a single JSON document with no trailing data (`build.go:108 decodeStrict`).
pub fn decode_strict_json<T: serde::de::DeserializeOwned>(
    b: &[u8],
    max: usize,
) -> Result<T, String> {
    if b.len() > max {
        return Err(format!("{} bytes, over the {max} byte cap", b.len()));
    }
    let mut de = serde_json::Deserializer::from_slice(b);
    let val = T::deserialize(&mut de).map_err(|e| e.to_string())?;
    de.end()
        .map_err(|_| "trailing data after the document".to_owned())?;
    Ok(val)
}

/// plan.go:541 `LoadPlan`.
pub fn load_plan(b: &[u8]) -> Result<Plan, String> {
    if b.len() > MAX_PLAN_BYTES {
        return Err(format!(
            "plan is {} bytes, over the {MAX_PLAN_BYTES} byte cap",
            b.len()
        ));
    }
    let wire: PlanWire = decode_strict_json(b, MAX_PLAN_BYTES).map_err(|e| format!("plan: {e}"))?;
    let p = wire.plan;
    if p.version != PLAN_VERSION {
        return Err(format!(
            "plan version {}, this code reads {PLAN_VERSION}",
            p.version
        ));
    }
    p.validate()?;
    Ok(p)
}

/// Read a regular file up to `max` bytes (`securefile.go` `readCapped`).
pub fn read_capped(path: &Path, max: usize) -> Result<Vec<u8>, std::io::Error> {
    read_open(&crate::artifacts::open_file(path, false)?, max)
        .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Read an open file up to `max` bytes.
pub(crate) fn read_open(f: &std::fs::File, max: usize) -> Result<Vec<u8>, std::io::Error> {
    let mut buf = Vec::new();
    f.take((max + 1) as u64).read_to_end(&mut buf)?;
    if buf.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the file is over {max} bytes"),
        ));
    }
    Ok(buf)
}

/// networks.go:12 `NetworkID`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkId {
    pub gateway_mac: String,
    pub profile_id: String,
}

/// networks.go:18 `CurrentNetwork`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentNetwork {
    pub id: NetworkId,
    pub metered: bool,
}

/// networks.go:83 `normalizeNetwork`.
pub fn normalize_network(n: &NetworkId) -> Option<NetworkId> {
    let mac = normalize_mac(&n.gateway_mac).ok()?;
    let profile = n
        .profile_id
        .trim()
        .trim_matches(|c| c == '{' || c == '}')
        .to_ascii_uppercase();
    if profile.is_empty() {
        return None;
    }
    Some(NetworkId {
        gateway_mac: mac,
        profile_id: profile,
    })
}

/// networks.go:65 `NetworkOK`.
pub fn network_ok(cur: &CurrentNetwork, approved: &[NetworkId]) -> (bool, &'static str) {
    if cur.metered {
        return (false, NETWORK_METERED);
    }
    let Some(id) = normalize_network(&cur.id) else {
        return (false, NETWORK_UNKNOWN);
    };
    if approved
        .iter()
        .any(|a| normalize_network(a).is_some_and(|n| n == id))
    {
        return (true, "");
    }
    (false, NETWORK_UNAPPROVED)
}

/// routes.go:11 `IfClass`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IfClass {
    Ours,
    Loopback,
    Physical,
    ExternalVSwitch,
    Tunnel,
}

/// routes.go:28 `Interface`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Interface {
    pub if_index: i32,
    pub if_type: u32,
    pub physical_medium: u32,
    pub hardware_interface: bool,
    pub connector_present: bool,
    pub hidden: bool,
    pub component_id: String,
    pub description: String,
    pub vm_switch_id: String,
    pub switch_type: String,
    pub external_over_physical: bool,
}

/// routes.go:43 `Route`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub prefix: Prefix,
    pub if_index: i32,
    #[serde(default, with = "opt_ip")]
    pub next_hop: Option<IpAddr>,
    pub metric: u32,
}

/// routes.go:51 `Egress`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Egress {
    pub dest: IpAddr,
    pub if_index: i32,
}

/// routes.go:57 `HostNet`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostNet {
    #[serde(default)]
    pub interfaces: Vec<Interface>,
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub egress: Vec<Egress>,
    #[serde(default)]
    pub addrs: Vec<Prefix>,
}

/// routes.go:87 `Classify`.
pub fn classify(i: &Interface, our_switch_id: &str) -> IfClass {
    if !our_switch_id.is_empty() && i.vm_switch_id.eq_ignore_ascii_case(our_switch_id) {
        return IfClass::Ours;
    }
    if i.if_type == IF_TYPE_LOOPBACK {
        return IfClass::Loopback;
    }
    if i.hidden {
        return IfClass::Tunnel;
    }
    if i.component_id.eq_ignore_ascii_case("vms_mp") {
        if i.switch_type.eq_ignore_ascii_case("External") && i.external_over_physical {
            return IfClass::ExternalVSwitch;
        }
        return IfClass::Tunnel;
    }
    if i.connector_present && i.hardware_interface {
        return IfClass::Physical;
    }
    IfClass::Tunnel
}

fn class_of(h: &HostNet, if_index: i32, our_switch_id: &str) -> (IfClass, Interface) {
    for i in &h.interfaces {
        if i.if_index == if_index {
            return (classify(i, our_switch_id), i.clone());
        }
    }
    (
        IfClass::Tunnel,
        Interface {
            if_index,
            ..Interface::default()
        },
    )
}

fn egress_ok(c: IfClass) -> bool {
    matches!(c, IfClass::Physical | IfClass::ExternalVSwitch)
}

pub(crate) fn on_link(r: &Route) -> bool {
    r.next_hop.is_none_or(|a| a.is_unspecified())
}

fn if_name(i: &Interface) -> String {
    if !i.description.is_empty() {
        i.description.clone()
    } else {
        format!("interface {}", i.if_index)
    }
}

fn covered_by(p: Prefix, set: &[Prefix]) -> bool {
    set.iter()
        .any(|q| q.bits() <= p.bits() && q.contains(p.addr()))
}

/// networks.go:34 `HostDenies`.
pub fn host_denies(h: &HostNet, our_switch_id: &str) -> Vec<Prefix> {
    let mut out = Vec::new();
    let mut add = |p: Prefix| {
        if p.is_v4() && !out.contains(&p) {
            out.push(p);
        }
    };
    for &a in &h.addrs {
        if let Some(p) = Prefix::new(unmap_ip(a.addr()), 32) {
            add(p);
        }
    }
    for r in &h.routes {
        if !on_link(r) || r.prefix.bits() == 0 {
            continue;
        }
        let (c, _) = class_of(h, r.if_index, our_switch_id);
        if egress_ok(c) {
            add(r.prefix.masked());
        }
    }
    sort_prefixes(&mut out);
    out
}

/// routes.go:125 `TunnelPrefixes`.
pub fn tunnel_prefixes(h: &HostNet, our_switch_id: &str, covered: &[Prefix]) -> Vec<Prefix> {
    let mut out = Vec::new();
    for r in &h.routes {
        let p = r.prefix.masked();
        if !p.is_v4() {
            continue;
        }
        let (c, _) = class_of(h, r.if_index, our_switch_id);
        if c != IfClass::Tunnel {
            continue;
        }
        if covered_by(p, covered) || out.contains(&p) {
            continue;
        }
        out.push(p);
    }
    sort_prefixes(&mut out);
    out
}

/// routes.go:159 `FullTunnel`.
pub fn full_tunnel(h: &HostNet, our_switch_id: &str) -> (bool, String) {
    let static_d = static_deny();
    for r in &h.routes {
        let p = r.prefix.masked();
        if !p.is_v4() || p.bits() > FULL_TUNNEL_BITS || covered_by(p, &static_d) {
            continue;
        }
        let (c, i) = class_of(h, r.if_index, our_switch_id);
        if c == IfClass::Tunnel {
            return (
                true,
                format!(
                    "Your PC sends all traffic through a VPN ({p} via {}), so the apps would sell the VPN's address.",
                    if_name(&i)
                ),
            );
        }
    }
    for s in egress_samples() {
        let Some(e) = h.egress.iter().find(|e| e.dest == s) else {
            return (
                true,
                format!("Could not check where traffic to {s} leaves this PC."),
            );
        };
        let (c, i) = class_of(h, e.if_index, our_switch_id);
        if !egress_ok(c) {
            return (
                true,
                format!(
                    "Your PC sends traffic to {s} through a VPN ({}), so the apps would sell the VPN's address.",
                    if_name(&i)
                ),
            );
        }
    }
    (false, String::new())
}

/// networks.go:98 `SubnetCollision`.
pub fn subnet_collision(h: &HostNet, our_switch_id: &str, sub: Prefix) -> (bool, String) {
    let Some(gw) = next_ipv4(sub.addr()) else {
        return (false, String::new());
    };
    for &a in &h.addrs {
        if !a.is_v4() {
            continue;
        }
        if a.addr() == gw && a.bits() == sub.bits() {
            continue;
        }
        if a.masked().overlaps(sub) {
            return (
                true,
                format!(
                    "Another network on this PC ({}) now uses the VM's addresses ({sub}).",
                    a.masked()
                ),
            );
        }
    }
    for r in &h.routes {
        if !on_link(r) || !r.prefix.masked().overlaps(sub) {
            continue;
        }
        let (c, i) = class_of(h, r.if_index, our_switch_id);
        if c == IfClass::Ours || (c == IfClass::Tunnel && r.prefix.bits() <= FULL_TUNNEL_BITS) {
            continue;
        }
        return (
            true,
            format!(
                "Another network on this PC ({} on {}) now uses the VM's addresses ({sub}).",
                r.prefix.masked(),
                if_name(&i)
            ),
        );
    }
    (false, String::new())
}

/// ownip.go:16 `OwnIPs`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnIps {
    #[serde(default, deserialize_with = "null_seen")]
    pub seen: BTreeMap<String, GoTime>,
    #[serde(default)]
    pub filled: bool,
}

fn null_seen<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, GoTime>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

impl OwnIps {
    /// ownip.go:28 `Observe`.
    pub fn observe(&mut self, now: chrono::DateTime<chrono::Utc>, answers: &[IpAddr]) {
        let got: Vec<IpAddr> = answers
            .iter()
            .copied()
            .map(unmap_ip)
            .filter(|a| a.is_ipv4() && !a.is_unspecified())
            .collect();
        if got.is_empty() {
            return;
        }
        let now_gt = GoTime::at(now.fixed_offset());
        for a in got {
            self.seen.insert(a.to_string(), now_gt);
        }
        self.filled = true;
        self.seen.retain(|_, t| {
            t.0.is_none_or(|seen_at| {
                (now - seen_at.with_timezone(&chrono::Utc)).num_seconds() < OWN_IP_TTL_SECS
            })
        });
    }

    pub fn active(&self) -> Vec<IpAddr> {
        let mut out: Vec<IpAddr> = self
            .seen
            .keys()
            .filter_map(|k| k.parse::<IpAddr>().ok())
            .collect();
        out.sort_by(|a, b| cmp_ip(*a, *b));
        out
    }

    pub fn prefixes(&self) -> Vec<Prefix> {
        self.active()
            .into_iter()
            .filter_map(|a| Prefix::new(a, 32))
            .collect()
    }
}

/// counters.go:6 `DropSample`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropSample {
    pub out: u64,
    #[serde(rename = "in")]
    pub in_drops: u64,
    pub source: String,
}

/// counters.go:15 `DropTracker`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropTracker {
    pub last: Option<DropSample>,
    pub total: u64,
}

impl DropTracker {
    /// counters.go:25 `Add`.
    pub fn add(&mut self, s: DropSample) -> u64 {
        let delta = match &self.last {
            None => 0,
            Some(last) if last.source != s.source => 0,
            Some(last) if s.out < last.out || s.in_drops < last.in_drops => s.out + s.in_drops,
            Some(last) => (s.out - last.out) + (s.in_drops - last.in_drops),
        };
        self.total += delta;
        self.last = Some(s);
        delta
    }
}

/// hyperv.go:202 `Usage`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub cpu_percent: i32,
    pub memory_bytes: u64,
    pub uptime_seconds: u64,
    pub disk_bytes: u64,
    pub bytes_sent: Option<u64>,
}

/// diff.go:54 `LiveAdapter`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAdapter {
    pub id: String,
    pub switch_id: String,
    pub mac: String,
}

/// diff.go:61 `LiveNAT`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveNat {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub prefix: Prefix,
}

/// diff.go:68 `LiveRule`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRule {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub identity: String,
    pub direction: String,
    pub action: String,
    pub enabled: bool,
    pub if_index: i32,
}

impl fmt::Display for LiveRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{Identity:{} Direction:{} Action:{} Enabled:{} IfIndex:{}}}",
            self.identity, self.direction, self.action, self.enabled, self.if_index
        )
    }
}

/// diff.go:77 `Neighbor`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Neighbor {
    pub ip: IpAddr,
    pub mac: String,
    pub state: String,
}

impl fmt::Display for Neighbor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{IP:{} MAC:{} State:{}}}",
            self.ip, self.mac, self.state
        )
    }
}

/// diff.go:84 `Change`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub field: String,
    pub want: String,
    pub got: String,
}

/// diff.go:13 `LiveState`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LiveState {
    pub vm_exists: bool,
    pub vm_state: String,
    #[serde(default)]
    pub adapters: Vec<LiveAdapter>,
    #[serde(default)]
    pub acls: Vec<Acl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_acls: Option<Vec<PortAcl>>,
    pub ext_acls: i32,
    pub dhcp_guard: bool,
    pub router_guard: bool,
    pub mac_spoofing: bool,
    pub static_mac: String,
    pub proc_count: i32,
    pub proc_max: i32,
    pub proc_weight: i32,
    pub expose_virt: bool,
    pub memory_bytes: u64,
    pub dynamic_memory: bool,
    pub checkpoints: String,
    pub auto_start: String,
    #[serde(default)]
    pub integration: BTreeMap<String, bool>,
    pub dvds: i32,
    pub disks: i32,
    #[serde(default)]
    pub passthrough: Vec<String>,
    pub switch_type: String,
    pub switch_ports: i32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub management_dhcp: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub management_adapter_id: String,
    pub vnic_if_index: i32,
    pub vnic_mac: String,
    #[serde(default)]
    pub bindings: BTreeMap<String, bool>,
    #[serde(default)]
    pub protocols_on: Vec<String>,
    #[serde(default)]
    pub nats: Vec<LiveNat>,
    #[serde(default)]
    pub firewall: Vec<LiveRule>,
    pub host_neighbor: Option<Neighbor>,
    pub enhanced_session: bool,
    pub gcs: Option<Vec<String>>,
    pub host_build: String,
}

/// status.go:47 `Status`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub version: i32,
    pub written_at: GoTime,
    pub vm: String,
    pub network: String,
    pub fence: String,
    pub reason: String,
    pub changes: Option<Vec<Change>>,
    pub proved_at: GoTime,
    pub blocked: Option<u64>,
    pub blocked_since: GoTime,
    pub enhanced_session: String,
    pub usage: Option<Usage>,
}

impl Status {
    pub fn read_only(&self) -> bool {
        self.version != STATUS_VERSION
    }
}

/// status.go:70 `WriteStatus`.
pub fn write_status(dir: &Path, mut s: Status) -> Result<(), String> {
    s.version = STATUS_VERSION;
    let mut text = marshal_indent(&s)?;
    text.push('\n');
    crate::artifacts::write_journaled_atomic(dir, STATUS_FILE, text.as_bytes(), 0o644)
}

/// status.go:81 `ReadStatus`.
pub fn read_status(path: &Path) -> Result<Status, String> {
    let raw = read_capped(path, MAX_STATUS_BYTES).map_err(|e| e.to_string())?;
    parse_status(&raw)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct StrictStatus {
    version: i32,
    #[serde(default)]
    written_at: GoTime,
    #[serde(default)]
    vm: String,
    #[serde(default)]
    network: String,
    #[serde(default)]
    fence: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    changes: Option<Vec<Change>>,
    #[serde(default)]
    proved_at: GoTime,
    #[serde(default)]
    blocked: Option<u64>,
    #[serde(default)]
    blocked_since: GoTime,
    #[serde(default)]
    enhanced_session: String,
    #[serde(default)]
    usage: Option<Usage>,
}

/// status.go:93 `ParseStatus`.
pub fn parse_status(b: &[u8]) -> Result<Status, String> {
    if b.len() > MAX_STATUS_BYTES {
        return Err(format!(
            "status is {} bytes, over the {MAX_STATUS_BYTES} byte cap",
            b.len()
        ));
    }
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        version: i32,
    }
    let probe: Probe = serde_json::from_slice(b).map_err(|e| format!("status: {e}"))?;
    if probe.version < 1 {
        return Err("status: no version, so this is not a status file".into());
    }
    if probe.version == STATUS_VERSION {
        let s: StrictStatus =
            decode_strict_json(b, MAX_STATUS_BYTES).map_err(|e| format!("status: {e}"))?;
        if !matches!(
            s.network.as_str(),
            NET_CONNECTED | NET_DISCONNECTED | NET_OFF | NET_ABSENT
        ) {
            return Err(format!(
                "status: unknown network state {}",
                go_quote(&s.network)
            ));
        }
        if !matches!(
            s.fence.as_str(),
            FENCE_HELD | FENCE_CUT | FENCE_REPROVE | FENCE_UNPROVEN
        ) {
            return Err(format!(
                "status: unknown fence state {}",
                go_quote(&s.fence)
            ));
        }
        Ok(Status {
            version: s.version,
            written_at: s.written_at,
            vm: s.vm,
            network: s.network,
            fence: s.fence,
            reason: s.reason,
            changes: s.changes,
            proved_at: s.proved_at,
            blocked: s.blocked,
            blocked_since: s.blocked_since,
            enhanced_session: s.enhanced_session,
            usage: s.usage,
        })
    } else {
        let s: Status =
            decode_strict_json(b, MAX_STATUS_BYTES).map_err(|e| format!("status: {e}"))?;
        Ok(s)
    }
}

/// prefs.go:24 `Prefs`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Prefs {
    #[serde(default)]
    pub keep_off: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub approved_networks: Vec<NetworkId>,
    #[serde(default)]
    pub upload_limit_mbps: i32,
}

/// prefs.go:33 `ParsePrefs`.
pub fn parse_prefs(b: &[u8]) -> Result<Prefs, String> {
    if b.len() > MAX_PREFS_BYTES {
        return Err(format!(
            "prefs is {} bytes, over the {MAX_PREFS_BYTES} byte cap",
            b.len()
        ));
    }
    let p: Prefs = decode_strict_json(b, MAX_PREFS_BYTES).map_err(|e| format!("prefs: {e}"))?;
    for n in &p.approved_networks {
        if normalize_network(n).is_none() {
            return Err(format!(
                "prefs: approved network {{GatewayMAC:{} ProfileID:{}}} needs a gateway MAC and a profile ID",
                n.gateway_mac, n.profile_id
            ));
        }
    }
    if p.upload_limit_mbps < 0 || p.upload_limit_mbps > MAX_UPLOAD_MBPS {
        return Err(format!(
            "prefs: upload limit {} is outside 0..{MAX_UPLOAD_MBPS}",
            p.upload_limit_mbps
        ));
    }
    Ok(p)
}

/// prefs.go:59 `LoadPrefs`.
pub fn load_prefs(dir: &Path) -> Result<Prefs, String> {
    let path = dir.join(PREFS_FILE);
    match read_capped(&path, MAX_PREFS_BYTES) {
        Ok(b) => parse_prefs(&b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Prefs::default()),
        Err(e) => Err(e.to_string()),
    }
}

pub mod opt_ip {
    use super::*;
    pub fn serialize<S: Serializer>(a: &Option<IpAddr>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&a.map(|x| x.to_string()).unwrap_or_default())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IpAddr>, D::Error> {
        let s = Option::<String>::deserialize(d)?.unwrap_or_default();
        if s.is_empty() {
            return Ok(None);
        }
        s.parse().map(Some).map_err(serde::de::Error::custom)
    }
}
