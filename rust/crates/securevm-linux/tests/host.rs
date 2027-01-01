//! The engine of the app against a folder that stands for the computer: the files root writes, a
//! worker, and the programs that Desktop starts.
#![cfg(unix)]

use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    Placement, SecureVmBindings, SecureVmStatus, SecureVmTerms, Tri, VmDeploy,
};
use cashpilot_desktop_app::securevm_sweep::{HostCopy, HostScan};
use cashpilot_securevm_core::{Ctx, InstanceId};
use cashpilot_securevm_linux::client::{
    Answer, Container, DeployError, Presence, Removal, Target, WorkerError, WorkerStatus,
};
use cashpilot_securevm_linux::files::{Route, parse_install, parse_status};
use cashpilot_securevm_linux::host::{Ended, Host, Machine};
use cashpilot_securevm_linux::status::HostView;
use cashpilot_securevm_linux::{LinuxAppSpec, LinuxVmEngine, client};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const UID: u32 = 1000;
const BOOT: &str = "00000000-0000-4000-8000-000000000001";
const INSTALL: &str = "abababababababababababababababab";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RECORD: &str = "var/lib/cashpilot-vm-desktop/install.json";
const REPORT: &str = "run/cashpilot-vm-status/status.json";
const RESULT: &str = "run/cashpilot-vm-status/remove.json";
const WRAPPER: &str = "usr/local/sbin/cashpilot-vm-desktop";
const SUDO_REMOVE: &str = "sudo /usr/local/sbin/cashpilot-vm-desktop remove";

type Run = Box<dyn FnMut(&[String]) -> std::io::Result<Ended> + Send>;

/// What the computer answers now.
struct Facts {
    x86_64: bool,
    kvm: bool,
    uid: u32,
    uptime: Option<f64>,
    locked: Result<bool, String>,
    view: Result<HostView, String>,
    worker: Result<Answer, WorkerError>,
    asked: usize,
    /// The containers in the VM.
    inside: Vec<String>,
    /// What the worker answers instead of the truth.
    presence: Option<Result<Presence, WorkerError>>,
    deploy: Option<DeployError>,
    remove: Option<Result<Removal, WorkerError>>,
    /// The user saved the settings of the earners.
    saved: bool,
    /// The catalog lets this one in no longer.
    unlisted: &'static str,
    /// The files of root belong to somebody else.
    foreign: bool,
    calls: Vec<String>,
    ran: Vec<String>,
    run: Run,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Facts>>, PathBuf);

impl Machine for Fake {
    fn x86_64(&self) -> bool {
        self.0.lock().unwrap().x86_64
    }
    fn uid(&self) -> u32 {
        self.0.lock().unwrap().uid
    }
    /// The test writes the files of root, and is not root.
    fn root_uid(&self) -> u32 {
        use std::os::unix::fs::MetadataExt;
        let own = std::fs::metadata(&self.1).unwrap().uid();
        own + u32::from(self.0.lock().unwrap().foreign)
    }
    fn kvm(&self) -> bool {
        self.0.lock().unwrap().kvm
    }
    fn uptime(&self) -> Option<f64> {
        self.0.lock().unwrap().uptime
    }
    fn boot_id(&self) -> Option<String> {
        Some(BOOT.to_owned())
    }
    fn lock_held(&self, _: &Path) -> Result<bool, String> {
        self.0.lock().unwrap().locked.clone()
    }
    fn host_view(&self, _: &str) -> Result<HostView, String> {
        self.0.lock().unwrap().view.clone()
    }
    fn ask(&self, _: &Target, _: &Path, _: u32) -> Result<Answer, WorkerError> {
        let mut facts = self.0.lock().unwrap();
        facts.asked += 1;
        facts.worker.clone()
    }
    fn presence(&self, _: &Target, _: &Path, _: u32, slug: &str) -> Result<Presence, WorkerError> {
        let mut facts = self.0.lock().unwrap();
        facts.calls.push(format!("ask {slug}"));
        let there = facts.inside.iter().any(|s| s == slug);
        let truth = if there {
            Presence::There
        } else {
            Presence::Absent
        };
        facts.presence.clone().unwrap_or(Ok(truth))
    }
    fn deploy(
        &self,
        _: &Target,
        _: &Path,
        _: u32,
        slug: &str,
        deploy: &VmDeploy,
    ) -> Result<(), DeployError> {
        let mut facts = self.0.lock().unwrap();
        let body = String::from_utf8_lossy(&deploy.body).into_owned();
        facts.calls.push(format!("deploy {body}"));
        if let Some(why) = facts.deploy.clone() {
            return Err(why);
        }
        facts.inside.push(slug.to_owned());
        Ok(())
    }
    fn remove(&self, _: &Target, _: &Path, _: u32, slug: &str) -> Result<Removal, WorkerError> {
        let mut facts = self.0.lock().unwrap();
        facts.calls.push(format!("remove {slug}"));
        if let Some(answer) = facts.remove.clone() {
            return answer;
        }
        facts.inside.retain(|s| s != slug);
        Ok(Removal::Done)
    }
    fn run(&self, argv: &[String]) -> std::io::Result<Ended> {
        let mut facts = self.0.lock().unwrap();
        facts.ran.push(argv.join(" "));
        (facts.run)(argv)
    }
    fn cache_dir(&self) -> Option<PathBuf> {
        Some(self.1.join("cache"))
    }
}

struct Lab {
    dir: tempfile::TempDir,
    facts: Arc<Mutex<Facts>>,
    sha: String,
    /// The earners on this computer.
    copies: Arc<Mutex<Result<Vec<String>, String>>>,
    app: SecureVmBindings,
}

