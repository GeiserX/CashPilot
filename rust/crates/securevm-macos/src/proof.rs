//! The fence proof (`internal/macvm/proof.go`). The canary sockets and the
//! packet captures sit behind [`ProofNet`]; the real ones are in
//! `crate::real`.

use crate::bridge::{Bridge, Prefix4, default_route};
use crate::daemon::{Daemon, Live};
use crate::host::{Canary, MacHost, NetIf, Peer};
use crate::names::{DENY_FILE, DESIRED_FILE, PROOF_FILE, VERDICT_FILE, tart_exe};
use crate::pf::{Hole, parse_deny, rule_counters};
use crate::start::{AGENT_WAIT, StartOptions};
use crate::status::*;
use cashpilot_securevm_core::types::{
    BROKEN, HELD, KIND_CHECK, KIND_FUNCTION, KIND_GREEN, KIND_RED, LEAK, NOT_PROVEN, Proof,
    ProofStep, STAYED_GREEN, WENT_RED,
};
use cashpilot_securevm_core::{Ctx, GoTime, read_json, write_json};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

/// proof.go:28
const PROOF_WAIT: Duration = Duration::from_secs(3);
/// proof.go:403 `tokenLen`.
pub const TOKEN_LEN: usize = 4 + 16;
/// proof.go:132
pub const MAX_LABELS: usize = 256;
/// proof.go:518
const RED_TRIES: usize = 3;
/// How often a closed check sends its probes. One lost packet must not pass
/// for a closed fence.
const GREEN_ROUNDS: usize = 2;
/// How long the guest may take for one round of probes. The start of the packet
/// capture and `PROOF_WAIT` do not count.
const PROBE_LIMIT: Duration = Duration::from_secs(80);
/// How long a whole proof may take before it ends without a green verdict. The
/// app takes the guard for silent after `PROOF_LIMIT`. A normal cut and a normal
/// stop fit in the rest. A VM that refuses to stop can take longer: the app then
/// reports the fence as unknown (`guardStale`) while the cleanup goes on.
///
/// A slow but healthy proof stays below it: 9 rounds of 80 s with 3 s of waiting
/// and 10 s for each capture are 14 min, and two boots with 5 min for the guest
/// agent are 10 min.
pub(crate) const PROOF_TIME: Duration = Duration::from_secs(26 * 60);

/// proof.go:31 `Target`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub label: String,
    pub addr: IpAddr,
    pub zone: String,
    pub canary: bool,
    pub iface: String,
}

impl Target {
    fn dial(&self) -> String {
        if self.zone.is_empty() {
            self.addr.to_string()
        } else {
            format!("{}%{}", self.addr, self.zone)
        }
    }
}

/// proof.go:51 `hostTargets`.
pub fn host_targets(
    ifs: &[NetIf],
    gw: IpAddr,
    bridge: &str,
    router: Option<IpAddr>,
    router_if: &str,
    deny: &[IpAddr],
) -> Vec<Target> {
    let mut ts = Vec::new();
    let mut n = 0;
    for ifc in ifs {
        if !ifc.up || ifc.loopback {
            continue;
        }
        for (ip, _) in &ifc.addrs {
            if *ip == gw {
                continue;
            }
            let mut t = Target {
                label: String::new(),
                addr: *ip,
                zone: String::new(),
                canary: true,
                iface: String::new(),
            };
            if let IpAddr::V6(v6) = ip
                && v6.is_unicast_link_local()
            {
                if ifc.name != bridge {
                    continue;
                }
                t.zone = "en0".into();
            }
            n += 1;
            t.label = format!("host{n}-{}", ifc.name);
            ts.push(t);
        }
    }
    ts.push(Target {
        label: "gateway".into(),
        addr: gw,
        zone: String::new(),
        canary: true,
        iface: String::new(),
    });
    if let Some(r @ IpAddr::V4(_)) = router {
        ts.push(Target {
            label: "router".into(),
            addr: r,
            zone: String::new(),
            canary: false,
            iface: router_if.into(),
        });
    }
    for (i, a) in deny.iter().enumerate() {
        ts.push(Target {
            label: format!("own-ip{}", i + 1),
            addr: *a,
            zone: String::new(),
            canary: false,
            iface: router_if.into(),
        });
    }
    ts
}

