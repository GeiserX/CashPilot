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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct SocketId {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineRef {
    pub addr: String,
    #[serde(skip_serializing_if = "SocketId::empty")]
    pub socket: SocketId,
    #[serde(
        rename = "daemon",
        alias = "engineId",
        skip_serializing_if = "String::is_empty"
    )]
    pub engine_id: String,
}
impl SocketId {
    fn empty(&self) -> bool {
        *self == Self::default()
    }
}
impl EngineRef {
    fn same(&self, other: &Self) -> bool {
        !self.addr.is_empty()
            && self.addr == other.addr
            && if !self.engine_id.is_empty() || !other.engine_id.is_empty() {
                self.engine_id == other.engine_id
            } else {
                !self.socket.empty() && self.socket == other.socket
            }
    }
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

/// Go writes a flat record. Read old slug-only rows and the earlier nested form too.
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(from = "OwedWire")]
pub struct SweepOwed {
    pub slug: String,
    #[serde(flatten)]
    pub engine: EngineRef,
    #[serde(rename = "gen", skip_serializing_if = "String::is_empty")]
    pub generation: String,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum OwedWire {
    Legacy(String),
    Record {
        slug: String,
        engine: Option<EngineRef>,
        #[serde(default, alias = "generation")]
        r#gen: String,
        #[serde(flatten)]
        flat: EngineRef,
    },
}
impl From<OwedWire> for SweepOwed {
    fn from(value: OwedWire) -> Self {
        match value {
            OwedWire::Legacy(slug) => Self {
                slug,
                ..Self::default()
            },
            OwedWire::Record {
                slug,
                engine,
                r#gen,
                flat,
            } => Self {
                slug,
                engine: engine.unwrap_or(flat),
                generation: r#gen,
            },
        }
    }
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
    #[serde(skip)]
    pub settled: Vec<SweepOwed>,
    #[serde(skip)]
    pub cleared: Vec<String>,
}

fn unique<T: Ord>(v: &mut Vec<T>) {
    v.sort();
    v.dedup();
}

impl SweepRecord {
    // Only explicit settlements may erase another writer's pending work.
    fn merge(&mut self, prev: Option<Self>) {
        if let Some(old) = prev {
            if old.swept_at != 0 {
                self.swept_at = old.swept_at;
            }
            self.done |= old.done;
            self.owed.extend(old.owed);
            self.late.extend(old.late);
            self.removed.extend(old.removed);
            self.others.extend(old.others);
            self.skipped.extend(old.skipped);
        }
        self.owed
            .retain(|o| !o.slug.is_empty() && !self.settled.contains(o));
        self.late
            .retain(|s| !s.is_empty() && !self.cleared.contains(s));
        self.settled.clear();
        self.cleared.clear();
        unique(&mut self.owed);
        for names in [
            &mut self.late,
            &mut self.removed,
            &mut self.others,
            &mut self.skipped,
        ] {
            unique(names);
        }
    }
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
        rec.merge(m.remove(&rec.install_id));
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
        let mut conn = self.conn.lock().map_err(|_| "lock poisoned".to_owned())?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        if rec.swept_at == 0 {
            rec.swept_at = SystemClock.now().timestamp();
        }
        rec.merge(Self::get_sweep_conn(&tx, &rec.install_id)?);
        let removed_json = serde_json::to_string(&rec.removed).map_err(|e| e.to_string())?;
        let others_json = serde_json::to_string(&rec.others).map_err(|e| e.to_string())?;
        let skipped_json = serde_json::to_string(&rec.skipped).map_err(|e| e.to_string())?;
        let owed_json = serde_json::to_string(&rec.owed).map_err(|e| e.to_string())?;
        let late_json = serde_json::to_string(&rec.late).map_err(|e| e.to_string())?;
        tx.execute(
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
        tx.commit().map_err(|e| e.to_string())
    }

