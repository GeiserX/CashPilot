//! Live LAN isolation check (`app/isolation_check.py`).
//!
//! Starts two short-lived probe containers from the worker's own image
//! (`cashpilot-worker isolation-probe discover` on host networking and
//! `cashpilot-worker isolation-probe test` inside an earner's namespace or
//! isolated bridge), compares reachability and fence packet counters, and
//! removes both probes on every path.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::Duration;

use cashpilot_lan_fence::{
    BLOCKED, FenceResult, HOST_RULE, IPV6_HOST_RULE, MODE_LEGACY, MODE_OFF, MODE_ON,
    MODE_UNSUPPORTED, NO_NEW_PRIVILEGES, PROBE_LABEL, egress_rule,
};
use cashpilot_worker_runtime::{DockerClient, DockerError, MANAGED_LABEL};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::guards::{LABEL_SERVICE, id_of, is_proxied, name_of, network_mode, status_of};
use crate::i18n::t;
use crate::lan_fence;
use crate::state::WorkerState;

pub const DOCS: &str = "https://geiserx.github.io/CashPilot/";
pub const FIX_PAGE: &str =
    "https://geiserx.github.io/CashPilot/isolation-check/#2-fix-it-by-platform";
pub const OVERLAY_PAGE: &str = "https://geiserx.github.io/CashPilot/isolation-check/#with-tailscale-or-another-overlay-network-on-the-host";
pub const NODE_FIREWALL_PAGE: &str =
    "https://geiserx.github.io/CashPilot/isolation-check/#mysterium";
pub const BRIDGE_PAGE: &str = "https://geiserx.github.io/CashPilot/home-network-security/#put-the-containers-on-their-own-bridge";
pub const RULES_PAGE: &str = "https://geiserx.github.io/CashPilot/home-network-security/#the-rules";
pub const DNS_PAGE: &str = "https://geiserx.github.io/CashPilot/home-network-security/#name-lookups-need-a-resolver-the-rules-allow";
pub const ISOLATION_PAGE: &str =
    "https://geiserx.github.io/CashPilot/isolation/#lan-isolation-by-default";

pub const TAILSCALE_DNS: &str = "100.100.100.100";
pub const HOST_PROBE: &str = "cashpilot-isolation-probe-host";
pub const EARNER_PROBE: &str = "cashpilot-isolation-probe-earner";
pub const DOCKER_TIMEOUT: Duration = Duration::from_secs(10);
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
pub const SENTINEL_PORT: u16 = 9;
const WELL_KNOWN: &[u16] = &[22, 80, 443];

const GROUPS: &[(&str, &str, &str)] = &[
    ("lan", "isolation_check.group.lan", FIX_PAGE),
    ("host", "isolation_check.group.host", FIX_PAGE),
    ("overlay", "isolation_check.group.overlay", OVERLAY_PAGE),
    ("metadata", "isolation_check.group.metadata", FIX_PAGE),
];

const IPT_NAMES: &str = "/proc/net/ip_tables_names";

static CHAIN_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,28}$").expect("valid chain regex"));

fn chain_read_cmd(chain: &str) -> String {
    format!(
        "T=\"\"; command -v timeout >/dev/null 2>&1 && T=\"timeout 5\"; \
         $T iptables-nft -t nat -S {chain} 2>/dev/null; \
         if grep -qx nat {IPT_NAMES} 2>/dev/null; then \
         $T iptables-legacy -t nat -S {chain} 2>/dev/null; $T iptables -t nat -S {chain} 2>/dev/null; \
         else case \"$($T iptables -V 2>/dev/null)\" in *nf_tables*) $T iptables -t nat -S {chain} 2>/dev/null;; esac; fi"
    )
}

