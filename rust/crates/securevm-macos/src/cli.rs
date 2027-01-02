//! `--macvm daemon|install|remove` (`internal/macvm/cli.go` `Main`).

use crate::daemon::Daemon;
use crate::host::MacHost;
use crate::install::InstallRequest;
use crate::names::MacNames;
use crate::remove::RemoveRequest;
use cashpilot_securevm_core::goflag::{FlagSet, Parsed};
use cashpilot_securevm_core::{
    Ctx, DEFAULT_ID, INSTANCE_FLAG, InstanceId, gojson, spells_instance_flag,
};
use std::io::Write;
use std::net::IpAddr;

/// cli.go:21 `Flag`.
pub const FLAG: &str = "macvm";

/// Go's `log.New(os.Stderr, "", log.LstdFlags)` line: local date and time,
/// then the message, then a newline unless it has one.
pub fn std_log_line(now: chrono::DateTime<chrono::Local>, msg: &str) -> String {
    let mut s = format!("{} {msg}", now.format("%Y/%m/%d %H:%M:%S"));
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn flag_set(role: &str, app_version: &str) -> FlagSet {
    let mut fs = FlagSet::new(&format!("macvm {role}"));
    fs.string("owner", "", "the user the VM belongs to")
        .string("tart-home", "", "the owner's Tart folder")
        .string("tools", "", "the owner's tool cache")
        .string("deny", "", "extra addresses to block, comma separated")
        .string("app-version", app_version, "the app's version")
        .string(INSTANCE_FLAG, DEFAULT_ID, "the Secure VM to act on");
    fs
}

/// The instance a role acts on. `remove` deletes it, so it also refuses a
/// command line that may mean another one: operands, a second instance flag,
/// or one that was taken as another flag's value.
fn instance_of(
    role: &str,
    args: &[String],
    fs: &FlagSet,
    p: &Parsed,
) -> Result<InstanceId, String> {
    let id = InstanceId::parse(p.get(fs, INSTANCE_FLAG)).map_err(|e| e.to_string())?;
    if role != "remove" {
        return Ok(id);
    }
    if let Some(x) = p.rest.first() {
        return Err(format!(
            "remove takes no argument {}, so it removed nothing",
            gojson_quote(x)
        ));
    }
    let written = args.iter().filter(|a| spells_instance_flag(a)).count();
    if written != usize::from(p.values.contains_key(INSTANCE_FLAG)) {
        return Err("it is not clear which --instance to remove, so remove removed nothing".into());
    }
    Ok(id)
}

/// cli.go:28 `Main` with its host, root check and context given: the test
/// seam. `--instance <slug>` picks a non-default instance; without it every
/// name and path is Go's.
#[allow(clippy::too_many_arguments)]
pub fn main_with<H: MacHost>(
    role: &str,
    args: &[String],
    app_version: &str,
    euid: u32,
    host: impl FnOnce(&InstanceId) -> (MacNames, H),
    ctx: &Ctx,
    logf: Box<dyn Fn(&str)>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    if euid != 0 {
        let _ = writeln!(stderr, "the Secure VM's admin step must run as root");
        return 2;
    }
    let fs = flag_set(role, app_version);
    let p = match fs.parse(args) {
        Ok(p) => p,
        Err(e) => {
            let _ = write!(stderr, "{}", e.output);
            return 2;
        }
    };
    let id = match instance_of(role, args, &fs, &p) {
        Ok(id) => id,
        Err(e) => {
            let _ = writeln!(stderr, "{e}");
            return 2;
        }
    };
    let (names, h) = host(&id);
    let mut d = Daemon::new(names, h, logf);
    match role {
        "daemon" => {
            if let Err(e) = d.run_daemon(ctx) {
                d.logf(format!("daemon: {e}"));
                return 1;
            }
            0
        }
        "install" => {
            let mut extra: Vec<IpAddr> = Vec::new();
            for s in p.get(&fs, "deny").split(',') {
                let s = s.trim();
                if s.is_empty() {
                    continue;
                }
                match s.parse::<IpAddr>() {
                    Ok(a) => extra.push(a),
                    Err(_) => {
                        let _ = writeln!(stderr, "--deny: {}", parse_addr_err(s));
                        return 2;
                    }
                }
            }
            let req = InstallRequest {
                owner: p.get(&fs, "owner").into(),
                tart_home: p.get(&fs, "tart-home").into(),
                tools: p.get(&fs, "tools").into(),
                deny: extra,
                app_ver: p.get(&fs, "app-version").into(),
            };
            if let Err(e) = d.install(ctx, req) {
                let _ = writeln!(stderr, "{e}");
                return 1;
            }
            0
        }
        "remove" => {
            let rep = d.remove(
                ctx,
                RemoveRequest {
                    owner: p.get(&fs, "owner").into(),
                    tart_home: p.get(&fs, "tart-home").into(),
                    tools: p.get(&fs, "tools").into(),
                },
            );
            // json.NewEncoder(stdout).Encode: compact, HTML-escaped, newline.
            match gojson::marshal(&rep) {
                Ok(b) => {
                    let _ = stdout.write_all(b.as_bytes());
                    let _ = stdout.write_all(b"\n");
                    0
                }
                Err(e) => {
                    let _ = writeln!(stderr, "{e}");
                    1
                }
            }
        }
        _ => {
            let _ = writeln!(
                stderr,
                "unknown role {}: daemon, install or remove",
                gojson_quote(role)
            );
            2
        }
    }
}

fn gojson_quote(s: &str) -> String {
    cashpilot_securevm_core::goflag::go_quote(s)
}

/// netip.ParseAddr's error for text that is no address. Go names the exact
/// fault; this keeps its frame (`ParseAddr("x"): ...`) with the generic
/// reason, since only the frame and the exit code reach the app.
pub fn parse_addr_err(s: &str) -> String {
    let why = if s.contains(':') {
        "unable to parse IP"
    } else if s.contains('.') {
        "IPv4 address too short"
    } else {
        "unable to parse IP"
    };
    format!("ParseAddr({}): {why}", gojson_quote(s))
}

/// The product entry: `runMacVMMain(role, args)` on macOS.
#[cfg(target_os = "macos")]
pub fn macvm_main(role: &str, args: &[String], app_version: &str) -> i32 {
    let ctx = crate::real::term_ctx();
    let logf: Box<dyn Fn(&str)> = Box::new(|m: &str| {
        let _ = std::io::stderr().write_all(std_log_line(chrono::Local::now(), m).as_bytes());
    });
    main_with(
        role,
        args,
        app_version,
        crate::real::geteuid(),
        |id| (MacNames::product(id), crate::real::RealMacHost::default()),
        &ctx,
        logf,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// securevm_other.go: `--macvm runs only on macOS`.
#[cfg(not(target_os = "macos"))]
pub fn macvm_main(_role: &str, _args: &[String], _app_version: &str) -> i32 {
    eprintln!("--macvm runs only on macOS");
    2
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::fake::FakeHost;
    use std::path::Path;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn at(root: &Path) -> impl FnOnce(&InstanceId) -> (MacNames, FakeHost) + '_ {
        move |id| {
            let mut n = MacNames::at(
                id,
                root.join("SecureVM"),
                root.join("org.cashpilot.securevm.plist"),
            );
            n.paths.sharing_plist = root.join("sharing.plist");
            (n, FakeHost::new())
        }
    }

    fn call(role: &str, args: &[&str], euid: u32, root: &Path) -> (i32, String, String) {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let rc = main_with(
            role,
            &a(args),
            "4.0.0",
            euid,
            at(root),
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        (
            rc,
            String::from_utf8(o).unwrap(),
            String::from_utf8(e).unwrap(),
        )
    }

    #[test]
    fn exit_codes_and_messages_like_go() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            call("install", &[], 501, d.path()),
            (
                2,
                String::new(),
                "the Secure VM's admin step must run as root\n".into()
            )
        );
        let (rc, _, e) = call("install", &["--nope"], 0, d.path());
        assert_eq!(rc, 2);
        assert!(e.starts_with("flag provided but not defined: -nope\nUsage of macvm install:\n  -app-version string\n    \tthe app's version (default \"4.0.0\")\n"), "{e}");
        assert_eq!(
            call("upgrade", &[], 0, d.path()),
            (
                2,
                String::new(),
                "unknown role \"upgrade\": daemon, install or remove\n".into()
            )
        );
        assert_eq!(
            call("install", &["--deny", "203.0.113.9, nope"], 0, d.path()),
            (
                2,
                String::new(),
                "--deny: ParseAddr(\"nope\"): unable to parse IP\n".into()
            )
        );
        let (rc, _, e) = call("install", &["--instance", "Bad_Slug"], 0, d.path());
        assert_eq!(rc, 2, "{e}");
        let (rc, _, e) = call("install", &["--owner", "bob"], 0, d.path());
        assert_eq!((rc, e.as_str()), (1, "user: unknown user bob\n"));
    }

    #[test]
    fn remove_reports_json_and_exits_zero() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("SecureVM");
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("state/internet-sharing.orig"), "absent").unwrap();
        std::fs::write(root.join("state/pf-token"), "tok9\n").unwrap();
        std::fs::write(d.path().join("org.cashpilot.securevm.plist"), "x").unwrap();
        std::fs::write(d.path().join("sharing.plist"), "y").unwrap();
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let host = |id: &InstanceId| {
            let (n, h) = at(d.path())(id);
            h.answer(
                "/bin/launchctl print",
                Err((113, "launchctl print: exit status 113")),
            );
            (n, h)
        };
        let rc = main_with(
            "remove",
            &[],
            "4.0.0",
            0,
            host,
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        assert_eq!(rc, 0);
        let s = d.path().display().to_string();
        let want = format!(
            "{{\"removed\":[\"the guard daemon org.cashpilot.securevm\",\"the pf anchor com.apple/cashpilot-vm\",\"CashPilot Club's pf reference\",\"softnet's DHCP setting in {s}/sharing.plist\",\"{s}/org.cashpilot.securevm.plist\",\"{s}/SecureVM\"],\"kept\":null,\"left\":null}}\n"
        );
        assert_eq!(String::from_utf8(o).unwrap(), want);
        assert!(e.is_empty());
        assert!(!d.path().join("sharing.plist").exists());
        assert!(!root.exists());
    }

    #[test]
    fn remove_of_a_second_instance_touches_only_its_names() {
        let d = tempfile::tempdir().unwrap();
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let host = |id: &InstanceId| {
            let n = MacNames::product(id);
            let mut n2 = MacNames::at(
                id,
                d.path().join(n.paths.root.file_name().unwrap()),
                d.path().join(n.paths.plist.file_name().unwrap()),
            );
            n2.paths.sharing_plist = d.path().join("sharing.plist");
            let h = FakeHost::new();
            h.answer("/bin/launchctl print", Err((113, "gone")));
            (n2, h)
        };
        let rc = main_with(
            "remove",
            &a(&["--instance", "work-2"]),
            "4.0.0",
            0,
            host,
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        assert_eq!(rc, 0);
        let out = String::from_utf8(o).unwrap();
        assert!(
            out.contains("the guard daemon org.cashpilot.securevm.work-2"),
            "{out}"
        );
        assert!(
            out.contains("the pf anchor com.apple/cashpilot-vm-work-2"),
            "{out}"
        );
        assert!(
            !out.contains("\"the pf anchor com.apple/cashpilot-vm\""),
            "{out}"
        );
    }

    /// The instance `role` picks for `args`, or `None` when it refuses the
    /// command line with exit code 2 before it touches a host.
    fn picked(role: &str, args: &[&str]) -> Option<String> {
        let d = tempfile::tempdir().unwrap();
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let got = std::cell::RefCell::new(None);
        let rc = main_with(
            role,
            &a(args),
            "4.0.0",
            0,
            |id: &InstanceId| {
                *got.borrow_mut() = Some(id.to_string());
                let (n, h) = at(d.path())(id);
                h.answer("/bin/launchctl print", Err((113, "gone")));
                (n, h)
            },
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        let got = got.into_inner();
        assert_eq!(got.is_none(), rc == 2, "{role} {args:?}: {rc}");
        got
    }

    #[test]
    fn instance_flag_has_the_boundaries_of_the_other_flags() {
        let some = |s: &str| Some(s.to_owned());
        for role in ["install", "remove"] {
            assert_eq!(picked(role, &[]), some("default"));
            assert_eq!(picked(role, &["--owner", "alice"]), some("default"));
            assert_eq!(picked(role, &["--instance=default"]), some("default"));
            assert_eq!(picked(role, &["-instance", "second"]), some("second"));
            assert_eq!(
                picked(role, &["--owner", "alice", "--instance=second"]),
                some("second")
            );
            assert_eq!(picked(role, &["--instance"]), None);
            assert_eq!(picked(role, &["--instance="]), None);
            assert_eq!(picked(role, &["--instance", "--owner", "alice"]), None);
        }
        // Another flag's value and an operand stay what they are.
        assert_eq!(
            picked("install", &["--app-version", "--instance=second"]),
            some("default")
        );
        assert_eq!(
            picked("install", &["ignored", "--instance=second"]),
            some("default")
        );
    }

    #[test]
    fn remove_refuses_a_command_line_that_may_name_another_instance() {
        for args in [
            &["ignored", "--instance=second"][..],
            &["second"],
            &["--", "--instance", "second"],
            &["--instance=second", "third"],
            &["--instance=second", "--instance=third"],
            &["--owner", "--instance=second"],
            &["--app-version", "--instance", "--owner", "alice"],
        ] {
            assert_eq!(picked("remove", args), None, "{args:?}");
        }
        assert_eq!(picked("remove", &["--"]), Some("default".into()));
    }

    /// `--macvm remove` of the default instance on a fake host whose
    /// process list answers `ps`.
    fn remove_default(d: &Path, args: &[&str], ps: &str) -> (i32, String) {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let home = d.display().to_string();
        let host = |id: &InstanceId| {
            let (n, mut h) = at(d)(id);
            h.uid = ("501".into(), home);
            h.answer("/bin/launchctl print", Err((113, "gone")));
            h.answer("/bin/ps -axww -o args=", Ok(ps));
            (n, h)
        };
        let rc = main_with(
            "remove",
            &a(args),
            "4.0.0",
            0,
            host,
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        assert!(e.is_empty(), "{}", String::from_utf8_lossy(&e));
        (rc, String::from_utf8(o).unwrap())
    }

    fn installed_default(d: &Path) {
        let root = d.join("SecureVM");
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("state/internet-sharing.orig"), "absent").unwrap();
        std::fs::write(d.join("org.cashpilot.securevm.plist"), "x").unwrap();
        std::fs::write(d.join("sharing.plist"), "y").unwrap();
    }

    #[test]
    fn remove_of_default_does_not_report_a_sibling_vm_as_its_leftover() {
        let d = tempfile::tempdir().unwrap();
        installed_default(d.path());
        let sibling =
            "/opt/tart run CashPilot-VM-work --no-audio\n/opt/tart run CashPilot-VM-work\n";
        let (rc, out) = remove_default(d.path(), &[], sibling);
        assert_eq!(rc, 0);
        let s = d.path().display().to_string();
        // Byte for byte Go's report for a clean removal.
        assert_eq!(
            out,
            format!(
                "{{\"removed\":[\"the guard daemon org.cashpilot.securevm\",\"the pf anchor com.apple/cashpilot-vm\",\"softnet's DHCP setting in {s}/sharing.plist\",\"{s}/org.cashpilot.securevm.plist\",\"{s}/SecureVM\"],\"kept\":null,\"left\":null}}\n"
            )
        );
        // Positive control: the default's own VM still counts.
        let d = tempfile::tempdir().unwrap();
        installed_default(d.path());
        let ours = "/opt/tart run CashPilot-VM --no-audio\n/opt/tart run CashPilot-VM\n";
        let (_, out) = remove_default(d.path(), &[], ours);
        assert!(
            out.ends_with(
                "\"left\":[\"a process: /opt/tart run CashPilot-VM --no-audio\",\"a process: /opt/tart run CashPilot-VM\"]}\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn remove_without_a_record_keeps_the_fence_of_a_vm_that_still_runs() {
        let d = tempfile::tempdir().unwrap();
        installed_default(d.path());
        let root = d.path().join("SecureVM");
        std::fs::write(root.join("state/install.json"), "not json").unwrap();
        let tart = crate::names::tart_exe(&root.join("bin"));
        let ps = format!("{} run CashPilot-VM --no-audio\n", tart.display());
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let host = |id: &InstanceId| {
            let (n, mut h) = at(d.path())(id);
            h.answer("/bin/launchctl print", Err((113, "gone")));
            h.answer("/bin/ps -axww -o args=", Ok(&ps));
            let c = calls.clone();
            h.on_run = Some(Box::new(move |l| c.borrow_mut().push(l.to_owned())));
            (n, h)
        };
        let rc = main_with(
            "remove",
            &[],
            "4.0.0",
            0,
            host,
            &Ctx::background(),
            Box::new(|_| {}),
            &mut o,
            &mut e,
        );
        assert_eq!(rc, 0);
        let calls = calls.borrow();
        let any = |s: &str| calls.iter().any(|c| c.contains(s));
        assert!(any("/usr/bin/pkill -f "), "{calls:?}");
        assert!(!any(" -F all"), "{calls:?}");
        assert!(root.join("state/install.json").exists());
        assert!(d.path().join("org.cashpilot.securevm.plist").exists());
        let rep: crate::RemoveReport = serde_json::from_slice(&o).unwrap();
        assert!(
            rep.left.as_ref().is_some_and(|l| l[0]
                == "CashPilot-VM did not stop, so CashPilot Club kept its fence: its Tart process still runs"),
            "{rep:?}"
        );
    }

    #[test]
    fn the_saved_plist_is_handed_to_a_sibling_without_a_state_folder() {
        let d = tempfile::tempdir().unwrap();
        installed_default(d.path());
        std::fs::create_dir(d.path().join("SecureVM-work")).unwrap();
        let (_, out) = remove_default(d.path(), &[], "");
        assert_eq!(
            std::fs::read_to_string(d.path().join("SecureVM-work/state/internet-sharing.orig"))
                .unwrap_or_default(),
            "absent",
            "{out}"
        );
        assert!(!d.path().join("SecureVM").exists(), "{out}");
    }

    #[test]
    fn the_saved_plist_stays_when_it_cannot_be_handed_over() {
        // A state path that is a file, and a folder where the copy goes.
        for blocked in ["state", "state/internet-sharing.orig/x"] {
            let d = tempfile::tempdir().unwrap();
            installed_default(d.path());
            let at = d.path().join("SecureVM-work").join(blocked);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, "").unwrap();
            let orig = d.path().join("SecureVM/state/internet-sharing.orig");
            let (_, out) = remove_default(d.path(), &[], "");
            assert_eq!(
                std::fs::read_to_string(&orig).unwrap_or_default(),
                "absent",
                "{out}"
            );
            let rep: crate::RemoveReport = serde_json::from_str(&out).unwrap();
            assert!(
                rep.left.is_some_and(|l| l[0].starts_with(&format!(
                    "{} could not be handed to another Secure VM, so CashPilot Club kept it: ",
                    orig.display()
                ))),
                "{out}"
            );
            assert!(!d.path().join("SecureVM/bin").exists());
        }
    }

    #[test]
    fn shared_plist_and_caches_stay_while_another_instance_is_installed() {
        for other in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let d = d.path().canonicalize().unwrap();
            installed_default(&d);
            let tart = d.join("tart");
            let tools = d.join("tools");
            let ipsw = crate::image::ipsw_path(&tart);
            std::fs::create_dir_all(ipsw.parent().unwrap()).unwrap();
            std::fs::write(&ipsw, "i").unwrap();
            std::fs::create_dir_all(&tools).unwrap();
            let work_state = d.join("SecureVM-work/state");
            if other {
                std::fs::create_dir_all(&work_state).unwrap();
            }
            let (t, tl) = (tart.display().to_string(), tools.display().to_string());
            let args = ["--owner", "alice", "--tart-home", &t, "--tools", &tl];
            let (rc, out) = remove_default(&d, &args, "");
            assert_eq!(rc, 0, "{out}");
            let sp = d.join("sharing.plist");
            let rep: crate::RemoveReport = serde_json::from_str(&out).unwrap();
            let removed = rep.removed.clone().unwrap_or_default();
            let kept = rep.kept.clone().unwrap_or_default();
            let is = |v: &[String], p: &Path| v.iter().any(|x| x == &p.display().to_string());
            assert!(!d.join("SecureVM").exists(), "{out}");
            if other {
                assert!(sp.exists(), "{out}");
                assert_eq!(
                    std::fs::read_to_string(work_state.join("internet-sharing.orig")).unwrap(),
                    "absent"
                );
                assert_eq!(
                    kept,
                    vec![
                        format!("{}: {}", sp.display(), crate::remove::SHARED_KEPT),
                        format!("{}: {}", ipsw.display(), crate::remove::SHARED_KEPT),
                        format!("{tl}: {}", crate::remove::SHARED_KEPT),
                    ],
                    "{out}"
                );
                assert!(!is(&removed, &ipsw) && !is(&removed, &tools), "{out}");
                assert!(!out.contains("softnet's DHCP setting"), "{out}");
                assert!(rep.left.is_none(), "{out}");
            } else {
                assert!(!sp.exists(), "{out}");
                assert!(rep.kept.is_none(), "{out}");
                assert!(is(&removed, &ipsw) && is(&removed, &tools), "{out}");
                assert!(
                    removed.contains(&format!("softnet's DHCP setting in {}", sp.display())),
                    "{out}"
                );
            }
        }
    }

    #[test]
    fn std_log_line_like_go() {
        use chrono::TimeZone;
        let t = chrono::Local.with_ymd_and_hms(2026, 5, 1, 9, 3, 7).unwrap();
        assert_eq!(
            std_log_line(t, "daemon: x"),
            "2026/05/01 09:03:07 daemon: x\n"
        );
    }
}
