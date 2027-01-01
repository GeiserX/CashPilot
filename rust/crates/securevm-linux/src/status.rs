//! What the page says, from what was read. [`map`] writes nothing and reads nothing, so each row
//! of it is a test case. It reads "held" only when every fact that it needs is fresh and of this
//! boot and this install.

use crate::client::{Answer, Container, WorkerError};
use crate::files::{
    GuardProof, GuardState, GuardStatus, Guest, GuestPath, Install, Phase, Route, Rules,
    STEP_GUEST_FENCE, STEP_PROOF, Tap, proof_steps,
};
use crate::{LinuxAppSpec, can_leave, is_allowed, linux_cost};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    Placement, SecureVmApp, SecureVmCut, SecureVmNetCheck, SecureVmStatus, Tri, guest_layers,
    linux_vm_refusal,
};
use cashpilot_securevm_core::GoTime;
use cashpilot_securevm_core::types::{
    BROKEN, FENCE_CUT, FENCE_HELD, FENCE_REPROVE, FENCE_UNKNOWN, FENCE_UNPROVEN, KIND_CHECK,
    KIND_RED, NET_ABSENT, NET_CONNECTED, NET_DISCONNECTED, NET_OFF, NET_UNKNOWN, NOT_APPLICABLE,
    Proof, ProofStep,
};

/// The program that root installed for Desktop. It takes one word.
pub const WRAPPER: &str = "/usr/local/sbin/cashpilot-vm-desktop";
/// How old the guard's last look may be, on the clock of this boot. The guard looks once a minute.
const STATUS_FRESH: f64 = 150.0;
/// The same for the guest's last look at the internet.
const INTERNET_FRESH: f64 = 150.0;
const STOP_BY_HAND: &str = "sudo cashpilot-vm stop";

/// The line for a terminal, when no password prompt can open.
pub fn sudo_line(verb: &str) -> String {
    format!("sudo {WRAPPER} {verb}")
}

/// This computer's own network, as Desktop reads it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostView {
    pub main_default: Option<Route>,
    pub addrs: Vec<String>,
}

/// Everything that was read for one status.
#[derive(Clone, Debug)]
pub struct Readings {
    pub x86_64: bool,
    pub kvm: bool,
    pub systemd: bool,
    /// A VM made by the script of the server has this unit and not Desktop's folder.
    pub server_unit: bool,
    pub desktop_dir: bool,
    pub uid: u32,
    /// `Ok(None)`: there is no file.
    pub install: Result<Option<Install>, String>,
    /// The owner that a record names which could not be read.
    pub install_owner: Option<u32>,
    pub status: Result<Option<GuardStatus>, String>,
    pub boot_id: Option<String>,
    pub uptime: Option<f64>,
    /// An install or a removal runs now.
    pub lock_held: Result<bool, String>,
    pub host: Option<Result<HostView, String>>,
    /// `None`: the worker was not asked.
    pub worker: Option<Result<Answer, WorkerError>>,
    pub script_sha: String,
    /// The command that the last action left for the user to run.
    pub admin_command: String,
}

impl Readings {
    pub fn installed(&self) -> Option<&Install> {
        self.install.as_ref().ok()?.as_ref()
    }
    pub fn report(&self) -> Option<&GuardStatus> {
        self.status.as_ref().ok()?.as_ref()
    }
    /// The earners that the worker names now.
    pub fn listing(&self) -> Option<&[Container]> {
        let answer = self.worker.as_ref()?.as_ref().ok()?;
        answer.containers.as_deref().ok()
    }
}

fn since(uptime: Option<f64>, then: Option<f64>) -> Option<f64> {
    Some(uptime? - then?)
}

