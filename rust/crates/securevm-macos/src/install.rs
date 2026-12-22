//! The admin step (`internal/macvm/install.go`).

use crate::daemon::{DErr, Daemon};
use crate::host::MacHost;
use crate::image::{
    AGENT_PIN, Pin, SOFTNET_PIN, TART_PIN, copy_file, extract, file_hash_is, inject,
    read_vm_config, set_perm,
};
use crate::names::{
    DAEMON_EXE, DENY_FILE, DESIRED_FILE, INSTALL_FILE, MacNames, SHARING_ORIG, SOFTNET_EXE,
    TART_APP, VERDICT_FILE, tart_exe, valid_owner,
};
use crate::pf::{format_deny, parse_deny};
use crate::status::Install;
use cashpilot_securevm_core::gojson::path_err;
use cashpilot_securevm_core::{Ctx, GoTime, write_atomic, write_json};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// install.go:18 `InstallRequest`.
#[derive(Clone, Debug, Default)]
pub struct InstallRequest {
    pub owner: String,
    pub tart_home: String,
    pub tools: String,
    /// Go's `[]netip.Addr`: the CLI takes IPv6 too, and Install refuses it
    /// at `ParseDeny`, after its first steps, as Go does.
    pub deny: Vec<std::net::IpAddr>,
    pub app_ver: String,
}

/// install.go:29 `daemonPlist`. The default instance is Go's bytes; another
/// instance adds `--instance <slug>` after `daemon`.
pub fn daemon_plist(n: &MacNames) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let p = &n.paths;
    let exe = esc(&p.bin.join(DAEMON_EXE).display().to_string());
    let log = esc(&p.state.join("daemon.log").display().to_string());
    let mut args = String::new();
    for a in n.daemon_args() {
        args += &format!("    <string>{}</string>\n", esc(&a));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
{args}  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        label = n.label
    )
}

/// install.go:365 `launchdNoService`.
const LAUNCHD_NO_SERVICE: i32 = 113;

fn not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

impl<H: MacHost> Daemon<H> {
    /// install.go:56 `lookupOwner`.
    pub(crate) fn lookup_owner(&self, name: &str) -> Result<(i64, String), String> {
        if !valid_owner(name) {
            return Err(format!(
                "{name:?} is not a user CashPilotClub can set up a VM for"
            ));
        }
        let (uid, home) = self.h.lookup_user(name)?;
        match uid.parse::<i64>() {
            Ok(u) if u >= 500 => Ok((u, home)),
            _ => Err(format!("{name} is not a normal user account")),
        }
    }

    /// install.go:72 `ownedBy`.
    fn owned_by(&self, path: &Path, uid: i64) -> Result<(), String> {
        std::fs::metadata(path).map_err(|e| path_err("stat", path, &e))?;
        match self.h.file_uid(path) {
            Ok(u) if i64::from(u) == uid => Ok(()),
            _ => Err(format!(
                "{} does not belong to the VM's owner",
                path.display()
            )),
        }
    }

    /// install.go:85 `stageArchive`.
    fn stage_archive(
        &self,
        ctx: &Ctx,
        src: &Path,
        dir: &Path,
        pin: Pin,
    ) -> Result<PathBuf, String> {
        let dst = dir.join(src.file_name().unwrap_or_default());
        copy_file(src, &dst, 0o600)?;
        match file_hash_is(&dst, pin.sha256) {
            Ok(true) => {}
            _ => return Err(format!("{} does not match its pinned checksum", pin.name)),
        }
        let out = dir.join(pin.name);
        extract(&self.h, ctx, &dst, &out)?;
        Ok(out)
    }

