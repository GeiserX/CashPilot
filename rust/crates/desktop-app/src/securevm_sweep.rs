//! Secure VM host-copy sweep job (DESKTOP.md row R21) and host-copy removal
//! (row R12), ported from Go `securevm_sweep.go` at `9aeb83bc`.

use cashpilot_securevm_core::{Clock, Ctx, SystemClock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// securevm_sweep.go:67 `sweepRetry`.
pub const SWEEP_RETRY: Duration = Duration::from_secs(60);
/// securevm_sweep.go:70 `sweepTimeout`.
pub const SWEEP_TIMEOUT: Duration = Duration::from_secs(120);

/// securevm_sweep.go:73-81 sentinel errors.
pub const ERR_SWEEP_INSTALL_GONE: &str =
    "the Secure VM install is no longer the one the sweep started for";
pub const ERR_SWEEP_ENGINE_MOVED: &str = "the Docker engine changed since the list";
pub const ERR_SWEEP_COPY_LATE: &str = "deployed while the sweep ran; the next run removes it";

/// Linux Secure VM install phases (`internal/linuxvm/status.go`).
pub const PHASE_INSTALLING: &str = "installing";
pub const PHASE_READY: &str = "ready";
pub const PHASE_REMOVING: &str = "removing";
pub const PHASE_REMOVED: &str = "removed";

/// `allow.EngineRef`: identity of the Docker engine where a host copy was seen.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineRef {
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub socket_file: String,
    #[serde(default)]
    pub engine_id: String,
}

/// `allow.HostCopy`: one container running on the host that matches an allowlisted earner.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCopy {
    pub slug: String,
    pub container_id: String,
    pub managed: bool,
    pub engine: EngineRef,
}

/// `allow.Scan`: result of scanning host Docker engines for allowlisted earners.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostScan {
    pub copies: Vec<HostCopy>,
    pub engines_checked: Vec<EngineRef>,
}

/// `store.SweepOwed`: a managed host copy removal still owed across retries.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepOwed {
    pub slug: String,
    #[serde(default)]
    pub engine: EngineRef,
    #[serde(default)]
    pub generation: String,
}

/// `store.SecureVMSweep`: persisted sweep record for one `install_id`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepRecord {
    pub install_id: String,
    pub swept_at: i64,
    pub removed: Vec<String>,
    pub others: Vec<String>,
    pub skipped: Vec<String>,
    pub done: bool,
    pub owed: Vec<SweepOwed>,
    pub late: Vec<String>,
}

/// `allow.GateState`: what root's `install.json` says about the Secure VM gate.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GateState {
    pub closed: bool,
    pub owned: bool,
    pub install_id: String,
    pub phase: String,
}

/// `securevm_sweep.go:191 sweepGate`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepGate {
    Unread,
    Closed,
    Over,
}

/// `securevm_sweep.go:214 readSweepGate`.
pub fn read_sweep_gate(st: &GateState, install_id: &str) -> SweepGate {
    if !st.closed {
        return SweepGate::Over;
    }
    if !st.owned || st.install_id.is_empty() {
        return SweepGate::Unread;
    }
    if st.install_id != install_id {
        return SweepGate::Over;
    }
    if st.phase == PHASE_INSTALLING || st.phase == PHASE_READY {
        return SweepGate::Closed;
    }
    SweepGate::Over
}

/// `securevm_sweep.go:232 sweepInstall`.
pub fn sweep_install(st: &GateState) -> String {
    if read_sweep_gate(st, &st.install_id) == SweepGate::Closed {
        st.install_id.clone()
    } else {
        String::new()
    }
}

/// Persistence seam for `HostCopySweeper` (`securevm_sweep.go:83 sweepStore`).
pub trait SweepStore: Send + Sync {
    fn record_sweep(&self, rec: SweepRecord) -> Result<(), String>;
    fn owe_sweep(&self, install_id: &str, owed: &[SweepOwed]) -> Result<(), String>;
    fn get_sweep(&self, install_id: &str) -> Result<Option<SweepRecord>, String>;
    fn get_deployment_generation(&self, slug: &str) -> Result<Option<String>, String>;
}

/// In-memory `SweepStore` for tests and offline runs.
#[derive(Default)]
pub struct InMemorySweepStore {
    sweeps: Mutex<BTreeMap<String, SweepRecord>>,
    deployments: Mutex<BTreeMap<String, String>>,
}