fn ended(code: i32, stdout: &str, stderr: &str) -> std::io::Result<Ended> {
    Ok(Ended {
        code: Some(code),
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

fn view() -> HostView {
    HostView {
        main_default: Some(Route {
            dev: "eth0".into(),
            gateway: "192.0.2.1".into(),
        }),
        addrs: vec!["192.0.2.10".into()],
    }
}

fn answer(slugs: &[&str], docker: bool) -> Result<Answer, WorkerError> {
    let one = |slug: &&str| Container {
        slug: (*slug).to_owned(),
        name: format!("cashpilot-{slug}"),
        status: "running".to_owned(),
    };
    Ok(Answer {
        status: WorkerStatus {
            docker,
            client_id: "client-1".to_owned(),
        },
        containers: Ok(slugs.iter().map(one).collect()),
    })
}

impl Lab {
    /// A computer that can have the VM, and has none.
    fn new() -> Self {
        Self::at_commit(COMMIT)
    }

    fn at_commit(commit: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let facts = Arc::new(Mutex::new(Facts {
            x86_64: true,
            kvm: true,
            uid: UID,
            uptime: Some(5000.0),
            locked: Ok(false),
            view: Ok(view()),
            worker: answer(&[], true),
            asked: 0,
            inside: Vec::new(),
            presence: None,
            deploy: None,
            remove: None,
            saved: true,
            unlisted: "",
            foreign: false,
            calls: Vec::new(),
            ran: Vec::new(),
            run: Box::new(|_| ended(0, "", "")),
        }));
        let machine = Fake(Arc::clone(&facts), dir.path().to_owned());
        let saved = Arc::clone(&facts);
        let deploys = move |slug: &str, client: &str| {
            if !saved.lock().unwrap().saved {
                return Err("not saved".to_owned());
            }
            Ok(VmDeploy {
                body: format!("{slug} for {client}").into_bytes(),
                hide: Vec::new(),
                timeout: Duration::from_secs(1),
            })
        };
        let host = Host::new(Box::new(machine), dir.path().to_owned(), commit)
            .with_verify_times(Duration::from_millis(60), Duration::from_millis(5))
            .with_deploys(Box::new(deploys));
        let sha = host.script_sha().to_owned();
        let copies: Arc<Mutex<Result<Vec<String>, String>>> = Arc::new(Mutex::new(Ok(Vec::new())));
        let (scanned, listed) = (Arc::clone(&copies), Arc::clone(&copies));
        let scan = move |_: &Ctx| -> Result<HostScan, String> {
            let slugs = scanned.lock().unwrap().clone()?.into_iter();
            let copies = slugs.map(|slug| HostCopy {
                slug,
                ..HostCopy::default()
            });
            Ok(HostScan {
                copies: copies.collect(),
                ..HostScan::default()
            })
        };
        let listing = Arc::clone(&facts);
        let apps = move || -> Vec<LinuxAppSpec> {
            let here = listed.lock().unwrap().clone().unwrap_or_default();
            let all = [("packetstream", "PacketStream"), ("proxyrack", "ProxyRack")];
            let all = all.map(|(slug, name)| LinuxAppSpec {
                slug: slug.to_owned(),
                name: name.to_owned(),
                on_host: here.iter().any(|s| s == slug),
                terms: (slug == "proxyrack").then(rack_terms),
                placement_record: String::new(),
            });
            let unlisted = listing.lock().unwrap().unlisted;
            all.into_iter().filter(|a| a.slug != unlisted).collect()
        };
        let engine = LinuxVmEngine::new(InstanceId::DEFAULT, Box::new(scan), Box::new(apps));
        let engine = Arc::new(engine.with_host(Arc::new(host)));
        let app = SecureVmBindings::new("linux", "en").with_default_engine(engine);
        std::fs::create_dir_all(dir.path().join("run/systemd/system")).unwrap();
        Self {
            dir,
            facts,
            sha,
            copies,
            app,
        }
    }

    /// The same computer with a VM of this user, whose fence is held.
    fn installed() -> Self {
        let lab = Self::new();
        lab.write(RECORD, &lab.record().to_string());
        lab.write(REPORT, &report().to_string());
        lab.write(WRAPPER, "");
        lab.write("usr/local/sbin/cashpilot-vm", "");
        lab
    }

    fn record(&self) -> Value {
        json!({
            "schema": 1, "install_id": INSTALL, "owner_uid": UID, "phase": "ready",
            "step": "ready", "install_pid": 42, "boot_id": BOOT, "script_sha": self.sha,
            "worker_url": "http://10.213.0.6:8081", "net_base": "10.213.0", "ram_mb": 2048,
            "cpus": 2, "disk_gb": 20, "ledger": {
                "pkg_manager": "apt", "pkgs": ["qemu-system-x86", "gone", "-odd;name"],
                "kernel_modules_extra": "", "ip_forward_was": 0, "forward_policy_set": false,
                "firewalld_trusted_before": false, "user_created": true,
                "host_firewall_started": null
            }
        })
    }

    /// As root does: a new file takes the place of the old one.
    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let new = path.with_extension("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(new, path).unwrap();
    }

    fn report(&self, change: impl FnOnce(&mut Value)) {
        let mut report = report();
        change(&mut report);
        self.write(REPORT, &report.to_string());
    }

    fn record_with(&self, name: &str, value: Value) {
        let mut record = self.record();
        record[name] = value;
        self.write(RECORD, &record.to_string());
    }

    fn facts(&self) -> std::sync::MutexGuard<'_, Facts> {
        self.facts.lock().unwrap()
    }

    fn runs(&self, run: impl FnMut(&[String]) -> std::io::Result<Ended> + Send + 'static) {
        self.facts().run = Box::new(run);
    }

    fn status(&self) -> SecureVmStatus {
        self.app.secure_vm_status(&Ctx::background())
    }

    fn place(&self, slug: &str, place: &str) -> Result<(), String> {
        self.app.secure_vm_place(&Ctx::background(), slug, place)
    }

    /// What the worker was told since the last look here.
    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.facts().calls)
    }

    fn undo(&self) -> Result<cashpilot_securevm_core::types::RemoveResult, String> {
        self.app.secure_vm_undo(&Ctx::background())
    }
}

fn report() -> Value {
    json!({
        "schema": 1, "install_id": INSTALL, "boot_id": BOOT, "checked_at": 1796000000,
        "checked_up": 4970.0, "gen": 3, "guard": {"state": "ok", "reason": "match"},
        "tap": "up", "guest": "running", "stopped": false, "host_rules": "ok",
        "internet_ok_up": 4960.0, "guest_internet_up": 4980.5,
        "path": {"uplink": "eth0", "gateway": "192.0.2.1",
                 "main_default": {"dev": "eth0", "gateway": "192.0.2.1"}, "addrs": ["192.0.2.10"]},
        "cuts": [{"at": 1795990000, "reason": "first"}, {"at": 1795991000, "reason": "second"}],
        "last_cut": {"at": 1795991000, "reason": "second"}, "proof_running": false,
        "proof": {"checked_at": 1795999000, "gen": 3, "ok": true, "leak": false, "earners": 0,
                  "lines": [
            "ok    host 192.0.2.10:47801 blocked (reachable from outside the fence)",
            "skip  lan-device 192.0.2.20:445 blocked, but proves nothing",
            "ok    internet https://example.org/ by name",
            "      managed containers: 0",
            "note  the guest's own LAN fence is not needed yet",
            "      worker health: ok"]}
    })
}

fn say(key: &str, args: &[(&str, &str)]) -> String {
    let text = i18n::t("en", key, args);
    assert_ne!(text, key, "the text is there");
    text
}

