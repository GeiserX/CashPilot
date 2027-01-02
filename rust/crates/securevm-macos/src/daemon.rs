//! The root daemon's guard (`internal/macvm/guard.go`) and its view of the
//! VM's copies (`internal/macvm/instances.go`).

use crate::bridge::{Bridge, guest_port, is_vmnet_bridge, normalize_mac, parse_bridge};
use crate::host::{MacHost, as_owner_args};
use crate::names::{
    DENY_FILE, DESIRED_FILE, INSTALL_FILE, MacNames, REVOKED_FILE, SOFTNET_EXE, STATUS_FILE,
    VERDICT_FILE, tart_exe, valid_owner,
};
use crate::pf::{
    blocked, format_deny, normalize_rules, normalize_table, parse_deny, softnet_block,
};
use crate::status::*;
use cashpilot_securevm_core::gojson::path_err;
use cashpilot_securevm_core::{
    Ctx, CtxError, GoTime, RunError, WallTime, output, read_json, write_atomic, write_json,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// guard.go:16
pub const GUARD_INTERVAL: Duration = Duration::from_secs(60);
/// guard.go:20
const WAKE_GAP: Duration = Duration::from_secs(90);
/// guard.go:24
const OWN_IP_EVERY: Duration = Duration::from_secs(5 * 60);

/// How often a pass looks again at once when the Secure VM may have started
/// during it.
const PASS_TRIES: usize = 3;

// instances.go:27-33
pub(crate) const COPIES_WAIT: Duration = Duration::from_secs(30);
pub(crate) const STOP_SETTLE: Duration = Duration::from_secs(45);
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(30);
const COPIES_POLL: Duration = Duration::from_secs(2);
const READ_LIMIT: Duration = Duration::from_secs(60);

/// The errors whose kind Go tests with `errors.Is`/`errors.As`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DErr {
    /// guard.go:366 `errNoInstall`.
    NoInstall,
    /// instances.go:40 `copiesError` (wraps `errTwoCopies`).
    TwoCopies(Vec<i64>),
    /// start.go:34 `errGuestLimit`.
    GuestLimit,
    /// start.go:239 `errPortAmbiguous`.
    PortAmbiguous,
    Ctx(CtxError),
    Msg(String),
}

impl std::fmt::Display for DErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoInstall => f.write_str("no Secure VM is installed"),
            Self::TwoCopies(p) => write!(
                f,
                "Tart says the Secure VM is not running, but process {} still runs it or holds its disk open. A start now could run two copies from the same disk, so CashPilot Club did not start it. It starts the VM once those processes are gone",
                join_pids(p)
            ),
            Self::GuestLimit => f.write_str(
                "macOS runs at most two macOS virtual machines at once, and two are running already. Stop another macOS VM, then start the Secure VM again",
            ),
            Self::PortAmbiguous => f.write_str(
                "another virtual machine started at the same moment, so CashPilot Club could not tell which network port is the Secure VM's",
            ),
            Self::Ctx(e) => write!(f, "{e}"),
            Self::Msg(s) => f.write_str(s),
        }
    }
}

impl From<String> for DErr {
    fn from(s: String) -> Self {
        Self::Msg(s)
    }
}

impl From<RunError> for DErr {
    fn from(e: RunError) -> Self {
        Self::Msg(e.message)
    }
}

impl From<CtxError> for DErr {
    fn from(e: CtxError) -> Self {
        Self::Ctx(e)
    }
}

/// instances.go:48
pub(crate) fn join_pids(pids: &[i64]) -> String {
    pids.iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// guard.go:27 `Daemon`: the root side.
pub struct Daemon<H: MacHost> {
    pub n: MacNames,
    pub h: H,
    pub logf: Box<dyn Fn(&str)>,
    pub(crate) last_pass: Option<WallTime>,
    pub(crate) last_own_ip: Option<WallTime>,
    /// The verdict on disk is withdrawn, whatever it says.
    pub(crate) distrust: bool,
    /// This process has checked that it can write its state folder.
    state_checked: bool,
    /// The Secure VM may have started during the pass.
    look_again: bool,
    /// A stop was just tried and failed, so the same cleanup does not wait for
    /// another one.
    pub(crate) stop_failed: bool,
    pub(crate) restart_pending: bool,
    pub(crate) restart_at: Option<WallTime>,
    pub(crate) start_err: Option<DErr>,
}

/// guard.go:68 `Live`.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub bridges: Vec<Bridge>,
    pub bridge: Bridge,
    pub port: String,
    pub member: bool,
    pub pf_enabled: bool,
    pub main_anchor: bool,
    pub rules: String,
    pub raw_rules: String,
    pub table: String,
    pub softnet: Vec<String>,
    pub pf_unread: Vec<String>,
}

/// instances.go:58 `vmState`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VmState {
    pub listed: bool,
    pub pids: Vec<i64>,
}

impl VmState {
    pub fn any(&self) -> bool {
        self.listed || !self.pids.is_empty()
    }
}

fn since(a: WallTime, b: Option<WallTime>) -> Option<Duration> {
    b.map(|b| (a - b).to_std().unwrap_or(Duration::ZERO))
}

impl<H: MacHost> Daemon<H> {
    pub fn new(n: MacNames, h: H, logf: Box<dyn Fn(&str)>) -> Self {
        Self {
            n,
            h,
            logf,
            last_pass: None,
            last_own_ip: None,
            distrust: false,
            state_checked: false,
            look_again: false,
            stop_failed: false,
            restart_pending: false,
            restart_at: None,
            start_err: None,
        }
    }

    pub(crate) fn now(&self) -> WallTime {
        self.h.now()
    }

