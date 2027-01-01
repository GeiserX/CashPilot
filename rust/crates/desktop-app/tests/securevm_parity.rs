//! Go `9aeb83bc` parity tests for Secure VM app bindings (DESKTOP.md rows R01–R12)
//! and Blocker 10 host-copy sweep safety (row R21).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, ProgressFn, SecureVmBindings, SecureVmEngine,
    SecureVmStatus, guest_layers, lock_reason,
};
use cashpilot_desktop_app::securevm_sweep::{
    DeploymentSnapshot, ERR_SWEEP_INSTALL_GONE, ERR_SWEEP_RUNNING, EngineRef, GateState, HostCopy,
    HostCopySweeper, HostScan, InMemorySweepStore, PHASE_INSTALLING, PHASE_READY, PHASE_REMOVING,
    SWEEP_TIMEOUT, SqliteSweepStore, SweepGate, SweepOwed, SweepRecord, SweepStore,
    read_sweep_gate, sweep_install,
};
use cashpilot_securevm_core::types::{FENCE_HELD, NET_CONNECTED, Proof, RemoveResult, UndoPlan};
use cashpilot_securevm_core::{Ctx, FakeClock, GoTime, InstanceId};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

struct FakeEngine {
    id: InstanceId,
    platform: String,
    place_err: Mutex<Option<PlaceError>>,
    undo_res: Mutex<(RemoveResult, Result<(), String>)>,
    media_calls: Mutex<Vec<(String, String, String)>>,
    started: AtomicUsize,
    stopped: AtomicUsize,
    opened: Mutex<Vec<String>>,
    installs: AtomicUsize,
    install_err: Mutex<Option<String>>,
    copies_err: Mutex<Option<String>>,
    /// Runs while the host copies are removed.
    during_copies: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FakeEngine {
    fn new(id: InstanceId, platform: &str) -> Self {
        Self {
            id,
            platform: platform.into(),
            place_err: Mutex::new(None),
            undo_res: Mutex::new((RemoveResult::default(), Ok(()))),
            media_calls: Mutex::new(Vec::new()),
            started: AtomicUsize::new(0),
            stopped: AtomicUsize::new(0),
            opened: Mutex::new(Vec::new()),
            installs: AtomicUsize::new(0),
            install_err: Mutex::new(None),
            copies_err: Mutex::new(None),
            during_copies: Mutex::new(None),
        }
    }
}

impl SecureVmEngine for FakeEngine {
    fn instance_id(&self) -> InstanceId {
        self.id.clone()
    }
    fn status(&self, _ctx: &Ctx) -> SecureVmStatus {
        SecureVmStatus {
            platform: self.platform.clone(),
            available: true,
            installed: true,
            network: NET_CONNECTED.into(),
            fence: FENCE_HELD.into(),
            ..SecureVmStatus::default()
        }
    }
    fn set_media(&self, _: &Ctx, iso: &str, edition: &str, key: &str) -> Result<(), String> {
        self.media_calls
            .lock()
            .unwrap()
            .push((iso.into(), edition.into(), key.into()));
        Ok(())
    }
    fn install(&self, _: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        progress("creating", 0.5);
        if let Some(e) = self.install_err.lock().unwrap().clone() {
            return Err(e);
        }
        progress("done", 1.0);
        Ok(())
    }
    fn verify(&self, _: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        progress("proving", 0.5);
        Ok(Proof {
            green: true,
            ..Proof::default()
        })
    }
    fn undo(&self, _: &Ctx, _: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) {
        self.undo_res.lock().unwrap().clone()
    }
    fn undo_plan(&self, _: &Ctx) -> Result<UndoPlan, String> {
        Ok(UndoPlan {
            earners_unread: false,
            earners: vec!["earnfm".into()],
            kept: vec!["config: keep".into()],
        })
    }
    fn place(
        &self,
        _: &Ctx,
        _: &str,
        _: Placement,
        progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError> {
        progress("placing", 0.5);
        if let Some(err) = self.place_err.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(())
    }
    fn open_screen(&self, _: &Ctx, slug: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(slug.into());
        Ok(())
    }
    fn start(&self, _: &Ctx) -> Result<(), String> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self, _: &Ctx) -> Result<(), String> {
        self.stopped.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn remove_host_copies(&self, _: &Ctx) -> Result<Vec<String>, String> {
        if let Some(during) = self.during_copies.lock().unwrap().take() {
            during();
        }
        match self.copies_err.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(vec!["earnfm".into()]),
        }
    }
}

struct FakeHostControl {
    deployed: Mutex<BTreeSet<String>>,
    stops: Mutex<Vec<String>>,
    starts: Mutex<Vec<String>>,
}

impl FakeHostControl {
    fn with_deployed(slugs: &[&str]) -> Self {
        Self {
            deployed: Mutex::new(slugs.iter().map(|s| (*s).to_owned()).collect()),
            stops: Mutex::new(Vec::new()),
            starts: Mutex::new(Vec::new()),
        }
    }
}

impl HostServiceControl for FakeHostControl {
    fn deployed_here(&self, slug: &str) -> bool {
        self.deployed.lock().unwrap().contains(slug)
    }
    fn stop_service(&self, slug: &str) -> Result<(), String> {
        self.stops.lock().unwrap().push(slug.into());
        Ok(())
    }
    fn start_service(&self, slug: &str) -> Result<(), String> {
        self.starts.lock().unwrap().push(slug.into());
        Ok(())
    }
}

#[test]
fn r01_to_r12_bindings_match_go_semantics() {
    let ctx = Ctx::background();
    let progress_events = Arc::new(Mutex::new(Vec::<(String, f64)>::new()));
    let pe_c = progress_events.clone();
    let engine = Arc::new(FakeEngine::new(InstanceId::DEFAULT, "darwin"));
    let host_ctrl = Arc::new(FakeHostControl::with_deployed(&["earnfm"]));

    let bindings = SecureVmBindings::new("darwin", "en")
        .with_default_engine(engine.clone())
        .with_host_control(host_ctrl.clone())
        .with_iso_picker(Box::new(|opts| {
            assert_eq!(opts.filter_pattern, "*.iso");
            assert_eq!(opts.filter_name, "Windows ISO (*.iso)");
            Ok(r"C:\ISO\Win11.iso".into())
        }))
        .with_progress_sink(Box::new(move |step, frac| {
            pe_c.lock().unwrap().push((step.into(), frac));
        }));

    let st = bindings.secure_vm_status(&ctx);
    assert_eq!(st.network, NET_CONNECTED);
    assert_eq!(st.fence, FENCE_HELD);
    let raw = serde_json::to_string(&st).unwrap();
    assert!(raw.contains(r#""noScreen":false"#));
    assert!(raw.contains(r#""fraction":-1.0"#));

    assert_eq!(bindings.secure_vm_pick_iso().unwrap(), r"C:\ISO\Win11.iso");
    let k = ["AAAAA", "BBBBB", "CCCCC", "DDDDD", "EEEEE"].join("-");
    bindings
        .secure_vm_set_media(&ctx, r"C:\ISO\Win11.iso", "pro", &k)
        .unwrap();
    assert_eq!(engine.media_calls.lock().unwrap().len(), 1);

    bindings.secure_vm_install(&ctx).unwrap();
    assert_eq!(progress_events.lock().unwrap().len(), 2);
    assert!(bindings.secure_vm_verify(&ctx).unwrap().green);

    *engine.undo_res.lock().unwrap() = (
        RemoveResult {
            removed: None,
            kept: None,
            left: Some(vec!["leftover".into()]),
        },
        Err("partial failure".into()),
    );
    let undo_out = bindings.secure_vm_undo(&ctx).unwrap();
    assert_eq!(undo_out.left, Some(vec!["leftover".into()]));

    *engine.undo_res.lock().unwrap() = (RemoveResult::default(), Err("refused".into()));
    assert_eq!(bindings.secure_vm_undo(&ctx).unwrap_err(), "refused");

    assert_eq!(
        bindings
            .secure_vm_place(&ctx, "earnfm", "cloud")
            .unwrap_err(),
        r#"where must be "vm" or "host""#
    );

    bindings.secure_vm_place(&ctx, "earnfm", "vm").unwrap();
    assert_eq!(*host_ctrl.stops.lock().unwrap(), vec!["earnfm"]);
    assert!(host_ctrl.starts.lock().unwrap().is_empty());

    bindings.secure_vm_place(&ctx, "earnfm", "host").unwrap();
    assert_eq!(*host_ctrl.starts.lock().unwrap(), vec!["earnfm"]);

    *engine.place_err.lock().unwrap() = Some(PlaceError::Other("failed early".into()));
    assert!(bindings.secure_vm_place(&ctx, "earnfm", "vm").is_err());
    assert_eq!(host_ctrl.starts.lock().unwrap().len(), 2);

    *engine.place_err.lock().unwrap() = Some(PlaceError::MayStillRun("timed out".into()));
    assert!(bindings.secure_vm_place(&ctx, "earnfm", "vm").is_err());
    assert_eq!(host_ctrl.starts.lock().unwrap().len(), 2);
    *engine.place_err.lock().unwrap() = None;

    assert_eq!(
        bindings.secure_vm_undo_plan(&ctx).unwrap().earners,
        vec!["earnfm"]
    );
    bindings.secure_vm_open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*engine.opened.lock().unwrap(), vec!["earnfm"]);

    bindings.secure_vm_start(&ctx).unwrap();
    bindings.secure_vm_stop(&ctx).unwrap();
    assert_eq!(engine.started.load(Ordering::SeqCst), 1);
    assert_eq!(engine.stopped.load(Ordering::SeqCst), 1);
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap(),
        vec!["earnfm"]
    );

    assert_eq!(guest_layers(), vec!["secure-vm", "vm-fence"]);
    assert!(!lock_reason("en", "terms", true).0);
    assert!(!lock_reason("en", "unsigned", true).0);
    assert!(!lock_reason("en", "", false).0);
    assert_eq!(lock_reason("en", "", true), (true, String::new()));
}

#[test]
fn r07_linux_place_never_stops_or_starts_host_copy() {
    let ctx = Ctx::background();
    let engine = Arc::new(FakeEngine::new(InstanceId::DEFAULT, "linux"));
    let host_ctrl = Arc::new(FakeHostControl::with_deployed(&["earnfm"]));
    let bindings = SecureVmBindings::new("linux", "en")
        .with_default_engine(engine)
        .with_host_control(host_ctrl.clone());

    bindings.secure_vm_place(&ctx, "earnfm", "vm").unwrap();
    bindings.secure_vm_place(&ctx, "earnfm", "host").unwrap();
    assert!(host_ctrl.stops.lock().unwrap().is_empty());
    assert!(host_ctrl.starts.lock().unwrap().is_empty());
}

#[test]
fn r21_host_copy_sweeper_gate_and_owed_parity() {
    let closed_ready = GateState {
        closed: true,
        owned: true,
        install_id: "inst-1".into(),
        phase: PHASE_READY.into(),
    };
    assert_eq!(read_sweep_gate(&closed_ready, "inst-1"), SweepGate::Closed);
    assert_eq!(read_sweep_gate(&closed_ready, "inst-2"), SweepGate::Over);
    assert_eq!(sweep_install(&closed_ready), "inst-1");

    let removing = GateState {
        phase: PHASE_REMOVING.into(),
        ..closed_ready.clone()
    };
    assert_eq!(read_sweep_gate(&removing, "inst-1"), SweepGate::Over);
    assert_eq!(sweep_install(&removing), "");

    let unowned = GateState {
        owned: false,
        ..closed_ready.clone()
    };
    assert_eq!(read_sweep_gate(&unowned, "inst-1"), SweepGate::Unread);

    let store = Arc::new(InMemorySweepStore::default());
    store.set_deployment("earnfm", "c1", "gen-1");
    let removed_slugs = Arc::new(Mutex::new(Vec::<String>::new()));
    let rs_c = removed_slugs.clone();
    let removed_flag = Arc::new(Mutex::new(false));
    let rf1 = removed_flag.clone();
    let rf2 = removed_flag.clone();

    let gate_state = Arc::new(Mutex::new(GateState {
        closed: true,
        owned: true,
        install_id: "inst-1".into(),
        phase: PHASE_INSTALLING.into(),
    }));
    let gs_c1 = gate_state.clone();
    let gs_c2 = gate_state.clone();

    let sweeper = HostCopySweeper::new(
        Box::new(move |_| {
            let mut copies = vec![HostCopy {
                slug: "repocket".into(),
                container_id: "c2".into(),
                managed: false,
                engine: checked_engine(),
            }];
            if !*rf1.lock().unwrap() {
                copies.insert(
                    0,
                    HostCopy {
                        slug: "earnfm".into(),
                        container_id: "c1".into(),
                        managed: true,
                        engine: EngineRef {
                            addr: "unix:///var/run/docker.sock".into(),
                            engine_id: "docker".into(),
                            ..EngineRef::default()
                        },
                    },
                );
            }
            Ok(HostScan {
                copies,
                engines_checked: vec![checked_engine()],
                skipped: Vec::new(),
            })
        }),
        Box::new(move |_, slug, _, generation| {
            assert_eq!(generation, "gen-1");
            rs_c.lock().unwrap().push(slug.to_owned());
            *rf2.lock().unwrap() = true;
            Ok(())
        }),
        Box::new(|_, _| Ok(())),
        store.clone(),
        Box::new(move |id| read_sweep_gate(&gs_c1.lock().unwrap(), id)),
        Box::new(move || sweep_install(&gs_c2.lock().unwrap())),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
    .with_clock(Box::new(FakeClock::at(
        GoTime::parse("2023-11-14T22:13:20Z").unwrap().0.unwrap(),
    )));

    let ctx = Ctx::background();
    let rec = sweeper.sweep_once(&ctx, "inst-1").unwrap();
    assert!(rec.done);
    assert!(rec.owed.is_empty());
    assert_eq!(rec.removed, vec!["earnfm"]);
    assert_eq!(rec.others, vec!["repocket"]);
    assert_eq!(*removed_slugs.lock().unwrap(), vec!["earnfm"]);

    // Second run is a no-op once done and nothing owed.
    let _ = sweeper.sweep_once(&ctx, "inst-1").unwrap();
    assert_eq!(removed_slugs.lock().unwrap().len(), 1);

    gate_state.lock().unwrap().phase = PHASE_REMOVING.into();
    assert_eq!(
        sweeper.sweep_once(&ctx, "inst-2").unwrap_err(),
        ERR_SWEEP_INSTALL_GONE
    );
}

#[test]
fn b10_sweep_replacement_deployment_engine_move_and_record_retry() {
    let ctx = Ctx::background();
    let store = Arc::new(InMemorySweepStore::default());
    // Listed container is `old-cid`, but deployment row was already replaced by `new-cid` (`gen-B`).
    // Sweeper MUST NOT call `remove_slug` with `gen-B`; it removes only `old-cid` via `remove_id`!
    store.set_deployment("earnfm", "new-cid", "gen-B");
    let slug_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let id_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let sc = slug_calls.clone();
    let ic = id_calls.clone();

    let sweeper = HostCopySweeper::new(
        Box::new(|_| {
            Ok(HostScan {
                copies: vec![HostCopy {
                    slug: "earnfm".into(),
                    container_id: "old-cid".into(),
                    managed: true,
                    engine: EngineRef {
                        addr: "unix:///var/run/docker.sock".into(),
                        engine_id: "docker".into(),
                        ..EngineRef::default()
                    },
                }],
                engines_checked: vec![checked_engine()],
                skipped: Vec::new(),
            })
        }),
        Box::new(move |_, _, _, generation| {
            sc.lock().unwrap().push(generation.to_owned());
            Ok(())
        }),
        Box::new(move |_, c| {
            ic.lock().unwrap().push(c.container_id.clone());
            Ok(())
        }),
        store.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "inst-1".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));

    let _ = sweeper.sweep_once(&ctx, "inst-1").unwrap();
    assert!(
        slug_calls.lock().unwrap().is_empty(),
        "replacement deployment gen-B must NOT be removed"
    );
    assert_eq!(*id_calls.lock().unwrap(), vec!["old-cid"]);

    // Engine moved since list: entry stays owed and `done == false`!
    let store2 = Arc::new(InMemorySweepStore::default());
    store2.set_deployment("earnfm", "cid-1", "gen-1");
    let resolved_calls = AtomicUsize::new(0);
    let sweeper_moved = HostCopySweeper::new(
        Box::new(|_| {
            Ok(HostScan {
                copies: vec![HostCopy {
                    slug: "earnfm".into(),
                    container_id: "cid-1".into(),
                    managed: true,
                    engine: EngineRef {
                        addr: "unix:///old.sock".into(),
                        ..EngineRef::default()
                    },
                }],
                engines_checked: vec![checked_engine()],
                skipped: Vec::new(),
            })
        }),
        Box::new(|_, _, _, _| Ok(())),
        Box::new(|_, _| Ok(())),
        store2.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "inst-2".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
    .with_engine_pin(
        Box::new(move || {
            if resolved_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok("unix:///old.sock".into())
            } else {
                Ok("unix:///new.sock".into())
            }
        }),
        Box::new(|s| s.to_owned()),
    );
    let rec_moved = sweeper_moved.sweep_once(&ctx, "inst-2").unwrap();
    assert!(!rec_moved.done);
    assert_eq!(rec_moved.owed.len(), 1);

    // Failed record_sweep retains pending in memory and persists on next retry!
    let store3 = Arc::new(InMemorySweepStore::default());
    store3.set_deployment("earnfm", "cid-1", "gen-1");
    store3.set_fail_next_record(true);
    let scan_count = Arc::new(AtomicUsize::new(0));
    let sc3 = scan_count.clone();
    let sweeper_retry = HostCopySweeper::new(
        Box::new(move |_| {
            let n = sc3.fetch_add(1, Ordering::SeqCst);
            let copies = if n < 2 {
                vec![HostCopy {
                    slug: "earnfm".into(),
                    container_id: "cid-1".into(),
                    managed: true,
                    engine: checked_engine(),
                }]
            } else {
                Vec::new()
            };
            Ok(HostScan {
                copies,
                engines_checked: vec![checked_engine()],
                skipped: Vec::new(),
            })
        }),
        Box::new(|_, _, _, _| Ok(())),
        Box::new(|_, _| Ok(())),
        store3.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "inst-3".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
    assert!(sweeper_retry.sweep_once(&ctx, "inst-3").is_err());
    // Retry succeeds and preserves the `removed: ["earnfm"]` stashed in memory!
    let rec3 = sweeper_retry.sweep_once(&ctx, "inst-3").unwrap();
    assert!(rec3.done);
    assert_eq!(rec3.removed, vec!["earnfm"]);

    // SqliteSweepStore round-trip on the real schema.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE securevm_sweeps (
            install_id TEXT PRIMARY KEY,
            swept_at INTEGER NOT NULL,
            removed TEXT NOT NULL DEFAULT '[]',
            others TEXT NOT NULL DEFAULT '[]',
            skipped TEXT NOT NULL DEFAULT '[]',
            done INTEGER NOT NULL DEFAULT 0,
            owed TEXT NOT NULL DEFAULT '[]',
            late TEXT NOT NULL DEFAULT '[]'
        );",
    )
    .unwrap();
    let sql_store = SqliteSweepStore::new(conn);
    sql_store
        .record_sweep(SweepRecord {
            install_id: "sql-1".into(),
            swept_at: 42,
            removed: vec!["earnfm".into()],
            done: true,
            ..SweepRecord::default()
        })
        .unwrap();
    let got = sql_store.get_sweep("sql-1").unwrap().unwrap();
    assert_eq!(got.removed, vec!["earnfm"]);
    assert!(got.done);
}

fn checked_engine() -> EngineRef {
    EngineRef {
        addr: "unix:///var/run/docker.sock".into(),
        engine_id: "docker".into(),
        ..Default::default()
    }
}

fn managed_scan() -> HostScan {
    HostScan {
        copies: vec![HostCopy {
            slug: "earnfm".into(),
            container_id: "cid".into(),
            managed: true,
            engine: checked_engine(),
        }],
        engines_checked: vec![checked_engine()],
        skipped: vec![],
    }
}

#[test]
fn b10_locks_cover_relist_by_id_rescan_and_release_on_gate_change() {
    for mode in ["now", "sweep", "closed", "changed", "late"] {
        let held = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(InMemorySweepStore::default());
        store.set_deployment("earnfm", "", "new");
        let (lock, listing, removal, ids) =
            (held.clone(), held.clone(), held.clone(), calls.clone());
        let scans = AtomicUsize::new(0);
        let gates = AtomicUsize::new(0);
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                let n = scans.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    listing.load(Ordering::SeqCst),
                    usize::from(!n.is_multiple_of(3))
                );
                let mut scan = managed_scan();
                if mode == "changed" {
                    scan.engines_checked[0].engine_id = "new".into();
                }
                if n == 2 && mode == "late" {
                    scan.copies[0].slug = "other".into();
                } else if n >= 2 {
                    scan.copies.clear();
                }
                Ok(scan)
            }),
            Box::new(|_, _, _, _| panic!("empty deployment ID must not authorize service removal")),
            Box::new(move |_, _| {
                assert_eq!(removal.load(Ordering::SeqCst), 1);
                ids.fetch_add(1, Ordering::SeqCst);
                if mode == "sweep" {
                    Err("busy".into())
                } else {
                    Ok(())
                }
            }),
            store,
            Box::new(move |_| {
                if mode == "closed" && gates.fetch_add(1, Ordering::SeqCst) >= 2 {
                    SweepGate::Over
                } else {
                    SweepGate::Closed
                }
            }),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(move |_, slugs| {
            assert_eq!(lock.swap(1, Ordering::SeqCst), 0);
            assert_eq!(
                slugs,
                if mode == "late" && slugs == ["other"] {
                    ["other"]
                } else {
                    ["earnfm"]
                }
            );
            let released = lock.clone();
            Ok(Box::new(move || {
                assert_eq!(released.swap(0, Ordering::SeqCst), 1)
            }))
        }));
        let ctx = Ctx::background();
        if mode == "now" {
            assert_eq!(sweeper.remove_host_copies_now(&ctx).unwrap(), ["earnfm"]);
        } else if mode == "closed" {
            assert_eq!(
                sweeper.sweep_once(&ctx, "i").unwrap_err(),
                ERR_SWEEP_INSTALL_GONE
            );
        } else {
            let r = sweeper.sweep_once(&ctx, "i").unwrap();
            assert!(!r.done);
            assert_eq!(
                r.late,
                if mode == "late" {
                    ["other"]
                } else {
                    ["earnfm"]
                }
            );
            assert!(sweeper.sweep_once(&ctx, "i").unwrap().done);
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            usize::from(!matches!(mode, "closed" | "changed"))
        );
        assert_eq!(held.load(Ordering::SeqCst), 0);
    }
}

