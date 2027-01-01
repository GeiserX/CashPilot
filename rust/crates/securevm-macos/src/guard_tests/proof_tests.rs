//! A whole proof against a model of the guest: its probes pass where pf and
//! softnet are both open, as on a healthy Mac. Each test adds one fault.

use super::*;
use crate::engine::PROOF_LIMIT;
use crate::host::{Canary, Capture, NetIf, Peer};
use cashpilot_securevm_core::types::{LEAK, Proof, STAYED_GREEN, WENT_RED};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const GUEST: &str = "192.168.97.106";

#[derive(Default)]
struct State {
    tokens: usize,
    /// How often the guest ran the probes.
    rounds: usize,
    tart: String,
    labels: BTreeMap<String, BTreeSet<String>>,
    peers: BTreeSet<Peer>,
    captured: BTreeSet<String>,
    dropped: usize,
    /// What each run of the probes had left of its time.
    left: Vec<Duration>,
    agent_silent: usize,

    // What a test sets.
    /// Who reaches the canary without any data, and in which round.
    silent: Vec<(usize, Peer)>,
    /// The rounds in which one probe gets through a closed fence.
    slips: Vec<usize>,
    probes_take: Duration,
    /// How often the guest agent does not answer after each start.
    agent_slow: usize,
}

#[derive(Default)]
pub(super) struct GuestNet(Rc<RefCell<State>>);

impl GuestNet {
    pub(super) fn boot(&self, tart: &[String]) {
        let mut s = self.0.borrow_mut();
        s.tart = tart.join(" ");
        s.agent_silent = s.agent_slow;
    }

    /// The commands that only a proof runs.
    pub(super) fn command(
        &self,
        ctx: &Ctx,
        clock: &FakeClock,
        c: &str,
        input: &str,
        m: &Model,
    ) -> Option<String> {
        let mut s = self.0.borrow_mut();
        if c == "/sbin/route -n get default" {
            return Some("    gateway: 192.168.1.1\n  interface: en0\n".into());
        }
        if c.starts_with("/sbin/pfctl -a ") && c.ends_with(" -vsr") {
            return Some(format!(
                "block drop in quick label \"cp-deny\"\n  [ Evaluations: 9  Packets: {}  Bytes: 0 ]\n",
                s.dropped
            ));
        }
        if c == "/bin/ps -axww -o args=" && m.vm_runs {
            return Some(format!("{}\n{}\n", s.tart, m.softnet));
        }
        if !c.contains(" exec -i ") {
            return None;
        }
        if c.ends_with(" /usr/bin/true cp") {
            if s.agent_silent > 0 {
                s.agent_silent -= 1;
                // Not the word of a guest: the caller wants a failed command.
                return None;
            }
            return Some(String::new());
        }
        if c.contains("dns-sd") {
            return Some("0\n".into());
        }
        if c.contains("networksetup") {
            return Some("internet-ok\ndns-ok\n".into());
        }
        let token = c.split(' ').rev().nth(1).unwrap().to_owned();
        s.rounds += 1;
        let round = s.rounds;
        let left = ctx.remaining().expect("the probes have no time limit");
        s.left.push(left);
        clock.advance(s.probes_take.min(left));
        let softnet = s.tart.contains("--net-softnet-allow");
        let pf = m.rules.contains("cp-hole");
        let slips = s.slips.contains(&round);
        if softnet && !pf {
            s.dropped += 1;
        }
        for line in input.lines() {
            let (label, addr) = line.split_once(' ').unwrap();
            if !(softnet && pf || slips && label == "gateway") {
                continue;
            }
            for proto in ["tcp", "udp"] {
                if label == "router" || label.starts_with("own-ip") {
                    s.captured.insert(format!("{addr}/{proto}"));
                } else {
                    let l = format!("{label}/{proto}");
                    s.labels.entry(token.clone()).or_default().insert(l);
                    s.peers.insert(peer(GUEST, "", proto));
                }
            }
        }
        let silent: Vec<Peer> = s
            .silent
            .iter()
            .filter(|(r, _)| *r == round)
            .map(|(_, p)| p.clone())
            .collect();
        s.peers.extend(silent);
        Some(String::new())
    }
}

