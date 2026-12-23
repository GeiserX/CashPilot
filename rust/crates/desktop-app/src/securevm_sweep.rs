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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// securevm_sweep.go:67 `sweepRetry`.
pub const SWEEP_RETRY: Duration = Duration::from_secs(60);
/// securevm_sweep.go:70 `sweepTimeout`.
pub const SWEEP_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs in a row that read no engine at all before the watch stops trying.
/// Access to a socket changes with a new login, which starts the app again.
const BLIND_RUNS: u32 = 10;

/// securevm_sweep.go:73-81 sentinel errors.
pub const ERR_SWEEP_INSTALL_GONE: &str =
    "the Secure VM install is no longer the one the sweep started for";
pub const ERR_SWEEP_ENGINE_MOVED: &str = "the Docker engine changed since the list";
pub const ERR_SWEEP_NOTHING_READ: &str = "no Docker engine could be read";
pub const ERR_SWEEP_RUNNING: &str = "another removal of host copies is still running";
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
    /// Sockets an earlier run skipped, and this one read or found gone.
    #[serde(skip)]
    pub unskipped: Vec<String>,
}

fn unique<T: Ord>(v: &mut Vec<T>) {
    v.sort();
    v.dedup();
}

impl SweepRecord {
    /// Whether anything is left to do or to write.
    fn is_open(&self) -> bool {
        !(self.owed.is_empty()
            && self.late.is_empty()
            && self.removed.is_empty()
            && self.settled.is_empty()
            && self.cleared.is_empty())
    }

    /// Set aside the work of services this run does not hold. The store keeps
    /// it for the next run. Says whether there was any.
    fn defer(&mut self, held: &Held) -> bool {
        let all = self.owed.len() + self.late.len();
        self.owed.retain(|o| held.slugs.contains(&o.slug));
        self.late.retain(|s| held.slugs.contains(s));
        all != self.owed.len() + self.late.len()
    }

    /// Owe a look at the engine `copy` stays on. `late` has the service only,
    /// and a list that skips that engine shows no copy of it. An engine that
    /// neither list could tell for sure can never be read clean.
    fn leave_copy(&mut self, copy: &HostCopy, lists: [&Listed; 2]) {
        let known = lists.iter().any(|l| l.scan.checked(&copy.engine));
        let owed = self.owed.iter().any(|o| {
            o.slug == copy.slug && o.generation == LEFT_COPY && o.engine.same(&copy.engine)
        });
        if known && !owed {
            self.owed.push(SweepOwed {
                slug: copy.slug.clone(),
                engine: copy.engine.clone(),
                generation: LEFT_COPY.into(),
            });
        }
    }

    // Only explicit settlements may erase what another writer recorded.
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
        self.skipped.retain(|s| !self.unskipped.contains(s));
        self.settled.clear();
        self.cleared.clear();
        self.unskipped.clear();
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

/// The generation of an entry that stands for a copy left behind, not for a
/// row. No row has it, so the entry removes none. It keeps the sweep open
/// until the engine the copy was on reads clean.
const LEFT_COPY: &str = "late";

/// Key of what a removal before any install left to do.
const NO_INSTALL: &str = "";

/// The turn of the one run a sweeper makes at a time. Dropping it ends the
/// turn, also after an error or a panic.
struct Turn<'a>(&'a AtomicBool);
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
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
    running: AtomicBool,
    /// What is left to do and not in the store, by install. Only a run that
    /// has the turn reads or writes it.
    pending: Mutex<BTreeMap<String, SweepRecord>>,
    /// The work this object last saw in each record of the store. What is
    /// gone from the record since then was settled by another sweeper.
    seen_work: Mutex<BTreeMap<String, SweepRecord>>,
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

/// What one cleanup found out besides the record it fills.
#[derive(Default)]
struct Outcome {
    /// Neither list read an engine, and the last one skipped a socket: no
    /// copy is known, and none can be ruled out.
    blind: bool,
    /// The failures of the copies and rows that stay pending.
    errors: Vec<String>,
}

/// One list of the host copies, with the engine Desktop resolved for it.
/// Every decision on a copy uses the engine of the list that read it.
struct Listed {
    scan: HostScan,
    /// Address of Desktop's engine. `None`: no resolver, every engine is.
    desktop: Option<String>,
}

impl Listed {
    fn blind(&self) -> bool {
        self.scan.engines_checked.is_empty() && !self.scan.skipped.is_empty()
    }

