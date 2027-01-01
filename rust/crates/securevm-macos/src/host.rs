//! The host seam of the root side. Go reaches the OS through `Runner` plus a
//! few direct calls (`os/user`, `os.Chown`, `syscall.Flock`, `os.Executable`,
//! `exec.Command(...).Start` for Tart, `net.Listen` for the proof). The port
//! puts every one of them behind [`MacHost`], so a test drives the daemon,
//! Install and Remove with a fake that records the exact commands.

use crate::status::Install;
use cashpilot_securevm_core::{Clock, Ctx, Runner};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

/// host.go:56 `ownerEnv`.
pub fn owner_env(inst: &Install, bin: &Path) -> Vec<String> {
    vec![
        format!("PATH={}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
        format!("HOME={}", inst.owner_home),
        format!("TART_HOME={}", inst.tart_home),
        format!("USER={}", inst.owner),
        format!("LOGNAME={}", inst.owner),
    ]
}

/// host.go:70 `AsOwnerArgs`: `launchctl asuser <uid> sudo -u <owner> -H
/// env -i <env> <args>`.
pub fn as_owner_args(inst: &Install, bin: &Path, args: &[String]) -> Vec<String> {
    let mut a = vec![
        "asuser".to_owned(),
        inst.owner_uid.to_string(),
        "/usr/bin/sudo".to_owned(),
        "-u".to_owned(),
        inst.owner.clone(),
        "-H".to_owned(),
        "/usr/bin/env".to_owned(),
        "-i".to_owned(),
    ];
    a.extend(owner_env(inst, bin));
    a.extend(args.iter().cloned());
    a
}

/// A held root lock (sys_unix.go:36 `rootLock`); dropping it unlocks.
pub struct RootLock(#[allow(dead_code)] Option<std::fs::File>);

impl RootLock {
    pub fn fake() -> Self {
        Self(None)
    }

    /// A lock held on an open file; closing it unlocks (`flock`).
    pub fn held(f: std::fs::File) -> Self {
        Self(Some(f))
    }
}

/// One network interface as the proof reads it (Go's `net.Interfaces`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetIf {
    pub name: String,
    pub up: bool,
    pub loopback: bool,
    /// Each address with its prefix length.
    pub addrs: Vec<(IpAddr, u8)>,
}

/// Who reached a canary, whether or not any data came along.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Peer {
    pub addr: IpAddr,
    /// The interface of a link-local address; empty for any other address.
    pub zone: String,
    /// `tcp` or `udp`.
    pub proto: &'static str,
}

/// A host canary (proof.go:99-207).
pub trait Canary {
    fn expect(&self, token: &str);
    /// Labels that arrived with `token`, sorted.
    fn arrived(&self, token: &str) -> Vec<String>;
    /// Every peer since the last call: each accepted connection and each
    /// datagram, also an empty one.
    fn take_peers(&self) -> Vec<Peer>;
}

/// A packet capture (proof.go:211-341). `stop` returns `<addr>/<proto>`.
pub trait Capture {
    fn stop(self: Box<Self>) -> Result<BTreeSet<String>, String>;
}

/// What the proof needs from the host network.
pub trait ProofNet {
    /// proof.go:405 `randomPort`.
    fn random_port(&self) -> u16;
    /// proof.go:400 `newToken`.
    fn new_token(&self) -> String;
    fn canary(&self, port: u16) -> Result<Box<dyn Canary>, String>;
    /// The host's own positive control (proof.go:682-687).
    fn send_control(&self, port: u16, token: &str);
    fn start_capture(
        &self,
        ctx: &Ctx,
        iface: &str,
        port: u16,
        addrs: &[IpAddr],
    ) -> Result<Box<dyn Capture>, String>;
    fn interfaces(&self) -> Result<Vec<NetIf>, String>;
}

/// The host the root side runs on.
pub trait MacHost: Runner + Clock {
    /// `os.Getpid()`.
    fn pid(&self) -> u32;
    /// `Daemon.PublicIPs`: `None` when the daemon has none (Go's nil func).
    fn public_ips(&self, ctx: &Ctx) -> Option<Result<Vec<Ipv4Addr>, String>>;
    /// `Daemon.HostBuild`: `None` when the daemon has none.
    fn host_build(&self, ctx: &Ctx) -> Option<Result<String, String>>;
    /// host.go:87 `startDetached`: Tart as the owner in its own process
    /// group, output in `log_path`, returns at once.
    fn start_tart(
        &self,
        inst: &Install,
        bin: &Path,
        log_path: &Path,
        args: &[String],
    ) -> Result<(), String>;
    /// install.go:56 `lookupOwner`'s `user.Lookup`: uid and home.
    fn lookup_user(&self, name: &str) -> Result<(String, String), String>;
    /// `os.Chown(path, uid, gid)`; -1 leaves one unchanged.
    fn chown(&self, path: &Path, uid: i64, gid: i64) -> std::io::Result<()>;
    /// `(*os.File).Chown`: through the open file, so a swapped path cannot
    /// redirect it (files.go:111).
    fn fchown(&self, f: &std::fs::File, uid: i64, gid: i64) -> std::io::Result<()>;
    /// `os.Lchown`.
    fn lchown(&self, path: &Path, uid: i64, gid: i64) -> std::io::Result<()>;
    /// Removes one file.
    fn remove_file(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }
    /// sys_unix.go:36 `rootLock`.
    fn root_lock(&self, dir: &Path) -> Result<RootLock, String>;
    /// `os.Executable()` with links resolved.
    fn executable(&self) -> Result<PathBuf, String>;
    /// files.go:31 `FreeBytes`.
    fn free_bytes(&self, path: &Path) -> Result<i64, String>;
    /// The uid that owns `path` (`os.Stat` + `statOwner`).
    fn file_uid(&self, path: &Path) -> std::io::Result<u32>;
    fn proof_net(&self) -> &dyn ProofNet;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn as_owner_args_vector() {
        let inst = Install {
            owner: "alice".into(),
            owner_uid: 501,
            owner_home: "/Users/alice".into(),
            tart_home: "/Users/alice/.tart".into(),
            ..Install::default()
        };
        let bin = Path::new("/Library/Application Support/CashPilot/SecureVM/bin");
        assert_eq!(
            as_owner_args(&inst, bin, &["tart".into(), "list".into()]),
            [
                "asuser",
                "501",
                "/usr/bin/sudo",
                "-u",
                "alice",
                "-H",
                "/usr/bin/env",
                "-i",
                "PATH=/Library/Application Support/CashPilot/SecureVM/bin:/usr/bin:/bin:/usr/sbin:/sbin",
                "HOME=/Users/alice",
                "TART_HOME=/Users/alice/.tart",
                "USER=alice",
                "LOGNAME=alice",
                "tart",
                "list"
            ]
        );
    }
}
