//! Port of the decision layer of Go `internal/runtime/lanfence.go` and
//! `lanfence_exits.go` (R37): the fence mode, which earners are outside or behind
//! it, the network Docker must hold, the helper container that writes the table,
//! its result, and the exits the table drops. See [`crate::reconcile`].

use crate::docker::{FENCE_NETWORK, LABEL_ROLE, LABEL_SERVICE, Labels};
use cashpilot_desktop_app::listed_name;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

/// Go lanfence.go:77-119.
pub const FENCE_BRIDGE: &str = "cp-isolated";
pub const FENCE_LABEL: &str = "cashpilot.isolation";
pub const FENCE_LABEL_VALUE: &str = "managed";
pub const FENCE_MODE_OFF: &str = "off";
pub const FENCE_MODE_ON: &str = "on";
pub const FENCE_MODE_LEGACY: &str = "legacy";
pub const FENCE_MODE_UNSUPPORTED: &str = "unsupported";
pub const FENCE_RECHECK: Duration = Duration::from_secs(5 * 60);
pub const FENCE_HELPER_NAME: &str = "cashpilot-fence";
pub const FENCE_PROBE_LABEL: &str = "cashpilot.probe";
pub const FENCE_HELPER_TIMEOUT: Duration = Duration::from_secs(60);
pub const OPT_BRIDGE_NAME: &str = "com.docker.network.bridge.name";
pub const OPT_MASQUERADE: &str = "com.docker.network.bridge.enable_ip_masquerade";
pub const OPT_ICC: &str = "com.docker.network.bridge.enable_icc";
/// The worker image this repo pins everywhere else (Go linuxvm/pins.go:44 `WorkerImage`,
/// scripts/cashpilot-vm), not Go lanfence.go:108's older 2.10.0: the repo's
/// tests/test_image_pins.py refuses two digests for one image. The 3.7.0 worker
/// still ships app/lan_fence.py (Dockerfile.worker), which the helper script runs.
pub const FENCE_HELPER_IMAGE: &str = "drumsergio/cashpilot-worker:3.7.0@sha256:19a4f7df51e4f6ae5acb0a9c5156a7ee0a8c6c607312d03b4d7e5318f907719d";
pub const FENCE_DNS: [&str; 2] = ["1.1.1.1", "9.9.9.9"];
pub const FENCE_HELPER_SCRIPT: &str = "from app import lan_fence as f; exec(f.HELPER_SCRIPT)";
/// Go hardening.go:33.
pub const NO_NEW_PRIVILEGES: &str = "no-new-privileges:true";
/// Go proxied.go:78.
pub const ROLE_TUNNEL: &str = "tunnel";
/// Go lanfence.go:701-702.
pub const HELPER_GRACE: Duration = Duration::from_secs(10);
/// Go lanfence_exits.go, at most this many public IPs in the table.
pub const MAX_FENCE_EXITS: usize = 64;

/// Go `FenceStatus` (lanfence.go:123-143), the JSON the dashboard reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FenceStatus {
    pub mode: String,
    pub setting: String,
    pub state: String,
    pub backend: String,
    pub error: String,
    pub outside: Option<Vec<String>>,
    pub inside: Option<Vec<String>>,
    pub outside_stopped: Option<Vec<String>>,
    pub waiting: Option<Vec<String>>,
    /// The ID of the network the filter holds now. Empty unless `state` is `"applied"`.
    #[serde(skip)]
    pub network_id: String,
}

/// Go `FenceSetting` (lanfence.go:239-247).
pub fn fence_setting(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => "on",
        "off" | "false" | "0" | "no" => "off",
        _ => "auto",
    }
}

/// Go `fenceEarner` (lanfence.go:269-279).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FenceEarner {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub running: bool,
    pub tunnel: bool,
    pub network_mode: String,
    /// Endpoint network name to the network ID it was bound to.
    pub networks: BTreeMap<String, String>,
}