/// The age of the guard's last look, or why its report does not count.
pub fn freshness(locale: &str, r: &Readings) -> Result<f64, String> {
    let t = |key: &str| Err(i18n::t(locale, key, &[]));
    let Some(install) = r.installed() else {
        return t("go.linuxvm.notInstalled");
    };
    let status = match &r.status {
        Err(why) => {
            return Err(i18n::t(
                locale,
                "go.linuxvm.statusUnread",
                &[("error", why)],
            ));
        }
        Ok(None) => return t("go.linuxvm.noReport"),
        Ok(Some(status)) => status,
    };
    if r.boot_id.as_ref() != Some(&status.boot_id) {
        return t("go.linuxvm.otherBoot");
    }
    if status.install_id != install.install_id {
        return t("go.linuxvm.otherInstall");
    }
    if status.checked_up.is_none() || status.guard.state == GuardState::Unknown {
        return t("go.linuxvm.guardSilent");
    }
    match since(r.uptime, status.checked_up) {
        None => t("go.linuxvm.uptimeUnread"),
        Some(age) if age < 0.0 => t("go.linuxvm.clockAhead"),
        Some(age) if age > STATUS_FRESH => Err(i18n::t(
            locale,
            "go.linuxvm.stale",
            &[("age", &duration(age))],
        )),
        Some(age) => Ok(age),
    }
}

/// `1h2m3s`, for a time of at least a second.
fn duration(seconds: f64) -> String {
    let s = seconds.round() as u64;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s}s"),
        (h, m, s) => format!("{h}h{m}m{s}s"),
    }
}

pub fn path_matches(root: &GuestPath, own: &HostView) -> bool {
    let sorted = |addrs: &[String]| {
        let mut all = addrs.to_vec();
        all.sort();
        all.dedup();
        all
    };
    root.main_default == own.main_default && sorted(&root.addrs) == sorted(&own.addrs)
}

/// Why this computer cannot have the VM, or why the one here is not this user's.
fn unavailable(locale: &str, r: &Readings) -> Option<String> {
    let t = |key: &str| Some(i18n::t(locale, key, &[]));
    if !r.x86_64 {
        return t("go.linuxvm.needX86");
    }
    // A VM that is here stays removable when the firmware setting is turned off later.
    if !r.kvm && !r.desktop_dir {
        return t("go.linuxvm.needKVM");
    }
    if !r.systemd {
        return t("go.linuxvm.needSystemd");
    }
    if r.server_unit && !r.desktop_dir {
        return t("go.linuxvm.serverInstall");
    }
    match (&r.install, r.install_owner) {
        // A record without an owner is no one's that Desktop can tell.
        (Ok(Some(install)), _) if install.owner_uid != Some(r.uid) => t("go.linuxvm.otherUser"),
        (Err(_), Some(owner)) if owner != r.uid => t("go.linuxvm.otherUser"),
        (Err(why), None) => Some(i18n::t(
            locale,
            "go.linuxvm.installOwnerUnread",
            &[("error", why), ("command", &sudo_line("remove"))],
        )),
        _ => None,
    }
}