    fn on_desktop(&self, engine: &EngineRef) -> bool {
        self.desktop.as_ref().is_none_or(|a| *a == engine.addr)
    }

    /// The engine that answers for a row whose copy was on `own`: Desktop's,
    /// as this list checked it.
    fn target<'a>(&'a self, own: &'a EngineRef) -> Option<&'a EngineRef> {
        let Some(addr) = &self.desktop else {
            return Some(own);
        };
        let read = &self.scan.engines_checked;
        read.iter()
            .find(|r| r.addr == *addr && self.scan.checked(r))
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
            running: AtomicBool::new(false),
            pending: Mutex::new(BTreeMap::new()),
            seen_work: Mutex::new(BTreeMap::new()),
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

    /// The host copies and the engine Desktop resolves for them. Without that
    /// engine no copy can be judged, so a failed read fails the list.
    fn read(&self, ctx: &Ctx) -> Result<Listed, String> {
        let desktop = match &self.resolved {
            Some(resolved) => Some(self.canon_addr(&resolved()?)),
            None => None,
        };
        let scan = (self.list)(ctx)?;
        Ok(Listed { scan, desktop })
    }

    fn pinned(&self, expected: &EngineRef, scan: &HostScan) -> bool {
        scan.checked(expected)
            && self
                .resolved
                .as_ref()
                .is_none_or(|r| r().is_ok_and(|addr| self.canon_addr(&addr) == expected.addr))
    }

    /// The debt of the row that names `copy`. A copy on another engine than
    /// Desktop's has none: it goes by ID and authorizes no row deletion.
    fn debt(&self, copy: &HostCopy, list: &Listed) -> Result<Option<SweepOwed>, String> {
        let row = self.store.get_deployment(&copy.slug)?;
        Ok(row
            .filter(|d| {
                list.on_desktop(&copy.engine)
                    && !d.container_id.is_empty()
                    && d.container_id == copy.container_id
                    && !d.generation.is_empty()
            })
            .map(|d| SweepOwed {
                slug: copy.slug.clone(),
                engine: copy.engine.clone(),
                generation: d.generation,
            }))
    }

    /// Whether the store still holds the row `o` names. A slug-only entry
    /// names none, so it authorizes no row deletion.
    fn row_stands(&self, o: &SweepOwed) -> Result<bool, String> {
        let row = self.store.get_deployment(&o.slug)?;
        Ok(!o.generation.is_empty()
            && row.is_some_and(|d| d.generation == o.generation && !d.container_id.is_empty()))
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
        let _turn = self.turn()?;
        self.sweep_inner(ctx, install_id)
    }

    /// One run at a time, whatever starts it: two runs would each finish on
    /// what they read before the other one failed. The second is refused and
    /// never waits, so nothing can block on it.
    fn turn(&self) -> Result<Turn<'_>, String> {
        if self.running.swap(true, Ordering::Acquire) {
            return Err(ERR_SWEEP_RUNNING.into());
        }
        Ok(Turn(&self.running))
    }

    /// What earlier runs left for this one: all of its own and of a removal
    /// before the install, and the open work of every other install.
    fn left_for(&self, install_id: &str) -> Result<Option<SweepRecord>, String> {
        let pending = self.pending.lock().map_err(|_| "lock poisoned")?;
        let mut all: Option<SweepRecord> = None;
        for (id, left) in pending.iter() {
            let mut left = left.clone();
            if id != NO_INSTALL && id != install_id {
                // Another record names what was removed there.
                left.removed.clear();
                if left.owed.is_empty() && left.late.is_empty() {
                    continue;
                }
            }
            all.get_or_insert_default().merge(Some(left));
        }
        Ok(all)
    }

    /// Write to the record of `install_id` what was settled and could not be
    /// written before. Without that its next run waits for engines that may be
    /// gone. What still cannot be written stays for the next try.
    fn write_settled(&self, install_id: &str) -> Result<(), String> {
        let left = {
            let pending = self.pending.lock().map_err(|_| "lock poisoned")?;
            pending.get(install_id).cloned().unwrap_or_default()
        };
        if left.settled.is_empty() && left.cleared.is_empty() {
            return Ok(());
        }
        self.store.record_sweep(SweepRecord {
            install_id: install_id.into(),
            settled: left.settled,
            cleared: left.cleared,
            ..SweepRecord::default()
        })?;
        let mut pending = self.pending.lock().map_err(|_| "lock poisoned")?;
        if let Some(left) = pending.get_mut(install_id) {
            left.settled.clear();
            left.cleared.clear();
        }
        pending.retain(|_, l| l.is_open());
        Ok(())
    }

