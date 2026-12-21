//! Pure fence diff and guard decision logic (`internal/winvm/diff.go`).

use crate::types::{
    Acl, Change, Dynamic, EsPolicy, LiveRule, LiveState, NETWORK_METERED, NETWORK_UNAPPROVED,
    Neighbor, Plan, gcs_baseline, normalize_mac,
};
use std::collections::BTreeMap;
use std::time::Duration;

/// diff.go:371 `ProofLockTTL`.
pub const PROOF_LOCK_TTL: Duration = Duration::from_secs(15 * 60);

/// diff.go:375 `ProofLockValid`.
pub fn proof_lock_valid(
    taken_at: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(taken_at) = taken_at else {
        return false;
    };
    if taken_at > now {
        return false;
    }
    let elapsed = now - taken_at;
    elapsed.to_std().is_ok_and(|d| d < PROOF_LOCK_TTL)
}

/// diff.go:95 `Diff`.
pub fn diff(p: &Plan, live: &LiveState, d: &Dynamic) -> Vec<Change> {
    let mut cs = Vec::new();
    let mut add = |field: &str, want: String, got: String| {
        cs.push(Change {
            field: field.to_owned(),
            want,
            got,
        });
    };

    if !live.vm_exists {
        add("vm", "present".into(), "absent".into());
        return cs;
    }

    if live.adapters.len() != 1 {
        add("adapters", "1".into(), live.adapters.len().to_string());
    } else {
        let a = &live.adapters[0];
        if !a.id.eq_ignore_ascii_case(&p.adapter_id) {
            add("adapters", p.adapter_id.clone(), a.id.clone());
        }
        if !a.switch_id.is_empty() && !a.switch_id.eq_ignore_ascii_case(&p.switch_id) {
            add("adapterSwitch", p.switch_id.clone(), a.switch_id.clone());
        }
        if normalize_mac(&a.mac).ok().as_deref() != Some(p.guest_mac.as_str()) {
            add("adapterMac", p.guest_mac.clone(), a.mac.clone());
        }
    }

    let want = p.want_acls(d);
    let mut want_s: Vec<String> = want.iter().map(ToString::to_string).collect();
    let mut rows: Vec<Acl> = Vec::new();
    for a in &live.acls {
        if a.action.eq_ignore_ascii_case("Meter") {
            add("meterAcl", "none".into(), a.to_string());
            continue;
        }
        rows.push(Acl {
            action: a.action.clone(),
            direction: a.direction.clone(),
            remote: a.remote.masked(),
        });
    }
    let mut got_s: Vec<String> = fold_both(&rows).iter().map(ToString::to_string).collect();
    got_s.sort();
    want_s.sort();
    if got_s != want_s {
        add(
            "acl",
            diff_sets(&want_s, &got_s, "missing"),
            diff_sets(&got_s, &want_s, "extra"),
        );
    }
    if live.ext_acls != 0 {
        add("extAcl", "0".into(), live.ext_acls.to_string());
    }

    if p.dhcp_guard != live.dhcp_guard {
        add(
            "dhcpGuard",
            p.dhcp_guard.to_string(),
            live.dhcp_guard.to_string(),
        );
    }
    if p.router_guard != live.router_guard {
        add(
            "routerGuard",
            p.router_guard.to_string(),
            live.router_guard.to_string(),
        );
    }
    if p.mac_spoofing != live.mac_spoofing {
        add(
            "macSpoofing",
            p.mac_spoofing.to_string(),
            live.mac_spoofing.to_string(),
        );
    }
    if normalize_mac(&live.static_mac).ok().as_deref() != Some(p.guest_mac.as_str()) {
        add("staticMac", p.guest_mac.clone(), live.static_mac.clone());
    }
    if p.proc_count != live.proc_count {
        add(
            "procCount",
            p.proc_count.to_string(),
            live.proc_count.to_string(),
        );
    }
    if p.proc_max != live.proc_max {
        add("procMax", p.proc_max.to_string(), live.proc_max.to_string());
    }
    if p.proc_weight != live.proc_weight {
        add(
            "procWeight",
            p.proc_weight.to_string(),
            live.proc_weight.to_string(),
        );
    }
    if p.expose_virt != live.expose_virt {
        add(
            "exposeVirt",
            p.expose_virt.to_string(),
            live.expose_virt.to_string(),
        );
    }
    if p.memory_bytes != live.memory_bytes {
        add(
            "memory",
            p.memory_bytes.to_string(),
            live.memory_bytes.to_string(),
        );
    }
    if live.dynamic_memory {
        add("dynamicMemory", "false".into(), "true".into());
    }
    if p.checkpoints != live.checkpoints {
        add(
            "checkpoints",
            p.checkpoints.clone(),
            live.checkpoints.clone(),
        );
    }
    if p.auto_start != live.auto_start {
        add("autoStart", p.auto_start.clone(), live.auto_start.clone());
    }

    let mut live_is: BTreeMap<String, bool> = BTreeMap::new();
    for (id, &on) in &live.integration {
        live_is.insert(id.to_ascii_uppercase(), on);
    }
    for (id, &want_on) in &p.integration {
        match live_is.get(id) {
            None => add(
                "integration",
                format!("{id}={}", on_off(want_on)),
                format!("{id}=unread"),
            ),
            Some(&got_on) if got_on != want_on => add(
                "integration",
                format!("{id}={}", on_off(want_on)),
                format!("{id}={}", on_off(got_on)),
            ),
            _ => {}
        }
    }
    for (id, &got_on) in &live_is {
        if !p.integration.contains_key(id) && got_on {
            add("integration", format!("{id}=off"), format!("{id}=on"));
        }
    }

    if live.dvds != 0 {
        add("dvd", "0".into(), live.dvds.to_string());
    }
    if live.disks != 1 {
        add("disks", "1".into(), live.disks.to_string());
    }
    if !live.passthrough.is_empty() {
        add("passthrough", "none".into(), live.passthrough.join(","));
    }
    if live.switch_type != "Internal" {
        add("switchType", "Internal".into(), live.switch_type.clone());
    }
    let want_ports = if live.adapters.len() == 1
        && live.adapters[0]
            .switch_id
            .eq_ignore_ascii_case(&p.switch_id)
    {
        1
    } else {
        0
    };
    if want_ports != live.switch_ports {
        add(
            "switchPorts",
            want_ports.to_string(),
            live.switch_ports.to_string(),
        );
    }
    if !p.management_adapter_id.is_empty()
        && !live
            .management_adapter_id
            .eq_ignore_ascii_case(&p.management_adapter_id)
    {
        add(
            "managementAdapter",
            p.management_adapter_id.clone(),
            live.management_adapter_id.clone(),
        );
    }
    if !p.management_adapter_id.is_empty() && live.management_dhcp {
        add(
            "managementDHCP",
            "disabled".into(),
            "enabled or unread".into(),
        );
    }
    if normalize_mac(&live.vnic_mac).ok().as_deref() != Some(p.host_vnic_mac.as_str()) {
        add("vnicMac", p.host_vnic_mac.clone(), live.vnic_mac.clone());
    }

    for c in &p.bindings_off {
        match live.bindings.get(c) {
            None => add("bindings", format!("{c}=off"), format!("{c}=unread")),
            Some(&true) => add("bindings", format!("{c}=off"), format!("{c}=on")),
            Some(&false) => {}
        }
    }

    if !live
        .protocols_on
        .iter()
        .any(|c| c.eq_ignore_ascii_case("ms_tcpip"))
    {
        add("protocols", "ms_tcpip".into(), "unread".into());
    }
    for c in &live.protocols_on {
        if !c.eq_ignore_ascii_case("ms_tcpip") {
            add("protocols", "ms_tcpip".into(), c.clone());
        }
    }

    let mut ours = 0;
    for n in &live.nats {
        if n.name.eq_ignore_ascii_case(&p.names.nat) {
            ours += 1;
            if !p.nat_id.is_empty() && n.id != p.nat_id {
                add("nat", p.nat_id.clone(), n.id.clone());
            }
            if n.prefix.masked() != p.subnet {
                add("nat", p.subnet.to_string(), n.prefix.to_string());
            }
        } else if n.prefix.overlaps(p.subnet) {
            add(
                "nat",
                format!("no other NAT on {}", p.subnet),
                format!("{} {}", n.name, n.prefix),
            );
        }
    }
    if ours != 1 {
        add("nat", format!("1 {}", p.names.nat), ours.to_string());
    }

    let mut want_rule = LiveRule {
        identity: p.firewall_identity.clone(),
        direction: "Inbound".into(),
        action: "Block".into(),
        enabled: true,
        if_index: live.vnic_if_index,
    };
    if p.firewall_identity.is_empty() && live.firewall.len() == 1 {
        want_rule.identity = live.firewall[0].identity.clone();
    }
    if live.firewall.len() != 1 || live.vnic_if_index == 0 || live.firewall[0] != want_rule {
        let got_list: Vec<String> = live.firewall.iter().map(ToString::to_string).collect();
        add(
            "firewall",
            format!("[{want_rule}]"),
            format!("[{}]", got_list.join(" ")),
        );
    }

    let want_n = Neighbor {
        ip: p.guest_ip,
        mac: p.guest_mac.clone(),
        state: "Permanent".into(),
    };
    match &live.host_neighbor {
        None => add("hostNeighbor", want_n.to_string(), "none".into()),
        Some(n) => {
            if n.ip != want_n.ip
                || normalize_mac(&n.mac).ok().as_deref() != Some(want_n.mac.as_str())
                || n.state != want_n.state
            {
                add("hostNeighbor", want_n.to_string(), n.to_string());
            }
        }
    }

    if p.enhanced_session == EsPolicy::Off && live.enhanced_session {
        add("enhancedSession", "off".into(), "on".into());
    }

    match &live.gcs {
        None => add("gcs", "only the setup list".into(), "unread".into()),
        Some(keys) => {
            for k in gcs_baseline(keys) {
                if !p.gcs_baseline.contains(&k) {
                    add("gcs", "only the setup list".into(), k);
                }
            }
        }
    }

    cs
}

