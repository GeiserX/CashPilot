//! Pure LAN-fence decision layer and firewall rule rendering shared by the worker.
//!
//! Starts from the pure decision model of `desktop-fence::lanfence` and adds:
//! - `MODE_OPERATOR` for `CASHPILOT_CONTAINER_NETWORK`
//! - `render_nft`, `render_iptables`, `rule_names`, `connected_subnets`,
//!   `parse_nft_counters`, `parse_iptables_counters`, `parse_tunnels`, `tunnel_allows`
//! - configurable helper image, entrypoint, and `FENCE_BACKEND`
//! - WireGuard support in `tunnel_entry`
//! - `egress_target` / `exit_targets` matching Python `ipaddress.IPv4Address.is_global`

#![forbid(unsafe_code)]

pub mod rules;

pub use rules::{
    Allow, BLOCKED, BRIDGE_INTERFACE, EGRESS_PREFIX, FWD_EST_RULE, HOST_RULE, IN_EST_RULE,
    IPV6_FWD_RULE, IPV6_HOST_RULE, Ipv4Net, MASQ_RULE, MAX_EXITS, NETWORK_LABEL,
    NETWORK_LABEL_VALUE, NETWORK_NAME, TABLE, TUNNEL_RULE_PREFIX, TunnelSpec, connected_rule,
    connected_subnets, egress_rule, egress_target, exit_targets, is_global_ipv4, masq_rule,
    parse_iptables_counters, parse_nft_counters, parse_tunnels, render_iptables, render_nft,
    rule_names, tunnel_allows, tunnel_rule,
};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

pub const MODE_OPERATOR: &str = "operator";
pub const MODE_OFF: &str = "off";
pub const MODE_ON: &str = "on";
pub const MODE_LEGACY: &str = "legacy";
pub const MODE_UNSUPPORTED: &str = "unsupported";

pub const PODMAN_UNSUPPORTED: &str = "CashPilot Club cannot fence earners off the LAN on Podman yet: its Docker-compatible API does not keep the network settings the fence relies on";

pub const RECHECK_SECONDS: u64 = 300;
pub const GUARD_SECONDS: u64 = 30;
pub const HELPER_NAME: &str = "cashpilot-fence";
pub const PROBE_LABEL: &str = "cashpilot.probe";
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(20);
pub const HELPER_GRACE: Duration = Duration::from_secs(10);
pub const HELPER_POLL: Duration = Duration::from_millis(250);

pub const PROC_IPV6: &str = "/proc/sys/net/ipv6";
pub const PROC_IF_INET6: &str = "/proc/net/if_inet6";
pub const PROC_ROUTE: &str = "/proc/net/route";

pub const OPT_BRIDGE_NAME: &str = "com.docker.network.bridge.name";
pub const OPT_MASQUERADE: &str = "com.docker.network.bridge.enable_ip_masquerade";
pub const OPT_ICC: &str = "com.docker.network.bridge.enable_icc";

pub const FENCE_DNS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];
pub const NO_NEW_PRIVILEGES: &str = "no-new-privileges:true";
pub const ROLE_TUNNEL: &str = "tunnel";
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_ROLE: &str = "cashpilot.role";
pub const LABEL_FENCE_GATED: &str = "cashpilot.fence_gated";

pub type Labels = BTreeMap<String, String>;

/// Normalize `CASHPILOT_ISOLATION` for the worker (`app/lan_fence.py:setting()`).
pub fn worker_setting(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" => "on",
        "off" => "off",
        _ => "auto",
    }
}

/// Summary of a managed earner container for fence mode / outside classification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FenceEarner {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub running: bool,
    pub tunnel: bool,
    pub network_mode: String,
    /// Endpoint network name -> network ID.
    pub networks: BTreeMap<String, String>,
}

pub fn earner_from_summary(
    id: &str,
    names: &[String],
    state: &str,
    labels: &Labels,
    network_mode: &str,
    networks: Option<&BTreeMap<String, String>>,
) -> FenceEarner {
    FenceEarner {
        id: id.to_owned(),
        name: names
            .first()
            .map(|n| n.strip_prefix('/').unwrap_or(n).to_owned())
            .unwrap_or_default(),
        slug: labels.get(LABEL_SERVICE).cloned().unwrap_or_default(),
        running: state.eq_ignore_ascii_case("running"),
        tunnel: labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL),
        network_mode: network_mode.to_owned(),
        networks: networks.cloned().unwrap_or_default(),
    }
}

pub fn on_default_bridge(e: &FenceEarner) -> bool {
    e.network_mode == "bridge" || e.network_mode == "default" || e.networks.contains_key("bridge")
}