    pub(crate) fn logf(&self, s: impl AsRef<str>) {
        (self.logf)(s.as_ref());
    }

    pub(crate) fn state(&self, name: &str) -> PathBuf {
        self.n.paths.state.join(name)
    }

    pub(crate) fn run(&self, ctx: &Ctx, name: &str, args: &[&str]) -> Result<String, RunError> {
        self.h.run(ctx, name, args)
    }

    pub(crate) fn bin(&self) -> &Path {
        &self.n.paths.bin
    }

    /// host.go:77 `asOwner`.
    pub(crate) fn as_owner(
        &self,
        ctx: &Ctx,
        inst: &Install,
        args: &[String],
    ) -> Result<String, RunError> {
        let a = as_owner_args(inst, self.bin(), args);
        self.h.run_input(ctx, None, "/bin/launchctl", &a)
    }

    // ---- guard.go ----

    /// guard.go:84 `Read`.
    pub fn read(&self, ctx: &Ctx, inst: &Install, desired: &Desired) -> (Live, Result<(), String>) {
        let mut l = Live::default();
        let bs = match self.bridges(ctx) {
            Ok(bs) => bs,
            Err(e) => return (l, Err(e)),
        };
        l.bridges = bs.clone();
        let (b, p) = self.locate(ctx, &bs, inst, desired);
        l.bridge = b;
        l.port = p;
        l.member = !l.port.is_empty() && l.bridge.has_member(&l.port);
        let anchor = self.n.anchor.clone();
        let mut unread = Vec::new();
        let mut pf = |what: &str, args: &[&str]| -> String {
            let r = self.run(ctx, "/sbin/pfctl", args);
            if r.is_err() {
                unread.push(what.to_owned());
            }
            output(&r).to_owned()
        };
        l.pf_enabled = pf("info", &["-s", "info"]).contains("Status: Enabled");
        l.main_anchor = pf("main-ruleset", &["-sr"])
            .split('\n')
            .any(|x| x == "anchor \"com.apple/*\" all");
        l.raw_rules = pf("rules", &["-a", &anchor, "-sr"]);
        l.rules = normalize_rules(&l.raw_rules);
        l.table = normalize_table(&pf(
            "table",
            &["-a", &anchor, "-t", "cp_deny", "-T", "show"],
        ));
        l.pf_unread = unread;
        match self.softnets(ctx, &inst.mac) {
            Ok(s) => l.softnet = s,
            Err(e) => return (l, Err(e)),
        }
        (l, Ok(()))
    }

    /// guard.go:119 `locate`: the bridge and the port of the Secure VM.
    ///
    /// The guest's MAC address on a bridge is proof by itself. The saved names
    /// are not: once the Secure VM is off, macOS gives `bridge100` and
    /// `vmenet0` to the next VM, of any program. So they count only while the
    /// softnet process that owned the port still runs. Without that proof this
    /// finds no port, no port is touched, and the caller goes on to
    /// `stop_unlocated`.
    pub(crate) fn locate(
        &self,
        ctx: &Ctx,
        bs: &[Bridge],
        inst: &Install,
        desired: &Desired,
    ) -> (Bridge, String) {
        if let Some((b, p)) = guest_port(bs, &inst.mac) {
            return (b, p);
        }
        if !desired.port.is_empty() {
            for b in bs {
                if b.name == desired.bridge
                    && self.owns_saved_port(ctx, desired)
                    && self.run(ctx, "/sbin/ifconfig", &[&desired.port]).is_ok()
                {
                    return (b.clone(), desired.port.clone());
                }
            }
        }
        (Bridge::default(), String::new())
    }

    /// Whether the saved port is still the Secure VM's: the softnet process
    /// saved with it runs. A process list that cannot be read proves nothing.
    fn owns_saved_port(&self, ctx: &Ctx, desired: &Desired) -> bool {
        !desired.softnet_process.is_empty()
            && self.softnet_processes(ctx).is_ok_and(|ps| {
                ps.iter()
                    .any(|(process, _)| *process == desired.softnet_process)
            })
    }

    /// The saved port, for a cut while the bridges cannot be read. Empty when
    /// it is not proven to be the Secure VM's.
    pub(crate) fn saved_port(&self, ctx: &Ctx, desired: &Desired) -> Live {
        if desired.bridge.is_empty()
            || desired.port.is_empty()
            || !self.owns_saved_port(ctx, desired)
        {
            return Live::default();
        }
        Live {
            bridge: Bridge {
                name: desired.bridge.clone(),
                ..Bridge::default()
            },
            port: desired.port.clone(),
            member: true,
            ..Live::default()
        }
    }

    /// Every softnet process: its pid with its start time, and its command
    /// line. The start time tells it from a later process with the same pid.
    /// The fixed locale and time zone keep the text of one process the same.
    fn softnet_processes(&self, ctx: &Ctx) -> Result<Vec<(String, String)>, String> {
        let out = self
            .run(
                ctx,
                "/usr/bin/env",
                &[
                    "-i",
                    "LC_ALL=C",
                    "TZ=UTC",
                    "/bin/ps",
                    "-axww",
                    "-o",
                    "pid=,lstart=,args=",
                ],
            )
            .map_err(|e| e.message)?;
        Ok(out.split('\n').filter_map(softnet_process).collect())
    }

    /// The softnet process of the guest with this MAC address, as
    /// `Desired::softnet_process` keeps it. Empty unless there is exactly one.
    pub(crate) fn guest_softnet_process(&self, ctx: &Ctx, mac: &str) -> Result<String, String> {
        let mut found = self
            .softnet_processes(ctx)?
            .into_iter()
            .filter(|(_, line)| softnet_serves(line, mac));
        Ok(match (found.next(), found.next()) {
            (Some((process, _)), None) => process,
            _ => String::new(),
        })
    }

