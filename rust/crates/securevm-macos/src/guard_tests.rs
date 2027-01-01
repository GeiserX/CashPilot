//! Go's guard_test.go fixture and its Pass cases, ported: the same model of
//! the host, the same commands, the same expectations.

use crate::daemon::Daemon;
use crate::host::{MacHost, ProofNet, RootLock};
use crate::image::{SOFTNET_PIN, TART_PIN};
use crate::names::{
    DENY_FILE, DESIRED_FILE, INSTALL_FILE, MacNames, REVOKED_FILE, SOFTNET_EXE, STATUS_FILE,
    VERDICT_FILE,
};
use crate::pf::{FIXED_DENY, format_deny, normalize_rules, normalize_table, rules, softnet_block};
use crate::status::*;
use cashpilot_securevm_core::{
    Clock, Ctx, CtxError, FakeClock, GoTime, InstanceId, RunError, Runner, WallTime, read_json,
    write_atomic, write_json,
};
use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod proof_tests;

const TEST_MAC: &str = "5a:94:ef:e4:0c:72";
const TEST_GW: &str = "192.168.64.1";
const TEST_BIN: &str = "/Library/Application Support/CashPilot/SecureVM/bin";
const TEST_PORT: &str = "vmenet0";
/// The softnet process of the running Secure VM, as `ps` prints it.
const TEST_SOFTNET: &str = "  300 Thu Jan  1 10:00:00 2026    ";
/// The bridge that macOS gives the Secure VM while another VM has bridge100.
const SECOND_GW: &str = "192.168.97.105";

#[derive(Default)]
struct Model {
    member: bool,
    cache: bool,
    pf_on: bool,
    main_rule: bool,
    rules: String,
    table: String,
    softnet: String,
    /// `ps`'s pid and start time in front of `softnet`.
    softnet_process: String,
    ps_fails: bool,
    bridges_fail: bool,
    /// After this many reads of bridge100 the Secure VM is off, another VM has
    /// its names, and the bridges cannot be read.
    lost_after_reads: Option<usize>,
    /// In the next start another VM's port shows, and our softnet does not.
    other_vm_first: bool,
    /// The Secure VM's own port on bridge101, once a start made it: whether
    /// vmenet1 is a member.
    second: Option<bool>,
    cut_fails: bool,
    vm_runs: bool,
    /// `tart stop` changes nothing.
    stop_fails: bool,
    /// `tart list` gives no answer until its time is over.
    list_hangs: bool,
    verdict_stuck: bool,
    calls: Vec<String>,
}

struct GuardHost {
    m: RefCell<Model>,
    clock: FakeClock,
    anchor: String,
    vm: String,
    /// The clock at which the daemon's loop is told to end.
    end: Option<WallTime>,
    /// The guest's side of a whole proof; without it no proof gets far.
    net: Option<proof_tests::GuestNet>,
}