pub fn map(locale: &str, r: &Readings) -> SecureVmStatus {
    let t = |key: &str| i18n::t(locale, key, &[]);
    let with = |key: &str, args: &[(&str, &str)]| i18n::t(locale, key, args);
    let mut st = SecureVmStatus {
        platform: "linux".into(),
        no_screen: true,
        available: true,
        network: NET_ABSENT.into(),
        fence: FENCE_UNPROVEN.into(),
        cost: linux_cost(),
        ..SecureVmStatus::default()
    };
    if let Some(why) = unavailable(locale, r) {
        (st.available, st.unavailable) = (false, why);
        return st;
    }
    let for_wrapper = r.admin_command.starts_with(&format!("sudo {WRAPPER} "));
    // The install command has done its work once a part of the VM is here, and a line for the
    // wrapper has nothing left to act on once all of it is gone.
    if for_wrapper == r.desktop_dir {
        st.admin_command = r.admin_command.clone();
    }
    let install = match &r.install {
        Err(why) => {
            st.unfinished = true;
            (st.network, st.fence) = (NET_UNKNOWN.into(), FENCE_UNKNOWN.into());
            st.reason = with("go.linuxvm.installUnread", &[("error", why)]);
            return st;
        }
        Ok(None) => {
            st.leftovers = r.desktop_dir;
            return st;
        }
        Ok(Some(install)) => install,
    };
    match install.phase {
        Phase::Removed => {
            st.leftovers = true;
            return st;
        }
        Phase::Installing | Phase::Removing => {
            match &r.lock_held {
                Err(why) => {
                    st.unfinished = true;
                    st.reason = with("go.linuxvm.lockUnread", &[("error", why)]);
                }
                Ok(true) if install.phase == Phase::Installing => {
                    (st.busy, st.step) = ("install".into(), step_label(locale, &install.step));
                }
                Ok(true) => st.busy = "undo".into(),
                Ok(false) => {
                    st.unfinished = true;
                    st.reason = t("go.linuxvm.unfinished");
                }
            }
            return st;
        }
        Phase::Ready => {}
    }
    st.installed = true;
    (st.network, st.fence) = (NET_UNKNOWN.into(), FENCE_UNKNOWN.into());
    if install.script_sha != r.script_sha {
        (st.update_needed, st.reason) = (true, t("go.linuxvm.updateNeeded"));
        return st;
    }
    let age = match freshness(locale, r) {
        Ok(age) => age,
        Err(why) => {
            st.reason = why;
            return st;
        }
    };
    let Some(s) = r.report() else { return st };

    st.checked = with(
        "go.linuxvm.checkedAgo",
        &[("seconds", &format!("{age:.0}"))],
    );
    // The newest first, each in the guard's own words.
    let cuts = s.cuts.iter().rev().map(|cut| SecureVmCut {
        at: at(cut.at),
        reason: cut.reason.clone(),
    });
    st.cuts = Some(cuts.collect());
    st.proving = s.proof_running;
    if let Some(proof) = &s.proof {
        st.proved_at = at(proof.checked_at);
        st.proof = Some(map_proof(locale, proof));
    }
    let cannot_cut = || with("go.linuxvm.cannotCut", &[("command", STOP_BY_HAND)]);
    if s.stopped {
        st.network = NET_OFF.into();
        // "Cut" is said only of a link that reads down.
        (st.fence, st.reason) = if s.tap == Tap::Down {
            (FENCE_CUT.into(), t("go.linuxvm.stopped"))
        } else {
            (FENCE_UNKNOWN.into(), cannot_cut())
        };
        return st;
    }

    let path_ok = matches!(&r.host, Some(Ok(own)) if path_matches(&s.path, own));
    let base =
        s.guard.state == GuardState::Ok && s.host_rules == Rules::Ok && s.tap == Tap::Up && path_ok;
    let listing = r.listing();
    let of_now = |proof: &&GuardProof| proof.r#gen == s.r#gen;
    let current = s.proof.as_ref().filter(of_now);
    // With an earner in the VM, only a proof that saw one counts.
    let proven = listing.is_some_and(|all| {
        st.proof.as_ref().is_some_and(|proof| proof.green)
            && current.is_some_and(|p| all.is_empty() || p.earners.is_some_and(|n| n > 0))
    });
    (st.fence, st.reason) = if let Some(leak) = current.filter(|p| p.leak) {
        let lines = fail_lines(&leak.lines);
        if s.tap == Tap::Down {
            let why = with("go.linuxvm.leak", &[("lines", &lines)]);
            (FENCE_REPROVE.into(), why)
        } else {
            let args = [("lines", lines.as_str()), ("command", STOP_BY_HAND)];
            (FENCE_UNKNOWN.into(), with("go.linuxvm.leakUncut", &args))
        }
    } else if base && proven {
        (FENCE_HELD.into(), String::new())
    } else if base && listing.is_none() {
        (FENCE_UNPROVEN.into(), t("go.linuxvm.listingUnread"))
    } else if base {
        (FENCE_UNPROVEN.into(), t("go.linuxvm.checking"))
    } else if s.tap == Tap::Down {
        // A cut can come between two looks of the guard: then its own words are of the last cut.
        st.guard_words = match &s.last_cut {
            Some(cut) if s.guard.state == GuardState::Ok => cut.reason.clone(),
            _ => s.guard.reason.clone(),
        };
        (FENCE_CUT.into(), t("go.linuxvm.cut"))
    } else if s.tap == Tap::Unreadable || s.guard.state == GuardState::Failed {
        (FENCE_UNKNOWN.into(), cannot_cut())
    } else if let Some(Err(why)) = &r.host {
        let why = with("go.linuxvm.hostUnread", &[("error", why)]);
        (FENCE_UNKNOWN.into(), why)
    } else if !path_ok {
        (FENCE_UNKNOWN.into(), t("go.linuxvm.networkChanged"))
    } else {
        st.guard_words = s.guard.reason.clone();
        (FENCE_UNKNOWN.into(), t("go.linuxvm.hostRules"))
    };
    if s.proof.as_ref().is_some_and(|p| p.leak) && current.is_none() {
        st.hint = t("go.linuxvm.lastLeak");
    }

    let checks = net_checks(locale, r, s);
    let [worker, docker, internet] = &checks;
    let (network, why) = if s.tap == Tap::Unreadable || !path_ok {
        (NET_UNKNOWN, String::new())
    } else if s.guest == Guest::Unknown {
        (NET_UNKNOWN, t("go.linuxvm.guestUnknown"))
    } else if s.guest == Guest::Stopped {
        (NET_DISCONNECTED, t("go.linuxvm.guestStopped"))
    } else if s.tap != Tap::Up || s.host_rules != Rules::Ok {
        (NET_DISCONNECTED, String::new())
    } else if worker.state != Tri::Yes {
        let why = match worker.detail.as_str() {
            "" => t("go.linuxvm.workerSilent"),
            detail => detail.to_owned(),
        };
        (NET_DISCONNECTED, why)
    } else if docker.state != Tri::Yes {
        (NET_DISCONNECTED, t("go.linuxvm.noDocker"))
    } else if internet.state != Tri::Yes {
        (NET_DISCONNECTED, t("go.linuxvm.noInternet"))
    } else {
        (NET_CONNECTED, String::new())
    };
    st.network = network.into();
    if st.reason.is_empty() {
        st.reason = why;
    }
    st.net_checks = Some(checks.to_vec());
    st
}