    /// Stops the Secure VM and tells whether it is confirmed off now.
    fn stopped_now(&mut self, ctx: &Ctx, inst: &Install) -> bool {
        if !self.stop_failed {
            self.stop_vm(ctx, inst);
        }
        let off = matches!(self.running(ctx, inst), Ok(false));
        self.stop_failed = !off;
        off
    }

    /// guard.go:139 `stopUnlocated`: no port is known to be the Secure VM's.
    ///
    /// No port is touched, because any of them can belong to another VM. The
    /// Secure VM itself is stopped by its name in Tart unless it is confirmed
    /// off, also when nobody can tell whether it runs. That is safe for both
    /// sides: a stopped VM needs no fence, a stop of a VM that is off changes
    /// nothing, and no other VM is named. A VM that does not stop keeps its pf
    /// rules and its softnet lists, and is reported as possibly online.
    pub(crate) fn stop_unlocated(&mut self, ctx: &Ctx, inst: &Install, st: &mut Status) -> bool {
        if let Ok(false) = self.running(ctx, inst) {
            if !self.clear_fence(ctx, inst) {
                return self.started_meanwhile(st);
            }
            st.network = NET_OFF.into();
            return true;
        }
        if self.stopped_now(ctx, inst) {
            if !self.clear_fence(ctx, inst) {
                return self.started_meanwhile(st);
            }
            st.network = NET_OFF.into();
            st.reason = join_reason(
                &st.reason,
                "the Secure VM was stopped, because its port could not be found",
            );
            return false;
        }
        st.network = NET_CONNECTED.into();
        st.fence = FENCE_UNKNOWN.into();
        st.reason = join_reason(
            &st.reason,
            "its port could not be found, and the Secure VM did not stop, so it may still be on the network",
        );
        false
    }

    /// The Secure VM was off a moment ago and may run now: `pass` looks again at
    /// once, and until then it counts as possibly online.
    fn started_meanwhile(&mut self, st: &mut Status) -> bool {
        self.look_again = true;
        st.network = NET_CONNECTED.into();
        st.fence = FENCE_UNKNOWN.into();
        st.reason = join_reason(
            &st.reason,
            "the Secure VM may have started during the check, so it may be on the network",
        );
        false
    }