const SWEEP_SCHEMA:&str="CREATE TABLE securevm_sweeps (install_id TEXT PRIMARY KEY,swept_at INTEGER,removed TEXT DEFAULT '[]',others TEXT DEFAULT '[]',skipped TEXT DEFAULT '[]',done INTEGER DEFAULT 0,owed TEXT DEFAULT '[]',late TEXT DEFAULT '[]');
CREATE TABLE deployments(slug TEXT, container_id TEXT,generation TEXT);
INSERT INTO deployments VALUES('earnfm','cid','g');";

#[test]
fn b10_durable_intent_and_skipped_engine_keep_work_pending() {
    for fail in [true, false] {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SWEEP_SCHEMA).unwrap();
        if fail {
            conn.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON securevm_sweeps BEGIN SELECT RAISE(FAIL,'busy'); END;").unwrap();
        }
        let store = Arc::new(SqliteSweepStore::new(conn));
        let db = store.clone();
        let scans = AtomicUsize::new(0);
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                if scans.fetch_add(1, Ordering::SeqCst) < 2 {
                    Ok(managed_scan())
                } else {
                    Ok(HostScan {
                        skipped: vec![checked_engine().addr],
                        ..Default::default()
                    })
                }
            }),
            Box::new(move |_, _, _, _| {
                assert!(!fail);
                assert_eq!(db.get_sweep("i")?.unwrap().owed.len(), 1);
                Ok(())
            }),
            Box::new(|_, _| panic!()),
            store,
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
        let result = sweeper.sweep_once(&Ctx::background(), "i");
        if fail {
            assert!(result.unwrap_err().contains("busy"));
        } else {
            let rec = result.unwrap();
            assert!(!rec.done);
            assert_eq!(rec.owed.len(), 1);
        }
    }
}

#[test]
fn b10_sqlite_go_rows_legacy_and_concurrent_writers() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let open = || rusqlite::Connection::open(file.path()).unwrap();
    let db = open();
    db.execute_batch(SWEEP_SCHEMA).unwrap();
    db.execute_batch(r#"INSERT INTO securevm_sweeps(install_id,swept_at,owed,late) VALUES('i',42,'[{"slug":"a","addr":"unix:///s","socket":{"dev":7,"ino":9},"daemon":"d","gen":"g"},"legacy",null,42,{}]','["prev"]'),('bad',0,'{','[]');"#).unwrap();
    let store = SqliteSweepStore::new(open());
    assert!(store.get_sweep("bad").is_err());
    let prev = store.get_sweep("i").unwrap().unwrap();
    assert_eq!(prev.owed[0].engine.socket.ino, 9);
    assert_eq!(prev.owed[0].engine.engine_id, "d");
    assert_eq!(prev.owed[0].generation, "g");
    assert_eq!(prev.owed[1].slug, "legacy");
    let mut tasks = vec![];
    for slug in ["one", "two"] {
        let writer = SqliteSweepStore::new(open());
        let mut owed = prev.owed[0].clone();
        owed.slug = slug.into();
        tasks.push(std::thread::spawn(move || {
            writer
                .record_sweep(SweepRecord {
                    install_id: "i".into(),
                    late: vec![slug.into()],
                    owed: vec![owed],
                    ..Default::default()
                })
                .unwrap()
        }));
    }
    for t in tasks {
        t.join().unwrap();
    }
    store
        .record_sweep(SweepRecord {
            install_id: "i".into(),
            settled: prev.owed,
            cleared: prev.late,
            ..Default::default()
        })
        .unwrap();
    let rec = store.get_sweep("i").unwrap().unwrap();
    assert_eq!(rec.swept_at, 42);
    assert_eq!(rec.late, ["one", "two"]);
    assert_eq!(rec.owed.len(), 2);
    let json: String = db
        .query_row(
            "SELECT owed FROM securevm_sweeps WHERE install_id='i'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        json.contains(r#""daemon":"d""#)
            && json.contains(r#""gen":"g""#)
            && !json.contains("engine")
    );
}

/// Go `securevm_sweep.go:887` and `TestSecureVMRemoveHostCopiesBinding`.
#[test]
fn r12_removing_host_copies_runs_install_again() {
    let ctx = Ctx::background();
    let engine = Arc::new(FakeEngine::new(InstanceId::DEFAULT, "linux"));
    let steps = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = steps.clone();
    let bindings = SecureVmBindings::new("linux", "en")
        .with_default_engine(engine.clone())
        .with_progress_sink(Box::new(move |step, _| {
            sink.lock().unwrap().push(step.into())
        }));
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap(),
        ["earnfm"]
    );
    assert_eq!(engine.installs.load(Ordering::SeqCst), 1);
    assert_eq!(*steps.lock().unwrap(), ["creating", "done"]);

    *engine.install_err.lock().unwrap() = Some("another copy runs".into());
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap_err(),
        "another copy runs"
    );
    assert_eq!(engine.installs.load(Ordering::SeqCst), 2);

    *engine.copies_err.lock().unwrap() = Some("the engine refused".into());
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap_err(),
        "the engine refused"
    );
    assert_eq!(engine.installs.load(Ordering::SeqCst), 2);
}

