//! A fake host for tests: it records every command and answers from a table.

use crate::host::{Canary, Capture, MacHost, NetIf, ProofNet, RootLock};
use crate::status::Install;
use cashpilot_securevm_core::{Clock, Ctx, CtxError, FakeClock, RunError, Runner, WallTime};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct FakeNet;

impl ProofNet for FakeNet {
    fn random_port(&self) -> u16 {
        40001
    }
    fn new_token(&self) -> String {
        "cpm-0000000000000000".into()
    }
    fn canary(&self, _: u16) -> Result<Box<dyn Canary>, String> {
        Err("no canary in tests".into())
    }
    fn send_control(&self, _: u16, _: &str) {}
    fn start_capture(
        &self,
        _: &Ctx,
        _: &str,
        _: u16,
        _: &[IpAddr],
    ) -> Result<Box<dyn Capture>, String> {
        Err("no capture in tests".into())
    }
    fn interfaces(&self) -> Result<Vec<NetIf>, String> {
        Ok(Vec::new())
    }
}

/// After the command that starts with `.1` ran `.0` more times, the command
/// that starts with `.2` answers `.3`.
type Later = (usize, String, String, Result<String, RunError>);
type OnRun = Box<dyn Fn(&str)>;
type OnFchown = Box<dyn Fn(&std::fs::File, i64, i64)>;

/// Answers: the first entry whose prefix starts the command line wins.
pub struct FakeHost {
    pub clock: FakeClock,
    pub calls: RefCell<Vec<String>>,
    pub answers: RefCell<Vec<(String, Result<String, RunError>)>>,
    pub public: Option<Vec<Ipv4Addr>>,
    pub exe: PathBuf,
    pub uid: (String, String),
    pub started: RefCell<Vec<Vec<String>>>,
    /// Sees each command line as it runs.
    pub on_run: Option<OnRun>,
    /// Sees each file given a new owner by its open descriptor.
    pub on_fchown: Option<OnFchown>,
    /// Every path given a new owner by name.
    pub chowned: RefCell<Vec<PathBuf>>,
    /// Answers that change during a test.
    pub later: RefCell<Vec<Later>>,
    net: FakeNet,
}

impl FakeHost {
    pub fn new() -> Self {
        Self {
            clock: FakeClock::at(
                chrono::DateTime::parse_from_rfc3339("2026-05-01T10:00:00+02:00").unwrap(),
            ),
            calls: RefCell::default(),
            answers: RefCell::default(),
            public: None,
            exe: PathBuf::from("/Applications/CashPilot.app/Contents/MacOS/cashpilot"),
            uid: ("501".into(), "/Users/alice".into()),
            started: RefCell::default(),
            on_run: None,
            on_fchown: None,
            chowned: RefCell::default(),
            later: RefCell::default(),
            net: FakeNet,
        }
    }

    pub fn answer(&self, prefix: &str, r: Result<&str, (i32, &str)>) {
        let r = r
            .map(str::to_owned)
            .map_err(|(c, m)| RunError::new(Some(c), m));
        self.answers.borrow_mut().push((prefix.into(), r));
    }
}

impl Runner for FakeHost {
    fn run_input(
        &self,
        ctx: &Ctx,
        _: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError> {
        if let Some(e) = ctx.err() {
            return Err(RunError::new(None, e.to_string()));
        }
        let line = std::iter::once(name.to_owned())
            .chain(args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.borrow_mut().push(line.clone());
        if let Some(f) = &self.on_run {
            f(&line);
        }
        let now = self
            .answers
            .borrow()
            .iter()
            .find(|(p, _)| line.starts_with(p.as_str()))
            .map_or(Ok(String::new()), |(_, r)| r.clone());
        self.later
            .borrow_mut()
            .retain_mut(|(times, after, prefix, r)| {
                if !line.starts_with(after.as_str()) {
                    return true;
                }
                *times -= 1;
                if *times == 0 {
                    let mut answers = self.answers.borrow_mut();
                    answers.insert(0, (prefix.clone(), r.clone()));
                }
                *times > 0
            });
        now
    }
}

impl Clock for FakeHost {
    fn now(&self) -> WallTime {
        self.clock.now()
    }
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        self.clock.sleep(ctx, d)
    }
}

impl MacHost for FakeHost {
    fn pid(&self) -> u32 {
        4242
    }
    fn public_ips(&self, _: &Ctx) -> Option<Result<Vec<Ipv4Addr>, String>> {
        self.public.clone().map(Ok)
    }
    fn host_build(&self, _: &Ctx) -> Option<Result<String, String>> {
        Some(Ok("25A354".into()))
    }
    fn start_tart(&self, _: &Install, _: &Path, _: &Path, args: &[String]) -> Result<(), String> {
        self.started.borrow_mut().push(args.to_vec());
        Ok(())
    }
    fn lookup_user(&self, name: &str) -> Result<(String, String), String> {
        if name == "alice" {
            Ok(self.uid.clone())
        } else {
            Err(format!("user: unknown user {name}"))
        }
    }
    fn chown(&self, p: &Path, _: i64, _: i64) -> std::io::Result<()> {
        self.chowned.borrow_mut().push(p.into());
        Ok(())
    }
    fn fchown(&self, f: &std::fs::File, uid: i64, gid: i64) -> std::io::Result<()> {
        if let Some(see) = &self.on_fchown {
            see(f, uid, gid);
        }
        Ok(())
    }
    fn lchown(&self, p: &Path, _: i64, _: i64) -> std::io::Result<()> {
        self.chowned.borrow_mut().push(p.into());
        Ok(())
    }
    fn root_lock(&self, _: &Path) -> Result<RootLock, String> {
        Ok(RootLock::fake())
    }
    fn executable(&self) -> Result<PathBuf, String> {
        Ok(self.exe.clone())
    }
    fn free_bytes(&self, _: &Path) -> Result<i64, String> {
        Ok(500 << 30)
    }
    fn file_uid(&self, path: &Path) -> std::io::Result<u32> {
        std::fs::metadata(path).map(|_| 501)
    }
    fn proof_net(&self) -> &dyn ProofNet {
        &self.net
    }
}

#[allow(dead_code)]
pub fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}