    /// Take out of `pending` what `rec` settled, and nothing else. `kept`:
    /// the rest of `rec` is in the store, or there is none.
    fn leave(&self, rec: &SweepRecord, kept: bool) -> Result<(), String> {
        let mut pending = self.pending.lock().map_err(|_| "lock poisoned")?;
        for left in pending.values_mut() {
            left.owed.retain(|o| !rec.settled.contains(o));
            left.late.retain(|s| !rec.cleared.contains(s));
        }
        // `rec` names these copies now. The debts stay here until they are
        // settled: a removal before the install does not read its record.
        if let Some(left) = pending.get_mut(NO_INSTALL) {
            left.removed.clear();
        }
        pending.remove(&rec.install_id);
        if !kept {
            let mut left = rec.clone();
            left.merge(None);
            // The next run lists these again.
            left.others.clear();
            left.skipped.clear();
            if rec.install_id != NO_INSTALL {
                // The store still owes these.
                left.settled = rec.settled.clone();
                left.cleared = rec.cleared.clone();
            }
            pending.insert(rec.install_id.clone(), left);
        }
        pending.retain(|_, l| l.is_open());
        Ok(())
    }

    /// Remember work that is in the record of `install_id`.
    fn saw(&self, install_id: &str, owed: &[SweepOwed], late: &[String]) -> Result<(), String> {
        if owed.is_empty() && late.is_empty() {
            return Ok(());
        }
        let mut seen = self.seen_work.lock().map_err(|_| "lock poisoned")?;
        seen.entry(install_id.into())
            .or_default()
            .merge(Some(SweepRecord {
                owed: owed.to_vec(),
                late: late.to_vec(),
                ..SweepRecord::default()
            }));
        Ok(())
    }

    /// Read the record of `install_id` again under the service locks. Another
    /// sweeper may have settled work while this one waited for them, so that
    /// work leaves `pending` too, whichever record it was in.
    fn reread(&self, install_id: &str) -> Result<Option<SweepRecord>, String> {
        let mut seen = self.seen_work.lock().map_err(|_| "lock poisoned")?;
        let mut pending = self.pending.lock().map_err(|_| "lock poisoned")?;
        if install_id != NO_INSTALL {
            seen.entry(install_id.into()).or_default();
        }
        let mut rec = None;
        for (id, was) in seen.iter_mut() {
            let Some(now) = self.store.get_sweep(id)? else {
                continue;
            };
            for left in pending.values_mut() {
                left.owed
                    .retain(|o| now.owed.contains(o) || !was.owed.contains(o));
                left.late
                    .retain(|s| now.late.contains(s) || !was.late.contains(s));
            }
            (was.owed, was.late) = (now.owed.clone(), now.late.clone());
            if id == install_id {
                rec = Some(now);
            }
        }
        pending.retain(|_, l| l.is_open());
        // Without work there is nothing another sweeper could settle.
        seen.retain(|_, was| !was.owed.is_empty() || !was.late.is_empty());
        Ok(rec)
    }

    fn sweep_inner(&self, ctx: &Ctx, install_id: &str) -> Result<SweepRecord, String> {
        self.write_settled(install_id)?;
        let new = || SweepRecord {
            install_id: install_id.into(),
            swept_at: self.clock.now().timestamp(),
            ..Default::default()
        };
        // This read only says which services to lock.
        let mut rec = self.store.get_sweep(install_id)?.unwrap_or_else(new);
        let left = self.left_for(install_id)?;
        if left.is_none() && rec.done && rec.owed.is_empty() && rec.late.is_empty() {
            return Ok(rec);
        }
        rec.merge(left);
        self.gate_check(install_id)?;
        let held = self.lock_slugs(ctx, &rec)?;
        let mut rec = self.reread(install_id)?.unwrap_or_else(new);
        rec.merge(self.left_for(install_id)?);
        let deferred = rec.defer(&held);
        rec.done = false;
        let result = self.cleanup(ctx, &held, &mut rec);
        rec.done = result.as_ref().is_ok_and(|o| !o.blind)
            && !deferred
            && rec.late.is_empty()
            && rec.owed.is_empty();
        let recorded = self
            .store
            .record_sweep(rec.clone())
            .and_then(|()| self.saw(install_id, &rec.owed, &rec.late));
        self.leave(&rec, recorded.is_ok())?;
        recorded?;
        result?;
        let mut rec = self
            .store
            .get_sweep(install_id)?
            .ok_or("sweep record disappeared")?;
        // The store never takes `done` back, the answer of this run does.
        rec.done &= rec.owed.is_empty() && rec.late.is_empty();
        Ok(rec)
    }

