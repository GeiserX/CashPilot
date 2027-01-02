//! The removal (`internal/macvm/remove.go`).

use crate::daemon::Daemon;
use crate::host::MacHost;
use crate::image::{ipsw_path, set_perm, tools_at};
use crate::install::remove_all;
use crate::names::{DAEMON_EXE, PF_TOKEN, SHARING_ORIG, SOFTNET_EXE, tart_exe};
use crate::status::Install;
use cashpilot_securevm_core::gojson::path_err;
use cashpilot_securevm_core::{Ctx, valid_slug, write_atomic};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// remove.go:15 `RemoveRequest`.
#[derive(Clone, Debug, Default)]
pub struct RemoveRequest {
    pub owner: String,
    pub tart_home: String,
    pub tools: String,
}

/// remove.go:22 `RemoveReport`; `None` is Go's nil slice (`null`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoveReport {
    pub removed: Option<Vec<String>>,
    pub kept: Option<Vec<String>>,
    pub left: Option<Vec<String>>,
}

use cashpilot_securevm_core::types::push;

/// remove.go:190
const VM_GONE_WAIT: Duration = Duration::from_secs(15);

fn errno(e: &io::Error) -> String {
    cashpilot_securevm_core::gojson::go_io_text(e)
}

impl<H: MacHost> Daemon<H> {
    /// remove.go:32 `Remove`.
    pub fn remove(&mut self, ctx: &Ctx, mut req: RemoveRequest) -> RemoveReport {
        let mut rep = RemoveReport::default();
        let p = self.n.paths.clone();
        let parent = p.root.parent().unwrap_or(Path::new("/")).to_path_buf();
        let lock = std::fs::create_dir_all(&parent)
            .map_err(|e| cashpilot_securevm_core::gojson::path_err("mkdir", &parent, &e))
            .and_then(|()| self.h.root_lock(&parent));
        let _unlock = match lock {
            Ok(l) => l,
            Err(e) => {
                push(
                    &mut rep.left,
                    format!(
                        "CashPilot Club could not take the install lock, so it removed nothing: {e}"
                    ),
                );
                return rep;
            }
        };
        let mut inst = Install::default();
        let mut ierr = match self.load_install() {
            Ok(i) => {
                inst = i;
                false
            }
            Err(_) => true,
        };
        if ierr
            && !req.owner.is_empty()
            && let Ok((uid, home)) = self.lookup_owner(&req.owner)
        {
            inst = Install {
                owner: req.owner.clone(),
                owner_uid: uid,
                owner_home: home,
                tart_home: req.tart_home.clone(),
                ..Install::default()
            };
            ierr = false;
        }
        if !ierr && !inst.tart_home.is_empty() {
            req.tart_home = inst.tart_home.clone();
        }
        if let Err(e) = self.remove_daemon(ctx) {
            push(
                &mut rep.left,
                format!(
                    "the guard {} did not stop, so CashPilot Club removed nothing else: {e}",
                    self.n.label
                ),
            );
            return rep;
        }
        push(
            &mut rep.removed,
            format!("the guard daemon {}", self.n.label),
        );
        if !ierr {
            let mut tart = tart_exe(&p.bin);
            if std::fs::metadata(&tart).is_err() && !req.tools.is_empty() {
                tart = tools_at(Path::new(&req.tools)).tart;
            }
            if std::fs::metadata(&tart).is_ok() {
                let t = tart.display().to_string();
                if self
                    .as_owner(ctx, &inst, &[t.clone(), "stop".into(), self.n.vm.clone()])
                    .is_ok()
                {
                    push(&mut rep.removed, format!("stopped {}", self.n.vm));
                }
                if self
                    .as_owner(ctx, &inst, &[t, "delete".into(), self.n.vm.clone()])
                    .is_ok()
                {
                    push(&mut rep.removed, format!("the VM {}", self.n.vm));
                }
            }
        }
        // Tart's process is found by its command line, which needs no install
        // record. So a VM that outlived its guard or its record is stopped too,
        // and until it is seen gone its fence and its folder stay.
        let pat = our_tart_run(&p.bin, &self.n.vm);
        let _ = self.run(ctx, "/usr/bin/pkill", &["-f", &pat]);
        if let Err(e) = self.wait_vm_gone(ctx) {
            push(
                &mut rep.left,
                format!(
                    "{} did not stop, so CashPilot Club kept its fence: {e}",
                    self.n.vm
                ),
            );
            for l in self.leftovers(ctx, &req) {
                push(&mut rep.left, l);
            }
            return rep;
        }
        if self
            .run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-F", "all"])
            .is_ok()
        {
            push(&mut rep.removed, format!("the pf anchor {}", self.n.anchor));
        }
        let mut keep_state = false;
        let tok_path = self.state(PF_TOKEN);
        match std::fs::read_to_string(&tok_path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                keep_state = true;
                push(
                    &mut rep.left,
                    format!(
                        "{} could not be read, so CashPilot Club kept it: open {}: {}",
                        tok_path.display(),
                        tok_path.display(),
                        errno(&e)
                    ),
                );
            }
            Err(_) => {}
            Ok(tok) => {
                let t = tok.trim();
                if !t.is_empty() {
                    match self.run(ctx, "/sbin/pfctl", &["-X", t]) {
                        Ok(_) => {
                            push(&mut rep.removed, "CashPilot Club's pf reference");
                            if std::fs::remove_file(&tok_path).is_err() {
                                keep_state = true;
                            }
                        }
                        Err(e) => {
                            keep_state = true;
                            push(
                                &mut rep.left,
                                format!(
                                    "CashPilot Club's pf reference could not be released: {}",
                                    e.message
                                ),
                            );
                        }
                    }
                }
            }
        }
        let sp = p.sharing_plist.display().to_string();
        let orig_path = self.state(SHARING_ORIG);
        // The sharing plist and the IPSW and tool caches serve every
        // instance on this Mac. While another instance's root is there, they
        // stay, and that instance inherits the original plist when it has none.
        let others = self.other_roots();
        if !others.is_empty() {
            // This may be the only copy of the original, so it goes with the
            // state folder only once every other instance has one.
            if let Err(e) = hand_over_orig(&orig_path, &others) {
                keep_state = true;
                push(
                    &mut rep.left,
                    format!(
                        "{} could not be handed to another Secure VM, so CashPilot Club kept it: {e}",
                        orig_path.display()
                    ),
                );
            }
            push(&mut rep.kept, format!("{sp}: {SHARED_KEPT}"));
        } else {
            match std::fs::read(&orig_path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    keep_state = true;
                    push(
                        &mut rep.left,
                        format!(
                            "{} could not be read, so CashPilot Club kept it: open {}: {}",
                            orig_path.display(),
                            orig_path.display(),
                            errno(&e)
                        ),
                    );
                }
                Ok(orig) if orig == b"absent" => match std::fs::remove_file(&sp) {
                    Ok(()) => {
                        push(&mut rep.removed, format!("softnet's DHCP setting in {sp}"));
                        if std::fs::remove_file(&orig_path).is_err() {
                            keep_state = true;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        push(&mut rep.removed, format!("softnet's DHCP setting in {sp}"));
                        if std::fs::remove_file(&orig_path).is_err() {
                            keep_state = true;
                        }
                    }
                    Err(e) => {
                        keep_state = true;
                        push(
                            &mut rep.left,
                            format!("{sp} could not be removed: remove {sp}: {}", errno(&e)),
                        );
                    }
                },
                Ok(orig) => match write_atomic(Path::new(&sp), &orig, 0o644) {
                    Ok(()) => {
                        push(&mut rep.removed, format!("put back {sp} as it was"));
                        if std::fs::remove_file(&orig_path).is_err() {
                            keep_state = true;
                        }
                    }
                    Err(e) => {
                        keep_state = true;
                        push(&mut rep.left, format!("{sp} could not be put back: {e}"));
                    }
                },
                Err(_) => {
                    if std::fs::symlink_metadata(&sp).is_ok() {
                        push(
                            &mut rep.kept,
                            format!(
                                "{sp}: it was there before CashPilot Club's Secure VM, so it stays. It sets the DHCP lease time of macOS's virtual networks. To remove it: sudo rm '{sp}'"
                            ),
                        );
                    }
                }
            }
        }
        if std::fs::remove_file(&p.plist).is_ok() {
            push(&mut rep.removed, p.plist.display().to_string());
        }
        if keep_state {
            for dir in [&p.bin, &p.request, &p.owner] {
                let _ = remove_all(dir);
            }
        } else if remove_all(&p.root).is_ok() {
            push(&mut rep.removed, p.root.display().to_string());
        }
        let mut owned: Vec<PathBuf> = Vec::new();
        if !req.tart_home.is_empty() {
            owned.push(self.n.vm_dir(Path::new(&req.tart_home)));
        }
        for shared in shared_caches(&req) {
            if others.is_empty() {
                owned.push(shared);
            } else if std::fs::symlink_metadata(&shared).is_ok() {
                push(
                    &mut rep.kept,
                    format!("{}: {SHARED_KEPT}", shared.display()),
                );
            }
        }
        for path in owned {
            let tart_root = if path == Path::new(&req.tools) {
                ""
            } else {
                req.tart_home.as_str()
            };
            if std::fs::symlink_metadata(&path).is_err()
                || !safe_owner_path(&path, &inst.owner_home, tart_root)
                || inst.owner.is_empty()
            {
                continue;
            }
            let ps = path.display().to_string();
            if self
                .as_owner(
                    ctx,
                    &inst,
                    &["/bin/rm".into(), "-rf".into(), "--".into(), ps.clone()],
                )
                .is_ok()
            {
                push(&mut rep.removed, ps);
            }
        }
        for l in self.leftovers(ctx, &req) {
            push(&mut rep.left, l);
        }
        rep
    }

    /// remove.go:210 `waitVMGone`.
    fn wait_vm_gone(&self, ctx: &Ctx) -> Result<(), String> {
        let deadline = self.now() + chrono::Duration::from_std(VM_GONE_WAIT).unwrap();
        loop {
            let ps = self.run(ctx, "/bin/ps", &["-axww", "-o", "args="]);
            if let Ok(out) = &ps
                && !runs_our_tart(out, self.bin(), &self.n.vm)
            {
                return Ok(());
            }
            if self.now() > deadline {
                return Err(match ps {
                    Err(e) => format!("could not read the process list: {}", e.message),
                    Ok(_) => "its Tart process still runs".into(),
                });
            }
            self.h
                .sleep(ctx, Duration::from_secs(1))
                .map_err(|e| e.to_string())?;
        }
    }

    /// remove.go:274 `Leftovers`. The record is unused there too: Go takes
    /// `inst` but reads only the request.
    pub fn leftovers(&self, ctx: &Ctx, req: &RemoveRequest) -> Vec<String> {
        let p = &self.n.paths;
        let mut left = Vec::new();
        let target = format!("system/{}", self.n.label);
        if self.run(ctx, "/bin/launchctl", &["print", &target]).is_ok() {
            left.push(format!("the daemon {} is still loaded", self.n.label));
        }
        let exists = |left: &mut Vec<String>, path: &Path| match std::fs::symlink_metadata(path) {
            Ok(_) => left.push(path.display().to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => left.push(format!(
                "{} (could not check: lstat {}: {})",
                path.display(),
                path.display(),
                errno(&e)
            )),
        };
        exists(&mut left, &p.plist);
        exists(&mut left, &p.root);
        match self.run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-sr"]) {
            Err(e) => left.push(format!(
                "pf rules in {} (could not check: {})",
                self.n.anchor, e.message
            )),
            Ok(o) if !o.trim().is_empty() => left.push(format!("pf rules in {}", self.n.anchor)),
            Ok(_) => {}
        }
        match self.run(ctx, "/sbin/pfctl", &["-a", &self.n.anchor, "-s", "Tables"]) {
            Err(e) => left.push(format!(
                "pf tables in {} (could not check: {})",
                self.n.anchor, e.message
            )),
            Ok(o) if !o.trim().is_empty() => left.push(format!("pf tables in {}", self.n.anchor)),
            Ok(_) => {}
        }
        match self.run(ctx, "/bin/ps", &["-axww", "-o", "args="]) {
            Err(e) => left.push(format!(
                "the VM's processes (could not check: {})",
                e.message
            )),
            Ok(ps) => {
                let softnet = p.bin.join(SOFTNET_EXE).display().to_string();
                let daemon = p.bin.join(DAEMON_EXE).display().to_string();
                for l in ps.split('\n') {
                    if runs_vm(l, &self.n.vm) || l.contains(&softnet) || l.contains(&daemon) {
                        left.push(format!("a process: {}", l.trim()));
                    }
                }
            }
        }
        if !req.tart_home.is_empty() {
            exists(&mut left, &self.n.vm_dir(Path::new(&req.tart_home)));
        }
        if self.other_roots().is_empty() {
            for path in shared_caches(req) {
                exists(&mut left, &path);
            }
        }
        left
    }

    /// The roots of the other Secure VM instances on this Mac: `SecureVM`
    /// or `SecureVM-<slug>` folders beside this instance's root.
    pub fn other_roots(&self) -> Vec<PathBuf> {
        let root = &self.n.paths.root;
        let (Some(parent), Some(base)) = (root.parent(), root.file_name()) else {
            return Vec::new();
        };
        let Ok(rd) = std::fs::read_dir(parent) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n != base.to_string_lossy()
                    && (n == ROOT_BASE
                        || n.strip_prefix(&format!("{ROOT_BASE}-"))
                            .is_some_and(valid_slug))
                    && e.file_type().is_ok_and(|t| t.is_dir())
            })
            .map(|e| e.path())
            .collect();
        out.sort();
        out
    }
}