/// Resolve the worker's isolation mode (`app/lan_fence.py:resolve_mode`).
pub fn resolve_worker_mode(
    operator_network: Option<&str>,
    setting: &str,
    podman: bool,
    managed_network: bool,
    bound_to_removed: bool,
    remembered_on: bool,
    earners: &[FenceEarner],
) -> &'static str {
    if operator_network.is_some_and(|n| !n.trim().is_empty()) {
        return MODE_OPERATOR;
    }
    let chosen = worker_setting(setting);
    if chosen == "off" {
        return MODE_OFF;
    }
    if podman {
        return MODE_UNSUPPORTED;
    }
    if chosen == "on"
        || remembered_on
        || managed_network
        || bound_to_removed
        || !earners.iter().any(on_default_bridge)
    {
        return MODE_ON;
    }
    MODE_LEGACY
}

pub fn bound_to_removed(network_exists: bool, earners: &[FenceEarner]) -> bool {
    !network_exists
        && earners
            .iter()
            .any(|e| e.networks.contains_key(NETWORK_NAME))
}

fn label_of(e: &FenceEarner) -> String {
    if e.slug.is_empty() {
        e.name.clone()
    } else {
        e.slug.clone()
    }
}

/// Classify earners outside the fence (`app/lan_fence.py:_outside_containers` + `_set_outside`).
pub fn outside_fence(
    earners: &[FenceEarner],
    on_network: &str,
    legacy: bool,
) -> (Vec<String>, Vec<String>) {
    let (mut run, mut stop) = (BTreeSet::new(), BTreeSet::new());
    for e in earners {
        let mode = if e.network_mode.is_empty() {
            "bridge"
        } else {
            e.network_mode.as_str()
        };
        if mode == "host" || mode == "none" || mode.starts_with("container:") {
            continue;
        }
        if legacy {
            if !on_default_bridge(e) {
                continue;
            }
        } else if only_on(e, on_network) && mode == on_network {
            continue;
        }
        if e.running {
            run.insert(label_of(e));
        } else {
            stop.insert(label_of(e));
        }
    }
    let stopped = stop.difference(&run).cloned().collect();
    (run.into_iter().collect(), stopped)
}

pub fn only_on(e: &FenceEarner, network: &str) -> bool {
    e.networks.contains_key(network) && e.networks.len() == 1
}

pub fn stale_endpoint(e: &FenceEarner, current_id: &str) -> bool {
    e.networks
        .get(NETWORK_NAME)
        .is_some_and(|old| !old.is_empty() && old != current_id)
}

/// Docker network creation parameters for `cashpilot-isolated`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCreate {
    pub driver: String,
    pub options: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub enable_ipv6: Option<bool>,
}

pub fn fence_network_options() -> NetworkCreate {
    let m = |p: &[(&str, &str)]| {
        p.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    NetworkCreate {
        driver: "bridge".into(),
        options: m(&[
            (OPT_BRIDGE_NAME, BRIDGE_INTERFACE),
            (OPT_MASQUERADE, "false"),
            (OPT_ICC, "false"),
        ]),
        labels: m(&[(NETWORK_LABEL, NETWORK_LABEL_VALUE)]),
        enable_ipv6: Some(false),
    }
}

/// Validate a labeled managed network (`app/lan_fence.py:_check_managed`).
pub fn check_managed_network(
    driver: &str,
    options: &BTreeMap<String, String>,
) -> Result<(), String> {
    let required = [
        (OPT_BRIDGE_NAME, BRIDGE_INTERFACE),
        (OPT_MASQUERADE, "false"),
        (OPT_ICC, "false"),
    ];
    let wrong: Vec<&str> = required
        .iter()
        .filter(|&&(k, v)| {
            options
                .get(k)
                .map(|actual| actual.to_ascii_lowercase())
                .as_deref()
                != Some(v)
        })
        .map(|&(k, _)| k)
        .collect();
    if driver != "bridge" || !wrong.is_empty() {
        let why = if wrong.is_empty() {
            format!("driver {driver}")
        } else {
            wrong.join(", ")
        };
        return Err(format!(
            "The {NETWORK_NAME} network carries CashPilotClub's label but not the settings its fence needs ({why}). Remove it, or move its containers off it, so CashPilotClub can create it again."
        ));
    }
    Ok(())
}

/// Output JSON printed by `cashpilot-worker fence-helper <apply|read>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FenceResult {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub extra_subnets: Vec<String>,
    #[serde(default)]
    pub egress: Option<String>,
    #[serde(default)]
    pub exits: Vec<String>,
    #[serde(default)]
    pub ipv6: bool,
    #[serde(default)]
    pub present: bool,
    #[serde(default)]
    pub matches: bool,
    #[serde(default)]
    pub counters: BTreeMap<String, i64>,
    #[serde(default)]
    pub bridge_ipv6: Option<String>,
}