fn engine_b() -> EngineRef {
    EngineRef {
        addr: "unix:///home/u/.colima/docker.sock".into(),
        engine_id: "colima".into(),
        ..Default::default()
    }
}

/// Go `securevm_sweep.go:777-836`: a generation owed on engine A while Desktop
/// resolves B settles through B, but only once A was read without a copy.
#[test]
fn b10_owed_entry_moves_to_the_resolved_engine_once_its_own_reads_clean() {
    let copy = |engine: EngineRef, id: &str| HostCopy {
        slug: "earnfm".into(),
        container_id: id.into(),
        managed: true,
        engine,
    };
    for (case, copies, checked, row, settles, pins, ids) in [
        (
            "gone",
            vec![],
            vec![checked_engine(), engine_b()],
            "g",
            true,
            1,
            vec![],
        ),
        (
            "still on A",
            vec![copy(checked_engine(), "cid")],
            vec![checked_engine(), engine_b()],
            "g",
            true,
            1,
            vec!["cid"],
        ),
        (
            "a copy stays on B",
            vec![copy(engine_b(), "stuck")],
            vec![checked_engine(), engine_b()],
            "g",
            false,
            0,
            vec!["stuck"],
        ),
        ("A unread", vec![], vec![engine_b()], "g", false, 0, vec![]),
        (
            "B unread",
            vec![],
            vec![checked_engine()],
            "g",
            false,
            0,
            vec![],
        ),
        (
            "deployed again",
            vec![],
            vec![checked_engine(), engine_b()],
            "newer",
            true,
            0,
            vec![],
        ),
    ] {
        let store = Arc::new(InMemorySweepStore::default());
        store.set_deployment("earnfm", "cid", row);
        store
            .owe_sweep(
                "i",
                &[SweepOwed {
                    slug: "earnfm".into(),
                    engine: checked_engine(),
                    generation: "g".into(),
                }],
            )
            .unwrap();
        let copies = Arc::new(Mutex::new(copies));
        let slug_calls = Arc::new(Mutex::new(Vec::new()));
        let id_calls = Arc::new(Mutex::new(Vec::new()));
        let (listed, removed) = (copies.clone(), copies.clone());
        let (slugs, by_id, db) = (slug_calls.clone(), id_calls.clone(), store.clone());
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                Ok(HostScan {
                    copies: listed.lock().unwrap().clone(),
                    engines_checked: checked.clone(),
                    skipped: Vec::new(),
                })
            }),
            Box::new(move |_, slug, engine, generation| {
                assert_eq!((slug, generation), ("earnfm", "g"));
                slugs.lock().unwrap().push(engine.clone());
                db.remove_deployment(slug);
                Ok(())
            }),
            Box::new(move |_, c| {
                by_id.lock().unwrap().push(c.container_id.clone());
                if c.container_id == "stuck" {
                    return Err("device busy".into());
                }
                removed.lock().unwrap().clear();
                Ok(())
            }),
            store.clone(),
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
        .with_engine_pin(Box::new(|| Ok(engine_b().addr)), Box::new(str::to_owned));

        let rec = sweeper.sweep_once(&Ctx::background(), "i").unwrap();
        assert_eq!(rec.owed.is_empty(), settles, "{case}: {rec:?}");
        assert_eq!(rec.done, settles, "{case}: {rec:?}");
        assert_eq!(
            *slug_calls.lock().unwrap(),
            vec![engine_b(); pins],
            "{case}"
        );
        assert_eq!(*id_calls.lock().unwrap(), ids, "{case}");
    }
}

/// Go `securevm_sweep.go:279`: every attempt of the watch has two minutes of
/// its own, so a list that waits for its deadline gives the locks back.
#[test]
fn r21_each_watched_sweep_has_its_own_deadline() {
    // Set right before each attempt.
    let started = Arc::new(Mutex::new(Instant::now()));
    let releases = Arc::new(AtomicUsize::new(0));
    let (since, freed) = (started.clone(), releases.clone());
    let lists = AtomicUsize::new(0);
    let sweeper = HostCopySweeper::new(
        Box::new(move |ctx| {
            let left = ctx.remaining().ok_or("no deadline: this list never ends")?;
            // This moment comes after `left` was read, so the sum is never before
            // the deadline: a pause anywhere cannot fail this.
            assert!(left <= SWEEP_TIMEOUT);
            assert!(Instant::now() + left >= *since.lock().unwrap() + SWEEP_TIMEOUT);
            if lists.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                return Ok(HostScan::default());
            }
            // The list under the locks runs into the deadline.
            Err("context deadline exceeded".into())
        }),
        Box::new(|_, _, _, _| panic!("nothing to remove")),
        Box::new(|_, _| panic!("nothing to remove")),
        Arc::new(InMemorySweepStore::default()),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "i".into()),
    )
    .with_hold(Box::new(move |_, _| {
        let freed = freed.clone();
        Ok(Box::new(move || {
            freed.fetch_add(1, Ordering::SeqCst);
        }))
    }));
    let mut waits = 0;
    sweeper.watch(&Ctx::background(), || {
        waits += 1;
        // Only makes a deadline taken over from the first attempt stand out.
        std::thread::sleep(Duration::from_millis(20));
        *started.lock().unwrap() = Instant::now();
        waits < 2
    });
    assert_eq!(releases.load(Ordering::SeqCst), 2);
}

/// Removing a managed copy by ID on an alternate engine with no prior debt
/// never clears the deployment row, whether the resolved engine is readable or
/// skipped, and a second call sees nothing left and still preserves the row.
#[test]
fn b10_still_on_a_without_prior_debt_preserves_row_with_b_readable_or_skipped() {
    for (case, b_skipped) in [("B readable", false), ("B skipped", true)] {
        for foreground in [false, true] {
            let store = Arc::new(InMemorySweepStore::default());
            store.set_deployment("earnfm", "cid", "g");
            let copies = Arc::new(Mutex::new(vec![
                HostCopy {
                    slug: "earnfm".into(),
                    container_id: "cid".into(),
                    managed: true,
                    engine: checked_engine(),
                },
                HostCopy {
                    slug: "unmanaged".into(),
                    container_id: "ext-cid".into(),
                    managed: false,
                    engine: checked_engine(),
                },
            ]));
            let slug_calls = Arc::new(Mutex::new(Vec::<EngineRef>::new()));
            let id_calls = Arc::new(Mutex::new(Vec::<String>::new()));
            let (listed, removed) = (copies.clone(), copies.clone());
            let (slugs, by_id) = (slug_calls.clone(), id_calls.clone());
            let checked = if b_skipped {
                vec![checked_engine()]
            } else {
                vec![checked_engine(), engine_b()]
            };
            let skipped = if b_skipped {
                vec![engine_b().addr]
            } else {
                Vec::new()
            };
            let sweeper = HostCopySweeper::new(
                Box::new(move |_| {
                    Ok(HostScan {
                        copies: listed.lock().unwrap().clone(),
                        engines_checked: checked.clone(),
                        skipped: skipped.clone(),
                    })
                }),
                Box::new(move |_, _, engine, _| {
                    slugs.lock().unwrap().push(engine.clone());
                    Ok(())
                }),
                Box::new(move |_, c| {
                    assert!(c.managed, "must never remove an unmanaged container");
                    by_id.lock().unwrap().push(c.container_id.clone());
                    removed
                        .lock()
                        .unwrap()
                        .retain(|x| x.container_id != c.container_id);
                    Ok(())
                }),
                store.clone(),
                Box::new(|_| SweepGate::Closed),
                Box::new(|| "i".into()),
            )
            .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
            .with_engine_pin(Box::new(|| Ok(engine_b().addr)), Box::new(str::to_owned));

            let ctx = Ctx::background();
            if foreground {
                assert_eq!(
                    sweeper.remove_host_copies_now(&ctx).unwrap(),
                    vec!["earnfm"],
                    "{case} foreground first"
                );
                assert!(
                    sweeper.remove_host_copies_now(&ctx).unwrap().is_empty(),
                    "{case} foreground second"
                );
            } else {
                let first = sweeper.sweep_once(&ctx, "i").unwrap();
                assert!(first.done, "{case} sweep first: {first:?}");
                assert!(first.owed.is_empty(), "{case} sweep first: {first:?}");
                assert!(first.late.is_empty(), "{case} sweep first: {first:?}");
                assert_eq!(first.removed, vec!["earnfm"], "{case} sweep first");
                assert_eq!(first.others, vec!["unmanaged"], "{case} sweep first");
                let second = sweeper.sweep_once(&ctx, "i").unwrap();
                assert!(second.done, "{case} sweep second: {second:?}");
                assert!(second.owed.is_empty(), "{case} sweep second: {second:?}");
            }
            assert!(
                slug_calls.lock().unwrap().is_empty(),
                "{case} (foreground={foreground}): row must not be cleared"
            );
            assert_eq!(
                *id_calls.lock().unwrap(),
                vec!["cid"],
                "{case} (foreground={foreground})"
            );
            let dep = store.get_deployment("earnfm").unwrap().unwrap();
            assert_eq!(
                (dep.container_id.as_str(), dep.generation.as_str()),
                ("cid", "g"),
                "{case} (foreground={foreground}): deployment row must remain intact"
            );
        }
    }
}

/// An unrelated unreadable socket C must not keep a clean A-to-B move pending,
/// while genuine failures and late deployments stay pending.
#[test]
fn b10_unrelated_skipped_socket_does_not_keep_clean_move_pending() {
    let copy = |engine: EngineRef, id: &str| HostCopy {
        slug: "earnfm".into(),
        container_id: id.into(),
        managed: true,
        engine,
    };
    let skipped_c = "unix:///var/run/unrelated-c.sock";

    // Clean A-to-B move with prior debt on A and socket C skipped in every scan.
    let store = Arc::new(InMemorySweepStore::default());
    store.set_deployment("earnfm", "cid", "g");
    store
        .owe_sweep(
            "i",
            &[SweepOwed {
                slug: "earnfm".into(),
                engine: checked_engine(),
                generation: "g".into(),
            }],
        )
        .unwrap();
    let copies = Arc::new(Mutex::new(vec![copy(checked_engine(), "cid")]));
    let slug_calls = Arc::new(Mutex::new(Vec::new()));
    let id_calls = Arc::new(Mutex::new(Vec::new()));
    let (listed, removed) = (copies.clone(), copies.clone());
    let (slugs, by_id, db) = (slug_calls.clone(), id_calls.clone(), store.clone());
    let sweeper = HostCopySweeper::new(
        Box::new(move |_| {
            Ok(HostScan {
                copies: listed.lock().unwrap().clone(),
                engines_checked: vec![checked_engine(), engine_b()],
                skipped: vec![skipped_c.into()],
            })
        }),
        Box::new(move |_, slug, engine, generation| {
            assert_eq!((slug, generation), ("earnfm", "g"));
            slugs.lock().unwrap().push(engine.clone());
            db.remove_deployment(slug);
            Ok(())
        }),
        Box::new(move |_, c| {
            by_id.lock().unwrap().push(c.container_id.clone());
            removed.lock().unwrap().clear();
            Ok(())
        }),
        store.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "i".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
    .with_engine_pin(Box::new(|| Ok(engine_b().addr)), Box::new(str::to_owned));

    let rec = sweeper.sweep_once(&Ctx::background(), "i").unwrap();
    assert!(rec.done, "clean move with skipped C must finish: {rec:?}");
    assert!(rec.owed.is_empty(), "{rec:?}");
    assert!(rec.late.is_empty(), "{rec:?}");
    assert_eq!(rec.skipped, vec![skipped_c]);
    assert_eq!(*slug_calls.lock().unwrap(), vec![engine_b()]);
    assert_eq!(*id_calls.lock().unwrap(), vec!["cid"]);

    // A genuine late deployment or failed removal must stay pending even with C skipped.
    for fail_mode in ["remove_err", "late_deploy"] {
        let store2 = Arc::new(InMemorySweepStore::default());
        let scans = AtomicUsize::new(0);
        let sweeper2 = HostCopySweeper::new(
            Box::new(move |_| {
                let n = scans.fetch_add(1, Ordering::SeqCst);
                let mut scan_copies = vec![copy(checked_engine(), "cid")];
                if fail_mode == "late_deploy" && n >= 1 {
                    scan_copies.push(HostCopy {
                        slug: "other".into(),
                        container_id: "late-cid".into(),
                        managed: true,
                        engine: checked_engine(),
                    });
                }
                if fail_mode == "late_deploy" && n >= 2 {
                    scan_copies.retain(|c| c.slug != "earnfm");
                }
                Ok(HostScan {
                    copies: scan_copies,
                    engines_checked: vec![checked_engine(), engine_b()],
                    skipped: vec![skipped_c.into()],
                })
            }),
            Box::new(|_, _, _, _| panic!("no debt")),
            Box::new(move |_, _| {
                if fail_mode == "remove_err" {
                    Err("busy".into())
                } else {
                    Ok(())
                }
            }),
            store2,
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
        .with_engine_pin(Box::new(|| Ok(engine_b().addr)), Box::new(str::to_owned));

        let rec2 = sweeper2.sweep_once(&Ctx::background(), "i").unwrap();
        assert!(!rec2.done, "{fail_mode}: must stay pending: {rec2:?}");
        assert!(
            rec2.late.contains(&if fail_mode == "late_deploy" {
                "other".to_owned()
            } else {
                "earnfm".to_owned()
            }),
            "{fail_mode}: {rec2:?}"
        );
    }
}

/// When the resolved engine did not move and the first service removal fails
/// transiently, the same run retries once the final scan reads that engine
/// clean so foreground removal does not fail unnecessarily.
#[test]
fn b10_same_engine_gets_a_second_chance_in_the_same_run() {
    for foreground in [false, true] {
        let store = Arc::new(InMemorySweepStore::default());
        store.set_deployment("earnfm", "cid", "g");
        let copies = Arc::new(Mutex::new(vec![HostCopy {
            slug: "earnfm".into(),
            container_id: "cid".into(),
            managed: true,
            engine: checked_engine(),
        }]));
        let slug_calls = Arc::new(Mutex::new(Vec::<EngineRef>::new()));
        let (listed, removed) = (copies.clone(), copies.clone());
        let (slugs, db) = (slug_calls.clone(), store.clone());
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                Ok(HostScan {
                    copies: listed.lock().unwrap().clone(),
                    engines_checked: vec![checked_engine()],
                    skipped: Vec::new(),
                })
            }),
            Box::new(move |_, slug, engine, generation| {
                assert_eq!((slug, generation), ("earnfm", "g"));
                let mut calls = slugs.lock().unwrap();
                calls.push(engine.clone());
                if calls.len() == 1 {
                    // Container gone, transient error before clearing the row.
                    removed.lock().unwrap().clear();
                    return Err("transient docker error".into());
                }
                db.remove_deployment(slug);
                Ok(())
            }),
            Box::new(|_, _| panic!("resolved engine copy must go through remove_slug")),
            store.clone(),
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
        .with_engine_pin(
            Box::new(|| Ok(checked_engine().addr)),
            Box::new(str::to_owned),
        );

        let ctx = Ctx::background();
        if foreground {
            assert_eq!(
                sweeper.remove_host_copies_now(&ctx).unwrap(),
                vec!["earnfm"]
            );
        } else {
            let rec = sweeper.sweep_once(&ctx, "i").unwrap();
            assert!(rec.done, "same-engine retry must finish: {rec:?}");
            assert!(rec.owed.is_empty(), "{rec:?}");
            assert_eq!(rec.removed, vec!["earnfm"]);
        }
        assert_eq!(
            *slug_calls.lock().unwrap(),
            vec![checked_engine(), checked_engine()]
        );
        assert!(store.get_deployment("earnfm").unwrap().is_none());
    }
}

