//! Go `9aeb83bc` parity tests for Secure VM app bindings (DESKTOP.md rows R01–R12)
//! and the Secure VM host-copy sweep job (row R21).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, ProgressFn, SecureVmBindings, SecureVmEngine,
    SecureVmStatus, guest_layers, lock_reason,
};
use cashpilot_desktop_app::securevm_sweep::{
    ERR_SWEEP_INSTALL_GONE, EngineRef, GateState, HostCopy, HostCopySweeper, HostScan,
    InMemorySweepStore, PHASE_INSTALLING, PHASE_READY, PHASE_REMOVING, SweepGate, SweepStore,
    read_sweep_gate, sweep_install,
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

    // R01: SecureVMStatus
    let st = bindings.secure_vm_status(&ctx);
    assert_eq!(st.network, NET_CONNECTED);
    assert_eq!(st.fence, FENCE_HELD);
    // Exact Go JSON shape check (camelCase, fraction -1).
    let raw = serde_json::to_string(&st).unwrap();
    assert!(raw.contains(r#""noScreen":false"#));
    assert!(raw.contains(r#""fraction":-1.0"#));

    // R02: SecureVMPickISO
    assert_eq!(bindings.secure_vm_pick_iso().unwrap(), r"C:\ISO\Win11.iso");

    // R03: SecureVMSetMedia
    let k = ["AAAAA", "BBBBB", "CCCCC", "DDDDD", "EEEEE"].join("-");
    bindings
        .secure_vm_set_media(&ctx, r"C:\ISO\Win11.iso", "pro", &k)
        .unwrap();
    assert_eq!(engine.media_calls.lock().unwrap().len(), 1);

    // R04: SecureVMInstall emits progress
    bindings.secure_vm_install(&ctx).unwrap();
    assert_eq!(progress_events.lock().unwrap().len(), 2);

    // R05: SecureVMVerify
    assert!(bindings.secure_vm_verify(&ctx).unwrap().green);

    // R06: SecureVMUndo suppresses error when Removed+Kept+Left > 0 (Go app_securevm.go:137-140)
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

    // When all three slices are empty, error propagates.
    *engine.undo_res.lock().unwrap() = (RemoveResult::default(), Err("refused".into()));
    assert_eq!(bindings.secure_vm_undo(&ctx).unwrap_err(), "refused");

    // R07: SecureVMPlace — invalid where rejected with exact Go message.
    assert_eq!(
        bindings
            .secure_vm_place(&ctx, "earnfm", "cloud")
            .unwrap_err(),
        r#"where must be "vm" or "host""#
    );

    // Placing into VM stops host copy first.
    bindings.secure_vm_place(&ctx, "earnfm", "vm").unwrap();
    assert_eq!(*host_ctrl.stops.lock().unwrap(), vec!["earnfm"]);
    assert!(host_ctrl.starts.lock().unwrap().is_empty());

    // Placing back to host starts host copy after.
    bindings.secure_vm_place(&ctx, "earnfm", "host").unwrap();
    assert_eq!(*host_ctrl.starts.lock().unwrap(), vec!["earnfm"]);

    // Failed placement into VM restarts host copy when NOT MayStillRun.
    *engine.place_err.lock().unwrap() = Some(PlaceError::Other("failed early".into()));
    assert!(bindings.secure_vm_place(&ctx, "earnfm", "vm").is_err());
    assert_eq!(host_ctrl.starts.lock().unwrap().len(), 2);

    // Failed placement with MayStillRun keeps host copy STOPPED!
    *engine.place_err.lock().unwrap() = Some(PlaceError::MayStillRun("timed out".into()));
    assert!(bindings.secure_vm_place(&ctx, "earnfm", "vm").is_err());
    assert_eq!(host_ctrl.starts.lock().unwrap().len(), 2);
    *engine.place_err.lock().unwrap() = None;

    // R08: SecureVMUndoPlan
    let plan = bindings.secure_vm_undo_plan(&ctx).unwrap();
    assert_eq!(plan.earners, vec!["earnfm"]);

    // R09: SecureVMOpenScreen
    bindings.secure_vm_open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*engine.opened.lock().unwrap(), vec!["earnfm"]);

    // R10 & R11: Start / Stop
    bindings.secure_vm_start(&ctx).unwrap();
    bindings.secure_vm_stop(&ctx).unwrap();
    assert_eq!(engine.started.load(Ordering::SeqCst), 1);
    assert_eq!(engine.stopped.load(Ordering::SeqCst), 1);

    // R12: RemoveHostCopies
    assert_eq!(
        bindings.secure_vm_remove_host_copies(&ctx).unwrap(),
        vec!["earnfm"]
    );

    // Lock reason & layers parity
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
    // Gate rules match securevm_sweep.go:214-237.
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

    // Sweeper removes managed copies, leaves unmanaged copies in `others`, and records owed on error.
    let store = Arc::new(InMemorySweepStore::default());
    store.set_deployment("earnfm", "gen-1");
    let removed_slugs = Arc::new(Mutex::new(Vec::<String>::new()));
    let rs_c = removed_slugs.clone();

    let gate_state = Arc::new(Mutex::new(GateState {
        closed: true,
        owned: true,
        install_id: "inst-1".into(),
        phase: PHASE_INSTALLING.into(),
    }));
    let gs_c1 = gate_state.clone();
    let gs_c2 = gate_state.clone();

    let sweeper = HostCopySweeper::new(
        Box::new(|_| {
            Ok(HostScan {
                copies: vec![
                    HostCopy {
                        slug: "earnfm".into(),
                        container_id: "c1".into(),
                        managed: true,
                        engine: EngineRef {
                            addr: "unix:///var/run/docker.sock".into(),
                            ..EngineRef::default()
                        },
                    },
                    HostCopy {
                        slug: "repocket".into(),
                        container_id: "c2".into(),
                        managed: false,
                        engine: EngineRef::default(),
                    },
                ],
                engines_checked: Vec::new(),
            })
        }),
        Box::new(move |_, slug, _, generation| {
            assert_eq!(generation, "gen-1");
            rs_c.lock().unwrap().push(slug.to_owned());
            Ok(())
        }),
        Box::new(|_, _| Ok(())),
        store.clone(),
        Box::new(move |id| read_sweep_gate(&gs_c1.lock().unwrap(), id)),
        Box::new(move || sweep_install(&gs_c2.lock().unwrap())),
    )
    .with_clock(Box::new(FakeClock::at(
        GoTime::parse("2023-11-14T22:13:20Z").unwrap().0.unwrap(),
    )));

    let ctx = Ctx::background();
    let rec = sweeper.sweep_once(&ctx, "inst-1").unwrap();
    assert!(rec.done);
    assert_eq!(rec.removed, vec!["earnfm"]);
    assert_eq!(rec.others, vec!["repocket"]);
    assert_eq!(*removed_slugs.lock().unwrap(), vec!["earnfm"]);
    assert_eq!(
        sweeper.seen("inst-1"),
        vec![
            "removed host copy: earnfm",
            "other host copy left: repocket"
        ]
    );

    // Second run is a no-op once done and nothing owed.
    let _ = sweeper.sweep_once(&ctx, "inst-1").unwrap();
    assert_eq!(removed_slugs.lock().unwrap().len(), 1);

    // Gate over refuses sweep with ERR_SWEEP_INSTALL_GONE.
    gate_state.lock().unwrap().phase = PHASE_REMOVING.into();
    assert_eq!(
        sweeper.sweep_once(&ctx, "inst-2").unwrap_err(),
        ERR_SWEEP_INSTALL_GONE
    );
    assert!(store.get_sweep("inst-1").unwrap().unwrap().done);
}