/// Each earner that can go in, with where it runs. `last` is the last list that the worker gave:
/// while the worker is silent it still says where an earner is, but not whether it runs.
pub fn rows(
    locale: &str,
    r: &Readings,
    last: &[Container],
    apps: &[LinuxAppSpec],
) -> Vec<SecureVmApp> {
    let now = r.listing();
    let listed = now.unwrap_or(last);
    // Until the setup is done or undone, none of them may run here, and none can go in.
    let closed = match &r.install {
        Err(_) => true,
        Ok(Some(install)) => matches!(install.phase, Phase::Installing | Phase::Removing),
        Ok(None) => false,
    };
    // One that is not on offer any more can still be taken out.
    let known = |slug: &str| apps.iter().any(|app| app.slug == slug);
    let others = listed.iter().filter(|c| !known(&c.slug));
    let others = others.map(|c| LinuxAppSpec {
        slug: c.slug.clone(),
        name: c.slug.clone(),
        ..LinuxAppSpec::default()
    });
    let others = others.filter(|app| can_leave(&app.slug));
    let on_offer = apps.iter().filter(|app| is_allowed(&app.slug));
    let all = on_offer.cloned().chain(others);
    let row = |app: LinuxAppSpec| {
        // The list of the app leaves out what the catalog does not let in.
        let offered = is_allowed(&app.slug) && known(&app.slug);
        let inside = listed.iter().find(|c| c.slug == app.slug);
        let (installed, running) = match (now, inside) {
            (None, _) => (Tri::Unknown, Tri::Unknown),
            (Some(_), None) => (Tri::No, Tri::No),
            (Some(_), Some(c)) => match c.status.as_str() {
                "running" => (Tri::Yes, Tri::Yes),
                // It was put in a moment ago, and the list is older.
                "" => (Tri::Yes, Tri::Unknown),
                _ => (Tri::Yes, Tri::No),
            },
        };
        let placement = match inside {
            Some(_) => Placement::Vm,
            None if app.on_host => Placement::Host,
            None => Placement::None,
        };
        let locked = if closed {
            i18n::t(locale, "go.linuxvm.gateClosed", &[])
        } else if !offered {
            i18n::t(locale, linux_vm_refusal(&app.slug), &[])
        } else {
            String::new()
        };
        SecureVmApp {
            slug: app.slug,
            name: app.name,
            placement,
            can_vm: !closed && offered,
            locked,
            installed,
            running,
            layers: Some(inside.map(|_| guest_layers()).unwrap_or_default()),
            ..SecureVmApp::default()
        }
    };
    all.map(row).collect()
}

