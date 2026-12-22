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

const TEST_MAC: &str = "5a:94:ef:e4:0c:72";
const TEST_GW: &str = "192.168.64.1";
const TEST_BIN: &str = "/Library/Application Support/CashPilot/SecureVM/bin";
const TEST_PORT: &str = "vmenet0";

#[derive(Default)]
struct Model {
    member: bool,
    cache: bool,
    pf_on: bool,
    main_rule: bool,
    rules: String,
    table: String,
    softnet: String,
    cut_fails: bool,
    vm_runs: bool,
    verdict_stuck: bool,
    calls: Vec<String>,
}

struct GuardHost {
    m: RefCell<Model>,
    clock: FakeClock,
    anchor: String,
    vm: String,
}

impl Runner for GuardHost {
    fn run_input(
        &self,
        _: &Ctx,
        _: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError> {
        let call = format!("{name} {}", args.join(" ")).trim().to_owned();
        let mut h = self.m.borrow_mut();
        h.calls.push(call.clone());
        let err = |m: &str| Err(RunError::new(Some(1), m));
        let c = call.as_str();
        if c == "/sbin/ifconfig -l" {
            return Ok("lo0 en0 bridge0 bridge100 vmenet0".into());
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
            return Ok(format!(
                r#"[{{"Name":"{}","Running":{}}}]"#,
                self.vm, h.vm_runs
            ));
        }
        if c.starts_with("/bin/launchctl ") && c.ends_with(&format!(" stop {}", self.vm)) {
            h.vm_runs = false;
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
        self.clock.sleep(ctx, d)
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
    fn start_tart(&self, _: &Install, _: &Path, _: &Path, _: &[String]) -> Result<(), String> {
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
        &crate::fake::FakeNet
    }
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
            softnet: format!(
                "{} --vm-fd 3 --vm-mac-address {TEST_MAC} --block {block}",
                Path::new(TEST_BIN).join(SOFTNET_EXE).display()
            ),
            ..Model::default()
        }),
        clock: FakeClock::at(now()),
        anchor: n.anchor.clone(),
        vm: n.vm.clone(),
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