pub fn format_address(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn rank(port: u16) -> (usize, u16) {
    match WELL_KNOWN.iter().position(|&p| p == port) {
        Some(idx) => (idx, 0),
        None => (WELL_KNOWN.len(), port),
    }
}

fn container_networks(c: &Value) -> BTreeSet<String> {
    c.pointer("/NetworkSettings/Networks")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn is_bridge(c: &Value) -> bool {
    let mode = network_mode(c);
    let m = if mode.is_empty() { "bridge" } else { mode };
    m != "host" && m != "none" && !m.starts_with("container:")
}

/// Managed containers holding `NET_ADMIN` or `SYS_ADMIN` in the host's network namespace.
pub fn host_netns_findings(containers: &[Value], mode: Option<&str>) -> Vec<Value> {
    let mut held = Vec::new();
    for c in containers {
        let host = c.get("HostConfig").unwrap_or(&Value::Null);
        let mut caps = BTreeSet::new();
        if let Some(arr) = host.get("CapAdd").and_then(Value::as_array) {
            for cap in arr {
                if let Some(s) = cap.as_str() {
                    let up = s.to_ascii_uppercase();
                    let norm = up.strip_prefix("CAP_").unwrap_or(&up);
                    if norm == "NET_ADMIN" || norm == "SYS_ADMIN" {
                        caps.insert(norm.to_owned());
                    }
                }
            }
        }
        if host
            .get("Privileged")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            caps.insert("NET_ADMIN".to_owned());
            caps.insert("SYS_ADMIN".to_owned());
        }
        if network_mode(c) == "host" && !caps.is_empty() {
            let cap_list: Vec<&str> = caps.iter().map(String::as_str).collect();
            held.push(format!("{} ({})", name_of(c), cap_list.join(", ")));
        }
    }
    if held.is_empty() {
        return Vec::new();
    }
    held.sort();
    let detail = format!(
        "{} {}",
        t(
            "isolation_check.these_containers_hold_firewall_capabilities",
            json!({"held": held.join(", ")}),
        ),
        lan_fence::move_advice(mode, "them", "them"),
    );
    vec![json!({
        "kind": "net_admin_in_host_netns",
        "exposure": true,
        "detail": detail,
        "docs": ISOLATION_PAGE,
    })]
}

/// Bridge earners that no rule on the isolated bridge can cover.
pub fn placement_findings(earners: &[Value], network: &str, mode: Option<&str>) -> Vec<Value> {
    let bridge: Vec<&Value> = earners.iter().filter(|c| is_bridge(c)).collect();
    if bridge.is_empty() {
        return Vec::new();
    }
    if network.is_empty() {
        let mut names: Vec<String> = bridge.iter().map(|c| name_of(c)).collect();
        names.sort();
        let joined = names.join(", ");
        let (detail, docs) = match mode {
            Some(MODE_LEGACY) => (
                t(
                    "isolation_check.no_network.legacy",
                    json!({"names": joined}),
                ),
                ISOLATION_PAGE,
            ),
            Some(MODE_UNSUPPORTED) => (
                t(
                    "isolation_check.no_network.podman",
                    json!({"names": joined}),
                ),
                ISOLATION_PAGE,
            ),
            Some(MODE_OFF) => (
                t("isolation_check.no_network.off", json!({"names": joined})),
                ISOLATION_PAGE,
            ),
            _ => (
                t("isolation_check.no_network.unset", json!({"names": joined})),
                BRIDGE_PAGE,
            ),
        };
        return vec![json!({
            "kind": "no_isolated_network",
            "exposure": true,
            "detail": detail,
            "docs": docs,
        })];
    }

    let mut found = Vec::new();
    let mut outside: Vec<String> = bridge
        .iter()
        .filter(|c| !container_networks(c).contains(network))
        .map(|c| name_of(c))
        .collect();
    outside.sort();
    if !outside.is_empty() {
        found.push(json!({
            "kind": "not_on_isolated_network",
            "exposure": true,
            "detail": t(
                "isolation_check.these_earners_not_rules_bridge",
                json!({"network": network, "outside": outside.join(", ")}),
            ),
            "docs": BRIDGE_PAGE,
        }));
    }

    let mut also = Vec::new();
    for c in &bridge {
        let nets = container_networks(c);
        if nets.contains(network) {
            let others: Vec<String> = nets.into_iter().filter(|n| n != network).collect();
            if !others.is_empty() {
                also.push(format!("{} ({})", name_of(c), others.join(", ")));
            }
        }
    }
    also.sort();
    if !also.is_empty() {
        found.push(json!({
            "kind": "also_on_other_network",
            "exposure": true,
            "detail": t(
                "isolation_check.these_earners_also_another_network",
                json!({"network": network, "also": also.join(", ")}),
            ),
            "docs": BRIDGE_PAGE,
        }));
    }
    found
}

/// Earners on the isolated bridge whose first resolver the fence blocks.
pub fn dns_findings(
    earners: &[Value],
    network: &str,
    resolvers: &[String],
    blocked: &BTreeSet<String>,
) -> Vec<Value> {
    let host_first = resolvers.iter().find(|r| !r.starts_with("127."));
    let mut slow = Vec::new();
    for c in earners {
        if network.is_empty() || !container_networks(c).contains(network) {
            continue;
        }
        let own_first = c
            .pointer("/HostConfig/Dns")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str);
        let first = own_first.or(host_first.map(String::as_str));
        if let Some(r) = first
            && blocked.contains(r)
        {
            slow.push((name_of(c), r.to_owned()));
        }
    }
    if slow.is_empty() {
        return Vec::new();
    }
    slow.sort();
    let listed = slow
        .into_iter()
        .map(|(n, r)| format!("{n} ({r})"))
        .collect::<Vec<_>>()
        .join(", ");
    vec![json!({
        "kind": "dns_blocked_resolver",
        "exposure": false,
        "detail": t("isolation_check.these_earners_ask_resolver_fence", json!({"listed": listed})),
        "docs": DNS_PAGE,
    })]
}

async fn ipv6_findings(client: &DockerClient, earners: &[Value], network: &str) -> Vec<Value> {
    let mut names: Vec<String> = earners
        .iter()
        .filter(|c| {
            c.pointer("/NetworkSettings/Networks")
                .and_then(Value::as_object)
                .is_some_and(|m| {
                    m.values().any(|n| {
                        n.get("GlobalIPv6Address")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    })
                })
        })
        .map(name_of)
        .collect();
    names.sort();
    let enabled = if !network.is_empty() {
        client
            .inspect_network(network)
            .await
            .ok()
            .and_then(|n| n.get("EnableIPv6").and_then(Value::as_bool))
            .unwrap_or(false)
    } else {
        false
    };
    if names.is_empty() && !enabled {
        return Vec::new();
    }
    let detail = if !enabled {
        t(
            "isolation_check.ipv6.earners",
            json!({"names": names.join(", ")}),
        )
    } else if !names.is_empty() {
        t(
            "isolation_check.ipv6.network_earners",
            json!({"network": network, "names": names.join(", ")}),
        )
    } else {
        t("isolation_check.ipv6.network", json!({"network": network}))
    };
    vec![json!({
        "kind": "ipv6_not_tested",
        "exposure": false,
        "detail": detail,
        "docs": RULES_PAGE,
    })]
}

struct NodeFirewallSpec {
    service: String,
    chain: String,
    blackhole: String,
    required: Vec<String>,
}

fn node_firewalls(state: &WorkerState) -> BTreeMap<String, NodeFirewallSpec> {
    let mut found = BTreeMap::new();
    for svc in state.catalog.services() {
        let data = svc.data();
        let Some(docker_spec) = data.get("docker") else {
            continue;
        };
        let Some(spec) = docker_spec.get("node_firewall").and_then(Value::as_object) else {
            continue;
        };
        let flag = spec.get("flag").and_then(Value::as_str).unwrap_or("");
        let chain = spec.get("chain").and_then(Value::as_str).unwrap_or("");
        let blackhole = spec.get("blackhole").and_then(Value::as_str).unwrap_or("");
        if flag.is_empty() || !CHAIN_NAME_RE.is_match(chain) || blackhole.parse::<IpAddr>().is_err()
        {
            continue;
        }
        let cmd = docker_spec
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        for word in cmd.split_whitespace() {
            if let Some(rest) = word.strip_prefix(flag) {
                let required: Vec<String> = rest
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                found.insert(
                    svc.slug().to_owned(),
                    NodeFirewallSpec {
                        service: data
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(svc.slug())
                            .to_owned(),
                        chain: chain.to_owned(),
                        blackhole: blackhole.to_owned(),
                        required,
                    },
                );
            }
        }
    }
    found
}