/// How often a fake removal fails, and what is already gone when it does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fails {
    Never,
    OnceBefore,
    /// The container is gone.
    OnceAfter,
    /// The container and the row are gone.
    OnceAfterRow,
    AlwaysBefore,
    AlwaysAfter,
}

/// The address the fake resolver gives, by its call number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Resolves {
    A,
    FailsAt(usize),
    NeverAnswers,
    AThenB,
    BThenA,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Skips {
    Nothing,
    A,
    B,
    Unrelated,
    /// Only in the final list of the first run.
    AOnce,
    BOnce,
    /// From the final list of the first run on.
    ALost,
    BLost,
    /// No engine is read at all, in any list or in the first run only.
    Everything,
    EverythingOnce,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Earlier {
    Nothing,
    Debt,
    OldDebt,
    SlugDebt,
    Late,
}

/// One cell of the sweep's table.
#[derive(Clone, Copy, Debug)]
struct SweepCase {
    /// The engine of the copy the row names. `None`: that copy is gone.
    own_on_a: Option<bool>,
    /// A second managed copy of the service, on the other engine.
    extra: bool,
    resolves: Resolves,
    skips: Skips,
    manager: Fails,
    by_id: Fails,
    earlier: Earlier,
}

const PLAIN: SweepCase = SweepCase {
    own_on_a: Some(true),
    extra: false,
    resolves: Resolves::A,
    skips: Skips::Nothing,
    manager: Fails::Never,
    by_id: Fails::Never,
    earlier: Earlier::Nothing,
};

/// What the table looks at after a run.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SweepState {
    own: bool,
    extra: bool,
    row: bool,
    row_debt: bool,
    other_debt: bool,
    late: bool,
    finished: bool,
}

struct SweepWorld {
    case: SweepCase,
    copies: Mutex<Vec<HostCopy>>,
    store: Arc<InMemorySweepStore>,
    resolver_calls: AtomicUsize,
    lists: AtomicUsize,
    manager_calls: AtomicUsize,
    id_calls: AtomicUsize,
    /// A removal the sweep must never make.
    wrong: Mutex<Vec<String>>,
}

impl SweepWorld {
    fn new(case: SweepCase) -> (Arc<Self>, HostCopySweeper) {
        let (own_engine, other) = if case.own_on_a == Some(false) {
            (engine_b(), checked_engine())
        } else {
            (checked_engine(), engine_b())
        };
        let copy = |id: &str, managed, engine: &EngineRef| HostCopy {
            slug: "earnfm".into(),
            container_id: id.into(),
            managed,
            engine: engine.clone(),
        };
        let mut copies = vec![
            copy("users-a", false, &checked_engine()),
            copy("users-b", false, &engine_b()),
        ];
        if case.own_on_a.is_some() {
            copies.push(copy("own", true, &own_engine));
        }
        if case.extra {
            copies.push(copy("extra", true, &other));
        }
        let store = Arc::new(InMemorySweepStore::default());
        store.set_deployment("earnfm", "own", "g");
        let owed = |engine: EngineRef, generation: &str| SweepOwed {
            slug: "earnfm".into(),
            engine,
            generation: generation.into(),
        };
        let mut rec = SweepRecord {
            install_id: "i".into(),
            ..SweepRecord::default()
        };
        match case.earlier {
            Earlier::Nothing => {}
            Earlier::Debt => rec.owed.push(owed(own_engine, "g")),
            Earlier::OldDebt => rec.owed.push(owed(own_engine, "old")),
            Earlier::SlugDebt => rec.owed.push(owed(EngineRef::default(), "")),
            Earlier::Late => rec.late.push("earnfm".into()),
        }
        if case.earlier != Earlier::Nothing {
            store.record_sweep(rec).unwrap();
        }
        let world = Arc::new(Self {
            case,
            copies: Mutex::new(copies),
            store: store.clone(),
            resolver_calls: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            manager_calls: AtomicUsize::new(0),
            id_calls: AtomicUsize::new(0),
            wrong: Mutex::new(Vec::new()),
        });
        let (list, manager, by_id, resolver) =
            (world.clone(), world.clone(), world.clone(), world.clone());
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| Ok(list.list())),
            Box::new(move |_, _, engine, generation| manager.remove_row(engine, generation)),
            Box::new(move |_, c| by_id.remove_copy(c)),
            store,
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
        .with_engine_pin(
            Box::new(move || {
                let n = resolver.resolver_calls.fetch_add(1, Ordering::SeqCst);
                resolver.desktop(n).ok_or("no engine resolved".into())
            }),
            Box::new(str::to_owned),
        );
        (world, sweeper)
    }

    fn desktop(&self, call: usize) -> Option<String> {
        let on_a = match self.case.resolves {
            Resolves::A => true,
            Resolves::FailsAt(n) if n == call => return None,
            Resolves::FailsAt(_) => true,
            Resolves::NeverAnswers => return None,
            Resolves::AThenB => call == 0,
            Resolves::BThenA => call != 0,
        };
        Some(if on_a { checked_engine() } else { engine_b() }.addr)
    }

    fn list(&self) -> HostScan {
        // Every run lists for the locks, under the locks, and at the end.
        let n = self.lists.fetch_add(1, Ordering::SeqCst);
        if self.case.skips == Skips::Everything
            || (self.case.skips == Skips::EverythingOnce && n < 3)
        {
            return HostScan {
                skipped: vec![checked_engine().addr, engine_b().addr],
                ..HostScan::default()
            };
        }
        let skipped = match self.case.skips {
            Skips::A => Some(checked_engine()),
            Skips::B => Some(engine_b()),
            Skips::AOnce if n == 2 => Some(checked_engine()),
            Skips::BOnce if n == 2 => Some(engine_b()),
            Skips::ALost if n >= 2 => Some(checked_engine()),
            Skips::BLost if n >= 2 => Some(engine_b()),
            Skips::Unrelated => Some(EngineRef {
                addr: "unix:///unrelated.sock".into(),
                ..EngineRef::default()
            }),
            _ => None,
        };
        let read = |e: &EngineRef| Some(e) != skipped.as_ref();
        let copies = self.copies.lock().unwrap();
        HostScan {
            copies: copies.iter().filter(|c| read(&c.engine)).cloned().collect(),
            engines_checked: [checked_engine(), engine_b()]
                .into_iter()
                .filter(read)
                .collect(),
            skipped: skipped.iter().map(|e| e.addr.clone()).collect(),
        }
    }

    fn has(&self, id: &str) -> bool {
        let copies = self.copies.lock().unwrap();
        copies.iter().any(|c| c.container_id == id)
    }

    fn fails(how: Fails, call: usize) -> (bool, bool) {
        let failing = match how {
            Fails::Never => false,
            Fails::AlwaysBefore | Fails::AlwaysAfter => true,
            _ => call == 0,
        };
        let deletes = !(failing && matches!(how, Fails::OnceBefore | Fails::AlwaysBefore));
        (failing, deletes)
    }

    /// The services' removal: the row's container on Desktop's engine, then
    /// the row. "No such container" there clears the row too.
    fn remove_row(&self, engine: &EngineRef, generation: &str) -> Result<(), String> {
        let row = self.store.get_deployment("earnfm").unwrap();
        if row.is_none_or(|d| d.generation != generation) {
            self.wrong.lock().unwrap().push("superseded row".into());
            return Err("superseded".into());
        }
        let call = self.manager_calls.fetch_add(1, Ordering::SeqCst);
        let (failing, deletes) = Self::fails(self.case.manager, call);
        if deletes {
            self.copies
                .lock()
                .unwrap()
                .retain(|c| c.container_id != "own" || !(c.engine == *engine));
        }
        if !failing || self.case.manager == Fails::OnceAfterRow {
            if self.has("own") {
                self.wrong.lock().unwrap().push("row of a live copy".into());
            }
            self.store.remove_deployment("earnfm");
        }
        if failing {
            return Err("the services failed".into());
        }
        Ok(())
    }

    fn remove_copy(&self, c: &HostCopy) -> Result<(), String> {
        if !c.managed {
            self.wrong.lock().unwrap().push("unmanaged copy".into());
        }
        let call = self.id_calls.fetch_add(1, Ordering::SeqCst);
        let (failing, deletes) = Self::fails(self.case.by_id, call);
        if deletes {
            self.copies
                .lock()
                .unwrap()
                .retain(|x| x.container_id != c.container_id);
        }
        if failing {
            return Err("the engine failed".into());
        }
        Ok(())
    }

    /// One run. The foreground call keeps its debts to itself, so only its
    /// answer says whether it finished.
    fn run(&self, sweeper: &HostCopySweeper, foreground: bool) -> SweepState {
        let ctx = Ctx::background();
        let mut state = SweepState {
            own: false,
            extra: false,
            row: false,
            row_debt: false,
            other_debt: false,
            late: false,
            finished: if foreground {
                sweeper.remove_host_copies_now(&ctx).is_ok()
            } else {
                sweeper.sweep_once(&ctx, "i").is_ok_and(|r| r.done)
            },
        };
        state.own = self.has("own");
        state.extra = self.has("extra");
        state.row = self.store.get_deployment("earnfm").unwrap().is_some();
        if let Some(rec) = self.store.get_sweep("i").unwrap() {
            state.row_debt = rec.owed.iter().any(|o| o.generation == "g");
            state.other_debt = rec.owed.iter().any(|o| o.generation != "g");
            state.late = !rec.late.is_empty();
        }
        state
    }
}