/// Parse the last JSON line from the helper container's stdout.
pub fn parse_fence_result(stdout: &str) -> Result<FenceResult, String> {
    let trimmed = stdout.trim();
    let last = trimmed.rsplit('\n').next().unwrap_or("").trim();
    if last.is_empty() {
        return Err("the fence helper printed nothing".into());
    }
    serde_json::from_str(last)
        .map_err(|e| format!("the fence helper printed something that is not its result: {e}"))
}

/// Exits and tunnel exceptions passed into the helper environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FenceExits {
    pub own: String,
    pub others: Vec<String>,
    pub complete: bool,
    pub tunnels: Vec<String>,
}

impl FenceExits {
    pub fn env(&self, filtered: bool) -> Vec<String> {
        let mut out = vec![format!("FENCE_EGRESS={}", self.own)];
        if !filtered {
            return out;
        }
        out.push(format!("FENCE_EXITS={}", self.others.join(",")));
        out.push(format!(
            "FENCE_EXITS_COMPLETE={}",
            if self.complete { "1" } else { "0" }
        ));
        out.push(format!("FENCE_TUNNELS={}", self.tunnels.join(",")));
        out
    }
}

/// Other public IPv4 exits excluding `own`, capped at `MAX_EXITS - 1`.
pub fn other_exits<S: AsRef<str>>(values: &[S], own: &str) -> Vec<String> {
    let mut out: Vec<String> = exit_targets(values)
        .into_iter()
        .filter(|ip| ip != own)
        .collect();
    out.truncate(MAX_EXITS - 1);
    out
}

/// Format a running tunnel's exception entry (`app/lan_fence.py:tunnel_env`), including WireGuard.
pub fn tunnel_entry(fence_ip: Option<&str>, read: impl Fn(&str) -> String) -> String {
    let Some(Ok(IpAddr::V4(src))) = fence_ip.map(str::parse::<IpAddr>) else {
        return String::new();
    };
    match read("kind").as_str() {
        "tailscale" => format!("{src}:udp"),
        "socks5" | "http" => {
            let ip = read("proxy_ip").parse::<IpAddr>();
            let port = read("proxy_port").parse::<i64>();
            match (ip, port) {
                (Ok(IpAddr::V4(ip)), Ok(port)) if (1..=65535).contains(&port) => {
                    format!("{src}:tcp:{ip}:{port}")
                }
                _ => String::new(),
            }
        }
        "wireguard" => {
            let ip = read("proxy_ip").parse::<IpAddr>();
            let port = read("proxy_port").parse::<i64>();
            match (ip, port) {
                (Ok(IpAddr::V4(ip)), Ok(port)) if (1..=65535).contains(&port) => {
                    format!("{src}:udp:{ip}:{port}")
                }
                _ => String::new(),
            }
        }
        _ => String::new(),
    }
}

/// Helper container configuration for running `cashpilot-worker fence-helper`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperSpec {
    pub image: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub user: String,
    pub labels: BTreeMap<String, String>,
    pub healthcheck: Vec<String>,
    pub network_mode: String,
    pub readonly_rootfs: bool,
    pub tmpfs: BTreeMap<String, String>,
    pub cap_drop: Vec<String>,
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub privileged: bool,
    pub pids_limit: i64,
    pub memory: i64,
}

/// Build the helper container spec for the Rust worker image.
pub fn worker_helper_spec(
    image: &str,
    action: &str,
    subnet: &str,
    backend: &str,
    exits: &FenceExits,
    filtered: bool,
) -> HelperSpec {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let mut env = vec![
        format!("FENCE_IFACE={BRIDGE_INTERFACE}"),
        format!("FENCE_SUBNET={subnet}"),
        format!("FENCE_FILTER={}", if filtered { "1" } else { "0" }),
        format!("FENCE_BACKEND={backend}"),
    ];
    env.extend(exits.env(filtered));
    HelperSpec {
        image: image.to_owned(),
        entrypoint: s(&["/app/cashpilot-worker", "fence-helper"]),
        cmd: vec![action.to_owned()],
        env,
        user: "0:0".into(),
        labels: [(PROBE_LABEL.to_owned(), "fence".to_owned())].into(),
        healthcheck: s(&["NONE"]),
        network_mode: "host".into(),
        readonly_rootfs: true,
        tmpfs: [("/run".to_owned(), "size=1m".to_owned())].into(),
        cap_drop: s(&["ALL"]),
        cap_add: s(&["NET_ADMIN", "NET_RAW"]),
        security_opt: s(&[NO_NEW_PRIVILEGES]),
        privileged: false,
        pids_limit: 64,
        memory: 64 << 20,
    }
}