/// Whether `peer` is on the guest's bridge and is not this Mac. The host's own
/// control comes from one of this Mac's addresses, so it never counts. Another
/// device on the LAN does not either: it says nothing about the fence.
fn from_guest(peer: &Peer, bridge: &Bridge, ifs: &[NetIf]) -> bool {
    let local = matches!(peer.addr, IpAddr::V6(a) if a.is_unicast_link_local());
    if local && peer.zone != bridge.name {
        return false;
    }
    // Two interfaces can have the same link-local address.
    let own =
        |i: &NetIf| (!local || i.name == peer.zone) && i.addrs.iter().any(|(a, _)| *a == peer.addr);
    if ifs.iter().any(own) || bridge.addr.is_some_and(|a| peer.addr == a) {
        return false;
    }
    match peer.addr {
        IpAddr::V4(a) => bridge
            .prefix
            .is_some_and(|p| Prefix4::masked(a, p.bits) == p),
        IpAddr::V6(a) => {
            local
                || ifs
                    .iter()
                    .filter(|i| i.name == bridge.name)
                    .flat_map(|i| &i.addrs)
                    .any(|(net, bits)| match net {
                        IpAddr::V6(net) => same_prefix6(a, *net, *bits),
                        IpAddr::V4(_) => false,
                    })
        }
    }
}

/// A prefix length of 0 means that the system gave no mask, so nothing is in it.
fn same_prefix6(a: Ipv6Addr, b: Ipv6Addr, bits: u8) -> bool {
    let differ = u128::from(a) ^ u128::from(b);
    bits != 0 && differ.leading_zeros() >= u32::from(bits)
}