    fn owe_sweep(&self, install_id: &str, owed: &[SweepOwed]) -> Result<(), String> {
        self.record_sweep(SweepRecord {
            install_id: install_id.into(),
            owed: owed.to_vec(),
            ..Default::default()
        })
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

fn decode_list<T: serde::de::DeserializeOwned>(s: &str) -> rusqlite::Result<Vec<T>> {
    serde_json::from_str::<Option<Vec<Option<T>>>>(s)
        .map(|items| items.unwrap_or_default().into_iter().flatten().collect())
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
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
                    removed: decode_list(&removed_s)?,
                    others: decode_list(&others_s)?,
                    skipped: decode_list(&skipped_s)?,
                    done: done_i != 0,
                    // Earlier releases included nulls and unrelated values among
                    // the slug strings. Reject malformed JSON at the list boundary.
                    owed: decode_list::<serde_json::Value>(&owed_s)?
                        .into_iter()
                        .filter_map(|v| serde_json::from_value::<SweepOwed>(v).ok())
                        .filter(|o| !o.slug.is_empty())
                        .collect(),
                    late: decode_list(&late_s)?,
                    ..Default::default()
                })
            },
        )
        .optional()
        .map_err(|e| format!("sqlite get_sweep: {e}"))
    }
}

struct Held {
    slugs: BTreeSet<String>,
    release: Option<Box<dyn FnOnce() + Send>>,
}
impl Drop for Held {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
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
    pending: Mutex<BTreeMap<String, SweepRecord>>,
}

impl HostScan {
    fn checked(&self, expected: &EngineRef) -> bool {
        self.engines_checked.iter().any(|r| r.same(expected))
            && !self
                .engines_checked
                .iter()
                .any(|r| r.addr == expected.addr && !r.same(expected))
    }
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

    fn lock_slugs(&self, ctx: &Ctx, rec: &SweepRecord) -> Result<Held, String> {
        let mut slugs: BTreeSet<_> = rec
            .owed
            .iter()
            .map(|o| o.slug.clone())
            .chain(rec.late.iter().cloned())
            .collect();
        for copy in (self.list)(ctx)?.copies {
            if copy.managed && !copy.slug.is_empty() {
                slugs.insert(copy.slug);
            }
        }
        let hold = self
            .hold
            .as_ref()
            .ok_or("service lock provider unavailable")?;
        let release = hold(ctx, &slugs.iter().cloned().collect::<Vec<_>>())?;
        Ok(Held {
            slugs,
            release: Some(release),
        })
    }

    /// The address of the engine Desktop resolves now, as a list names it.
    /// `None` when nothing resolves it or the read fails.
    fn resolved_addr(&self) -> Option<String> {
        let cur = self.resolved.as_ref()?().ok()?;
        Some(self.canon_addr(&cur))
    }

    fn pinned(&self, expected: &EngineRef, scan: &HostScan) -> bool {
        scan.checked(expected)
            && (self.resolved.is_none()
                || self.resolved_addr().as_deref() == Some(expected.addr.as_str()))
    }

    /// The engine Desktop resolves now as `scan` checked it, or `None`.
    fn resolved_in(&self, scan: &HostScan) -> Option<EngineRef> {
        let addr = self.resolved_addr()?;
        scan.engines_checked
            .iter()
            .find(|r| r.addr == addr && scan.checked(r))
            .cloned()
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
        let mut rec = self
            .store
            .get_sweep(install_id)?
            .unwrap_or_else(|| SweepRecord {
                install_id: install_id.into(),
                swept_at: self.clock.now().timestamp(),
                ..Default::default()
            });
        let pending = self
            .pending
            .lock()
            .map_err(|_| "lock poisoned")?
            .get(install_id)
            .cloned();
        if pending.is_none() && rec.done && rec.owed.is_empty() && rec.late.is_empty() {
            return Ok(rec);
        }
        rec.merge(pending);
        self.gate_check(install_id)?;
        let held = self.lock_slugs(ctx, &rec)?;
        rec.done = false;
        let result = self.cleanup(ctx, &held, &mut rec);
        rec.done = result.is_ok() && rec.late.is_empty() && rec.owed.is_empty();
        if let Err(e) = self.store.record_sweep(rec.clone()) {
            self.pending
                .lock()
                .map_err(|_| "lock poisoned")?
                .insert(install_id.into(), rec);
            return Err(e);
        }
        self.pending
            .lock()
            .map_err(|_| "lock poisoned")?
            .remove(install_id);
        result?;
        self.store
            .get_sweep(install_id)?
            .ok_or_else(|| "sweep record disappeared".into())
    }