/// Go `earnerFromSummary` (lanfence.go:281-303), with the name by [`listed_name`].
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
        name: listed_name(names).to_owned(),
        slug: labels.get(LABEL_SERVICE).cloned().unwrap_or_default(),
        running: ["running", "paused"]
            .iter()
            .any(|s| state.eq_ignore_ascii_case(s)),
        tunnel: labels.get(LABEL_ROLE).map(String::as_str) == Some(ROLE_TUNNEL),
        network_mode: network_mode.to_owned(),
        networks: networks.cloned().unwrap_or_default(),
    }
}

/// Whether a container in `state` has a process, or gets one back without the app: a paused
/// one goes on where it was, and Docker starts a restarting one itself.
pub fn is_live(state: &str) -> bool {
    ["running", "paused", "restarting"]
        .iter()
        .any(|s| state.eq_ignore_ascii_case(s))
}

/// Go `onDefaultBridge` (lanfence.go:306-312).
pub fn on_default_bridge(e: &FenceEarner) -> bool {
    e.network_mode == "bridge" || e.network_mode == "default" || e.networks.contains_key("bridge")
}

/// Go `resolveFenceMode` (lanfence.go:316-333).
pub fn resolve_fence_mode(
    setting: &str,
    managed_network: bool,
    bound_to_removed: bool,
    remembered_on: bool,
    earners: &[FenceEarner],
) -> &'static str {
    match setting {
        "off" => return FENCE_MODE_OFF,
        "on" => return FENCE_MODE_ON,
        _ => {}
    }
    if managed_network || bound_to_removed || remembered_on {
        return FENCE_MODE_ON;
    }
    if earners.iter().any(|e| !e.tunnel && on_default_bridge(e)) {
        return FENCE_MODE_LEGACY;
    }
    FENCE_MODE_ON
}

/// Go `boundToRemoved` (lanfence.go:337-347).
pub fn bound_to_removed(network_exists: bool, earners: &[FenceEarner]) -> bool {
    !network_exists
        && earners
            .iter()
            .any(|e| e.networks.contains_key(FENCE_NETWORK))
}

fn label_of(e: &FenceEarner) -> String {
    if e.slug.is_empty() {
        e.name.clone()
    } else {
        e.slug.clone()
    }
}

/// Go `outsideFence` (lanfence.go:352-395): (running, stopped), each sorted.
pub fn outside_fence(
    earners: &[FenceEarner],
    on_network: &str,
    legacy: bool,
) -> (Vec<String>, Vec<String>) {
    let (mut run, mut stop) = (BTreeSet::new(), BTreeSet::new());
    for e in earners {
        if e.tunnel {
            continue;
        }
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
        } else if only_on(e, on_network) {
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

/// Go `insideFence` (lanfence.go:399-417).
pub fn inside_fence(earners: &[FenceEarner], on_network: &str) -> Vec<String> {
    earners
        .iter()
        .filter(|e| !e.tunnel && e.running && only_on(e, on_network))
        .map(label_of)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Go `onlyOn` (lanfence.go:421-426).
pub fn only_on(e: &FenceEarner, network: &str) -> bool {
    e.networks.contains_key(network) && e.networks.len() == 1
}

/// Go `staleEndpoint` (lanfence.go:429-432).
pub fn stale_endpoint(e: &FenceEarner, current_id: &str) -> bool {
    e.networks
        .get(FENCE_NETWORK)
        .is_some_and(|old| !old.is_empty() && old != current_id)
}

/// Go `fenceNetworkOptions` (lanfence.go:484-497): `client.NetworkCreateOptions`.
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
            (OPT_BRIDGE_NAME, FENCE_BRIDGE),
            (OPT_MASQUERADE, "false"),
            (OPT_ICC, "false"),
        ]),
        labels: m(&[(FENCE_LABEL, FENCE_LABEL_VALUE)]),
        enable_ipv6: Some(false),
    }
}