    /// install.go:293-305: keep the Internet Sharing preference as it was the
    /// first time, so Remove can put it back after softnet rewrote it. The
    /// plist serves every instance on this Mac, and softnet may already have
    /// rewritten it for another installed instance, so that instance's saved
    /// original is the original. Go has one instance; this keeps its one
    /// original across several. The install lock on the shared parent
    /// serializes this with every other instance's install and remove.
    fn save_sharing_orig(&self) -> Result<(), DErr> {
        let dst = self.state(SHARING_ORIG);
        if std::fs::symlink_metadata(&dst).is_ok() {
            return Ok(());
        }
        let inherited = self.other_roots().into_iter().find_map(|o| {
            let f = o.join("state").join(SHARING_ORIG);
            std::fs::symlink_metadata(&f)
                .is_ok_and(|m| m.is_file())
                .then(|| std::fs::read(&f).ok())
                .flatten()
        });
        let orig = match inherited {
            Some(b) => b,
            None => {
                let sp = &self.n.paths.sharing_plist;
                match std::fs::read(sp) {
                    Ok(b) => b,
                    Err(e) if not_found(&e) => b"absent".to_vec(),
                    Err(e) => return Err(DErr::Msg(path_err("open", sp, &e))),
                }
            }
        };
        write_atomic(&dst, &orig, 0o600)?;
        Ok(())
    }