impl Runner for GuardHost {
    fn run_input(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError> {
        let call = format!("{name} {}", args.join(" ")).trim().to_owned();
        let mut h = self.m.borrow_mut();
        h.calls.push(call.clone());
        let err = |m: &str| Err(RunError::new(Some(1), m));
        let c = call.as_str();
        if let Some(net) = &self.net
            && let Some(out) = net.command(ctx, &self.clock, c, stdin.unwrap_or_default(), &h)
        {
            return Ok(out);
        }
        if h.ps_fails && c.contains("/bin/ps ") {
            return err("ps: no answer");
        }
        if c == "/sbin/ifconfig bridge100"
            && let Some(left) = h.lost_after_reads
        {
            h.lost_after_reads = left.checked_sub(1);
            if left == 0 {
                h.bridges_fail = true;
                h.vm_runs = false;
                h.softnet = String::new();
                h.member = true;
            }
        }
        if h.bridges_fail && c == "/sbin/ifconfig bridge100" {
            return err("ifconfig: no answer");
        }
        if c == "/sbin/ifconfig -l" {
            let second = if h.second.is_some() {
                " bridge101 vmenet1"
            } else {
                ""
            };
            return Ok(format!("lo0 en0 bridge0 bridge100 vmenet0{second}"));
        }
        if let Some(member) = h.second {
            match c {
                "/sbin/ifconfig bridge101" => {
                    let member = if member {
                        "\tmember: vmenet1 flags=3<LEARNING,DISCOVER>\n"
                    } else {
                        ""
                    };
                    return Ok(format!(
                        "bridge101: flags=8a63<UP> mtu 1500\n\tinet {SECOND_GW} netmask 0xfffffff8 broadcast 192.168.97.111\n{member}"
                    ));
                }
                "/sbin/ifconfig vmenet1" => return Ok("vmenet1: flags=8963<UP>".into()),
                "/sbin/ifconfig bridge101 deletem vmenet1" => {
                    h.second = Some(false);
                    return Ok(String::new());
                }
                "/sbin/ifconfig bridge101 addm vmenet1" => {
                    h.second = Some(true);
                    return Ok(String::new());
                }
                _ => {}
            }
        }
        if c == "/sbin/ifconfig bridge100" {
            let mut out = format!(
                "bridge100: flags=8a63<UP> mtu 1500\n\tinet {TEST_GW} netmask 0xffffff00 broadcast 192.168.64.255\n"
            );
            if h.member {
                out += "\tmember: vmenet0 flags=10803<LEARNING,DISCOVER,PRIVATE,CSUM>\n";
            }
            if h.cache {
                out += "\tAddress cache:\n\t    5a:94:ef:e4:c:72 Vlan1 vmenet0 1200 flags=0<>\n";
            }
            return Ok(out);
        }
        if c == "/sbin/ifconfig vmenet0" {
            return Ok("vmenet0: flags=8963<UP>".into());
        }
        if c.starts_with("/bin/launchctl ") && c.ends_with(" list --format json") {
            let left = ctx.remaining().expect("tart list has no time limit");
            if h.list_hangs {
                self.clock.advance(left);
                return err("context deadline exceeded");
            }
            return Ok(format!(
                r#"[{{"Name":"{}","Running":{}}}]"#,
                self.vm, h.vm_runs
            ));
        }
        if c.starts_with("/bin/launchctl ") && c.ends_with(&format!(" stop {}", self.vm)) {
            if h.stop_fails {
                return err("tart: the VM does not stop");
            }
            h.vm_runs = false;
            if !h.other_vm_first {
                h.second = None;
            }
            return Ok(String::new());
        }
        if c == "/sbin/ifconfig bridge100 deletem vmenet0" {
            if h.cut_fails {
                return err("ifconfig: deletem failed");
            }
            h.member = false;
            return Ok(String::new());
        }
        if c == "/sbin/ifconfig bridge100 addm vmenet0" {
            h.member = true;
            return Ok(String::new());
        }
        if c == "/sbin/pfctl -s info" {
            return Ok(if h.pf_on {
                "Status: Enabled for 0 days"
            } else {
                "Status: Disabled"
            }
            .into());
        }
        if c == "/sbin/pfctl -sr" {
            return Ok(if h.main_rule {
                "scrub-anchor \"com.apple/*\" all fragment reassemble\nanchor \"com.apple/*\" all"
            } else {
                ""
            }
            .into());
        }
        if c == format!("/sbin/pfctl -a {} -sr", self.anchor) {
            return Ok(h.rules.clone());
        }
        if c == format!("/sbin/pfctl -a {} -t cp_deny -T show", self.anchor) {
            return Ok(h.table.clone());
        }
        if let Some(p) = c.strip_prefix(&format!("/sbin/pfctl -a {} -f ", self.anchor)) {
            let text = std::fs::read_to_string(p).unwrap();
            let (table, rules) = text.split_once(" }\n").unwrap();
            h.table = table
                .split_once("{ ")
                .unwrap()
                .1
                .split(' ')
                .collect::<Vec<_>>()
                .join("\n");
            h.rules = rules.to_owned();
            return Ok(String::new());
        }
        if c == format!("/sbin/pfctl -a {} -F rules", self.anchor) {
            h.rules = String::new();
            return Ok(String::new());
        }
        if c == format!("/sbin/pfctl -a {} -F Tables", self.anchor) {
            h.table = String::new();
            return Ok(String::new());
        }
        if c.starts_with("/sbin/pfctl -k ") || c == "/sbin/pfctl -s References" {
            return Ok(String::new());
        }
        if c == "/bin/sh -c /sbin/pfctl -E 2>&1" {
            return Ok("Token : 7".into());
        }
        if c == "/usr/bin/env -i LC_ALL=C TZ=UTC /bin/ps -axww -o pid=,lstart=,args=" {
            return Ok(format!(
                "    1 Thu Jan  1 09:00:00 2026     /sbin/launchd\n{}{}\n",
                h.softnet_process, h.softnet
            ));
        }
        if c == "/bin/ps -axww -o pid=,args=" {
            return Ok("    1 /sbin/launchd\n  300 /usr/bin/login\n".into());
        }
        if c == "/usr/sbin/lsof -nP -w +c 0 -Fpcn" {
            return Ok("p1\nclaunchd\nfcwd\nn/\np300\nclogin\nn/dev/ttys000\n".into());
        }
        if c == "/bin/ps -axww -o args=" {
            return Ok(format!("/usr/bin/login\n{}\n", h.softnet));
        }
        err(&format!("fake host: unexpected command {c:?}"))
    }
}

impl Clock for GuardHost {
    fn now(&self) -> WallTime {
        self.clock.now()
    }
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        self.clock.sleep(ctx, d)?;
        if self.end.is_some_and(|end| self.clock.now() >= end) {
            ctx.cancel();
        }
        Ok(())
    }
}