    fn gate_check(&self, id: &str) -> Result<(), String> {
        if !id.is_empty() && (self.gate)(id) != SweepGate::Closed {
            return Err(ERR_SWEEP_INSTALL_GONE.into());
        }
        Ok(())
    }

    /// Both entry points run this under the service locks: rows through the
    /// services, a second list, what is left by ID, then the rows still owed.
    /// A copy goes by ID only after the second list, so its debt is known
    /// before it is gone.
    fn cleanup(&self, ctx: &Ctx, held: &Held, rec: &mut SweepRecord) -> Result<Outcome, String> {
        let first = self.read(ctx)?;
        self.gate_check(&rec.install_id)?;
        let mut by_id = Vec::new();
        let mut left = Vec::new();
        for copy in first.scan.copies.iter().filter(|c| c.managed) {
            if !held.slugs.contains(&copy.slug) {
                rec.late.push(copy.slug.clone());
                // At once: this run may stop before its last list.
                rec.leave_copy(copy, [&first, &first]);
                left.push(copy);
            } else if let Some(o) = self.debt(copy, &first)? {
                rec.owed.push(o);
            } else {
                by_id.push(copy);
            }
        }
        unique(&mut rec.owed);
        // The debts are durable before anything is removed.
        self.owe(rec, &rec.owed)?;
        let mut sent = BTreeSet::new();
        for o in &rec.owed {
            self.gate_check(&rec.install_id)?;
            if !self.row_stands(o)? || !self.pinned(&o.engine, &first.scan) {
                continue;
            }
            self.gate_check(&rec.install_id)?;
            if (self.remove_slug)(ctx, &o.slug, &o.engine, &o.generation).is_ok() {
                rec.removed.push(o.slug.clone());
                sent.insert(o.clone());
                if !self.row_stands(o)? {
                    rec.settled.push(o.clone());
                }
            }
        }

        let last = self.read(ctx)?;
        self.gate_check(&rec.install_id)?;
        let earlier = std::mem::replace(&mut rec.skipped, last.scan.skipped.clone());
        if first.scan.engines_checked.is_empty() && last.blind() {
            // Nothing was looked at, so what was pending stays as it is.
            rec.skipped.extend(earlier);
            unique(&mut rec.skipped);
            return Ok(Outcome {
                blind: true,
                errors: vec![format!(
                    "{ERR_SWEEP_NOTHING_READ}: {}",
                    last.scan.skipped.join(", ")
                )],
            });
        }
        rec.unskipped = earlier;
        rec.unskipped.retain(|s| !rec.skipped.contains(s));
        // Not held, so this run does not remove them, but it knows where they were.
        for c in left {
            rec.leave_copy(c, [&first, &last]);
        }
        // A copy only the first list read gets its removal too.
        by_id.retain(|c| {
            !last.scan.copies.iter().any(|l| {
                l.slug == c.slug && l.container_id == c.container_id && l.engine.same(&c.engine)
            })
        });
        let mut errors = Vec::new();
        let mut kept = Vec::new();
        for c in last.scan.copies.iter().chain(by_id) {
            if !c.managed {
                rec.others.push(c.slug.clone());
                continue;
            }
            self.gate_check(&rec.install_id)?;
            let gone = if !held.slugs.contains(&c.slug) {
                Err(ERR_SWEEP_COPY_LATE.to_owned())
            } else {
                if let Some(o) = self.debt(c, &last)?
                    && !rec.owed.iter().any(|e| {
                        e.slug == o.slug && e.generation == o.generation && e.engine.same(&o.engine)
                    })
                {
                    self.owe(rec, std::slice::from_ref(&o))?;
                    rec.owed.push(o);
                }
                if c.container_id.is_empty() || !last.scan.checked(&c.engine) {
                    Err(ERR_SWEEP_ENGINE_MOVED.to_owned())
                } else {
                    // The install can end during the lookup or the write above.
                    self.gate_check(&rec.install_id)?;
                    (self.remove_id)(ctx, c)
                }
            };
            match gone {
                Ok(()) => rec.removed.push(c.slug.clone()),
                Err(e) => {
                    errors.push(format!("{}: {e}", c.slug));
                    rec.late.push(c.slug.clone());
                    rec.leave_copy(c, [&first, &last]);
                    kept.push(c);
                }
            }
        }

        // A debt ends only once its own engine reads clean. Its row then goes
        // through the engine Desktop resolves now, unless a copy stayed there.
        for o in &rec.owed {
            let kept_on = |e: &EngineRef| kept.iter().any(|c| c.slug == o.slug && c.engine.same(e));
            let target = last.target(&o.engine);
            let clean = if o.engine.addr.is_empty() {
                // A slug-only entry names no engine: Desktop's answers for it,
                // and so does each one this run saw a copy on.
                target.is_some()
                    && !last.scan.engines_checked.is_empty()
                    && !kept.iter().any(|c| c.slug == o.slug)
                    && !first
                        .scan
                        .copies
                        .iter()
                        .any(|c| c.managed && c.slug == o.slug && !last.scan.checked(&c.engine))
            } else {
                last.scan.checked(&o.engine) && !kept_on(&o.engine)
            };
            if !clean || rec.settled.contains(o) {
                continue;
            }
            if !sent.contains(o) && self.row_stands(o)? {
                let Some(target) = target.filter(|t| !kept_on(t) && self.pinned(t, &last.scan))
                else {
                    continue;
                };
                self.gate_check(&rec.install_id)?;
                if let Err(e) = (self.remove_slug)(ctx, &o.slug, target, &o.generation) {
                    errors.push(format!("{}: {e}", o.slug));
                    continue;
                }
            }
            let listed = &first.scan.copies;
            if o.generation != LEFT_COPY
                && listed
                    .iter()
                    .any(|c| c.managed && c.slug == o.slug && c.engine.same(&o.engine))
            {
                rec.removed.push(o.slug.clone());
            }
            rec.settled.push(o.clone());
        }
        rec.owed.retain(|o| !rec.settled.contains(o));
        // A service is late only while the run could not hold it or left a
        // copy of it. A skipped socket is reported, it keeps nothing late: the
        // entry of a copy left on that engine does.
        let (late, cleared) = std::mem::take(&mut rec.late)
            .into_iter()
            .partition(|s| !held.slugs.contains(s) || kept.iter().any(|c| c.slug == *s));
        rec.late = late;
        rec.cleared = cleared;
        unique(&mut rec.late);
        unique(&mut rec.removed);
        Ok(Outcome {
            blind: false,
            errors,
        })
    }