    /// Takes the fence's rules and table out of pf once another VM has the
    /// bridge they name. macOS gives the name of a bridge to the next VM, of
    /// any program, and the rules would fence that one.
    ///
    /// The caller has just found the Secure VM off. It can still be started
    /// outside this daemon, so that is checked again right before the flush and
    /// once more after it. Returns false when it is not clearly off any more.
    /// Its rules are then kept, or loaded again, and the pass must run again.
    ///
    /// The rules stay while nobody uses the bridge: each start loads its own
    /// before the guest gets its port. Every command names the Secure VM's own
    /// anchor. Rules that stay are tried again at the next pass; a table
    /// without rules does nothing.
    fn clear_fence(&self, ctx: &Ctx, inst: &Install) -> bool {
        let anchor = self.n.anchor.as_str();
        let Ok(rules) = self.run(ctx, "/sbin/pfctl", &["-a", anchor, "-sr"]) else {
            return true;
        };
        if rules.trim().is_empty() {
            return true;
        }
        let Ok(bs) = self.bridges(ctx) else {
            return true;
        };
        let Some(taken) = bs
            .iter()
            .find(|b| !b.members.is_empty() && rules.contains(&format!(" on {} ", b.name)))
        else {
            return true;
        };
        if self.may_be_back(ctx, inst).is_some() {
            self.logf("the Secure VM may have started, so its pf rules stay");
            return false;
        }
        let mut cleared = true;
        for what in ["rules", "Tables"] {
            if let Err(e) = self.run(ctx, "/sbin/pfctl", &["-a", anchor, "-F", what]) {
                self.logf(format!("could not clear the fence's {what}: {}", e.message));
                cleared = false;
                break;
            }
        }
        if let Some(bridge) = self.may_be_back(ctx, inst) {
            let bridge = bridge.unwrap_or_else(|| taken.clone());
            self.logf(format!(
                "the Secure VM may have started; loading its fence on {} again",
                bridge.name
            ));
            let loaded = std::fs::read_to_string(self.state(DENY_FILE))
                .map_err(|e| path_err("open", &self.state(DENY_FILE), &e))
                .and_then(|raw| parse_deny(&raw))
                .and_then(|deny| {
                    let deny: Vec<IpAddr> = deny.into_iter().map(IpAddr::V4).collect();
                    self.load_fence(ctx, &bridge, &deny, &[])
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = loaded {
                self.logf(format!("could not load the fence again: {e}"));
            }
            return false;
        }
        if cleared {
            self.logf(format!(
                "the Secure VM is off and another one uses {}; its pf rules are cleared",
                taken.name
            ));
        }
        true
    }

    /// `None` only when the Secure VM is clearly off: it does not run, and no
    /// bridge knows its guest. Otherwise the guest's bridge, when one has it.
    fn may_be_back(&self, ctx: &Ctx, inst: &Install) -> Option<Option<Bridge>> {
        let off = matches!(self.running(ctx, inst), Ok(false));
        // Read last, because this is the quicker of the two.
        match self.bridges(ctx) {
            Err(_) => Some(None),
            Ok(bs) => match guest_port(&bs, &inst.mac) {
                Some((b, _)) => Some(Some(b)),
                None if off => None,
                None => Some(None),
            },
        }
    }

    /// guard.go:162 `bridges`.
    pub(crate) fn bridges(&self, ctx: &Ctx) -> Result<Vec<Bridge>, String> {
        let names = self
            .run(ctx, "/sbin/ifconfig", &["-l"])
            .map_err(|e| e.message)?;
        let mut bs = Vec::new();
        for n in names.split_whitespace() {
            if !is_vmnet_bridge(n) {
                continue;
            }
            match self.run(ctx, "/sbin/ifconfig", &[n]) {
                Ok(out) => bs.push(parse_bridge(n, &out)),
                Err(err) => {
                    let again = self.run(ctx, "/sbin/ifconfig", &["-l"]);
                    let still = match &again {
                        Err(_) => true,
                        Ok(s) => s.split_whitespace().any(|x| x == n),
                    };
                    if still {
                        return Err(format!("could not read bridge {n}: {}", err.message));
                    }
                }
            }
        }
        Ok(bs)
    }

    /// guard.go:188 `softnets`.
    pub(crate) fn softnets(&self, ctx: &Ctx, mac: &str) -> Result<Vec<String>, String> {
        let out = self
            .run(ctx, "/bin/ps", &["-axww", "-o", "args="])
            .map_err(|e| e.message)?;
        Ok(out
            .split('\n')
            .filter(|line| softnet_serves(line, mac))
            .map(|line| line.trim().to_owned())
            .collect())
    }

    /// guard.go:329 `cut`.
    fn cut(&self, ctx: &Ctx, l: &Live) -> Result<(), RunError> {
        if !l.member {
            return Ok(());
        }
        self.run(ctx, "/sbin/ifconfig", &[&l.bridge.name, "deletem", &l.port])
            .map(|_| ())
    }

    /// guard.go:341 `takeOff`.
    pub(crate) fn take_off(
        &mut self,
        ctx: &Ctx,
        inst: &Install,
        l: &Live,
    ) -> (String, Result<(), String>) {
        if self.cut(ctx, l).is_ok() {
            return (NET_DISCONNECTED.into(), Ok(()));
        }
        let err = match self.cut(ctx, l) {
            Ok(()) => return (NET_DISCONNECTED.into(), Ok(())),
            Err(e) => e,
        };
        self.logf(format!(
            "cut of {} from {} FAILED: {}; stopping {}",
            l.port, l.bridge.name, err.message, self.n.vm
        ));
        if self.stopped_now(ctx, inst) {
            return (NET_OFF.into(), Ok(()));
        }
        (
            NET_CONNECTED.into(),
            Err(format!(
                "could not cut the Secure VM off the network ({}), and it did not stop",
                err.message
            )),
        )
    }

    /// guard.go:357 `connect`.
    fn connect(&self, ctx: &Ctx, l: &Live) -> Result<(), RunError> {
        if l.member {
            return Ok(());
        }
        self.run(ctx, "/sbin/ifconfig", &[&l.bridge.name, "addm", &l.port])
            .map(|_| ())
    }

    /// guard.go:368 `loadInstall`.
    pub(crate) fn load_install(&self) -> Result<Install, DErr> {
        let inst: Install = match read_json(&self.state(INSTALL_FILE)) {
            Ok(i) => i,
            Err(e) if e.not_found => return Err(DErr::NoInstall),
            Err(e) => return Err(DErr::Msg(e.message)),
        };
        if !valid_owner(&inst.owner) || inst.owner_uid < 500 {
            return Err(DErr::Msg("install.json names no valid owner".into()));
        }
        Ok(inst)
    }

    /// guard.go:385 `Pass`: one guard pass.
    pub fn pass(&mut self, ctx: &Ctx, mut boot: bool) -> Status {
        let now = self.now();
        if self.last_pass.is_some() && since(now, self.last_pass).is_some_and(|g| g > WAKE_GAP) {
            boot = true;
        }
        self.last_pass = Some(now);
        let mut tries = 0;
        let mut st = loop {
            let mut st = Status {
                version: STATUS_VERSION,
                written_at: GoTime::at(now),
                vm: self.n.vm.clone(),
                ..Status::default()
            };
            self.look_again = false;
            self.pass_body(ctx, boot, &mut st);
            tries += 1;
            if !self.look_again || tries == PASS_TRIES {
                break st;
            }
            // As at boot: a VM that this daemon did not start is cut first.
            boot = true;
        };
        // The next pass tries a stop again.
        self.stop_failed = false;
        self.write_status(&mut st);
        st
    }

    fn pass_body(&mut self, ctx: &Ctx, boot: bool, st: &mut Status) {
        let inst = match self.load_install() {
            Ok(i) => i,
            Err(e) => {
                st.network = NET_ABSENT.into();
                st.fence = FENCE_UNPROVEN.into();
                st.reason = e.to_string();
                return;
            }
        };
        let desired: Desired = read_json(&self.state(DESIRED_FILE)).unwrap_or_default();
        let pr: Proven = read_json(&self.state(VERDICT_FILE)).unwrap_or_default();
        st.proved_at = pr.at;

        if boot && let Ok(bs) = self.bridges(ctx) {
            let mut pre = Live::default();
            let (b, p) = self.locate(ctx, &bs, &inst, &desired);
            pre.bridge = b;
            pre.port = p;
            if !pre.port.is_empty() && pre.bridge.has_member(&pre.port) {
                pre.member = true;
                let (net, err) = self.take_off(ctx, &inst, &pre);
                match err {
                    Ok(()) if net == NET_DISCONNECTED => self.logf(format!(
                        "boot/wake: {} cut from {} before the check",
                        pre.port, pre.bridge.name
                    )),
                    Ok(()) => {}
                    Err(e) => {
                        st.network = net;
                        st.fence = FENCE_CUT.into();
                        st.reason = e;
                        return;
                    }
                }
            }
        }
        let (mut l, rerr) = self.read(ctx, &inst, &desired);
        if let Err(e) = rerr {
            st.fence = FENCE_CUT.into();
            st.reason = format!("could not read the fence: {e}");
            if l.port.is_empty() {
                l = self.saved_port(ctx, &desired);
            }
            st.network = NET_DISCONNECTED.into();
            if !l.port.is_empty() {
                let (net, terr) = self.take_off(ctx, &inst, &l);
                st.network = net;
                if let Err(t) = terr {
                    st.reason += &format!("; {t}");
                }
                return;
            }
            self.stop_unlocated(ctx, &inst, st);
            return;
        }
        let build = match self.h.host_build(ctx) {
            Some(Ok(b)) => b,
            _ => String::new(),
        };
        let (mut ok, mut fence, mut why) = proof_valid(&pr, &inst, &build);
        if ok && self.verdict_revoked() {
            ok = false;
            fence = FENCE_UNPROVEN;
            why = "the last proof could not be cleared before a new one".into();
        }
        if l.port.is_empty() {
            st.network = NET_DISCONNECTED.into();
            st.fence = fence.into();
            if self.stop_unlocated(ctx, &inst, st) {
                st.reason = "the Secure VM is not running".into();
                if !ok {
                    st.reason += &format!("; {why}");
                }
            }
            return;
        }
        if boot && l.member {
            let (net, err) = self.take_off(ctx, &inst, &l);
            match err {
                Ok(()) if net == NET_DISCONNECTED => {
                    self.logf(format!(
                        "boot/wake: {} cut from {} before the check",
                        l.port, l.bridge.name
                    ));
                    l.member = false;
                }
                Ok(()) => {}
                Err(e) => {
                    st.network = net;
                    st.fence = FENCE_CUT.into();
                    st.reason = e;
                    return;
                }
            }
        }
        if let Ok(out) = self.run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor.clone(), "-vsr"])
            && let Some(n) = blocked(&out)
        {
            st.blocked = Some(n);
            st.blocked_since = desired.started_at;
        }
        let bin = self.bin().to_path_buf();
        let mut d = drift(&l, &desired, &bin);
        if let Err(e) = self.own_ip_changed(ctx) {
            self.logf(format!("own public IP changed, but {e}"));
            d.push("own-ip".into());
        }
        match std::fs::read_to_string(self.state(DENY_FILE)) {
            Err(_) => d.push("own-ip".into()),
            Ok(raw) => match parse_deny(&raw) {
                Ok(deny) if softnet_block(&deny) == desired.softnet_block => {}
                _ => d.push("own-ip".into()),
            },
        }
        if !d.is_empty() {
            let (net, err) = self.take_off(ctx, &inst, &l);
            let joined = d.join(" ");
            match &err {
                Err(e) => self.logf(format!("MISMATCH: {joined}; {e}")),
                Ok(()) if l.member => self.logf(format!(
                    "MISMATCH: {joined}; {} cut from {}",
                    l.port, l.bridge.name
                )),
                Ok(()) => self.logf(format!("MISMATCH: {joined}; staying cut")),
            }
            st.network = net;
            st.fence = FENCE_CUT.into();
            st.reason = format!(
                "the fence changed, so the Secure VM is cut off the network: {}",
                d.join(", ")
            );
            if let Err(e) = err {
                st.reason = format!("the fence changed ({}), and {e}", d.join(", "));
            }
            st.changes = Some(d);
        } else if !ok {
            let (net, err) = self.take_off(ctx, &inst, &l);
            st.network = net;
            st.fence = fence.into();
            st.reason = why.clone();
            if let Err(e) = err {
                st.reason = format!("{why}; {e}");
            }
            self.logf(format!("match, but {why}; staying cut"));
        } else {
            if !l.member {
                let (again, aerr) = self.read(ctx, &inst, &desired);
                if aerr.is_err()
                    || !drift(&again, &desired, &bin).is_empty()
                    || again.port != l.port
                {
                    st.network = NET_DISCONNECTED.into();
                    st.fence = FENCE_CUT.into();
                    st.reason =
                        "the fence changed during the check, so the Secure VM stays cut".into();
                    let mut cut = again;
                    if aerr.is_err() {
                        if cut.port.is_empty() {
                            cut = self.saved_port(ctx, &desired);
                        }
                        cut.member = true;
                    }
                    if cut.port.is_empty() {
                        self.stop_unlocated(ctx, &inst, st);
                    } else if cut.member {
                        let (net, terr) = self.take_off(ctx, &inst, &cut);
                        st.network = net;
                        if let Err(t) = terr {
                            st.reason += &format!("; {t}");
                        }
                    }
                    self.logf("match, but the fence changed before the connect; staying cut");
                    return;
                }
                l = again;
            }
            if let Err(e) = self.connect(ctx, &l) {
                st.network = NET_DISCONNECTED.into();
                st.fence = FENCE_CUT.into();
                st.reason = format!("could not connect: {}", e.message);
                self.logf(format!("match; connect FAILED: {}", e.message));
                return;
            }
            if !l.member {
                self.logf(format!("match; {} connected to {}", l.port, l.bridge.name));
            } else {
                self.logf("match; connected");
            }
            st.network = NET_CONNECTED.into();
            st.fence = FENCE_HELD.into();
        }
    }