    fn gate_check(&self, id: &str) -> Result<(), String> {
        if !id.is_empty() && (self.gate)(id) != SweepGate::Closed {
            return Err(ERR_SWEEP_INSTALL_GONE.into());
        }
        Ok(())
    }

    // Both entry points relist under the same service locks and reconcile a final scan.
    fn cleanup(&self, ctx: &Ctx, held: &Held, rec: &mut SweepRecord) -> Result<(), String> {
        let scan = (self.list)(ctx)?;
        self.gate_check(&rec.install_id)?;
        let mut by_id = Vec::new();
        for copy in scan.copies.iter().filter(|c| c.managed) {
            if !held.slugs.contains(&copy.slug) {
                rec.late.push(copy.slug.clone());
                continue;
            }
            let dep = self.store.get_deployment(&copy.slug)?;
            self.gate_check(&rec.install_id)?;
            // Only a matching copy on the resolved engine records new row debt;
            // copies on another engine go by ID without authorizing row deletion.
            let on_resolved = self.resolved.is_none()
                || self.resolved_addr().as_deref() == Some(copy.engine.addr.as_str());
            if on_resolved
                && let Some(d) = dep.filter(|d| {
                    !d.container_id.is_empty()
                        && d.container_id == copy.container_id
                        && !d.generation.is_empty()
                })
            {
                rec.owed.push(SweepOwed {
                    slug: copy.slug.clone(),
                    engine: copy.engine.clone(),
                    generation: d.generation,
                });
            } else {
                by_id.push(copy);
            }
        }
        unique(&mut rec.owed);
        // If this fails even the ID-only removals must wait.
        if !rec.install_id.is_empty() && !rec.owed.is_empty() {
            self.store.owe_sweep(&rec.install_id, &rec.owed)?;
        }
        let mut attempted = Vec::new();
        let mut failed = BTreeSet::new();
        for o in &rec.owed {
            let dep = self.store.get_deployment(&o.slug)?;
            self.gate_check(&rec.install_id)?;
            if !held.slugs.contains(&o.slug) {
                continue;
            }
            if o.generation.is_empty()
                || dep
                    .as_ref()
                    .is_none_or(|d| d.generation != o.generation || d.container_id.is_empty())
            {
                // A legacy slug or superseded generation authorizes no row deletion.
                attempted.push(o.clone());
                continue;
            }
            if !self.pinned(&o.engine, &scan) {
                continue;
            }
            self.gate_check(&rec.install_id)?;
            if (self.remove_slug)(ctx, &o.slug, &o.engine, &o.generation).is_ok() {
                attempted.push(o.clone());
                rec.removed.push(o.slug.clone());
            }
        }
        let mut provisional_late = BTreeSet::new();
        for c in &by_id {
            self.gate_check(&rec.install_id)?;
            // A failed final scan must leave a retry even after an ID-only removal.
            if !rec.late.contains(&c.slug) {
                provisional_late.insert(c.slug.clone());
                rec.late.push(c.slug.clone());
            }
            if c.container_id.is_empty()
                || !scan.checked(&c.engine)
                || (self.remove_id)(ctx, c).is_err()
            {
                failed.insert(c.slug.clone());
            } else {
                rec.removed.push(c.slug.clone());
            }
        }
        let after = (self.list)(ctx)?;
        self.gate_check(&rec.install_id)?;
        for c in by_id {
            if !after.checked(&c.engine) {
                failed.insert(c.slug.clone());
            }
        }
        rec.skipped.extend(after.skipped.iter().cloned());
        for c in &after.copies {
            if c.managed {
                rec.late.push(c.slug.clone());
            } else {
                rec.others.push(c.slug.clone());
            }
        }
        for o in attempted {
            let checked = if o.engine.addr.is_empty() {
                after.skipped.is_empty() && !after.engines_checked.is_empty()
            } else {
                after.checked(&o.engine)
            };
            if checked
                && !after.copies.iter().any(|c| {
                    c.managed
                        && c.slug == o.slug
                        && (o.engine.addr.is_empty() || c.engine.same(&o.engine))
                })
            {
                rec.settled.push(o);
            }
        }
        // An entry whose engine reads clean gets a retry in the same run: on
        // the resolved engine if it moved to another checked engine, or on its
        // own engine if Desktop still resolves it. Any remaining managed copy
        // of the slug keeps the entry owed.
        let now = self.resolved_in(&after);
        for o in &rec.owed {
            if rec.settled.contains(o)
                || o.generation.is_empty()
                || !held.slugs.contains(&o.slug)
                || !after.checked(&o.engine)
                || after.copies.iter().any(|c| c.managed && c.slug == o.slug)
            {
                continue;
            }
            let target = match now.as_ref() {
                Some(n) if !n.same(&o.engine) => n,
                _ if self.pinned(&o.engine, &after) => &o.engine,
                _ => continue,
            };
            let dep = self.store.get_deployment(&o.slug)?;
            self.gate_check(&rec.install_id)?;
            if dep.is_some_and(|d| d.generation == o.generation && !d.container_id.is_empty())
                && (self.remove_slug)(ctx, &o.slug, target, &o.generation).is_ok()
            {
                if scan
                    .copies
                    .iter()
                    .any(|c| c.managed && c.slug == o.slug && c.engine.same(target))
                {
                    rec.removed.push(o.slug.clone());
                }
                rec.settled.push(o.clone());
            }
        }
        rec.owed.retain(|o| !rec.settled.contains(o));
        let full_scan = after.skipped.is_empty() && !after.engines_checked.is_empty();
        rec.late.retain(|s| {
            let clean = held.slugs.contains(s)
                && !failed.contains(s)
                && !after.copies.iter().any(|c| c.managed && c.slug == *s);
            if clean && full_scan {
                rec.cleared.push(s.clone());
                return false;
            }
            !(clean && provisional_late.contains(s))
        });
        unique(&mut rec.removed);
        Ok(())
    }