/// Go `errFenceConflict` (lanfence.go:519).
pub const ERR_FENCE_CONFLICT: &str = "fence conflict";

/// Go `checkFenceNetwork` (lanfence.go:501-517).
pub fn check_fence_network(driver: &str, options: &BTreeMap<String, String>) -> Result<(), String> {
    if driver != "bridge" {
        return Err(format!(
            "the {FENCE_NETWORK} network uses the {} driver, not bridge",
            crate::docker::go_quote(driver)
        ));
    }
    if options.get(OPT_BRIDGE_NAME).map(String::as_str) != Some(FENCE_BRIDGE) {
        return Err(format!(
            "this container runtime did not name the {FENCE_NETWORK} network's interface {FENCE_BRIDGE}, so the fence's rules would not match it"
        ));
    }
    for opt in [OPT_MASQUERADE, OPT_ICC] {
        if !options
            .get(opt)
            .is_some_and(|v| v.eq_ignore_ascii_case("false"))
        {
            return Err(format!(
                "{ERR_FENCE_CONFLICT}: the {FENCE_NETWORK} network does not have {opt}=false, so the fence cannot hold on it. Remove the network so CashPilot Club can create it again"
            ));
        }
    }
    Ok(())
}

/// Go `fenceResult` (lanfence.go:616-624).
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
    pub present: bool,
    #[serde(default)]
    pub matches: bool,
    #[serde(default)]
    pub counters: Option<BTreeMap<String, i64>>,
}

/// Go `parseFenceResult` (lanfence.go:627-640).
pub fn parse_fence_result(stdout: &str) -> Result<FenceResult, String> {
    let trimmed = stdout.trim();
    let last = trimmed.rsplit('\n').next().unwrap_or("").trim();
    if last.is_empty() {
        return Err("the fence helper printed nothing".into());
    }
    serde_json::from_str(last).map_err(|e| {
        format!(
            "the fence helper printed something that is not its result: {}",
            go_json_error(&e, last)
        )
    })
}

/// encoding/json's error for the common case of output that is not JSON at all.
fn go_json_error(e: &serde_json::Error, input: &str) -> String {
    match input.chars().next() {
        Some(c)
            if e.is_syntax()
                && !matches!(c, '{' | '[' | '"' | '-' | '0'..='9' | 't' | 'f' | 'n') =>
        {
            format!(
                "invalid character {} looking for beginning of value",
                go_char_quote(c)
            )
        }
        _ => e.to_string(),
    }
}

fn go_char_quote(c: char) -> String {
    format!("'{c}'")
}

/// Go `fenceExits` (lanfence_exits.go).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FenceExits {
    pub own: String,
    pub others: Vec<String>,
    pub complete: bool,
    pub tunnels: Vec<String>,
}

impl FenceExits {
    /// Go `fenceExits.env`.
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

/// Go `proxies.PublicIP` (proxies.go:816-829): a public address, or "".
pub fn public_ip(ip: &str) -> String {
    let Ok(addr) = ip.trim().parse::<IpAddr>() else {
        return String::new();
    };
    let addr = match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let public = match addr {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_loopback()
                || v4.is_multicast()
                || v4.is_link_local()
                || v4.is_private()
                || (o[0] == 100 && (o[1] & 0xC0) == 64))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xfe00) == 0xfc00)
        }
    };
    if public {
        addr.to_string()
    } else {
        String::new()
    }
}

/// Go `ExitTargets` (lanfence_exits.go): public IPv4s, once each, in address order.
pub fn exit_targets(values: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for v in values {
        if let Ok(IpAddr::V4(ip)) = public_ip(v).parse::<IpAddr>() {
            set.insert(ip);
        }
    }
    set.into_iter().map(|ip| ip.to_string()).collect()
}

/// Go `otherExits` (lanfence_exits.go): the others, own left out, at most 63.
pub fn other_exits(values: &[String], own: &str) -> Vec<String> {
    let mut out: Vec<String> = exit_targets(values)
        .into_iter()
        .filter(|ip| ip != own)
        .collect();
    out.truncate(MAX_FENCE_EXITS - 1);
    out
}