    /// install.go:108 `Install`.
    pub fn install(&mut self, ctx: &Ctx, mut req: InstallRequest) -> Result<(), DErr> {
        let parent = self
            .n
            .paths
            .root
            .parent()
            .unwrap_or(Path::new("/"))
            .to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| path_err("mkdir", &parent, &e))?;
        let _unlock = self
            .h
            .root_lock(&parent)
            .map_err(|e| DErr::Msg(format!("could not take the install lock: {e}")))?;
        let (uid, home) = self.lookup_owner(&req.owner)?;
        if req.tart_home.is_empty() {
            req.tart_home = Path::new(&home).join(".tart").display().to_string();
        }
        let tart_home = PathBuf::from(&req.tart_home);
        self.owned_by(&self.n.vm_dir(&tart_home), uid)
            .map_err(|e| DErr::Msg(format!("the VM is not ready: {e}")))?;
        let cfg = read_vm_config(&self.n, &tart_home)?;
        let p = self.n.paths.clone();
        for dir in [&p.root, &p.bin, &p.state] {
            std::fs::create_dir_all(dir).map_err(|e| path_err("mkdir", dir, &e))?;
            self.h
                .chown(dir, 0, 0)
                .map_err(|e| path_err("chown", dir, &e))?;
            set_perm(dir, 0o755).map_err(|e| path_err("chmod", dir, &e))?;
        }
        let stage = tempfile::Builder::new()
            .prefix(".stage.")
            .tempdir_in(&p.root)
            .map_err(|e| path_err("mkdirtemp", &p.root, &e))?;
        let tools = Path::new(&req.tools);
        let tart = self.stage_archive(ctx, &tools.join("tart.tar.gz"), stage.path(), TART_PIN)?;
        let softnet = self.stage_archive(
            ctx,
            &tools.join("softnet.tar.gz"),
            stage.path(),
            SOFTNET_PIN,
        )?;
        let agent =
            self.stage_archive(ctx, &tools.join("agent.tar.gz"), stage.path(), AGENT_PIN)?;
        let this = self.h.executable()?;
        let inst = Install {
            owner: req.owner.clone(),
            owner_uid: uid,
            owner_home: home,
            tart_home: req.tart_home.clone(),
            mac: cfg.mac.clone(),
            installed_at: GoTime::at(self.now()),
            tart: TART_PIN.version.into(),
            softnet: SOFTNET_PIN.version.into(),
            app: req.app_ver.clone(),
        };
        match self.load_install() {
            Err(DErr::NoInstall) => {}
            Err(e) => {
                return Err(DErr::Msg(format!(
                    "could not read the installed Secure VM record, so remove the Secure VM first: {e}"
                )));
            }
            Ok(old) => {
                if old.owner != inst.owner || clean(&old.tart_home) != clean(&inst.tart_home) {
                    return Err(DErr::Msg(format!(
                        "a Secure VM is already installed for {} in {}; remove it first",
                        old.owner, old.tart_home
                    )));
                }
            }
        }
        let had_guard = std::fs::metadata(&p.plist).is_ok();
        let mut done = false;
        let mut swapped: Vec<&str> = Vec::new();
        let res = self.install_steps(
            ctx,
            &req,
            &inst,
            &tart,
            &softnet,
            &agent,
            &this,
            &cfg.mac,
            &mut swapped,
            &mut done,
        );
        // install.go:221-234, the tools' swap back (runs first, as Go's later defer).
        for name in &swapped {
            let cur = p.bin.join(name);
            let old = PathBuf::from(format!("{}.old", cur.display()));
            if done {
                let _ = remove_all(&old);
                continue;
            }
            if std::fs::symlink_metadata(&old).is_ok() {
                let _ = remove_all(&cur);
                let _ = std::fs::rename(&old, &cur);
            }
        }
        // install.go:192-198, the old guard back.
        if !done && had_guard && std::fs::metadata(&p.plist).is_ok() {
            let plist = p.plist.display().to_string();
            let _ = self.run(
                &ctx.without_cancel(),
                "/bin/launchctl",
                &["bootstrap", "system", &plist],
            );
        }
        drop(stage);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn install_steps(
        &mut self,
        ctx: &Ctx,
        req: &InstallRequest,
        inst: &Install,
        tart: &Path,
        softnet: &Path,
        agent: &Path,
        this: &Path,
        mac: &str,
        swapped: &mut Vec<&str>,
        done: &mut bool,
    ) -> Result<(), DErr> {
        let p = self.n.paths.clone();
        self.remove_daemon(ctx)?;
        if std::fs::metadata(tart_exe(&p.bin)).is_ok() {
            self.stop_for_install(ctx, inst)?;
        }
        for dir in [&p.request, &p.owner] {
            let _ = remove_all(dir);
            std::fs::create_dir(dir).map_err(|e| path_err("mkdir", dir, &e))?;
            set_perm(dir, 0o700).map_err(|e| path_err("chmod", dir, &e))?;
            self.h
                .chown(dir, inst.owner_uid, -1)
                .map_err(|e| path_err("chown", dir, &e))?;
        }
        let staged = |name: &str| p.bin.join(format!("{name}.new"));
        let _ = remove_all(&staged(TART_APP));
        let src = tart.join(TART_APP).display().to_string();
        let dst = staged(TART_APP).display().to_string();
        self.run(ctx, "/usr/bin/ditto", &[&src, &dst])?;
        self.run(ctx, "/usr/sbin/chown", &["-R", "root:wheel", &dst])?;
        for (src, name, mode) in [
            (this.to_path_buf(), DAEMON_EXE, 0o755),
            (softnet.join(SOFTNET_EXE), SOFTNET_EXE, 0o4755),
        ] {
            let dst = staged(name);
            let _ = std::fs::remove_file(&dst);
            copy_file(&src, &dst, 0o700)?;
            self.h
                .chown(&dst, 0, 0)
                .map_err(|e| path_err("chown", &dst, &e))?;
            set_perm(&dst, mode).map_err(|e| path_err("chmod", &dst, &e))?;
        }
        const SWAP: [&str; 3] = [TART_APP, DAEMON_EXE, SOFTNET_EXE];
        for name in SWAP {
            let cur = p.bin.join(name);
            let old = PathBuf::from(format!("{}.old", cur.display()));
            let _ = remove_all(&old);
            if std::fs::symlink_metadata(&cur).is_ok() {
                std::fs::rename(&cur, &old).map_err(|e| {
                    DErr::Msg(format!(
                        "rename {} {}: {}",
                        cur.display(),
                        old.display(),
                        cashpilot_securevm_core::gojson::go_io_text(&e)
                    ))
                })?;
            }
            swapped.push(name);
            let st = staged(name);
            std::fs::rename(&st, &cur).map_err(|e| {
                DErr::Msg(format!(
                    "rename {} {}: {}",
                    st.display(),
                    cur.display(),
                    cashpilot_securevm_core::gojson::go_io_text(&e)
                ))
            })?;
        }
        self.stop_for_install(ctx, inst)?;
        let tart_home = Path::new(&req.tart_home);
        inject(
            &self.h,
            ctx,
            &self.n.vm_dir(tart_home).join("disk.img"),
            &agent.join("tart-guest-agent"),
        )
        .map_err(|e| DErr::Msg(format!("could not prepare the guest: {e}")))?;
        let mut deny: Vec<std::net::IpAddr> = req.deny.clone();
        if let Some(Ok(ips)) = self.h.public_ips(ctx) {
            deny.extend(ips.into_iter().map(std::net::IpAddr::V4));
        }
        let deny = parse_deny(&format_deny(&deny))?;
        if deny.is_empty() {
            return Err(DErr::Msg(
                "CashPilotClub could not learn this connection's public IP, which the fence must block. Check the internet connection and try again".into(),
            ));
        }
        self.save_sharing_orig()?;
        write_atomic(&self.state(DENY_FILE), format_deny(&deny).as_bytes(), 0o644)?;
        let _ = std::fs::remove_file(self.state(VERDICT_FILE));
        let _ = std::fs::remove_file(self.state(DESIRED_FILE));
        write_json(&self.state(INSTALL_FILE), inst, 0o644)?;
        std::fs::write(&p.plist, daemon_plist(&self.n))
            .map_err(|e| path_err("open", &p.plist, &e))?;
        set_perm(&p.plist, 0o644).map_err(|e| path_err("chmod", &p.plist, &e))?;
        self.h
            .chown(&p.plist, 0, 0)
            .map_err(|e| path_err("chown", &p.plist, &e))?;
        let plist = p.plist.display().to_string();
        self.run(ctx, "/bin/launchctl", &["bootstrap", "system", &plist])
            .map_err(|e| {
                DErr::Msg(format!(
                    "could not start the Secure VM's guard: {}",
                    e.message
                ))
            })?;
        *done = true;
        self.logf(format!(
            "install: done for {}, VM {}, MAC {mac}, deny [{}]",
            req.owner,
            self.n.vm,
            deny.iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        ));
        Ok(())
    }

