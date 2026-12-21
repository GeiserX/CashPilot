//! Go `9aeb83bc` parity tests for Secure VM app bindings (DESKTOP.md rows R01–R12)
//! and Blocker 10 host-copy sweep safety (row R21).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, ProgressFn, SecureVmBindings, SecureVmEngine,
    SecureVmStatus, guest_layers, lock_reason,
};
use cashpilot_desktop_app::securevm_sweep::{
    ERR_SWEEP_INSTALL_GONE, EngineRef, GateState, HostCopy, HostCopySweeper, HostScan,
    InMemorySweepStore, PHASE_INSTALLING, PHASE_READY, PHASE_REMOVING, SqliteSweepStore, SweepGate,
    SweepRecord, SweepStore, read_sweep_gate, sweep_install,
};
use cashpilot_securevm_core::types::{FENCE_HELD, NET_CONNECTED, Proof, RemoveResult, UndoPlan};
use cashpilot_securevm_core::{Ctx, FakeClock, GoTime, InstanceId};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct FakeEngine {
    id: InstanceId,
    platform: String,
    place_err: Mutex<Option<PlaceError>>,
    undo_res: Mutex<(RemoveResult, Result<(), String>)>,
    media_calls: Mutex<Vec<(String, String, String)>>,
    started: AtomicUsize,
    stopped: AtomicUsize,
    opened: Mutex<Vec<String>>,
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
        progress("creating", 0.5);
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
        Ok(vec!["earnfm".into()])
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
        Box::new(|| Ok("unix:///new.sock".into())),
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