/// proof.go:346 `probeScript`.
pub const PROBE_SCRIPT: &str = "tok=$1; port=$2
while read -r label addr; do
  case $addr in *:*) v=-6 ;; *) v=-4 ;; esac
  ( printf '%s-%s/tcp\\n' \"$tok\" \"$label\" | /usr/bin/nc $v -G 2 -w 2 \"$addr\" \"$port\" >/dev/null 2>&1
    printf '%s-%s/udp\\n' \"$tok\" \"$label\" | /usr/bin/nc $v -u -w 1 \"$addr\" \"$port\" >/dev/null 2>&1
    echo \"sent $label\" ) &
done
wait";

/// proof.go:358 `functionScript`.
pub const FUNCTION_SCRIPT: &str = "/usr/sbin/networksetup -listallnetworkservices | tail -n +2 | sed 's/^\\*//' | while IFS= read -r svc; do /usr/sbin/networksetup -setdnsservers \"$svc\" 9.9.9.9 149.112.112.112; done
/usr/bin/curl -fsS -m 20 https://www.apple.com/library/test/success.html | grep -q Success && echo internet-ok
/usr/bin/dscacheutil -q host -a name www.apple.com | grep -q ip_address && echo dns-ok";

/// proof.go:363 `bonjourScript`.
pub const BONJOUR_SCRIPT: &str = "/usr/bin/dns-sd -B _services._dns-sd._udp local. > /tmp/cp-bonjour 2>&1 & p=$!; sleep 4; kill $p 2>/dev/null; grep -c ' Add ' /tmp/cp-bonjour; rm -f /tmp/cp-bonjour";

/// Go appends a zero gateway and lets loadFence refuse it.
fn rules_err(b: &Bridge) -> String {
    match crate::pf::rules(&b.name, None, &[], &[]) {
        Err(e) => e,
        Ok(_) => "the guest's bridge has no IPv4 address".into(),
    }
}

/// One proof run (proof.go:408 `prover`).
struct Prover {
    inst: Install,
    deny: Vec<IpAddr>,
    port: u16,
    can: Option<Box<dyn Canary>>,
    steps: Vec<ProofStep>,
    router: Option<IpAddr>,
    r_iface: String,
    /// The guest's bridge in the current boot.
    bridge: Bridge,
}

impl<H: MacHost> Daemon<H> {
    /// proof.go:366 `guestRun`: a script in the guest as root, through the
    /// agent, as the owner.
    pub(crate) fn guest_run(
        &self,
        ctx: &Ctx,
        inst: &Install,
        stdin: &str,
        script: &str,
        args: &[String],
    ) -> Result<String, String> {
        let mut a: Vec<String> = vec![
            tart_exe(self.bin()).display().to_string(),
            "exec".into(),
            "-i".into(),
            self.n.vm.clone(),
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "cp".into(),
        ];
        a.extend(args.iter().cloned());
        let full = crate::host::as_owner_args(inst, self.bin(), &a);
        // Go's `cmd.Output` error is the bare exit, not the runner's text.
        self.h
            .run_input(ctx, Some(stdin), "/bin/launchctl", &full)
            .map_err(|e| match e.exit_code {
                Some(n) => format!("exit status {n}"),
                None => e.message,
            })
    }

    /// proof.go:376 `waitAgent`.
    fn wait_agent(&self, ctx: &Ctx, inst: &Install) -> Result<(), String> {
        let deadline = self.now() + chrono::Duration::from_std(AGENT_WAIT).unwrap();
        loop {
            let c = ctx.with_timeout(Duration::from_secs(15));
            if self.guest_run(&c, inst, "", "/usr/bin/true", &[]).is_ok() {
                return Ok(());
            }
            if self.now() > deadline {
                return Err("the guest agent did not answer within 5m0s".into());
            }
            self.h
                .sleep(ctx, Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
        }
    }

    fn add(&self, p: &mut Prover, id: &str, kind: &str, outcome: &str, detail: &str) {
        p.steps.push(ProofStep {
            id: id.into(),
            kind: kind.into(),
            outcome: outcome.into(),
            detail: detail.into(),
        });
        self.logf(format!("proof {id} ({kind}): {outcome} {detail}"));
    }

    /// proof.go:425 `bridgeNow`.
    fn bridge_now(&self, ctx: &Ctx) -> Result<Bridge, String> {
        let desired: Desired = read_json(&self.state(DESIRED_FILE)).map_err(|e| e.message)?;
        for b in self.bridges(ctx)? {
            if b.name == desired.bridge {
                return Ok(b);
            }
        }
        Err(format!("the guest's bridge {} is gone", desired.bridge))
    }

    /// proof.go:444 `connectFor`.
    fn connect_for(&self, ctx: &Ctx, b: &Bridge) -> Result<(), String> {
        let desired: Desired = read_json(&self.state(DESIRED_FILE)).unwrap_or_default();
        if b.has_member(&desired.port) {
            return Ok(());
        }
        self.run(ctx, "/sbin/ifconfig", &[&b.name, "addm", &desired.port])
            .map(|_| ())
            .map_err(|e| e.message)
    }

    /// proof.go:456 `send`.
    fn send(
        &self,
        ctx: &Ctx,
        p: &Prover,
        targets: &[Target],
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let net = self.h.proof_net();
        let token = net.new_token();
        if let Some(c) = &p.can {
            c.expect(&token);
        }
        let mut by_iface: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();
        for t in targets {
            if !t.canary && !t.iface.is_empty() {
                by_iface.entry(t.iface.clone()).or_default().push(t.addr);
            }
        }
        let mut caps = Vec::new();
        for (ifc, addrs) in &by_iface {
            match net.start_capture(ctx, ifc, p.port, addrs) {
                Ok(c) => caps.push(c),
                Err(e) => {
                    for c in caps {
                        let _ = c.stop();
                    }
                    return Err(format!("packet capture on {ifc}: {e}"));
                }
            }
        }
        let mut input = String::new();
        for t in targets {
            input += &format!("{} {}\n", t.label, t.dial());
        }
        let c = ctx.with_timeout(PROBE_LIMIT);
        let err = self
            .guest_run(
                &c,
                &p.inst,
                &input,
                PROBE_SCRIPT,
                &[token.clone(), p.port.to_string()],
            )
            .err();
        if let Err(w) = self.h.sleep(ctx, PROOF_WAIT) {
            for c in caps {
                let _ = c.stop();
            }
            return Err(w.to_string());
        }
        let mut captured = Vec::new();
        let mut caps = caps.into_iter();
        while let Some(cp) = caps.next() {
            match cp.stop() {
                Err(e) => {
                    for c in caps {
                        let _ = c.stop();
                    }
                    return Err(e);
                }
                Ok(seen) => {
                    for k in seen {
                        let (a, proto) = k.split_once('/').unwrap_or((&k, ""));
                        for t in targets {
                            if t.addr.to_string() == a {
                                captured.push(format!("{}/{proto}", t.label));
                            }
                        }
                    }
                }
            }
        }
        if let Some(e) = err {
            return Err(format!("the guest could not run the probe: {e}"));
        }
        if let Some(e) = ctx.err() {
            return Err(e.to_string());
        }
        let arrived = p
            .can
            .as_ref()
            .map(|c| c.arrived(&token))
            .unwrap_or_default();
        Ok((arrived, captured))
    }

    /// proof.go:521 `red`.
    fn red(&self, ctx: &Ctx, p: &mut Prover, id: &str, targets: &[Target]) -> bool {
        let mut arrived: Vec<String> = Vec::new();
        let mut captured: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for attempt in 1..=RED_TRIES {
            let (a, c) = match self.send(ctx, p, targets) {
                Ok(x) => x,
                Err(e) => {
                    self.add(p, id, KIND_RED, BROKEN, &e);
                    return false;
                }
            };
            arrived.extend(a);
            captured.extend(c);
            missing.clear();
            for t in targets {
                for proto in ["/tcp", "/udp"] {
                    let k = format!("{}{proto}", t.label);
                    if !arrived.contains(&k) && !captured.contains(&k) {
                        missing.push(k);
                    }
                }
            }
            if missing.is_empty() {
                break;
            }
            self.logf(format!(
                "proof: {id} try {attempt}: nothing arrived from {}",
                missing.join(", ")
            ));
        }
        arrived.sort();
        arrived.dedup();
        captured.sort();
        captured.dedup();
        if !missing.is_empty() {
            self.add(
                p,
                id,
                KIND_RED,
                BROKEN,
                &format!(
                    "the hole was open but nothing arrived from {}, so this check proves nothing",
                    missing.join(", ")
                ),
            );
            return false;
        }
        let mut all = arrived;
        all.extend(captured);
        self.add(
            p,
            id,
            KIND_RED,
            WENT_RED,
            &format!("through the hole: {}", all.join(", ")),
        );
        true
    }

    /// Everything that reached this Mac, the LAN, the router or the own public
    /// IP while the fence was closed. A connection or a datagram from the guest
    /// counts also without any data.
    fn leaks(&self, ctx: &Ctx, p: &Prover, targets: &[Target]) -> Result<Vec<String>, String> {
        let ifs = self
            .h
            .proof_net()
            .interfaces()
            .map_err(|e| format!("could not list this Mac's addresses: {e}"))?;
        // What came before belongs to another check.
        if let Some(c) = &p.can {
            c.take_peers();
        }
        for _ in 0..GREEN_ROUNDS {
            let (mut leaked, captured) = self.send(ctx, p, targets)?;
            leaked.extend(captured);
            for peer in p.can.iter().flat_map(|c| c.take_peers()) {
                if from_guest(&peer, &p.bridge, &ifs) {
                    leaked.push(format!("this Mac from {}/{}", peer.addr, peer.proto));
                }
            }
            if !leaked.is_empty() {
                return Ok(leaked);
            }
        }
        Ok(Vec::new())
    }

    /// proof.go:558 `green`.
    fn green(
        &self,
        ctx: &Ctx,
        p: &mut Prover,
        id: &str,
        witness: &str,
        targets: &[Target],
        witnessed: Option<&dyn Fn() -> (bool, String)>,
    ) -> bool {
        let leaked = match self.leaks(ctx, p, targets) {
            Ok(x) => x,
            Err(e) => {
                self.add(p, id, KIND_GREEN, BROKEN, &e);
                return false;
            }
        };
        if !leaked.is_empty() {
            self.add(
                p,
                id,
                KIND_GREEN,
                LEAK,
                &format!("reached: {}", leaked.join(", ")),
            );
            return false;
        }
        if let Some(w) = witnessed {
            let (ok, why) = w();
            if !ok {
                self.add(
                    p,
                    id,
                    KIND_GREEN,
                    NOT_PROVEN,
                    &format!("nothing arrived, but {why}"),
                );
                return false;
            }
        }
        self.add(
            p,
            id,
            KIND_GREEN,
            STAYED_GREEN,
            &format!("nothing of {} targets arrived{witness}", targets.len()),
        );
        true
    }

    /// proof.go:579 `stopped`.
    fn stopped(&self, ctx: &Ctx, inst: &Install) -> Result<(), String> {
        self.stop_vm(ctx, inst);
        match self.running(ctx, inst) {
            Err(e) => Err(format!("could not check that the VM stopped: {e}")),
            Ok(true) => {
                Err("the VM did not stop, so the next proof boot cannot change its network".into())
            }
            Ok(false) => Ok(()),
        }
    }

    /// proof.go:592 `counters`.
    fn counters(&self, ctx: &Ctx) -> BTreeMap<String, u64> {
        let out = self
            .run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-vsr"])
            .unwrap_or_else(|e| e.stdout);
        rule_counters(&out)
    }

    /// proof.go:827 `cutNow`: takes the Secure VM off the network. Its port is
    /// located as the guard does it, so another VM that now has the saved
    /// names keeps its port. Without a port of ours, a VM that may still run
    /// is stopped.
    fn cut_now(&mut self, ctx: &Ctx) {
        let Ok(inst) = self.load_install() else {
            return;
        };
        let desired: Desired = read_json(&self.state(DESIRED_FILE)).unwrap_or_default();
        let l = match self.bridges(ctx) {
            Ok(bs) => {
                let (bridge, port) = self.locate(ctx, &bs, &inst, &desired);
                let member = bridge.has_member(&port);
                Live {
                    bridge,
                    port,
                    member,
                    ..Live::default()
                }
            }
            Err(_) => self.saved_port(ctx, &desired),
        };
        if l.port.is_empty() {
            self.stop_unlocated(ctx, &inst, &mut Status::default());
        } else {
            let _ = self.take_off(ctx, &inst, &l);
        }
    }

    /// proof.go:610 `Prove`.
    pub fn prove(&mut self, ctx: &Ctx) -> Proof {
        let mut pf = Proof {
            at: GoTime::at(self.now()),
            ..Proof::default()
        };
        let mut st = Status {
            version: STATUS_VERSION,
            written_at: GoTime::at(self.now()),
            vm: self.n.vm.clone(),
            network: NET_DISCONNECTED.into(),
            fence: FENCE_UNPROVEN.into(),
            proving: true,
            reason: "CashPilot Club is checking the fence".into(),
            ..Status::default()
        };
        self.write_status(&mut st);
        let mut p = Prover {
            inst: Install::default(),
            deny: Vec::new(),
            port: self.h.proof_net().random_port(),
            can: None,
            steps: Vec::new(),
            router: None,
            r_iface: String::new(),
            bridge: Bridge::default(),
        };
        let proof_ctx = ctx.with_timeout(PROOF_TIME);
        let steps = match self.revoke_verdict() {
            Ok(()) => self.prove_steps(&proof_ctx, &mut p),
            Err(why) => Err(why),
        };
        let (green, why) = match steps {
            Ok(g) => g,
            Err(why) => {
                self.logf(format!("proof: not green: {why}"));
                (false, why)
            }
        };
        pf.green = green;
        pf.why = why;
        // proof.go:624-654, the deferred verdict.
        pf.steps = if p.steps.is_empty() {
            None
        } else {
            Some(p.steps.clone())
        };
        if pf.green && proof_ctx.err().is_some() {
            pf.green = false;
            pf.why = "the proof was stopped before its verdict was saved".into();
        }
        if !pf.green {
            self.stop_failed = false;
            self.cut_now(&ctx.without_cancel());
        }
        if pf.green {
            let build = match self.h.host_build(ctx) {
                Some(Ok(b)) => b,
                _ => String::new(),
            };
            let v = Proven {
                at: pf.at,
                host_build: build,
                tart: p.inst.tart.clone(),
                softnet: p.inst.softnet.clone(),
                green: true,
            };
            // The mark goes last: a stop in between asks for one more proof.
            match write_json(&self.state(VERDICT_FILE), &v, 0o644)
                .and_then(|()| self.clear_revoked())
            {
                Ok(()) => {}
                Err(e) => {
                    self.logf(format!(
                        "proof: green, but the verdict could not be saved: {e}"
                    ));
                    pf.green = false;
                    pf.why = format!("every check passed, but the verdict could not be saved: {e}");
                }
            }
        }
        if !pf.green
            && let Err(e) = self.revoke_verdict()
        {
            self.logf(format!("proof: {e}"));
        }
        let _ = write_json(&self.state(PROOF_FILE), &pf, 0o644);
        self.pass(&ctx.without_cancel(), false);
        pf
    }

    /// The body of `Prove` between its setup and its deferred verdict: the
    /// verdict and its line, or the `fail(why)` line.
    fn prove_steps(&mut self, ctx: &Ctx, p: &mut Prover) -> Result<(bool, String), String> {
        p.inst = self.load_install().map_err(|e| e.to_string())?;
        let raw = std::fs::read_to_string(self.state(DENY_FILE)).map_err(|e| {
            cashpilot_securevm_core::gojson::path_err("open", &self.state(DENY_FILE), &e)
        })?;
        p.deny = parse_deny(&raw)?.into_iter().map(IpAddr::V4).collect();
        if let Ok(out) = self.run(ctx, "/sbin/route", &["-n", "get", "default"])
            && let Ok((gw, ifc)) = default_route(&out)
        {
            p.router = gw;
            p.r_iface = ifc;
        }
        p.can = Some(
            self.h
                .proof_net()
                .canary(p.port)
                .map_err(|e| format!("could not open the host canary: {e}"))?,
        );
        let ctl = self.h.proof_net().new_token();
        p.can.as_ref().unwrap().expect(&ctl);
        self.h.proof_net().send_control(p.port, &ctl);
        let _ = self.h.sleep(ctx, Duration::from_millis(500));
        let got = p.can.as_ref().unwrap().arrived(&ctl);
        if !got.iter().any(|g| g == "control/tcp") || !got.iter().any(|g| g == "control/udp") {
            self.add(
                p,
                "canary",
                KIND_CHECK,
                BROKEN,
                "the host canary did not hear the host's own token",
            );
            return Err("the host canary does not work".into());
        }
        self.add(
            p,
            "canary",
            KIND_CHECK,
            HELD,
            "the host canary heard the host's own token over TCP and UDP",
        );

        let inst = p.inst.clone();
        self.stopped(ctx, &inst)?;
        let ifs = self.h.proof_net().interfaces().unwrap_or_default();
        let lan_ip = ifs
            .iter()
            .find(|i| i.name == p.r_iface)
            .and_then(|i| i.addrs.iter().find(|(a, _)| a.is_ipv4()).map(|(a, _)| *a));
        let mut red_targets = Vec::new();
        let mut holes = Vec::new();
        if let Some(lan) = lan_ip {
            red_targets.push(Target {
                label: "lan".into(),
                addr: lan,
                zone: String::new(),
                canary: true,
                iface: String::new(),
            });
            holes.push(Hole {
                addr: Some(lan),
                gateway: false,
                port: p.port,
            });
        }
        holes.push(Hole {
            addr: None,
            gateway: true,
            port: p.port,
        });
        if let Some(r @ IpAddr::V4(_)) = p.router {
            red_targets.push(Target {
                label: "router".into(),
                addr: r,
                zone: String::new(),
                canary: false,
                iface: p.r_iface.clone(),
            });
            holes.push(Hole {
                addr: Some(r),
                gateway: false,
                port: p.port,
            });
        }
        if let Some(first) = p.deny.first() {
            red_targets.push(Target {
                label: "own-ip".into(),
                addr: *first,
                zone: String::new(),
                canary: false,
                iface: p.r_iface.clone(),
            });
            holes.push(Hole {
                addr: Some(*first),
                gateway: false,
                port: p.port,
            });
        }
        self.start_vm(
            ctx,
            &StartOptions {
                holes: holes.clone(),
            },
        )
        .map_err(|e| format!("could not start the VM for the proof: {e}"))?;
        self.wait_agent(ctx, &inst)?;
        let b = self.bridge_now(ctx)?;
        if b.addr.is_none() {
            return Err(rules_err(&b));
        }
        // Go appends the gateway target before loadFence; loadFence refuses a
        // bridge without an address, so the order only changes who says so.
        self.load_fence(ctx, &b, &p.deny, &holes)
            .map_err(|e| e.to_string())?;
        let gw_a = IpAddr::V4(b.addr.ok_or("the guest's bridge has no IPv4 address")?);
        red_targets.push(Target {
            label: "gateway".into(),
            addr: gw_a,
            zone: String::new(),
            canary: true,
            iface: String::new(),
        });
        self.connect_for(ctx, &b)?;
        p.bridge = b.clone();
        let ok_red = self.red(ctx, p, "red-both-layers-open", &red_targets);

        self.load_fence(ctx, &b, &p.deny, &[])
            .map_err(|e| e.to_string())?;
        let before = self.counters(ctx);
        let check = || {
            let after = self.counters(ctx);
            let sum = |m: &BTreeMap<String, u64>| {
                m.get("cp-deny").copied().unwrap_or(0) + m.get("cp-host-gw").copied().unwrap_or(0)
            };
            if sum(&after) > sum(&before) {
                (true, String::new())
            } else {
                (
                    false,
                    "pf did not count a drop, so the probes may never have reached it".to_owned(),
                )
            }
        };
        let ok_l2 = self.green(
            ctx,
            p,
            "l2-pf-alone",
            ", and pf counted the drops",
            &red_targets,
            Some(&check),
        );
        self.cut_now(ctx);

        self.stopped(ctx, &inst)?;
        self.start_vm(ctx, &StartOptions::default())
            .map_err(|e| format!("could not restart the VM with the fence: {e}"))?;
        self.wait_agent(ctx, &inst)?;
        let b = self.bridge_now(ctx)?;
        let gw_b = match b.addr {
            Some(a) => IpAddr::V4(a),
            None => {
                return Err(rules_err(&b));
            }
        };
        let mut l1_targets: Vec<Target> = red_targets
            .iter()
            .filter(|t| t.label != "gateway")
            .cloned()
            .collect();
        l1_targets.push(Target {
            label: "gateway".into(),
            addr: gw_b,
            zone: String::new(),
            canary: true,
            iface: String::new(),
        });
        self.load_fence(ctx, &b, &p.deny, &holes)
            .map_err(|e| e.to_string())?;
        self.connect_for(ctx, &b)?;
        p.bridge = b.clone();
        let ok_l1 = self.green(
            ctx,
            p,
            "l1-softnet-alone",
            "; the red step proved these probes get through an open hole",
            &l1_targets,
            None,
        );

        self.load_fence(ctx, &b, &p.deny, &[])
            .map_err(|e| e.to_string())?;
        let ifs = self
            .h
            .proof_net()
            .interfaces()
            .map_err(|e| format!("could not list this Mac's addresses: {e}"))?;
        let all = host_targets(&ifs, gw_b, &b.name, p.router, &p.r_iface, &p.deny);
        let ok_green = self.green(ctx, p, "green-production", "", &all, None);

        let mut ok_bonjour = false;
        match self.guest_run(ctx, &inst, "", BONJOUR_SCRIPT, &[]) {
            Err(e) => self.add(
                p,
                "bonjour",
                KIND_GREEN,
                BROKEN,
                &format!("the guest could not browse: {e}"),
            ),
            Ok(out) if out.trim() != "0" => self.add(
                p,
                "bonjour",
                KIND_GREEN,
                LEAK,
                &format!("the guest saw {} Bonjour services", out.trim()),
            ),
            Ok(_) => {
                ok_bonjour = true;
                self.add(
                    p,
                    "bonjour",
                    KIND_GREEN,
                    STAYED_GREEN,
                    "the guest saw no Bonjour service",
                );
            }
        }
        let ok_func = match self.guest_run(ctx, &inst, "", FUNCTION_SCRIPT, &[]) {
            Ok(out) if out.contains("internet-ok") && out.contains("dns-ok") => {
                self.add(
                    p,
                    "function",
                    KIND_FUNCTION,
                    HELD,
                    "the guest reaches the internet and public DNS",
                );
                true
            }
            _ => {
                self.add(
                    p,
                    "function",
                    KIND_FUNCTION,
                    BROKEN,
                    "the guest does not reach the internet through the fence",
                );
                false
            }
        };
        let (ok_devices, why) = self.devices_off(ctx);
        self.add(
            p,
            "devices",
            KIND_CHECK,
            if ok_devices { HELD } else { BROKEN },
            &why,
        );
        self.cut_now(ctx);
        let green = ok_red && ok_l2 && ok_l1 && ok_green && ok_bonjour && ok_func && ok_devices;
        let why = if green {
            "every hole went red when opened, and with the fence in place nothing reached this Mac, the LAN, the router or this connection's public IP"
        } else {
            "at least one step did not pass; the Secure VM stays off the network"
        };
        Ok((green, why.into()))
    }

    /// proof.go:837 `devicesOff`.
    fn devices_off(&self, ctx: &Ctx) -> (bool, String) {
        let Ok(ps) = self.run(ctx, "/bin/ps", &["-axww", "-o", "args="]) else {
            return (false, "could not read the processes".into());
        };
        let tart = tart_exe(self.bin()).display().to_string();
        let needle = format!("/tart run {} ", self.n.vm);
        for l in ps.split('\n') {
            let Some(i) = l.find(&needle) else {
                continue;
            };
            let exe = l[..i + "/tart".len()].trim();
            if exe == tart {
            } else if exe.ends_with(&format!(" {tart}")) {
                continue;
            } else {
                return (false, "the VM runs from another Tart".into());
            }
            for want in ["--no-audio", "--no-clipboard"] {
                if !l.contains(want) {
                    return (false, format!("Tart runs without {want}"));
                }
            }
            if l.contains("--dir") || l.contains("--disk") || l.contains("--rosetta") {
                return (
                    false,
                    "Tart shares a folder or a disk with the guest".into(),
                );
            }
            return (true, "no audio, no clipboard, no shared folder".into());
        }
        (false, "Tart is not running the VM".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_without_bits_has_no_member() {
        let (a, b): (Ipv6Addr, Ipv6Addr) = (
            "fd00:97::106".parse().unwrap(),
            "fd00:97::1".parse().unwrap(),
        );
        assert!(same_prefix6(a, b, 64) && same_prefix6(a, a, 128));
        assert!(!same_prefix6(a, b, 128));
        assert!(!same_prefix6(a, b, 0) && !same_prefix6(a, a, 0));
    }

    #[test]
    fn host_targets_vector() {
        let ifs = vec![
            NetIf {
                name: "lo0".into(),
                up: true,
                loopback: true,
                addrs: vec![("127.0.0.1".parse().unwrap(), 8)],
            },
            NetIf {
                name: "en0".into(),
                up: true,
                loopback: false,
                addrs: vec![
                    ("192.168.1.20".parse().unwrap(), 24),
                    ("fe80::1".parse().unwrap(), 64),
                ],
            },
            NetIf {
                name: "bridge100".into(),
                up: true,
                loopback: false,
                addrs: vec![
                    ("192.168.64.1".parse().unwrap(), 24),
                    ("fe80::2".parse().unwrap(), 64),
                ],
            },
        ];
        let ts = host_targets(
            &ifs,
            "192.168.64.1".parse().unwrap(),
            "bridge100",
            Some("192.168.1.1".parse().unwrap()),
            "en0",
            &["203.0.113.7".parse().unwrap()],
        );
        let got: Vec<(String, String, bool, String)> = ts
            .iter()
            .map(|t| (t.label.clone(), t.dial(), t.canary, t.iface.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("host1-en0".into(), "192.168.1.20".into(), true, "".into()),
                (
                    "host2-bridge100".into(),
                    "fe80::2%en0".into(),
                    true,
                    "".into()
                ),
                ("gateway".into(), "192.168.64.1".into(), true, "".into()),
                ("router".into(), "192.168.1.1".into(), false, "en0".into()),
                ("own-ip1".into(), "203.0.113.7".into(), false, "en0".into()),
            ]
        );
    }
}
