//! The daemon's loop (`internal/macvm/daemon.go`).

use crate::daemon::STOP_WAIT;
use crate::daemon::{DErr, Daemon, GUARD_INTERVAL};
use crate::host::MacHost;
use crate::names::{REQUEST_PROVE, REQUEST_RESTART, REQUEST_START, VERDICT_FILE, is_request};
use crate::start::StartOptions;
use crate::status::{FENCE_REPROVE, FENCE_UNPROVEN, NET_OFF, Proven};
use cashpilot_securevm_core::{Ctx, read_json};
use std::time::Duration;

/// daemon.go:17
const REQUEST_POLL: Duration = Duration::from_secs(2);

impl<H: MacHost> Daemon<H> {
    /// daemon.go:23 `Run`.
    pub fn run_daemon(&mut self, ctx: &Ctx) -> Result<(), DErr> {
        self.load_install()?;
        self.pass(ctx, true);
        self.start(ctx);
        let mut next = self.now() + chrono::Duration::from_std(GUARD_INTERVAL).unwrap();
        loop {
            if self.h.sleep(ctx, REQUEST_POLL).is_err() {
                return Ok(());
            }
            for r in self.take_requests() {
                match r.as_str() {
                    REQUEST_START => self.start(ctx),
                    REQUEST_RESTART => self.restart(ctx),
                    REQUEST_PROVE => {
                        self.prove(ctx);
                    }
                    _ => {}
                }
                next = self.now();
            }
            if self.now() < next {
                continue;
            }
            next = self.now() + chrono::Duration::from_std(GUARD_INTERVAL).unwrap();
            let st = self.pass(ctx, false);
            if st
                .changes
                .as_ref()
                .is_some_and(|c| c.iter().any(|x| x == "own-ip"))
                && !self.restart_pending
            {
                self.restart_pending = true;
                self.restart_at = None;
            }
            self.retry(ctx);
            if st.fence == FENCE_REPROVE && st.network != NET_OFF {
                self.logf("macOS or a tool changed: proving the fence again");
                self.prove(ctx);
            }
        }
    }

    /// daemon.go:70 `retry`.
    pub(crate) fn retry(&mut self, ctx: &Ctx) {
        let blocked = matches!(self.start_err, Some(DErr::TwoCopies(_)));
        let due = self.restart_at.is_none_or(|t| self.now() >= t);
        if self.restart_pending && due {
            if blocked && !self.retry_after_copies(ctx) {
                self.restart_at = Some(self.now() + chrono::Duration::minutes(1));
                self.pass(ctx, false);
                return;
            }
            self.logf(format!("restarting {} with the new deny list", self.n.vm));
            self.restart(ctx);
            if self.start_err.is_none() {
                self.restart_pending = false;
            } else {
                self.restart_at = Some(self.now() + chrono::Duration::minutes(1));
            }
        } else if blocked && !self.restart_pending {
            if self.retry_after_copies(ctx) {
                self.start(ctx);
            } else {
                self.pass(ctx, false);
            }
        }
    }

    /// daemon.go:106 `restart`.
    pub(crate) fn restart(&mut self, ctx: &Ctx) {
        let inst = match self.load_install() {
            Ok(i) => i,
            Err(e) => {
                self.start_err = Some(e);
                self.pass(ctx, false);
                return;
            }
        };
        self.stop_vm(ctx, &inst);
        let err = match self.wait_stopped(ctx, &inst, STOP_WAIT) {
            Err(e) => Some(DErr::Msg(format!(
                "could not check that the Secure VM stopped, so it was not started again: {e}"
            ))),
            Ok(vs) if vs.listed => Some(DErr::Msg(
                "the Secure VM did not stop, so it was not started again".into(),
            )),
            Ok(vs) if !vs.pids.is_empty() => Some(DErr::TwoCopies(vs.pids)),
            Ok(_) => None,
        };
        if let Some(e) = err {
            self.logf(format!("restart: {e}"));
            self.start_err = Some(e);
            self.pass(ctx, false);
            return;
        }
        self.start(ctx);
    }

    /// daemon.go:136 `start`.
    pub(crate) fn start(&mut self, ctx: &Ctx) {
        let mut err = self.start_vm(ctx, &StartOptions::default()).err();
        let mut i = 0;
        while i < 3 && err == Some(DErr::PortAmbiguous) {
            if self.h.sleep(ctx, Duration::from_secs(5)).is_err() {
                break;
            }
            err = self.start_vm(ctx, &StartOptions::default()).err();
            i += 1;
        }
        self.start_err = err.clone();
        let st = self.pass(ctx, false);
        if let Some(e) = err {
            self.logf(format!("start failed: {e}"));
            return;
        }
        if st.fence == FENCE_UNPROVEN || st.fence == FENCE_REPROVE {
            let pr: Option<Proven> = read_json(&self.state(VERDICT_FILE)).ok();
            if pr.is_none_or(|p| !p.green) || self.distrust || st.fence == FENCE_REPROVE {
                self.prove(ctx);
            }
        }
    }

    /// daemon.go:164 `takeRequests`.
    pub(crate) fn take_requests(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.n.paths.request) else {
            return Vec::new();
        };
        let mut names: Vec<(String, bool)> = entries
            .flatten()
            .map(|e| {
                let regular = e.file_type().map(|t| t.is_file()).unwrap_or(false);
                (e.file_name().to_string_lossy().into_owned(), regular)
            })
            .collect();
        // os.ReadDir sorts by name.
        names.sort();
        let mut out: Vec<String> = Vec::new();
        for (name, regular) in names {
            let p = self.n.paths.request.join(&name);
            let removed = if regular {
                std::fs::remove_file(&p)
            } else {
                std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir(&p))
            };
            if removed.is_err() {
                continue;
            }
            if regular && is_request(&name) && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}