/// remove.go:196 `ourTartRun`.
pub fn our_tart_run(bin: &Path, vm: &str) -> String {
    format!(
        "^{}( |$)",
        quote_meta(&format!("{} run {vm}", tart_exe(bin).display()))
    )
}

/// Gives every root in `others` that has no saved original of the sharing
/// plist a copy of the one at `orig`. No file at `orig` is nothing to give.
fn hand_over_orig(orig: &Path, others: &[PathBuf]) -> Result<(), String> {
    let b = match std::fs::read(orig) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(path_err("open", orig, &e)),
    };
    for o in others {
        let st = o.join("state");
        let dst = st.join(SHARING_ORIG);
        if std::fs::symlink_metadata(&dst).is_ok_and(|m| m.is_file()) {
            continue;
        }
        // An install that failed early leaves a root with no state folder.
        match std::fs::create_dir(&st) {
            Ok(()) => set_perm(&st, 0o755).map_err(|e| path_err("chmod", &st, &e))?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(path_err("mkdir", &st, &e)),
        }
        write_atomic(&dst, &b, 0o600)?;
    }
    Ok(())
}

/// Why a shared resource stays when another instance is installed.
pub const SHARED_KEPT: &str =
    "another Secure VM on this Mac still uses it, so it stays until the last one is removed";

