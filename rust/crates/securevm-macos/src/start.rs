//! The fenced start (`internal/macvm/start.go`).

use crate::bridge::Prefix4;
use crate::bridge::{Bridge, member_set, new_member, other_new_member};
use crate::daemon::{COPIES_WAIT, DErr, Daemon, STOP_SETTLE};
use crate::host::MacHost;
use crate::names::{DENY_FILE, DESIRED_FILE, PF_TOKEN, RULES_FILE, TART_LOG, tart_exe};
use crate::pf::{
    Hole, normalize_rules, normalize_table, parse_deny, rules, softnet_allow, softnet_block,
};
use crate::status::{Desired, Install};
use cashpilot_securevm_core::run::tail;
use cashpilot_securevm_core::{Ctx, GoTime, write_atomic, write_atomic_with, write_json};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

/// start.go:17 `StartOptions`.
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub holes: Vec<Hole>,
}

// start.go:23-31
const VM_DISK_WAIT: Duration = Duration::from_secs(300);
const PORT_WAIT: Duration = Duration::from_secs(60);
pub(crate) const AGENT_WAIT: Duration = Duration::from_secs(5 * 60);
/// start.go:235
const PORT_SETTLE: Duration = Duration::from_secs(2);

static GUEST_LIMIT_TEXT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)(maximum number|number of (supported )?virtual machines|limit.*virtual machine|VZErrorDomain Code=6\b)",
    )
    .unwrap()
});
static VNC_URL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"vnc://[^\s/@]*@127\.0\.0\.1:[0-9]+").unwrap());
/// start.go:346 `vncExact`: what the app accepts as a whole saved address.
pub static VNC_EXACT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^vnc://[^\s/@]*@127\.0\.0\.1:[0-9]+$").unwrap());
static PF_TOKEN_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"Token : (\d+)").unwrap());

fn dur(d: Duration) -> chrono::Duration {
    chrono::Duration::from_std(d).unwrap()
}

/// What `Start` did that its deferred cleanup must undo.
#[derive(Default)]
struct Started {
    launched: bool,
    started: bool,
    cut: Option<(String, String)>,
}

impl<H: MacHost> Daemon<H> {
    /// start.go:73 `Start`.
    pub fn start_vm(&mut self, ctx: &Ctx, opt: &StartOptions) -> Result<(), DErr> {
        let mut s = Started::default();
        let inst = self.load_install()?;
        let res = self.start_inner(ctx, opt, &inst, &mut s);
        if s.launched && !s.started {
            // start.go:145-162, the deferred cleanup.
            let bg = ctx.without_cancel();
            self.stop_vm(&bg, &inst);
            if let Some((br, port)) = &s.cut
                && let Ok(false) = self.running(&bg, &inst)
                && self.run(&bg, "/sbin/ifconfig", &[port]).is_ok()
            {
                let _ = self.run(&bg, "/sbin/ifconfig", &[br, "addm", port]);
            }
        }
        res
    }

    fn start_inner(
        &mut self,
        ctx: &Ctx,
        opt: &StartOptions,
        inst: &Install,
        s: &mut Started,
    ) -> Result<(), DErr> {
        let vm_dir = self.n.vm_dir(Path::new(&inst.tart_home));
        let cfg = vm_dir.join("config.json");
        let deadline = self.now() + dur(VM_DISK_WAIT);
        loop {
            match std::fs::metadata(&cfg) {
                Ok(_) => break,
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(DErr::Msg(format!(
                        "could not read the Secure VM's files at {}: {}",
                        vm_dir.display(),
                        cashpilot_securevm_core::gojson::path_err("stat", &cfg, &e)
                    )));
                }
                Err(_) => {}
            }
            if self.now() > deadline {
                return Err(DErr::Msg(format!(
                    "the Secure VM's files are not at {}",
                    vm_dir.display()
                )));
            }
            self.h.sleep(ctx, Duration::from_secs(1))?;
        }
        let vs = self.wait_copies(ctx, inst, COPIES_WAIT).map_err(|e| {
            DErr::Msg(format!(
                "could not check whether the Secure VM already runs, so it is not started: {e}"
            ))
        })?;
        if vs.listed {
            self.logf(format!(
                "start: {} already runs; leaving it to the guard",
                self.n.vm
            ));
            return Ok(());
        }
        if !vs.pids.is_empty() {
            return Err(DErr::TwoCopies(vs.pids));
        }
        let deny_path = self.state(DENY_FILE);
        let raw = std::fs::read_to_string(&deny_path).map_err(|e| {
            DErr::Msg(cashpilot_securevm_core::gojson::path_err(
                "open", &deny_path, &e,
            ))
        })?;
        let deny = parse_deny(&raw)?;
        let block = softnet_block(&deny);
        let before = self.bridges(ctx)?;
        let before_set = member_set(&before);
        match self.copies(ctx) {
            Err(e) => {
                return Err(DErr::Msg(format!(
                    "could not check whether the Secure VM already runs, so it is not started: {e}"
                )));
            }
            Ok(p) if !p.is_empty() => return Err(DErr::TwoCopies(p)),
            Ok(_) => {}
        }
        let mut args: Vec<String> = vec![
            tart_exe(self.bin()).display().to_string(),
            "run".into(),
            self.n.vm.clone(),
            "--vnc-experimental".into(),
            "--no-graphics".into(),
            "--no-audio".into(),
            "--no-clipboard".into(),
            "--net-softnet-block".into(),
            block.clone(),
        ];
        if !opt.holes.is_empty() {
            args.push("--net-softnet-allow".into());
            args.push(softnet_allow(&opt.holes));
        }
        let log_path = self.state(TART_LOG);
        self.h.start_tart(inst, self.bin(), &log_path, &args)?;
        s.launched = true;

