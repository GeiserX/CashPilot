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
    // The one owner command besides `tart stop` in these tests.
    let tart = crate::names::tart_exe(&n.paths.bin).display().to_string();
    let args = crate::host::as_owner_args(&inst, &n.paths.bin, &[tart, "list".into()]);
    h.answer(&format!("/bin/launchctl {}", args.join(" ")), Ok(&list));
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
    assert!(d.h.calls.borrow().contains(&sr));
    assert!(flushes(&d).is_empty());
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