async fn read_node_firewall(state: &WorkerState, client: &DockerClient) -> Option<Value> {
    let mut picked: Option<(Value, NodeFirewallSpec)> = None;
    for (slug, spec) in node_firewalls(state) {
        let filters = json!({"label": [format!("{LABEL_SERVICE}={slug}")]});
        if let Ok(running) = client
            .list_containers_with_filters(false, Some(&filters))
            .await
            && let Some(first) = running.into_iter().next()
        {
            picked = Some((first, spec));
            break;
        }
    }
    let (node, spec) = picked?;
    let cname = name_of(&node);
    let cid = id_of(&node);
    let cmd = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        chain_read_cmd(&spec.chain),
    ];
    let output = match client.exec_run(cid, &cmd).await {
        Ok((_code, out)) => out,
        Err(exc) => {
            return Some(json!({
                "service": spec.service,
                "chain": spec.chain,
                "container": cname,
                "readable": false,
                "detail": format!("Could not read the {} chain: {exc}", spec.chain),
            }));
        }
    };
    let lines: BTreeSet<String> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if lines.is_empty() {
        return Some(json!({
            "service": spec.service,
            "chain": spec.chain,
            "container": cname,
            "readable": false,
            "blackholed": [],
            "missing": [],
            "detail": format!(
                "The node's {} chain is empty or missing. The node builds it when a session starts, so run the check again after it has carried a session.",
                spec.chain
            ),
        }));
    }
    let mut blackholed_set = BTreeSet::new();
    let prefix = format!("{}:", spec.blackhole);
    for ln in &lines {
        let parts: Vec<&str> = ln.split_whitespace().collect();
        if let Some(idx) = parts.iter().position(|&p| p == "-d")
            && let Some(&dest) = parts.get(idx + 1)
            && parts
                .iter()
                .any(|&p| p == spec.blackhole || p.starts_with(&prefix))
        {
            blackholed_set.insert(dest.to_owned());
        }
    }
    let blackholed: Vec<String> = blackholed_set.into_iter().collect();
    let missing: Vec<String> = spec
        .required
        .into_iter()
        .filter(|net| !blackholed.contains(net))
        .collect();
    Some(json!({
        "service": spec.service,
        "chain": spec.chain,
        "container": cname,
        "readable": true,
        "blackholed": blackholed,
        "missing": missing,
    }))
}

/// Keep the best open port per `(host, via)` plus port 53 (`app/isolation_check.py:_keep`).
pub fn keep_candidates(candidates: &[Value]) -> Vec<Value> {
    let mut best: BTreeMap<(String, Option<String>), usize> = BTreeMap::new();
    for (idx, entry) in candidates.iter().enumerate() {
        let ok = entry.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        if ok && port != 53 {
            let host = entry
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let via = entry
                .get("via")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let key = (host, via);
            let replace = match best.get(&key) {
                None => true,
                Some(&prev_idx) => {
                    let prev_port = candidates[prev_idx]
                        .get("port")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u16;
                    rank(port) < rank(prev_port)
                }
            };
            if replace {
                best.insert(key, idx);
            }
        }
    }
    let chosen: BTreeSet<usize> = best.values().copied().collect();
    let mut out = Vec::new();
    for (idx, entry) in candidates.iter().enumerate() {
        let ok = entry.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        if ok && (port == 53 || chosen.contains(&idx)) {
            let mut obj = Map::new();
            for k in ["group", "host", "port", "label"] {
                if let Some(v) = entry.get(k) {
                    obj.insert(k.to_owned(), v.clone());
                }
            }
            out.push(Value::Object(obj));
        }
    }
    out
}

async fn published_ports(client: &DockerClient) -> Vec<(String, u16)> {
    let mut found = BTreeSet::new();
    if let Ok(containers) = client.list_containers(false).await {
        for c in containers {
            if let Some(ports) = c.get("Ports").and_then(Value::as_array) {
                for p in ports {
                    let addr = p.get("IP").and_then(Value::as_str).unwrap_or("");
                    if p.get("Type").and_then(Value::as_str) == Some("tcp")
                        && let Some(pub_port) = p.get("PublicPort").and_then(Value::as_u64)
                        && !addr.contains(':')
                    {
                        found.insert((addr.to_owned(), pub_port as u16));
                    }
                }
            }
        }
    }
    found.into_iter().collect()
}

fn pick_earner<'a>(earners: &'a [Value], network: &str) -> Option<&'a Value> {
    let bridge: Vec<&Value> = earners
        .iter()
        .filter(|c| is_bridge(c) && !is_proxied(c))
        .collect();
    if !network.is_empty()
        && let Some(on_net) = bridge
            .iter()
            .copied()
            .find(|c| container_networks(c).contains(network))
    {
        return Some(on_net);
    }
    bridge.into_iter().next()
}

async fn gateways(client: &DockerClient, earner: Option<&Value>, network: &str) -> Vec<String> {
    if let Some(e) = earner {
        let mut gws = BTreeSet::new();
        if let Some(nets) = e
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
        {
            for n in nets.values() {
                if let Some(gw) = n.get("Gateway").and_then(Value::as_str)
                    && !gw.is_empty()
                {
                    gws.insert(gw.to_owned());
                }
            }
        }
        return gws.into_iter().collect();
    }
    if !network.is_empty()
        && let Ok(net) = client.inspect_network(network).await
    {
        let mut gws = BTreeSet::new();
        if let Some(confs) = net.pointer("/IPAM/Config").and_then(Value::as_array) {
            for c in confs {
                if let Some(gw) = c.get("Gateway").and_then(Value::as_str)
                    && !gw.is_empty()
                {
                    gws.insert(gw.to_owned());
                }
            }
        }
        return gws.into_iter().collect();
    }
    Vec::new()
}

pub fn dashboard_targets(ui_url: &str) -> Vec<Value> {
    let trimmed = ui_url.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Vec::new();
    };
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    let port = parsed
        .port()
        .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return Vec::new();
    };
    let mut ips = BTreeSet::new();
    for sa in addrs {
        if let IpAddr::V4(v4) = sa.ip()
            && !v4.is_loopback()
            && !v4.is_unspecified()
        {
            ips.insert(v4);
        }
    }
    ips.into_iter()
        .map(|ip| {
            let o = ip.octets();
            let group = if o[0] == 100 && (o[1] & 0xC0) == 64 {
                "overlay"
            } else {
                "lan"
            };
            json!({
                "group": group,
                "host": ip.to_string(),
                "port": port,
                "label": "CashPilotClub dashboard",
                "via": "dashboard",
            })
        })
        .collect()
}

