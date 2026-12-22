//! Go `9aeb83bc` parity tests for Secure VM app bindings (DESKTOP.md rows R01–R12)
//! and Blocker 10 host-copy sweep safety (row R21).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, ProgressFn, SecureVmBindings, SecureVmEngine,
    SecureVmStatus, guest_layers, lock_reason,
};
use cashpilot_desktop_app::securevm_sweep::{
    ERR_SWEEP_INSTALL_GONE, EngineRef, GateState, HostCopy, HostCopySweeper, HostScan,
    InMemorySweepStore, PHASE_INSTALLING, PHASE_READY, PHASE_REMOVING, SWEEP_TIMEOUT,
    SqliteSweepStore, SweepGate, SweepOwed, SweepRecord, SweepStore, read_sweep_gate,
    sweep_install,
};
use cashpilot_securevm_core::types::{FENCE_HELD, NET_CONNECTED, Proof, RemoveResult, UndoPlan};
use cashpilot_securevm_core::{Ctx, FakeClock, GoTime, InstanceId};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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
    let deadlines = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let releases = Arc::new(AtomicUsize::new(0));
    let (seen, freed) = (deadlines.clone(), releases.clone());
    let lists = AtomicUsize::new(0);
    let sweeper = HostCopySweeper::new(
        Box::new(move |ctx| {
            let left = ctx.remaining().ok_or("no deadline: this list never ends")?;
            assert!(left <= SWEEP_TIMEOUT && left > SWEEP_TIMEOUT - Duration::from_secs(30));
            if lists.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                return Ok(HostScan::default());
            }
            // The list under the locks runs into the deadline.
            seen.lock().unwrap().push(Instant::now() + left);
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
        std::thread::sleep(Duration::from_millis(20));
        waits < 2
    });
    let deadlines = deadlines.lock().unwrap();
    assert_eq!(deadlines.len(), 2);
    assert!(deadlines[1] - deadlines[0] >= Duration::from_millis(15));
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