impl ProofNet for GuestNet {
    fn random_port(&self) -> u16 {
        40001
    }
    fn new_token(&self) -> String {
        let mut s = self.0.borrow_mut();
        s.tokens += 1;
        format!("cpm-{:016x}", s.tokens)
    }
    fn canary(&self, _: u16) -> Result<Box<dyn Canary>, String> {
        Ok(Box::new(Ears(self.0.clone())))
    }
    fn send_control(&self, _: u16, token: &str) {
        let mut s = self.0.borrow_mut();
        let got = ["control/tcp".to_owned(), "control/udp".to_owned()];
        s.labels.insert(token.into(), got.into());
        s.peers.insert(peer("127.0.0.1", "", "tcp"));
    }
    fn start_capture(
        &self,
        _: &Ctx,
        _: &str,
        _: u16,
        _: &[IpAddr],
    ) -> Result<Box<dyn Capture>, String> {
        self.0.borrow_mut().captured.clear();
        Ok(Box::new(Ears(self.0.clone())))
    }
    fn interfaces(&self) -> Result<Vec<NetIf>, String> {
        let ifc = |name: &str, addrs: &[(&str, u8)]| NetIf {
            name: name.into(),
            up: true,
            loopback: name == "lo0",
            addrs: addrs
                .iter()
                .map(|(a, bits)| (a.parse().unwrap(), *bits))
                .collect(),
        };
        Ok(vec![
            ifc("lo0", &[("127.0.0.1", 8), ("fe80::1", 64)]),
            ifc("en0", &[("192.168.1.20", 24), ("fe80::20", 64)]),
            ifc(
                "bridge101",
                &[(SECOND_GW, 29), ("fe80::64", 64), ("fd00:97::1", 64)],
            ),
        ])
    }
}

struct Ears(Rc<RefCell<State>>);

impl Canary for Ears {
    fn expect(&self, _: &str) {}
    fn arrived(&self, token: &str) -> Vec<String> {
        let s = self.0.borrow();
        s.labels.get(token).into_iter().flatten().cloned().collect()
    }
    fn take_peers(&self) -> Vec<Peer> {
        std::mem::take(&mut self.0.borrow_mut().peers)
            .into_iter()
            .collect()
    }
}

impl Capture for Ears {
    fn stop(self: Box<Self>) -> Result<BTreeSet<String>, String> {
        Ok(self.0.borrow().captured.clone())
    }
}

fn peer(addr: &str, zone: &str, proto: &'static str) -> Peer {
    Peer {
        addr: addr.parse().unwrap(),
        zone: zone.into(),
        proto,
    }
}

/// Runs one whole proof; also how long it took, and the guest's side of it.
fn prove(set: impl FnOnce(&mut State)) -> (Proof, Duration, Rc<RefCell<State>>) {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    std::fs::create_dir_all(d.n.vm_dir(t.path())).unwrap();
    std::fs::write(d.n.vm_dir(t.path()).join("config.json"), "{}").unwrap();
    another_vm_has_the_names(&d);
    let net = GuestNet::default();
    set(&mut net.0.borrow_mut());
    let state = net.0.clone();
    d.h.net = Some(net);
    let before = d.h.clock.now();
    let pf = d.prove(&Ctx::background());
    let took = (d.h.clock.now() - before).to_std().unwrap();
    (pf, took, state)
}

fn outcome(pf: &Proof, id: &str) -> (String, String) {
    let steps = pf.steps.as_deref().unwrap_or_default();
    let s = steps.iter().find(|s| s.id == id);
    s.map(|s| (s.outcome.clone(), s.detail.clone()))
        .unwrap_or_else(|| panic!("no step {id}: {pf:?}"))
}

const CLOSED: [&str; 3] = ["l2-pf-alone", "l1-softnet-alone", "green-production"];
/// The first round of each closed check, when each one ends with it, and the
/// second round of each. Round 1 is the check with the holes open.
const FIRST: [usize; 3] = [2, 3, 4];
const SECOND: [usize; 3] = [3, 5, 7];