/// Sentinel targets for proving the LAN fence counters (`app/isolation_check.py:fence_targets`).
pub fn fence_targets(gateway: Option<&str>, fence: Option<&FenceResult>) -> Vec<Value> {
    let mut found = Vec::new();
    for &(name, cidr, addr) in BLOCKED {
        found.push(json!({
            "group": "fence",
            "host": addr,
            "port": if addr == "169.254.169.254" { 80 } else { SENTINEL_PORT },
            "label": name,
            "range": cidr,
        }));
    }
    if let Some(gw) = gateway
        && !gw.is_empty()
    {
        found.push(json!({
            "group": "fence",
            "host": gw,
            "port": SENTINEL_PORT,
            "label": HOST_RULE,
            "range": "this host",
        }));
    }
    if let Some(f) = fence {
        for ip in &f.exits {
            let range = if f.egress.as_deref() == Some(ip.as_str()) {
                "this home's public IP"
            } else {
                "another public IP of yours"
            };
            found.push(json!({
                "group": "fence",
                "host": ip,
                "port": SENTINEL_PORT,
                "label": egress_rule(ip),
                "range": range,
                "refused": true,
            }));
        }
        if let Some(ref ll) = f.bridge_ipv6
            && f.counters.contains_key(IPV6_HOST_RULE)
        {
            found.push(json!({
                "group": "fence",
                "host": format!("{ll}%eth0"),
                "port": SENTINEL_PORT,
                "label": IPV6_HOST_RULE,
                "range": "this host over IPv6",
                "refused": true,
                "optional": true,
            }));
        }
    }
    found
}

fn is_untested(entry: &Value) -> bool {
    entry.get("untested").and_then(Value::as_bool) == Some(true)
}

/// Judge fence counter deltas before and after the earner probe (`app/isolation_check.py:judge_fence`).
///
/// A connect the earner could not send at all (an earner with no IPv6, for the IPv6
/// target) proves nothing, whatever the counter did: a rise was someone else's packet.
/// It goes in `not_tested`, not in `ranges`, because a dashboard older than
/// `not_tested` shows every range that is not proven as "not caught".
pub fn judge_fence(
    targets: &[Value],
    before: Option<&FenceResult>,
    after: Option<&FenceResult>,
) -> (Value, Vec<Value>) {
    let empty = BTreeMap::new();
    let b = before.map(|f| &f.counters).unwrap_or(&empty);
    let a = after.map(|f| &f.counters).unwrap_or(&empty);

    let mut ranges = Vec::new();
    let mut not_tested = Vec::new();
    let mut missed = Vec::new();
    let mut not_sent = Vec::new();
    for entry in targets {
        let name = entry.get("label").and_then(Value::as_str).unwrap_or("");
        let range = entry.get("range").and_then(Value::as_str).unwrap_or("");
        let host = entry.get("host").and_then(Value::as_str).unwrap_or("");
        let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        let reachable = entry
            .get("reachable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let optional = entry
            .get("optional")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let proven = match (a.get(name), b.get(name)) {
            (Some(&av), Some(&bv)) => av > bv && !reachable,
            _ => false,
        };
        let address = format_address(host, port);
        if is_untested(entry) {
            if !optional {
                not_sent.push(t(
                    "isolation_check.missed",
                    json!({"range": range, "address": address}),
                ));
            }
            not_tested.push(json!({
                "rule": name,
                "range": range,
                "address": address,
                "optional": optional,
            }));
            continue;
        }
        if !proven && (reachable || !optional) {
            missed.push((range.to_owned(), address.clone(), reachable));
        }
        ranges.push(json!({
            "rule": name,
            "range": range,
            "address": address,
            "reachable": reachable,
            "proven": proven,
            "optional": optional,
        }));
    }

    let backend = after
        .or(before)
        .map(|f| f.backend.as_str())
        .filter(|s| !s.is_empty());
    let matches_expected = after.is_some_and(|f| f.matches);
    let present = after.is_some_and(|f| f.present);

    let fence = json!({
        "backend": backend,
        "matches_expected": matches_expected,
        "ranges": ranges,
        "not_tested": not_tested,
    });

    let mut findings = Vec::new();
    if !present {
        findings.push(json!({
            "kind": "fence_missing",
            "exposure": true,
            "detail": t("isolation_check.cashpilot_s_firewall_table_not", json!({})),
            "docs": ISOLATION_PAGE,
        }));
    } else if !matches_expected {
        findings.push(json!({
            "kind": "fence_incomplete",
            "exposure": true,
            "detail": t("isolation_check.cashpilot_s_firewall_table_host", json!({})),
            "docs": ISOLATION_PAGE,
        }));
    }
    if present && !missed.is_empty() {
        let rendered: Vec<String> = missed
            .into_iter()
            .map(|(range, address, reachable)| {
                if reachable {
                    t(
                        "isolation_check.missed_connected",
                        json!({"range": range, "address": address}),
                    )
                } else {
                    t(
                        "isolation_check.missed",
                        json!({"range": range, "address": address}),
                    )
                }
            })
            .collect();
        findings.push(json!({
            "kind": "fence_not_hit",
            "exposure": true,
            "detail": t(
                "isolation_check.earner_s_test_connection_not",
                json!({"ranges": rendered.join(", ")}),
            ),
            "docs": ISOLATION_PAGE,
        }));
    }
    // A required target the earner could not send to is no bypass, and no proof
    // either, so it gets a finding of its own that names the true cause.
    if present && !not_sent.is_empty() {
        findings.push(json!({
            "kind": "fence_not_sent",
            "exposure": true,
            "detail": t(
                "isolation_check.fence_not_sent",
                json!({"ranges": not_sent.join(", ")}),
            ),
            "docs": ISOLATION_PAGE,
        }));
    }
    (fence, findings)
}

/// Annotate allowed DNS port 53 hits (`app/isolation_check.py:_dns_notes`).
pub fn apply_dns_notes(outcome: &mut [Value]) {
    let snapshot = outcome.to_vec();
    for entry in outcome.iter_mut() {
        let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0);
        let reachable = entry
            .get("reachable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if port != 53 || !reachable {
            continue;
        }
        let host = entry
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let group = entry
            .get("group")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let others: Vec<&Value> = snapshot
            .iter()
            .filter(|o| {
                o.get("host").and_then(Value::as_str) == Some(host.as_str())
                    && o.get("port").and_then(Value::as_u64) != Some(53)
                    && !is_untested(o)
            })
            .collect();
        if let Some(obj) = entry.as_object_mut() {
            if host == TAILSCALE_DNS {
                let page80 = others
                    .iter()
                    .find(|o| o.get("port").and_then(Value::as_u64) == Some(80));
                if page80
                    .is_some_and(|p| !p.get("reachable").and_then(Value::as_bool).unwrap_or(false))
                {
                    obj.insert("expected".into(), json!(true));
                    obj.insert(
                        "note".into(),
                        json!(
                            "Expected with the DNS rewrite or a DNS exception: port 80 on the same address is blocked, so the fence works and only DNS gets through."
                        ),
                    );
                } else {
                    obj.insert(
                        "note".into(),
                        json!(
                            "Can also mean the DNS rewrite is in place. Check the rewrite rule's packet counter as the docs show."
                        ),
                    );
                }
            } else if group == "lan" {
                if !others.is_empty()
                    && !others
                        .iter()
                        .any(|o| o.get("reachable").and_then(Value::as_bool).unwrap_or(false))
                {
                    let other_port = others[0].get("port").and_then(Value::as_u64).unwrap_or(0);
                    obj.insert("expected".into(), json!(true));
                    obj.insert(
                        "note".into(),
                        json!(format!(
                            "Expected with the DNS exception: port {other_port} on the same address is blocked, so only DNS gets through."
                        )),
                    );
                } else if others.is_empty() {
                    obj.insert("expected".into(), json!(true));
                    obj.insert(
                        "note".into(),
                        json!(
                            "Expected if you added the DNS exception. Nothing else on this address answered from the host, so this line cannot tell the exception from a missing fence."
                        ),
                    );
                }
            }
        }
    }
}