impl SweepCase {
    /// The table: what holds once the runs change nothing any more.
    fn settled(&self) -> SweepState {
        let own_a = self.own_on_a != Some(false);
        let start = SweepState {
            own: self.own_on_a.is_some(),
            extra: self.extra,
            row: true,
            row_debt: self.earlier == Earlier::Debt,
            other_debt: matches!(self.earlier, Earlier::OldDebt | Earlier::SlugDebt),
            late: self.earlier == Earlier::Late,
            finished: false,
        };
        // 1, 16: without Desktop's engine, or without any engine that can be
        // read, nothing is removed and nothing ends.
        if self.resolves == Resolves::NeverAnswers || self.skips == Skips::Everything {
            return start;
        }
        let desktop_a = self.resolves != Resolves::AThenB;
        let read = |a: bool| self.skips != if a { Skips::A } else { Skips::B };
        let id_works = self.by_id != Fails::AlwaysBefore;
        let manager_works = !matches!(self.manager, Fails::AlwaysBefore | Fails::AlwaysAfter);
        // 2, 3, 5, 10: a copy goes when its engine is read and a removal works.
        let own_goes = read(own_a)
            && (id_works || (own_a == desktop_a && self.manager != Fails::AlwaysBefore));
        let own = start.own && !own_goes;
        let extra = start.extra && !(read(!own_a) && id_works);
        // 6, 12: only a copy read on Desktop's engine, at the start or after a
        // move, or an earlier debt, authorizes clearing the row.
        // A move in a run that read nothing is over before a copy is seen.
        let moved = matches!(self.resolves, Resolves::AThenB | Resolves::BThenA)
            && self.skips != Skips::EverythingOnce;
        let owed = start.row_debt || (start.own && read(own_a) && (own_a == desktop_a || moved));
        // 3, 7, 8, 9, 11: the row goes through Desktop's engine once its own
        // copy is known to be gone and no copy stayed on Desktop's.
        let row = !(owed
            && !own
            && read(own_a)
            && read(desktop_a)
            && manager_works
            && !(extra && own_a != desktop_a));
        let own_left = own && read(own_a);
        let extra_left = extra && read(!own_a);
        let late = own_left || extra_left;
        // 13, 14: entries that name no standing row end on a clean read.
        // A copy that stays has an entry of its own, for the engine it is on.
        let other_debt = late
            || match self.earlier {
                Earlier::OldDebt => !read(own_a),
                Earlier::SlugDebt => !read(desktop_a),
                _ => false,
            };
        let row_debt = owed && row;
        SweepState {
            own,
            extra,
            row,
            row_debt,
            other_debt,
            late,
            finished: !row_debt && !other_debt && !late,
        }
    }

    /// Whether one run is enough: nothing changes under it, and at most the
    /// first removal of the row on its own engine fails.
    fn one_run(&self) -> bool {
        !matches!(self.resolves, Resolves::FailsAt(_))
            && !matches!(
                self.skips,
                Skips::AOnce | Skips::BOnce | Skips::EverythingOnce
            )
            && self.by_id == Fails::Never
            && (self.manager == Fails::Never
                || (self.resolves == Resolves::A && self.own_on_a != Some(false)))
    }

    fn check(self, foreground: bool) -> Result<(), String> {
        const LIMIT: usize = 8;
        let (world, sweeper) = SweepWorld::new(self);
        let mut want = self.settled();
        if foreground {
            (want.row_debt, want.other_debt, want.late) = (false, false, false);
        }
        let mut got = world.run(&sweeper, foreground);
        let mut runs = 1;
        while got != want && runs < LIMIT {
            got = world.run(&sweeper, foreground);
            runs += 1;
        }
        let fail = |what: &str| {
            Err(format!(
                "{what} (foreground={foreground}, runs={runs}) {self:?}\n   got {got:?}\n  want {want:?}"
            ))
        };
        if got != want {
            return fail("wrong end");
        }
        if want.finished && self.one_run() && runs != 1 {
            return fail("one run must be enough");
        }
        let calls = |w: &SweepWorld| {
            w.manager_calls.load(Ordering::SeqCst) + w.id_calls.load(Ordering::SeqCst)
        };
        // A foreground call always lists again, so it can still meet the one
        // failure of the resolver. That must end well too.
        if let Resolves::FailsAt(n) = self.resolves {
            while foreground && world.resolver_calls.load(Ordering::SeqCst) <= n {
                world.run(&sweeper, foreground);
            }
        }
        let before = calls(&world);
        if world.run(&sweeper, foreground) != want {
            return fail("not stable");
        }
        if want.finished && calls(&world) != before {
            return fail("removes again after the end");
        }
        if !world.has("users-a") || !world.has("users-b") {
            return fail("unmanaged copy gone");
        }
        let wrong = world.wrong.lock().unwrap();
        if !wrong.is_empty() {
            return fail(&format!("wrong removal {wrong:?}"));
        }
        Ok(())
    }
}

/// Every combination of where the copies are, what the resolver answers,
/// which engines are read, how the removals fail and what an earlier run
/// left, through both entry points, until nothing changes any more.
#[test]
fn b10_sweep_table_reaches_the_same_end_from_both_entry_points() {
    let mut cells = 0;
    let mut failures = Vec::new();
    for (own_on_a, extra) in [
        (Some(true), false),
        (Some(true), true),
        (Some(false), false),
        (Some(false), true),
        (None, false),
        (None, true),
    ] {
        for resolves in [
            Resolves::A,
            Resolves::FailsAt(0),
            Resolves::FailsAt(1),
            Resolves::FailsAt(2),
            Resolves::FailsAt(3),
            Resolves::NeverAnswers,
            Resolves::AThenB,
            Resolves::BThenA,
        ] {
            for skips in [
                Skips::Nothing,
                Skips::A,
                Skips::B,
                Skips::Unrelated,
                Skips::AOnce,
                Skips::BOnce,
                Skips::Everything,
                Skips::EverythingOnce,
            ] {
                for manager in [
                    Fails::Never,
                    Fails::OnceBefore,
                    Fails::OnceAfter,
                    Fails::OnceAfterRow,
                    Fails::AlwaysBefore,
                    Fails::AlwaysAfter,
                ] {
                    for by_id in [
                        Fails::Never,
                        Fails::OnceBefore,
                        Fails::OnceAfter,
                        Fails::AlwaysBefore,
                    ] {
                        for earlier in [
                            Earlier::Nothing,
                            Earlier::Debt,
                            Earlier::OldDebt,
                            Earlier::SlugDebt,
                            Earlier::Late,
                        ] {
                            let case = SweepCase {
                                own_on_a,
                                extra,
                                resolves,
                                skips,
                                manager,
                                by_id,
                                earlier,
                            };
                            // A removal before any install has no record.
                            for foreground in [false, true] {
                                if foreground && earlier != Earlier::Nothing {
                                    continue;
                                }
                                cells += 1;
                                failures.extend(case.check(foreground).err());
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cells, 6 * 8 * 8 * 6 * 4 * (5 + 1));
    assert!(
        failures.is_empty(),
        "{} of {cells} cells are wrong, the first ones:\n{}",
        failures.len(),
        failures[..failures.len().min(12)].join("\n")
    );
}

/// An engine that was read and then is skipped for good.
#[test]
fn b10_an_engine_lost_after_the_first_list_settles_only_what_is_known() {
    // The services removed copy and row: nothing is left to wait for.
    let case = SweepCase {
        skips: Skips::ALost,
        ..PLAIN
    };
    let (world, sweeper) = SweepWorld::new(case);
    let got = world.run(&sweeper, false);
    assert!(got.finished && !got.own && !got.row, "{got:?}");

    // They failed: the row stays owed for as long as A is not read.
    let (world, sweeper) = SweepWorld::new(SweepCase {
        manager: Fails::AlwaysAfter,
        ..case
    });
    for _ in 0..3 {
        let got = world.run(&sweeper, false);
        assert!(got.row && got.row_debt && !got.finished, "{got:?}");
    }

    // A copy on another engine: the run that saw it stays open.
    let (world, sweeper) = SweepWorld::new(SweepCase {
        own_on_a: Some(false),
        skips: Skips::BLost,
        ..PLAIN
    });
    let got = world.run(&sweeper, false);
    assert!(got.own && got.late && !got.finished, "{got:?}");
    assert_eq!(world.id_calls.load(Ordering::SeqCst), 0);
}

/// A resolver that fails once under the locks must not turn Desktop's own
/// copy into one of another engine, whose row stays.
#[test]
fn b10_a_failed_resolver_read_removes_nothing_and_the_next_run_clears_the_row() {
    for foreground in [false, true] {
        let (world, sweeper) = SweepWorld::new(SweepCase {
            resolves: Resolves::FailsAt(0),
            ..PLAIN
        });
        let first = world.run(&sweeper, foreground);
        assert!(first.own && first.row && !first.finished, "{first:?}");
        assert_eq!(world.id_calls.load(Ordering::SeqCst), 0);
        let second = world.run(&sweeper, foreground);
        assert!(!second.own && !second.row && second.finished, "{second:?}");
    }
}

/// A removal that failed once ends as soon as a later run succeeds, with an
/// unrelated socket skipped every time.
#[test]
fn b10_a_failed_removal_with_an_unrelated_skip_ends_once_it_works() {
    for by_id in [Fails::OnceBefore, Fails::OnceAfter] {
        let (world, sweeper) = SweepWorld::new(SweepCase {
            own_on_a: Some(false),
            skips: Skips::Unrelated,
            by_id,
            ..PLAIN
        });
        let first = world.run(&sweeper, false);
        assert!(first.late && !first.finished, "{first:?}");
        let second = world.run(&sweeper, false);
        assert!(!second.own && !second.late && second.finished, "{second:?}");
        let calls = world.id_calls.load(Ordering::SeqCst);
        assert!(world.run(&sweeper, false).finished);
        assert_eq!(world.id_calls.load(Ordering::SeqCst), calls);
    }
}

/// When the services fail before they delete, the copy goes by ID and its
/// row gets the second chance in the same run.
#[test]
fn b10_a_service_error_before_the_deletion_still_finishes_in_the_same_run() {
    for foreground in [false, true] {
        let (world, sweeper) = SweepWorld::new(SweepCase {
            manager: Fails::OnceBefore,
            ..PLAIN
        });
        let got = world.run(&sweeper, foreground);
        assert!(!got.own && !got.row && got.finished, "{got:?}");
        assert_eq!(world.id_calls.load(Ordering::SeqCst), 1);
        assert_eq!(world.manager_calls.load(Ordering::SeqCst), 2);
    }
}

/// The debt of a failed removal before the install is not lost: the next
/// call, or the sweep after the install, clears the row. The error names the
/// real failure.
#[test]
fn b10_a_failed_foreground_removal_keeps_its_debt() {
    for then_sweep in [false, true] {
        let (world, sweeper) = SweepWorld::new(SweepCase {
            manager: Fails::AlwaysAfter,
            ..PLAIN
        });
        let error = sweeper
            .remove_host_copies_now(&Ctx::background())
            .unwrap_err();
        assert_eq!(error, "earnfm: the services failed");
        assert!(!world.has("own"));
        let calls = world.manager_calls.load(Ordering::SeqCst);
        assert!(!world.run(&sweeper, !then_sweep).finished);
        assert!(world.manager_calls.load(Ordering::SeqCst) > calls);
    }
}

/// Lists one after the other, the last one again and again. Nothing on them
/// is managed, so nothing may be removed.
fn listing(store: &Arc<InMemorySweepStore>, lists: Vec<HostScan>) -> HostCopySweeper {
    let calls = AtomicUsize::new(0);
    HostCopySweeper::new(
        Box::new(move |_| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            Ok(lists[n.min(lists.len() - 1)].clone())
        }),
        Box::new(|_, _, _, _| panic!("nothing to remove")),
        Box::new(|_, _| panic!("nothing to remove")),
        store.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "i".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))))
}

/// A service is late because its copy came up while a run was going, and the
/// engine it is on is not read for a while. Nothing is done before that engine
/// was read without the copy, or the copy was removed. Another socket that is
/// skipped all the time does not matter.
#[test]
fn b10_a_late_copy_waits_for_the_engine_it_is_on() {
    let scan = |engines: &[EngineRef], there: bool, skipped: &[&str]| HostScan {
        copies: Vec::from_iter(there.then(|| HostCopy {
            slug: "earnfm".into(),
            container_id: "late".into(),
            managed: true,
            engine: engine_b(),
        })),
        engines_checked: engines.to_vec(),
        ..skipping(skipped)
    };
    let both = [checked_engine(), engine_b()];
    let b = engine_b().addr;
    for starts in [Starts::Removal, Starts::Sweep] {
        // The copy is in the last list only, or in the one before it only.
        for seen_last in [true, false] {
            for removed in [true, false] {
                let case = format!("{starts:?}, seen last {seen_last}, removed {removed}");
                let away = || scan(&both[..1], false, &[&b, "unix:///other"]);
                let mut lists = vec![scan(&both, false, &["unix:///other"])];
                lists.extend(if seen_last {
                    [away(), scan(&both, true, &["unix:///other"])]
                } else {
                    [scan(&both, true, &["unix:///other"]), away()]
                });
                // Two runs, of three lists each, that do not read its engine.
                lists.extend(std::iter::repeat_with(away).take(6));
                lists.push(scan(&both, removed, &["unix:///other"]));
                let (calls, there) = (AtomicUsize::new(0), Arc::new(AtomicBool::new(true)));
                let (listed, by_id) = (there.clone(), there.clone());
                let store = Arc::new(InMemorySweepStore::default());
                // The row is of another container, and stays.
                store.set_deployment("earnfm", "other", "g");
                let sweeper = HostCopySweeper::new(
                    Box::new(move |_| {
                        let n = calls.fetch_add(1, Ordering::SeqCst).min(lists.len() - 1);
                        let mut scan = lists[n].clone();
                        scan.copies.retain(|_| listed.load(Ordering::SeqCst));
                        Ok(scan)
                    }),
                    Box::new(|_, _, _, _| panic!("no row names the copy")),
                    Box::new(move |_, c| {
                        assert_eq!((&*c.container_id, &c.engine), ("late", &engine_b()));
                        by_id.store(false, Ordering::SeqCst);
                        Ok(())
                    }),
                    store.clone(),
                    Box::new(|_| SweepGate::Closed),
                    Box::new(|| "i".into()),
                )
                .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
                for run in 1..=3 {
                    assert_ne!(starts.run(&sweeper), Ok(true), "{case}, run {run}");
                }
                assert!(there.load(Ordering::SeqCst), "{case}");
                assert_eq!(starts.run(&sweeper), Ok(true), "{case}");
                assert_eq!(there.load(Ordering::SeqCst), !removed, "{case}");
                assert!(store.get_deployment("earnfm").unwrap().is_some(), "{case}");
                if let Some(rec) = store.get_sweep("i").unwrap() {
                    assert!(
                        rec.owed.is_empty() && rec.late.is_empty(),
                        "{case}: {rec:?}"
                    );
                    let names = vec!["earnfm".to_owned(); usize::from(removed)];
                    assert_eq!(rec.removed, names, "{case}");
                }
            }
        }
    }
}

/// The run that saw the late copy stops at its last list. What it saw stays.
#[test]
fn b10_a_late_copy_is_kept_when_the_last_list_fails() {
    let scan = |engines: &[EngineRef], there: bool, skipped: &[&str]| HostScan {
        copies: Vec::from_iter(there.then(|| HostCopy {
            slug: "earnfm".into(),
            container_id: "late".into(),
            managed: true,
            engine: engine_b(),
        })),
        engines_checked: engines.to_vec(),
        ..skipping(skipped)
    };
    let both = [checked_engine(), engine_b()];
    let b = engine_b().addr;
    for starts in [Starts::Removal, Starts::Sweep] {
        let mut lists = vec![
            Ok(scan(&both, false, &[])),
            Ok(scan(&both, true, &[])),
            Err("the list failed".to_owned()),
        ];
        // Two runs, of three lists each, that do not read its engine.
        lists.extend((0..6).map(|_| Ok(scan(&both[..1], false, &[&b]))));
        lists.push(Ok(scan(&both, false, &[])));
        let calls = AtomicUsize::new(0);
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                let n = calls.fetch_add(1, Ordering::SeqCst).min(lists.len() - 1);
                lists[n].clone()
            }),
            Box::new(|_, _, _, _| panic!("no row names the copy")),
            Box::new(|_, _| panic!("no list shows a copy to remove")),
            Arc::new(InMemorySweepStore::default()),
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
        for run in 1..=3 {
            assert_ne!(starts.run(&sweeper), Ok(true), "{starts:?}, run {run}");
        }
        assert_eq!(starts.run(&sweeper), Ok(true), "{starts:?}");
    }
}