    /// Withdraws the saved verdict before the fence is changed or proven
    /// again, so that a guard launchd starts later does not trust it either:
    /// it removes the file or, when that fails, marks it as withdrawn on
    /// disk. An error means that neither was saved. The caller must then stop:
    /// a proof that fails later would leave no trace for the next guard.
    pub(crate) fn revoke_verdict(&mut self) -> Result<(), String> {
        let path = self.state(VERDICT_FILE);
        let Err(e) = self.h.remove_file(&path) else {
            return Ok(());
        };
        if e.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        self.distrust = true;
        let e = path_err("remove", &path, &e);
        self.logf(format!(
            "could not clear the old verdict: {e}; the guard ignores it"
        ));
        self.mark_revoked()
            .map_err(|m| format!("the old proof could not be withdrawn: {e}; {m}"))
    }

    fn mark_revoked(&self) -> Result<(), String> {
        write_atomic(&self.state(REVOKED_FILE), b"", 0o644)
    }

    /// Trusts the saved verdict again, once a new green one is on disk.
    pub(crate) fn clear_revoked(&mut self) -> Result<(), String> {
        let path = self.state(REVOKED_FILE);
        match self.h.remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                self.distrust = true;
                Err(path_err("remove", &path, &e))
            }
            _ => {
                self.distrust = false;
                Ok(())
            }
        }
    }

    /// Whether the green verdict on disk was withdrawn. A mark that cannot be
    /// checked counts as one. A guard that cannot write its state folder when
    /// it starts cannot know either, because the guard before it could not
    /// leave a mark, so it needs a new proof too. While there is no mark, each
    /// call tries to leave one.
    fn verdict_revoked(&mut self) -> bool {
        let mark = self.state(REVOKED_FILE);
        match std::fs::symlink_metadata(&mark) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                self.distrust = true;
                return true;
            }
        }
        if !std::mem::replace(&mut self.state_checked, true)
            && !self.distrust
            && let Err(e) = self.check_state_writable()
        {
            self.distrust = true;
            self.logf(format!(
                "could not write the state folder: {e}; the guard ignores the old verdict"
            ));
        }
        if self.distrust
            && let Err(e) = self.mark_revoked()
        {
            self.logf(format!("could not mark the old verdict as withdrawn: {e}"));
        }
        self.distrust
    }

    fn check_state_writable(&self) -> Result<(), String> {
        let probe = self.state(".writable");
        write_atomic(&probe, b"ok\n", 0o600)?;
        self.h
            .remove_file(&probe)
            .map_err(|e| path_err("remove", &probe, &e))
    }

    /// guard.go:558 `ownIPChanged`.
    pub(crate) fn own_ip_changed(&mut self, ctx: &Ctx) -> Result<(), String> {
        let now = self.now();
        // A time still to come was noted before the clock went back. It says
        // nothing about the age of the report, so it counts as none.
        let age = self.last_own_ip.and_then(|at| (now - at).to_std().ok());
        if age.is_some_and(|g| g < OWN_IP_EVERY) {
            return Ok(());
        }
        let ips = match self.h.public_ips(ctx) {
            None => return Ok(()),
            Some(Ok(ips)) if !ips.is_empty() => ips,
            Some(_) => return Ok(()),
        };
        self.last_own_ip = Some(self.now());
        let Ok(raw) = std::fs::read_to_string(self.state(DENY_FILE)) else {
            return Ok(());
        };
        let Ok(mut deny) = parse_deny(&raw) else {
            return Ok(());
        };
        let mut added = false;
        for ip in ips {
            if !deny.contains(&ip) {
                deny.push(ip);
                added = true;
            }
        }
        if !added {
            return Ok(());
        }
        deny.sort();
        if let Err(e) = write_atomic(&self.state(DENY_FILE), format_deny(&deny).as_bytes(), 0o644) {
            self.last_own_ip = None;
            return Err(format!("could not save it to the deny list: {e}"));
        }
        self.logf(format!(
            "own public IP changed: deny list now [{}]; the guest restarts with it",
            deny.iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        ));
        Ok(())
    }

    /// guard.go:595 `writeStatus`.
    pub(crate) fn write_status(&self, st: &mut Status) {
        st.free_disk = self.free_disk();
        if let Some(e) = &self.start_err {
            st.start_error = e.to_string();
            st.guest_limit = *e == DErr::GuestLimit;
            if let DErr::TwoCopies(p) = e {
                st.other_copies = join_pids(p);
            }
        }
        if let Err(e) = write_json(&self.state(STATUS_FILE), st, 0o644) {
            self.logf(format!("status.json: {e}"));
        }
    }

    /// files.go:33 `freeDisk`.
    fn free_disk(&self) -> i64 {
        match self.load_install() {
            Ok(inst) => self.h.free_bytes(Path::new(&inst.tart_home)).unwrap_or(0),
            Err(_) => 0,
        }
    }

    // ---- instances.go ----

    /// instances.go:69 `vmState`.
    pub(crate) fn vm_state(&self, ctx: &Ctx, inst: &Install) -> Result<VmState, String> {
        let listed = self.tart_listed(ctx, inst)?;
        let pids = self.copies(ctx);
        if listed {
            return Ok(VmState {
                listed,
                pids: pids.unwrap_or_default(),
            });
        }
        Ok(VmState {
            listed,
            pids: pids?,
        })
    }

    /// instances.go:92 `copies`.
    pub(crate) fn copies(&self, ctx: &Ctx) -> Result<Vec<i64>, String> {
        let ctx = ctx.with_timeout(READ_LIMIT);
        let mut found = BTreeSet::new();
        let ps = self
            .run(&ctx, "/bin/ps", &["-axww", "-o", "pid=,args="])
            .map_err(|e| format!("could not list the processes: {}", e.message))?;
        for line in ps.split('\n') {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 2 {
                continue;
            }
            let Ok(pid) = f[0].parse::<i64>() else {
                continue;
            };
            if tart_runs_vm(&f[1..], &self.n.vm) {
                found.insert(pid);
            }
        }
        let of = self
            .run(&ctx, "/usr/sbin/lsof", &["-nP", "-w", "+c", "0", "-Fpcn"])
            .map_err(|e| format!("could not list the open files: {}", e.message))?;
        if !of.starts_with('p') {
            return Err("could not list the open files: lsof printed no process".into());
        }
        let suffix = disk_suffix(&self.n.vm);
        for (pid, pf) in open_files(&of) {
            if pf.names.iter().any(|p| p.ends_with(&suffix)) {
                found.insert(pid);
            }
            if !found.contains(&pid)
                && may_hold_vm(&pf.cmd)
                && pf.names.iter().any(|n| unread_name(n))
            {
                return Err(format!(
                    "could not read the open files of process {pid} ({})",
                    pf.cmd
                ));
            }
        }
        found.remove(&i64::from(self.h.pid()));
        Ok(found.into_iter().collect())
    }

    /// instances.go:216 `waitCopies`.
    pub(crate) fn wait_copies(
        &self,
        ctx: &Ctx,
        inst: &Install,
        limit: Duration,
    ) -> Result<VmState, String> {
        let deadline = self.now() + chrono::Duration::from_std(limit).unwrap();
        loop {
            let s = self.vm_state(ctx, inst);
            match &s {
                Err(_) => return s,
                Ok(v) if !v.any() || v.listed || self.now() >= deadline => return s,
                Ok(_) => {}
            }
            if let Err(e) = self.h.sleep(ctx, COPIES_POLL) {
                return Err(e.to_string());
            }
        }
    }

    /// instances.go:230 `waitStopped`.
    pub(crate) fn wait_stopped(
        &self,
        ctx: &Ctx,
        inst: &Install,
        limit: Duration,
    ) -> Result<VmState, String> {
        let deadline = self.now() + chrono::Duration::from_std(limit).unwrap();
        loop {
            let s = self.vm_state(ctx, inst);
            match &s {
                Err(_) => return s,
                Ok(v) if !v.any() || self.now() >= deadline => return s,
                Ok(_) => {}
            }
            if let Err(e) = self.h.sleep(ctx, COPIES_POLL) {
                return Err(e.to_string());
            }
        }
    }

    /// instances.go:247 `retryAfterCopies`.
    pub(crate) fn retry_after_copies(&mut self, ctx: &Ctx) -> bool {
        let Ok(inst) = self.load_install() else {
            return false;
        };
        let Ok(s) = self.vm_state(ctx, &inst) else {
            return false;
        };
        if s.listed || s.pids.is_empty() {
            self.logf(format!(
                "the other copy of {} is gone; starting it again",
                self.n.vm
            ));
            return true;
        }
        self.start_err = Some(DErr::TwoCopies(s.pids));
        false
    }

    /// start.go:41 `running`.
    pub(crate) fn running(&self, ctx: &Ctx, inst: &Install) -> Result<bool, String> {
        self.vm_state(ctx, inst).map(|s| s.any())
    }

    /// start.go:47 `tartListed`.
    pub(crate) fn tart_listed(&self, ctx: &Ctx, inst: &Install) -> Result<bool, String> {
        let ctx = ctx.with_timeout(READ_LIMIT);
        let tart = tart_exe(self.bin()).display().to_string();
        let out = self
            .as_owner(
                &ctx,
                inst,
                &[tart, "list".into(), "--format".into(), "json".into()],
            )
            .map_err(|e| e.message)?;
        #[derive(serde::Deserialize)]
        struct Vm {
            #[serde(rename = "Name", default)]
            name: String,
            #[serde(rename = "State", default)]
            state: String,
            #[serde(rename = "Running", default)]
            running: bool,
        }
        let vms: Vec<Vm> = serde_json::from_str(&out).map_err(|e| format!("tart list: {e}"))?;
        Ok(vms
            .iter()
            .any(|v| v.name == self.n.vm && (v.running || v.state == "running")))
    }
}