/// Each thing that this computer lacks has its own sentence, and Install says the same.
#[test]
fn the_page_says_what_this_computer_lacks() {
    let lab = Lab::new();
    let st = lab.status();
    assert!(st.available && !st.installed && !st.leftovers && !st.unfinished);
    assert_eq!(
        (st.network.as_str(), st.fence.as_str()),
        ("absent", "unproven")
    );
    assert_eq!((st.cost.memory_gb, st.cost.download_gb), (2.0, 0.0));
    let refused = |lab: &Lab, key: &str| {
        let st = lab.status();
        assert_eq!((st.available, st.unavailable), (false, say(key, &[])));
        let ctx = Ctx::background();
        for refused in [
            lab.app.secure_vm_install(&ctx),
            lab.app.secure_vm_start(&ctx),
            lab.undo().map(drop),
        ] {
            assert_eq!(refused.unwrap_err(), say(key, &[]));
        }
        assert_eq!(lab.facts().ran, [""; 0], "nothing ran as root");
    };
    lab.facts().x86_64 = false;
    refused(&lab, "go.linuxvm.needX86");
    lab.facts().x86_64 = true;
    lab.facts().kvm = false;
    refused(&lab, "go.linuxvm.needKVM");
    lab.facts().kvm = true;
    std::fs::remove_dir(lab.dir.path().join("run/systemd/system")).unwrap();
    refused(&lab, "go.linuxvm.needSystemd");

    let lab = Lab::new();
    lab.write("etc/systemd/system/cashpilot-vm.service", "");
    refused(&lab, "go.linuxvm.serverInstall");

    let lab = Lab::installed();
    lab.facts().uid = 1001;
    refused(&lab, "go.linuxvm.otherUser");
    lab.write(RECORD, r#"{"schema": 2, "owner_uid": 1000}"#);
    refused(&lab, "go.linuxvm.otherUser");
}

/// The setting was turned off after the install: the user can still remove the VM.
#[test]
fn a_vm_stays_removable_without_kvm() {
    let lab = Lab::installed();
    lab.facts().kvm = false;
    lab.runs(|_| ended(0, r#"{"removed": ["the VM"], "kept": [], "left": []}"#, ""));
    assert!(lab.status().available);
    assert_eq!(lab.undo().unwrap().removed.unwrap(), ["the VM"]);
}

/// Desktop runs nothing as root. It saves the script and shows the one command.
#[test]
fn install_shows_one_command_and_runs_nothing() {
    let lab = Lab::new();
    lab.app.secure_vm_install(&Ctx::background()).unwrap();
    let command = lab.status().admin_command;
    let script = lab
        .dir
        .path()
        .join(format!("cache/cashpilot/cashpilot-vm-{}", lab.sha));
    let path = script.to_str().unwrap();
    let values = format!("sh '{path}' '{}' '1000' '{COMMIT}'", lab.sha);
    assert!(
        command.starts_with("sudo sh -c '") && command.ends_with(&values),
        "{command}"
    );
    let saved = std::fs::read(&script).unwrap();
    assert_eq!(saved, include_bytes!("../../../../scripts/cashpilot-vm"));
    assert_eq!(lab.facts().ran, [""; 0]);

    // The user ran it: the page shows the steps, and the command goes.
    let mut record = lab.record();
    (record["phase"], record["step"]) = (json!("installing"), json!("image"));
    lab.write(RECORD, &record.to_string());
    lab.facts().locked = Ok(true);
    let st = lab.status();
    assert_eq!(
        (st.busy.as_str(), st.admin_command.as_str()),
        ("install", "")
    );
    assert_eq!(st.step, say("go.linuxvm.step.image", &[]));
    // It stopped half way: Remove is offered, and no second install.
    lab.facts().locked = Ok(false);
    let st = lab.status();
    assert!(st.unfinished && !st.installed && st.busy.is_empty());
    let refused = lab.app.secure_vm_install(&Ctx::background());
    assert_eq!(refused.unwrap_err(), say("go.linuxvm.undoFirst", &[]));

    let unknown = Lab::at_commit("");
    let refused = unknown
        .app
        .secure_vm_install(&Ctx::background())
        .unwrap_err();
    assert!(refused.contains("does not name the commit"), "{refused}");
    assert_eq!(unknown.status().last_error, refused);
}

/// A `TMPDIR` of the user that comes through sudo says neither where root copies the script nor what
/// root runs at the end.
#[test]
fn the_install_command_takes_no_folder_from_the_user() {
    let lab = Lab::new();
    lab.app.secure_vm_install(&Ctx::background()).unwrap();
    let command = lab.status().admin_command;
    let odd = lab.dir.path().join("t\";touch hit;\"");
    std::fs::create_dir(&odd).unwrap();
    // Without root the script itself says no at once.
    let run = std::process::Command::new("sh")
        .args(["-c", command.strip_prefix("sudo ").unwrap()])
        .current_dir(lab.dir.path())
        .env("TMPDIR", &odd)
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(!lab.dir.path().join("hit").exists());
    assert!(command.contains("mktemp -d /tmp/cashpilot-vm.XXXXXX"));
}

#[test]
fn a_good_report_reads_held_and_connected() {
    let lab = Lab::installed();
    let st = lab.status();
    assert_eq!(
        (st.fence.as_str(), st.network.as_str()),
        ("held", "connected")
    );
    assert_eq!((st.reason.as_str(), st.hint.as_str()), ("", ""));
    assert!(st.installed && !st.update_needed);
    assert_eq!(
        st.checked,
        say("go.linuxvm.checkedAgo", &[("seconds", "30")])
    );
    let cuts: Vec<String> = st.cuts.unwrap().into_iter().map(|c| c.reason).collect();
    assert_eq!(cuts, ["second", "first"]);
    let proof = st.proof.unwrap();
    assert!(proof.green);
    let steps: Vec<(String, String)> = proof
        .steps
        .unwrap()
        .into_iter()
        .map(|s| (s.id, s.outcome))
        .collect();
    let expected = [
        ("red", "n/a"),
        ("host", "stayed-green"),
        ("lan-device", "unproven"),
        ("internet", "held"),
        ("guest-lan-fence", "n/a"),
    ];
    assert_eq!(steps, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
    // The page asks every three seconds, the worker every ten.
    lab.status();
    assert_eq!(lab.facts().asked, 1);
}

/// One wrong fact at a time. None of them may read "held".
#[test]
fn held_needs_every_fact() {
    type Change = fn(&mut Value);
    let reports: [(&str, Change, &str, &str); 17] = [
        (
            "another boot",
            |r| r["boot_id"] = json!("x"),
            "unknown",
            "go.linuxvm.otherBoot",
        ),
        (
            "another install",
            |r| r["install_id"] = json!("x"),
            "unknown",
            "go.linuxvm.otherInstall",
        ),
        (
            "no look",
            |r| r["checked_up"] = json!(null),
            "unknown",
            "go.linuxvm.guardSilent",
        ),
        (
            "ahead",
            |r| r["checked_up"] = json!(5001.0),
            "unknown",
            "go.linuxvm.clockAhead",
        ),
        (
            "guard unknown",
            |r| r["guard"]["state"] = json!("unknown"),
            "unknown",
            "go.linuxvm.guardSilent",
        ),
        (
            "stopped",
            |r| {
                r["stopped"] = json!(true);
                r["tap"] = json!("down")
            },
            "cut",
            "go.linuxvm.stopped",
        ),
        ("cut", |r| r["tap"] = json!("down"), "cut", "go.linuxvm.cut"),
        (
            "rules",
            |r| r["host_rules"] = json!("failed"),
            "unknown",
            "go.linuxvm.hostRules",
        ),
        (
            "network",
            |r| r["path"]["addrs"] = json!(["192.0.2.11"]),
            "unknown",
            "go.linuxvm.networkChanged",
        ),
        (
            "route",
            |r| r["path"]["main_default"] = json!(null),
            "unknown",
            "go.linuxvm.networkChanged",
        ),
        (
            "no proof",
            |r| r["proof"] = json!(null),
            "unproven",
            "go.linuxvm.checking",
        ),
        (
            "an old proof",
            |r| r["gen"] = json!(4),
            "unproven",
            "go.linuxvm.checking",
        ),
        (
            "a red proof",
            |r| r["proof"]["ok"] = json!(false),
            "unproven",
            "go.linuxvm.checking",
        ),
        (
            "an odd line",
            |r| r["proof"]["lines"] = json!(["what"]),
            "unproven",
            "go.linuxvm.checking",
        ),
        (
            "guest stopped",
            |r| r["guest"] = json!("stopped"),
            "unproven",
            "go.linuxvm.listingUnread",
        ),
        (
            "guest unknown",
            |r| r["guest"] = json!("unknown"),
            "unproven",
            "go.linuxvm.listingUnread",
        ),
        (
            "a leak lifted",
            |r| {
                r["proof"]["leak"] = json!(true);
                r["gen"] = json!(4)
            },
            "unproven",
            "go.linuxvm.checking",
        ),
    ];
    for (what, change, fence, reason) in reports {
        let lab = Lab::installed();
        lab.report(change);
        let st = lab.status();
        assert_eq!(
            (st.fence.as_str(), st.reason),
            (fence, say(reason, &[])),
            "{what}"
        );
        let hint = if what == "a leak lifted" {
            say("go.linuxvm.lastLeak", &[])
        } else {
            String::new()
        };
        assert_eq!(st.hint, hint, "{what}");
    }
    type FactChange = fn(&mut Facts);
    let facts: [(&str, FactChange, &str); 5] = [
        ("late", |f| f.uptime = Some(4970.0 + 151.0), "unknown"),
        ("no clock", |f| f.uptime = None, "unknown"),
        ("own view", |f| f.view = Err("no ip".into()), "unknown"),
        (
            "silent",
            |f| f.worker = Err(WorkerError::Other("x".into())),
            "unproven",
        ),
        // The proof saw no earner, and there is one.
        (
            "an earner",
            |f| f.worker = answer(&["packetstream"], true),
            "unproven",
        ),
    ];
    for (what, change, fence) in facts {
        let lab = Lab::installed();
        change(&mut lab.facts());
        let st = lab.status();
        assert_eq!(st.fence, fence, "{what}: {}", st.reason);
        assert!(!st.reason.is_empty(), "{what}");
    }
    let lab = Lab::installed();
    lab.report(|r| r["proof"]["earners"] = json!(1));
    lab.facts().worker = answer(&["packetstream"], true);
    assert_eq!(lab.status().fence, "held");
}

/// "Cut" is said only of a link that reads down.
#[test]
fn a_leak_or_a_stop_that_did_not_cut_says_how_to_cut() {
    let by_hand = "sudo cashpilot-vm stop";
    let leak = |r: &mut Value| {
        r["proof"]["leak"] = json!(true);
        r["proof"]["lines"] = json!(["FAIL  host 192.0.2.10:22 answered the guest (reached)"]);
    };
    let lines = "host 192.0.2.10:22 answered the guest (reached)";
    let lab = Lab::installed();
    lab.report(leak);
    let st = lab.status();
    let args = [("lines", lines), ("command", by_hand)];
    assert_eq!(
        (st.fence.as_str(), st.reason),
        ("unknown", say("go.linuxvm.leakUncut", &args))
    );
    assert_eq!(st.proof.unwrap().steps.unwrap()[1].outcome, "leak");
    lab.report(|r| {
        leak(r);
        r["tap"] = json!("down");
    });
    let st = lab.status();
    assert_eq!(
        (st.fence.as_str(), st.reason),
        ("reprove-needed", say("go.linuxvm.leak", &args[..1]))
    );
    let changes: [fn(&mut Value); 3] = [
        |r| r["stopped"] = json!(true),
        |r| r["tap"] = json!("unreadable"),
        |r| r["guard"]["state"] = json!("failed"),
    ];
    for change in changes {
        lab.report(change);
        let st = lab.status();
        let why = say("go.linuxvm.cannotCut", &[("command", by_hand)]);
        assert_eq!((st.fence.as_str(), st.reason), ("unknown", why));
    }
}

#[test]
fn the_network_line_rests_on_three_facts() {
    let lab = Lab::installed();
    let checks = |lab: &Lab| {
        let st = lab.status();
        let states: Vec<Tri> = st.net_checks.unwrap().iter().map(|c| c.state).collect();
        (st.network, st.reason, states)
    };
    lab.report(|r| {
        r["guest"] = json!("unknown");
        r["proof"]["earners"] = json!(1);
    });
    let (network, _, states) = checks(&lab);
    assert_eq!(
        (network.as_str(), states),
        ("unknown", vec![Tri::Unknown; 3])
    );

    let lab = Lab::installed();
    lab.facts().worker = answer(&[], false);
    let (network, reason, states) = checks(&lab);
    assert_eq!(
        (network.as_str(), reason),
        ("disconnected", say("go.linuxvm.noDocker", &[]))
    );
    assert_eq!(states, [Tri::Yes, Tri::No, Tri::Yes]);

    let lab = Lab::installed();
    lab.report(|r| r["guest_internet_up"] = json!(4800.0));
    let (network, reason, _) = checks(&lab);
    assert_eq!(
        (network.as_str(), reason),
        ("disconnected", say("go.linuxvm.noInternet", &[]))
    );

    let lab = Lab::installed();
    lab.facts().worker = Err(WorkerError::BadKey("x".into()));
    let st = lab.status();
    assert_eq!(
        st.net_checks.unwrap()[0].detail,
        say("go.linuxvm.badKey", &[])
    );
}

#[test]
fn a_record_that_cannot_be_read_is_never_taken_for_no_vm() {
    let lab = Lab::installed();
    // A later script, of this user.
    lab.record_with("schema", json!(2));
    let st = lab.status();
    assert!(st.available && st.unfinished && !st.installed);
    // Nobody knows whose it is: no Remove button, but the line for who owns it.
    lab.write(RECORD, "{");
    let st = lab.status();
    assert!(
        !st.available && st.unavailable.contains(SUDO_REMOVE),
        "{}",
        st.unavailable
    );
    // The folder without its record.
    std::fs::remove_file(lab.dir.path().join(RECORD)).unwrap();
    assert!(lab.status().leftovers);
    let lab = Lab::installed();
    lab.record_with("script_sha", json!("c".repeat(64)));
    let st = lab.status();
    assert!(st.installed && st.update_needed);
    // Its worker is asked, so the earners in an older VM can still be named and taken out.
    assert_eq!(lab.facts().asked, 1);
    lab.write(REPORT, "{");
    lab.write(RECORD, &lab.record().to_string());
    assert!(!lab.status().reason.is_empty());
}

#[test]
fn start_and_stop_say_why_root_did_not_run() {
    let lab = Lab::installed();
    let ctx = Ctx::background();
    lab.app.secure_vm_start(&ctx).unwrap();
    lab.app.secure_vm_stop(&ctx).unwrap();
    let wrapper = "pkexec /usr/local/sbin/cashpilot-vm-desktop";
    assert_eq!(
        lab.facts().ran,
        [format!("{wrapper} start"), format!("{wrapper} stop")]
    );

    let line = "sudo /usr/local/sbin/cashpilot-vm-desktop start";
    let no_agent = say("go.linuxvm.noAgent", &[("command", line)]);
    let of =
        |code: &str, detail: &str| say("go.linuxvm.failed", &[("code", code), ("detail", detail)]);
    for (code, stderr, why, shown) in [
        (126, "", say("go.linuxvm.adminCancelled", &[]), ""),
        (127, "", no_agent.clone(), line),
        (3, "", say("go.linuxvm.badWrapper", &[("code", "3")]), ""),
        (
            1,
            "a\ncashpilot-vm: no\n\n",
            of("1", "cashpilot-vm: no"),
            "",
        ),
        (1, "", say("go.linuxvm.failedSilent", &[("code", "1")]), ""),
    ] {
        lab.runs(move |_| ended(code, "", stderr));
        assert_eq!(lab.app.secure_vm_start(&ctx).unwrap_err(), why, "{code}");
        let st = lab.status();
        assert_eq!(
            (st.last_error, st.admin_command.as_str()),
            (why, shown),
            "{code}"
        );
    }
    lab.runs(|_| Err(std::io::ErrorKind::NotFound.into()));
    assert_eq!(lab.app.secure_vm_start(&ctx).unwrap_err(), no_agent);
    // The script is gone: sudo would not help.
    std::fs::remove_file(lab.dir.path().join("usr/local/sbin/cashpilot-vm")).unwrap();
    lab.runs(|_| ended(127, "", ""));
    let broken = lab.app.secure_vm_start(&ctx).unwrap_err();
    assert_eq!(broken, say("go.linuxvm.brokenInstall", &[]));
    assert_eq!(lab.status().admin_command, "");
}

#[test]
fn undo_says_what_it_removed_kept_and_left() {
    let lab = Lab::installed();
    let done = r#"{"removed": ["a"], "kept": [{"what": "b", "undo": "c"}], "left": []}"#;
    let left = r#"{"removed": [], "kept": [], "left": ["d"]}"#;
    lab.runs(move |_| ended(0, done, ""));
    let result = lab.undo().unwrap();
    assert_eq!(result.kept.unwrap(), ["b: c"]);
    lab.runs(move |_| ended(1, left, "x"));
    assert_eq!(lab.undo().unwrap().left.unwrap(), ["d"]);
    assert_eq!(lab.status().last_error, say("go.linuxvm.leftBehind", &[]));

    // The result of an earlier removal is never taken for this one.
    lab.write(RESULT, done);
    lab.runs(|_| ended(0, "", ""));
    assert_eq!(lab.undo().unwrap_err(), say("go.linuxvm.noResult", &[]));
    lab.runs(|_| ended(0, "not JSON", ""));
    assert_eq!(lab.undo().unwrap_err(), say("go.linuxvm.noResult", &[]));
    lab.facts().locked = Ok(true);
    lab.runs(|_| ended(1, "", "x"));
    assert_eq!(lab.undo().unwrap_err(), say("go.linuxvm.otherRunning", &[]));
}

/// No prompt could open. The user runs the line, and the page shows what it did.
#[test]
fn the_page_shows_what_the_users_own_removal_did() {
    let lab = Lab::installed();
    lab.write(RESULT, r#"{"removed": ["old"], "kept": [], "left": []}"#);
    lab.runs(|_| ended(127, "", ""));
    lab.undo().unwrap_err();
    let st = lab.status();
    assert_eq!((st.admin_command.as_str(), st.removal), (SUDO_REMOVE, None));
    assert!(!st.last_error.is_empty());
    lab.write(RESULT, r#"{"removed": [], "kept": [], "left": ["x"]}"#);
    let st = lab.status();
    assert_eq!(st.removal.unwrap().left.unwrap(), ["x"]);
    assert_eq!(st.last_error, say("go.linuxvm.leftBehind", &[]));
    // Once more, and now all of it goes.
    lab.write(RESULT, r#"{"removed": ["y"], "kept": [], "left": []}"#);
    std::fs::remove_dir_all(lab.dir.path().join("var/lib/cashpilot-vm-desktop")).unwrap();
    let st = lab.status();
    assert_eq!(st.removal.unwrap().removed.unwrap(), ["y"]);
    assert_eq!(
        (st.last_error.as_str(), st.admin_command.as_str()),
        ("", "")
    );
    assert!(st.available && !st.installed);
}

#[test]
fn the_question_before_a_removal_names_what_goes_and_what_stays() {
    let lab = Lab::installed();
    lab.facts().worker = answer(&["packetstream"], true);
    lab.runs(|argv| match argv.last().map(String::as_str) {
        Some("qemu-system-x86") => ended(0, "install ok installed", ""),
        _ => ended(1, "", ""),
    });
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!(plan.earners, ["PacketStream"]);
    assert!(!plan.earners_unread);
    let pkgs = say("go.linuxvm.kept.pkgs", &[("pkgs", "qemu-system-x86")]);
    assert_eq!(
        plan.kept,
        [
            say("go.linuxvm.kept.forward", &[]) + ": sudo sysctl -w net.ipv4.ip_forward=0",
            pkgs + ": sudo apt-get remove qemu-system-x86",
        ]
    );
    let ran = lab.facts().ran.join("\n");
    assert!(!ran.contains("odd") && !ran.contains("pkexec"), "{ran}");
    lab.write("var/lib/cashpilot-vm-desktop/forward_policy_set", "");
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert!(plan.kept[0].contains("iptables -P FORWARD ACCEPT"));
}

/// The app was updated since the install, or started a moment ago beside a VM that is off.
#[test]
fn the_question_before_a_removal_names_the_earners_of_an_older_vm_or_says_it_cannot() {
    let lab = Lab::installed();
    lab.facts().worker = answer(&["packetstream"], true);
    lab.record_with("script_sha", json!("c".repeat(64)));
    assert!(lab.status().update_needed);
    let plan = || lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!(
        (plan().earners, plan().earners_unread),
        (vec!["PacketStream".to_owned()], false)
    );

    let lab = Lab::installed();
    lab.report(|r| r["stopped"] = json!(true));
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!((plan.earners.len(), plan.earners_unread), (0, true));
}

/// The script leaves a green proof that is too old out of its report.
#[test]
fn a_report_without_a_proof_does_not_hold_the_fence() {
    let lab = Lab::installed();
    lab.report(|r| r["proof"] = json!(null));
    assert_eq!(lab.status().fence, "unproven");
    assert!(lab.app.secure_vm_verify(&Ctx::background()).is_err());
}

/// The script can be newer than the app and write more than the app knows.
#[test]
fn a_field_of_a_newer_script_changes_nothing() {
    let lab = Lab::installed();
    let mut record = lab.record();
    record["new"] = json!(1);
    record["ledger"]["new"] = json!(1);
    lab.write(RECORD, &record.to_string());
    lab.report(|r| {
        r["new"] = json!({"a": [1]});
        for part in ["guard", "path", "last_cut", "proof"] {
            r[part]["new"] = json!(1);
        }
        r["path"]["main_default"]["new"] = json!(1);
        r["cuts"][0]["new"] = json!(1);
    });
    let st = lab.status();
    assert_eq!((st.fence.as_str(), st.proof.is_some()), ("held", true));
}

#[test]
fn a_file_that_root_did_not_write_says_nothing() {
    let lab = Lab::installed();
    assert_eq!(lab.status().fence, "held");
    lab.facts().foreign = true;
    let st = lab.status();
    assert_ne!(st.fence, "held");
    assert!(!st.available && st.proof.is_none());
    assert!(
        st.unavailable.contains("does not belong to root"),
        "{}",
        st.unavailable
    );
}

#[test]
fn the_vm_says_whether_an_earner_is_in_it() {
    let lab = Lab::installed();
    let host = Host::new(
        Box::new(Fake(Arc::clone(&lab.facts), lab.dir.path().to_owned())),
        lab.dir.path().to_owned(),
        COMMIT,
    );
    lab.facts().inside = vec!["proxylite".into()];
    assert_eq!(host.inside("proxylite"), Some(true));
    assert_eq!(host.inside("earnfm"), Some(false));
    lab.facts().presence = Some(Err(WorkerError::Other("silent".into())));
    assert_eq!(host.inside("earnfm"), None);
    lab.record_with("phase", json!("removed"));
    assert_eq!(host.inside("earnfm"), Some(false));
    assert_eq!(
        Host::new(
            Box::new(Fake(Arc::clone(&lab.facts), lab.dir.path().to_owned())),
            lab.dir.path().join("none"),
            COMMIT
        )
        .inside("earnfm"),
        Some(false)
    );
}

#[test]
fn verify_takes_only_a_proof_of_the_rules_that_hold_now() {
    let lab = Lab::installed();
    let verify = || lab.app.secure_vm_verify(&Ctx::background());
    assert!(verify().unwrap().green);
    lab.report(|r| r["gen"] = json!(4));
    assert_eq!(verify().unwrap_err(), say("go.linuxvm.proofTimeout", &[]));
    lab.report(|r| r["proof_running"] = json!(true));
    assert_eq!(verify().unwrap_err(), say("go.linuxvm.proofTimeout", &[]));
    lab.report(|r| r["stopped"] = json!(true));
    assert_eq!(verify().unwrap_err(), say("go.linuxvm.stopped", &[]));
    lab.report(|r| r["boot_id"] = json!("x"));
    assert_eq!(verify().unwrap_err(), say("go.linuxvm.otherBoot", &[]));
    // The proof comes while the page waits.
    lab.report(|r| r["proof"] = json!(null));
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(15));
            lab.report(|_| {});
        });
        let long = Host::new(
            Box::new(Fake(Arc::clone(&lab.facts), lab.dir.path().to_owned())),
            lab.dir.path().to_owned(),
            COMMIT,
        )
        .with_verify_times(Duration::from_secs(20), Duration::from_millis(5));
        assert!(long.verify(&Ctx::background(), &|_, _| {}).unwrap().green);
    });
    std::fs::remove_dir_all(lab.dir.path().join("var/lib/cashpilot-vm-desktop")).unwrap();
    assert_eq!(verify().unwrap_err(), say("go.linuxvm.notInstalled", &[]));
}

fn rack_terms() -> SecureVmTerms {
    SecureVmTerms {
        slug: "proxyrack".into(),
        quote: "Any device.".into(),
        url: "https://rack.example/terms".into(),
    }
}

/// The rows of the page: where each earner is, whether it runs, and whether it is locked.
fn placed(lab: &Lab) -> Vec<(String, Placement, Tri, bool)> {
    let apps = lab.status().apps.unwrap().into_iter();
    apps.map(|a| (a.slug, a.placement, a.running, !a.can_vm))
        .collect()
}

fn row(slug: &str, place: Placement, running: Tri) -> (String, Placement, Tri, bool) {
    (slug.to_owned(), place, running, false)
}

/// The worker's list is old for a while, so the page goes by what the VM just answered.
#[test]
fn an_earner_goes_in_and_comes_out() {
    let lab = Lab::installed();
    assert_eq!(
        placed(&lab),
        [
            row("packetstream", Placement::None, Tri::No),
            row("proxyrack", Placement::None, Tri::No)
        ]
    );
    lab.place("packetstream", "vm").unwrap();
    assert_eq!(
        lab.calls(),
        ["ask packetstream", "deploy packetstream for client-1"]
    );
    let st = lab.status();
    assert_eq!(
        placed(&lab)[0],
        row("packetstream", Placement::Vm, Tri::Unknown)
    );
    let layers = st.apps.unwrap()[0].layers.clone().unwrap();
    assert_eq!(layers, ["secure-vm", "vm-fence"]);
    // The last proof saw no earner, so it says nothing about this one.
    assert_eq!(st.fence, "unproven");
    lab.report(|r| r["proof"]["earners"] = json!(1));
    assert_eq!(lab.status().fence, "held");
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!(plan.earners, ["PacketStream"]);

    // Again: it is there, so nothing is sent.
    lab.place("packetstream", "vm").unwrap();
    assert_eq!(lab.calls(), ["ask packetstream"]);

    lab.place("packetstream", "host").unwrap();
    assert_eq!(lab.calls(), ["remove packetstream", "ask packetstream"]);
    assert_eq!(
        placed(&lab)[0],
        row("packetstream", Placement::None, Tri::No)
    );
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!(plan.earners, [""; 0]);
    // Nothing of that is written anywhere: it could keep a later start back.
    let mut files: Vec<_> = std::fs::read_dir(lab.dir.path()).unwrap().collect();
    files.retain(|f| {
        let name = f.as_ref().unwrap().file_name();
        !["etc", "run", "usr", "var"].contains(&name.to_str().unwrap())
    });
    assert!(files.is_empty(), "{files:?}");
}

/// A list that still shows an earner that was taken out does not put it back on the page.
#[test]
fn an_old_list_does_not_bring_an_earner_back() {
    let lab = Lab::installed();
    lab.facts().worker = answer(&["packetstream"], true);
    lab.facts().inside = vec!["packetstream".into()];
    lab.report(|r| r["proof"]["earners"] = json!(1));
    assert_eq!(
        placed(&lab)[0],
        row("packetstream", Placement::Vm, Tri::Yes)
    );
    lab.place("packetstream", "host").unwrap();
    assert_eq!(
        placed(&lab)[0],
        row("packetstream", Placement::None, Tri::No)
    );
}

/// What is not sure keeps an earner out, each with its own sentence, and nothing is sent.
#[test]
fn an_earner_goes_in_only_when_everything_is_sure() {
    let held = say("go.linuxvm.placeNeedsHeld", &[]);
    type Change = fn(&Lab);
    let changes: [(Change, String); 11] = [
        (
            |lab| lab.report(|r| r["tap"] = json!("down")),
            format!("{held} {}", say("go.linuxvm.cut", &[])),
        ),
        (
            |lab| lab.report(|r| r["proof"] = json!(null)),
            format!("{held} {}", say("go.linuxvm.checking", &[])),
        ),
        (
            |lab| lab.report(|r| r["guest_internet_up"] = json!(4800.0)),
            format!("{held} {}", say("go.linuxvm.noInternet", &[])),
        ),
        (
            |lab| lab.record_with("script_sha", json!("c".repeat(64))),
            format!("{held} {}", say("go.linuxvm.updateNeeded", &[])),
        ),
        (
            |lab| lab.record_with("phase", json!("removing")),
            say("go.linuxvm.unfinished", &[]),
        ),
        (
            |lab| std::fs::remove_dir_all(lab.dir.path().join("var/lib")).unwrap(),
            say("go.linuxvm.notInstalled", &[]),
        ),
        (
            |lab| *lab.copies.lock().unwrap() = Ok(vec!["packetstream".into()]),
            say("go.linuxvm.runsHere", &[]),
        ),
        (
            |lab| *lab.copies.lock().unwrap() = Err("no Docker".into()),
            say("go.linuxvm.runsHereUnread", &[("error", "no Docker")]),
        ),
        (
            |lab| lab.facts().presence = Some(Ok(Presence::TooOld)),
            say("go.linuxvm.workerTooOld", &[]),
        ),
        (
            |lab| lab.facts().presence = Some(Err(WorkerError::Other("x".into()))),
            format!("{} (x)", say("go.linuxvm.workerSilent", &[])),
        ),
        (|lab| lab.facts().saved = false, "not saved".to_owned()),
    ];
    for (change, why) in changes {
        let lab = Lab::installed();
        change(&lab);
        assert_eq!(lab.place("packetstream", "vm").unwrap_err(), why);
        let calls = lab.calls();
        assert!(!calls.iter().any(|c| c.starts_with("deploy")), "{calls:?}");
    }
    let lab = Lab::installed();
    let refused = lab.place("honeygain", "vm").unwrap_err();
    assert_eq!(refused, say("go.linuxvm.notAllowed", &[]));
    // A copy of another earner on this computer is no reason.
    *lab.copies.lock().unwrap() = Ok(vec!["proxyrack".into()]);
    lab.place("packetstream", "vm").unwrap();
    assert_eq!(
        placed(&lab)[1],
        row("proxyrack", Placement::Host, Tri::No),
        "it still runs here"
    );
}

/// Nobody saw the end of a deploy. The user presses again, and the answer of the VM settles it.
#[test]
fn a_deploy_without_an_answer_settles_with_the_next_press() {
    for ran in [true, false] {
        let lab = Lab::installed();
        lab.facts().deploy = Some(DeployError::Unknown("no answer in time".into()));
        let why = lab.place("packetstream", "vm").unwrap_err();
        let placing = say("go.linuxvm.app.placing", &[]);
        assert_eq!(why, format!("{placing} (no answer in time)"));
        lab.calls();
        lab.facts().deploy = None;
        if ran {
            lab.facts().inside.push("packetstream".into());
        }
        lab.place("packetstream", "vm").unwrap();
        let sent = lab.calls().iter().any(|c| c.starts_with("deploy"));
        assert_eq!(sent, !ran, "it is never made twice");
        assert_eq!(placed(&lab)[0].1, Placement::Vm);
    }
    let lab = Lab::installed();
    lab.facts().deploy = Some(DeployError::Refused("no such image".into()));
    assert_eq!(
        lab.place("packetstream", "vm").unwrap_err(),
        "no such image"
    );
    assert_eq!(placed(&lab)[0].1, Placement::None);
}

/// It counts as out only when the VM says that its container is gone.
#[test]
fn an_earner_is_out_only_when_the_vm_says_so() {
    let lab = Lab::installed();
    lab.facts().worker = answer(&["packetstream"], true);
    lab.facts().inside = vec!["packetstream".into()];
    for (answer, why) in [
        (
            Ok(Removal::Partly("a copy".into())),
            say("go.linuxvm.removeIncomplete", &[("detail", "a copy")]),
        ),
        (
            Ok(Removal::Code(500)),
            say("go.linuxvm.removeAnswered", &[("status", "500")]),
        ),
        (Ok(Removal::Code(404)), say("go.linuxvm.stillInVM", &[])),
        (
            Err(WorkerError::BadKey("x".into())),
            say("go.linuxvm.badKey", &[]),
        ),
    ] {
        lab.facts().remove = Some(answer);
        assert_eq!(lab.place("packetstream", "host").unwrap_err(), why);
        assert_eq!(placed(&lab)[0].1, Placement::Vm);
    }
    // It was gone already.
    lab.facts().inside.clear();
    lab.facts().remove = Some(Ok(Removal::Code(404)));
    lab.place("packetstream", "host").unwrap();
    assert_eq!(placed(&lab)[0].1, Placement::None);
}

/// While the VM is cut off nobody can ask its worker. The page keeps what it knew, says that it does
/// not know whether the earner runs, and sends nothing.
#[test]
fn a_cut_vm_keeps_its_earners_on_the_page() {
    let lab = Lab::installed();
    lab.facts().worker = answer(&["packetstream"], true);
    lab.facts().inside = vec!["packetstream".into()];
    lab.status();
    lab.report(|r| r["tap"] = json!("down"));
    assert_eq!(
        placed(&lab)[0],
        row("packetstream", Placement::Vm, Tri::Unknown)
    );
    let refused = lab.place("packetstream", "host").unwrap_err();
    assert_eq!(refused, say("go.linuxvm.cut", &[]));
    assert_eq!(lab.calls(), [""; 0]);
    let plan = lab.app.secure_vm_undo_plan(&Ctx::background()).unwrap();
    assert_eq!(plan.earners, ["PacketStream"]);
}

/// Until a setup is done or undone, each row is locked and says how to go on.
#[test]
fn an_unfinished_setup_locks_every_row() {
    let lab = Lab::installed();
    for phase in ["installing", "removing"] {
        lab.record_with("phase", json!(phase));
        for app in lab.status().apps.unwrap() {
            assert!(!app.can_vm);
            assert_eq!(app.locked, say("go.linuxvm.gateClosed", &[]));
        }
    }
    lab.record_with("phase", json!("removed"));
    assert!(placed(&lab).iter().all(|(_, _, _, locked)| !locked));
}

/// An earner in the VM that is not on offer any more, because the service ended or the terms of the
/// provider are not clear, can be taken out and never put in again.
#[test]
fn an_earner_that_is_not_on_offer_can_still_be_taken_out() {
    for (slug, why) in [
        ("earnfm", "go.linuxvm.termsUnclear"),
        ("proxybase", "go.linuxvm.termsUnclear"),
        ("proxylite", "go.linuxvm.termsUnclear"),
        ("traffmonetizer", "go.linuxvm.termsUnclear"),
        ("repocket", "app.row.discontinued_title"),
    ] {
        let why = say(why, &[]);
        let lab = Lab::installed();
        lab.facts().worker = answer(&[slug], true);
        lab.facts().inside = vec![slug.into()];
        // It runs on, and the page says why it cannot go in again.
        let app = lab.status().apps.unwrap().remove(2);
        assert_eq!((app.slug.as_str(), app.placement), (slug, Placement::Vm));
        assert_eq!((app.installed, app.running), (Tri::Yes, Tri::Yes), "{slug}");
        assert_eq!((app.can_vm, app.locked), (false, why.clone()), "{slug}");
        assert!(lab.calls().is_empty(), "nobody stops {slug}");
        assert_eq!(lab.place(slug, "vm").unwrap_err(), why);
        assert!(lab.calls().is_empty(), "nothing is sent for {slug}");

        lab.place(slug, "host").unwrap();
        assert_eq!(
            lab.calls(),
            [format!("remove {slug}"), format!("ask {slug}")]
        );
        assert_eq!(placed(&lab).len(), 2);
    }
}

/// The page gets the clause of an earner on offer whose terms do not mention virtual machines. When
/// the catalog lets the earner in no longer, the one in the VM runs on and its row says why.
#[test]
fn the_terms_of_an_earner_reach_the_page() {
    let lab = Lab::installed();
    assert_eq!(lab.status().terms, [rack_terms()]);
    let json = serde_json::to_value(lab.status()).unwrap();
    assert_eq!(json["terms"][0]["quote"], "Any device.");

    let lab = Lab::installed();
    lab.facts().unlisted = "proxyrack";
    lab.facts().worker = answer(&["proxyrack"], true);
    lab.facts().inside = vec!["proxyrack".into()];
    let status = lab.status();
    assert_eq!(status.terms, []);
    let app = status.apps.unwrap().remove(1);
    assert_eq!(
        (app.slug.as_str(), app.placement, app.running),
        ("proxyrack", Placement::Vm, Tri::Yes)
    );
    let why = say("go.linuxvm.termsUnclear", &[]);
    assert_eq!((app.can_vm, app.locked), (false, why));
    assert!(lab.calls().is_empty(), "nobody stops it");
}

#[test]
fn files_of_root_are_read_strictly() {
    let lab = Lab::installed();
    let record = lab.record();
    assert!(parse_install(record.to_string().as_bytes()).is_ok());
    for (name, value) in [
        ("schema", json!(2)),
        ("phase", json!("odd")),
        ("install_id", json!("../x")),
        ("script_sha", json!("x")),
        ("ledger", json!(null)),
    ] {
        let mut odd = record.clone();
        odd[name] = value;
        assert!(parse_install(odd.to_string().as_bytes()).is_err(), "{name}");
    }
    for (name, value) in [("tap", json!("x")), ("cuts", json!(null))] {
        let mut odd = report();
        odd[name] = value;
        assert!(parse_status(odd.to_string().as_bytes()).is_err(), "{name}");
    }
    // A link is not followed.
    let path = lab.dir.path().join(REPORT);
    std::fs::rename(&path, path.with_extension("real")).unwrap();
    std::os::unix::fs::symlink(path.with_extension("real"), &path).unwrap();
    assert_eq!(lab.status().fence, "unknown");
}

/// The real script writes the files that this crate reads.
#[test]
#[cfg(target_os = "linux")]
fn the_script_writes_what_desktop_reads() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../scripts/cashpilot-vm");
    let dir = tempfile::tempdir().unwrap();
    let body = r#"
set -euo pipefail
source "$1"
DESKTOP_DIR=$2/desktop RUN_DIR=$2/run STATUS_DIR=$2/status
mkdir -p "$DESKTOP_DIR" "$RUN_DIR" "$STATUS_DIR"
chown() { :; }
# state_write FILE MODE: root's own checks of the folder need root.
state_write() { cat >"$1"; }
tap_state() { echo down; }
guest_pid() { return 1; }
stop_held() { return 1; }
proof_running() { return 1; }
NET_BASE=10.213.0 INSTALL_ID=abababababababababababababababab OWNER_UID=1000
VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20
INSTALL_PHASE=installing INSTALL_STEP=preflight INSTALL_PID=42 BOOT_ID=x
SCRIPT_SHA=$(printf 'c%.0s' $(seq 64))
write_install_json
status_json "$(tap_state)" "$(guest_word)" >"$STATUS_DIR/status.json"
"#;
    let out = std::process::Command::new("bash")
        .args(["-c", body, "bash", script])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let install = std::fs::read(dir.path().join("desktop/install.json")).unwrap();
    let install = parse_install(&install).unwrap();
    assert_eq!(install.owner_uid, Some(1000));
    assert!(Target::of(&install).is_ok());
    let status = std::fs::read(dir.path().join("status/status.json")).unwrap();
    parse_status(&status).unwrap();
}

/// A worker on this computer that gives one answer for each request.
fn worker(answers: Vec<String>) -> (Target, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(worker) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    let served = std::thread::spawn(move || {
        let mut asked = Vec::new();
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let mut request = String::from_utf8(request).unwrap();
            let length = request.split_once("Content-Length: ");
            let length = length.map_or("0", |(_, rest)| rest.lines().next().unwrap());
            let mut body = vec![0; length.parse().unwrap()];
            stream.read_exact(&mut body).unwrap();
            request += &String::from_utf8(body).unwrap();
            asked.push(request);
            stream.write_all(answer.as_bytes()).unwrap();
        }
        asked
    });
    let source = std::net::Ipv4Addr::LOCALHOST;
    let target = Target {
        worker,
        source,
        device: None,
    };
    (target, served)
}