    /// install.go:330 `stopForInstall`.
    pub(crate) fn stop_for_install(&self, ctx: &Ctx, inst: &Install) -> Result<(), DErr> {
        if let Ok(true) = self.running(ctx, inst) {
            self.stop_vm(ctx, inst);
            for _ in 0..60 {
                match self.running(ctx, inst) {
                    Ok(true) => {}
                    _ => break,
                }
                let _ = self.h.sleep(&Ctx::background(), Duration::from_secs(1));
            }
        }
        match self.running(ctx, inst) {
            Ok(false) => Ok(()),
            _ => Err(DErr::Msg(
                "the VM did not stop, and it must not run while CashPilotClub writes the guest agent into its disk. Restart the Mac, then try again".into(),
            )),
        }
    }

    /// install.go:349 `removeDaemon`.
    pub(crate) fn remove_daemon(&self, ctx: &Ctx) -> Result<(), DErr> {
        if self.daemon_gone(ctx)? {
            return Ok(());
        }
        let target = format!("system/{}", self.n.label);
        let _ = self.run(ctx, "/bin/launchctl", &["bootout", &target]);
        for _ in 0..50 {
            if self.daemon_gone(ctx)? {
                return Ok(());
            }
            let _ = self.h.sleep(&Ctx::background(), Duration::from_millis(200));
        }
        Err(DErr::Msg("the old Secure VM daemon did not stop".into()))
    }

    /// install.go:368 `daemonGone`.
    fn daemon_gone(&self, ctx: &Ctx) -> Result<bool, DErr> {
        let target = format!("system/{}", self.n.label);
        let e = match self.run(ctx, "/bin/launchctl", &["print", &target]) {
            Ok(_) => return Ok(false),
            Err(e) => e,
        };
        if let Some(c) = ctx.err() {
            return Err(DErr::Ctx(c));
        }
        if e.exit_code == Some(LAUNCHD_NO_SERVICE) {
            return Ok(true);
        }
        Err(DErr::Msg(format!(
            "could not ask launchd about {}: {}",
            self.n.label, e.message
        )))
    }
}

/// Go's `filepath.Clean` for the comparison install.go:182 makes.
pub(crate) fn clean(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            x => out.push(x),
        }
    }
    let s = out.join("/");
    match (abs, s.is_empty()) {
        (true, _) => format!("/{s}"),
        (false, true) => ".".into(),
        (false, false) => s,
    }
}

