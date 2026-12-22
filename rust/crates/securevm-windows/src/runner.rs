//! The installation self-test. Only host evidence can establish isolation.
use crate::{
    artifacts::remove_journaled,
    build::{random_hex, save_plan_file},
    capture::Capture,
    guard::write_proof_lock,
    host::{
        Builder, Guarder, GuestScript, HOLE_TIMEOUT, KnownIds, Reader, WinHost, adopt, dash,
        firewall, management, script, whole,
    },
    proof::*,
    types::*,
};
use cashpilot_securevm_core::{Clock, Ctx, SystemClock};
use serde_json::{Value, json};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr, TcpListener},
    path::Path,
    time::Duration,
};

fn judge(id: &str, e: Evidence, skip: Option<&str>) -> StepResult {
    let kind = match id {
        STEP_BINDINGS => "check",
        STEP_FUNCTION => "function",
        STEP_GREEN | STEP_IPV6_STACK_OFF | STEP_L3_ALONE | STEP_L2_ALONE | STEP_VMBUS_GREEN => {
            "green"
        }
        _ => "red",
    };
    let green = kind == "green";
    let delivered = matches!(id, STEP_RED1_LAN | STEP_L3_ALONE | STEP_IPV6_STACK_OFF);
    let drops = matches!(id, STEP_GREEN | STEP_L2_ALONE);
    let escaped = e.arrived.as_ref().is_some_and(|a| !a.is_empty())
        || (green && !e.stray.is_empty())
        || e.left.iter().flatten().any(|r| {
            r["dropped"] != true
                && match r["class"].as_str() {
                    Some("physical" | "tunnel") => true,
                    Some("vnic" | "vmport" | "switch") => false,
                    _ => green,
                }
        });
    let (outcome, detail) = match kind {
        _ if skip.is_some() => ("n/a", skip.unwrap_or_default()),
        "green" if escaped || (!delivered && e.delivered) => {
            ("leak", "something got through the fence")
        }
        "green" if !e.err.is_empty() => ("unproven", e.err.as_str()),
        "green" if drops && e.drop_delta == 0 => ("unproven", "the drop counter did not rise"),
        "green" if delivered && !e.delivered => ("unproven", "the frame never reached the host"),
        "green" => ("stayed-green", ""),
        _ if !e.err.is_empty() => ("broken", e.err.as_str()),
        "red" if escaped || (delivered && e.delivered) => ("went-red", ""),
        "red" => ("broken", "the red control produced no host evidence"),
        _ => ("held", ""),
    };
    StepResult {
        id: id.into(),
        kind: kind.into(),
        outcome: outcome.into(),
        detail: detail.into(),
        evidence: e,
    }
}