        let mut br = String::new();
        let mut port = String::new();
        let deadline = self.now() + dur(PORT_WAIT);
        while br.is_empty() {
            if self.now() > deadline {
                return Err(
                    self.start_failure(&log_path, "the Secure VM's network port never showed")
                );
            }
            self.h.sleep(ctx, Duration::from_millis(100))?;
            let Ok(after) = self.bridges(ctx) else {
                continue;
            };
            if let Some((b, p)) = new_member(&before_set, &member_set(&after)) {
                br = b;
                port = p;
            }
            if tart_exited(&log_path) {
                return Err(self.start_failure(&log_path, "Tart stopped while starting the VM"));
            }
        }
        self.run(ctx, "/sbin/ifconfig", &[&br, "deletem", &port])
            .map_err(|e| DErr::Msg(format!("could not cut the new guest port: {}", e.message)))?;
        s.cut = Some((br.clone(), port.clone()));
        self.logf(format!("start: cut {port} from {br}"));
        let other = self.settle(ctx, &before_set, &format!("{br} {port}"));
        if !other.is_empty() {
            self.logf(format!(
                "start: {other} also showed, so {port} cannot be told apart; stopping {}",
                self.n.vm
            ));
            self.stop_vm(ctx, inst);
            s.started = true;
            if let Ok(false) = self.running(ctx, inst)
                && self.run(ctx, "/sbin/ifconfig", &[&port]).is_ok()
            {
                let _ = self.run(ctx, "/sbin/ifconfig", &[&br, "addm", &port]);
            }
            return Err(DErr::PortAmbiguous);
        }
        let bs = self.bridges(ctx)?;
        let mut bridge = Bridge::default();
        for b in bs {
            if b.name == br {
                bridge = b;
            }
        }
        if bridge.addr.is_none() {
            return Err(DErr::Msg(format!("bridge {br} has no IPv4 address")));
        }
        let deny_ip: Vec<IpAddr> = deny.iter().map(|a| IpAddr::V4(*a)).collect();
        // The Secure VM's softnet makes its port, so without that process the
        // new port belongs to another VM. The cleanup then stops the Secure VM
        // and puts the port back. This comes before the fence, which would
        // otherwise be loaded on the other VM's bridge.
        let softnet_process = self
            .guest_softnet_process(ctx, &inst.mac)
            .map_err(|e| DErr::Msg(format!("could not read the VM's softnet process: {e}")))?;
        if softnet_process.is_empty() {
            self.logf(format!(
                "start: no softnet of {} owns {port}; stopping it",
                self.n.vm
            ));
            return Err(DErr::PortAmbiguous);
        }
        self.load_fence(ctx, &bridge, &deny_ip, &[])?;
        self.record_desired(ctx, &bridge, &port, &block, softnet_process)?;
        self.hand_over_vnc(inst, &log_path);
        s.started = true;
        self.logf(format!(
            "start: fence loaded on {br} gw={} subnet={}",
            bridge
                .addr
                .map(|a| a.to_string())
                .unwrap_or_else(|| "invalid IP".into()),
            bridge
                .prefix
                .map(|p| p.to_string())
                .unwrap_or_else(|| "invalid Prefix".into())
        ));
        Ok(())
    }

    /// start.go:243 `settle`.
    fn settle(&self, ctx: &Ctx, before: &BTreeSet<String>, cut: &str) -> String {
        let end = self.now() + dur(PORT_SETTLE);
        while self.now() < end {
            if let Ok(after) = self.bridges(ctx) {
                let other = other_new_member(before, &member_set(&after), cut);
                if !other.is_empty() {
                    return other;
                }
            }
            if self.h.sleep(ctx, Duration::from_millis(100)).is_err() {
                return String::new();
            }
        }
        String::new()
    }

    /// start.go:261 `loadFence`.
    pub(crate) fn load_fence(
        &self,
        ctx: &Ctx,
        b: &Bridge,
        deny: &[IpAddr],
        holes: &[Hole],
    ) -> Result<(), DErr> {
        let r = rules(&b.name, b.addr.map(IpAddr::V4), deny, holes)?;
        self.load_anchor(ctx, &r, b.prefix)
    }

    /// start.go:269 `loadAnchor`.
    fn load_anchor(&self, ctx: &Ctx, rules: &str, subnet: Option<Prefix4>) -> Result<(), DErr> {
        let path = self.state(RULES_FILE);
        write_atomic(&path, rules.as_bytes(), 0o644)?;
        let p = path.display().to_string();
        self.run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-f", &p])
            .map_err(|e| DErr::Msg(format!("pf refused the fence: {}", e.message)))?;
        self.enable_pf(ctx)?;
        if let Some(sub) = subnet {
            let sub = sub.to_string();
            self.run(ctx, "/sbin/pfctl", &["-k", &sub]).map_err(|e| {
                DErr::Msg(format!(
                    "pf could not clear the guest's old states: {}",
                    e.message
                ))
            })?;
            self.run(ctx, "/sbin/pfctl", &["-k", "0.0.0.0/0", "-k", &sub])
                .map_err(|e| {
                    DErr::Msg(format!(
                        "pf could not clear the guest's old states: {}",
                        e.message
                    ))
                })?;
        }
        Ok(())
    }

    /// start.go:296 `enablePF`.
    fn enable_pf(&self, ctx: &Ctx) -> Result<(), DErr> {
        let info = self
            .run(ctx, "/sbin/pfctl", &["-s", "References"])
            .unwrap_or_else(|e| e.stdout);
        let tok_path = self.state(PF_TOKEN);
        if let Ok(tok) = std::fs::read_to_string(&tok_path) {
            let t = tok.trim();
            if !t.is_empty() && info.contains(t) {
                return Ok(());
            }
        }
        let r = self.run(ctx, "/bin/sh", &["-c", "/sbin/pfctl -E 2>&1"]);
        let text = match &r {
            Ok(o) => o.clone(),
            Err(e) => format!("{}{}", e.stdout, e.message),
        };
        if let Some(m) = PF_TOKEN_RE.captures(&text) {
            let t = &m[1];
            if let Err(w) = write_atomic(&tok_path, format!("{t}\n").as_bytes(), 0o600) {
                let _ = self.run(ctx, "/sbin/pfctl", &["-X", t]);
                return Err(DErr::Msg(format!("could not save the pf reference: {w}")));
            }
        }
        let info = self
            .run(ctx, "/sbin/pfctl", &["-s", "info"])
            .unwrap_or_else(|e| e.stdout);
        if !info.contains("Status: Enabled") {
            return Err(DErr::Msg("pf did not turn on".into()));
        }
        Ok(())
    }

    /// start.go:325 `recordDesired`.
    fn record_desired(
        &self,
        ctx: &Ctx,
        b: &Bridge,
        port: &str,
        block: &str,
        softnet_process: String,
    ) -> Result<Desired, DErr> {
        let raw = self.run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-sr"])?;
        let t = self.run(
            ctx,
            "/sbin/pfctl",
            &["-a", &self.n.anchor, "-t", "cp_deny", "-T", "show"],
        )?;
        let ds = Desired {
            bridge: b.name.clone(),
            port: port.to_owned(),
            gateway: b.addr.map(IpAddr::V4),
            subnet: b.prefix,
            softnet_block: block.to_owned(),
            rules: normalize_rules(&raw),
            table: normalize_table(&t),
            started_at: GoTime::at(self.now()),
            softnet_process,
        };
        write_json(&self.state(DESIRED_FILE), &ds, 0o644)?;
        Ok(ds)
    }

    /// start.go:352 `handOverVNC`.
    fn hand_over_vnc(&self, inst: &Install, log_path: &Path) {
        for _ in 0..50 {
            let b = std::fs::read(log_path).unwrap_or_default();
            let text = String::from_utf8_lossy(&b);
            if let Some(m) = VNC_URL.find(&text) {
                let u = m.as_str().trim_end_matches("...");
                let path = self.n.vnc_endpoint();
                // The owner can swap any name in this folder at any time, so
                // the file changes owner through its descriptor, before the
                // rename publishes it, and never by path.
                if let Err(e) = write_atomic_with(&path, format!("{u}\n").as_bytes(), 0o600, |f| {
                    self.h.fchown(f, inst.owner_uid, -1)
                }) {
                    self.logf(format!("start: could not hand over the VNC address: {e}"));
                }
                return;
            }
            let _ = self.h.sleep(&Ctx::background(), Duration::from_millis(200));
        }
        self.logf("start: Tart printed no VNC address");
    }

    /// start.go:379 `startFailure`.
    fn start_failure(&self, log_path: &Path, what: &str) -> DErr {
        let b = std::fs::read(log_path).unwrap_or_default();
        let text = String::from_utf8_lossy(&b);
        let s = VNC_URL.replace_all(&text, "vnc://…").trim().to_owned();
        if GUEST_LIMIT_TEXT.is_match(&s) {
            return DErr::GuestLimit;
        }
        let s = tail(&s, 600);
        if !s.is_empty() {
            return DErr::Msg(format!("{what}. Tart said: {s}"));
        }
        DErr::Msg(what.to_owned())
    }

    /// start.go:395 `stopVM`.
    pub(crate) fn stop_vm(&self, ctx: &Ctx, inst: &Install) {
        let ctx = ctx.with_timeout(Duration::from_secs(120));
        let tart = tart_exe(self.bin()).display().to_string();
        if let Err(e) = self.as_owner(&ctx, inst, &[tart, "stop".into(), self.n.vm.clone()]) {
            self.logf(format!("stop: {}", e.message));
        }
        let _ = self.wait_copies(&ctx, inst, STOP_SETTLE);
    }
}