/// Go's `os.RemoveAll`: a missing path is not an error.
pub(crate) fn remove_all(p: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Err(e) if not_found(&e) => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        Ok(_) => std::fs::remove_file(p),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use cashpilot_securevm_core::InstanceId;

    /// Go `daemonPlist(ProductPaths())` at 9aeb83bc.
    #[test]
    fn daemon_plist_default_is_go_bytes() {
        let n = MacNames::product(&InstanceId::DEFAULT);
        assert_eq!(
            daemon_plist(&n),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>org.cashpilot.securevm</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Library/Application Support/CashPilot/SecureVM/bin/cashpilot-securevm</string>
    <string>--macvm</string>
    <string>daemon</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>/Library/Application Support/CashPilot/SecureVM/state/daemon.log</string>
  <key>StandardErrorPath</key><string>/Library/Application Support/CashPilot/SecureVM/state/daemon.log</string>
</dict>
</plist>
"#
        );
    }

    #[test]
    fn daemon_plist_second_instance_is_its_own() {
        let n = MacNames::product(&InstanceId::parse("second").unwrap());
        let p = daemon_plist(&n);
        assert!(p.contains("<string>org.cashpilot.securevm.second</string>"));
        assert!(p.contains(
            "<string>/Library/Application Support/CashPilot/SecureVM-second/bin/cashpilot-securevm</string>\n    <string>--macvm</string>\n    <string>daemon</string>\n    <string>--instance</string>\n    <string>second</string>\n  </array>"
        ));
        assert!(!p.contains("/SecureVM/"));
    }

    /// A second instance installed while
    /// softnet's plist from the first is in place saves the first's original,
    /// not that rewritten plist, so removing the instances in any order puts
    /// back the preference as it was before any Secure VM.
    #[cfg(unix)]
    #[test]
    fn second_install_inherits_the_first_instance_sharing_original() {
        let d = tempfile::tempdir().unwrap();
        let daemon = |slug: &str| {
            let id = if slug == "default" {
                InstanceId::DEFAULT
            } else {
                InstanceId::parse(slug).unwrap()
            };
            let p = MacNames::product(&id);
            let mut n = MacNames::at(
                &id,
                d.path().join(p.paths.root.file_name().unwrap()),
                d.path().join(p.paths.plist.file_name().unwrap()),
            );
            n.paths.sharing_plist = d.path().join("sharing.plist");
            std::fs::create_dir_all(&n.paths.state).unwrap();
            Daemon::new(n, crate::fake::FakeHost::new(), Box::new(|_| {}))
        };
        let orig_of = |slug: &str| {
            let d = daemon(slug);
            std::fs::read_to_string(d.state(SHARING_ORIG)).unwrap()
        };

        // The first instance finds no plist: its original is "absent".
        daemon("default").save_sharing_orig().unwrap();
        assert_eq!(orig_of("default"), "absent");
        // softnet then writes its DHCP setting into the shared plist.
        std::fs::write(d.path().join("sharing.plist"), "softnet").unwrap();
        daemon("work-2").save_sharing_orig().unwrap();
        assert_eq!(orig_of("work-2"), "absent");
        // A saved original is never replaced.
        std::fs::write(
            d.path().join("SecureVM-work-2/state").join(SHARING_ORIG),
            "kept",
        )
        .unwrap();
        daemon("work-2").save_sharing_orig().unwrap();
        assert_eq!(orig_of("work-2"), "kept");

        // Alone, an instance reads the plist as Go does.
        let d2 = tempfile::tempdir().unwrap();
        let mut n = MacNames::at(
            &InstanceId::DEFAULT,
            d2.path().join("SecureVM"),
            d2.path().join("x.plist"),
        );
        n.paths.sharing_plist = d2.path().join("sharing.plist");
        std::fs::create_dir_all(&n.paths.state).unwrap();
        std::fs::write(&n.paths.sharing_plist, "before").unwrap();
        let state = n.paths.state.clone();
        Daemon::new(n, crate::fake::FakeHost::new(), Box::new(|_| {}))
            .save_sharing_orig()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(state.join(SHARING_ORIG)).unwrap(),
            "before"
        );
    }

    #[test]
    fn clean_matches_go() {
        assert_eq!(clean("/Users/a/.tart/"), "/Users/a/.tart");
        assert_eq!(clean("/Users/a/../a/.tart"), "/Users/a/.tart");
        assert_eq!(clean("a//b/./c/.."), "a/b");
    }
}