/// diff.go:290 `foldBoth`.
pub fn fold_both(rows: &[Acl]) -> Vec<Acl> {
    let mut used = vec![false; rows.len()];
    let mut out = Vec::new();
    for (i, a) in rows.iter().enumerate() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let mut folded = a.clone();
        let opposite = match a.direction.to_ascii_lowercase().as_str() {
            "inbound" => Some("Outbound"),
            "outbound" => Some("Inbound"),
            _ => None,
        };
        if let Some(other) = opposite {
            for (j, b) in rows.iter().enumerate().skip(i + 1) {
                if !used[j]
                    && b.direction.eq_ignore_ascii_case(other)
                    && b.action == a.action
                    && b.remote == a.remote
                {
                    used[j] = true;
                    folded.direction = "Both".into();
                    break;
                }
            }
        }
        out.push(folded);
    }
    out
}

fn diff_sets(a: &[String], b: &[String], label: &str) -> String {
    let out: Vec<&str> = a
        .iter()
        .filter(|x| !b.contains(x))
        .map(String::as_str)
        .collect();
    if out.is_empty() {
        format!("{label}: none")
    } else {
        format!("{label}: {}", out.join("; "))
    }
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

/// diff.go:346 `EnhancedSessionLabel`.
pub fn enhanced_session_label(p: &Plan, live_on: bool) -> &'static str {
    if !live_on {
        return "off";
    }
    if p.enhanced_session == EsPolicy::Keep {
        return "left on (lab)";
    }
    "on"
}

