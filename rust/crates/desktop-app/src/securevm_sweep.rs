//! Secure VM host-copy sweep job (DESKTOP.md row R21) and host-copy removal
//! (row R12), ported from Go `securevm_sweep.go` at `9aeb83bc`.
//!
//! Coordinates per-slug locking, container-ID-matched generation lookup,
//! Docker engine pinning (`ERR_SWEEP_ENGINE_MOVED`), pre-removal `owe_sweep`,
//! post-removal rescan settlement, persistent `owed`/`late` lists, in-memory
//! `pending` retry on store write failure, and a SQLite-backed `SqliteSweepStore`.

use cashpilot_securevm_core::{Clock, Ctx, SystemClock};
use rusqlite::{Connection, OptionalExtension, params};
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
    pub skipped: Vec<String>,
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

/// Deployment snapshot used to match a listed host copy against the exact
/// deployment row that owns it (preventing targeting a replacement deployment).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeploymentSnapshot {
    pub slug: String,
    pub container_id: String,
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
    fn get_deployment(&self, slug: &str) -> Result<Option<DeploymentSnapshot>, String>;
}

/// In-memory `SweepStore` for tests and offline runs.
#[derive(Default)]
pub struct InMemorySweepStore {
    sweeps: Mutex<BTreeMap<String, SweepRecord>>,
    deployments: Mutex<BTreeMap<String, DeploymentSnapshot>>,
    fail_next_record: Mutex<bool>,
}

impl InMemorySweepStore {
    pub fn set_deployment(&self, slug: &str, container_id: &str, generation: &str) {
        if let Ok(mut m) = self.deployments.lock() {
            m.insert(
                slug.to_owned(),
                DeploymentSnapshot {
                    slug: slug.to_owned(),
                    container_id: container_id.to_owned(),
                    generation: generation.to_owned(),
                },
            );
        }
    }

    pub fn remove_deployment(&self, slug: &str) {
        if let Ok(mut m) = self.deployments.lock() {
            m.remove(slug);
        }
    }

    pub fn set_fail_next_record(&self, fail: bool) {
        if let Ok(mut f) = self.fail_next_record.lock() {
            *f = fail;
        }
    }
}

impl SweepStore for InMemorySweepStore {
    fn record_sweep(&self, mut rec: SweepRecord) -> Result<(), String> {
        if let Ok(mut f) = self.fail_next_record.lock()
            && *f
        {
            *f = false;
            return Err("simulated record write failure".into());
        }
        let mut m = self.sweeps.lock().map_err(|_| "lock poisoned".to_owned())?;
        if let Some(prev) = m.get(&rec.install_id) {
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
        let entry = m
            .entry(install_id.to_owned())
            .or_insert_with(|| SweepRecord {
                install_id: install_id.to_owned(),
                ..SweepRecord::default()
            });
        for o in owed {
            if !entry.owed.contains(o) {
                entry.owed.push(o.clone());
            }
        }
        Ok(())
    }

    fn get_sweep(&self, install_id: &str) -> Result<Option<SweepRecord>, String> {
        let m = self.sweeps.lock().map_err(|_| "lock poisoned".to_owned())?;
        Ok(m.get(install_id).cloned())
    }

    fn get_deployment(&self, slug: &str) -> Result<Option<DeploymentSnapshot>, String> {
        let m = self
            .deployments
            .lock()
            .map_err(|_| "lock poisoned".to_owned())?;
        Ok(m.get(slug).cloned())
    }
}

/// SQLite-backed `SweepStore` operating directly on `store-desktop`'s
/// `securevm_sweeps` and `deployments` tables.
pub struct SqliteSweepStore {
    conn: Mutex<Connection>,
}

impl SqliteSweepStore {
    pub fn new(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
        }
    }
}