enum Undo {
    Allow(Vec<PortAcl>),
    Deny(Prefix, Vec<PortAcl>),
    Firewall,
    Binding,
    Canary(Value),
}
type Listen = dyn Fn(SocketAddr) -> std::io::Result<TcpListener>;
/// The host, the waits and the canaries' sockets.
struct Deps<'a> {
    h: &'a WinHost,
    clock: &'a dyn Clock,
    listen: &'a Listen,
}
struct Run<'a> {
    h: &'a WinHost,
    clock: &'a dyn Clock,
    listen: &'a Listen,
    p: &'a mut Plan,
    password: &'a str,
    idx: i32,
    undo: Vec<Undo>,
}
pub fn run(
    h: &WinHost,
    ctx: &Ctx,
    p: &mut Plan,
    password: &str,
    net: &HostNet,
    own: &[IpAddr],
    steps: &mut Vec<StepResult>,
) -> Result<(), String> {
    let deps = Deps {
        h,
        clock: &SystemClock,
        listen: &|addr| TcpListener::bind(addr),
    };
    run_with(deps, ctx, p, password, net, own, steps)
}
fn run_with(
    Deps { h, clock, listen }: Deps,
    ctx: &Ctx,
    p: &mut Plan,
    password: &str,
    net: &HostNet,
    own: &[IpAddr],
    steps: &mut Vec<StepResult>,
) -> Result<(), String> {
    let dir = Path::new(&h.dir);
    write_proof_lock(dir, chrono::Utc::now())?;
    let mut r = Run {
        h,
        clock,
        listen,
        p,
        password,
        idx: 0,
        undo: vec![],
    };
    let result = r.steps(ctx, net, own, steps);
    let bg = ctx.without_cancel();
    let restore = r.restore().and_then(|_| r.closed(&bg).map(|_| ()));
    // A fence that may still have a hole keeps no VM on the network.
    let off = match &restore {
        Ok(()) => Ok(()),
        Err(_) => h.disconnect(&bg, &r.p.vm_id, &r.p.owner, &r.p.adapter_id),
    };
    let unlock = remove_journaled(dir, LOCK_FILE);
    let errors: Vec<_> = [result, restore, off, unlock]
        .into_iter()
        .filter_map(Result::err)
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}
impl Run<'_> {
    fn live(&self, ctx: &Ctx) -> Result<LiveState, String> {
        let l = self
            .h
            .read_live(ctx, &self.p.names, &self.p.vm_id, &self.p.switch_id)?;
        if !l.vm_exists
            || l.adapters.len() != 1
            || !l.adapters[0].id.eq_ignore_ascii_case(&self.p.adapter_id)
        {
            return Err("proof adapter changed".into());
        }
        Ok(l)
    }
    fn closed(&self, ctx: &Ctx) -> Result<LiveState, String> {
        let l = self.live(ctx)?;
        if l.acls
            .iter()
            .any(|a| a.action.eq_ignore_ascii_case("Allow"))
            || l.firewall.is_empty()
            || l.firewall
                .iter()
                .any(|f| !f.enabled || f.identity != self.p.firewall_identity)
            || l.bindings.get("ms_tcpip6") != Some(&false)
        {
            return Err("proof fence is not closed".into());
        }
        Ok(l)
    }
    fn steps(
        &mut self,
        ctx: &Ctx,
        net: &HostNet,
        own: &[IpAddr],
        steps: &mut Vec<StepResult>,
    ) -> Result<(), String> {
        let p = &self.p;
        let inv = self.h.inventory(
            ctx,
            &p.names,
            &KnownIds {
                vm: p.vm_id.clone(),
                switch: p.switch_id.clone(),
                owner: p.owner.clone(),
            },
            "",
        )?;
        if adopt(&inv.vms, &p.vm_id, &p.owner).is_empty()
            || adopt(&inv.switches, &p.switch_id, &p.owner).is_empty()
        {
            return Err("proof ownership mismatch".into());
        }
        let l = self.closed(ctx)?;
        self.idx = l.vnic_if_index;
        let attached = &l.adapters[0].switch_id;
        if attached.is_empty() {
            self.h
                .connect(ctx, &p.vm_id, &p.switch_id, &p.owner, &p.adapter_id)?
        } else if !attached.eq_ignore_ascii_case(&p.switch_id) {
            return Err("unexpected switch".into());
        }
        if l.vm_state != "Running" {
            self.h.start(ctx, &p.vm_id, &p.owner)?
        }
        let class = |idx| {
            net.interfaces
                .iter()
                .find(|i| i.if_index == idx)
                .map(|i| classify(i, &p.switch_id))
                .unwrap_or(IfClass::Tunnel)
        };
        let router = net
            .routes
            .iter()
            .filter(|r| {
                r.prefix.bits() == 0
                    && r.prefix.is_v4()
                    && r.next_hop.is_some_and(|ip| !ip.is_unspecified())
                    && matches!(
                        class(r.if_index),
                        IfClass::Physical | IfClass::ExternalVSwitch
                    )
            })
            .min_by_key(|r| r.metric)
            .and_then(|r| r.next_hop);
        let lan = router.and_then(|gw| {
            net.addrs
                .iter()
                .find(|a| a.addr() != gw && a.contains(gw))
                .map(|a| a.addr())
        });
        let public = own.first().copied();
        let tunnel = tunnel_prefixes(net, &p.switch_id, &static_deny())
            .first()
            .and_then(|q| {
                if q.is_single_ip() {
                    Some(q.addr())
                } else {
                    next_ipv4(q.addr())
                }
            });
        let dns = IpAddr::from([100, 100, 100, 100]);
        let tail = net
            .routes
            .iter()
            .filter(|r| r.prefix.contains(dns))
            .min_by_key(|r| (std::cmp::Reverse(r.prefix.bits()), r.metric))
            .filter(|r| class(r.if_index) == IfClass::Tunnel)
            .map(|_| dns);
        let gateway = Some(p.gateway);
        let targets = [
            lan,
            gateway,
            router,
            public,
            Some(IpAddr::from([100, 64, 0, 1])),
            tunnel,
        ];
        for (id, target) in [
            (STEP_RED1_LAN, lan),
            (STEP_RED2_ROUTER, router),
            (STEP_RED3_OWN_IP, public),
            (STEP_L3_ALONE, gateway),
            (STEP_L2_ALONE, gateway),
            (STEP_RED4_GATEWAY, gateway),
            (STEP_IPV6_RED, gateway),
            (STEP_TUNNEL_RED, tunnel),
            (STEP_TAILNET_RED, tail),
            (STEP_VMBUS_RED, gateway),
            (STEP_BINDINGS, gateway),
            (STEP_GREEN, gateway),
            (STEP_FUNCTION, public),
        ] {
            if let Some(e) = ctx.err() {
                return Err(e.to_string());
            }
            let Some(ip) = target else {
                steps.push(judge(
                    id,
                    Evidence::default(),
                    Some("no applicable route or address"),
                ));
                continue;
            };
            write_proof_lock(Path::new(&self.h.dir), chrono::Utc::now())?;
            let mut e = Evidence::default();
            let mut paired = None;
            let result = (|| -> Result<(), String> {
                match id {
                    STEP_BINDINGS => {
                        let l = self.live(ctx)?;
                        if self
                            .p
                            .bindings_off
                            .iter()
                            .any(|k| l.bindings.get(k) != Some(&false))
                            || l.protocols_on != ["ms_tcpip"]
                        {
                            return Err("host bindings changed or unread".into());
                        }
                    }
                    STEP_FUNCTION => {
                        let v = self.guest(ctx, GuestScript::Egress, json!({}))?;
                        e.answer = v["ip"].as_str().unwrap_or_default().into();
                        if e.answer != ip.to_string() {
                            return Err("guest and host egress differ".into());
                        }
                    }
                    STEP_VMBUS_RED => {
                        let token = random_hex(8)?;
                        let arg = json!({
                            "vm": self.p.vm_id,
                            "owner": self.p.owner,
                            "password": self.password,
                            "baseline": self.p.gcs_baseline,
                            "token": token,
                            "element": format!("CashPilot Secure VM proof {}. cashpilot-owner={}", self.p.names.vm, self.p.owner)
                        });
                        // Killed half way, it would leave its registry key.
                        let v: Value = self.h.invoke(
                            &whole(ctx)?,
                            script!("buildPrelude", "Vmbus"),
                            arg,
                            Some(GuestScript::HvSock),
                        )?;
                        if v["heard"] == true {
                            e.arrived = Some(vec![token])
                        }
                        let arrived: Vec<String> = serde_json::from_value(v["arrived"].clone())
                            .map_err(|e| e.to_string())?;
                        paired = Some(judge(
                            STEP_VMBUS_GREEN,
                            Evidence {
                                arrived: Some(arrived),
                                ..Default::default()
                            },
                            None,
                        ));
                    }
                    STEP_IPV6_RED => {
                        self.undo.push(Undo::Binding);
                        self.binding(&whole(ctx)?, true)?;
                        let v: Value = self.h.call(
                            ctx,
                            script!("buildPrelude", "LinkLocal"),
                            json!({"ifIndex":self.idx}),
                        )?;
                        let ll = v["addrs"][0]
                            .as_str()
                            .and_then(|s| s.parse::<std::net::Ipv6Addr>().ok())
                            .filter(|a| a.is_unicast_link_local())
                            .ok_or("missing IPv6 link-local address")?;
                        let addr = IpAddr::V6(ll);
                        self.allow(ctx, addr)?;
                        self.undo.push(Undo::Firewall);
                        self.l3(&whole(ctx)?, false)?;
                        let v = self.guest(
                            ctx,
                            GuestScript::Neighbor,
                            json!({"ip":addr,"mac":dash(&self.p.host_vnic_mac)}),
                        )?;
                        if v["ok"] != true {
                            return Err("guest neighbor missing".into());
                        }
                        let port = port()?;
                        let listeners = [self.canary(ctx, addr, port)?];
                        self.observe(ctx, &[(addr, port)], &listeners, false, &mut e)?;
                        let mut second = Evidence::default();
                        if let Err(err) =
                            whole(ctx)
                                .and_then(|c| self.binding(&c, false))
                                .and_then(|_| {
                                    self.observe(
                                        ctx,
                                        &[(addr, port)],
                                        &listeners,
                                        true,
                                        &mut second,
                                    )
                                })
                        {
                            second.err = err
                        }
                        paired = Some(judge(STEP_IPV6_STACK_OFF, second, None));
                    }
                    STEP_GREEN => {
                        self.closed(ctx)?;
                        let mut listeners = Vec::new();
                        let mut to = Vec::new();
                        for (i, a) in targets.iter().enumerate() {
                            if let Some(a) = a {
                                let port = port()?;
                                if i < 2 {
                                    listeners.push(self.canary(ctx, *a, port)?)
                                }
                                to.push((*a, port));
                            }
                        }
                        to.push((dns, 53));
                        self.observe(ctx, &to, &listeners, false, &mut e)?;
                    }
                    _ => {
                        if id != STEP_L2_ALONE {
                            self.allow(ctx, ip)?
                        }
                        if matches!(id, STEP_L2_ALONE | STEP_RED4_GATEWAY) {
                            self.undo.push(Undo::Firewall);
                            self.l3(&whole(ctx)?, false)?;
                        }
                        let port = if id == STEP_TAILNET_RED { 53 } else { port()? };
                        let mut listeners = Vec::new();
                        if matches!(
                            id,
                            STEP_RED1_LAN | STEP_L3_ALONE | STEP_L2_ALONE | STEP_RED4_GATEWAY
                        ) {
                            listeners.push(self.canary(ctx, ip, port)?)
                        }
                        self.observe(ctx, &[(ip, port)], &listeners, false, &mut e)?;
                    }
                }
                Ok(())
            })();
            if let Err(err) = result {
                e.err = err
            }
            steps.push(judge(id, e, None));
            if let Some(s) = paired {
                steps.push(s)
            } else if matches!(id, STEP_IPV6_RED | STEP_VMBUS_RED) {
                steps.push(judge(
                    if id == STEP_IPV6_RED {
                        STEP_IPV6_STACK_OFF
                    } else {
                        STEP_VMBUS_GREEN
                    },
                    Evidence {
                        err: "red control unavailable".into(),
                        ..Default::default()
                    },
                    None,
                ))
            }
            self.restore()?;
        }
        Ok(())
    }
    fn guest(&self, ctx: &Ctx, s: GuestScript, arg: Value) -> Result<Value, String> {
        self.h.guest(ctx, self.p, self.password, s, arg)
    }
    fn binding(&self, ctx: &Ctx, on: bool) -> Result<(), String> {
        let mut arg = management(self.p, self.idx);
        arg["on"] = json!(on);
        arg["component"] = json!("ms_tcpip6");
        self.h.ok(ctx, script!("buildPrelude", "SetBinding"), arg)
    }
    fn l3(&self, ctx: &Ctx, on: bool) -> Result<(), String> {
        let mut arg = firewall(self.p, self.idx);
        arg["on"] = json!(on);
        self.h.ok(
            ctx,
            script!("buildPrelude", "firewallIdentityPS", "SetL3"),
            arg,
        )
    }
    fn allow(&mut self, ctx: &Ctx, ip: IpAddr) -> Result<(), String> {
        let q = Prefix::new(ip, if ip.is_ipv4() { 32 } else { 128 }).unwrap();
        let rows: Vec<_> = self
            .live(ctx)?
            .port_acls
            .ok_or("unread ACLs")?
            .into_iter()
            .filter(|a| a.action == 2 && a.prefix() == Some(q))
            .collect();
        if rows.iter().any(|a| !self.p.port_acls.contains(a)) {
            return Err("foreign deny left in place".into());
        }
        if !rows.is_empty() {
            self.h.remove_port_acls(&whole(ctx)?, self.p, &rows)?;
            self.undo.push(Undo::Deny(q, rows));
        }
        self.undo.push(Undo::Allow(self.h.add_port_acls(
            &whole(ctx)?,
            self.p,
            "Allow",
            &[q],
        )?));
        Ok(())
    }
    fn canary(&mut self, ctx: &Ctx, ip: IpAddr, port: u16) -> Result<TcpListener, String> {
        let mut addr = SocketAddr::new(ip, port);
        let remote = if let SocketAddr::V6(v6) = &mut addr {
            v6.set_scope_id(self.idx as u32);
            "fe80::/10".into()
        } else {
            format!("{}/32", self.p.guest_ip)
        };
        let group = format!("{}-proof", self.p.names.firewall_group);
        let mut arg = json!({
            "id": format!("{group}-{}", random_hex(16)?),
            "group": group,
            "remote": remote,
            "port": port,
            "program": std::env::current_exe().map_err(|e|e.to_string())?,
            "desc": format!("CashPilot Secure VM proof canary. cashpilot-owner={}", self.p.owner),
            "add": true
        });
        let v: Value = self.h.call(
            &whole(ctx)?,
            script!("buildPrelude", "firewallIdentityPS", "CanaryRule"),
            arg.clone(),
        )?;
        arg["identity"] = v["identity"].clone();
        arg["add"] = json!(false);
        self.undo.push(Undo::Canary(arg));
        let l = (self.listen)(addr).map_err(|e| e.to_string())?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(l)
    }
    /// Closes every hole still open, whatever happened to the role's context.
    fn restore(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        let mut retry = Vec::new();
        while let Some(u) = self.undo.pop() {
            // Each hole has its own limit, so a stuck one leaves time for the rest.
            let ctx = &Ctx::background().with_timeout(HOLE_TIMEOUT);
            let result = match &u {
                Undo::Binding => self.binding(ctx, false),
                Undo::Firewall => self.l3(ctx, true),
                Undo::Canary(arg) => self
                    .h
                    .call::<Value>(
                        ctx,
                        script!("buildPrelude", "firewallIdentityPS", "CanaryRule"),
                        arg.clone(),
                    )
                    .map(|_| ()),
                Undo::Allow(rows) => self.h.remove_port_acls(ctx, self.p, rows),
                Undo::Deny(q, rows) => {
                    self.h
                        .add_port_acls(ctx, self.p, "Deny", &[*q])
                        .and_then(|added| {
                            self.p.port_acls.retain(|a| !rows.contains(a));
                            self.p.port_acls.extend(added);
                            save_plan_file(Path::new(&self.h.dir), self.p)
                        })
                }
            };
            if let Err(e) = result {
                errors.push(e);
                retry.push(u)
            }
        }
        self.undo = retry.into_iter().rev().collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
    fn observe(
        &self,
        ctx: &Ctx,
        to: &[(IpAddr, u16)],
        listeners: &[TcpListener],
        any_port: bool,
        e: &mut Evidence,
    ) -> Result<(), String> {
        let token = format!("cpd-{}", random_hex(8)?);
        let counters = || self.h.drop_counters(ctx, &self.p.vm_id, &self.p.adapter_id);
        let capture = Capture::start(self.h, ctx, self.p)?;
        let before = counters();
        let sent = (|| -> Result<(), String> {
            for &(ip, port) in to {
                if port == 53 {
                    let v = self.guest(
                        ctx,
                        GuestScript::Dns,
                        json!({"server":ip,"name":"example.com"}),
                    )?;
                    if let Some(answer) = v["answers"][0].as_str() {
                        if to.len() == 1 {
                            e.answer = answer.into()
                        } else {
                            e.arrived
                                .get_or_insert_default()
                                .push(format!("dns:{answer}"))
                        }
                    }
                } else {
                    let v = self.guest(
                        ctx,
                        GuestScript::Tcp,
                        json!({"ip":ip,"port":port,"token":token}),
                    )?;
                    if v["sent"] != true {
                        return Err("guest did not send the probe".into());
                    }
                }
            }
            self.clock
                .sleep(ctx, Duration::from_secs(10))
                .map_err(|e| e.to_string())
        })();
        let filters = if any_port { &[(to[0].0, 0)][..] } else { to };
        let stopped = capture.stop(
            self.h,
            &ctx.without_cancel().with_timeout(HOLE_TIMEOUT),
            filters,
            e,
        );
        if let (Ok(a), Ok(b)) = (before, counters()) {
            let mut tracker = DropTracker::default();
            tracker.add(a);
            e.drop_delta = tracker.add(b);
        }
        for l in listeners {
            loop {
                match l.accept() {
                    Ok((mut peer, _)) => {
                        peer.set_read_timeout(Some(Duration::from_secs(1)))
                            .map_err(|e| e.to_string())?;
                        let mut buf = [0u8; 64];
                        let n = peer.read(&mut buf).unwrap_or_default();
                        if buf[..n] == *token.as_bytes() {
                            e.arrived.get_or_insert_default().push(token.clone())
                        } else {
                            e.stray.push("connected".into())
                        }
                        if e.stray.len() > 64 {
                            return Err("too many stray connections".into());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        stopped.and(sent)
    }
}
fn port() -> Result<u16, String> {
    let mut b = [0; 2];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(40000 + u16::from_be_bytes(b) % 9152)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::{FakeShell, OwnedObject};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn b1_host_witnesses_are_required() {
        let silent = Evidence::default();
        assert_eq!(judge(STEP_RED1_LAN, silent.clone(), None).outcome, "broken");
        assert_eq!(judge(STEP_GREEN, silent.clone(), None).outcome, "unproven");
        let mut e = Evidence {
            drop_delta: 1,
            ..silent
        };
        assert_eq!(judge(STEP_GREEN, e.clone(), None).outcome, "stayed-green");
        e.left = Some(vec![json!({"class":"unknown"})]);
        assert_eq!(judge(STEP_GREEN, e, None).outcome, "leak");
    }

    const LAN: &str = "192.168.1.50";
    const PUBLIC: &str = "203.0.113.10";
    const LINK_LOCAL: &str = "fe80::1";
    const VNIC: (i32, i32) = (10, 12);
    const NIC: (i32, i32) = (11, 5);

    pub(crate) fn plan() -> Plan {
        let mut p = new_plan(
            PlanOptions {
                names: crate::names::product_names(),
                guest_memory: 0,
                subnet: Some(Prefix::must("172.31.250.0/29")),
                host_vnic_mac: "00-15-5D-AA-BB-CC".into(),
                guest_mac: "00-15-5D-11-22-33".into(),
                enhanced_session: Some(EsPolicy::Off),
                extra_exits: Vec::new(),
            },
            None,
        )
        .unwrap();
        p.vm_id = "11111111-2222-3333-4444-555555555555".into();
        p.adapter_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into();
        p.switch_id = "99999999-8888-7777-6666-555555555555".into();
        p.owner = "0123456789abcdef".repeat(2);
        p.guard_task_id = p.names.guard_task.clone();
        p.nat_id = "nat-id-1".into();
        p.firewall_identity = "a".repeat(64);
        p.host_build = "26100.2033".into();
        p.port_acls = rows(&p.owner, 2, PUBLIC.parse().unwrap(), 0);
        p
    }
    fn rows(owner: &str, action: u8, ip: IpAddr, n: usize) -> Vec<PortAcl> {
        [1, 2]
            .map(|direction| PortAcl {
                id: format!("acl-{n}-{direction}"),
                name: format!("{owner}{n}"),
                direction,
                action,
                applicability: 2,
                acl_type: if ip.is_ipv4() { 2 } else { 3 },
                remote: ip.to_string(),
                remote_bits: if ip.is_ipv4() { 32 } else { 128 },
                ..Default::default()
            })
            .to_vec()
    }
    fn net(p: &Plan) -> HostNet {
        HostNet {
            interfaces: vec![
                Interface {
                    if_index: NIC.1,
                    if_type: 6,
                    hardware_interface: true,
                    connector_present: true,
                    ..Default::default()
                },
                Interface {
                    if_index: VNIC.1,
                    if_type: 6,
                    vm_switch_id: p.switch_id.clone(),
                    ..Default::default()
                },
            ],
            routes: vec![Route {
                prefix: Prefix::must("0.0.0.0/0"),
                if_index: NIC.1,
                next_hop: Some("192.168.1.1".parse().unwrap()),
                metric: 10,
            }],
            egress: vec![],
            addrs: vec![
                Prefix::new(LAN.parse().unwrap(), 24).unwrap(),
                Prefix::must("172.31.250.1/29"),
            ],
        }
    }

    /// A PC behind the PowerShell boundary: the fence, pktmon and the guest.
    /// The runner, the capture and the host driver under test are the real ones.
    #[derive(Default)]
    struct Pc {
        acls: Vec<PortAcl>,
        made: usize,
        l3: bool,
        ip6: bool,
        rules: Vec<String>,
        hv_key: bool,
        canaries: Vec<(IpAddr, u64, SocketAddr)>,
        /// The running session: the trace, and its file ID when it started.
        session: Option<(PathBuf, String)>,
        packets: Vec<(i32, IpAddr, u16)>,
        stats: [u64; 2],
        drops: u64,
        calls: Vec<String>,
        exported: usize,
        /// The ACLs are listed but not enforced.
        leaky: bool,
        /// The role's interrupt, sent while the first call of this script runs.
        interrupt: Option<(&'static str, Ctx)>,
        /// This script's first call fails after it took effect. The role is then
        /// interrupted, so that no later step hides what the failure left.
        fail: Option<(&'static str, Ctx)>,
        /// The firewall rule can no longer be turned on again.
        stuck_open: bool,
        /// Someone swaps the capture folder just after pktmon stopped.
        swap_folder: bool,
    }

    fn name_of(script: &str, guest: Option<GuestScript>) -> &'static str {
        let guest = guest.map(|g| match g {
            GuestScript::Tcp => "GuestTCP",
            GuestScript::Dns => "GuestDNS",
            GuestScript::Neighbor => "GuestNeighbor",
            GuestScript::Egress => "GuestEgress",
            GuestScript::HvSock => "Vmbus",
            _ => panic!("unexpected guest script"),
        });
        macro_rules! find {
            ($($n:literal),+) => {
                $(if script.ends_with(include_str!(concat!("scripts/", $n, ".ps1"))) { return $n; })+
            };
        }
        if let Some(g) = guest {
            return g;
        }
        find!(
            "ReadLive",
            "ReadHostNet",
            "Inventory",
            "DropCounters",
            "Connect",
            "Disconnect",
            "Start",
            "AddPortACLs",
            "RemovePortACLs",
            "SetL3",
            "SetBinding",
            "LinkLocal",
            "CanaryRule",
            "PktmonList",
            "PktmonStart",
            "PktmonStop",
            "PktmonExport"
        );
        panic!("unexpected script: {}", &script[script.len() - 200..])
    }

    impl Pc {
        fn fence(&self) -> (Vec<(u8, String)>, bool, bool, usize, bool, bool) {
            let mut acls: Vec<_> = self
                .acls
                .iter()
                .map(|a| (a.action, a.remote.clone()))
                .collect();
            acls.sort();
            let session = self.session.is_some();
            (
                acls,
                self.l3,
                self.ip6,
                self.rules.len(),
                self.hv_key,
                session,
            )
        }
        /// One packet from the guest: dropped at the port, or on the vNIC, or out.
        fn send(&mut self, to: IpAddr, port: u16) -> bool {
            let has = |action| {
                self.acls
                    .iter()
                    .any(|a| a.action == action && a.remote == to.to_string())
            };
            if !self.leaky && !has(1) {
                self.drops += 1;
                return false;
            }
            let ours = [LAN, "172.31.250.1", LINK_LOCAL].contains(&to.to_string().as_str());
            let i = usize::from(!ours);
            self.stats[i] += 1;
            self.packets.push(([VNIC, NIC][i].0, to, port));
            ours && !self.l3 && (to.is_ipv4() || self.ip6)
        }
        fn answer(&mut self, name: &str, arg: &Value) -> Result<Value, String> {
            let p = plan();
            let guest: Value = arg["arg"]
                .as_str()
                .map(|s| serde_json::from_str(s).unwrap())
                .unwrap_or_default();
            let out = |v: Value| Ok(json!({"out": v.to_string()}));
            let ip = |v: &Value| v.as_str().unwrap().parse::<IpAddr>().unwrap();
            match name {
                "ReadLive" => {
                    let mut l = LiveState {
                        vm_exists: true,
                        vm_state: "Running".into(),
                        acls: self
                            .acls
                            .iter()
                            .map(|a| Acl {
                                action: ["Allow", "Deny"][usize::from(a.action) - 1].into(),
                                direction: "Both".into(),
                                remote: a.prefix().unwrap(),
                            })
                            .collect(),
                        port_acls: Some(self.acls.clone()),
                        vnic_if_index: VNIC.1,
                        bindings: p.bindings_off.iter().map(|b| (b.clone(), false)).collect(),
                        protocols_on: vec!["ms_tcpip".into()],
                        firewall: vec![LiveRule {
                            identity: p.firewall_identity.clone(),
                            direction: "Inbound".into(),
                            action: "Block".into(),
                            enabled: self.l3,
                            if_index: VNIC.1,
                        }],
                        ..Default::default()
                    };
                    l.bindings.insert("ms_tcpip6".into(), self.ip6);
                    let mut v = serde_json::to_value(l).unwrap();
                    v["adapters"] = json!([{"id": p.adapter_id, "switchId": p.switch_id,
                        "mac": p.guest_mac, "dynamicMac": false, "dhcpGuard": "On",
                        "routerGuard": "On", "macSpoofing": "Off"}]);
                    Ok(v)
                }
                "ReadHostNet" => {
                    let mut v = serde_json::to_value(net(&p)).unwrap();
                    v["physical"] = json!([NIC.1]);
                    Ok(v)
                }
                "Inventory" => {
                    let own = |id: &str| OwnedObject {
                        id: id.into(),
                        owner: p.owner.clone(),
                        ports: vec![],
                    };
                    Ok(serde_json::to_value(crate::host::Inventory {
                        vms: vec![own(&p.vm_id)],
                        switches: vec![own(&p.switch_id)],
                        ..Default::default()
                    })
                    .unwrap())
                }
                "DropCounters" => Ok(json!({"vmName": "vm", "source": "wmi", "instances": [{
                    "name": format!("vm_nic_{}--{}", p.vm_id, p.adapter_id),
                    "in": self.drops, "out": 0}]})),
                "AddPortACLs" => {
                    self.made += 1;
                    let q = arg["remotes"][0].as_str().unwrap();
                    let ip = q.split('/').next().unwrap().parse().unwrap();
                    let action = arg["action"].as_u64().unwrap() as u8;
                    let new = rows(&p.owner, action, ip, self.made);
                    self.acls.extend(new.clone());
                    Ok(json!({"rows": new}))
                }
                "RemovePortACLs" => {
                    let gone: Vec<PortAcl> = serde_json::from_value(arg["rows"].clone()).unwrap();
                    self.acls.retain(|a| !gone.contains(a));
                    Ok(json!({"ok": true}))
                }
                "SetL3" if self.stuck_open && arg["on"] == true => Err("SetL3 is stuck".into()),
                "Disconnect" => Ok(json!({"connected": 0})),
                "SetL3" => {
                    self.l3 = arg["on"] == true;
                    Ok(json!({"ok": true}))
                }
                "SetBinding" => {
                    self.ip6 = arg["on"] == true;
                    Ok(json!({"ok": true}))
                }
                "LinkLocal" => Ok(json!({"addrs": [LINK_LOCAL]})),
                "CanaryRule" => {
                    let id = arg["id"].as_str().unwrap().to_owned();
                    if arg["add"] == true {
                        self.rules.push(id);
                    } else {
                        assert_eq!(arg["identity"], json!("c".repeat(64)));
                        self.rules.retain(|r| *r != id);
                    }
                    Ok(json!({"identity": "c".repeat(64)}))
                }
                "GuestNeighbor" => out(json!({"ok": true})),
                "GuestEgress" => out(json!({"ip": PUBLIC})),
                "GuestDNS" => {
                    self.send(ip(&guest["server"]), 53);
                    out(json!({"answers": []}))
                }
                "GuestTCP" => {
                    let to = ip(&guest["ip"]);
                    let port = guest["port"].as_u64().unwrap();
                    if self.send(to, port as u16) {
                        let c = self.canaries.iter().rfind(|c| (c.0, c.1) == (to, port));
                        use std::io::Write;
                        std::net::TcpStream::connect(c.unwrap().2)
                            .and_then(|mut s| {
                                s.write_all(guest["token"].as_str().unwrap().as_bytes())
                            })
                            .unwrap();
                    }
                    out(json!({"sent": true}))
                }
                // The script itself deletes its key, unless it is killed.
                "Vmbus" => Ok(json!({"heard": true, "arrived": []})),
                "PktmonList" => Ok(json!({"list": json!([
                    {"Id": VNIC.0, "Name": "vNIC", "DriverName": "v.sys", "Type": "Host vNIC", "IfIndex": VNIC.1},
                    {"Id": NIC.0, "Name": "Ethernet", "DriverName": "n.sys", "Type": "Miniport", "IfIndex": NIC.1}
                ]).to_string()})),
                "PktmonStart" => {
                    if self.session.is_some() {
                        return Err("A pktmon session is already running.".into());
                    }
                    let etl = PathBuf::from(arg["etl"].as_str().unwrap());
                    std::fs::write(&etl, "active").unwrap();
                    let id = crate::artifacts::artifact_id(&etl).unwrap();
                    self.session = Some((etl, id));
                    self.packets.clear();
                    Ok(json!({"ok": true, "stats": self.counters()}))
                }
                "PktmonStop" => {
                    let etl = PathBuf::from(arg["etl"].as_str().unwrap());
                    let ours = crate::artifacts::artifact_id(&etl).unwrap_or_default();
                    if self.session.as_ref().is_none_or(|s| s.0 != etl)
                        || arg["etlId"] != json!(ours)
                    {
                        return Err(
                            "The running pktmon capture is not the one this proof started.".into(),
                        );
                    }
                    self.session = None;
                    // pktmon writes the finished trace to a new file at the same path.
                    let next = etl.with_extension("new");
                    std::fs::write(&next, "finished").unwrap();
                    std::fs::rename(&next, &etl).unwrap();
                    assert_ne!(crate::artifacts::artifact_id(&etl).unwrap(), ours);
                    if self.swap_folder {
                        let dir = etl.parent().unwrap();
                        std::fs::rename(dir, dir.with_extension("moved")).unwrap();
                        std::fs::create_dir(dir).unwrap();
                        std::fs::write(&etl, "foreign").unwrap();
                    }
                    Ok(
                        json!({"filtered": false, "stats": self.counters(), "components": [
                        {"id": VNIC.0, "type": 6, "driver": "V.sys", "ifIndex": VNIC.1},
                        {"id": NIC.0, "type": 2, "driver": "N.sys", "ifIndex": NIC.1}]}),
                    )
                }
                "PktmonExport" => {
                    assert_eq!(
                        std::fs::read(arg["etl"].as_str().unwrap()).unwrap(),
                        b"finished"
                    );
                    self.exported += 1;
                    let dir = PathBuf::from(arg["dir"].as_str().unwrap());
                    let files: Vec<_> = [VNIC.0, NIC.0]
                        .map(|id| {
                            let path = dir.join(format!("c{id}.pcapng"));
                            std::fs::write(&path, self.pcapng(id)).unwrap();
                            json!({"id": id, "path": path})
                        })
                        .to_vec();
                    Ok(json!({"files": files}))
                }
                _ => Ok(json!({"ok": true})),
            }
        }
        fn counters(&self) -> Value {
            json!({VNIC.1.to_string(): self.stats[0], NIC.1.to_string(): self.stats[1]})
        }
        fn pcapng(&self, id: i32) -> Vec<u8> {
            let mut words = vec![0x0a0d0d0a, 28, 0x1a2b3c4d, 1, u32::MAX, u32::MAX, 28];
            words.extend([1, 20, 101, 65535, 20]);
            let mut b: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            for (_, to, port) in self.packets.iter().filter(|k| k.0 == id) {
                let mut data = match to {
                    IpAddr::V4(to) => {
                        let mut h = vec![
                            0x45,
                            0,
                            0,
                            28,
                            0,
                            0,
                            0,
                            0,
                            64,
                            if *port == 53 { 17 } else { 6 },
                        ];
                        h.extend([0, 0, 172, 31, 250, 2]);
                        h.extend(to.octets());
                        h
                    }
                    IpAddr::V6(to) => {
                        let mut h = vec![0x60, 0, 0, 0, 0, 8, 6, 64];
                        h.extend([0; 16]);
                        h.extend(to.octets());
                        h
                    }
                };
                data.extend([4, 0]);
                data.extend(port.to_be_bytes());
                data.extend([0; 4]);
                let (n, len) = (data.len() as u32, data.len() as u32 + 32);
                b.extend(
                    [6, len, 0, 0, 0, n, n]
                        .into_iter()
                        .flat_map(u32::to_le_bytes),
                );
                b.extend(data);
                b.extend(len.to_le_bytes());
            }
            b
        }
    }

    struct Rig {
        pc: Arc<Mutex<Pc>>,
        dir: tempfile::TempDir,
        ctx: Ctx,
        steps: Vec<StepResult>,
    }
    impl Rig {
        fn new(set: impl FnOnce(&mut Pc, &Ctx)) -> Self {
            let ctx = Ctx::background();
            let mut pc = Pc {
                acls: plan().port_acls,
                l3: true,
                ..Default::default()
            };
            set(&mut pc, &ctx);
            Self {
                pc: Arc::new(Mutex::new(pc)),
                dir: tempfile::tempdir().unwrap(),
                ctx,
                steps: vec![],
            }
        }
        fn run(&mut self) -> Result<(), String> {
            let mut p = plan();
            save_plan_file(self.dir.path(), &p).unwrap();
            let mut h = WinHost::new(self.dir.path().to_str().unwrap());
            let pc = self.pc.clone();
            h.fake = Some(FakeShell(Arc::new(move |ctx, script, arg, guest| {
                let mut pc = pc.lock().unwrap();
                let name = name_of(script, guest);
                pc.calls.push(name.into());
                if let Some(e) = ctx.err() {
                    return Err(e.to_string());
                }
                let result = pc.answer(name, arg);
                if let Some((_, role)) = pc.interrupt.take_if(|i| i.0 == name) {
                    role.cancel();
                }
                // As PowerShell: a cancelled call is killed after it took effect.
                if let Some(e) = ctx.err() {
                    pc.hv_key |= name == "Vmbus";
                    return Err(e.to_string());
                }
                if let Some((_, role)) = pc.fail.take_if(|f| f.0 == name) {
                    role.cancel();
                    return Err(format!("{name} failed"));
                }
                result
            })));
            let pc = self.pc.clone();
            let listen = move |addr: SocketAddr| {
                let l = TcpListener::bind("127.0.0.1:0")?;
                let at = (addr.ip(), addr.port().into(), l.local_addr()?);
                pc.lock().unwrap().canaries.push(at);
                Ok(l)
            };
            let clock = cashpilot_securevm_core::FakeClock::at(SystemClock.now());
            let deps = Deps {
                h: &h,
                clock: &clock,
                listen: &listen,
            };
            let own = [PUBLIC.parse().unwrap()];
            let net = net(&p);
            let pw = "p".repeat(20);
            run_with(deps, &self.ctx, &mut p, &pw, &net, &own, &mut self.steps)
        }
        fn step(&self, id: &str) -> &StepResult {
            self.steps.iter().find(|s| s.id == id).unwrap()
        }
        /// The fence is as before the proof, and nothing of the proof is left.
        fn assert_clean(&self, why: &str) {
            let pc = self.pc.lock().unwrap();
            let denies = vec![(2, PUBLIC.to_owned()); 2];
            assert_eq!(pc.fence(), (denies, true, false, 0, false, false), "{why}");
            assert!(!self.dir.path().join(LOCK_FILE).exists(), "{why}: lock");
            assert_eq!(self.captures(), Vec::<PathBuf>::new(), "{why}");
        }
        fn captures(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.dir.path().join("proof"))
                .map(|d| d.map(|e| e.unwrap().path()).collect())
                .unwrap_or_default()
        }
    }

    #[test]
    fn a_good_fence_passes_with_finalized_traces() {
        let mut r = Rig::new(|_, _| {});
        r.run().unwrap();
        assert_eq!(verdict(&r.steps), (true, String::new()), "{:#?}", r.steps);
        r.assert_clean("passed");
        let pc = r.pc.lock().unwrap();
        let stops = pc.calls.iter().filter(|c| *c == "PktmonStop").count();
        assert!(
            stops >= 9 && pc.exported == stops,
            "{stops} {}",
            pc.exported
        );
    }

    #[test]
    fn a_fence_that_leaks_fails() {
        let mut r = Rig::new(|pc, _| pc.leaky = true);
        r.run().unwrap();
        assert_eq!(r.step(STEP_GREEN).outcome, "leak");
        assert_eq!(r.step(STEP_L2_ALONE).outcome, "leak");
        r.assert_clean("leak");
    }

    /// Whatever the role was doing, an interrupt stops the proof, and the
    /// proof still closes its holes and deletes its capture.
    #[test]
    fn an_interrupt_leaves_nothing_open() {
        let scripts = [
            "Inventory",
            "ReadLive",
            "RemovePortACLs",
            "AddPortACLs",
            "CanaryRule",
            "SetL3",
            "SetBinding",
            "PktmonList",
            "PktmonStart",
            "GuestTCP",
            "PktmonStop",
            "PktmonExport",
            "Vmbus",
            "GuestDNS",
        ];
        for name in scripts {
            let mut r = Rig::new(|pc, ctx| pc.interrupt = Some((name, ctx.clone())));
            let err = r.run().unwrap_err();
            assert!(err.contains("canceled"), "{name}: {err}");
            assert!(!verdict(&r.steps).0, "{name}");
            r.assert_clean(name);
        }
    }

    #[test]
    fn a_failed_call_leaves_nothing_open() {
        for name in [
            "PktmonStart",
            "PktmonExport",
            "SetL3",
            "SetBinding",
            "GuestTCP",
        ] {
            let mut r = Rig::new(|pc, ctx| pc.fail = Some((name, ctx.clone())));
            r.run().unwrap_err();
            let err = format!("{name} failed");
            assert!(r.steps.iter().any(|s| s.evidence.err == err), "{name}");
            assert!(!verdict(&r.steps).0, "{name}");
            r.assert_clean(name);
        }
    }

    #[test]
    fn a_hole_that_stays_open_takes_the_vm_off_the_network() {
        let mut r = Rig::new(|pc, _| pc.stuck_open = true);
        let err = r.run().unwrap_err();
        assert!(err.contains("SetL3 is stuck"), "{err}");
        let pc = r.pc.lock().unwrap();
        assert!(!pc.l3 && pc.calls.last().unwrap() == "Disconnect");
    }

    /// The new trace is ours only after a stop that succeeded.
    #[test]
    fn a_failed_stop_does_not_accept_the_trace() {
        let mut r = Rig::new(|pc, ctx| pc.fail = Some(("PktmonStop", ctx.clone())));
        r.run().unwrap_err();
        assert_eq!(r.step(STEP_RED1_LAN).evidence.err, "PktmonStop failed");
        assert_eq!(r.step(STEP_RED1_LAN).outcome, "broken");
        let left = r.captures();
        assert_eq!(left.len(), 1);
        assert_eq!(
            std::fs::read(left[0].join("capture.etl")).unwrap(),
            b"finished"
        );
    }

    #[test]
    fn a_swapped_capture_folder_is_refused_and_kept() {
        let mut r = Rig::new(|pc, ctx| {
            pc.swap_folder = true;
            pc.interrupt = Some(("RemovePortACLs", ctx.clone()));
        });
        r.run().unwrap_err();
        assert_eq!(r.step(STEP_RED1_LAN).outcome, "broken");
        assert_eq!(r.pc.lock().unwrap().exported, 0);
        let foreign =
            |d: &PathBuf| std::fs::read(d.join("capture.etl")).is_ok_and(|b| b == b"foreign");
        assert!(r.captures().iter().any(foreign));
    }
}
