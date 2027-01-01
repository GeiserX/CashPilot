//! Parity tests for `securevm-linux` (R01, R07, R08, R09, R12) against Go
//! `internal/linuxvm` at `9aeb83bc`.

use cashpilot_desktop_app::securevm::{Placement, SecureVmBindings, SecureVmEngine};
use cashpilot_desktop_app::securevm_sweep::{
    EngineRef, GateState, HostCopy, HostCopySweeper, HostScan, InMemorySweepStore, PHASE_READY,
    read_sweep_gate,
};
use cashpilot_securevm_core::{Ctx, InstanceId};
use cashpilot_securevm_linux::{
    ALLOW_SLUGS, LinuxAppSpec, LinuxVmEngine, LinuxVmNames, PowerVerb, allow_image, is_allowed,
    repository,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[test]
fn allowlist_repository_and_names_match_go() {
    assert_eq!(ALLOW_SLUGS.len(), 2);
    assert!(is_allowed("packetstream"));
    assert!(!is_allowed("traffmonetizer"));
    assert!(!is_allowed("proxybase"));
    assert_eq!(allow_image("packetstream"), Some("packetstream/psclient"));
    assert_eq!(
        repository("docker.io/packetstream/psclient:latest"),
        "packetstream/psclient"
    );
    assert_eq!(
        repository("ghcr.io/ProxyBaseOrg/peer-cli@sha256:abcd"),
        "ghcr.io/proxybaseorg/peer-cli"
    );

    let def = LinuxVmNames::for_instance(&InstanceId::DEFAULT);
    assert_eq!(def.vm, "CashPilot-VM");
    assert_eq!(
        def.install_file.to_string_lossy(),
        "/var/lib/cashpilot-vm-desktop/install.json"
    );
    let second = LinuxVmNames::for_instance(&InstanceId::parse("box-2").unwrap());
    assert_eq!(second.vm, "CashPilot-VM-box-2");
    assert_eq!(
        second.install_file.to_string_lossy(),
        "/var/lib/cashpilot-vm-desktop-box-2/install.json"
    );
    assert_ne!(def.state_dir, second.state_dir);
}

#[test]
fn linux_engine_status_place_refusal_undo_plan_and_remove_host_copies() {
    let ctx = Ctx::background();
    let has_host_copy = Arc::new(Mutex::new(true));
    let hhc1 = has_host_copy.clone();
    let hhc2 = has_host_copy.clone();

    let store = Arc::new(InMemorySweepStore::default());
    let sweeper = Arc::new(
        HostCopySweeper::new(
            Box::new(move |_| {
                let copies = if *hhc1.lock().unwrap() {
                    vec![HostCopy {
                        slug: "packetstream".into(),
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
            Box::new(move |_, _| {
                *hhc2.lock().unwrap() = false;
                Ok(())
            }),
            store,
            Box::new(|id| {
                read_sweep_gate(
                    &GateState {
                        closed: true,
                        owned: true,
                        install_id: id.into(),
                        phase: PHASE_READY.into(),
                    },
                    id,
                )
            }),
            Box::new(|| "inst-1".into()),
        )
        .with_hold(Box::new(|_, _| Ok(Box::new(|| {})))),
    );

    let hhc3 = has_host_copy.clone();
    let engine = LinuxVmEngine::new(
        InstanceId::DEFAULT,
        Box::new(move |_| {
            let copies = if *hhc3.lock().unwrap() {
                vec![HostCopy {
                    slug: "packetstream".into(),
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
        Box::new(|| {
            vec![LinuxAppSpec {
                slug: "packetstream".into(),
                name: "PacketStream".into(),
                on_host: true,
                terms: None,
                placement_record: String::new(),
            }]
        }),
    )
    .with_sweeper(sweeper)
    .with_hooks(
        Box::new(|_, _| Ok(())),
        Box::new(|_, _| Ok(cashpilot_securevm_core::types::Proof::default())),
        Box::new(|_, _| {
            (
                cashpilot_securevm_core::types::RemoveResult::default(),
                Ok(()),
            )
        }),
        Box::new(|_| {
            Ok(cashpilot_securevm_core::types::UndoPlan {
                earners_unread: false,
                earners: vec!["packetstream".into()],
                kept: vec!["settings: kept".into()],
            })
        }),
        Box::new(|_, _, _, _| Ok(())),
    );

    // R01: NoScreen is true and remove_host_copies is offered while host copy exists.
    let st = engine.status(&ctx);
    assert_eq!(st.platform, "linux");
    assert!(st.no_screen);
    assert!(st.remove_host_copies);

    // R07: Place into VM refused while host copy exists.
    assert!(
        engine
            .place(&ctx, "packetstream", Placement::Vm, &|_, _| {})
            .is_err()
    );

    // R12: RemoveHostCopies removes the managed host copy.
    assert_eq!(
        engine.remove_host_copies(&ctx).unwrap(),
        vec!["packetstream"]
    );
    assert!(!engine.status(&ctx).remove_host_copies);

    // Now Place into VM succeeds.
    engine
        .place(&ctx, "packetstream", Placement::Vm, &|_, _| {})
        .unwrap();

    // R08: UndoPlan returns preview.
    let up = engine.undo_plan(&ctx).unwrap();
    assert_eq!(up.earners, vec!["PacketStream"]);

    // R09: OpenScreen refused because Linux VM has no screen.
    assert!(engine.open_screen(&ctx, "packetstream").is_err());
}

fn checked_engine() -> EngineRef {
    EngineRef {
        addr: "unix:///var/run/docker.sock".into(),
        engine_id: "docker".into(),
        ..Default::default()
    }
}

fn empty_engine() -> LinuxVmEngine {
    LinuxVmEngine::new(
        InstanceId::DEFAULT,
        Box::new(|_| Ok(HostScan::default())),
        Box::new(Vec::new),
    )
}

/// Go `engine.go:846-867`: Start and Stop run the wrapper's verb under the
/// busy guard and report its failure.
#[test]
fn start_and_stop_run_the_wrapper_and_report_its_failure() {
    let ctx = Ctx::background();
    let verbs = Arc::new(Mutex::new(Vec::new()));
    let fail = Arc::new(AtomicBool::new(false));
    let cell: Arc<OnceLock<Arc<LinuxVmEngine>>> = Arc::default();
    let (v, f, c) = (verbs.clone(), fail.clone(), cell.clone());
    let engine = Arc::new(empty_engine().with_power(Box::new(move |ctx, verb| {
        let engine = c.get().unwrap();
        assert_eq!(engine.status(ctx).busy, verb.as_str());
        assert!(engine.start(ctx).is_err(), "one action at a time");
        v.lock().unwrap().push(verb);
        if f.load(Ordering::SeqCst) {
            return Err("the wrapper ended with 1".into());
        }
        Ok(())
    })));
    assert!(cell.set(engine.clone()).is_ok());

    engine.start(&ctx).unwrap();
    engine.stop(&ctx).unwrap();
    assert_eq!(*verbs.lock().unwrap(), [PowerVerb::Start, PowerVerb::Stop]);

    fail.store(true, Ordering::SeqCst);
    assert_eq!(engine.stop(&ctx).unwrap_err(), "the wrapper ended with 1");
    let st = engine.status(&ctx);
    assert_eq!(st.last_error, "the wrapper ended with 1");
    assert_eq!(st.busy, "");

    let ended = Ctx::background();
    ended.cancel();
    assert_eq!(engine.start(&ended).unwrap_err(), "context canceled");
    assert_eq!(verbs.lock().unwrap().len(), 3);

    let without = empty_engine();
    assert!(without.start(&ctx).is_err());
    assert!(without.stop(&ctx).is_err());
}

/// Go `securevm_sweep.go:887`: the Linux Install blocked by a host copy runs
/// again once the copy is gone, after the sweep gave its locks back.
#[test]
fn removing_the_host_copies_runs_install_once_the_locks_are_free() {
    let present = Arc::new(AtomicBool::new(true));
    let locked = Arc::new(AtomicBool::new(false));
    let installs = Arc::new(AtomicUsize::new(0));
    let (listed, gone) = (present.clone(), present.clone());
    let (lock, lock_seen, count) = (locked.clone(), locked.clone(), installs.clone());
    let sweeper = HostCopySweeper::new(
        Box::new(move |_| {
            let mut scan = HostScan {
                engines_checked: vec![checked_engine()],
                ..HostScan::default()
            };
            if listed.load(Ordering::SeqCst) {
                scan.copies.push(HostCopy {
                    slug: "packetstream".into(),
                    container_id: "cid-1".into(),
                    managed: true,
                    engine: checked_engine(),
                });
            }
            Ok(scan)
        }),
        Box::new(|_, _, _, _| Ok(())),
        Box::new(move |_, _| {
            gone.store(false, Ordering::SeqCst);
            Ok(())
        }),
        Arc::new(InMemorySweepStore::default()),
        Box::new(|_| panic!("the page's offer runs before any install")),
        Box::new(String::new),
    )
    .with_hold(Box::new(move |_, _| {
        lock.store(true, Ordering::SeqCst);
        let lock = lock.clone();
        Ok(Box::new(move || lock.store(false, Ordering::SeqCst)))
    }));
    let engine = empty_engine().with_sweeper(Arc::new(sweeper)).with_hooks(
        Box::new(move |_, _| {
            assert!(!lock_seen.load(Ordering::SeqCst), "a service lock is held");
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
        Box::new(|_, _| Err("unused".into())),
        Box::new(|_, _| (Default::default(), Err("unused".into()))),
        Box::new(|_| Err("unused".into())),
        Box::new(|_, _, _, _| Ok(())),
    );
    let bindings = SecureVmBindings::new("linux", "en").with_default_engine(Arc::new(engine));
    assert_eq!(
        bindings
            .secure_vm_remove_host_copies(&Ctx::background())
            .unwrap(),
        ["packetstream"]
    );
    assert!(!present.load(Ordering::SeqCst));
    assert_eq!(installs.load(Ordering::SeqCst), 1);
}

/// While an action runs, the status shows the step it reported last, and the
/// caller gets the same report. After it the status shows no step.
#[test]
fn the_status_shows_the_progress_of_every_action() {
    let cell: Arc<OnceLock<Arc<LinuxVmEngine>>> = Arc::default();
    let shown = Arc::new(Mutex::new(Vec::<(String, String, f64)>::new()));
    let (c, s) = (cell.clone(), shown.clone());
    let look = Arc::new(move |ctx: &Ctx| {
        let st = c.get().unwrap().status(ctx);
        s.lock().unwrap().push((st.busy, st.step, st.fraction));
    });
    let (install, verify, undo, place) = (look.clone(), look.clone(), look.clone(), look);
    let engine = Arc::new(empty_engine().with_hooks(
        Box::new(move |ctx, progress| {
            progress("creating", 0.5);
            install(ctx);
            Ok(())
        }),
        Box::new(move |ctx, progress| {
            progress("proving", 0.25);
            verify(ctx);
            Err("red".into())
        }),
        Box::new(move |ctx, progress| {
            progress("removing", 0.75);
            undo(ctx);
            (Default::default(), Ok(()))
        }),
        Box::new(|_| Err("unused".into())),
        Box::new(move |ctx, _, _, progress| {
            progress("placing", 1.0);
            place(ctx);
            Ok(())
        }),
    ));
    assert!(cell.set(engine.clone()).is_ok());

    let ctx = Ctx::background();
    let reports = Mutex::new(Vec::new());
    let sink =
        |step: &str, fraction: f64| reports.lock().unwrap().push((step.to_owned(), fraction));
    let idle = || {
        let st = engine.status(&ctx);
        assert_eq!(
            (st.busy.as_str(), st.step.as_str(), st.fraction),
            ("", "", -1.0)
        );
    };
    engine.install(&ctx, &sink).unwrap();
    idle();
    engine.verify(&ctx, &sink).unwrap_err();
    idle();
    engine.undo(&ctx, &sink).1.unwrap();
    idle();
    engine
        .place(&ctx, "packetstream", Placement::Vm, &sink)
        .unwrap();
    idle();

    let want = [
        ("install", "creating", 0.5),
        ("verify", "proving", 0.25),
        ("undo", "removing", 0.75),
        ("place", "placing", 1.0),
    ];
    assert_eq!(
        *shown.lock().unwrap(),
        want.map(|(busy, step, f)| (busy.to_owned(), step.to_owned(), f))
    );
    assert_eq!(
        *reports.lock().unwrap(),
        want.map(|(_, step, f)| (step.to_owned(), f))
    );
}