/// The base name of the default root (`ROOT_DIR`'s last part).
const ROOT_BASE: &str = "SecureVM";

/// The IPSW, its partial download and the tool cache: one copy per owner,
/// whatever instance asked for them (remove.go:171-178).
fn shared_caches(req: &RemoveRequest) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if !req.tart_home.is_empty() {
        let ipsw = ipsw_path(Path::new(&req.tart_home));
        v.push(PathBuf::from(format!("{}.part", ipsw.display())));
        v.insert(0, ipsw);
    }
    if !req.tools.is_empty() {
        v.push(PathBuf::from(&req.tools));
    }
    v
}

/// Whether a process line runs `tart run <vm>` for exactly this VM name: the
/// name ends at a space or the end of the line, so `CashPilot-VM-work` is
/// not the default's `CashPilot-VM` (Go's `strings.Contains` at remove.go:304
/// had one instance to tell apart).
pub fn runs_vm(line: &str, vm: &str) -> bool {
    let needle = format!("tart run {vm}");
    line.match_indices(&needle)
        .any(|(i, _)| matches!(line.as_bytes().get(i + needle.len()), None | Some(b' ')))
}

/// Go's `regexp.QuoteMeta`: escapes only `\.+*?()|[]{}^$`, so the pattern
/// `pkill -f` gets is Go's byte for byte (`regex::escape` also escapes `-`).
pub fn quote_meta(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn runs_our_tart(ps: &str, bin: &Path, vm: &str) -> bool {
    let re = regex::Regex::new(&our_tart_run(bin, vm)).expect("escaped");
    ps.split('\n').any(|l| re.is_match(l.trim()))
}

/// remove.go:235 `safeOwnerPath`.
pub fn safe_owner_path(p: &Path, home: &str, tart_home: &str) -> bool {
    let clean = crate::install::clean(&p.display().to_string());
    if !under_root(&clean, &[home, tart_home]) {
        return false;
    }
    let dir = p.parent().unwrap_or(Path::new("/"));
    let dir = match std::fs::canonicalize(dir) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    let real: Vec<String> = [home, tart_home]
        .iter()
        .filter(|r| !r.is_empty())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .map(|r| r.display().to_string())
        .collect();
    let joined = dir.join(p.file_name().unwrap_or_default());
    let reals: Vec<&str> = real.iter().map(String::as_str).collect();
    under_root(&joined.display().to_string(), &reals)
}

/// remove.go:259 `underRoot`.
fn under_root(p: &str, roots: &[&str]) -> bool {
    roots.iter().filter(|r| !r.is_empty()).any(|root| {
        let root = crate::install::clean(root);
        p.starts_with(&format!("{root}/"))
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn our_tart_run_pattern_matches_go() {
        let bin = Path::new("/Library/Application Support/CashPilot/SecureVM/bin");
        assert_eq!(
            our_tart_run(bin, "CashPilot-VM"),
            r"^/Library/Application Support/CashPilot/SecureVM/bin/tart\.app/Contents/MacOS/tart run CashPilot-VM( |$)"
        );
        assert!(runs_our_tart(
            "  /Library/Application Support/CashPilot/SecureVM/bin/tart.app/Contents/MacOS/tart run CashPilot-VM --no-audio\n",
            bin,
            "CashPilot-VM"
        ));
        assert!(!runs_our_tart(
            "/usr/bin/sudo /Library/Application Support/CashPilot/SecureVM/bin/tart.app/Contents/MacOS/tart run CashPilot-VM",
            bin,
            "CashPilot-VM"
        ));
        // A second instance's VM is not ours.
        assert!(!runs_our_tart(
            "/Library/Application Support/CashPilot/SecureVM/bin/tart.app/Contents/MacOS/tart run CashPilot-VM-second",
            bin,
            "CashPilot-VM"
        ));
    }

    #[test]
    fn safe_owner_path_stays_in_home() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        let h = home.display().to_string();
        assert!(safe_owner_path(
            &home.join(".tart/vms/CashPilot-VM"),
            &h,
            ""
        ));
        assert!(!safe_owner_path(Path::new("/etc/passwd"), &h, ""));
        assert!(!safe_owner_path(&home, &h, ""));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", home.join("out")).unwrap();
            assert!(!safe_owner_path(&home.join("out/passwd"), &h, ""));
        }
    }
}
