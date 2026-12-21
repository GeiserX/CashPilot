//! The installation self-test. Only host evidence can establish isolation.
use crate::{
    artifacts::remove_journaled,
    build::{random_hex, save_plan_file},
    capture::Capture,
    guard::write_proof_lock,
    host::{
        Builder, Guarder, GuestScript, KnownIds, Reader, WinHost, adopt, dash, firewall,
        management, script,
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
struct Run<'a> {
    h: &'a WinHost,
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
    let dir = Path::new(&h.dir);
    write_proof_lock(dir, chrono::Utc::now())?;
    let mut r = Run {
        h,
        p,
        password,
        idx: 0,
        undo: vec![],
    };
    let result = r.steps(ctx, net, own, steps);
    let bg = ctx.without_cancel().with_timeout(Duration::from_secs(120));
    let restore = r.restore(&bg).and_then(|_| r.closed(&bg).map(|_| ()));
    let unlock = remove_journaled(dir, LOCK_FILE);
    let errors: Vec<_> = [result, restore, unlock]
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
                        let v: Value = self.h.invoke(
                            ctx,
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
                        self.binding(ctx, true)?;
                        self.undo.push(Undo::Binding);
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
                        self.l3(ctx, false)?;
                        self.undo.push(Undo::Firewall);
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
                        if let Err(err) = self.binding(ctx, false).and_then(|_| {
                            self.observe(ctx, &[(addr, port)], &listeners, true, &mut second)
                        }) {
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
                            self.l3(ctx, false)?;
                            self.undo.push(Undo::Firewall);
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
            self.restore(&ctx.without_cancel().with_timeout(Duration::from_secs(120)))?;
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
            self.h.remove_port_acls(ctx, self.p, &rows)?;
            self.undo.push(Undo::Deny(q, rows));
        }
        self.undo.push(Undo::Allow(self.h.add_port_acls(
            ctx,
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
            ctx,
            script!("buildPrelude", "firewallIdentityPS", "CanaryRule"),
            arg.clone(),
        )?;
        arg["identity"] = v["identity"].clone();
        arg["add"] = json!(false);
        self.undo.push(Undo::Canary(arg));
        let l = TcpListener::bind(addr).map_err(|e| e.to_string())?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(l)
    }
    fn restore(&mut self, ctx: &Ctx) -> Result<(), String> {
        let mut errors = Vec::new();
        let mut retry = Vec::new();
        while let Some(u) = self.undo.pop() {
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
            SystemClock
                .sleep(ctx, Duration::from_secs(10))
                .map_err(|e| e.to_string())
        })();
        let filters = if any_port { &[(to[0].0, 0)][..] } else { to };
        let stopped = capture.stop(
            self.h,
            &ctx.without_cancel().with_timeout(Duration::from_secs(120)),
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