/// Go `tunnelEntry` (lanfence_exits.go): a running tunnel's exception, or "".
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
        _ => String::new(),
    }
}

/// Go `fenceHelperSpec` (lanfence.go:644-678): the helper's config and host config.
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

pub fn fence_helper_spec(
    action: &str,
    subnet: &str,
    exits: &FenceExits,
    filtered: bool,
) -> HelperSpec {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let mut env = vec![
        format!("FENCE_IFACE={FENCE_BRIDGE}"),
        format!("FENCE_SUBNET={subnet}"),
        format!("FENCE_FILTER={}", if filtered { "1" } else { "0" }),
        "FENCE_BACKEND=auto".to_owned(),
    ];
    env.extend(exits.env(filtered));
    HelperSpec {
        image: FENCE_HELPER_IMAGE.into(),
        entrypoint: s(&["python", "-c", FENCE_HELPER_SCRIPT]),
        cmd: vec![action.to_owned()],
        env,
        user: "0:0".into(),
        labels: [(FENCE_PROBE_LABEL.to_owned(), "fence".to_owned())].into(),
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

/// Go `container.State` fields `helperBusy` reads; times are Unix seconds, `None`
/// when Docker's stamp does not parse.
#[derive(Debug, Clone, Default)]
pub struct HelperState {
    pub running: bool,
    pub restarting: bool,
    pub status: String,
    pub finished_at: Option<f64>,
}

/// Go `helperBusy` (lanfence.go:707-727).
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

/// Go `withGatedErr` (lanfence.go:1153-1161) is i18n-bound and lives with the
/// reconcile; `isGated` (lanfence.go:1165-1170) is this rule.
pub fn is_gated(labels: &Labels, gated_slug: impl Fn(&str) -> bool) -> bool {
    if labels
        .get(crate::docker::LABEL_FENCE_GATED)
        .map(String::as_str)
        == Some("true")
    {
        return true;
    }
    labels
        .get(LABEL_SERVICE)
        .is_some_and(|s| !s.is_empty() && gated_slug(s))
}

/// Go `fencedAlone` (lanfence.go:1173-1184): by the network's name, so it says where a
/// container belongs. [`behind_filter`] says whether the filter holds it.
pub fn fenced_alone(e: &FenceEarner) -> bool {
    e.network_mode == FENCE_NETWORK && only_on(e, FENCE_NETWORK)
}

/// Whether `e` is attached to nothing but the network `id`, which the filter was applied to.
/// Another network can have the same name, so an ID that is missing is not a yes.
pub fn behind_filter(e: &FenceEarner, id: &str) -> bool {
    fenced_alone(e) && !id.is_empty() && e.networks.get(FENCE_NETWORK).is_some_and(|n| n == id)
}

/// Why an earner that [`behind_filter`] refuses is not started.
pub(crate) fn not_behind_filter() -> String {
    format!(
        "Docker does not show it on the {FENCE_NETWORK} network that is filtered now. Deploy it again"
    )
}

/// Go `setOutside` (lanfence.go:1033-1043): the status fields one listing sets.
/// Go's nil slices are `None`, written as JSON null.
pub fn set_outside(status: &mut FenceStatus, mode: &str, earners: &[FenceEarner]) {
    let some = |v: Vec<String>| if v.is_empty() { None } else { Some(v) };
    let (running, stopped, inside) = match mode {
        FENCE_MODE_LEGACY => {
            let (r, s) = outside_fence(earners, "", true);
            (r, s, Vec::new())
        }
        FENCE_MODE_ON => {
            let (r, s) = outside_fence(earners, FENCE_NETWORK, false);
            (r, s, inside_fence(earners, FENCE_NETWORK))
        }
        _ => (Vec::new(), Vec::new(), Vec::new()),
    };
    status.mode = mode.to_owned();
    status.outside = some(running);
    status.outside_stopped = some(stopped);
    status.inside = some(inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn earner(name: &str, running: bool, mode: &str, nets: &[(&str, &str)]) -> FenceEarner {
        FenceEarner {
            id: name.into(),
            name: format!("cashpilot-{name}"),
            slug: name.into(),
            running,
            network_mode: mode.into(),
            networks: nets
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            ..Default::default()
        }
    }

    // Go TestResolveFenceMode, every case.
    #[test]
    fn resolve_fence_mode_is_gos() {
        let on_bridge = earner("honeygain", true, "bridge", &[("bridge", "b1")]);
        let on_fence = earner("honeygain", true, FENCE_NETWORK, &[(FENCE_NETWORK, "n1")]);
        let host = earner("mysterium", true, "host", &[("host", "h")]);
        type Case<'a> = (&'a str, bool, bool, bool, Vec<FenceEarner>, &'a str);
        let cases: Vec<Case<'_>> = vec![
            ("auto", false, false, false, vec![], FENCE_MODE_ON),
            ("auto", false, false, false, vec![host], FENCE_MODE_ON),
            (
                "auto",
                false,
                false,
                false,
                vec![on_bridge.clone()],
                FENCE_MODE_LEGACY,
            ),
            (
                "auto",
                true,
                false,
                false,
                vec![on_bridge.clone()],
                FENCE_MODE_ON,
            ),
            (
                "auto",
                false,
                true,
                false,
                vec![on_bridge.clone()],
                FENCE_MODE_ON,
            ),
            (
                "auto",
                false,
                false,
                false,
                vec![on_fence.clone()],
                FENCE_MODE_ON,
            ),
            ("on", false, false, false, vec![on_bridge], FENCE_MODE_ON),
            ("off", true, true, false, vec![on_fence], FENCE_MODE_OFF),
            (
                "auto",
                false,
                false,
                false,
                vec![earner("x", true, "default", &[])],
                FENCE_MODE_LEGACY,
            ),
            (
                "auto",
                false,
                false,
                true,
                vec![earner("storj", false, "bridge", &[("bridge", "b1")])],
                FENCE_MODE_ON,
            ),
            ("off", false, false, true, vec![], FENCE_MODE_OFF),
        ];
        for (i, (setting, managed, bound, remembered, earners, want)) in
            cases.into_iter().enumerate()
        {
            assert_eq!(
                resolve_fence_mode(setting, managed, bound, remembered, &earners),
                want,
                "case {i}"
            );
        }
        for (raw, want) in [
            ("", "auto"),
            ("auto", "auto"),
            ("ON", "on"),
            ("true", "on"),
            ("off", "off"),
            (" no ", "off"),
            ("maybe", "auto"),
        ] {
            assert_eq!(fence_setting(raw), want, "{raw:?}");
        }
    }

    // Go TestBoundToRemoved, TestStaleEndpoint.
    #[test]
    fn bound_and_stale_are_gos() {
        let bound = [earner("a", false, FENCE_NETWORK, &[(FENCE_NETWORK, "old")])];
        assert!(bound_to_removed(false, &bound));
        assert!(!bound_to_removed(true, &bound));
        assert!(!bound_to_removed(
            false,
            &[earner("a", true, "bridge", &[("bridge", "b")])]
        ));
        assert!(stale_endpoint(&bound[0], "new"));
        assert!(!stale_endpoint(
            &earner("a", false, FENCE_NETWORK, &[(FENCE_NETWORK, "new")]),
            "new"
        ));
        assert!(!stale_endpoint(
            &earner("a", false, "bridge", &[("bridge", "b")]),
            "new"
        ));
    }

    // Go TestOutsideFence.
    #[test]
    fn outside_fence_is_gos() {
        let mut nolabel = earner("x", true, "bridge", &[("bridge", "b")]);
        nolabel.slug.clear();
        nolabel.name = "cashpilot-nolabel".into();
        let earners = vec![
            earner("honeygain", true, "bridge", &[("bridge", "b")]),
            earner("repocket", false, "bridge", &[("bridge", "b")]),
            earner("earnapp", true, FENCE_NETWORK, &[(FENCE_NETWORK, "n")]),
            earner("mysterium", true, "host", &[("host", "h")]),
            earner("sidecar", true, "container:abc", &[]),
            nolabel,
        ];
        let (running, stopped) = outside_fence(&earners, FENCE_NETWORK, false);
        assert_eq!(running, ["cashpilot-nolabel", "honeygain"]);
        assert_eq!(stopped, ["repocket"]);
        assert!(
            !outside_fence(&earners, "", true)
                .0
                .contains(&"earnapp".to_owned())
        );
        let copies = [
            earner("honeygain", true, "bridge", &[("bridge", "b")]),
            earner("honeygain", false, "bridge", &[("bridge", "b")]),
        ];
        assert_eq!(
            outside_fence(&copies, FENCE_NETWORK, false),
            (vec!["honeygain".to_owned()], vec![])
        );
        let both = [earner(
            "repocket",
            true,
            FENCE_NETWORK,
            &[(FENCE_NETWORK, "n"), ("lan", "l")],
        )];
        assert_eq!(outside_fence(&both, FENCE_NETWORK, false).0, ["repocket"]);
    }

    /// Docker also lists the names that links of other containers give it, in any order.
    #[test]
    fn an_earner_without_a_service_goes_by_its_own_name() {
        let names = ["/db/earner", "/cashpilot-nolabel"].map(str::to_owned);
        let networks = BTreeMap::from([("bridge".to_owned(), "b".to_owned())]);
        let labels = Labels::default();
        let one = |names: &[String]| {
            earner_from_summary("x", names, "running", &labels, "bridge", Some(&networks))
        };
        let (running, _) = outside_fence(&[one(&names)], FENCE_NETWORK, false);
        assert_eq!(running, ["cashpilot-nolabel"]);
        assert_eq!(one(&[]).name, "");
    }

    // Go TestInsideFence and TestSetOutsideCountsInsideOnlyWhenOn.
    #[test]
    fn inside_fence_is_gos() {
        let mut tunnel = earner(
            "honeygain-tunnel",
            true,
            FENCE_NETWORK,
            &[(FENCE_NETWORK, "n")],
        );
        tunnel.tunnel = true;
        let earners = vec![
            earner("earnapp", true, FENCE_NETWORK, &[(FENCE_NETWORK, "n")]),
            earner("earnapp", true, FENCE_NETWORK, &[(FENCE_NETWORK, "n")]),
            earner("bitping", true, FENCE_NETWORK, &[(FENCE_NETWORK, "n")]),
            earner("urnetwork", false, FENCE_NETWORK, &[(FENCE_NETWORK, "n")]),
            earner(
                "repocket",
                true,
                FENCE_NETWORK,
                &[(FENCE_NETWORK, "n"), ("lan", "l")],
            ),
            earner("honeygain", true, "bridge", &[("bridge", "b")]),
            earner("mysterium", true, "host", &[("host", "h")]),
            earner("sidecar", true, "container:abc", &[]),
            tunnel,
        ];
        assert_eq!(
            inside_fence(&earners, FENCE_NETWORK),
            ["bitping", "earnapp"]
        );
        assert!(inside_fence(&[], FENCE_NETWORK).is_empty());
        let one = [earner(
            "earnapp",
            true,
            FENCE_NETWORK,
            &[(FENCE_NETWORK, "n")],
        )];
        let mut st = FenceStatus::default();
        set_outside(&mut st, FENCE_MODE_ON, &one);
        assert_eq!(st.inside.as_deref(), Some(&["earnapp".to_owned()][..]));
        for mode in [FENCE_MODE_LEGACY, FENCE_MODE_OFF, FENCE_MODE_UNSUPPORTED] {
            set_outside(&mut st, mode, &one);
            assert!(st.inside.is_none(), "{mode}");
        }
        assert_eq!(
            serde_json::to_value(FenceStatus::default()).unwrap(),
            serde_json::json!({"mode": "", "setting": "", "state": "", "backend": "", "error": "", "outside": null, "inside": null, "outsideStopped": null, "waiting": null})
        );
    }

    // Go TestFenceNetworkOptions and TestCheckFenceNetworkRefusesAnotherInterfaceName.
    #[test]
    fn the_network_is_gos() {
        let opts = fence_network_options();
        assert_eq!(opts.options[OPT_MASQUERADE], "false");
        assert_eq!(opts.options[OPT_ICC], "false");
        assert!(opts.options[OPT_BRIDGE_NAME] == FENCE_BRIDGE && FENCE_BRIDGE.len() <= 15);
        assert_eq!(
            (
                opts.labels[FENCE_LABEL].as_str(),
                opts.driver.as_str(),
                opts.enable_ipv6
            ),
            (FENCE_LABEL_VALUE, "bridge", Some(false))
        );
        check_fence_network("bridge", &opts.options).unwrap();
        for opt in [OPT_MASQUERADE, OPT_ICC] {
            for value in ["true", ""] {
                let mut o = opts.options.clone();
                if value.is_empty() {
                    o.remove(opt);
                } else {
                    o.insert(opt.into(), value.into());
                }
                let err = check_fence_network("bridge", &o).unwrap_err();
                assert_eq!(
                    err,
                    format!(
                        "fence conflict: the cashpilot-isolated network does not have {opt}=false, so the fence cannot hold on it. Remove the network so CashPilot Club can create it again"
                    )
                );
            }
        }
        assert_eq!(
            check_fence_network("bridge", &BTreeMap::new()).unwrap_err(),
            "this container runtime did not name the cashpilot-isolated network's interface cp-isolated, so the fence's rules would not match it"
        );
        assert_eq!(
            check_fence_network("macvlan", &opts.options).unwrap_err(),
            "the cashpilot-isolated network uses the \"macvlan\" driver, not bridge"
        );
    }

    // Go TestFenceHelperSpecIsConfined, TestTheFenceHelperIsPinnedByDigest, TestParseFenceResult.
    #[test]
    fn the_helper_is_gos() {
        let exits = FenceExits {
            complete: true,
            ..Default::default()
        };
        let h = fence_helper_spec("apply", "172.30.0.0/16", &exits, true);
        assert_eq!(h.network_mode, "host");
        assert_eq!(
            (h.cap_drop.as_slice(), h.cap_add.as_slice()),
            (
                &["ALL".to_owned()][..],
                &["NET_ADMIN".to_owned(), "NET_RAW".to_owned()][..]
            )
        );
        assert!(!h.privileged && h.readonly_rootfs && h.security_opt == [NO_NEW_PRIVILEGES]);
        assert_eq!((h.pids_limit, h.memory), (64, 64 << 20));
        assert!(h.image.contains("@sha256:") && !h.image.ends_with(":latest"));
        assert_eq!(h.cmd, ["apply"]);
        assert_eq!(
            h.env,
            [
                "FENCE_IFACE=cp-isolated",
                "FENCE_SUBNET=172.30.0.0/16",
                "FENCE_FILTER=1",
                "FENCE_BACKEND=auto",
                "FENCE_EGRESS=",
                "FENCE_EXITS=",
                "FENCE_EXITS_COMPLETE=1",
                "FENCE_TUNNELS=",
            ]
        );
        let r = fence_helper_spec("apply", "172.30.0.0/16", &exits, false);
        assert_eq!(
            r.env,
            [
                "FENCE_IFACE=cp-isolated",
                "FENCE_SUBNET=172.30.0.0/16",
                "FENCE_FILTER=0",
                "FENCE_BACKEND=auto",
                "FENCE_EGRESS="
            ]
        );
        let applied = r#"{"backend":"nft","ok":true,"changed":true,"error":"","present":true,"matches":true,"counters":{"host":0}}"#;
        let got = parse_fence_result(&format!("warning from nft\n{applied}\n")).unwrap();
        assert!(got.ok && got.backend == "nft");
        assert_eq!(
            parse_fence_result("").unwrap_err(),
            "the fence helper printed nothing"
        );
        assert_eq!(
            parse_fence_result("Traceback (most recent call last)").unwrap_err(),
            "the fence helper printed something that is not its result: invalid character 'T' looking for beginning of value"
        );
    }

    // Go TestHelperBusy.
    #[test]
    fn helper_busy_is_gos() {
        let now = 1000.0;
        let st = |status: &str, running: bool, finished: Option<f64>| HelperState {
            running,
            restarting: false,
            status: status.into(),
            finished_at: finished,
        };
        assert!(helper_busy(Some(&st("running", true, None)), None, now));
        assert!(helper_busy(
            Some(&st("created", false, None)),
            Some(now - 2.0),
            now
        ));
        assert!(!helper_busy(
            Some(&st("created", false, None)),
            Some(now - 60.0),
            now
        ));
        assert!(helper_busy(
            Some(&st("exited", false, Some(now - 2.0))),
            None,
            now
        ));
        assert!(!helper_busy(
            Some(&st("exited", false, Some(now - 60.0))),
            None,
            now
        ));
        assert!(
            !helper_busy(Some(&st("exited", false, None)), None, now),
            "a stamp that does not parse is not recent"
        );
        assert!(!helper_busy(None, None, now));
    }

    // lanfence_exits.go: the exits the table drops and the tunnels' exceptions.
    #[test]
    fn exits_are_gos() {
        let values: Vec<String> = [
            "203.0.113.9",
            "10.0.0.1",
            "100.64.1.1",
            "198.51.100.2",
            "203.0.113.9",
            "::ffff:198.51.100.7",
            "2001:db8::1",
            "bad",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            exit_targets(&values),
            ["198.51.100.2", "198.51.100.7", "203.0.113.9"]
        );
        assert_eq!(
            other_exits(&values, "198.51.100.2"),
            ["198.51.100.7", "203.0.113.9"]
        );
        let many: Vec<String> = (1..=100).map(|i| format!("198.51.100.{i}")).collect();
        assert_eq!(other_exits(&many, "").len(), MAX_FENCE_EXITS - 1);
        assert_eq!(public_ip(" 8.8.8.8 "), "8.8.8.8");
        assert_eq!(public_ip("192.168.1.1"), "");
        let read = |kind: &'static str| {
            move |name: &str| match name {
                "kind" => kind.to_owned(),
                "proxy_ip" => "203.0.113.5".to_owned(),
                "proxy_port" => "1080".to_owned(),
                _ => String::new(),
            }
        };
        assert_eq!(
            tunnel_entry(Some("172.30.0.5"), read("tailscale")),
            "172.30.0.5:udp"
        );
        assert_eq!(
            tunnel_entry(Some("172.30.0.5"), read("socks5")),
            "172.30.0.5:tcp:203.0.113.5:1080"
        );
        assert_eq!(tunnel_entry(Some("172.30.0.5"), read("wireguard")), "");
        assert_eq!(tunnel_entry(None, read("socks5")), "");
        let e = FenceExits {
            own: "198.51.100.1".into(),
            others: vec!["203.0.113.9".into()],
            complete: false,
            tunnels: vec!["172.30.0.5:udp".into()],
        };
        assert_eq!(
            e.env(true),
            [
                "FENCE_EGRESS=198.51.100.1",
                "FENCE_EXITS=203.0.113.9",
                "FENCE_EXITS_COMPLETE=0",
                "FENCE_TUNNELS=172.30.0.5:udp"
            ]
        );
    }
}
