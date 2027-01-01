//! The fence's pf rules after the Secure VM went off.

use crate::daemon::Daemon;
use crate::fake::FakeHost;
use crate::names::{DENY_FILE, INSTALL_FILE, MacNames};
use crate::pf::{format_deny, rules};
use crate::status::{Install, NET_OFF};
use cashpilot_securevm_core::{Ctx, InstanceId, write_json};
use std::path::Path;

const MAC: &str = "5a:94:ef:e4:0c:72";
/// A bridge that another VM uses.
const TAKEN: &str =
    "\tinet 192.168.64.1 netmask 0xffffff00\n\tmember: vmenet0 flags=3<LEARNING,DISCOVER>\n";
/// A bridge without a VM.
const FREE: &str = "\tinet 192.168.64.1 netmask 0xffffff00\n";

/// The start of a Tart command that runs as the owner.
fn owner_cmd(n: &MacNames, inst: &Install, verb: &str) -> String {
    let tart = crate::names::tart_exe(&n.paths.bin).display().to_string();
    let args = crate::host::as_owner_args(inst, &n.paths.bin, &[tart, verb.into()]);
    format!("/bin/launchctl {}", args.join(" "))
}

/// An installed Secure VM with its rules on bridge100. `vm` is what `tart list`
/// answers for it, `lsof` what the check for its open files answers, and
/// `bridges` the bridges that macOS has now.
fn daemon(
    dir: &Path,
    id: &str,
    vm: Option<bool>,
    lsof: Result<&str, (i32, &str)>,
    bridges: &[(&str, &str)],
) -> Daemon<FakeHost> {
    let n = MacNames::at(
        &InstanceId::parse(id).unwrap(),
        dir.join("root"),
        dir.join("plist"),
    );
    std::fs::create_dir_all(&n.paths.state).unwrap();
    let inst = Install {
        owner: "alice".into(),
        owner_uid: 501,
        tart_home: dir.display().to_string(),
        mac: MAC.into(),
        ..Install::default()
    };
    write_json(&n.paths.state.join(INSTALL_FILE), &inst, 0o644).unwrap();
    std::fs::write(n.paths.state.join(DENY_FILE), format_deny(&["203.0.113.7"])).unwrap();
    std::fs::create_dir_all(n.vm_dir(dir)).unwrap();
    std::fs::write(n.vm_dir(dir).join("config.json"), "{}").unwrap();

    let h = FakeHost::new();
    let list = match vm {
        Some(running) => format!(r#"[{{"Name":"{}","Running":{running}}}]"#, n.vm),
        None => "[]".into(),
    };
    h.answer(&owner_cmd(&n, &inst, "list"), Ok(&list));
    h.answer("/usr/sbin/lsof ", lsof);
    h.answer("/sbin/pfctl -s info", Ok("Status: Enabled for 0 days"));
    let text = rules("bridge100", Some("192.168.64.1".parse().unwrap()), &[], &[]).unwrap();
    let (_, text) = text.split_once('\n').unwrap();
    h.answer(&format!("/sbin/pfctl -a {} -sr", n.anchor), Ok(text));
    let names: Vec<&str> = bridges.iter().map(|(name, _)| *name).collect();
    h.answer(
        "/sbin/ifconfig -l",
        Ok(&format!("lo0 en0 {}", names.join(" "))),
    );
    for (name, lines) in bridges {
        h.answer(
            &format!("/sbin/ifconfig {name}"),
            Ok(&format!("{name}: flags=8a63<UP> mtu 1500\n{lines}")),
        );
    }
    Daemon::new(n, h, Box::new(|_| {}))
}

fn flushes(d: &Daemon<FakeHost>) -> Vec<String> {
    let calls = d.h.calls.borrow();
    calls
        .iter()
        .filter(|c| c.contains(" -F "))
        .cloned()
        .collect()
}

#[test]
fn rules_on_a_bridge_that_another_vm_took_are_cleared() {
    for (id, anchor) in [
        ("default", "com.apple/cashpilot-vm"),
        ("work-2", "com.apple/cashpilot-vm-work-2"),
    ] {
        for vm in [None, Some(false)] {
            let t = tempfile::tempdir().unwrap();
            let mut d = daemon(t.path(), id, vm, Ok("p1\n"), &[("bridge100", TAKEN)]);
            let st = d.pass(&Ctx::background(), false);
            assert_eq!(st.network, NET_OFF, "{st:?}");
            // Its own anchor only, and no states, NAT rules or other anchor.
            assert_eq!(
                flushes(&d),
                [
                    format!("/sbin/pfctl -a {anchor} -F rules"),
                    format!("/sbin/pfctl -a {anchor} -F Tables"),
                ]
            );
        }
    }
}

/// Nobody is fenced by the rules, so they stay until the next start.
#[test]
fn rules_on_a_bridge_that_nobody_uses_stay() {
    for (what, bridges) in [
        ("no bridge", &[][..]),
        ("an empty bridge", &[("bridge100", FREE)][..]),
        ("a VM on another bridge", &[("bridge101", TAKEN)][..]),
    ] {
        let t = tempfile::tempdir().unwrap();
        let mut d = daemon(t.path(), "default", None, Ok("p1\n"), bridges);
        let st = d.pass(&Ctx::background(), false);
        assert_eq!(st.network, NET_OFF, "{what}: {st:?}");
        assert!(flushes(&d).is_empty(), "{what}: {:?}", flushes(&d));
    }
}

#[test]
fn an_empty_anchor_is_left_alone() {
    let t = tempfile::tempdir().unwrap();
    let taken = [("bridge100", TAKEN)];
    let mut d = daemon(t.path(), "default", None, Ok("p1\n"), &taken);
    let sr = format!("/sbin/pfctl -a {} -sr", d.n.anchor);
    d.h.answers.borrow_mut().retain(|(p, _)| *p != sr);
    d.pass(&Ctx::background(), false);
    assert!(flushes(&d).is_empty());
    // Nothing more is asked once the rules were read and are empty.
    assert_eq!(d.h.calls.borrow().last(), Some(&sr));
}

/// The fence stays while the VM runs, does not stop, still holds its disk, or
/// cannot be checked.
#[test]
fn a_vm_that_is_not_confirmed_off_keeps_its_rules() {
    let located = format!("{TAKEN}\tAddress cache:\n\t\t{MAC} Vlan1 vmenet0 1200 flags=0<>\n");
    for (what, vm, lsof) in [
        ("runs", Some(true), Ok("p1\n")),
        (
            "holds its disk",
            None,
            Ok("p77\nctart\nn/x/vms/CashPilot-VM/disk.img\n"),
        ),
        ("cannot be checked", None, Err((1, "lsof: no answer"))),
    ] {
        for lines in [TAKEN, located.as_str()] {
            let t = tempfile::tempdir().unwrap();
            let bridges = [("bridge100", lines)];
            let mut d = daemon(t.path(), "default", vm, lsof, &bridges);
            let st = d.pass(&Ctx::background(), false);
            assert_ne!(st.network, NET_OFF, "{what}: {st:?}");
            assert!(flushes(&d).is_empty(), "{what}: {:?}", flushes(&d));
        }
    }
}

/// What changes at one moment of the pass.
struct Change {
    what: &'static str,
    /// The command that runs for the last time before the change, and how
    /// often it runs until then.
    after: (usize, String),
    /// The command that answers something else from then on.
    command: String,
    answer: Result<String, (i32, &'static str)>,
    /// What the repeated pass must do about it.
    then: String,
}

/// The ways in which the Secure VM shows up again, `after` a command.
fn comebacks(d: &Daemon<FakeHost>, after: &(usize, String)) -> Vec<Change> {
    let inst = d.load_install().unwrap();
    let stop = owner_cmd(&d.n, &inst, "stop");
    vec![
        Change {
            what: "it runs",
            after: after.clone(),
            command: owner_cmd(&d.n, &inst, "list"),
            answer: Ok(format!(r#"[{{"Name":"{}","Running":true}}]"#, d.n.vm)),
            then: stop.clone(),
        },
        Change {
            what: "nobody can tell",
            after: after.clone(),
            command: "/usr/sbin/lsof ".into(),
            answer: Err((1, "lsof: no answer")),
            then: stop,
        },
        Change {
            what: "its guest is on the bridge",
            after: after.clone(),
            command: "/sbin/ifconfig bridge100".into(),
            answer: Ok(format!(
                "bridge100: flags=8a63<UP> mtu 1500\n{TAKEN}\tAddress cache:\n\t\t{MAC} Vlan1 vmenet0 1200 flags=0<>\n"
            )),
            then: "/sbin/ifconfig bridge100 deletem vmenet0".into(),
        },
    ]
}

/// Runs one pass for each way; `check` sees the commands up to the repeat.
fn with_each_comeback(after: impl Fn(&str) -> (usize, String), check: impl Fn(&str, &[String])) {
    for i in 0..3 {
        let t = tempfile::tempdir().unwrap();
        let mut d = daemon(
            t.path(),
            "default",
            None,
            Ok("p1\n"),
            &[("bridge100", TAKEN)],
        );
        let c = comebacks(&d, &after(&d.n.anchor)).swap_remove(i);
        let answer = c
            .answer
            .map_err(|(code, m)| cashpilot_securevm_core::RunError::new(Some(code), m));
        d.h.later
            .borrow_mut()
            .push((c.after.0, c.after.1, c.command, answer));
        let st = d.pass(&Ctx::background(), false);
        assert!(d.h.later.borrow().is_empty(), "{}: no change", c.what);
        assert_ne!(st.network, NET_OFF, "{}: {st:?}", c.what);
        let calls = d.h.calls.borrow();
        // The same pass looked again and acted, without the wait for the next.
        let acted = calls.iter().position(|x| x.starts_with(&c.then));
        let acted = acted.unwrap_or_else(|| panic!("{}: {calls:?}", c.what));
        check(c.what, &calls[..acted]);
    }
}

/// The Secure VM starts outside the daemon after it was found off.
#[test]
fn a_secure_vm_that_comes_back_before_the_flush_keeps_its_rules() {
    // The pass itself reads the rules first, the clearing is the second.
    with_each_comeback(
        |anchor| (2, format!("/sbin/pfctl -a {anchor} -sr")),
        |what, calls| {
            assert!(
                !calls.iter().any(|c| c.contains(" -F ")),
                "{what}: {calls:?}"
            );
        },
    );
}

/// The small gap between the last look and the flush.
#[test]
fn a_secure_vm_that_comes_back_at_the_flush_gets_its_fence_again() {
    with_each_comeback(
        |anchor| (1, format!("/sbin/pfctl -a {anchor} -F Tables")),
        |what, calls| {
            let pos = |part: &str| calls.iter().position(|c| c.contains(part));
            let flush = pos(" -F Tables").expect("no flush");
            let load = pos(" -f ").unwrap_or_else(|| panic!("{what}: {calls:?}"));
            assert!(flush < load, "{what}: {calls:?}");
            // States from the gap end as well.
            assert!(pos("pfctl -k 192.168.64.0/24").is_some_and(|k| load < k));
        },
    );
}

/// The Secure VM runs without a port of its own, is stopped, and its old
/// bridge belongs to another VM.
#[test]
fn rules_are_cleared_also_after_the_guard_stopped_the_vm() {
    let t = tempfile::tempdir().unwrap();
    let taken = [("bridge100", TAKEN)];
    let mut d = daemon(t.path(), "default", Some(true), Ok("p1\n"), &taken);
    let inst = d.load_install().unwrap();
    d.h.later.borrow_mut().push((
        1,
        owner_cmd(&d.n, &inst, "stop"),
        owner_cmd(&d.n, &inst, "list"),
        Ok("[]".into()),
    ));
    let st = d.pass(&Ctx::background(), false);
    assert_eq!(st.network, NET_OFF, "{st:?}");
    assert_eq!(flushes(&d).len(), 2, "{:?}", d.h.calls.borrow());
}

/// The log tells only what happened, and the next pass tries again.
#[test]
fn rules_that_pf_kept_are_not_called_cleared() {
    for fails in [true, false] {
        let t = tempfile::tempdir().unwrap();
        let taken = [("bridge100", TAKEN)];
        let mut d = daemon(t.path(), "default", None, Ok("p1\n"), &taken);
        if fails {
            let flush = format!("/sbin/pfctl -a {} -F rules", d.n.anchor);
            d.h.answer(&flush, Err((1, "pfctl: busy")));
        }
        let log = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let seen = log.clone();
        d.logf = Box::new(move |line| *seen.borrow_mut() += line);
        d.pass(&Ctx::background(), false);
        let log = log.take();
        assert_eq!(log.contains("could not clear"), fails, "{log}");
        assert_eq!(log.contains("are cleared"), !fails, "{log}");
        d.pass(&Ctx::background(), false);
        assert_eq!(flushes(&d).len(), if fails { 2 } else { 4 });
    }
}