impl MacHost for GuardHost {
    fn pid(&self) -> u32 {
        4242
    }
    fn public_ips(&self, _: &Ctx) -> Option<Result<Vec<Ipv4Addr>, String>> {
        None
    }
    fn host_build(&self, _: &Ctx) -> Option<Result<String, String>> {
        Some(Ok("25G83".into()))
    }
    /// Another VM still has bridge100 and vmenet0, so macOS makes the next.
    fn start_tart(&self, _: &Install, _: &Path, _: &Path, a: &[String]) -> Result<(), String> {
        let block = a.iter().position(|x| x == "--net-softnet-block").unwrap();
        if let Some(net) = &self.net {
            net.boot(a);
        }
        let mut h = self.m.borrow_mut();
        h.second = Some(true);
        h.vm_runs = true;
        if h.other_vm_first {
            return Ok(());
        }
        h.softnet_process = TEST_SOFTNET.replace("300", "901");
        h.softnet = softnet_line(TEST_MAC, &a[block + 1]);
        Ok(())
    }
    fn lookup_user(&self, n: &str) -> Result<(String, String), String> {
        Err(format!("user: unknown user {n}"))
    }
    fn chown(&self, _: &Path, _: i64, _: i64) -> std::io::Result<()> {
        Ok(())
    }
    fn fchown(&self, _: &std::fs::File, _: i64, _: i64) -> std::io::Result<()> {
        Ok(())
    }
    fn lchown(&self, _: &Path, _: i64, _: i64) -> std::io::Result<()> {
        Ok(())
    }
    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        if self.m.borrow().verdict_stuck && p.ends_with(VERDICT_FILE) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        std::fs::remove_file(p)
    }
    fn root_lock(&self, _: &Path) -> Result<RootLock, String> {
        Ok(RootLock::fake())
    }
    fn executable(&self) -> Result<PathBuf, String> {
        Err("none".into())
    }
    fn free_bytes(&self, _: &Path) -> Result<i64, String> {
        Ok(500 << 30)
    }
    fn file_uid(&self, _: &Path) -> std::io::Result<u32> {
        Ok(0)
    }
    fn proof_net(&self) -> &dyn ProofNet {
        match &self.net {
            Some(net) => net,
            None => &crate::fake::FakeNet,
        }
    }
}

fn softnet_line(mac: &str, block: &str) -> String {
    format!(
        "{} --vm-fd 3 --vm-mac-address {mac} --block {block}",
        Path::new(TEST_BIN).join(SOFTNET_EXE).display()
    )
}

fn now() -> WallTime {
    chrono::Local::now().fixed_offset()
}

