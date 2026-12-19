//! Fleet reachability check for the worker snippet (**F30**).
//!
//! Matches Go `fleet_reach.go`:
//! - `open` is true only when `hub_on`, listening, and NOT bound to loopback.
//! - `restart_pending` compares the live listener's host/port against saved settings.
//! - `fleet_url_for` resolves wildcard binds (`0.0.0.0`, `::`, empty) to the machine's
//!   LAN address, while keeping specific or loopback binds truthful.

use serde::{Deserialize, Serialize};
use std::net::IpAddr;

/// Reachability summary shown on the Fleet page (matches Go `FleetReach`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetReach {
    pub open: bool,
    pub hub_off: bool,
    pub this_pc_only: bool,
    pub not_listening: bool,
    pub listen: String,
    pub restart_pending: bool,
}

/// Compute [`FleetReach`] from the running listener address (`listen`) and saved settings.
pub fn fleet_reach(hub_on: bool, listen: &str, bind: &str, port: u16) -> FleetReach {
    let mut r = FleetReach {
        open: false,
        hub_off: !hub_on,
        this_pc_only: false,
        not_listening: listen.is_empty(),
        listen: listen.to_owned(),
        restart_pending: false,
    };
    if !listen.is_empty()
        && let Some((host, live_port)) = split_host_port(listen)
    {
        r.this_pc_only = is_loopback_host(host);
        r.restart_pending = live_port != port.to_string() || !same_bind(host, bind);
    }
    r.open = !r.hub_off && !r.not_listening && !r.this_pc_only;
    r
}

/// Reports whether `host` is only reachable from this machine.
pub fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Go `net.IP.IsLoopback` tests the IPv4 form of an IPv4-mapped address
    // (`::ffff:127.0.0.1`), so the canonical form is tested here.
    host.parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Reports whether `host` is a wildcard bind (`""`, `"0.0.0.0"`, `"::"`).
pub fn is_wildcard_host(host: &str) -> bool {
    if host.is_empty() {
        return true;
    }
    host.parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_unspecified())
}

/// Reports whether the live listener host matches the configured bind host.
pub fn same_bind(live: &str, bind: &str) -> bool {
    if is_wildcard_host(live) && is_wildcard_host(bind) {
        return true;
    }
    if let (Ok(a), Ok(b)) = (live.parse::<IpAddr>(), bind.parse::<IpAddr>()) {
        // Go `net.IP.Equal`: an IPv4 address equals its IPv4-mapped IPv6 form.
        return a.to_canonical() == b.to_canonical();
    }
    live.eq_ignore_ascii_case(bind)
}

/// Build the worker URL for a listener on `listen` (`"host:port"`).
pub fn fleet_url_for(listen: &str, lan_address: impl FnOnce() -> String) -> String {
    let Some((host, port)) = split_host_port(listen) else {
        return format!("http://{listen}");
    };
    let resolved = if is_wildcard_host(host) {
        let lan = lan_address();
        if lan.is_empty() {
            "127.0.0.1".to_owned()
        } else {
            lan
        }
    } else {
        host.to_owned()
    };
    if resolved.contains(':') && !resolved.starts_with('[') {
        format!("http://[{resolved}]:{port}")
    } else {
        format!("http://{resolved}:{port}")
    }
}

pub(crate) fn split_host_port(addr: &str) -> Option<(&str, &str)> {
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest.split_once("]:")?;
        Some((host, tail))
    } else {
        addr.rsplit_once(':')
    }
}