    /// Record debts before the removal they are for. Without an install they
    /// go to `pending`, so they outlive a run that stops half way.
    fn owe(&self, rec: &SweepRecord, owed: &[SweepOwed]) -> Result<(), String> {
        if owed.is_empty() {
            return Ok(());
        }
        if rec.install_id.is_empty() {
            let mut pending = self.pending.lock().map_err(|_| "lock poisoned")?;
            pending
                .entry(NO_INSTALL.into())
                .or_default()
                .merge(Some(SweepRecord {
                    owed: owed.to_vec(),
                    ..SweepRecord::default()
                }));
            return Ok(());
        }
        self.store.owe_sweep(&rec.install_id, owed)?;
        self.saw(&rec.install_id, owed, &[])
    }

    /// Run the watch loop until `wait()` returns false (`securevm_sweep.go:178`).
    /// Each attempt gets its own [`SWEEP_TIMEOUT`] (`securevm_sweep.go:279`).
    ///
    /// After [`BLIND_RUNS`] attempts in a row that could read no engine it
    /// makes no more for that install. The record stays open and names the
    /// sockets; the next start of the app, or another install, tries again.
    /// Known work, a row owed or a service late, is tried every time.
    pub fn watch(&self, ctx: &Ctx, mut wait: impl FnMut() -> bool) {
        let (mut tried, mut blind) = (String::new(), 0);
        loop {
            let id = (self.install)();
            if !id.is_empty() && id != tried {
                (tried, blind) = (id.clone(), 0);
            }
            if !id.is_empty() && blind < BLIND_RUNS {
                let attempt = ctx.with_timeout(SWEEP_TIMEOUT);
                let run = self.sweep_once(&attempt, &id);
                attempt.cancel();
                blind = match run {
                    // A run that ended open with no work left is one that read nothing.
                    Ok(r) if !r.done && r.owed.is_empty() && r.late.is_empty() => blind + 1,
                    // Refused, so nothing was tried.
                    Err(e) if e == ERR_SWEEP_RUNNING => blind,
                    _ => 0,
                };
            }
            if ctx.err().is_some() || !wait() {
                break;
            }
        }
    }