/// guard_test.go `guardFixture`, for any instance.
fn fixture(dir: &Path, id: &InstanceId) -> Daemon<GuardHost> {
    let mut n = MacNames::at(id, dir.join("root"), dir.join("plist"));
    n.paths.bin = PathBuf::from(TEST_BIN);
    std::fs::create_dir_all(&n.paths.state).unwrap();
    let gw: IpAddr = TEST_GW.parse().unwrap();
    let deny4: Vec<Ipv4Addr> = vec!["203.0.113.7".parse().unwrap()];
    let deny: Vec<IpAddr> = deny4.iter().map(|a| IpAddr::V4(*a)).collect();
    let raw = rules("bridge100", Some(gw), &deny, &[]).unwrap();
    let mut t: Vec<String> = FIXED_DENY.iter().map(|s| (*s).to_owned()).collect();
    t.push("203.0.113.7".into());
    let table = t.join("\n");
    let block = softnet_block(&deny4);
    let host = GuardHost {
        m: RefCell::new(Model {
            member: true,
            cache: true,
            pf_on: true,
            main_rule: true,
            rules: raw.clone(),
            table: table.clone(),
            softnet: softnet_line(TEST_MAC, &block),
            softnet_process: TEST_SOFTNET.into(),
            vm_runs: true,
            ..Model::default()
        }),
        clock: FakeClock::at(now()),
        anchor: n.anchor.clone(),
        vm: n.vm.clone(),
        end: None,
        net: None,
    };
    let inst = Install {
        owner: "earnerowner".into(),
        owner_uid: 501,
        tart_home: dir.display().to_string(),
        mac: TEST_MAC.into(),
        tart: TART_PIN.version.into(),
        softnet: SOFTNET_PIN.version.into(),
        ..Install::default()
    };
    let desired = Desired {
        bridge: "bridge100".into(),
        port: TEST_PORT.into(),
        gateway: Some(gw),
        subnet: Some("192.168.64.0/24".parse().unwrap()),
        softnet_block: block,
        rules: normalize_rules(&raw),
        table: normalize_table(&table),
        started_at: GoTime::at(now()),
        softnet_process: TEST_SOFTNET
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    };
    let proven = Proven {
        at: GoTime::at(now()),
        host_build: "25G83".into(),
        tart: TART_PIN.version.into(),
        softnet: SOFTNET_PIN.version.into(),
        green: true,
    };
    let s = |f: &str| n.paths.state.join(f);
    write_json(&s(INSTALL_FILE), &inst, 0o644).unwrap();
    write_json(&s(DESIRED_FILE), &desired, 0o644).unwrap();
    write_json(&s(VERDICT_FILE), &proven, 0o644).unwrap();
    write_atomic(&s(DENY_FILE), format_deny(&deny).as_bytes(), 0o644).unwrap();
    Daemon::new(n, host, Box::new(|_| {}))
}

fn did(d: &Daemon<GuardHost>, c: &str) -> bool {
    d.h.m.borrow().calls.iter().any(|x| x == c)
}

#[test]
fn pass_connects_only_an_exact_proven_match() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    d.h.m.borrow_mut().member = false;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(
        (st.network.as_str(), st.fence.as_str()),
        (NET_CONNECTED, FENCE_HELD),
        "{st:?}"
    );
    assert!(st.changes.as_ref().is_none_or(|c| c.is_empty()), "{st:?}");
    assert!(
        did(&d, "/sbin/ifconfig bridge100 addm vmenet0"),
        "{:?}",
        d.h.m.borrow().calls
    );
    let got: Status = read_json(&d.n.paths.state.join(STATUS_FILE)).unwrap();
    assert_eq!(got.network, NET_CONNECTED);
}

#[test]
fn pass_at_boot_cuts_before_it_checks() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    d.pass(&Ctx::background(), true);
    let calls = d.h.m.borrow().calls.clone();
    let pos = |c: &str| calls.iter().position(|x| x == c);
    let cut = pos("/sbin/ifconfig bridge100 deletem vmenet0").expect("no cut");
    let add = pos("/sbin/ifconfig bridge100 addm vmenet0").expect("no add");
    let first = calls
        .iter()
        .position(|c| c.starts_with("/sbin/pfctl") || c.starts_with("/bin/ps"))
        .expect("no check");
    assert!(cut < first && first < add, "{calls:?}");
}

#[test]
fn pass_cuts_on_every_drift() {
    type Breaker = fn(&mut Model);
    let cases: [(&str, Breaker); 6] = [
        ("pf-off", |h| h.pf_on = false),
        ("main-ruleset", |h| h.main_rule = false),
        ("rules", |h| {
            h.rules = h.rules.replacen(
                "block drop in quick log on bridge100 inet from any to <cp_deny>",
                "pass in quick on bridge100 inet from any to <cp_deny>",
                1,
            )
        }),
        ("table", |h| h.table += "\n198.51.100.1"),
        ("softnet", |h| h.softnet += " --allow 192.168.1.0/24"),
        ("wrong-gateway", |h| {
            h.rules = h
                .rules
                .replace(&format!(" to {TEST_GW} "), " to 192.168.64.9 ")
        }),
    ];
    for (want, break_it) in cases {
        let t = tempfile::tempdir().unwrap();
        let mut d = fixture(t.path(), &InstanceId::DEFAULT);
        break_it(&mut d.h.m.borrow_mut());
        let st = d.pass(&Ctx::background(), false);
        assert_eq!(
            (st.network.as_str(), st.fence.as_str()),
            (NET_DISCONNECTED, FENCE_CUT),
            "{want}: {st:?}"
        );
        assert!(
            st.changes
                .as_ref()
                .is_some_and(|c| c.iter().any(|x| x == want)),
            "{want}: {st:?}"
        );
        assert!(
            did(&d, "/sbin/ifconfig bridge100 deletem vmenet0") && !d.h.m.borrow().member,
            "{want}"
        );
    }
}