/// A copy that came up during a run and went away by itself: its engine reads
/// clean, so nothing waits for it, and nobody says that the run removed it.
#[test]
fn b10_a_late_copy_that_goes_by_itself_is_not_called_removed() {
    let gone = HostScan {
        copies: Vec::new(),
        ..managed_scan()
    };
    let store = Arc::new(InMemorySweepStore::default());
    let sweeper = listing(&store, vec![gone.clone(), managed_scan(), gone]);
    // The service was not locked, so the next run looks at it again.
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(false));
    let rec = store.get_sweep("i").unwrap().unwrap();
    assert!(rec.owed.is_empty() && rec.removed.is_empty(), "{rec:?}");
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
    assert_eq!(sweeper.seen("i"), Vec::<String>::new());
}

fn skipping(names: &[&str]) -> HostScan {
    HostScan {
        skipped: names.iter().map(|n| (*n).to_owned()).collect(),
        ..HostScan::default()
    }
}

/// A socket that appears between the lists and cannot be read hides whatever
/// runs behind it. Without any socket there is nothing to look at.
#[test]
fn b10_a_socket_that_appears_unread_keeps_the_run_open() {
    let nothing = HostScan::default();
    // The lists for the locks, under the locks and at the end.
    for (last, done) in [
        (skipping(&["unix:///late.sock"]), false),
        (nothing.clone(), true),
    ] {
        for starts in [Starts::Removal, Starts::Sweep] {
            let store = Arc::new(InMemorySweepStore::default());
            let lists = vec![nothing.clone(), nothing.clone(), last.clone()];
            let answer = starts.run(&listing(&store, lists));
            assert_eq!(answer == Ok(true), done, "{starts:?} {last:?}: {answer:?}");
            if let Some(rec) = store.get_sweep("i").unwrap() {
                assert_eq!((rec.done, rec.skipped), (done, last.skipped.clone()));
            }
        }
    }
}

/// The skipped sockets are the ones of the last run that read something. A
/// run that read nothing only adds its own.
#[test]
fn b10_a_socket_read_later_is_no_longer_shown_as_skipped() {
    let store = Arc::new(InMemorySweepStore::default());
    let seen = |sweeper: &HostCopySweeper| sweeper.seen("i").join("\n");
    let blind = listing(&store, vec![skipping(&["unix:///gone", "unix:///read"])]);
    assert_eq!(Starts::Sweep.run(&blind), Ok(false));
    let blind = listing(&store, vec![skipping(&["unix:///stays"])]);
    assert_eq!(Starts::Sweep.run(&blind), Ok(false));
    for name in ["gone", "read", "stays"] {
        assert!(seen(&blind).contains(name), "{}", seen(&blind));
    }
    // One is read, one is no longer there, one is skipped again.
    let complete = listing(
        &store,
        vec![HostScan {
            engines_checked: vec![EngineRef {
                addr: "unix:///read".into(),
                ..checked_engine()
            }],
            ..skipping(&["unix:///stays"])
        }],
    );
    assert_eq!(Starts::Sweep.run(&complete), Ok(true));
    assert_eq!(seen(&complete), "skipped engine socket: unix:///stays");

    // A name another process added since stays.
    let record = |skipped: &[&str], unskipped: &[&str]| SweepRecord {
        install_id: "two".into(),
        unskipped: skipping(unskipped).skipped,
        skipped: skipping(skipped).skipped,
        ..SweepRecord::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(SWEEP_SCHEMA).unwrap();
    let sqlite = SqliteSweepStore::new(conn);
    sqlite.record_sweep(record(&["a", "theirs"], &[])).unwrap();
    sqlite.record_sweep(record(&["b"], &["a"])).unwrap();
    let rec = sqlite.get_sweep("two").unwrap().unwrap();
    assert_eq!(rec.skipped, ["b", "theirs"]);
}

/// A removal before the install hands on its work, not what it only saw.
#[test]
fn b10_a_removal_hands_on_no_copy_or_socket_it_only_saw() {
    let store = Arc::new(InMemorySweepStore::default());
    let mine = HostCopy {
        slug: "repocket".into(),
        container_id: "mine".into(),
        managed: false,
        engine: checked_engine(),
    };
    let scan = |copies: Vec<HostCopy>, skipped: &[&str]| HostScan {
        copies,
        engines_checked: vec![checked_engine()],
        ..skipping(skipped)
    };
    // A managed copy appears at the end, so its service stays late.
    let mut late = managed_scan().copies;
    late.push(mine.clone());
    let sweeper = listing(
        &store,
        vec![
            scan(vec![mine.clone()], &["unix:///s"]),
            scan(vec![mine], &["unix:///s"]),
            scan(late, &["unix:///s"]),
            scan(Vec::new(), &[]),
        ],
    );
    assert!(Starts::Removal.run(&sweeper).is_err());
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
    assert_eq!(sweeper.seen("i"), Vec::<String>::new());
}

/// The two ways to start a run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Starts {
    Removal,
    Sweep,
}

impl Starts {
    /// Whether the run says that everything is done.
    fn run(self, sweeper: &HostCopySweeper) -> Result<bool, String> {
        let ctx = Ctx::background();
        match self {
            Self::Removal => sweeper.remove_host_copies_now(&ctx).map(|_| true),
            Self::Sweep => sweeper.sweep_once(&ctx, "i").map(|r| r.done),
        }
    }
}

/// What the services do with the row of a container they have removed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Services {
    Work,
    Fail,
    Panic,
}

type Hook = Box<dyn Fn() + Send + Sync>;

/// One managed copy, and services that remove it before they fail.
struct OneCopy {
    there: AtomicBool,
    /// Its engine is gone, and another one is read.
    moved: AtomicBool,
    services: Mutex<Services>,
    store: Arc<InMemorySweepStore>,
}

impl OneCopy {
    /// `removing` runs when the copy is gone, `locking` before each wait for
    /// the service locks, `unlocked` after each release of them.
    fn new(removing: Hook, locking: Hook, unlocked: Hook) -> (Arc<Self>, HostCopySweeper) {
        let store = Arc::new(InMemorySweepStore::default());
        store.set_deployment("earnfm", "cid", "g");
        let world = Arc::new(Self {
            there: AtomicBool::new(true),
            moved: AtomicBool::new(false),
            services: Mutex::new(Services::Fail),
            store: store.clone(),
        });
        let (list, services) = (world.clone(), world.clone());
        let unlocked = Arc::new(unlocked);
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                let mut scan = managed_scan();
                if !list.there.load(Ordering::SeqCst) {
                    scan.copies.clear();
                }
                if list.moved.load(Ordering::SeqCst) {
                    scan.copies.clear();
                    scan.engines_checked = vec![engine_b()];
                }
                Ok(scan)
            }),
            Box::new(move |_, slug, _, _| {
                let how = *services.services.lock().unwrap();
                if services.there.swap(false, Ordering::SeqCst) {
                    removing();
                }
                match how {
                    Services::Work => services.store.remove_deployment(slug),
                    Services::Fail => return Err("the services failed".into()),
                    Services::Panic => panic!("the services panicked"),
                }
                Ok(())
            }),
            Box::new(|_, _| panic!("no copy is left to remove by ID")),
            store,
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(move |_, _| {
            locking();
            let unlocked = unlocked.clone();
            Ok(Box::new(move || unlocked()))
        }));
        (world, sweeper)
    }

    fn quiet() -> (Arc<Self>, HostCopySweeper) {
        Self::new(Box::new(|| {}), Box::new(|| {}), Box::new(|| {}))
    }

    fn services(&self, how: Services) {
        *self.services.lock().unwrap() = how;
    }

    fn row(&self) -> bool {
        self.store.get_deployment("earnfm").unwrap().is_some()
    }
}

/// The first run has removed the container when the second one starts, and
/// then fails to clear the row. The order is fixed: the first run goes on
/// once the second has its answer or waits for the service locks, and the
/// second gets those locks once the first has let go of them.
fn overlap(first: Starts, second: Starts) -> (Arc<OneCopy>, HostCopySweeper) {
    const LONG: Duration = Duration::from_secs(30);
    let (removed_tx, removed) = mpsc::channel::<()>();
    let (go_tx, go) = mpsc::channel::<()>();
    let (free_tx, free) = mpsc::channel::<()>();
    let (go, free) = (Mutex::new(go), Mutex::new(free));
    let (at_lock, locks) = (go_tx.clone(), AtomicUsize::new(0));
    let (world, sweeper) = OneCopy::new(
        Box::new(move || {
            removed_tx.send(()).unwrap();
            go.lock().unwrap().recv_timeout(LONG).unwrap();
        }),
        Box::new(move || {
            if locks.fetch_add(1, Ordering::SeqCst) == 1 {
                let _ = at_lock.send(());
                free.lock().unwrap().recv_timeout(LONG).unwrap();
            }
        }),
        Box::new(move || {
            let _ = free_tx.send(());
        }),
    );
    std::thread::scope(|s| {
        let one = s.spawn(|| first.run(&sweeper));
        removed.recv_timeout(LONG).unwrap();
        let two = s.spawn(|| {
            let answer = second.run(&sweeper);
            let _ = go_tx.send(());
            answer
        });
        let (one, two) = (one.join().unwrap(), two.join().unwrap());
        assert_ne!(one, Ok(true), "{first:?} failed to clear the row");
        assert_ne!(
            two,
            Ok(true),
            "{second:?} says done while the row {first:?} left is owed"
        );
        assert_eq!(two, Err(ERR_SWEEP_RUNNING.into()));
    });
    assert!(!world.there.load(Ordering::SeqCst) && world.row());
    (world, sweeper)
}

/// Two removals at once: the second never answers that all is done on what
/// it read before the first one failed, and the row is not forgotten.
#[test]
fn b10_two_removals_at_once_never_lose_the_row_of_a_removed_copy() {
    let (world, sweeper) = overlap(Starts::Removal, Starts::Removal);
    // Still failing, still not done.
    assert!(Starts::Removal.run(&sweeper).is_err());
    world.services(Services::Work);
    assert_eq!(Starts::Removal.run(&sweeper), Ok(true));
    assert!(!world.row());
}

fn the_next_sweep_clears_the_row(first: Starts, second: Starts) {
    let (world, sweeper) = overlap(first, second);
    world.services(Services::Work);
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
    assert!(!world.row(), "{first:?} then {second:?}");
    assert_eq!(Starts::Removal.run(&sweeper), Ok(true));
}

/// The same when a sweep starts during a removal.
#[test]
fn b10_a_sweep_during_a_removal_never_loses_the_row_of_a_removed_copy() {
    the_next_sweep_clears_the_row(Starts::Removal, Starts::Sweep);
}

/// And when a removal starts during a sweep.
#[test]
fn b10_a_removal_during_a_sweep_never_loses_the_row_of_a_removed_copy() {
    the_next_sweep_clears_the_row(Starts::Sweep, Starts::Removal);
}

/// A sweep that finished before says that it is open again while it owes the
/// row a removal left.
#[test]
fn b10_a_finished_sweep_is_not_done_while_it_owes_a_row_again() {
    let (world, sweeper) = OneCopy::quiet();
    let finished = SweepRecord {
        install_id: "i".into(),
        done: true,
        ..SweepRecord::default()
    };
    world.store.record_sweep(finished).unwrap();
    assert!(Starts::Removal.run(&sweeper).is_err());
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(false));
    world.services(Services::Work);
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
    assert!(!world.row());
}