/// Remove a stale probe container only after confirming it carries `cashpilot.probe=isolation-check`.
async fn remove_stale_probe(
    client: &DockerClient,
    name: &str,
    leftovers: &mut Vec<String>,
) -> Result<(), String> {
    let info = match client.inspect_container(name).await {
        Ok(info) => info,
        Err(DockerError::NotFound(_)) => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    let is_probe = info
        .pointer("/Config/Labels")
        .and_then(Value::as_object)
        .and_then(|m| m.get(PROBE_LABEL))
        .and_then(Value::as_str)
        == Some("isolation-check");
    if !is_probe {
        return Err(format!(
            "refusing to remove existing container {name} without {PROBE_LABEL}=isolation-check"
        ));
    }
    let target = info
        .get("Id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    match client.remove_container_and_anonymous_volumes(target).await {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(err) => {
            leftovers.push(name.to_owned());
            Err(err.to_string())
        }
    }
}

async fn remove_probe_by_id(client: &DockerClient, id: &str) -> bool {
    match client.remove_container_and_anonymous_volumes(id).await {
        Ok(()) | Err(DockerError::NotFound(_)) => true,
        Err(_) => false,
    }
}

struct ProbeParams<'a> {
    image: &'a str,
    name: &'a str,
    mode: &'a str,
    network_mode: Option<&'a str>,
    network: Option<&'a str>,
    targets: &'a [Value],
    first: &'a [String],
    published: &'a [(String, u16)],
    extra: &'a [Value],
}

async fn run_probe(
    client: &DockerClient,
    params: ProbeParams<'_>,
    leftovers: &mut Vec<String>,
) -> Result<Value, String> {
    remove_stale_probe(client, params.name, leftovers).await?;
    let env = vec![
        format!(
            "PROBE_TARGETS={}",
            serde_json::to_string(params.targets).unwrap_or_else(|_| "[]".into())
        ),
        format!(
            "PROBE_FIRST={}",
            serde_json::to_string(params.first).unwrap_or_else(|_| "[]".into())
        ),
        format!(
            "PROBE_PUBLISHED={}",
            serde_json::to_string(params.published).unwrap_or_else(|_| "[]".into())
        ),
        format!(
            "PROBE_EXTRA={}",
            serde_json::to_string(params.extra).unwrap_or_else(|_| "[]".into())
        ),
    ];
    let mut host_config = json!({
        "ReadonlyRootfs": true,
        "CapDrop": ["ALL"],
        "SecurityOpt": [NO_NEW_PRIVILEGES],
        "Privileged": false,
        "PidsLimit": 64,
        "Memory": 64_i64 << 20,
    });
    if let Some(nm) = params.network_mode {
        host_config["NetworkMode"] = json!(nm);
    } else if let Some(net) = params.network {
        host_config["NetworkMode"] = json!(net);
    }
    let body = json!({
        "Image": params.image,
        "Entrypoint": ["/app/cashpilot-worker", "isolation-probe"],
        "Cmd": [params.mode],
        "Env": env,
        "User": "65534:65534",
        "Healthcheck": { "Test": ["NONE"] },
        "Labels": { PROBE_LABEL: "isolation-check" },
        "HostConfig": host_config,
    });

    let cid = match client.create_container(params.name, &body).await {
        Ok(cid) => cid,
        Err(err) => {
            // Docker may have made it although the answer was lost.
            let _ = remove_stale_probe(client, params.name, leftovers).await;
            return Err(err.to_string());
        }
    };
    let outcome = async {
        client
            .start_container(&cid)
            .await
            .map_err(|e| e.to_string())?;
        let wait = client
            .wait_container_with_timeout(&cid, PROBE_TIMEOUT)
            .await
            .map_err(|e| e.to_string())?;
        let code = wait.get("StatusCode").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            return Err(t(
                "err.isolation_check.probe_exited_status",
                json!({"statuscode": code}),
            ));
        }
        let stdout = client
            .container_logs_stdout(&cid)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_str::<Value>(stdout.trim()).map_err(|e| e.to_string())
    }
    .await;

    if !remove_probe_by_id(client, &cid).await {
        leftovers.push(params.name.to_owned());
    }
    outcome
}