#[test]
fn pass_without_install_is_absent() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    std::fs::remove_file(d.n.paths.state.join(INSTALL_FILE)).unwrap();
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.network, NET_ABSENT, "{st:?}");
}

#[test]
fn second_instance_reads_only_its_own_anchor() {
    let t = tempfile::tempdir().unwrap();
    let id = InstanceId::parse("work-2").unwrap();
    let mut d = fixture(t.path(), &id);
    d.h.m.borrow_mut().member = false;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.network, NET_CONNECTED, "{st:?}");
    let calls = d.h.m.borrow().calls.clone();
    assert!(
        calls
            .iter()
            .any(|c| c == "/sbin/pfctl -a com.apple/cashpilot-vm-work-2 -sr"),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|c| c.contains("com.apple/cashpilot-vm ") || c.ends_with("com.apple/cashpilot-vm")), "{calls:?}");
}

/// The guard launchd starts after `d` ends: the same files and the same
/// running guest, nothing of the old process's memory.
fn restarted(d: Daemon<GuardHost>) -> Daemon<GuardHost> {
    d.h.m.borrow_mut().calls.clear();
    Daemon::new(d.n, d.h, Box::new(|_| {}))
}

fn assert_kept_off(d: &mut Daemon<GuardHost>, boot: bool) {
    let st = d.pass(&Ctx::background(), boot);
    assert_eq!(
        (st.network.as_str(), st.fence.as_str()),
        (NET_DISCONNECTED, FENCE_UNPROVEN),
        "{st:?}"
    );
    assert!(!d.h.m.borrow().member);
    assert!(!did(d, "/sbin/ifconfig bridge100 addm vmenet0"));
}

fn set_mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_restarted_guard_keeps_a_withdrawn_verdict_withdrawn() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    let state = d.n.paths.state.clone();
    d.h.m.borrow_mut().verdict_stuck = true;
    let pf = d.prove(&Ctx::background());
    assert!(!pf.green, "{pf:?}");
    // The old green verdict is still there, and everything else matches.
    let old: Proven = read_json(&state.join(VERDICT_FILE)).unwrap();
    assert!(old.green);
    assert_kept_off(&mut d, false);

    let mut d = restarted(d);
    assert_kept_off(&mut d, true);
    assert_kept_off(&mut d, false);

    // A new green verdict takes the mark away, for this guard and the next.
    d.h.m.borrow_mut().verdict_stuck = false;
    d.clear_revoked().unwrap();
    assert!(!state.join(REVOKED_FILE).exists());
    let mut d = restarted(d);
    let st = d.pass(&Ctx::background(), true);
    assert_eq!(st.network, NET_CONNECTED, "{st:?}");
}

#[test]
fn a_proof_does_not_start_when_the_old_verdict_cannot_be_withdrawn() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    let state = d.n.paths.state.clone();
    set_mode(&state, 0o500);
    let pf = d.prove(&Ctx::background());
    assert!(!pf.green);
    assert!(
        pf.why.starts_with("the old proof could not be withdrawn: "),
        "{}",
        pf.why
    );
    assert_kept_off(&mut d, false);

    // The next guard cannot write either, so it does not trust the verdict.
    let mut d = restarted(d);
    assert_kept_off(&mut d, true);
    // As soon as the folder can be written, the mark is saved.
    set_mode(&state, 0o700);
    assert_kept_off(&mut d, false);
    assert!(state.join(REVOKED_FILE).exists());
    let mut d = restarted(d);
    assert_kept_off(&mut d, true);
}

#[test]
fn a_start_proves_again_when_the_verdict_is_withdrawn() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    let state = d.n.paths.state.clone();
    std::fs::write(state.join(REVOKED_FILE), "").unwrap();
    std::fs::create_dir_all(t.path().join("vms").join(&d.n.vm)).unwrap();
    std::fs::write(d.n.vm_dir(t.path()).join("config.json"), "{}").unwrap();
    d.h.m.borrow_mut().vm_runs = true;
    d.start(&Ctx::background());
    assert!(
        state.join(crate::names::PROOF_FILE).exists(),
        "no proof ran: {:?}",
        d.h.m.borrow().calls
    );
}

