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

/// How to put one change back. Each one is safe when the change never happened.
enum Undo {
    Allow(Vec<PortAcl>),
    /// The Allow rows of ours that were not among these row IDs before.
    NewAllow(Prefix, Vec<String>),
    /// The removed Deny rows, and the row IDs before.
    Deny(Prefix, Vec<PortAcl>, Vec<String>),
    Firewall,
    Binding,
    Canary(Value),
    Vmbus(Value),
}
/// A change, noted before the script that makes it runs.
struct Hole {
    undo: Undo,
    /// The script confirmed the change, so nothing of it is still to come.
    answered: bool,
}
/// Windows can finish a change shortly after the script that asked for it was
/// stopped. After this wait the proof looks for it again.
const SETTLE: Duration = Duration::from_secs(10);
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
    undo: Vec<Hole>,
    /// Put back once, though their scripts gave no answer.
    recheck: Vec<Hole>,
    /// Nobody knows what a change left, so the proof goes no further.
    unresolved: bool,
    /// The VM is off the network because of that.
    off: bool,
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
        recheck: vec![],
        unresolved: false,
        off: false,
    };
    let result = r.steps(ctx, net, own, steps);
    let bg = ctx.without_cancel();
    let cut = |p: &Plan| h.disconnect(&bg, &p.vm_id, &p.owner, &p.adapter_id);
    let restore = match r.restore() {
        Ok(()) if !r.unresolved => Ok(()),
        _ => r.settle(),
    };
    let restore = restore.and_then(|_| r.closed(&bg).map(|_| ()));
    let off = restore.as_ref().map_or_else(|_| cut(r.p), |_| Ok(()));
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
            || l.port_acls
                .as_ref()
                .is_none_or(|live| self.p.port_acls.iter().any(|a| !live.contains(a)))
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
                        let mut service = random_hex(16)?;
                        for at in [20, 16, 12, 8] {
                            service.insert(at, '-');
                        }
                        let element = format!(
                            "CashPilot Secure VM proof {}. cashpilot-owner={}",
                            self.p.names.vm, self.p.owner
                        );
                        let arg = json!({
                            "service": service,
                            "vm": self.p.vm_id,
                            "owner": self.p.owner,
                            "password": self.password,
                            "baseline": self.p.gcs_baseline,
                            "token": token,
                            "element": element
                        });
                        // The script withdraws its registration, unless it is stopped half way.
                        let ctx = &whole(ctx)?;
                        self.opening(Undo::Vmbus(
                            json!({"service": service, "element": element, "remove": true}),
                        ));
                        let v: Value = self.h.invoke(
                            ctx,
                            script!("buildPrelude", "Vmbus"),
                            arg,
                            Some(GuestScript::HvSock),
                        )?;
                        self.undo.pop();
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
                        let all = whole(ctx)?;
                        self.opening(Undo::Binding);
                        self.binding(&all, true)?;
                        self.opened(Undo::Binding);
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
                        self.l3_off(ctx)?;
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
                        let closed = whole(ctx).and_then(|c| self.binding(&c, false));
                        if closed.is_err() {
                            for h in &mut self.undo {
                                h.answered &= !matches!(h.undo, Undo::Binding);
                            }
                        }
                        let to = [(addr, port)];
                        if let Err(err) = closed
                            .and_then(|_| self.observe(ctx, &to, &listeners, true, &mut second))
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
                            self.l3_off(ctx)?;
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
            if self.unresolved {
                // The step has failed, and it says why.
                return ctx.err().map_or(Ok(()), |e| Err(e.to_string()));
            }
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
    /// Notes a change before its script runs, because the script can take
    /// effect and still fail, run out of time or lose its answer.
    fn opening(&mut self, undo: Undo) {
        self.undo.push(Hole {
            undo,
            answered: false,
        });
    }
    /// Replaces that note once the script has confirmed the change.
    fn opened(&mut self, undo: Undo) {
        self.undo.pop();
        self.undo.push(Hole {
            undo,
            answered: true,
        });
    }
    fn l3_off(&mut self, ctx: &Ctx) -> Result<(), String> {
        let ctx = whole(ctx)?;
        self.opening(Undo::Firewall);
        self.l3(&ctx, false)?;
        self.opened(Undo::Firewall);
        Ok(())
    }
    fn port_acls(&self, ctx: &Ctx) -> Result<Vec<PortAcl>, String> {
        Ok(self.live(ctx)?.port_acls.ok_or("unread ACLs")?)
    }
    /// Our own rows for `q` that this run added after `before` was read.
    fn added(&self, live: &[PortAcl], action: u8, q: Prefix, before: &[String]) -> Vec<PortAcl> {
        live.iter()
            .filter(|a| {
                a.action == action
                    && a.prefix() == Some(q)
                    && a.name.starts_with(&self.p.owner)
                    && !before.contains(&a.id)
            })
            .cloned()
            .collect()
    }
    fn allow(&mut self, ctx: &Ctx, ip: IpAddr) -> Result<(), String> {
        let q = Prefix::new(ip, if ip.is_ipv4() { 32 } else { 128 }).unwrap();
        let live = self.port_acls(ctx)?;
        let before: Vec<_> = live.iter().map(|a| a.id.clone()).collect();
        let rows: Vec<_> = live
            .into_iter()
            .filter(|a| a.action == 2 && a.prefix() == Some(q))
            .collect();
        if rows.iter().any(|a| !self.p.port_acls.contains(a)) {
            return Err("foreign deny left in place".into());
        }
        if !rows.is_empty() {
            let ctx = whole(ctx)?;
            self.opening(Undo::Deny(q, rows.clone(), before.clone()));
            self.h.remove_port_acls(&ctx, self.p, &rows)?;
            self.opened(Undo::Deny(q, rows, before.clone()));
        }
        let ctx = whole(ctx)?;
        self.opening(Undo::NewAllow(q, before));
        let rows = self.h.add_port_acls(&ctx, self.p, "Allow", &[q])?;
        self.opened(Undo::Allow(rows));
        Ok(())
    }
    /// Leaves one Deny row per direction for `q`, and the plan with those rows.
    fn deny_again(
        &mut self,
        ctx: &Ctx,
        q: Prefix,
        rows: &[PortAcl],
        before: &[String],
    ) -> Result<(), String> {
        let live = self.port_acls(ctx)?;
        let mut added = self.added(&live, 2, q, before);
        let mut keep: Vec<_> = rows.iter().filter(|a| live.contains(a)).cloned().collect();
        let sides = |rows: &[PortAcl]| rows.iter().fold(0, |d, a| d | a.direction);
        if sides(&keep) | sides(&added) != 3 {
            added.extend(self.h.add_port_acls(ctx, self.p, "Deny", &[q])?);
        }
        let mut surplus = Vec::new();
        for a in &added {
            if sides(&keep) & a.direction == 0 {
                keep.push(a.clone())
            } else {
                surplus.push(a.clone())
            }
        }
        if !surplus.is_empty() {
            self.h.remove_port_acls(ctx, self.p, &surplus)?;
        }
        self.p
            .port_acls
            .retain(|a| !rows.contains(a) && !added.contains(a));
        self.p.port_acls.extend(keep);
        save_plan_file(Path::new(&self.h.dir), self.p)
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
        let ctx = whole(ctx)?;
        // Until the rule's identity is known, its random name tells it apart.
        let mut undo = arg.clone();
        undo["add"] = json!(false);
        undo["unanswered"] = json!(true);
        self.opening(Undo::Canary(undo));
        let v: Value = self.h.call(
            &ctx,
            script!("buildPrelude", "firewallIdentityPS", "CanaryRule"),
            arg.clone(),
        )?;
        let identity = v["identity"].as_str().filter(|s| !s.is_empty());
        arg["identity"] = json!(identity.ok_or("the canary rule has no identity")?);
        arg["add"] = json!(false);
        self.opened(Undo::Canary(arg));
        let l = (self.listen)(addr).map_err(|e| e.to_string())?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(l)
    }
    /// A fence that may have a hole keeps no VM on the network, not even while
    /// the proof waits or tries again to close it.
    fn take_off(&mut self) {
        self.unresolved = true;
        if !self.off {
            let p = &self.p;
            let ctx = Ctx::background();
            let cut = self.h.disconnect(&ctx, &p.vm_id, &p.owner, &p.adapter_id);
            self.off = cut.is_ok();
        }
    }
    /// Closes every hole still open, whatever happened to the role's context.
    fn restore(&mut self) -> Result<(), String> {
        if self.undo.iter().any(|h| !h.answered) {
            self.take_off();
        }
        let mut errors = Vec::new();
        let mut retry = Vec::new();
        while let Some(mut hole) = self.undo.pop() {
            // Each hole has its own limit, so a stuck one leaves time for the rest.
            let ctx = &Ctx::background().with_timeout(HOLE_TIMEOUT);
            let result = match &hole.undo {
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
                Undo::NewAllow(q, before) => self.port_acls(ctx).and_then(|live| {
                    let rows = self.added(&live, 1, *q, before);
                    if rows.is_empty() {
                        return Ok(());
                    }
                    self.h.remove_port_acls(ctx, self.p, &rows)
                }),
                Undo::Deny(q, rows, before) => self.deny_again(ctx, *q, rows, before),
                Undo::Vmbus(arg) => self
                    .h
                    .ok(ctx, script!("buildPrelude", "Vmbus"), arg.clone()),
            };
            if let Err(e) = result {
                self.take_off();
                errors.push(e);
                hole.answered = false;
                retry.push(hole)
            } else if !hole.answered {
                self.recheck.push(hole)
            }
        }
        self.undo = retry.into_iter().rev().collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
    /// The last look at every change whose script gave no answer.
    fn settle(&mut self) -> Result<(), String> {
        self.clock
            .sleep(&Ctx::background(), SETTLE)
            .map_err(|e| e.to_string())?;
        self.undo.extend(self.recheck.drain(..).rev());
        // Hyper-V refuses a Deny beside an Allow, so the Allow rows go first.
        self.undo
            .sort_by_key(|h| matches!(h.undo, Undo::Allow(_) | Undo::NewAllow(..)));
        self.restore()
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
        // No other program asks for this name. It fits in what pktmon logs of a packet.
        let own_name = format!("{token}.example.com");
        let counters = || self.h.drop_counters(ctx, &self.p.vm_id, &self.p.adapter_id);
        let capture = Capture::start(self.h, ctx, self.p)?;
        let before = counters();
        let sent = (|| -> Result<(), String> {
            for &(ip, port) in to {
                if port == 53 {
                    let ask = |name: &str| {
                        self.guest(ctx, GuestScript::Dns, json!({"server":ip,"name":name}))
                    };
                    // The first query is for the capture. It has no answer to wait for: only
                    // the second name exists, and its answer is a witness of its own.
                    ask(&own_name)?;
                    let v = ask("example.com")?;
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
        let mut stop = || {
            let ctx = ctx.without_cancel().with_timeout(HOLE_TIMEOUT);
            capture.stop(self.h, &ctx, filters, &own_name, e)
        };
        // A failed stop can leave the session running, so it is asked once more.
        // The step has failed either way.
        let stopped = stop().inspect_err(|_| {
            let _ = stop();
        });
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
    use cashpilot_securevm_core::WallTime;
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

    /// A Deny row here is not in the plan.
    const OTHER: &str = "198.51.100.7";
    const LAN: &str = "192.168.1.50";
    const PUBLIC: &str = "203.0.113.10";
    const LINK_LOCAL: &str = "fe80::1";
    /// [`LAN`], this PC's own address.
    const HOST: [u8; 4] = [192, 168, 1, 50];
    const TAILNET_DNS: [u8; 4] = [100, 100, 100, 100];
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
        /// The registered hv_sock services.
        services: Vec<String>,
        canaries: Vec<(IpAddr, u64, SocketAddr)>,
        /// The running session: the trace, and its file ID when it started.
        session: Option<(PathBuf, String)>,
        packets: Vec<Seen>,
        /// This PC asks the tailnet's DNS for this name whenever the guest asks.
        host_asks: Option<&'static str>,
        /// Port 53 is not fenced, and what leaves has this PC's address.
        dns_leaks: bool,
        /// What the guest asks for never leaves it.
        dns_lost: bool,
        /// This PC has a route to the tailnet.
        tailnet: bool,
        /// Nobody can read the trace's file ID while pktmon writes it.
        #[cfg(unix)]
        hidden_trace: bool,
        /// This journal cannot be written any more after this script.
        #[cfg(unix)]
        unwritable: Option<(&'static str, PathBuf)>,
        /// Pktmon stops, and then its metadata cannot be read.
        unread_trace: bool,
        stats: [u64; 2],
        drops: u64,
        calls: Vec<String>,
        exported: usize,
        /// The ACLs are listed but not enforced.
        leaky: bool,
        /// The role's interrupt, sent while the first call of this script runs.
        interrupt: Option<(&'static str, Ctx)>,
        /// One call of a script fails. The role is then interrupted, so that no
        /// later step hides what the failure left.
        fail: Option<Fault>,
        /// A change that takes effect after its script ended.
        late: Option<(WallTime, &'static str, Value)>,
        /// Someone else's row appears while the proof adds its own.
        stranger: bool,
        /// The running script will not reach its own cleanup.
        killed: bool,
        /// The firewall rule can no longer be turned on again.
        stuck_open: bool,
        /// Someone swaps the capture folder just after pktmon stopped.
        swap_folder: bool,
        on_network: bool,
        /// Whether the VM was on the network when a late change took effect.
        late_reached: Option<bool>,
    }

    /// A packet as pktmon saw it on one NIC, and the name it asks for.
    struct Seen {
        nic: i32,
        src: [u8; 4],
        to: IpAddr,
        port: u16,
        name: String,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Effect {
        None,
        /// Only the first row of a pair.
        Half,
        Whole,
        /// All of it, a few seconds after the script ended.
        Late,
    }
    struct Fault {
        script: &'static str,
        /// How many calls of the script go well first.
        skip: usize,
        effect: Effect,
        role: Ctx,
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
            "PktmonExport",
            "Vmbus"
        );
        panic!("unexpected script: {}", &script[script.len() - 200..])
    }

    impl Pc {
        /// What was there before the proof, ours and not ours.
        fn before(p: &Plan) -> Self {
            let mut acls = p.port_acls.clone();
            acls.extend(rows(&p.owner, 2, OTHER.parse().unwrap(), 100));
            Self {
                acls,
                l3: true,
                on_network: true,
                rules: vec!["an older canary".into()],
                services: vec!["an older service".into()],
                ..Default::default()
            }
        }
        #[allow(clippy::type_complexity)]
        fn fence(&self) -> (Vec<(u8, String, u8)>, [bool; 3], Vec<String>, Vec<String>) {
            let mut acls: Vec<_> = self
                .acls
                .iter()
                .map(|a| (a.action, a.remote.clone(), a.direction))
                .collect();
            acls.sort();
            let on = [self.l3, self.ip6, self.session.is_some()];
            (acls, on, self.rules.clone(), self.services.clone())
        }
        /// One packet from the guest: dropped at the port, or on the vNIC, or out.
        fn send(&mut self, to: IpAddr, port: u16, name: &str) -> bool {
            let has = |action| {
                self.acls
                    .iter()
                    .any(|a| a.action == action && a.remote == to.to_string())
            };
            let nat = self.dns_leaks && port == 53;
            if !self.leaky && !nat && !has(1) {
                self.drops += 1;
                return false;
            }
            let ours = [LAN, "172.31.250.1", LINK_LOCAL].contains(&to.to_string().as_str());
            let i = usize::from(!ours);
            self.stats[i] += 1;
            self.packets.push(Seen {
                nic: [VNIC, NIC][i].0,
                src: if nat { HOST } else { [172, 31, 250, 2] },
                to,
                port,
                name: name.into(),
            });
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
                    // As Hyper-V, at one prefix.
                    if self
                        .acls
                        .iter()
                        .any(|a| a.action != action && a.remote == ip.to_string())
                    {
                        return Err("Allow and Deny at the same prefix".into());
                    }
                    self.acls.extend(new.clone());
                    if std::mem::take(&mut self.stranger) {
                        self.acls.extend(rows(&"f".repeat(32), action, ip, 200));
                    }
                    Ok(json!({"rows": new}))
                }
                "RemovePortACLs" => {
                    let gone: Vec<PortAcl> = serde_json::from_value(arg["rows"].clone()).unwrap();
                    self.acls.retain(|a| !gone.contains(a));
                    Ok(json!({"ok": true}))
                }
                "SetL3" if self.stuck_open && arg["on"] == true => Err("SetL3 is stuck".into()),
                "Disconnect" => {
                    self.on_network = false;
                    Ok(json!({"connected": 0}))
                }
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
                        let known = arg["identity"] == json!("c".repeat(64));
                        assert!(known || arg["unanswered"] == true);
                        self.rules.retain(|r| *r != id);
                    }
                    Ok(json!({"identity": "c".repeat(64)}))
                }
                "GuestNeighbor" => out(json!({"ok": true})),
                "GuestEgress" => out(json!({"ip": PUBLIC})),
                "GuestDNS" => {
                    if !self.dns_lost {
                        self.send(ip(&guest["server"]), 53, guest["name"].as_str().unwrap());
                    }
                    if let Some(name) = self.host_asks {
                        self.stats[1] += 1;
                        self.packets.push(Seen {
                            nic: NIC.0,
                            src: HOST,
                            to: TAILNET_DNS.into(),
                            port: 53,
                            name: name.into(),
                        });
                    }
                    out(json!({"answers": []}))
                }
                "GuestTCP" => {
                    let to = ip(&guest["ip"]);
                    let port = guest["port"].as_u64().unwrap();
                    if self.send(to, port as u16, "") {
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
                "Vmbus" => {
                    let id = arg["service"].as_str().unwrap();
                    assert!(is_valid_guid(id), "{id}");
                    if arg["remove"] == true {
                        self.services.retain(|s| s != id);
                        return Ok(json!({"ok": true}));
                    }
                    if self.killed {
                        self.services.push(id.into());
                    }
                    Ok(json!({"heard": true, "arrived": []}))
                }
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
                    #[cfg(unix)]
                    if self.hidden_trace {
                        use std::os::unix::fs::PermissionsExt;
                        let dir = etl.parent().unwrap();
                        std::fs::set_permissions(dir, PermissionsExt::from_mode(0o000)).unwrap();
                    }
                    self.session = Some((etl, id));
                    self.packets.clear();
                    Ok(json!({"ok": true, "stats": self.counters()}))
                }
                "PktmonStop" => {
                    let etl = PathBuf::from(arg["etl"].as_str().unwrap());
                    let known = arg["etlId"] != "";
                    if self.session.as_ref().is_none_or(|s| s.0 != etl)
                        || (known && arg["etlId"] != json!(self.session.as_ref().unwrap().1))
                    {
                        return Err(
                            "The running pktmon capture is not the one this proof started.".into(),
                        );
                    }
                    let ours = self.session.take().unwrap().1;
                    #[cfg(unix)]
                    if self.hidden_trace {
                        use std::os::unix::fs::PermissionsExt;
                        let dir = etl.parent().unwrap();
                        std::fs::set_permissions(dir, PermissionsExt::from_mode(0o700)).unwrap();
                    }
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
                    if self.unread_trace {
                        return Ok(json!({"filtered": true, "stats": {}, "components": [],
                            "problem": "reading the capture: no events"}));
                    }
                    Ok(
                        json!({"filtered": false, "stats": self.counters(), "problem": "", "components": [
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
            for p in self.packets.iter().filter(|p| p.nic == id) {
                let (to, port) = (&p.to, &p.port);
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
                        h.extend([0, 0]);
                        h.extend(p.src);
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
                if !p.name.is_empty() {
                    data.extend([0; 12]);
                    for label in p.name.split('.') {
                        data.push(label.len() as u8);
                        data.extend(label.bytes());
                    }
                    data.extend([0, 0, 1, 0, 1]);
                }
                while data.len() % 4 != 0 {
                    data.push(0);
                }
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
            let mut pc = Pc::before(&plan());
            set(&mut pc, &ctx);
            Self {
                pc: Arc::new(Mutex::new(pc)),
                dir: crate::artifacts::test_dir(),
                ctx,
                steps: vec![],
            }
        }
        fn run(&mut self) -> Result<(), String> {
            let mut p = plan();
            save_plan_file(self.dir.path(), &p).unwrap();
            let mut h = WinHost::new(self.dir.path().to_str().unwrap());
            let pc = self.pc.clone();
            let clock = Arc::new(cashpilot_securevm_core::FakeClock::at(SystemClock.now()));
            let time = clock.clone();
            h.fake = Some(FakeShell(Arc::new(move |ctx, script, arg, guest| {
                let mut pc = pc.lock().unwrap();
                let name = name_of(script, guest);
                pc.calls.push(name.into());
                if let Some(e) = ctx.err() {
                    return Err(e.to_string());
                }
                if let Some((_, name, arg)) = pc.late.take_if(|l| time.now() >= l.0) {
                    pc.late_reached = Some(pc.on_network);
                    let _ = pc.answer(name, &arg);
                }
                let fault = pc.fail.take_if(|f| {
                    let now = f.script == name && f.skip == 0;
                    f.skip -= usize::from(f.script == name && !now);
                    now
                });
                if let Some(f) = fault {
                    f.role.cancel();
                    pc.killed = true;
                    match f.effect {
                        Effect::None => {}
                        Effect::Half => {
                            let old = pc.acls.clone();
                            pc.answer(name, arg)?;
                            // The change of the second row is taken back.
                            let new = std::mem::take(&mut pc.acls);
                            let gone: Vec<_> =
                                old.iter().filter(|a| !new.contains(a)).skip(1).collect();
                            let more = new.iter().filter(|a| !old.contains(a)).take(1);
                            let same = new.iter().filter(|a| old.contains(a));
                            pc.acls = same.chain(gone).chain(more).cloned().collect();
                        }
                        Effect::Whole => {
                            pc.answer(name, arg)?;
                        }
                        Effect::Late => {
                            let at = time.now() + chrono::Duration::seconds(5);
                            pc.late = Some((at, name, arg.clone()));
                        }
                    }
                    pc.killed = false;
                    return Err(format!("{name} failed"));
                }
                // As PowerShell: a cancelled call is killed after it took effect.
                let interrupt = pc.interrupt.take_if(|i| i.0 == name);
                if let Some((_, role)) = &interrupt {
                    role.cancel();
                }
                pc.killed = ctx.err().is_some();
                let result = pc.answer(name, arg);
                pc.killed = false;
                #[cfg(unix)]
                if let Some((_, journal)) = pc.unwritable.take_if(|u| u.0 == name) {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(journal, PermissionsExt::from_mode(0o400)).unwrap();
                }
                match ctx.err() {
                    Some(e) => Err(e.to_string()),
                    None => result,
                }
            })));
            let pc = self.pc.clone();
            let listen = move |addr: SocketAddr| {
                let l = TcpListener::bind("127.0.0.1:0")?;
                let at = (addr.ip(), addr.port().into(), l.local_addr()?);
                pc.lock().unwrap().canaries.push(at);
                Ok(l)
            };
            let deps = Deps {
                h: &h,
                clock: &*clock,
                listen: &listen,
            };
            let own = [PUBLIC.parse().unwrap()];
            let mut net = net(&p);
            if self.pc.lock().unwrap().tailnet {
                net.routes.push(Route {
                    prefix: Prefix::new(TAILNET_DNS.into(), 32).unwrap(),
                    if_index: 77,
                    next_hop: None,
                    metric: 5,
                });
            }
            let pw = "p".repeat(20);
            run_with(deps, &self.ctx, &mut p, &pw, &net, &own, &mut self.steps)
        }
        fn step(&self, id: &str) -> &StepResult {
            self.steps.iter().find(|s| s.id == id).unwrap()
        }
        /// The fence is as before the proof, and nothing of the proof is left.
        fn assert_clean(&self, why: &str) {
            let mut pc = self.pc.lock().unwrap();
            // Whatever is still to come changes nothing any more.
            if let Some((_, name, arg)) = pc.late.take() {
                let _ = pc.answer(name, &arg);
            }
            assert_eq!(pc.fence(), Pc::before(&plan()).fence(), "{why}");
            // The plan records the rows that are there now, once each.
            let raw = std::fs::read(self.dir.path().join(PLAN_FILE)).unwrap();
            let recorded = load_plan(&raw).unwrap().port_acls;
            assert_eq!(recorded.len(), 2, "{why}");
            assert!(recorded.iter().all(|a| pc.acls.contains(a)), "{why}");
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

    /// This PC's own queries go to the same server and port as the probe, and
    /// behind the NAT both have this PC's address.
    #[test]
    fn a_query_of_this_pc_is_not_the_guests() {
        let host = Some("login.tailscale.com");
        let mut r = Rig::new(|pc, _| pc.host_asks = host);
        r.run().unwrap();
        assert_eq!(r.step(STEP_GREEN).outcome, "stayed-green");
        assert_eq!(verdict(&r.steps), (true, String::new()));
        // The guest's own is found among them, whoever its source says it is.
        let mut r = Rig::new(|pc, _| (pc.host_asks, pc.dns_leaks) = (host, true));
        r.run().unwrap();
        assert_eq!(r.step(STEP_GREEN).outcome, "leak");
        // The red control needs the guest's query, and this PC's is none.
        for (lost, want) in [(false, "went-red"), (true, "broken")] {
            let mut r = Rig::new(|pc, _| {
                (pc.host_asks, pc.tailnet, pc.dns_lost) = (host, true, lost);
            });
            r.run().unwrap();
            assert_eq!(r.step(STEP_TAILNET_RED).outcome, want, "lost: {lost}");
        }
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

    fn failing(script: &'static str, skip: usize, effect: Effect) -> Rig {
        Rig::new(|pc, ctx| {
            pc.fail = Some(Fault {
                script,
                skip,
                effect,
                role: ctx.clone(),
            })
        })
    }
    /// A change that failed, in a step or while it was put back, takes the VM off
    /// the network before anything else is tried, also when nobody stops the role.
    #[test]
    fn an_unresolved_change_takes_the_vm_off_first() {
        let scripts = [
            "AddPortACLs",
            "RemovePortACLs",
            "CanaryRule",
            "SetL3",
            "SetBinding",
            "Vmbus",
        ];
        std::thread::scope(|s| {
            for script in scripts {
                for effect in [Effect::None, Effect::Late] {
                    s.spawn(move || {
                        for skip in 0.. {
                            let mut r = failing(script, skip, effect);
                            // The role itself goes on.
                            r.ctx = Ctx::background();
                            let result = r.run();
                            let why = format!("{script} {effect:?}, call {skip}");
                            let pc = r.pc.lock().unwrap();
                            if pc.fail.is_some() {
                                assert!(skip > 0 && result.is_ok(), "{why}: {result:?}");
                                assert!(pc.on_network, "{why}: a good proof cut the VM off");
                                return;
                            }
                            assert!(!verdict(&r.steps).0, "{why}");
                            let calls = |name: &str| {
                                let at = pc.calls.iter().enumerate();
                                at.filter(|c| c.1 == name).map(|c| c.0).collect::<Vec<_>>()
                            };
                            let next = calls(script)[skip] + 1;
                            assert_eq!(pc.calls[next], "Disconnect", "{why}");
                            assert!(!pc.on_network, "{why}");
                            assert_ne!(pc.late_reached, Some(true), "{why}");
                            let more = pc.calls[next..].iter();
                            assert!(
                                !more
                                    .clone()
                                    .any(|c| c.starts_with("Guest") || c == "PktmonStart"),
                                "{why}: the proof went on"
                            );
                            drop(pc);
                            r.assert_clean(&why);
                        }
                    });
                }
            }
        });
    }
    /// Fails every call of a script in turn, those that put things back included.
    fn fail_each(script: &'static str, effect: Effect) {
        for skip in 0.. {
            let mut r = failing(script, skip, effect);
            let result = r.run();
            let why = format!("{script} {effect:?}, call {skip}");
            if r.pc.lock().unwrap().fail.is_some() {
                assert!(skip > 0 && result.is_ok(), "{why}: {result:?}");
                return;
            }
            assert!(result.is_err(), "{why}");
            assert!(!verdict(&r.steps).0, "{why}");
            r.assert_clean(&why);
        }
    }

    #[test]
    fn a_hole_that_stays_open_takes_the_vm_off_the_network() {
        let mut r = Rig::new(|pc, _| pc.stuck_open = true);
        let err = r.run().unwrap_err();
        assert!(err.contains("SetL3 is stuck"), "{err}");
        let pc = r.pc.lock().unwrap();
        assert!(!pc.l3 && pc.calls.last().unwrap() == "Disconnect");
        // It was off already while the proof tried once more to close the hole.
        let first = pc.calls.iter().position(|c| c == "Disconnect").unwrap();
        assert!(pc.calls[first..].contains(&"SetL3".to_owned()));
    }
    #[test]
    fn failed_acl_calls_leave_the_rows_as_they_were() {
        std::thread::scope(|s| {
            for script in ["AddPortACLs", "RemovePortACLs"] {
                for effect in [Effect::None, Effect::Half, Effect::Whole, Effect::Late] {
                    s.spawn(move || fail_each(script, effect));
                }
            }
        });
    }
    #[test]
    fn failed_host_calls_leave_the_host_as_it_was() {
        std::thread::scope(|s| {
            for script in ["CanaryRule", "SetL3", "SetBinding"] {
                for effect in [Effect::None, Effect::Whole, Effect::Late] {
                    s.spawn(move || fail_each(script, effect));
                }
            }
            for effect in [Effect::None, Effect::Whole] {
                s.spawn(move || fail_each("Vmbus", effect));
            }
        });
    }
    #[test]
    fn a_failed_capture_or_guest_leaves_nothing_open() {
        for (script, effect) in [
            ("PktmonStart", Effect::None),
            ("PktmonStart", Effect::Whole),
            ("PktmonStop", Effect::None),
            ("PktmonExport", Effect::Whole),
            ("GuestTCP", Effect::Whole),
        ] {
            let mut r = failing(script, 0, effect);
            r.run().unwrap_err();
            let err = format!("{script} failed");
            assert!(r.steps.iter().any(|s| s.evidence.err == err), "{script}");
            assert!(!verdict(&r.steps).0, "{script}");
            r.assert_clean(&format!("{script} {effect:?}"));
        }
    }
    #[test]
    fn a_lost_deny_is_not_a_closed_fence() {
        let mut r = Rig::new(|pc, _| pc.acls.retain(|a| a.remote != PUBLIC));
        assert!(r.run().unwrap_err().contains("not closed"));
        assert!(r.steps.is_empty());
    }
    #[test]
    fn a_strangers_row_is_never_touched() {
        let mut r = failing("AddPortACLs", 0, Effect::Whole);
        r.pc.lock().unwrap().stranger = true;
        // Its Allow keeps the fence open, which the proof reports.
        assert!(r.run().unwrap_err().contains("not closed"));
        let pc = r.pc.lock().unwrap();
        let allows: Vec<_> = pc.acls.iter().filter(|a| a.action == 1).collect();
        assert_eq!(allows.len(), 2);
        assert!(allows.iter().all(|a| a.name.starts_with("ffff")));
    }

    /// The new trace is ours only after a stop that succeeded.
    #[test]
    fn a_failed_stop_does_not_accept_the_trace() {
        let mut r = failing("PktmonStop", 0, Effect::Whole);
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

    #[cfg(unix)]
    #[test]
    fn a_capture_whose_trace_cannot_be_identified_is_stopped() {
        let mut r = Rig::new(|pc, _| pc.hidden_trace = true);
        r.run().unwrap();
        let pc = r.pc.lock().unwrap();
        assert!(pc.session.is_none(), "pktmon still runs");
        let count = |name: &str| pc.calls.iter().filter(|c| *c == name).count();
        assert!(count("PktmonStart") > 1 && pc.exported == 0);
        drop(pc);
        assert_eq!(r.step(STEP_RED1_LAN).outcome, "broken");
        assert!(!verdict(&r.steps).0);
        r.assert_clean("hidden trace");
    }

    /// Whatever the capture makes goes in the call that could not record it.
    #[cfg(unix)]
    #[test]
    fn a_capture_without_its_record_leaves_no_file() {
        use std::os::unix::fs::PermissionsExt;
        for script in ["PktmonList", "PktmonStop"] {
            let mut r = Rig::new(|_, _| {});
            let journal = r.dir.path().join(crate::ARTIFACT_LOG_NAME);
            r.pc.lock().unwrap().unwritable = Some((script, journal.clone()));
            let _ = r.run();
            let pc = r.pc.lock().unwrap();
            assert!(pc.unwritable.is_none() && pc.session.is_none(), "{script}");
            assert_eq!(r.captures(), Vec::<PathBuf>::new(), "{script}");
            let proof = r.dir.path().join("proof");
            assert_eq!(proof.exists(), script == "PktmonStop", "{script}");
            std::fs::set_permissions(journal, PermissionsExt::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn a_stopped_capture_that_cannot_be_read_is_deleted() {
        let mut r = Rig::new(|pc, _| pc.unread_trace = true);
        r.run().unwrap();
        let step = r.step(STEP_RED1_LAN);
        assert_eq!(step.outcome, "broken");
        assert!(
            step.evidence.err.contains("no events"),
            "{}",
            step.evidence.err
        );
        assert!(!verdict(&r.steps).0);
        r.assert_clean("unread trace");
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