/// guard.go:155
pub(crate) fn join_reason(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_owned()
    } else {
        format!("{a}; {b}")
    }
}

/// guard.go:214 `splitSoftnet`.
pub fn split_softnet(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    let name = format!("/{SOFTNET_EXE}");
    let mut i = 0;
    loop {
        let j = line[i..].find(&name)?;
        let end = i + j + name.len();
        if end == line.len() || line.as_bytes()[end] == b' ' {
            return Some((
                line[..end].to_owned(),
                line[end..].split_whitespace().map(str::to_owned).collect(),
            ));
        }
        i = end;
    }
}

/// Whether this command line is a softnet that serves the guest `mac`.
fn softnet_serves(line: &str, mac: &str) -> bool {
    let (Some((_, f)), Some(m)) = (split_softnet(line), normalize_mac(mac)) else {
        return false;
    };
    f.windows(2)
        .any(|w| w[0] == "--vm-mac-address" && normalize_mac(&w[1]).as_ref() == Some(&m))
}

/// One line of `ps -o pid=,lstart=,args=`, when it is a softnet: the pid with
/// the five words of the start time, and the command line.
fn softnet_process(line: &str) -> Option<(String, String)> {
    let mut rest = line.trim_start();
    let mut process = Vec::with_capacity(6);
    for _ in 0..6 {
        let (word, tail) = rest.split_once(char::is_whitespace)?;
        process.push(word);
        rest = tail.trim_start();
    }
    process[0].parse::<u32>().ok()?;
    split_softnet(rest)?;
    Some((process.join(" "), rest.trim_end().to_owned()))
}