/// The Secure VM went off, by the app's Stop button or by itself, and macOS
/// gave bridge100 and vmenet0 to another VM. The guard's record still has them.
fn another_vm_has_the_names(d: &Daemon<GuardHost>) {
    let mut h = d.h.m.borrow_mut();
    h.vm_runs = false;
    h.softnet = String::new();
    h.softnet_process = String::new();
    h.cache = false;
    h.member = true;
    h.calls.clear();
}

/// No command changed any port, and the other VM is still on its bridge.
fn assert_no_port_touched(d: &Daemon<GuardHost>) {
    let h = d.h.m.borrow();
    assert!(
        !h.calls
            .iter()
            .any(|c| c.contains(" deletem ") || c.contains(" addm ")),
        "{:?}",
        h.calls
    );
    assert!(h.member);
}

fn stopped_by_name(d: &Daemon<GuardHost>) -> bool {
    let end = format!(" stop {}", d.n.vm);
    d.h.m.borrow().calls.iter().any(|c| c.ends_with(&end))
}

#[test]
fn a_starting_guard_leaves_a_port_with_a_stale_name_alone() {
    let t = tempfile::tempdir().unwrap();
    let d = fixture(t.path(), &InstanceId::DEFAULT);
    another_vm_has_the_names(&d);
    let mut d = restarted(d);
    let st = d.pass(&Ctx::background(), true);
    assert_eq!(st.network, NET_OFF, "{st:?}");
    assert_no_port_touched(&d);
}

/// The whole daemon, from its start to its third regular check.
#[test]
fn the_secure_vm_starts_next_to_another_vm() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    std::fs::create_dir_all(d.n.vm_dir(t.path())).unwrap();
    std::fs::write(d.n.vm_dir(t.path()).join("config.json"), "{}").unwrap();
    another_vm_has_the_names(&d);
    d.h.end = Some(d.h.clock.now() + chrono::Duration::seconds(250));
    d.run_daemon(&Ctx::background()).unwrap();

    let h = d.h.m.borrow();
    assert!(
        !h.calls
            .iter()
            .any(|c| c.contains("deletem vmenet0") || c.contains("addm vmenet0")),
        "{:?}",
        h.calls
    );
    assert!(h.member);
    // Our own port was cut until its fence was there, and then connected.
    let pos = |c: &str| {
        h.calls
            .iter()
            .position(|x| x.starts_with(c))
            .expect("missing")
    };
    let cut = pos("/sbin/ifconfig bridge101 deletem vmenet1");
    let fence = pos(&format!("/sbin/pfctl -a {} -f ", d.n.anchor));
    let add = pos("/sbin/ifconfig bridge101 addm vmenet1");
    assert!(cut < fence && fence < add, "{:?}", h.calls);
    assert_eq!(h.second, Some(true));
    let desired: Desired = read_json(&d.n.paths.state.join(DESIRED_FILE)).unwrap();
    assert_eq!(
        (desired.port.as_str(), desired.softnet_process.as_str()),
        ("vmenet1", "901 Thu Jan 1 10:00:00 2026")
    );
}

#[test]
fn the_regular_check_leaves_another_vm_alone_after_the_stop_button() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.network, NET_CONNECTED, "{st:?}");
    // Stop ends Tart only; the same guard goes on with its checks.
    another_vm_has_the_names(&d);
    for _ in 0..3 {
        d.h.clock.advance(crate::daemon::GUARD_INTERVAL);
        let st = d.pass(&Ctx::background(), false);
        assert_eq!(
            (st.network.as_str(), st.reason.as_str()),
            (NET_OFF, "the Secure VM is not running"),
            "{st:?}"
        );
        assert_no_port_touched(&d);
    }
    assert!(!stopped_by_name(&d));
}

#[test]
fn a_softnet_of_another_vm_does_not_prove_the_saved_port() {
    let pid = |p: &str| TEST_SOFTNET.replace("300", p);
    for (what, process) in [
        ("another process", pid("301")),
        (
            "the same pid, used again",
            TEST_SOFTNET.replace("10:00:00", "10:00:01"),
        ),
    ] {
        for boot in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let mut d = fixture(t.path(), &InstanceId::DEFAULT);
            another_vm_has_the_names(&d);
            {
                let mut h = d.h.m.borrow_mut();
                h.softnet_process = process.clone();
                h.softnet = softnet_line("5a:94:ef:00:00:01", "@host");
            }
            let st = d.pass(&Ctx::background(), boot);
            assert_eq!(st.network, NET_OFF, "{what}: {st:?}");
            assert_no_port_touched(&d);
        }
    }
}