/// Run the full isolation check (`app/isolation_check.py:_run`).
pub async fn run(state: &WorkerState) -> Result<Value, String> {
    let client = DockerClient::new(state.docker.endpoint().clone()).with_timeout(DOCKER_TIMEOUT);
    let ping = client.ping().await;
    state.record_ping_result(&ping);
    ping.map_err(|exc| {
        t(
            "err.isolation_check.docker_socket_not_available",
            json!({"exc": exc.to_string()}),
        )
    })?;

    let (mode, network) = lan_fence::effective_network(state).await?;
    let filters = json!({"label": [format!("{MANAGED_LABEL}=true")]});
    let listed = client
        .list_containers_with_filters(true, Some(&filters))
        .await
        .map_err(|e| e.to_string())?;
    // Docker's /containers/json summary omits HostConfig.CapAdd, Privileged, and Dns.
    // Inspect each managed container so host_netns_findings and dns_findings see real config.
    let mut every = Vec::with_capacity(listed.len());
    for item in &listed {
        let cid = id_of(item);
        if cid.is_empty() {
            every.push(item.clone());
            continue;
        }
        match client.inspect_container(cid).await {
            Ok(full) => every.push(full),
            Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    let running: Vec<Value> = every
        .iter()
        .filter(|c| status_of(c).eq_ignore_ascii_case("running"))
        .cloned()
        .collect();

    let mut findings = host_netns_findings(&every, Some(mode));
    findings.extend(placement_findings(&every, &network, Some(mode)));
    findings.extend(ipv6_findings(&client, &every, &network).await);

    let node_fw = read_node_firewall(state, &client).await;
    if let Some(ref nf) = node_fw
        && let Some(missing) = nf.get("missing").and_then(Value::as_array)
        && !missing.is_empty()
    {
        let joined = missing
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        findings.push(json!({
            "kind": "node_firewall_unprotected",
            "exposure": true,
            "detail": t(
                "isolation_check.does_not_blackhole_customers_redeploy",
                json!({
                    "service": nf.get("service").and_then(Value::as_str).unwrap_or(""),
                    "container": nf.get("container").and_then(Value::as_str).unwrap_or(""),
                    "missing": joined,
                }),
            ),
            "docs": NODE_FIREWALL_PAGE,
        }));
    }

    let mut report = json!({
        "status": "could_not_test",
        "tested_from": null,
        "groups": [],
        "internet": null,
        "not_answering_from_host": [],
        "addresses_left_out": [],
        "findings": findings,
        "mode": mode,
        "fence": null,
        "node_firewall": node_fw,
        "leftover_probes": [],
        "reason": "",
    });

    let reason = run_probes(
        state,
        &client,
        &mut report,
        &running,
        &every,
        &network,
        mode == MODE_ON,
    )
    .await;
    report["reason"] = json!(reason);

    let exposed = report["findings"].as_array().is_some_and(|arr| {
        arr.iter()
            .any(|f| f.get("exposure").and_then(Value::as_bool) == Some(true))
    });
    if exposed {
        report["status"] = json!("exposed");
    } else if reason.is_empty() {
        report["status"] = json!("isolated");
    }
    Ok(report)
}

async fn run_probes(
    state: &WorkerState,
    client: &DockerClient,
    report: &mut Value,
    running: &[Value],
    every: &[Value],
    network: &str,
    fenced: bool,
) -> String {
    let Some(image) = lan_fence::helper_image(state, false).await else {
        return t("isolation_check.reason.no_own_container", json!({}));
    };

    let earner = pick_earner(running, network);
    let first_gws = gateways(client, earner, network).await;
    let pub_ports = published_ports(client).await;
    let extra_targets = dashboard_targets(&state.ui_url);
    let mut leftovers = Vec::new();

    let found = match run_probe(
        client,
        ProbeParams {
            image: &image,
            name: HOST_PROBE,
            mode: "discover",
            network_mode: Some("host"),
            network: None,
            targets: &[],
            first: &first_gws,
            published: &pub_ports,
            extra: &extra_targets,
        },
        &mut leftovers,
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            report["leftover_probes"] = json!(leftovers);
            return t(
                "isolation_check.reason.control_failed",
                json!({"error": err}),
            );
        }
    };

    let candidates = found
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kept = keep_candidates(&candidates);
    let not_answering: Vec<String> = candidates
        .iter()
        .filter(|c| !c.get("ok").and_then(Value::as_bool).unwrap_or(false))
        .map(|c| {
            format_address(
                c.get("host").and_then(Value::as_str).unwrap_or(""),
                c.get("port").and_then(Value::as_u64).unwrap_or(0) as u16,
            )
        })
        .collect();
    report["not_answering_from_host"] = json!(not_answering);
    report["addresses_left_out"] = found
        .get("addresses_left_out")
        .cloned()
        .unwrap_or_else(|| json!([]));

    if kept.is_empty() && !fenced {
        report["leftover_probes"] = json!(leftovers);
        return "Nothing answered from the host itself, so there is nothing to compare against. A blocked result here would prove nothing."
            .to_owned();
    }

    let (earner_net_mode, earner_network) = if let Some(e) = earner {
        let cid = id_of(e);
        let nets: Vec<String> = container_networks(e).into_iter().collect();
        report["tested_from"] = json!({"earner": name_of(e), "network": nets});
        (Some(format!("container:{cid}")), None)
    } else if !network.is_empty() {
        report["tested_from"] = json!({"earner": null, "network": [network]});
        (None, Some(network))
    } else {
        report["leftover_probes"] = json!(leftovers);
        return t("isolation_check.reason.no_earner_side", json!({}));
    };

    let mut sentinels = Vec::new();
    let mut before: Option<FenceResult> = None;
    if fenced {
        match lan_fence::read_fence(state).await {
            Ok(res) => {
                before = res;
                let gw = lan_fence::gateway(state).await;
                sentinels = fence_targets(gw.as_deref(), before.as_ref());
            }
            Err(exc) => {
                report["leftover_probes"] = json!(leftovers);
                return t(
                    "isolation_check.reason.fence_unreadable",
                    json!({"error": exc.to_string()}),
                );
            }
        }
    }

    let mut targets = kept.clone();
    for s in &sentinels {
        let mut slim = Map::new();
        for k in ["group", "host", "port", "label", "refused"] {
            if let Some(v) = s.get(k) {
                slim.insert(k.to_owned(), v.clone());
            }
        }
        targets.push(Value::Object(slim));
    }
    targets.push(json!({
        "group": "internet",
        "host": "1.1.1.1",
        "port": 443,
        "label": "public address",
    }));

    let results = match run_probe(
        client,
        ProbeParams {
            image: &image,
            name: EARNER_PROBE,
            mode: "test",
            network_mode: earner_net_mode.as_deref(),
            network: earner_network,
            targets: &targets,
            first: &[],
            published: &[],
            extra: &[],
        },
        &mut leftovers,
    )
    .await
    {
        Ok(v) => v
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        Err(err) => {
            report["leftover_probes"] = json!(leftovers);
            return t(
                "isolation_check.reason.earner_probe_failed",
                json!({"error": err}),
            );
        }
    };
    report["leftover_probes"] = json!(leftovers);

    if results.len() != targets.len() {
        return t("isolation_check.reason.earner_probe_incomplete", json!({}));
    }

    let mut outcome: Vec<Value> = targets
        .into_iter()
        .zip(results)
        .map(|(mut entry, r)| {
            let host = entry.get("host").and_then(Value::as_str).unwrap_or("");
            let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
            let addr = format_address(host, port);
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("reachable".into(), json!(r.as_bool().unwrap_or(false)));
                obj.insert("address".into(), json!(addr));
                // null: the earner had no way to send there, so nothing was blocked.
                if r.is_null() {
                    obj.insert("untested".into(), json!(true));
                }
            }
            entry
        })
        .collect();

    let internet = outcome.pop().unwrap_or_else(|| json!({}));
    let internet_reachable = internet
        .get("reachable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    report["internet"] = json!({
        "address": internet.get("address").cloned().unwrap_or(Value::Null),
        "reachable": internet_reachable,
    });

    if !fenced && outcome.iter().all(is_untested) {
        return "The earner could not send to any address that answered from the host, so there is nothing to compare against. A blocked result here would prove nothing."
            .to_owned();
    }

    if !sentinels.is_empty() {
        let hit = outcome.split_off(kept.len());
        let after = match lan_fence::read_fence(state).await {
            Ok(res) => res,
            Err(exc) => {
                return t(
                    "isolation_check.reason.fence_unreadable_after",
                    json!({"error": exc.to_string()}),
                );
            }
        };
        for (s, h) in sentinels.iter_mut().zip(hit) {
            if let Some(obj) = s.as_object_mut() {
                obj.insert(
                    "reachable".into(),
                    h.get("reachable").cloned().unwrap_or(json!(false)),
                );
                obj.insert("untested".into(), json!(is_untested(&h)));
            }
        }
        let (fence_report, fence_findings) =
            judge_fence(&sentinels, before.as_ref(), after.as_ref());
        report["fence"] = fence_report;
        if let Some(arr) = report["findings"].as_array_mut() {
            arr.extend(fence_findings);
        }
    }

    apply_dns_notes(&mut outcome);

    let mut groups_out = Vec::new();
    let mut new_findings = Vec::new();
    for &(group, label_key, docs) in GROUPS {
        let grp_label = t(label_key, json!({}));
        // Rows the earner could not send to stay out of `targets`: a dashboard older
        // than `not_tested` shows every unreached target as "blocked".
        let (untested, tested): (Vec<&Value>, Vec<&Value>) = outcome
            .iter()
            .filter(|e| e.get("group").and_then(Value::as_str) == Some(group))
            .partition(|e| is_untested(e));
        let rows: Vec<Value> = tested
            .into_iter()
            .map(|e| {
                let mut row = Map::new();
                for k in ["address", "label", "reachable", "expected", "note"] {
                    if let Some(v) = e.get(k) {
                        row.insert(k.to_owned(), v.clone());
                    }
                }
                Value::Object(row)
            })
            .collect();
        let not_tested: Vec<Value> = untested
            .into_iter()
            .map(|e| json!({"address": e["address"], "label": e["label"]}))
            .collect();
        if rows.is_empty() && not_tested.is_empty() {
            continue;
        }
        groups_out.push(json!({
            "group": group,
            "label": grp_label,
            "targets": rows,
            "not_tested": not_tested,
        }));
        let exposed_addrs: Vec<String> = outcome
            .iter()
            .filter(|e| {
                e.get("group").and_then(Value::as_str) == Some(group)
                    && e.get("reachable").and_then(Value::as_bool) == Some(true)
                    && e.get("expected").and_then(Value::as_bool) != Some(true)
            })
            .filter_map(|e| {
                e.get("address")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect();
        if !exposed_addrs.is_empty() {
            new_findings.push(json!({
                "kind": format!("reachable_{group}"),
                "exposure": true,
                "detail": t(
                    "isolation_check.earner_reaches",
                    json!({"label": grp_label, "address": exposed_addrs.join(", ")}),
                ),
                "docs": docs,
            }));
        }
    }
    report["groups"] = json!(groups_out);

    let blocked_dns: BTreeSet<String> = outcome
        .iter()
        .filter(|e| {
            e.get("port").and_then(Value::as_u64) == Some(53)
                && e.get("reachable").and_then(Value::as_bool) == Some(false)
                && !is_untested(e)
        })
        .filter_map(|e| e.get("host").and_then(Value::as_str).map(ToOwned::to_owned))
        .collect();
    let resolvers: Vec<String> = found
        .get("resolvers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    new_findings.extend(dns_findings(every, network, &resolvers, &blocked_dns));
    if let Some(arr) = report["findings"].as_array_mut() {
        arr.extend(new_findings);
    }

    if !internet_reachable {
        return "The earner side cannot reach the internet either, so a blocked result proves nothing. The earner may be down, or run under gVisor, whose network namespace a probe cannot join."
            .to_owned();
    }
    String::new()
}

#[cfg(all(test, unix))]
mod report_tests;

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        extract::{Path, Query, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{delete, get, post},
    };
    use cashpilot_worker_runtime::DockerEndpoint;
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Default)]
    struct ProbeFake {
        containers: HashMap<String, Value>,
        created: Vec<String>,
        removed: Vec<String>,
        next_id: String,
        remove_fails: bool,
        create_answer_lost: bool,
    }

    async fn spawn_probe_fake(state: Arc<Mutex<ProbeFake>>) -> DockerClient {
        let app = Router::new()
            .route(
                "/containers/{id}/json",
                get(
                    |State(st): State<Arc<Mutex<ProbeFake>>>, Path(id): Path<String>| async move {
                        let guard = st.lock().unwrap();
                        if let Some(c) = guard.containers.get(&id).or_else(|| {
                            guard
                                .containers
                                .values()
                                .find(|v| v.get("Id").and_then(Value::as_str) == Some(id.as_str()))
                        }) {
                            return Json(c.clone()).into_response();
                        }
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "No such container"})),
                        )
                            .into_response()
                    },
                ),
            )
            .route(
                "/containers/create",
                post(
                    |State(st): State<Arc<Mutex<ProbeFake>>>,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let mut guard = st.lock().unwrap();
                        let name = q.get("name").cloned().unwrap_or_default();
                        guard.created.push(name.clone());
                        let cid = if guard.next_id.is_empty() {
                            "probe-created-id".to_owned()
                        } else {
                            guard.next_id.clone()
                        };
                        guard.containers.insert(
                            name,
                            json!({
                                "Id": cid,
                                "Config": { "Labels": { PROBE_LABEL: "isolation-check" } }
                            }),
                        );
                        if guard.create_answer_lost {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({"message": "answer lost"})),
                            )
                                .into_response();
                        }
                        (StatusCode::CREATED, Json(json!({"Id": cid}))).into_response()
                    },
                ),
            )
            .route(
                "/containers/{id}/start",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/containers/{id}/wait",
                post(|| async { Json(json!({"StatusCode": 0})) }),
            )
            .route(
                "/containers/{id}/logs",
                get(|| async {
                    let payload = br#"{"results":[],"resolvers":[]}"#;
                    let mut frame = vec![1u8, 0, 0, 0];
                    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                    frame.extend_from_slice(payload);
                    (StatusCode::OK, frame)
                }),
            )
            .route(
                "/containers/{id}",
                delete(
                    |State(st): State<Arc<Mutex<ProbeFake>>>, Path(id): Path<String>| async move {
                        let mut guard = st.lock().unwrap();
                        if guard.remove_fails {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        guard.removed.push(id.clone());
                        if guard.containers.remove(&id).is_some() {
                            return StatusCode::NO_CONTENT.into_response();
                        }
                        let key = guard
                            .containers
                            .iter()
                            .find(|(_, v)| v.get("Id").and_then(Value::as_str) == Some(id.as_str()))
                            .map(|(k, _)| k.clone());
                        if let Some(k) = key {
                            guard.containers.remove(&k);
                            return StatusCode::NO_CONTENT.into_response();
                        }
                        (
                            StatusCode::NOT_FOUND,
                            Json(json!({"message": "No such container"})),
                        )
                            .into_response()
                    },
                ),
            )
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
        })
    }

    #[tokio::test]
    async fn run_probe_refuses_foreign_container_without_probe_label() {
        let mut fake = ProbeFake::default();
        fake.containers.insert(
            HOST_PROBE.to_owned(),
            json!({
                "Id": "foreign-cid-999",
                "Config": { "Labels": { "other": "container" } }
            }),
        );
        let state = Arc::new(Mutex::new(fake));
        let client = spawn_probe_fake(state.clone()).await;
        let mut leftovers = Vec::new();
        let res = run_probe(
            &client,
            ProbeParams {
                image: "worker:test",
                name: HOST_PROBE,
                mode: "host",
                network_mode: Some("host"),
                network: None,
                targets: &[],
                first: &[],
                published: &[],
                extra: &[],
            },
            &mut leftovers,
        )
        .await;
        assert!(res.is_err(), "foreign container must be refused: {res:?}");
        let guard = state.lock().unwrap();
        assert!(
            guard.removed.is_empty(),
            "foreign container must never be removed: {:?}",
            guard.removed
        );
        assert!(
            guard.created.is_empty(),
            "probe must not be created over foreign container: {:?}",
            guard.created
        );
        assert!(
            guard.containers.contains_key(HOST_PROBE),
            "foreign container must still exist"
        );
    }

    #[tokio::test]
    async fn run_probe_removes_stale_probe_and_cleans_up_created_by_id() {
        let mut fake = ProbeFake {
            next_id: "created-probe-id-42".to_owned(),
            ..ProbeFake::default()
        };
        fake.containers.insert(
            HOST_PROBE.to_owned(),
            json!({
                "Id": "stale-probe-id-1",
                "Config": { "Labels": { PROBE_LABEL: "isolation-check" } }
            }),
        );
        let state = Arc::new(Mutex::new(fake));
        let client = spawn_probe_fake(state.clone()).await;
        let mut leftovers = Vec::new();
        let res = run_probe(
            &client,
            ProbeParams {
                image: "worker:test",
                name: HOST_PROBE,
                mode: "host",
                network_mode: Some("host"),
                network: None,
                targets: &[],
                first: &[],
                published: &[],
                extra: &[],
            },
            &mut leftovers,
        )
        .await;
        assert!(
            res.is_ok(),
            "stale probe cleanup + run must succeed: {res:?}"
        );
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
        let guard = state.lock().unwrap();
        assert_eq!(
            guard.removed.last().map(String::as_str),
            Some("created-probe-id-42"),
            "final cleanup must remove by created container ID, not name: {:?}",
            guard.removed
        );
    }

    async fn probe_host(state: &Arc<Mutex<ProbeFake>>) -> (Result<Value, String>, Vec<String>) {
        let client = spawn_probe_fake(state.clone()).await;
        let mut leftovers = Vec::new();
        let params = ProbeParams {
            image: "worker:test",
            name: HOST_PROBE,
            mode: "host",
            network_mode: Some("host"),
            network: None,
            targets: &[],
            first: &[],
            published: &[],
            extra: &[],
        };
        let res = run_probe(&client, params, &mut leftovers).await;
        (res, leftovers)
    }

    #[tokio::test]
    async fn stale_probe_docker_will_not_remove_is_named_as_leftover() {
        let mut fake = ProbeFake {
            remove_fails: true,
            ..ProbeFake::default()
        };
        fake.containers.insert(
            HOST_PROBE.to_owned(),
            json!({"Id": "old-1", "Config": {"Labels": {PROBE_LABEL: "isolation-check"}}}),
        );
        let state = Arc::new(Mutex::new(fake));
        let (res, leftovers) = probe_host(&state).await;
        assert!(res.is_err());
        assert_eq!(leftovers, [HOST_PROBE]);
    }

    #[tokio::test]
    async fn probe_made_although_the_answer_was_lost_is_removed() {
        let state = Arc::new(Mutex::new(ProbeFake {
            create_answer_lost: true,
            ..ProbeFake::default()
        }));
        let (res, leftovers) = probe_host(&state).await;
        assert!(res.is_err());
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert!(state.lock().unwrap().containers.is_empty());
    }
}