/// Container state fields inspected by `helper_busy`.
#[derive(Debug, Clone, Default)]
pub struct HelperState {
    pub running: bool,
    pub restarting: bool,
    pub status: String,
    pub finished_at: Option<f64>,
}

/// True when another process is still using the helper container
/// (`app/lan_fence.py:_helper_busy`).
pub fn helper_busy(st: Option<&HelperState>, created: Option<f64>, now: f64) -> bool {
    let Some(st) = st else {
        return false;
    };
    if st.running || st.restarting {
        return true;
    }
    let recent = |t: Option<f64>| t.is_some_and(|t| now - t < HELPER_GRACE.as_secs_f64());
    match st.status.as_str() {
        "created" => recent(created),
        "exited" | "dead" => recent(st.finished_at),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE_SAMPLE: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0171A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t0071A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
ens3\t007100CB\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
br-1234\t000012AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
cp-isolated\t000013AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
tailscale0\t00004064\t00000000\t0001\t0\t0\t0\t0000C0FF\t0\t0\t0
ens3\t000000CC\t017100CB\t0003\t0\t0\t0\t000000FF\t0\t0\t0
";

    const GOLDEN_NFT: &str = "\
table ip cashpilot
delete table ip cashpilot
table ip6 cashpilot
delete table ip6 cashpilot
table ip cashpilot {
  chain postrouting {
    type nat hook postrouting priority srcnat; policy accept;
    ip saddr 172.18.0.0/16 oifname != \"cp-isolated\" counter masquerade comment \"masquerade-172.18.0.0/16\"
  }
  chain forward {
    type filter hook forward priority -150; policy accept;
    iifname \"cp-isolated\" ct state established,related ct direction reply counter accept comment \"forward-reply\"
    iifname \"cp-isolated\" ip daddr 10.0.0.0/8 counter drop comment \"rfc1918-10\"
    iifname \"cp-isolated\" ip daddr 172.16.0.0/12 counter drop comment \"rfc1918-172\"
    iifname \"cp-isolated\" ip daddr 192.168.0.0/16 counter drop comment \"rfc1918-192\"
    iifname \"cp-isolated\" ip daddr 100.64.0.0/10 counter drop comment \"cgnat\"
    iifname \"cp-isolated\" ip daddr 169.254.0.0/16 counter drop comment \"link-local\"
    iifname \"cp-isolated\" ip daddr 203.0.113.0/24 counter drop comment \"connected-203.0.113.0/24\"
    iifname \"cp-isolated\" ip daddr 198.51.100.7 counter drop comment \"egress-198.51.100.7\"
  }
  chain input {
    type filter hook input priority -150; policy accept;
    iifname \"cp-isolated\" ct state established,related ct direction reply counter accept comment \"input-reply\"
    iifname \"cp-isolated\" counter drop comment \"host\"
  }
}
table ip6 cashpilot {
  chain forward {
    type filter hook forward priority -150; policy accept;
    iifname \"cp-isolated\" counter drop comment \"ipv6-forward\"
  }
  chain input {
    type filter hook input priority -150; policy accept;
    iifname \"cp-isolated\" counter drop comment \"ipv6-host\"
  }
}
";

    const GOLDEN_REDUCED_NFT: &str = "\
table ip cashpilot
delete table ip cashpilot
table ip cashpilot {
  chain postrouting {
    type nat hook postrouting priority srcnat; policy accept;
    ip saddr 172.18.0.0/16 oifname != \"cp-isolated\" counter masquerade comment \"masquerade-172.18.0.0/16\"
  }
}
";

    const GOLDEN_IPTABLES: &str = "\
set -e
iptables-legacy -w -t nat -N CP-POST 2>/dev/null || true
iptables-legacy -w -t nat -F CP-POST
iptables-legacy -w -t nat -C POSTROUTING -s 172.18.0.0/16 -j CP-POST 2>/dev/null || iptables-legacy -w -t nat -I POSTROUTING 1 -s 172.18.0.0/16 -j CP-POST
iptables-legacy -w -t nat -A CP-POST ! -o cp-isolated -m comment --comment masquerade-172.18.0.0/16 -j MASQUERADE
iptables-legacy -w -t mangle -N CP-FWD 2>/dev/null || true
iptables-legacy -w -t mangle -F CP-FWD
iptables-legacy -w -t mangle -C FORWARD -i cp-isolated -j CP-FWD 2>/dev/null || iptables-legacy -w -t mangle -I FORWARD 1 -i cp-isolated -j CP-FWD
iptables-legacy -w -t mangle -N CP-IN 2>/dev/null || true
iptables-legacy -w -t mangle -F CP-IN
iptables-legacy -w -t mangle -C INPUT -i cp-isolated -j CP-IN 2>/dev/null || iptables-legacy -w -t mangle -I INPUT 1 -i cp-isolated -j CP-IN
iptables-legacy -w -t mangle -A CP-FWD -m conntrack --ctstate ESTABLISHED,RELATED --ctdir REPLY -m comment --comment forward-reply -j RETURN
iptables-legacy -w -t mangle -A CP-FWD -d 10.0.0.0/8 -m comment --comment rfc1918-10 -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 172.16.0.0/12 -m comment --comment rfc1918-172 -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 192.168.0.0/16 -m comment --comment rfc1918-192 -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 100.64.0.0/10 -m comment --comment cgnat -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 169.254.0.0/16 -m comment --comment link-local -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 203.0.113.0/24 -m comment --comment connected-203.0.113.0/24 -j DROP
iptables-legacy -w -t mangle -A CP-FWD -d 198.51.100.7/32 -m comment --comment egress-198.51.100.7 -j DROP
iptables-legacy -w -t mangle -A CP-IN -m conntrack --ctstate ESTABLISHED,RELATED --ctdir REPLY -m comment --comment input-reply -j RETURN
iptables-legacy -w -t mangle -A CP-IN -m comment --comment host -j DROP
ip6tables-legacy -w -t mangle -N CP6-FWD 2>/dev/null || true
ip6tables-legacy -w -t mangle -F CP6-FWD
ip6tables-legacy -w -t mangle -C FORWARD -i cp-isolated -j CP6-FWD 2>/dev/null || ip6tables-legacy -w -t mangle -I FORWARD 1 -i cp-isolated -j CP6-FWD
ip6tables-legacy -w -t mangle -N CP6-IN 2>/dev/null || true
ip6tables-legacy -w -t mangle -F CP6-IN
ip6tables-legacy -w -t mangle -C INPUT -i cp-isolated -j CP6-IN 2>/dev/null || ip6tables-legacy -w -t mangle -I INPUT 1 -i cp-isolated -j CP6-IN
ip6tables-legacy -w -t mangle -A CP6-FWD -m comment --comment ipv6-forward -j DROP
ip6tables-legacy -w -t mangle -A CP6-IN -m comment --comment ipv6-host -j DROP
";

    #[test]
    fn nft_golden_matches_byte_for_byte() {
        let got = render_nft(
            "cp-isolated",
            "172.18.0.0/16",
            &["203.0.113.0/24".to_owned()],
            true,
            &["198.51.100.7".to_owned()],
            true,
            &[],
        )
        .unwrap();
        assert_eq!(got, GOLDEN_NFT);
    }

    #[test]
    fn nft_reduced_golden_matches_byte_for_byte() {
        let got = render_nft("cp-isolated", "172.18.0.0/16", &[], false, &[], false, &[]).unwrap();
        assert_eq!(got, GOLDEN_REDUCED_NFT);
        assert!(!got.contains("drop"));
    }

    type ChainRules = BTreeMap<(String, String, String), Vec<String>>;
    type JumpRules = BTreeSet<(String, String, String)>;

    /// Parse the resulting iptables/ip6tables chain rules (in order) and jumps from either
    /// 3.x imperative commands (`iptables-legacy -w -t <table> -A ...`) or atomic restore
    /// heredocs (`iptables-legacy-restore --noflush -w <<'EOF' ... COMMIT`).
    fn extract_iptables_rules(script: &str) -> (ChainRules, JumpRules) {
        let mut chains: ChainRules = BTreeMap::new();
        let mut jumps: JumpRules = BTreeSet::new();
        let mut restore_ctx: Option<(String, String)> = None; // (family, table)

        for raw in script.lines() {
            let line = raw.trim();
            if line.is_empty() || line == "set -e" {
                continue;
            }
            if let Some((ref family, ref mut table)) = restore_ctx {
                if line == "EOF" {
                    restore_ctx = None;
                    continue;
                }
                if let Some(t) = line.strip_prefix('*') {
                    *table = t.to_owned();
                } else if line == "COMMIT" {
                    table.clear();
                } else if let Some(rest) = line.strip_prefix("-F ") {
                    let chain = rest.trim().to_owned();
                    chains
                        .entry((family.clone(), table.clone(), chain))
                        .or_default()
                        .clear();
                } else if let Some(rest) = line.strip_prefix("-A ") {
                    let mut parts = rest.splitn(2, ' ');
                    let chain = parts.next().unwrap().to_owned();
                    let rule = parts.next().unwrap_or("").to_owned();
                    chains
                        .entry((family.clone(), table.clone(), chain))
                        .or_default()
                        .push(rule);
                }
                continue;
            }
            if line.starts_with("iptables-legacy-restore ") && line.contains("<<'EOF'") {
                restore_ctx = Some(("ip".to_owned(), String::new()));
                continue;
            }
            if line.starts_with("ip6tables-legacy-restore ") && line.contains("<<'EOF'") {
                restore_ctx = Some(("ip6".to_owned(), String::new()));
                continue;
            }
            let (family, rest) = if let Some(r) = line.strip_prefix("iptables-legacy -w -t ") {
                ("ip", r)
            } else if let Some(r) = line.strip_prefix("ip6tables-legacy -w -t ") {
                ("ip6", r)
            } else {
                continue;
            };
            let mut parts = rest.splitn(2, ' ');
            let table = parts.next().unwrap().to_owned();
            let body = parts.next().unwrap_or("");
            if let Some(after_f) = body.strip_prefix("-F ") {
                let chain = after_f.trim().to_owned();
                chains
                    .entry((family.to_owned(), table, chain))
                    .or_default()
                    .clear();
            } else if let Some(after_a) = body.strip_prefix("-A ") {
                let mut ap = after_a.splitn(2, ' ');
                let chain = ap.next().unwrap().to_owned();
                let rule = ap.next().unwrap_or("").to_owned();
                chains
                    .entry((family.to_owned(), table, chain))
                    .or_default()
                    .push(rule);
            } else if let Some(after_c) = body.strip_prefix("-C ") {
                let jump = after_c
                    .split(" 2>/dev/null")
                    .next()
                    .unwrap_or(after_c)
                    .trim()
                    .to_owned();
                jumps.insert((family.to_owned(), table, jump));
            }
        }
        (chains, jumps)
    }

    #[test]
    fn iptables_rules_match_3x_and_swap_atomically() {
        let got = render_iptables(
            "cp-isolated",
            "172.18.0.0/16",
            &["203.0.113.0/24".to_owned()],
            true,
            &["198.51.100.7".to_owned()],
            true,
            &[],
        )
        .unwrap();

        // Resulting rules per (family, table, chain) in exact order and all jumps must match 3.x.
        let (got_chains, got_jumps) = extract_iptables_rules(&got);
        let (want_chains, want_jumps) = extract_iptables_rules(GOLDEN_IPTABLES);
        assert_eq!(
            got_chains, want_chains,
            "resulting rules must match 3.x in exact order"
        );
        assert_eq!(got_jumps, want_jumps, "resulting jumps must match 3.x");

        // Must never flush an active chain outside an atomic restore transaction.
        assert!(
            !got.lines()
                .any(|l| l.starts_with("iptables-legacy ") && l.contains(" -F ")),
            "standalone IPv4 flush opens a gap:\n{got}"
        );
        assert!(
            !got.lines()
                .any(|l| l.starts_with("ip6tables-legacy ") && l.contains(" -F ")),
            "standalone IPv6 flush opens a gap:\n{got}"
        );

        // Must use iptables-legacy-restore --noflush and ip6tables-legacy-restore --noflush,
        // one COMMIT per table, with IPv4 mangle -> IPv4 nat -> IPv6 mangle ordering,
        // and each chain populated before its jump is installed.
        let pos_v4_mangle = got
            .find("iptables-legacy-restore --noflush")
            .expect("must use iptables-legacy-restore --noflush");
        let pos_v4_fwd_jump = got
            .find("iptables-legacy -w -t mangle -C FORWARD")
            .expect("must install IPv4 FORWARD jump");
        let pos_v6_mangle = got
            .find("ip6tables-legacy-restore --noflush")
            .expect("must use ip6tables-legacy-restore --noflush");
        let pos_v6_fwd_jump = got
            .find("ip6tables-legacy -w -t mangle -C FORWARD")
            .expect("must install IPv6 FORWARD jump");
        let pos_v4_nat = got.find("*nat").expect("must restore nat table");
        let pos_v4_post_jump = got
            .find("iptables-legacy -w -t nat -C POSTROUTING")
            .expect("must install IPv4 POSTROUTING jump");
        assert!(
            pos_v4_mangle < pos_v4_fwd_jump,
            "IPv4 mangle chains must populate before jump"
        );
        assert!(
            pos_v4_fwd_jump < pos_v4_nat,
            "IPv4 filters must precede nat masquerade"
        );
        assert!(
            pos_v6_mangle < pos_v6_fwd_jump,
            "IPv6 mangle chains must populate before jump"
        );
        assert!(
            pos_v4_post_jump < pos_v6_mangle,
            "a failing IPv6 part must not cost the nat rule"
        );
        assert!(
            pos_v4_nat < pos_v4_post_jump,
            "nat chain must populate before POSTROUTING jump"
        );
        assert_eq!(
            got.matches("\nCOMMIT\n").count(),
            3,
            "one COMMIT per table (v4 mangle, v4 nat, v6 mangle)"
        );
    }

    #[test]
    fn reduced_with_ipv6_deletes_ip6_table() {
        let got = render_nft("cp-isolated", "172.18.0.0/16", &[], false, &[], true, &[]).unwrap();
        assert!(got.contains("delete table ip6 cashpilot"));
        assert!(!got.contains("table ip6 cashpilot {"));
    }

    #[test]
    fn invalid_subnet_is_refused() {
        assert!(
            render_nft(
                "cp-isolated",
                "172.18.0.0/16\"; flush ruleset; \"",
                &[],
                true,
                &[],
                false,
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn rule_names_match_rendered_comments_for_all_modes() {
        let extras = vec!["203.0.113.0/24".to_owned(), "198.51.100.0/24".to_owned()];
        let allow = vec![
            Allow {
                src: "172.18.0.5".into(),
                dst: "81.61.1.9".into(),
                proto: "udp".into(),
                port: None,
            },
            Allow {
                src: "172.18.0.6".into(),
                dst: "88.1.2.3".into(),
                proto: "tcp".into(),
                port: Some(1080),
            },
        ];
        for filtered in [true, false] {
            for (egress, ipv6) in [
                (vec![], false),
                (vec!["81.61.1.9".to_owned(), "88.1.2.3".to_owned()], true),
            ] {
                let nft = render_nft(
                    "cp-isolated",
                    "172.18.0.0/16",
                    &extras,
                    filtered,
                    &egress,
                    ipv6,
                    &allow,
                )
                .unwrap();
                let nft_names: Vec<String> = nft
                    .lines()
                    .filter_map(|ln| {
                        ln.rsplit_once("comment \"")
                            .map(|(_, r)| r.trim_end_matches('"').to_owned())
                    })
                    .collect();
                let nft_set: BTreeSet<String> = nft_names.iter().cloned().collect();
                assert_eq!(nft_names.len(), nft_set.len());
                let expected =
                    rule_names("172.18.0.0/16", &extras, filtered, &egress, ipv6, &allow).unwrap();
                assert_eq!(nft_set, expected);

                let ipt = render_iptables(
                    "cp-isolated",
                    "172.18.0.0/16",
                    &extras,
                    filtered,
                    &egress,
                    ipv6,
                    &allow,
                )
                .unwrap();
                let ipt_set: BTreeSet<String> = ipt
                    .lines()
                    .filter_map(|ln| {
                        ln.split_once("--comment ")
                            .and_then(|(_, r)| r.split_whitespace().next())
                            .map(ToOwned::to_owned)
                    })
                    .collect();
                assert_eq!(ipt_set, expected);
            }
        }
    }

    #[test]
    fn connected_subnets_extracts_public_lan() {
        assert_eq!(connected_subnets(ROUTE_SAMPLE), vec!["203.0.113.0/24"]);
        let home_only = format!(
            "{}\n{}\n",
            ROUTE_SAMPLE.lines().next().unwrap(),
            ROUTE_SAMPLE.lines().nth(2).unwrap()
        );
        assert!(connected_subnets(&home_only).is_empty());
    }

    #[test]
    fn counters_parse_nft_and_iptables() {
        let nft = r#"table ip cashpilot {
	chain postrouting {
		type nat hook postrouting priority srcnat; policy accept;
		ip saddr 172.18.0.0/16 oifname != "cp-isolated" counter packets 12 bytes 720 masquerade comment "masquerade"
	}
	chain forward {
		type filter hook forward priority -150; policy accept;
		iifname "cp-isolated" ip daddr 192.168.0.0/16 counter packets 3 bytes 180 drop comment "rfc1918-192"
		iifname "cp-isolated" ip daddr 10.0.0.0/8 counter packets 0 bytes 0 drop comment "rfc1918-10"
	}
}"#;
        let got = parse_nft_counters(nft);
        assert_eq!(got.get("masquerade"), Some(&12));
        assert_eq!(got.get("rfc1918-192"), Some(&3));
        assert_eq!(got.get("rfc1918-10"), Some(&0));

        let ipt = "\
Chain CP-FWD (1 references)
    pkts      bytes target     prot opt in     out     source               destination
       0        0 RETURN     0    --  *      *       0.0.0.0/0            0.0.0.0/0            ctstate RELATED,ESTABLISHED ctdir REPLY /* forward-reply */
       4      240 DROP       0    --  *      *       0.0.0.0/0            10.0.0.0/8           /* rfc1918-10 */
";
        let got_ipt = parse_iptables_counters(ipt);
        assert_eq!(got_ipt.get("forward-reply"), Some(&0));
        assert_eq!(got_ipt.get("rfc1918-10"), Some(&4));
    }

    #[test]
    fn egress_target_matches_python_is_global() {
        assert_eq!(
            egress_target(Some("81.61.1.9")).as_deref(),
            Some("81.61.1.9")
        );
        assert_eq!(egress_target(Some(" 8.8.8.8 ")).as_deref(), Some("8.8.8.8"));
        for bad in [
            "",
            "192.168.1.1",
            "10.0.0.1",
            "100.64.1.1",
            "169.254.169.254",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "2001:db8::1",
            "x; flush ruleset",
        ] {
            assert_eq!(egress_target(Some(bad)), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn tunnels_parse_and_expand() {
        let parsed = parse_tunnels(
            Some("172.18.0.5:udp,172.18.0.6:tcp:88.1.2.3:1080,172.18.0.7:udp:88.1.2.3:51820,10.0.0.1:udp,bad"),
            "172.18.0.0/16",
        )
        .unwrap();
        assert_eq!(parsed.len(), 3);
        let allows = tunnel_allows(&parsed, &["81.61.1.9".into(), "88.1.2.3".into()]);
        assert_eq!(allows.len(), 4);
        assert!(
            allows
                .iter()
                .any(|a| tunnel_rule(a) == "tunnel-172.18.0.5-81.61.1.9-udp")
        );
        assert!(
            allows
                .iter()
                .any(|a| tunnel_rule(a) == "tunnel-172.18.0.5-88.1.2.3-udp")
        );
        assert!(
            allows
                .iter()
                .any(|a| tunnel_rule(a) == "tunnel-172.18.0.6-88.1.2.3-tcp1080")
        );
        assert!(
            allows
                .iter()
                .any(|a| tunnel_rule(a) == "tunnel-172.18.0.7-88.1.2.3-udp51820")
        );
    }

    #[test]
    fn tunnel_entry_supports_wireguard() {
        let read = |kind: &'static str| {
            move |name: &str| match name {
                "kind" => kind.to_owned(),
                "proxy_ip" => "88.1.2.3".to_owned(),
                "proxy_port" => "51820".to_owned(),
                _ => String::new(),
            }
        };
        assert_eq!(
            tunnel_entry(Some("172.18.0.6"), read("wireguard")),
            "172.18.0.6:udp:88.1.2.3:51820"
        );
        assert_eq!(
            tunnel_entry(Some("172.18.0.6"), read("socks5")),
            "172.18.0.6:tcp:88.1.2.3:51820"
        );
        assert_eq!(
            tunnel_entry(Some("172.18.0.6"), read("tailscale")),
            "172.18.0.6:udp"
        );
    }

    #[test]
    fn resolve_worker_mode_covers_all_modes() {
        let on_bridge = FenceEarner {
            name: "cashpilot-hg".into(),
            slug: "honeygain".into(),
            running: true,
            network_mode: "bridge".into(),
            networks: [("bridge".into(), "b1".into())].into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_worker_mode(Some("mine"), "on", false, false, false, false, &[]),
            MODE_OPERATOR
        );
        assert_eq!(
            resolve_worker_mode(None, "off", false, true, false, true, &[]),
            MODE_OFF
        );
        assert_eq!(
            resolve_worker_mode(None, "auto", true, false, false, false, &[]),
            MODE_UNSUPPORTED
        );
        assert_eq!(
            resolve_worker_mode(None, "auto", false, false, false, false, &[]),
            MODE_ON
        );
        assert_eq!(
            resolve_worker_mode(
                None,
                "auto",
                false,
                false,
                false,
                false,
                std::slice::from_ref(&on_bridge)
            ),
            MODE_LEGACY
        );
        assert_eq!(
            resolve_worker_mode(
                None,
                "auto",
                false,
                true,
                false,
                false,
                std::slice::from_ref(&on_bridge)
            ),
            MODE_ON
        );
        assert_eq!(
            resolve_worker_mode(None, "auto", false, false, false, true, &[on_bridge]),
            MODE_ON
        );
    }
}