#[test]
fn a_failed_proof_leaves_another_vm_alone() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    another_vm_has_the_names(&d);
    let pf = d.prove(&Ctx::background());
    assert!(!pf.green, "{pf:?}");
    assert_no_port_touched(&d);
}

#[test]
fn unreadable_bridges_do_not_cut_another_vm() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    another_vm_has_the_names(&d);
    d.h.m.borrow_mut().bridges_fail = true;
    d.pass(&Ctx::background(), false);
    let pf = d.prove(&Ctx::background());
    assert!(!pf.green, "{pf:?}");
    assert_no_port_touched(&d);
}

/// Nobody can tell whose port it is or whether the Secure VM runs: no port is
/// touched, and the Secure VM is stopped by its name.
#[test]
fn an_unknown_owner_stops_the_secure_vm_and_touches_no_port() {
    for boot in [true, false] {
        let t = tempfile::tempdir().unwrap();
        let mut d = fixture(t.path(), &InstanceId::DEFAULT);
        {
            let mut h = d.h.m.borrow_mut();
            h.cache = false;
            h.ps_fails = true;
        }
        let st = d.pass(&Ctx::background(), boot);
        assert!(!d.h.m.borrow().vm_runs, "{st:?}");
        assert!(stopped_by_name(&d));
        assert_no_port_touched(&d);
        // Whether it stopped cannot be read either, so it is not called off.
        assert_ne!(st.network, NET_OFF, "{st:?}");
    }
}

/// The Secure VM runs, but its softnet is gone and no bridge knows its MAC.
#[test]
fn a_running_secure_vm_without_a_port_of_its_own_is_stopped() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    another_vm_has_the_names(&d);
    d.h.m.borrow_mut().vm_runs = true;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.network, NET_OFF, "{st:?}");
    assert!(stopped_by_name(&d));
    assert_no_port_touched(&d);
}

/// The bridge forgets the guest's MAC when it is quiet and after each cut.
/// The saved port is then still ours, because its softnet still runs.
#[test]
fn a_port_proven_by_its_softnet_is_still_cut() {
    let quiet = || {
        let t = tempfile::tempdir().unwrap();
        let d = fixture(t.path(), &InstanceId::DEFAULT);
        d.h.m.borrow_mut().cache = false;
        (t, d)
    };
    let cut = "/sbin/ifconfig bridge100 deletem vmenet0";

    // A guard that starts cuts first, checks, and connects again.
    let (_t, mut d) = quiet();
    let st = d.pass(&Ctx::background(), true);
    assert!(did(&d, cut));
    assert_eq!(st.network, NET_CONNECTED, "{st:?}");

    // A changed fence.
    let (_t, mut d) = quiet();
    d.h.m.borrow_mut().pf_on = false;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.fence, FENCE_CUT, "{st:?}");
    assert!(did(&d, cut) && !d.h.m.borrow().member);

    // Bridges that cannot be read.
    let (_t, mut d) = quiet();
    d.h.m.borrow_mut().bridges_fail = true;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.fence, FENCE_CUT, "{st:?}");
    assert!(did(&d, cut) && !d.h.m.borrow().member);

    // A proof that fails.
    let (_t, mut d) = quiet();
    d.h.m.borrow_mut().verdict_stuck = true;
    let pf = d.prove(&Ctx::background());
    assert!(!pf.green, "{pf:?}");
    assert!(did(&d, cut) && !d.h.m.borrow().member);

    // A cut that fails stops the VM.
    let (_t, mut d) = quiet();
    d.h.m.borrow_mut().cut_fails = true;
    let st = d.pass(&Ctx::background(), true);
    assert!(stopped_by_name(&d) && !d.h.m.borrow().vm_runs, "{st:?}");
}

/// A MAC on a bridge is proof by itself, also when no process can be read.
#[test]
fn a_port_with_the_guests_mac_is_cut_without_a_process_list() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    d.h.m.borrow_mut().ps_fails = true;
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.fence, FENCE_CUT, "{st:?}");
    assert!(did(&d, "/sbin/ifconfig bridge100 deletem vmenet0") && !d.h.m.borrow().member);
}

