//! A whole proof against a model of the guest: its probes pass where pf and
//! softnet are both open, as on a healthy Mac. Each test adds one fault.

use super::*;
use crate::engine::PROOF_LIMIT;
use crate::host::{Canary, Capture, NetIf, Peer};
use crate::proof::PROOF_TIME;
use cashpilot_securevm_core::types::{BROKEN, LEAK, Proof, STAYED_GREEN, WENT_RED};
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
    /// The limit of the last round, and its end on the model's clock.
    limit: Option<(std::time::Instant, WallTime)>,
    /// Time that the captures took since the last command.
    owed: Duration,
    /// When the time of the whole proof is over.
    ends: Option<WallTime>,

    // What a test sets.
    /// Who reaches the canary without any data, and in which round.
    silent: Vec<(usize, Peer)>,
    /// The rounds in which one probe gets through a closed fence.
    slips: Vec<usize>,
    /// The time of the proof is over after its last check.
    ends_last: bool,
    probes_take: Duration,
    captures_take: Duration,
    /// The rounds in which nothing that the guest sends arrives.
    lost: Vec<usize>,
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
        clock.advance(std::mem::take(&mut s.owed));
        if c == "/sbin/route -n get default" {
            // The model's clock moves, the limit's does not.
            s.ends = ctx.remaining().map(|left| clock.now() + left);
            return Some("    gateway: 192.168.1.1\n  interface: en0\n".into());
        }
        if c.starts_with("/sbin/pfctl -a ") && c.ends_with(" -vsr") {
            return Some(format!(
                "block drop in quick label \"cp-deny\"\n  [ Evaluations: 9  Packets: {}  Bytes: 0 ]\n",
                s.dropped
            ));
        }
        if c == "/bin/ps -axww -o args=" && m.vm_runs {
            if s.ends_last && s.rounds == 7 {
                // Ends this context, and not the one of the caller.
                ctx.cancel();
            }
            return Some(format!("{}\n{}\n", s.tart, m.softnet));
        }
        // `None` for a guest command is a command that fails.
        if !c.contains(" exec -i ") || s.ends.is_some_and(|end| clock.now() >= end) {
            return None;
        }
        if c.ends_with(" /usr/bin/true cp") {
            if s.agent_silent > 0 {
                s.agent_silent -= 1;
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
        // The real limit does not see the model's clock. So a limit that an
        // earlier round had already gets shorter by the model's time since.
        let limit = ctx.deadline().expect("the probes have no time limit");
        let left = ctx.remaining().unwrap();
        let left = match s.limit {
            Some((same, end)) if same == limit => (end - clock.now()).to_std().unwrap_or_default(),
            _ => {
                s.limit = Some((limit, clock.now() + left));
                left
            }
        };
        s.left.push(left);
        clock.advance(s.probes_take.min(left));
        if s.probes_take > left {
            return None;
        }
        let softnet = s.tart.contains("--net-softnet-allow");
        let pf = m.rules.contains("cp-hole");
        let slips = s.slips.contains(&round);
        if softnet && !pf {
            s.dropped += 1;
        }
        for line in input.lines() {
            let (label, addr) = line.split_once(' ').unwrap();
            let open = softnet && pf && !s.lost.contains(&round);
            if !(open || slips && label == "gateway") {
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
        let mut s = self.0.borrow_mut();
        s.captured.clear();
        s.owed = s.captures_take;
        drop(s);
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
    // The same address as this Mac has on en0.
    let twin = peer("fe80::20", "bridge101", "tcp");
    let local = peer("fe80::106", "bridge101", "tcp");
    for (rounds, peers) in [
        (FIRST, [peer(GUEST, "", "tcp"), local, v6]),
        (
            SECOND,
            [peer(GUEST, "", "tcp"), peer(GUEST, "", "udp"), twin],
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
    let tries = [1, 2, 3];
    let (pf, _, _) = prove(|s| {
        s.lost = tries.into();
        s.silent = tries.map(|round| (round, peer(GUEST, "", "tcp"))).into();
    });
    let (got, detail) = outcome(&pf, "red-both-layers-open");
    assert_eq!(got, BROKEN, "{pf:?}");
    assert!(detail.contains("gateway/tcp"), "{detail}");
    assert!(!pf.green);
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

/// Every step nearly uses up its time, and the open check needs its last try.
#[test]
fn a_slow_but_healthy_proof_is_green_in_time() {
    let (pf, took, s) = prove(|s| {
        s.probes_take = Duration::from_secs(79);
        s.captures_take = Duration::from_secs(9);
        s.agent_slow = 58;
        s.lost = vec![1, 2];
    });
    assert!(pf.green, "{pf:?}");
    assert!(took < PROOF_TIME, "{took:?}");
    let s = s.borrow();
    assert_eq!(s.left.len(), 9);
    // Each round has its own 80 s.
    let (least, most) = (Duration::from_secs(79), Duration::from_secs(80));
    assert!(
        s.left.iter().all(|l| (least..=most).contains(l)),
        "{:?}",
        s.left
    );
}

#[test]
fn probes_that_need_more_than_their_time_prove_nothing() {
    let (pf, _, _) = prove(|s| s.probes_take = Duration::from_secs(81));
    assert_eq!(outcome(&pf, "red-both-layers-open").0, BROKEN);
    assert!(!pf.green);
}

/// The app takes the guard for silent after `PROOF_LIMIT`.
#[test]
fn a_proof_that_takes_too_long_ends_without_a_green_verdict() {
    let (pf, took, _) = prove(|s| s.captures_take = Duration::from_secs(230));
    assert!(!pf.green, "{pf:?}");
    assert!(took < PROOF_LIMIT, "{took:?}");
}

/// Every check passed, but the time was over before the VM was cut off again.
#[test]
fn a_proof_that_ends_at_its_last_cut_is_not_green() {
    let (pf, _, _) = prove(|s| s.ends_last = true);
    assert_eq!(outcome(&pf, "devices").0, "held");
    assert!(!pf.green, "{pf:?}");
}