impl InMemorySweepStore {
    pub fn set_deployment(&self, slug: &str, generation: &str) {
        if let Ok(mut m) = self.deployments.lock() {
            m.insert(slug.to_owned(), generation.to_owned());
        }
    }

    pub fn remove_deployment(&self, slug: &str) {
        if let Ok(mut m) = self.deployments.lock() {
            m.remove(slug);
        }
    }
}

impl SweepStore for InMemorySweepStore {
    fn record_sweep(&self, mut rec: SweepRecord) -> Result<(), String> {
        let mut m = self.sweeps.lock().map_err(|_| "lock poisoned".to_owned())?;
        if let Some(prev) = m.get(&rec.install_id) {
            // Merge removed/others/skipped so concurrent runs never drop a removed line.
            for s in &prev.removed {
                if !rec.removed.contains(s) {
                    rec.removed.push(s.clone());
                }
            }
            for s in &prev.others {
                if !rec.others.contains(s) {
                    rec.others.push(s.clone());
                }
            }
        }
        m.insert(rec.install_id.clone(), rec);
        Ok(())
    }

    fn owe_sweep(&self, install_id: &str, owed: &[SweepOwed]) -> Result<(), String> {
        let mut m = self.sweeps.lock().map_err(|_| "lock poisoned".to_owned())?;
        if let Some(rec) = m.get_mut(install_id) {
            rec.owed = owed.to_vec();
        }
        Ok(())
    }

    fn get_sweep(&self, install_id: &str) -> Result<Option<SweepRecord>, String> {
        let m = self.sweeps.lock().map_err(|_| "lock poisoned".to_owned())?;
        Ok(m.get(install_id).cloned())
    }

    fn get_deployment_generation(&self, slug: &str) -> Result<Option<String>, String> {
        let m = self
            .deployments
            .lock()
            .map_err(|_| "lock poisoned".to_owned())?;
        Ok(m.get(slug).cloned())
    }
}

/// Callback seams for `HostCopySweeper` (`securevm_sweep.go:90`).
pub type ListCopiesFn = Box<dyn Fn(&Ctx) -> Result<HostScan, String> + Send + Sync>;
pub type RemoveSlugFn =
    Box<dyn Fn(&Ctx, &str, &EngineRef, &str) -> Result<(), String> + Send + Sync>;
pub type RemoveCopyFn = Box<dyn Fn(&Ctx, &HostCopy) -> Result<(), String> + Send + Sync>;
pub type GateFn = Box<dyn Fn(&str) -> SweepGate + Send + Sync>;
pub type InstallFn = Box<dyn Fn() -> String + Send + Sync>;

/// `securevm_sweep.go:90 hostCopySweeper`.
pub struct HostCopySweeper {
    list: ListCopiesFn,
    remove_slug: RemoveSlugFn,
    remove_id: RemoveCopyFn,
    store: Arc<dyn SweepStore>,
    clock: Box<dyn Clock + Send + Sync>,
    gate: GateFn,
    install: InstallFn,
    running: Mutex<BTreeSet<String>>,
}

impl HostCopySweeper {
    pub fn new(
        list: ListCopiesFn,
        remove_slug: RemoveSlugFn,
        remove_id: RemoveCopyFn,
        store: Arc<dyn SweepStore>,
        gate: GateFn,
        install: InstallFn,
    ) -> Self {
        Self {
            list,
            remove_slug,
            remove_id,
            store,
            clock: Box::new(SystemClock),
            gate,
            install,
            running: Mutex::new(BTreeSet::new()),
        }
    }