/// diff.go:357 `Mode`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Boot,
    Resume,
    Periodic,
}

/// diff.go:383 `Inputs`.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub changes: Vec<Change>,
    pub network_ok: bool,
    pub network_why: String,
    pub own_ips_filled: bool,
    pub full_tunnel: String,
    pub collision: String,
    pub keep_off: bool,
    pub proof_lock: bool,
}

/// diff.go:396 `Action`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Action {
    pub disconnect: bool,
    pub connect: bool,
    pub start: bool,
    pub reason: String,
}

/// diff.go:408 `Decide`.
pub fn decide(m: Mode, inp: &Inputs) -> Action {
    if inp.proof_lock {
        const WHY: &str = "The fence proof is running.";
        if m == Mode::Periodic {
            return Action {
                reason: WHY.into(),
                ..Action::default()
            };
        }
        return Action {
            disconnect: true,
            reason: WHY.into(),
            ..Action::default()
        };
    }
    let why = blocker(inp);
    if m == Mode::Periodic {
        if why.is_empty() {
            return Action::default();
        }
        return Action {
            disconnect: true,
            reason: why,
            ..Action::default()
        };
    }
    if !why.is_empty() {
        return Action {
            disconnect: true,
            reason: why,
            ..Action::default()
        };
    }
    Action {
        disconnect: true,
        connect: true,
        start: true,
        reason: String::new(),
    }
}

/// diff.go:430 `blocker`.
fn blocker(inp: &Inputs) -> String {
    if !inp.changes.is_empty() {
        let mut fields: Vec<&str> = Vec::new();
        for c in &inp.changes {
            if !fields.contains(&c.field.as_str()) {
                fields.push(c.field.as_str());
            }
        }
        return format!(
            "Your VM is cut off from the internet because its protection changed ({}).",
            fields.join(", ")
        );
    }
    if !inp.collision.is_empty() {
        return inp.collision.clone();
    }
    if !inp.full_tunnel.is_empty() {
        return inp.full_tunnel.clone();
    }
    if !inp.network_ok {
        return match inp.network_why.as_str() {
            NETWORK_METERED => "This PC is on a metered network. Earning is paused.".into(),
            NETWORK_UNAPPROVED => {
                "This PC is on a network you did not approve. Earning is paused.".into()
            }
            _ => "Could not tell which network this PC is on. Earning is paused.".into(),
        };
    }
    if !inp.own_ips_filled {
        return "Could not learn this line's public address yet. Earning is paused.".into();
    }
    if inp.keep_off {
        return "You turned the VM off.".into();
    }
    String::new()
}