impl SweepStore for SqliteSweepStore {
    fn record_sweep(&self, mut rec: SweepRecord) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "lock poisoned".to_owned())?;
        if let Ok(Some(prev)) = Self::get_sweep_conn(&conn, &rec.install_id) {
            for s in prev.removed {
                if !rec.removed.contains(&s) {
                    rec.removed.push(s);
                }
            }
            for s in prev.others {
                if !rec.others.contains(&s) {
                    rec.others.push(s);
                }
            }
        }
        let removed_json = serde_json::to_string(&rec.removed).map_err(|e| e.to_string())?;
        let others_json = serde_json::to_string(&rec.others).map_err(|e| e.to_string())?;
        let skipped_json = serde_json::to_string(&rec.skipped).map_err(|e| e.to_string())?;
        let owed_json = serde_json::to_string(&rec.owed).map_err(|e| e.to_string())?;
        let late_json = serde_json::to_string(&rec.late).map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO securevm_sweeps (install_id, swept_at, removed, others, skipped, done, owed, late) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(install_id) DO UPDATE SET \
               swept_at = excluded.swept_at, \
               removed = excluded.removed, \
               others = excluded.others, \
               skipped = excluded.skipped, \
               done = excluded.done, \
               owed = excluded.owed, \
               late = excluded.late",
            params![
                rec.install_id,
                rec.swept_at,
                removed_json,
                others_json,
                skipped_json,
                i32::from(rec.done),
                owed_json,
                late_json
            ],
        )
        .map_err(|e| format!("sqlite record_sweep: {e}"))?;
        Ok(())
    }

    fn owe_sweep(&self, install_id: &str, owed: &[SweepOwed]) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "lock poisoned".to_owned())?;
        let mut rec = Self::get_sweep_conn(&conn, install_id)?.unwrap_or_else(|| SweepRecord {
            install_id: install_id.to_owned(),
            ..SweepRecord::default()
        });
        for o in owed {
            if !rec.owed.contains(o) {
                rec.owed.push(o.clone());
            }
        }
        let owed_json = serde_json::to_string(&rec.owed).map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO securevm_sweeps (install_id, swept_at, owed) VALUES (?1, ?2, ?3) \
             ON CONFLICT(install_id) DO UPDATE SET owed = excluded.owed",
            params![install_id, rec.swept_at, owed_json],
        )
        .map_err(|e| format!("sqlite owe_sweep: {e}"))?;
        Ok(())
    }

    fn get_sweep(&self, install_id: &str) -> Result<Option<SweepRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "lock poisoned".to_owned())?;
        Self::get_sweep_conn(&conn, install_id)
    }

    fn get_deployment(&self, slug: &str) -> Result<Option<DeploymentSnapshot>, String> {
        let conn = self.conn.lock().map_err(|_| "lock poisoned".to_owned())?;
        conn.query_row(
            "SELECT slug, container_id, generation FROM deployments WHERE slug = ?1",
            params![slug],
            |row| {
                Ok(DeploymentSnapshot {
                    slug: row.get(0)?,
                    container_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    generation: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                })
            },
        )
        .optional()
        .map_err(|e| format!("sqlite get_deployment: {e}"))
    }
}

impl SqliteSweepStore {
    fn get_sweep_conn(conn: &Connection, install_id: &str) -> Result<Option<SweepRecord>, String> {
        conn.query_row(
            "SELECT install_id, swept_at, removed, others, skipped, done, owed, late \
             FROM securevm_sweeps WHERE install_id = ?1",
            params![install_id],
            |row| {
                let removed_s: String = row.get(2)?;
                let others_s: String = row.get(3)?;
                let skipped_s: String = row.get(4)?;
                let done_i: i32 = row.get(5)?;
                let owed_s: String = row.get(6)?;
                let late_s: String = row.get(7)?;
                Ok(SweepRecord {
                    install_id: row.get(0)?,
                    swept_at: row.get(1)?,
                    removed: serde_json::from_str(&removed_s).unwrap_or_default(),
                    others: serde_json::from_str(&others_s).unwrap_or_default(),
                    skipped: serde_json::from_str(&skipped_s).unwrap_or_default(),
                    done: done_i != 0,
                    owed: serde_json::from_str(&owed_s).unwrap_or_default(),
                    late: serde_json::from_str(&late_s).unwrap_or_default(),
                })
            },
        )
        .optional()
        .map_err(|e| format!("sqlite get_sweep: {e}"))
    }
}