/// A sweep that takes over the debt of a removal and does not settle it
/// leaves it to the next removal too, and one that settles it ends it there.
#[test]
fn b10_a_sweep_that_settles_nothing_leaves_the_debt_to_the_next_removal() {
    for settles in [Starts::Removal, Starts::Sweep] {
        let (world, sweeper) = OneCopy::quiet();
        assert!(Starts::Removal.run(&sweeper).is_err());
        assert_eq!(Starts::Sweep.run(&sweeper), Ok(false));
        assert!(Starts::Removal.run(&sweeper).is_err(), "the row is owed");
        world.services(Services::Work);
        assert_eq!(settles.run(&sweeper), Ok(true));
        assert!(!world.row());
        for next in [Starts::Removal, Starts::Sweep] {
            assert_eq!(next.run(&sweeper), Ok(true), "{settles:?} settled it");
        }
    }
}

/// What a sweep could not write to the store is owed to a removal as well.
#[test]
fn b10_a_removal_is_not_done_while_an_unwritten_sweep_owes_a_row() {
    let (world, sweeper) = OneCopy::quiet();
    world.store.set_fail_next_record(true);
    assert!(Starts::Sweep.run(&sweeper).is_err());
    assert!(Starts::Removal.run(&sweeper).is_err(), "the row is owed");
    world.services(Services::Work);
    assert_eq!(Starts::Removal.run(&sweeper), Ok(true));
    assert!(!world.row());
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
}

/// A run that panics gives its turn back and keeps the debt.
#[test]
fn b10_a_run_that_panics_blocks_no_later_run_and_keeps_its_debt() {
    for first in [Starts::Removal, Starts::Sweep] {
        let (world, sweeper) = OneCopy::quiet();
        world.services(Services::Panic);
        std::thread::scope(|s| {
            assert!(s.spawn(|| first.run(&sweeper)).join().is_err());
        });
        assert!(!world.there.load(Ordering::SeqCst) && world.row());
        world.services(Services::Work);
        assert_eq!(first.run(&sweeper), Ok(true));
        assert!(!world.row(), "{first:?}");
    }
}

/// Two services in one run: the one that fails keeps its own debt only.
#[test]
fn b10_two_services_in_one_run_are_judged_apart() {
    for starts in [Starts::Removal, Starts::Sweep] {
        let store = Arc::new(InMemorySweepStore::default());
        let copy = |slug: &str| HostCopy {
            slug: slug.into(),
            container_id: format!("{slug}-cid"),
            managed: true,
            engine: checked_engine(),
        };
        let slugs = ["earnfm", "repocket"];
        for slug in slugs {
            store.set_deployment(slug, &format!("{slug}-cid"), slug);
        }
        let copies = Arc::new(Mutex::new(slugs.map(copy).to_vec()));
        let failing = Arc::new(AtomicBool::new(true));
        let (listed, removed) = (copies.clone(), copies.clone());
        let (rows, fails) = (store.clone(), failing.clone());
        let sweeper = HostCopySweeper::new(
            Box::new(move |_| {
                Ok(HostScan {
                    copies: listed.lock().unwrap().clone(),
                    engines_checked: vec![checked_engine()],
                    skipped: Vec::new(),
                })
            }),
            Box::new(move |_, slug, _, generation| {
                assert_eq!(slug, generation, "the row of another service");
                removed.lock().unwrap().retain(|c| c.slug != slug);
                if slug == "earnfm" && fails.load(Ordering::SeqCst) {
                    return Err("the services failed".into());
                }
                rows.remove_deployment(slug);
                Ok(())
            }),
            Box::new(|_, _| panic!("no copy is left to remove by ID")),
            store.clone(),
            Box::new(|_| SweepGate::Closed),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
        let rows = || slugs.map(|slug| store.get_deployment(slug).unwrap().is_some());

        assert_ne!(starts.run(&sweeper), Ok(true));
        assert!(copies.lock().unwrap().is_empty());
        assert_eq!(rows(), [true, false], "{starts:?}");
        if starts == Starts::Sweep {
            let rec = store.get_sweep("i").unwrap().unwrap();
            let owed: Vec<_> = rec.owed.iter().map(|o| o.slug.as_str()).collect();
            assert_eq!(owed, ["earnfm"]);
        }
        failing.store(false, Ordering::SeqCst);
        assert_eq!(starts.run(&sweeper), Ok(true));
        assert_eq!(rows(), [false, false], "{starts:?}");
    }
}

/// A computer where no socket can be read: the record stays open and names
/// the sockets, and the watch stops listing after a while. Another install
/// starts it again, and work that is known is never given up.
#[test]
fn b10_the_watch_stops_listing_when_no_engine_can_ever_be_read() {
    let install = Arc::new(Mutex::new("i".to_owned()));
    let lists = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(InMemorySweepStore::default());
    let (named, count) = (install.clone(), lists.clone());
    let sweeper = HostCopySweeper::new(
        Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(HostScan {
                skipped: vec![checked_engine().addr],
                ..HostScan::default()
            })
        }),
        Box::new(|_, _, _, _| panic!("nothing to remove")),
        Box::new(|_, _| panic!("nothing to remove")),
        store.clone(),
        Box::new(|_| SweepGate::Closed),
        Box::new(move || named.lock().unwrap().clone()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
    let ctx = Ctx::background();
    // The runs the watch makes in this many minutes. A run lists three times.
    let runs = |minutes: usize| {
        let before = lists.load(Ordering::SeqCst);
        let mut left = minutes;
        sweeper.watch(&ctx, || {
            left -= 1;
            left > 0
        });
        (lists.load(Ordering::SeqCst) - before) / 3
    };

    assert_eq!(runs(30), 10, "tried for ten minutes, then left alone");
    let rec = store.get_sweep("i").unwrap().unwrap();
    assert!(!rec.done, "nothing was looked at: {rec:?}");
    assert_eq!(rec.skipped, [checked_engine().addr]);
    assert_eq!(
        sweeper.seen("i"),
        [format!("skipped engine socket: {}", checked_engine().addr)]
    );
    let error = sweeper.remove_host_copies_now(&ctx).unwrap_err();
    assert!(error.contains(&checked_engine().addr), "{error}");

    *install.lock().unwrap() = "next".into();
    assert_eq!(runs(30), 10, "another install is tried again");

    *install.lock().unwrap() = "owing".into();
    let owed = SweepOwed {
        slug: "earnfm".into(),
        engine: checked_engine(),
        generation: "g".into(),
    };
    store.owe_sweep("owing", &[owed]).unwrap();
    assert_eq!(runs(30), 30, "a row that is owed is tried every time");
}

/// An attempt of the watch that is refused, because a removal runs, tried
/// nothing: it neither counts as one that read no engine nor starts the count
/// again.
#[test]
fn b10_a_refused_attempt_does_not_change_the_count_of_the_watch() {
    let (holds, held) = mpsc::channel::<()>();
    let (go_tx, go) = mpsc::channel::<()>();
    let go = Mutex::new(go);
    let lists = Arc::new(AtomicUsize::new(0));
    let (count, block) = (lists.clone(), Arc::new(AtomicBool::new(false)));
    let blocks = block.clone();
    let sweeper = HostCopySweeper::new(
        Box::new(move |_| {
            if blocks.swap(false, Ordering::SeqCst) {
                holds.send(()).unwrap();
                go.lock().unwrap().recv().unwrap();
                return Err("the removal ends here".into());
            }
            count.fetch_add(1, Ordering::SeqCst);
            Ok(skipping(&["unix:///unread"]))
        }),
        Box::new(|_, _, _, _| panic!("nothing to remove")),
        Box::new(|_, _| panic!("nothing to remove")),
        Arc::new(InMemorySweepStore::default()),
        Box::new(|_| SweepGate::Closed),
        Box::new(|| "i".into()),
    )
    .with_hold(Box::new(|_, _| Ok(Box::new(|| {}))));
    std::thread::scope(|s| {
        let (mut minutes, mut removal) = (0, None);
        sweeper.watch(&Ctx::background(), || {
            minutes += 1;
            if minutes == 9 {
                // The tenth attempt meets a removal that has the turn.
                block.store(true, Ordering::SeqCst);
                let sweeper = &sweeper;
                removal = Some(s.spawn(move || sweeper.remove_host_copies_now(&Ctx::background())));
                held.recv().unwrap();
            } else if let Some(removal) = removal.take() {
                go_tx.send(()).unwrap();
                assert!(removal.join().unwrap().is_err());
            }
            minutes < 40
        });
    });
    // A run lists three times.
    assert_eq!(lists.load(Ordering::SeqCst), 3 * 10);
}

/// A row the sweep of the present install owes, in its record only, is owed to
/// a removal too: it is not done before the row is gone.
#[test]
fn b10_a_removal_is_not_done_while_the_record_of_the_sweep_owes_a_row() {
    let (world, sweeper) = OneCopy::quiet();
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(false));
    assert!(Starts::Removal.run(&sweeper).is_err(), "the row is owed");
    world.services(Services::Work);
    assert_eq!(Starts::Removal.run(&sweeper), Ok(true));
    assert!(!world.row());
    assert_eq!(Starts::Sweep.run(&sweeper), Ok(true));
    assert_eq!(Starts::Removal.run(&sweeper), Ok(true));
}

/// A row that a run has cleared is settled in the record of the sweep before
/// the run says so. No later run waits for the engine it was on, also when the
/// record could not be written at first.
#[test]
fn b10_a_cleared_row_stays_settled_when_its_engine_is_gone() {
    for clears in [Starts::Removal, Starts::Sweep] {
        for write_fails in [false, true] {
            for next in [Starts::Removal, Starts::Sweep] {
                let case = format!("{clears:?} clears, write fails {write_fails}, then {next:?}");
                let (world, sweeper) = OneCopy::quiet();
                assert_eq!(Starts::Sweep.run(&sweeper), Ok(false), "{case}");
                world.services(Services::Work);
                world.store.set_fail_next_record(write_fails);
                let answer = clears.run(&sweeper);
                assert_eq!(answer == Ok(true), !write_fails, "{case}: {answer:?}");
                assert!(!world.row(), "{case}");
                let owed = world.store.get_sweep("i").unwrap().unwrap().owed.len();
                assert_eq!(owed, usize::from(write_fails), "{case}");
                world.moved.store(true, Ordering::SeqCst);
                assert_eq!(next.run(&sweeper), Ok(true), "{case}");
                let rec = world.store.get_sweep("i").unwrap().unwrap();
                assert!(rec.owed.is_empty(), "{case}: {rec:?}");
            }
        }
    }
}

/// Work the sweep of one install could not write is owed to the sweep of the
/// next install. What it finished is not claimed by that one.
#[test]
fn b10_the_next_install_takes_over_the_unwritten_work_of_the_one_before() {
    let next = |sweeper: &HostCopySweeper| sweeper.sweep_once(&Ctx::background(), "next").unwrap();
    let (world, sweeper) = OneCopy::quiet();
    world.store.set_fail_next_record(true);
    assert!(Starts::Sweep.run(&sweeper).is_err());
    assert!(!next(&sweeper).done, "the row is owed");
    world.services(Services::Work);
    assert!(next(&sweeper).done && !world.row());

    let (world, sweeper) = OneCopy::quiet();
    world.services(Services::Work);
    world.store.set_fail_next_record(true);
    assert!(Starts::Sweep.run(&sweeper).is_err());
    assert!(!world.row());
    let rec = next(&sweeper);
    assert!(rec.done && rec.removed.is_empty(), "{rec:?}");
}

type Waits = Box<dyn Fn(&[String]) + Send + Sync>;
type Before = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// A database file with a row of `earnfm`, which install "i" owes on the
/// engine it was on.
fn owing_file() -> (tempfile::NamedTempFile, SweepOwed) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = rusqlite::Connection::open(file.path()).unwrap();
    db.execute_batch(SWEEP_SCHEMA).unwrap();
    let owed = SweepOwed {
        slug: "earnfm".into(),
        engine: checked_engine(),
        generation: "g".into(),
    };
    let store = SqliteSweepStore::new(db);
    store.owe_sweep("i", std::slice::from_ref(&owed)).unwrap();
    (file, owed)
}

fn open_store(file: &tempfile::NamedTempFile) -> Arc<SqliteSweepStore> {
    let db = rusqlite::Connection::open(file.path()).unwrap();
    Arc::new(SqliteSweepStore::new(db))
}

/// A sweeper that reads `engine` only, with no copy on it. `waits` runs while
/// it waits for the locks of the services it is given.
fn reading(
    file: &tempfile::NamedTempFile,
    store: Arc<dyn SweepStore>,
    engine: EngineRef,
    install: impl Fn() -> &'static str + Send + Sync + 'static,
    waits: Waits,
) -> HostCopySweeper {
    let db = Mutex::new(rusqlite::Connection::open(file.path()).unwrap());
    let (listed, desktop) = (engine.clone(), engine.addr.clone());
    HostCopySweeper::new(
        Box::new(move |_| {
            Ok(HostScan {
                engines_checked: vec![listed.clone()],
                ..HostScan::default()
            })
        }),
        Box::new(move |_, slug, on, generation| {
            assert_eq!(*on, engine);
            let sql = "DELETE FROM deployments WHERE slug=? AND generation=?";
            let db = db.lock().unwrap();
            assert_eq!(db.execute(sql, [slug, generation]).unwrap(), 1);
            Ok(())
        }),
        Box::new(|_, _| panic!("no copy is listed")),
        store,
        Box::new(|_| SweepGate::Closed),
        Box::new(move || install().into()),
    )
    .with_hold(Box::new(move |_, slugs| {
        waits(slugs);
        Ok(Box::new(|| {}))
    }))
    .with_engine_pin(
        Box::new(move || Ok(desktop.clone())),
        Box::new(str::to_owned),
    )
}