/// guard.go:232 `SoftnetMatches`.
pub fn softnet_matches(line: &str, bin: &Path, block: &str) -> bool {
    let Some((exe, f)) = split_softnet(line) else {
        return false;
    };
    if exe != bin.join(SOFTNET_EXE).display().to_string() {
        return false;
    }
    let mut got = "";
    for i in 0..f.len() {
        match f[i].as_str() {
            "--allow" | "--expose" | "--control-fd" => return false,
            "--block" if i + 1 < f.len() => got = &f[i + 1],
            _ => {}
        }
    }
    got == block
}

/// guard.go:252 `Drift`.
pub fn drift(l: &Live, desired: &Desired, bin: &Path) -> Vec<String> {
    let mut d: Vec<String> = l.pf_unread.iter().map(|w| format!("unread-{w}")).collect();
    if !l.pf_enabled {
        d.push("pf-off".into());
    }
    if !l.main_anchor {
        d.push("main-ruleset".into());
    }
    if desired.rules.is_empty() || l.rules != desired.rules {
        d.push("rules".into());
    }
    if desired.table.is_empty() || l.table != desired.table {
        d.push("table".into());
    }
    if l.softnet.len() != 1 || !softnet_matches(&l.softnet[0], bin, &desired.softnet_block) {
        d.push("softnet".into());
    }
    if l.bridge.name.is_empty()
        || l.bridge.name != desired.bridge
        || l.port != desired.port
        || !rules_on_bridge(&l.raw_rules, &l.bridge.name)
    {
        d.push("wrong-bridge".into());
    }
    let gw_ok = match (l.bridge.addr, desired.gateway) {
        (Some(a), Some(IpAddr::V4(g))) => a == g && gateway_rule(&l.raw_rules, &g.to_string()),
        _ => false,
    };
    if !gw_ok {
        d.push("wrong-gateway".into());
    }
    d
}