    /// R12: Remove Desktop-managed host copies immediately (before Linux first install).
    /// Matches container_id before calling `remove_slug`, keeps settings, leaves unmanaged copies.
    pub fn remove_host_copies_now(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        // This call has no record: what a failed one left is kept in memory, so
        // the next one still clears the row of a copy that is already gone.
        let _turn = self.turn()?;
        let mut rec = self.left_for(NO_INSTALL)?.unwrap_or_default();
        // The sweep of the install there is now may still owe a row.
        let id = (self.install)();
        let work = |stored: Option<SweepRecord>| {
            let stored = stored.unwrap_or_default();
            SweepRecord {
                owed: stored.owed,
                late: stored.late,
                ..SweepRecord::default()
            }
        };
        if !id.is_empty() {
            self.write_settled(&id)?;
            // This read only says which services to lock.
            rec.merge(Some(work(self.store.get_sweep(&id)?)));
        }
        let held = self.lock_slugs(ctx, &rec)?;
        let mut sweep = work(self.reread(&id)?);
        let mut rec = self.left_for(NO_INSTALL)?.unwrap_or_default();
        rec.merge(Some(sweep.clone()));
        let deferred = rec.defer(&held);
        let result = self.cleanup(ctx, &held, &mut rec);
        let run = rec.clone();
        rec.merge(None);
        // What this call settled of that record goes back to it, still under the
        // service locks.
        sweep.owed.retain(|o| run.settled.contains(o));
        sweep.late.retain(|s| run.cleared.contains(s));
        if !sweep.owed.is_empty() || !sweep.late.is_empty() {
            let mut pending = self.pending.lock().map_err(|_| "lock poisoned")?;
            let left = pending.entry(id.clone()).or_default();
            left.settled.append(&mut sweep.owed);
            left.cleared.append(&mut sweep.late);
        }
        let written = self.write_settled(&id);
        let done = result.as_ref().is_ok_and(|o| !o.blind)
            && written.is_ok()
            && !deferred
            && rec.owed.is_empty()
            && rec.late.is_empty();
        self.leave(&run, done)?;
        let errors = result?.errors;
        written?;
        if done {
            Ok(rec.removed)
        } else if !errors.is_empty() {
            Err(errors.join("; "))
        } else if !rec.owed.is_empty() {
            Err(ERR_SWEEP_ENGINE_MOVED.into())
        } else {
            Err(ERR_SWEEP_COPY_LATE.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that lives through many installs keeps nothing of the ones
    /// that have no work.
    #[test]
    fn b10_only_records_with_work_are_remembered() {
        let store = Arc::new(InMemorySweepStore::default());
        let sweeper = HostCopySweeper::new(
            Box::new(|_| {
                Ok(HostScan {
                    engines_checked: vec![EngineRef::default()],
                    ..HostScan::default()
                })
            }),
            Box::new(|_, _, _, _| panic!("nothing to remove")),
            Box::new(|_, _| panic!("nothing to remove")),
            store.clone(),
            Box::new(|_| SweepGate::Closed),
            Box::new(String::new),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
        let owed = SweepOwed {
            slug: "earnfm".into(),
            generation: "g".into(),
            engine: EngineRef {
                addr: "unix:///away".into(),
                engine_id: "away".into(),
                ..EngineRef::default()
            },
        };
        store.owe_sweep("owing", &[owed]).unwrap();
        let ctx = Ctx::background();
        for id in ["one", "owing", "two"] {
            sweeper.sweep_once(&ctx, id).unwrap();
        }
        let seen = || {
            let seen = sweeper.seen_work.lock().unwrap();
            seen.keys().cloned().collect::<Vec<_>>()
        };
        assert_eq!(seen(), ["owing"]);
        sweeper.reread("three").unwrap();
        assert_eq!(seen(), ["owing"]);
    }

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