/// start.go:369 `tartExited`.
fn tart_exited(log_path: &Path) -> bool {
    let b = std::fs::read(log_path).unwrap_or_default();
    let s = String::from_utf8_lossy(&b);
    s.contains("Error") || s.contains("error:") || GUEST_LIMIT_TEXT.is_match(&s)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::fake::FakeHost;
    use crate::names::MacNames;
    use cashpilot_securevm_core::InstanceId;
    use std::cell::RefCell;
    use std::os::unix::fs::MetadataExt;
    use std::rc::Rc;

    #[test]
    fn the_vnc_file_changes_owner_by_descriptor_before_it_is_published() {
        let t = tempfile::tempdir().unwrap();
        let n = MacNames::at(
            &InstanceId::DEFAULT,
            t.path().join("root"),
            t.path().join("plist"),
        );
        std::fs::create_dir_all(&n.paths.owner).unwrap();
        let (url, log) = (n.vnc_endpoint(), t.path().join("tart.log"));
        std::fs::write(&log, "open vnc://:pw@127.0.0.1:5901...\n").unwrap();
        // The owner's own link, where the address will go.
        let victim = t.path().join("victim");
        std::fs::write(&victim, "root's").unwrap();
        std::os::unix::fs::symlink(&victim, &url).unwrap();

        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut h = FakeHost::new();
        let (s, u) = (seen.clone(), url.clone());
        h.on_fchown = Some(Box::new(move |f, uid, gid| {
            let published = std::fs::symlink_metadata(&u).is_ok_and(|m| m.is_file());
            s.borrow_mut()
                .push((f.metadata().unwrap().ino(), uid, gid, published));
        }));
        let d = Daemon::new(n, h, Box::new(|_| {}));
        let inst = Install {
            owner_uid: 501,
            ..Install::default()
        };
        d.hand_over_vnc(&inst, &log);

        assert!(d.h.chowned.borrow().is_empty(), "{:?}", d.h.chowned);
        let m = std::fs::symlink_metadata(&url).unwrap();
        assert!(m.is_file());
        assert_eq!(m.mode() & 0o777, 0o600);
        assert_eq!(*seen.borrow(), [(m.ino(), 501, -1, false)]);
        assert_eq!(
            std::fs::read_to_string(&url).unwrap(),
            "vnc://:pw@127.0.0.1:5901\n"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "root's");
    }
}