    pub fn with_clock(mut self, clock: Box<dyn Clock + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Return the human-readable lines recorded for `install_id` (for `Status.changes`).
    pub fn seen(&self, install_id: &str) -> Vec<String> {
        let Ok(Some(rec)) = self.store.get_sweep(install_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slug in &rec.removed {
            out.push(format!("removed host copy: {slug}"));
        }
        for slug in &rec.others {
            out.push(format!("other host copy left: {slug}"));
        }
        out
    }

    /// Run one sweep pass for `install_id` (`securevm_sweep.go` `run`).
    pub fn sweep_once(&self, ctx: &Ctx, install_id: &str) -> Result<SweepRecord, String> {
        if install_id.is_empty() {
            return Err(ERR_SWEEP_INSTALL_GONE.into());
        }
        {
            let mut running = self
                .running
                .lock()
                .map_err(|_| "lock poisoned".to_owned())?;
            if !running.insert(install_id.to_owned()) {
                return self
                    .store
                    .get_sweep(install_id)?
                    .ok_or_else(|| "sweep already running".to_owned());
            }
        }
        let res = self.sweep_inner(ctx, install_id);
        if let Ok(mut running) = self.running.lock() {
            running.remove(install_id);
        }
        res
    }

    fn sweep_inner(&self, ctx: &Ctx, install_id: &str) -> Result<SweepRecord, String> {
        if let Some(prev) = self.store.get_sweep(install_id)?
            && prev.done
            && prev.owed.is_empty()
        {
            return Ok(prev);
        }

        if (self.gate)(install_id) != SweepGate::Closed {
            return Err(ERR_SWEEP_INSTALL_GONE.into());
        }

        let scan = (self.list)(ctx)?;
        let mut removed = Vec::new();
        let mut others = Vec::new();
        let mut skipped = Vec::new();
        let mut owed = Vec::new();
        let mut failed = false;

        for copy in &scan.copies {
            if (self.gate)(install_id) != SweepGate::Closed {
                let rec = SweepRecord {
                    install_id: install_id.to_owned(),
                    swept_at: self.clock.now().timestamp(),
                    removed,
                    others,
                    skipped,
                    done: false,
                    owed,
                    late: Vec::new(),
                };
                let _ = self.store.record_sweep(rec);
                return Err(ERR_SWEEP_INSTALL_GONE.into());
            }

            if !copy.managed {
                if !others.contains(&copy.slug) {
                    others.push(copy.slug.clone());
                }
                continue;
            }

            let generation = self
                .store
                .get_deployment_generation(&copy.slug)?
                .unwrap_or_default();
            if !generation.is_empty() {
                match (self.remove_slug)(ctx, &copy.slug, &copy.engine, &generation) {
                    Ok(()) => {
                        if !removed.contains(&copy.slug) {
                            removed.push(copy.slug.clone());
                        }
                    }
                    Err(_) => {
                        failed = true;
                        owed.push(SweepOwed {
                            slug: copy.slug.clone(),
                            engine: copy.engine.clone(),
                            generation,
                        });
                    }
                }
            } else {
                match (self.remove_id)(ctx, copy) {
                    Ok(()) => {
                        if !removed.contains(&copy.slug) {
                            removed.push(copy.slug.clone());
                        }
                    }
                    Err(_) => {
                        failed = true;
                        if !skipped.contains(&copy.slug) {
                            skipped.push(copy.slug.clone());
                        }
                    }
                }
            }
        }

        let rec = SweepRecord {
            install_id: install_id.to_owned(),
            swept_at: self.clock.now().timestamp(),
            removed,
            others,
            skipped,
            done: !failed && owed.is_empty(),
            owed,
            late: Vec::new(),
        };
        self.store.record_sweep(rec.clone())?;
        Ok(rec)
    }

    /// Run the watch loop until `wait()` returns false (`securevm_sweep.go:178 startSecureVMSweep`).
    pub fn watch(&self, ctx: &Ctx, mut wait: impl FnMut() -> bool) {
        loop {
            let id = (self.install)();
            if !id.is_empty() {
                let _ = self.sweep_once(ctx, &id);
            }
            if ctx.err().is_some() || !wait() {
                break;
            }
        }
    }

    /// R12: Remove Desktop-managed host copies immediately (before Linux first install).
    /// Keeps all saved settings; leaves unmanaged containers untouched.
    pub fn remove_host_copies_now(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        let scan = (self.list)(ctx)?;
        let mut removed = Vec::new();
        for copy in &scan.copies {
            if !copy.managed {
                continue;
            }
            let generation = self
                .store
                .get_deployment_generation(&copy.slug)?
                .unwrap_or_default();
            if !generation.is_empty() {
                (self.remove_slug)(ctx, &copy.slug, &copy.engine, &generation)?;
            } else {
                (self.remove_id)(ctx, copy)?;
            }
            if !removed.contains(&copy.slug) {
                removed.push(copy.slug.clone());
            }
        }
        Ok(removed)
    }
}