/// guard.go:289 `rulesOnBridge`.
fn rules_on_bridge(raw: &str, bridge: &str) -> bool {
    let mut found = false;
    for line in raw.split('\n') {
        let f: Vec<&str> = line.split_whitespace().collect();
        for i in 0..f.len().saturating_sub(1) {
            if f[i] != "on" {
                continue;
            }
            if f[i + 1] != bridge {
                return false;
            }
            found = true;
        }
    }
    found
}

/// guard.go:306 `gatewayRule`.
fn gateway_rule(raw: &str, gw: &str) -> bool {
    raw.split('\n')
        .any(|l| l.contains("label \"cp-host-gw\"") && l.contains(&format!(" to {gw} ")))
}

/// guard.go:317 `ProofValid`.
pub fn proof_valid(pr: &Proven, inst: &Install, host_build: &str) -> (bool, &'static str, String) {
    if !pr.green {
        return (
            false,
            FENCE_UNPROVEN,
            "the fence has not been proven yet".into(),
        );
    }
    if host_build.is_empty() || pr.host_build != host_build {
        return (
            false,
            FENCE_REPROVE,
            format!(
                "macOS on this Mac changed since the proof ({} → {host_build})",
                pr.host_build
            ),
        );
    }
    if pr.tart != inst.tart || pr.softnet != inst.softnet {
        return (
            false,
            FENCE_REPROVE,
            "Tart or softnet changed since the proof".into(),
        );
    }
    (true, FENCE_HELD, String::new())
}

/// instances.go:85 `diskSuffix`.
pub fn disk_suffix(vm: &str) -> String {
    format!("/vms/{vm}/disk.img")
}

/// instances.go:145 `TartRunsVM`.
pub fn tart_runs_vm(f: &[&str], vm: &str) -> bool {
    for i in 0..f.len().saturating_sub(1) {
        let base = f[i].rsplit('/').next().unwrap_or(f[i]);
        if base != "tart" || f[i + 1] != "run" {
            continue;
        }
        if f[i + 2..].contains(&vm) {
            return true;
        }
    }
    false
}

/// instances.go:160 `ProcFiles`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProcFiles {
    pub cmd: String,
    pub names: Vec<String>,
}

/// instances.go:166 `OpenFiles`.
pub fn open_files(out: &str) -> BTreeMap<i64, ProcFiles> {
    let mut m: BTreeMap<i64, ProcFiles> = BTreeMap::new();
    let mut pid: i64 = -1;
    for line in out.split('\n') {
        if line.is_empty() {
            continue;
        }
        let rest = &line[1..];
        match line.as_bytes()[0] {
            b'p' => match rest.parse::<i64>() {
                Ok(p) => {
                    pid = p;
                    m.insert(pid, ProcFiles::default());
                }
                Err(_) => pid = -1,
            },
            b'c' if pid >= 0 => m.entry(pid).or_default().cmd = rest.to_owned(),
            b'n' if pid >= 0 => m.entry(pid).or_default().names.push(rest.to_owned()),
            _ => {}
        }
    }
    m
}

/// instances.go:201 `mayHoldVM`.
fn may_hold_vm(cmd: &str) -> bool {
    cmd == "tart" || cmd.contains("Virtualization")
}

/// instances.go:207 `unreadName`.
fn unread_name(n: &str) -> bool {
    if n.starts_with('/') {
        return false;
    }
    n.contains("info error") || n.contains("no more information") || n.contains("can't")
}