/// Calls `before` with the name of each call before it reaches the store.
struct Watched<S: SweepStore> {
    store: Arc<S>,
    before: Before,
}

impl<S: SweepStore> SweepStore for Watched<S> {
    fn record_sweep(&self, rec: SweepRecord) -> Result<(), String> {
        (self.before)("record")?;
        self.store.record_sweep(rec)
    }
    fn owe_sweep(&self, id: &str, owed: &[SweepOwed]) -> Result<(), String> {
        (self.before)("owe")?;
        self.store.owe_sweep(id, owed)
    }
    fn get_sweep(&self, id: &str) -> Result<Option<SweepRecord>, String> {
        (self.before)("read")?;
        self.store.get_sweep(id)
    }
    fn get_deployment(&self, slug: &str) -> Result<Option<DeploymentSnapshot>, String> {
        (self.before)("lookup")?;
        self.store.get_deployment(slug)
    }
}

/// Another sweeper settles the row while a run waits for the locks. The run
/// then goes on without it, and nobody waits for the old engine again.
#[test]
fn b10_a_waiting_run_never_brings_back_what_another_sweeper_settled() {
    let mut wrong = Vec::new();
    for waits in [Starts::Removal, Starts::Sweep] {
        for settles in [Starts::Removal, Starts::Sweep] {
            let (file, _) = owing_file();
            let other = reading(
                &file,
                open_store(&file),
                checked_engine(),
                || "i",
                Box::new(|_| {}),
            );
            let first = AtomicBool::new(true);
            let waiter = reading(
                &file,
                open_store(&file),
                engine_b(),
                || "i",
                Box::new(move |_| {
                    if first.swap(false, Ordering::SeqCst) {
                        assert_eq!(settles.run(&other), Ok(true));
                    }
                }),
            );
            let answer = waits.run(&waiter);
            let owed = open_store(&file).get_sweep("i").unwrap().unwrap().owed;
            let fresh = reading(
                &file,
                open_store(&file),
                engine_b(),
                || "i",
                Box::new(|_| {}),
            );
            let later = [&waiter, &fresh].map(|s| Starts::Removal.run(s));
            if answer != Ok(true) || !owed.is_empty() || later != [Ok(true), Ok(true)] {
                wrong.push(format!(
                    "{waits:?} waits, {settles:?} settles: {answer:?}, owed {owed:?}, then {later:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The same when the run kept the work in memory before: a removal that was
/// not done, and a sweep whose last write failed. Also once the install ended.
#[test]
fn b10_work_kept_in_memory_ends_when_another_sweeper_settles_it() {
    for keeps in [Starts::Removal, Starts::Sweep] {
        for (next, ended) in [
            (Starts::Removal, false),
            (Starts::Sweep, false),
            (Starts::Removal, true),
        ] {
            let (file, _) = owing_file();
            let over = Arc::new(AtomicBool::new(false));
            let gone = over.clone();
            let fails = AtomicBool::new(keeps == Starts::Sweep);
            let store = Arc::new(Watched {
                store: open_store(&file),
                before: Box::new(move |call| {
                    if call == "record" && fails.swap(false, Ordering::SeqCst) {
                        return Err("disk full".into());
                    }
                    Ok(())
                }),
            });
            let install = move || if gone.load(Ordering::SeqCst) { "" } else { "i" };
            let kept = reading(&file, store, engine_b(), install, Box::new(|_| {}));
            assert!(keeps.run(&kept).is_err());
            let other = reading(
                &file,
                open_store(&file),
                checked_engine(),
                || "i",
                Box::new(|_| {}),
            );
            assert_eq!(Starts::Sweep.run(&other), Ok(true));
            over.store(ended, Ordering::SeqCst);
            assert_eq!(
                next.run(&kept),
                Ok(true),
                "{keeps:?}, then {next:?}, ended {ended}"
            );
            let rec = open_store(&file).get_sweep("i").unwrap().unwrap();
            assert!(rec.owed.is_empty(), "{keeps:?}, then {next:?}: {rec:?}");
        }
    }
}

/// A row nobody settled waits for its own engine, whatever runs meanwhile.
#[test]
fn b10_a_row_that_is_still_owed_keeps_waiting_for_its_engine() {
    let (file, owed) = owing_file();
    for _ in 0..2 {
        let away = reading(
            &file,
            open_store(&file),
            engine_b(),
            || "i",
            Box::new(|_| {}),
        );
        for _ in 0..2 {
            assert!(Starts::Removal.run(&away).is_err());
            assert_eq!(Starts::Sweep.run(&away), Ok(false));
            let rec = open_store(&file).get_sweep("i").unwrap().unwrap();
            assert_eq!(rec.owed, std::slice::from_ref(&owed));
        }
    }
    let back = reading(
        &file,
        open_store(&file),
        checked_engine(),
        || "i",
        Box::new(|_| {}),
    );
    assert_eq!(Starts::Removal.run(&back), Ok(true));
    let store = open_store(&file);
    assert!(store.get_deployment("earnfm").unwrap().is_none());
    assert!(store.get_sweep("i").unwrap().unwrap().owed.is_empty());
}

/// Work of other services that is recorded while a run waits for its locks is
/// left to the next run, which locks those services too. The run neither says
/// that all is done nor brings that work back when it is settled meanwhile.
#[test]
fn b10_work_of_a_service_that_is_not_locked_waits_for_the_next_run() {
    for starts in [Starts::Removal, Starts::Sweep] {
        for settled_meanwhile in [false, true] {
            let case = format!("{starts:?}, settled meanwhile {settled_meanwhile}");
            let (file, earnfm) = owing_file();
            rusqlite::Connection::open(file.path())
                .unwrap()
                .execute_batch("INSERT INTO deployments VALUES('repocket','cid-2','g2');")
                .unwrap();
            let new = SweepRecord {
                install_id: "i".into(),
                owed: vec![SweepOwed {
                    slug: "repocket".into(),
                    generation: "g2".into(),
                    ..earnfm
                }],
                late: vec!["pawns".into()],
                ..SweepRecord::default()
            };
            let (writer, appears) = (open_store(&file), new.clone());
            let locks = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
            let locked = locks.clone();
            let (settler, ends) = (open_store(&file), new.clone());
            let looked = AtomicBool::new(!settled_meanwhile);
            let store = Arc::new(Watched {
                store: open_store(&file),
                before: Box::new(move |call| {
                    if call == "lookup" && !looked.swap(true, Ordering::SeqCst) {
                        settler.record_sweep(SweepRecord {
                            install_id: "i".into(),
                            settled: ends.owed.clone(),
                            cleared: ends.late.clone(),
                            ..SweepRecord::default()
                        })?;
                    }
                    Ok(())
                }),
            });
            let sweeper = reading(
                &file,
                store,
                checked_engine(),
                || "i",
                Box::new(move |slugs| {
                    let mut locked = locked.lock().unwrap();
                    if locked.is_empty() {
                        writer.record_sweep(appears.clone()).unwrap();
                    }
                    locked.push(slugs.to_vec());
                }),
            );
            let answer = starts.run(&sweeper);
            let store = open_store(&file);
            let rec = store.get_sweep("i").unwrap().unwrap();
            assert!(store.get_deployment("repocket").unwrap().is_some());
            if settled_meanwhile {
                assert!(
                    rec.owed.is_empty() && rec.late.is_empty(),
                    "{case}: {rec:?}"
                );
                continue;
            }
            assert_ne!(answer, Ok(true), "{case}");
            assert_eq!((&rec.owed, &rec.late), (&new.owed, &new.late), "{case}");
            assert_eq!(starts.run(&sweeper), Ok(true), "{case}");
            assert!(store.get_deployment("repocket").unwrap().is_none());
            assert_eq!(
                *locks.lock().unwrap(),
                [vec!["earnfm"], vec!["pawns", "repocket"]],
                "{case}"
            );
        }
    }
}

/// When the record cannot be read again under the locks, the run ends before
/// any removal and the next one still has all the work.
#[test]
fn b10_a_failed_second_read_removes_nothing_and_loses_nothing() {
    for starts in [Starts::Removal, Starts::Sweep] {
        let (file, owed) = owing_file();
        let reads = AtomicUsize::new(0);
        let store = Arc::new(Watched {
            store: open_store(&file),
            before: Box::new(move |call| {
                if call == "read" && reads.fetch_add(1, Ordering::SeqCst) == 1 {
                    return Err("database is locked".into());
                }
                Ok(())
            }),
        });
        let sweeper = reading(&file, store, checked_engine(), || "i", Box::new(|_| {}));
        assert_eq!(
            starts.run(&sweeper),
            Err("database is locked".into()),
            "{starts:?}"
        );
        let store = open_store(&file);
        assert!(store.get_deployment("earnfm").unwrap().is_some());
        assert_eq!(store.get_sweep("i").unwrap().unwrap().owed, [owed]);
        assert_eq!(starts.run(&sweeper), Ok(true), "{starts:?}");
        assert!(store.get_deployment("earnfm").unwrap().is_none());
    }
}

/// The install can end while the row of a copy is looked up, or while its
/// debt is written. The copy then stays, and so does the work. A removal
/// without an install has no such end.
fn the_install_ends_during(call: &'static str) {
    for starts in [Starts::Sweep, Starts::Removal] {
        let rows = Arc::new(InMemorySweepStore::default());
        let late = SweepRecord {
            install_id: "i".into(),
            late: vec!["earnfm".into()],
            ..SweepRecord::default()
        };
        rows.record_sweep(late).unwrap();
        let over = Arc::new(AtomicBool::new(false));
        let removed = Arc::new(AtomicUsize::new(0));
        let held = Arc::new(AtomicBool::new(false));
        let (ends, gate, ids) = (over.clone(), over.clone(), removed.clone());
        let (locks, cleared, appears) = (held.clone(), rows.clone(), rows.clone());
        let lookups = AtomicUsize::new(0);
        let store = Arc::new(Watched {
            store: rows.clone(),
            before: Box::new(move |now| {
                let second = now == "lookup" && lookups.fetch_add(1, Ordering::SeqCst) == 1;
                if second && call == "owe" {
                    // Only now does a row name the copy.
                    appears.set_deployment("earnfm", "cid", "g");
                }
                if now == call && (second || call == "owe") {
                    ends.store(true, Ordering::SeqCst);
                }
                Ok(())
            }),
        });
        let sweeper = HostCopySweeper::new(
            Box::new(|_| Ok(managed_scan())),
            Box::new(move |_, slug, _, _| {
                cleared.remove_deployment(slug);
                Ok(())
            }),
            Box::new(move |_, _| {
                ids.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            store,
            Box::new(move |_| {
                if gate.load(Ordering::SeqCst) {
                    SweepGate::Over
                } else {
                    SweepGate::Closed
                }
            }),
            Box::new(|| "i".into()),
        )
        .with_hold(Box::new(move |_, _| {
            assert!(!locks.swap(true, Ordering::SeqCst));
            let locks = locks.clone();
            Ok(Box::new(move || locks.store(false, Ordering::SeqCst)))
        }));
        let answer = starts.run(&sweeper);
        let removed = removed.load(Ordering::SeqCst);
        assert!(!held.load(Ordering::SeqCst));
        if starts == Starts::Removal {
            assert_eq!((answer, removed), (Ok(true), 1));
            continue;
        }
        assert_eq!((answer, removed), (Err(ERR_SWEEP_INSTALL_GONE.into()), 0));
        assert!(over.load(Ordering::SeqCst));
        let rec = rows.get_sweep("i").unwrap().unwrap();
        assert!(!rec.done);
        assert_eq!(rec.late, ["earnfm"]);
        assert_eq!(rec.owed.len(), usize::from(call == "owe"));
    }
}

#[test]
fn b10_no_copy_goes_by_id_when_the_install_ends_during_the_lookup() {
    the_install_ends_during("lookup");
}

#[test]
fn b10_no_copy_goes_by_id_when_the_install_ends_during_the_write_of_its_debt() {
    the_install_ends_during("owe");
}

/// The engine that removed the copies is the one that installs, also when
/// another one is registered while the removal runs.
#[test]
fn r12_removal_and_install_use_the_same_engine() {
    let ctx = Ctx::background();
    let first = Arc::new(FakeEngine::new(InstanceId::DEFAULT, "linux"));
    let second = Arc::new(FakeEngine::new(InstanceId::DEFAULT, "linux"));
    let bindings =
        Arc::new(SecureVmBindings::new("linux", "en").with_default_engine(first.clone()));
    let (table, replacement) = (bindings.clone(), second.clone());
    *first.during_copies.lock().unwrap() = Some(Box::new(move || {
        table.register_engine(InstanceId::DEFAULT, replacement);
    }));
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap(),
        ["earnfm"]
    );
    let installs = |e: &FakeEngine| e.installs.load(Ordering::SeqCst);
    assert_eq!((installs(&first), installs(&second)), (1, 0));
    // The next call goes to the engine registered now.
    bindings.secure_vm_remove_host_copies(&ctx).unwrap();
    assert_eq!((installs(&first), installs(&second)), (1, 1));
}