/// The three facts that the network rests on, each for itself. What was not asked is unknown,
/// never "no".
fn net_checks(locale: &str, r: &Readings, s: &GuardStatus) -> [SecureVmNetCheck; 3] {
    let check = |id: &str, state, detail| SecureVmNetCheck {
        id: id.to_owned(),
        state,
        detail,
    };
    let yes = |is| if is { Tri::Yes } else { Tri::No };
    let (worker, detail, docker) = match &r.worker {
        None => (Tri::Unknown, String::new(), Tri::Unknown),
        Some(Ok(answer)) => (Tri::Yes, String::new(), yes(answer.status.docker)),
        Some(Err(WorkerError::BadKey(_))) => {
            let why = i18n::t(locale, "go.linuxvm.badKey", &[]);
            (Tri::No, why, Tri::Unknown)
        }
        Some(Err(WorkerError::Other(_))) => (Tri::No, String::new(), Tri::Unknown),
    };
    // The last good look stays in the file for a while after a cut, so it says nothing then.
    let internet = if s.tap != Tap::Up || s.guest != Guest::Running {
        Tri::Unknown
    } else {
        yes(since(r.uptime, s.guest_internet_up)
            .is_some_and(|age| (0.0..=INTERNET_FRESH).contains(&age)))
    };
    [
        check("worker", worker, detail),
        check("docker", docker, String::new()),
        check("internet", internet, String::new()),
    ]
}

fn at(seconds: i64) -> GoTime {
    GoTime(
        chrono::DateTime::from_timestamp(seconds, 0)
            .map(|t| t.with_timezone(&chrono::Local).fixed_offset()),
    )
}

fn fail_lines(lines: &[String]) -> String {
    let fails = lines.iter().filter_map(|line| line.strip_prefix("FAIL  "));
    fails.map(str::trim).collect::<Vec<_>>().join("; ")
}

/// The last proof as the page shows it. First the red step, which opens the fence on purpose: it
/// runs in CI and never on this computer.
pub fn map_proof(locale: &str, proof: &GuardProof) -> Proof {
    let t = |key: &str| i18n::t(locale, key, &[]);
    let mut green = proof.ok && !proof.leak;
    let (mut steps, info) = proof_steps(&proof.lines).unwrap_or_else(|why| {
        // A proof that cannot be read proves nothing.
        green = false;
        let step = ProofStep {
            id: STEP_PROOF.into(),
            kind: KIND_CHECK.into(),
            outcome: BROKEN.into(),
            detail: why,
        };
        (vec![step], Vec::new())
    });
    if !info.is_empty() {
        let fence = steps.iter().rposition(|s| s.id == STEP_GUEST_FENCE);
        let place = fence.or(steps.len().checked_sub(1));
        if let Some(step) = place.and_then(|i| steps.get_mut(i)) {
            step.detail += &format!(" ({})", info.join("; "));
        }
    }
    steps.insert(
        0,
        ProofStep {
            id: "red".into(),
            kind: KIND_RED.into(),
            outcome: NOT_APPLICABLE.into(),
            detail: t("go.linuxvm.redInCI"),
        },
    );
    let lines = fail_lines(&proof.lines);
    let args = [("lines", lines.as_str())];
    let why = if proof.leak {
        i18n::t(locale, "go.linuxvm.proofLeak", &args)
    } else if green {
        t("go.linuxvm.guestReports")
    } else {
        i18n::t(locale, "go.linuxvm.proofRed", &args)
    };
    Proof {
        at: at(proof.checked_at),
        green,
        steps: Some(steps),
        why,
    }
}

/// A step of the install in words. A step that is not known here shows as it is.
fn step_label(locale: &str, step: &str) -> String {
    let key = match step {
        "preflight" => "go.linuxvm.step.preflight",
        "key" => "go.linuxvm.step.key",
        "packages" => "go.linuxvm.step.packages",
        "kvm" => "go.linuxvm.step.kvm",
        "image" => "go.linuxvm.step.image",
        "path-check" => "go.linuxvm.step.pathCheck",
        "first-boot" => "go.linuxvm.step.firstBoot",
        "worker" => "go.linuxvm.step.worker",
        "guard" => "go.linuxvm.step.guard",
        "proof" => "go.linuxvm.step.proof",
        "ready" => "go.linuxvm.step.ready",
        _ => return step.to_owned(),
    };
    i18n::t(locale, key, &[])
}