fn key_file(dir: &Path, key: &str, mode: u32) -> PathBuf {
    let path = dir.join(format!("key-{mode:o}-{}", key.len()));
    // Nobody can write to the one that an earlier call left.
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, key).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

#[test]
fn the_worker_is_asked_with_the_key_and_only_a_clean_answer_counts() {
    let dir = tempfile::tempdir().unwrap();
    let uid = rustix::process::getuid().as_raw();
    let fixture = "k".repeat(43);
    let key = key_file(dir.path(), &fixture, 0o400);
    let ok =
        |body: &str| format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{body}");
    let me = ok(r#"{"name": "x", "client_id": "c", "docker_available": true}"#);
    let list =
        ok(r#"[{"slug": "packetstream", "name": "cashpilot-packetstream", "status": "running"}]"#);

    let (target, served) = worker(vec![me.clone(), list]);
    let got = client::ask(&target, &key, uid).unwrap();
    assert!(got.status.docker);
    assert_eq!(got.containers.unwrap()[0].slug, "packetstream");
    let asked = served.join().unwrap();
    assert!(asked[0].starts_with("GET /api/status HTTP/1.0\r\n"));
    assert!(asked[1].starts_with("GET /api/containers HTTP/1.0\r\n"));
    let bearer = format!("\r\nAuthorization: Bearer {fixture}\r\n");
    assert!(asked.iter().all(|a| a.contains(&bearer)));

    let odd = ok(r#"[{"slug": "packetstream", "name": "other"}]"#);
    let (target, served) = worker(vec![me, odd]);
    assert!(client::ask(&target, &key, uid).unwrap().containers.is_err());
    served.join().unwrap();
    for answer in [
        ok(r#"{"client_id": "", "docker_available": true}"#),
        ok(r#"{"client_id": "c"}"#),
        ok(r#"{"client_id": "c", "docker_avail"#),
        "HTTP/1.1 302 Found\r\nlocation: http://192.0.2.1/\r\n\r\n".to_owned(),
        "HTTP/1.1 401 Unauthorized\r\n\r\n{}".to_owned(),
        String::new(),
    ] {
        let (target, served) = worker(vec![answer.clone()]);
        let refused = client::ask(&target, &key, uid).unwrap_err();
        assert!(matches!(refused, WorkerError::Other(_)), "{answer}");
        assert!(!refused.to_string().contains(&fixture));
        served.join().unwrap();
    }
}

/// The calls that change something in the VM, as they go over the wire.
#[test]
fn an_earner_is_asked_for_made_and_removed_over_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    let uid = rustix::process::getuid().as_raw();
    let key = key_file(dir.path(), &"k".repeat(43), 0o400);
    let say_now = |code: u16, body: &str| format!("HTTP/1.1 {code} X\r\n\r\n{body}");
    let id = "0a".repeat(32);

    for (code, body, found) in [
        (
            200,
            json!({"exists": false, "expected_container": "none"}),
            Some(Presence::Absent),
        ),
        (
            200,
            json!({"exists": true, "expected_container": id}),
            Some(Presence::There),
        ),
        (200, json!({"exists": true}), Some(Presence::TooOld)),
        (404, json!({"detail": "Not Found"}), Some(Presence::TooOld)),
        (
            200,
            json!({"exists": false, "expected_container": id}),
            None,
        ),
        (200, json!({"expected_container": "none"}), None),
        (503, json!({}), None),
    ] {
        let (target, served) = worker(vec![say_now(code, &body.to_string())]);
        let got = client::presence(&target, &key, uid, "packetstream");
        assert_eq!(got.ok(), found, "{body}");
        let asked = served.join().unwrap();
        assert!(
            asked[0].starts_with("GET /api/containers/packetstream/deploy-checked HTTP/1.0\r\n")
        );
    }

    let login = format!("fixture-{}", 7);
    let deploy = VmDeploy {
        body: json!({"env": {"LOGIN": login}}).to_string().into_bytes(),
        hide: vec![login.clone()],
        timeout: Duration::from_secs(5),
    };
    let refused = |why: &str| Err(DeployError::Refused(why.to_owned()));
    let unknown = |why: &str| Err(DeployError::Unknown(why.to_owned()));
    let no_id = say("go.linuxvm.badContainerID", &[]);
    for (code, body, end) in [
        (
            200,
            json!({"status": "deployed", "container_id": id}),
            Ok(()),
        ),
        (
            200,
            json!({"status": "deployed", "container_id": "x"}),
            unknown(&no_id),
        ),
        (200, json!([]), unknown(&no_id)),
        (
            403,
            json!({"detail": format!("odd\n value {login}")}),
            refused("odd value ***"),
        ),
        (
            409,
            json!({"detail": {"error": "x", "message": "it changed"}}),
            refused("it changed"),
        ),
        (
            422,
            json!({"detail": [{"msg": login}]}),
            refused("HTTP 422"),
        ),
        (500, json!({}), unknown("HTTP 500")),
    ] {
        let (target, served) = worker(vec![say_now(code, &body.to_string())]);
        assert_eq!(
            client::deploy(&target, &key, uid, "packetstream", &deploy),
            end,
            "{body}"
        );
        let asked = served.join().unwrap();
        assert!(
            asked[0].starts_with("POST /api/containers/packetstream/deploy-checked HTTP/1.0\r\n")
        );
        assert!(asked[0].ends_with(&format!("\r\n\r\n{}", json!({"env": {"LOGIN": login}}))));
    }
    // The worker took it and went away: it may run. Nobody was there: it does not.
    let (target, served) = worker(vec![String::new()]);
    let lost = client::deploy(&target, &key, uid, "packetstream", &deploy);
    assert!(matches!(lost, Err(DeployError::Unknown(_))), "{lost:?}");
    served.join().unwrap();
    let closed = client::deploy(&target, &key, uid, "packetstream", &deploy);
    assert!(matches!(closed, Err(DeployError::Refused(_))), "{closed:?}");

    for (code, body, end) in [
        (200, json!({"status": "removed"}), Removal::Done),
        (
            200,
            json!({"status": "removed", "proxied_error": null}),
            Removal::Done,
        ),
        (
            200,
            json!({"status": "removed", "proxied_error": "a\ncopy"}),
            Removal::Partly("a copy".into()),
        ),
        (200, json!({"status": "x"}), Removal::Partly("?".into())),
        (404, json!({}), Removal::Code(404)),
    ] {
        let (target, served) = worker(vec![say_now(code, &body.to_string())]);
        let got = client::remove(&target, &key, uid, "packetstream").unwrap();
        assert_eq!(got, end, "{body}");
        let asked = served.join().unwrap();
        assert!(asked[0].starts_with("DELETE /api/containers/packetstream HTTP/1.0\r\n"));
    }
}

#[test]
fn an_odd_key_or_address_is_never_used() {
    let dir = tempfile::tempdir().unwrap();
    let uid = rustix::process::getuid().as_raw();
    let target = Target {
        worker: "127.0.0.1:1".parse().unwrap(),
        source: std::net::Ipv4Addr::LOCALHOST,
        device: None,
    };
    let good = "k".repeat(43);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(key_file(dir.path(), &good, 0o400), &link).unwrap();
    for (key, uid) in [
        (key_file(dir.path(), &good, 0o440), uid),
        (key_file(dir.path(), &good, 0o400), uid + 1),
        (key_file(dir.path(), &format!("{good}\n"), 0o400), uid),
        (key_file(dir.path(), "", 0o400), uid),
        (link, uid),
        (dir.path().join("none"), uid),
    ] {
        let refused = client::ask(&target, &key, uid).unwrap_err();
        assert!(matches!(refused, WorkerError::BadKey(_)), "{key:?}");
    }
    let lab = Lab::new();
    for (base, url) in [
        ("192.168.1", "http://192.168.1.6:8081"),
        ("10.213.0", "http://10.213.0.7:8081"),
        ("10.213.0", "http://10.213.0.6:8081/x"),
        ("10.213.0.1", "http://10.213.0.1.6:8081"),
        ("", ""),
    ] {
        let mut record = lab.record();
        (record["net_base"], record["worker_url"]) = (json!(base), json!(url));
        let install = parse_install(record.to_string().as_bytes()).unwrap();
        assert!(Target::of(&install).is_err(), "{base} {url}");
    }
}