#[derive(Clone, Debug, Default)]
struct SweepPending {
    removed: Vec<String>,
    owed: Vec<SweepOwed>,
    late: Vec<String>,
}

/// Callback seams for `HostCopySweeper` (`securevm_sweep.go:90`).
pub type ListCopiesFn = Box<dyn Fn(&Ctx) -> Result<HostScan, String> + Send + Sync>;
pub type RemoveSlugFn =
    Box<dyn Fn(&Ctx, &str, &EngineRef, &str) -> Result<(), String> + Send + Sync>;
pub type RemoveCopyFn = Box<dyn Fn(&Ctx, &HostCopy) -> Result<(), String> + Send + Sync>;
pub type GateFn = Box<dyn Fn(&str) -> SweepGate + Send + Sync>;
pub type InstallFn = Box<dyn Fn() -> String + Send + Sync>;
pub type HoldSlugsFn =
    Box<dyn Fn(&Ctx, &[String]) -> Result<Box<dyn FnOnce() + Send>, String> + Send + Sync>;
pub type ResolvedEngineFn = Box<dyn Fn() -> Result<String, String> + Send + Sync>;
pub type CanonEngineFn = Box<dyn Fn(&str) -> String + Send + Sync>;

/// `securevm_sweep.go:90 hostCopySweeper`.
pub struct HostCopySweeper {
    list: ListCopiesFn,
    remove_slug: RemoveSlugFn,
    remove_id: RemoveCopyFn,
    hold: Option<HoldSlugsFn>,
    resolved: Option<ResolvedEngineFn>,
    canon: Option<CanonEngineFn>,
    store: Arc<dyn SweepStore>,
    clock: Box<dyn Clock + Send + Sync>,
    gate: GateFn,
    install: InstallFn,
    running: Mutex<BTreeSet<String>>,
    pending: Mutex<BTreeMap<String, SweepPending>>,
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
            hold: None,
            resolved: None,
            canon: None,
            store,
            clock: Box::new(SystemClock),
            gate,
            install,
            running: Mutex::new(BTreeSet::new()),
            pending: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn with_clock(mut self, clock: Box<dyn Clock + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_hold(mut self, hold: HoldSlugsFn) -> Self {
        self.hold = Some(hold);
        self
    }

    pub fn with_engine_pin(mut self, resolved: ResolvedEngineFn, canon: CanonEngineFn) -> Self {
        self.resolved = Some(resolved);
        self.canon = Some(canon);
        self
    }

    fn canon_addr(&self, addr: &str) -> String {
        match &self.canon {
            Some(c) => c(addr),
            None => addr.to_owned(),
        }
    }

    fn check_engine_pinned(&self, expected: &EngineRef) -> Result<(), String> {
        if expected.addr.is_empty() {
            return Ok(());
        }
        let Some(ref resolved) = self.resolved else {
            return Ok(());
        };
        let cur = resolved()?;
        if self.canon_addr(&cur) != self.canon_addr(&expected.addr) {
            return Err(ERR_SWEEP_ENGINE_MOVED.into());
        }
        Ok(())
    }

    /// Return human-readable lines recorded for `install_id` (`Status.changes`),
    /// including removed copies, unmanaged others, and skipped sockets.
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
        for sock in &rec.skipped {
            out.push(format!("skipped engine socket: {sock}"));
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
        let prev = self.store.get_sweep(install_id)?;
        let pending_mem = self
            .pending
            .lock()
            .ok()
            .and_then(|m| m.get(install_id).cloned())
            .unwrap_or_default();

        // Only short-circuit when done AND no owed, late, or pending-memory items exist!
        if let Some(ref rec) = prev
            && rec.done
            && rec.owed.is_empty()
            && rec.late.is_empty()
            && pending_mem.owed.is_empty()
            && pending_mem.late.is_empty()
            && pending_mem.removed.is_empty()
        {
            return Ok(rec.clone());
        }

        if (self.gate)(install_id) != SweepGate::Closed {
            return Err(ERR_SWEEP_INSTALL_GONE.into());
        }

        // Seed from persisted record + pending memory so nothing is ever forgotten.
        let mut removed = prev.as_ref().map(|r| r.removed.clone()).unwrap_or_default();
        let mut others = prev.as_ref().map(|r| r.others.clone()).unwrap_or_default();
        let mut skipped = prev.as_ref().map(|r| r.skipped.clone()).unwrap_or_default();
        let mut owed = prev.as_ref().map(|r| r.owed.clone()).unwrap_or_default();
        let mut late = prev.as_ref().map(|r| r.late.clone()).unwrap_or_default();

        for r in pending_mem.removed {
            if !removed.contains(&r) {
                removed.push(r);
            }
        }
        for o in pending_mem.owed {
            if !owed.contains(&o) {
                owed.push(o);
            }
        }
        for l in pending_mem.late {
            if !late.contains(&l) {
                late.push(l);
            }
        }

        // Take locks for all known slugs before listing.
        let mut held_slugs: Vec<String> = owed.iter().map(|o| o.slug.clone()).collect();
        for l in &late {
            if !held_slugs.contains(l) {
                held_slugs.push(l.clone());
            }
        }
        held_slugs.sort();
        held_slugs.dedup();
        let _release = if let Some(ref hold) = self.hold {
            Some(hold(ctx, &held_slugs)?)
        } else {
            None
        };

        let scan1 = (self.list)(ctx)?;
        for s in &scan1.skipped {
            if !skipped.contains(s) {
                skipped.push(s.clone());
            }
        }

        let mut failed = false;
        let mut new_owed: Vec<SweepOwed> = Vec::new();
        let mut next_late: Vec<String> = Vec::new();

        for copy in &scan1.copies {
            if !copy.managed {
                if !others.contains(&copy.slug) {
                    others.push(copy.slug.clone());
                }
                continue;
            }
            // If we are holding locks and this slug was not locked, defer as `late`.
            if self.hold.is_some() && !held_slugs.is_empty() && !held_slugs.contains(&copy.slug) {
                if !next_late.contains(&copy.slug) {
                    next_late.push(copy.slug.clone());
                }
                continue;
            }

            // Look up deployment and MATCH container_id so a replacement deployment
            // under the same slug is NEVER targeted!
            let dep = self.store.get_deployment(&copy.slug)?;
            // Re-check gate AFTER deployment lookup!
            if (self.gate)(install_id) != SweepGate::Closed {
                self.persist_or_stash(
                    install_id,
                    SweepRecord {
                        install_id: install_id.to_owned(),
                        swept_at: self.clock.now().timestamp(),
                        removed,
                        others,
                        skipped,
                        done: false,
                        owed,
                        late: next_late,
                    },
                );
                return Err(ERR_SWEEP_INSTALL_GONE.into());
            }

            let matched_gen = dep.and_then(|d| {
                if !d.generation.is_empty()
                    && (d.container_id.is_empty() || d.container_id == copy.container_id)
                {
                    Some(d.generation)
                } else {
                    None
                }
            });

            if let Some(generation) = matched_gen {
                let entry = SweepOwed {
                    slug: copy.slug.clone(),
                    engine: copy.engine.clone(),
                    generation,
                };
                if !owed.contains(&entry) {
                    owed.push(entry.clone());
                }
                new_owed.push(entry);
            } else {
                // Container ID did not match current deployment (replaced) or no deployment row:
                // remove only the specific listed container ID, never the replacement deployment!
                if (self.remove_id)(ctx, copy).is_err() {
                    failed = true;
                    if !skipped.contains(&copy.slug) {
                        skipped.push(copy.slug.clone());
                    }
                } else if !removed.contains(&copy.slug) {
                    removed.push(copy.slug.clone());
                }
            }
        }

        // Persist owed entries via `owe_sweep` BEFORE invoking `remove_slug`!
        if !new_owed.is_empty() {
            let _ = self.store.owe_sweep(install_id, &owed);
        }

        // Process all owed entries (checking gate + engine pin before each removal).
        let mut attempted_owed: Vec<SweepOwed> = Vec::new();
        for entry in &owed {
            if (self.gate)(install_id) != SweepGate::Closed {
                self.persist_or_stash(
                    install_id,
                    SweepRecord {
                        install_id: install_id.to_owned(),
                        swept_at: self.clock.now().timestamp(),
                        removed,
                        others,
                        skipped,
                        done: false,
                        owed: owed.clone(),
                        late: next_late,
                    },
                );
                return Err(ERR_SWEEP_INSTALL_GONE.into());
            }
            if self.check_engine_pinned(&entry.engine).is_err() {
                failed = true;
                continue;
            }
            match (self.remove_slug)(ctx, &entry.slug, &entry.engine, &entry.generation) {
                Ok(()) => {
                    if !removed.contains(&entry.slug) {
                        removed.push(entry.slug.clone());
                    }
                    attempted_owed.push(entry.clone());
                }
                Err(_) => {
                    failed = true;
                }
            }
        }

        // Second scan to settle owed entries: an entry settles ONLY when the second
        // scan succeeded and found no managed copy of its slug on its engine!
        let mut remaining_owed = owed;
        if !attempted_owed.is_empty() {
            match (self.list)(ctx) {
                Ok(scan2) => {
                    remaining_owed.retain(|o| {
                        if !attempted_owed.contains(o) {
                            return true;
                        }
                        scan2.copies.iter().any(|c| {
                            c.managed
                                && c.slug == o.slug
                                && (o.engine.addr.is_empty()
                                    || self.canon_addr(&c.engine.addr)
                                        == self.canon_addr(&o.engine.addr))
                        })
                    });
                }
                Err(_) => {
                    failed = true;
                }
            }
        }

        // Merge any remaining late items.
        for l in late {
            if !next_late.contains(&l) && !removed.contains(&l) {
                next_late.push(l);
            }
        }

        let rec = SweepRecord {
            install_id: install_id.to_owned(),
            swept_at: self.clock.now().timestamp(),
            removed,
            others,
            skipped,
            done: !failed && remaining_owed.is_empty() && next_late.is_empty(),
            owed: remaining_owed,
            late: next_late,
        };

        if let Err(e) = self.store.record_sweep(rec.clone()) {
            self.stash_pending(install_id, &rec);
            return Err(e);
        }
        if let Ok(mut p) = self.pending.lock() {
            p.remove(install_id);
        }
        Ok(rec)
    }

    fn persist_or_stash(&self, install_id: &str, rec: SweepRecord) {
        if self.store.record_sweep(rec.clone()).is_err() {
            self.stash_pending(install_id, &rec);
        }
    }

    fn stash_pending(&self, install_id: &str, rec: &SweepRecord) {
        if let Ok(mut map) = self.pending.lock() {
            let p = map.entry(install_id.to_owned()).or_default();
            for r in &rec.removed {
                if !p.removed.contains(r) {
                    p.removed.push(r.clone());
                }
            }
            for o in &rec.owed {
                if !p.owed.contains(o) {
                    p.owed.push(o.clone());
                }
            }
            for l in &rec.late {
                if !p.late.contains(l) {
                    p.late.push(l.clone());
                }
            }
        }
    }

    /// Run the watch loop until `wait()` returns false (`securevm_sweep.go:178`).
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
    /// Matches container_id before calling `remove_slug`, keeps settings, leaves unmanaged copies.
    pub fn remove_host_copies_now(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        let scan = (self.list)(ctx)?;
        let mut removed = Vec::new();
        for copy in &scan.copies {
            if !copy.managed {
                continue;
            }
            let dep = self.store.get_deployment(&copy.slug)?;
            let matched_gen = dep.and_then(|d| {
                if !d.generation.is_empty()
                    && (d.container_id.is_empty() || d.container_id == copy.container_id)
                {
                    Some(d.generation)
                } else {
                    None
                }
            });
            if let Some(generation) = matched_gen {
                self.check_engine_pinned(&copy.engine)?;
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