/// vmenet1 shows while the Secure VM starts, but it is another VM's: the port
/// goes back to its bridge, no fence is loaded on it, and the start failed.
#[test]
fn a_start_gives_back_the_port_of_a_vm_that_came_first() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    let state = d.n.paths.state.clone();
    let before = std::fs::read(state.join(DESIRED_FILE)).unwrap();
    std::fs::create_dir_all(d.n.vm_dir(t.path())).unwrap();
    std::fs::write(d.n.vm_dir(t.path()).join("config.json"), "{}").unwrap();
    another_vm_has_the_names(&d);
    d.h.m.borrow_mut().other_vm_first = true;
    let e = d.start_vm(&Ctx::background(), &crate::start::StartOptions::default());
    assert_eq!(e, Err(crate::daemon::DErr::PortAmbiguous));
    assert!(stopped_by_name(&d));
    let h = d.h.m.borrow();
    assert!(!h.vm_runs);
    assert_eq!(h.second, Some(true), "{:?}", h.calls);
    assert!(h.member);
    assert!(!h.calls.iter().any(|c| c.contains(" -f ")), "{:?}", h.calls);
    assert_eq!(std::fs::read(state.join(DESIRED_FILE)).unwrap(), before);
}

/// The names go to another VM between the check and the connect.
#[test]
fn a_failed_second_read_does_not_cut_another_vm() {
    let t = tempfile::tempdir().unwrap();
    let mut d = fixture(t.path(), &InstanceId::DEFAULT);
    {
        let mut h = d.h.m.borrow_mut();
        h.cache = false;
        h.member = false;
        h.lost_after_reads = Some(1);
    }
    let st = d.pass(&Ctx::background(), false);
    assert!(d.h.m.borrow().bridges_fail, "the second read did not come");
    assert_eq!(st.network, NET_OFF, "{st:?}");
    assert_no_port_touched(&d);
}

/// The report of the own public IP is asked for again once it is old, and also
/// when its time is still to come, because the clock went back since.
#[test]
fn an_own_ip_report_from_the_future_counts_as_missing() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-05-01T10:00:00+02:00").unwrap();
    for (seconds, asked) in [
        (0, false),
        (299, false),
        (300, true),
        (-1, true),
        (-4000, true),
    ] {
        let t = tempfile::tempdir().unwrap();
        let n = MacNames::at(
            &InstanceId::DEFAULT,
            t.path().join("root"),
            t.path().join("plist"),
        );
        std::fs::create_dir_all(&n.paths.state).unwrap();
        let deny = n.paths.state.join(DENY_FILE);
        std::fs::write(&deny, format_deny(&["203.0.113.7"])).unwrap();
        let mut h = crate::fake::FakeHost::new();
        h.public = Some(vec!["203.0.113.8".parse().unwrap()]);
        h.clock = FakeClock::at(at + chrono::Duration::seconds(seconds));
        let mut d = Daemon::new(n, h, Box::new(|_| {}));
        d.last_own_ip = Some(at);
        d.own_ip_changed(&Ctx::background()).unwrap();
        let text = std::fs::read_to_string(&deny).unwrap();
        assert_eq!(text.contains("203.0.113.8"), asked, "{seconds} s: {text}");
    }
}

/// A Tart that does not answer and a VM that does not stop: the proof ends, its
/// status tells that the VM may be online, and the cleanup tries one stop.
#[test]
fn a_tart_that_hangs_does_not_hold_up_the_end_of_a_proof() {
    for hangs in [true, false] {
        let t = tempfile::tempdir().unwrap();
        let mut d = fixture(t.path(), &InstanceId::DEFAULT);
        another_vm_has_the_names(&d);
        {
            let mut h = d.h.m.borrow_mut();
            h.vm_runs = true;
            h.stop_fails = true;
            h.list_hangs = hangs;
        }
        let stops = |d: &Daemon<GuardHost>| {
            let end = format!(" stop {}", d.n.vm);
            let h = d.h.m.borrow();
            h.calls.iter().filter(|c| c.ends_with(&end)).count()
        };
        let pf = d.prove(&Ctx::background());
        assert!(!pf.green, "{pf:?}");
        let st: Status = read_json(&d.n.paths.state.join(STATUS_FILE)).unwrap();
        assert!(!st.proving, "{st:?}");
        assert_eq!(
            (st.network.as_str(), st.fence.as_str()),
            (NET_CONNECTED, FENCE_UNKNOWN),
            "{st:?}"
        );
        assert_eq!(stops(&d), 1);
        // The next pass does not give up.
        d.pass(&Ctx::background(), false);
        assert_eq!(stops(&d), 2);
        d.pass(&Ctx::background(), false);
        assert_eq!(stops(&d), 3);
        assert_no_port_touched(&d);
    }
}