#[test]
fn a_healthy_setup_stays_green() {
    let (pf, _, s) = prove(|_| {});
    assert!(pf.green, "{pf:?}");
    assert_eq!(outcome(&pf, "red-both-layers-open").0, WENT_RED);
    for id in CLOSED {
        assert_eq!(outcome(&pf, id).0, STAYED_GREEN);
    }
    // Once with the holes open, and twice for each of the closed checks.
    assert_eq!(s.borrow().rounds, 7);
}

/// This Mac itself, another device and another bridge may reach the port.
#[test]
fn only_the_guest_counts() {
    let others = [
        peer("127.0.0.1", "", "tcp"),
        peer("127.0.0.1", "", "udp"),
        peer("::1", "", "tcp"),
        peer("192.168.1.20", "", "tcp"),
        peer(SECOND_GW, "", "tcp"),
        peer("fe80::64", "bridge101", "tcp"),
        peer("fd00:97::1", "", "tcp"),
        peer("192.168.1.50", "", "tcp"),
        peer("192.168.97.112", "", "tcp"),
        peer("fe80::50", "en0", "udp"),
        peer("fd00:98::50", "", "tcp"),
    ];
    let (pf, _, _) = prove(|s| {
        for round in 1..=7 {
            s.silent.extend(others.iter().map(|p| (round, p.clone())));
        }
    });
    assert!(pf.green, "{pf:?}");
}

/// A stricter check that also counts connections without data.
#[test]
fn a_guest_that_connects_and_sends_nothing_is_reported() {
    let v6 = peer("fd00:97::106", "", "tcp");
    let local = peer("fe80::106", "bridge101", "tcp");
    for (rounds, peers) in [
        (FIRST, [peer(GUEST, "", "tcp"), local, v6]),
        (
            SECOND,
            ["tcp", "udp", "tcp"].map(|proto| peer(GUEST, "", proto)),
        ),
    ] {
        let (pf, _, _) = prove(|s| s.silent = rounds.into_iter().zip(peers.clone()).collect());
        for (id, p) in CLOSED.iter().zip(peers) {
            let (got, detail) = outcome(&pf, id);
            assert_eq!(got, LEAK, "{id}, {p:?}: {pf:?}");
            let from = format!("this Mac from {}/{}", p.addr, p.proto);
            assert!(detail.contains(&from), "{detail}");
        }
        assert!(!pf.green);
    }
}

/// A connection without data does not pass for a probe that got through.
#[test]
fn the_open_check_still_needs_every_label() {
    let (pf, _, s) = prove(|s| s.silent.push((1, peer(GUEST, "", "tcp"))));
    assert!(pf.green, "{pf:?}");
    assert_eq!(s.borrow().rounds, 7);
}

/// What gets through only once is found in either round.
#[test]
fn the_closed_checks_send_their_probes_twice() {
    for rounds in [FIRST, SECOND] {
        let (pf, _, _) = prove(|s| s.slips = rounds.into());
        for id in CLOSED {
            let (got, detail) = outcome(&pf, id);
            assert_eq!(got, LEAK, "{id}: {pf:?}");
            assert!(detail.contains("gateway/tcp"), "{detail}");
        }
        assert!(!pf.green);
    }
}

/// The app takes the guard for silent after `PROOF_LIMIT`. Both rounds of a
/// check share the time that one round had.
#[test]
fn a_slow_proof_keeps_its_time_limit() {
    let (pf, took, s) = prove(|s| {
        s.probes_take = Duration::from_secs(80);
        s.agent_slow = 55;
    });
    assert!(pf.green, "{pf:?}");
    assert!(took < PROOF_LIMIT, "{took:?}");
    let s = s.borrow();
    for pair in s.left[1..].chunks(2) {
        assert!(pair[0] > Duration::from_secs(80), "{pair:?}");
        assert!(pair[1] <= Duration::from_secs(10), "{pair:?}");
    }
}