    /// Run the watch loop until `wait()` returns false (`securevm_sweep.go:178`).
    /// Each attempt gets its own [`SWEEP_TIMEOUT`] (`securevm_sweep.go:279`).
    pub fn watch(&self, ctx: &Ctx, mut wait: impl FnMut() -> bool) {
        loop {
            let id = (self.install)();
            if !id.is_empty() {
                let attempt = ctx.with_timeout(SWEEP_TIMEOUT);
                let _ = self.sweep_once(&attempt, &id);
                attempt.cancel();
            }
            if ctx.err().is_some() || !wait() {
                break;
            }
        }
    }

    /// R12: Remove Desktop-managed host copies immediately (before Linux first install).
    /// Matches container_id before calling `remove_slug`, keeps settings, leaves unmanaged copies.
    pub fn remove_host_copies_now(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        let mut rec = SweepRecord::default();
        let held = self.lock_slugs(ctx, &rec)?;
        self.cleanup(ctx, &held, &mut rec)?;
        if !rec.owed.is_empty() {
            return Err(ERR_SWEEP_ENGINE_MOVED.into());
        }
        if !rec.late.is_empty() {
            return Err(ERR_SWEEP_COPY_LATE.into());
        }
        Ok(rec.removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b10_socket_and_daemon_pins_follow_the_checked_engine() {
        let mut original = EngineRef {
            addr: "unix:///docker.sock".into(),
            socket: SocketId { dev: 1, ino: 7 },
            ..Default::default()
        };
        let mut current = original.clone();
        assert!(original.same(&current));
        current.socket.ino += 1;
        assert!(!original.same(&current));
        original.engine_id = "daemon".into();
        assert!(!original.same(&current));
        current.engine_id = original.engine_id.clone();
        assert!(original.same(&current));
        current.engine_id = "replaced".into();
        assert!(!original.same(&current));
        let scan = HostScan {
            engines_checked: vec![original.clone(), current],
            ..Default::default()
        };
        assert!(!scan.checked(&original));
    }
}
