//! Parity tests for `MacVmEngine` (R01, R04–R11) and Blocker 9 (`MayStillRun`
//! host-restart safeguard on busy and unreadable guest state).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, SecureVmBindings, SecureVmEngine, SecureVmStatus,
    Tri, guest_layers,
};
use cashpilot_securevm_core::types::{FENCE_UNKNOWN, NET_ABSENT, NET_OFF};
use cashpilot_securevm_core::{Clock, Ctx, FakeClock, GoTime, InstanceId, WallTime, write_json};
use cashpilot_securevm_macos::engine::{AppSpec, GuestAppState, MacVmEngine};
use cashpilot_securevm_macos::names::{INSTALL_FILE, MacNames, STATUS_FILE};
use cashpilot_securevm_macos::status::{FENCE_HELD, Install, NET_CONNECTED, Status};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The time the tests run at, and the boot of the Mac an hour before it.
fn now() -> WallTime {
    GoTime::parse("2026-12-20T10:00:00+01:00")
        .unwrap()
        .0
        .unwrap()
}

fn ago(secs: u64) -> GoTime {
    GoTime::at(now() - Duration::from_secs(secs))
}

struct SharedClock(Arc<FakeClock>);

impl Clock for SharedClock {
    fn now(&self) -> WallTime {
        self.0.now()
    }
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), cashpilot_securevm_core::CtxError> {
        self.0.sleep(ctx, d)
    }
}

struct RecordingHostControl {
    stops: Mutex<Vec<String>>,
    starts: Mutex<Vec<String>>,
}

impl HostServiceControl for RecordingHostControl {
    fn deployed_here(&self, _slug: &str) -> bool {
        true
    }
    fn stop_service(&self, slug: &str) -> Result<(), String> {
        self.stops.lock().unwrap().push(slug.to_owned());
        Ok(())
    }
    fn start_service(&self, slug: &str) -> Result<(), String> {
        self.starts.lock().unwrap().push(slug.to_owned());
        Ok(())
    }
}

#[test]
fn mac_engine_status_open_screen_stop_and_multi_instance_vnc() {
    let root = tempfile::tempdir().unwrap();
    let id = InstanceId::parse("lab-2").unwrap();
    let names = MacNames::at(&id, root.path(), root.path().join("daemon.plist"));
    std::fs::create_dir_all(&names.paths.state).unwrap();
    std::fs::create_dir_all(&names.paths.owner).unwrap();

    let tart_home = root.path().join("tart");
    let vm_dir = names.vm_dir(&tart_home);
    std::fs::create_dir_all(&vm_dir).unwrap();
    std::fs::write(vm_dir.join("config.json"), b"{}").unwrap();

    write_json(
        &names.paths.state.join(INSTALL_FILE),
        &Install {
            owner: "alice".into(),
            app: "4.0.0".into(),
            ..Install::default()
        },
        0o644,
    )
    .unwrap();
    write_json(
        &names.paths.state.join(STATUS_FILE),
        &Status {
            version: 1,
            written_at: ago(30),
            vm: names.vm.clone(),
            network: NET_CONNECTED.into(),
            fence: FENCE_HELD.into(),
            ..Status::default()
        },
        0o644,
    )
    .unwrap();

    let vnc_url = format!("vnc://{}@127.0.0.1:5901", "user");
    std::fs::write(names.vnc_endpoint(), format!("{vnc_url}\n")).unwrap();

    let opened = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let opened_c = opened.clone();
    let reqs = Arc::new(Mutex::new(Vec::<String>::new()));
    let reqs_c = reqs.clone();
    let stopped_vms = Arc::new(Mutex::new(Vec::<String>::new()));
    let stopped_c = stopped_vms.clone();

    let engine = MacVmEngine::new(
        id,
        names,
        tart_home,
        "4.0.0",
        Box::new(|| {
            vec![
                AppSpec {
                    slug: "earnfm".into(),
                    name: "EarnFM".into(),
                    refused: String::new(),
                    has_macos_guest: true,
                    on_host: false,
                },
                AppSpec {
                    slug: "uprock".into(),
                    name: "UpRock".into(),
                    refused: "terms".into(),
                    has_macos_guest: false,
                    on_host: true,
                },
            ]
        }),
        Box::new(move |_, url, slug| {
            opened_c
                .lock()
                .unwrap()
                .push((url.to_owned(), slug.to_owned()));
            Ok(())
        }),
        Box::new(move |_, req| {
            reqs_c.lock().unwrap().push(req.to_owned());
            Ok(())
        }),
    )
    .with_clock(Box::new(FakeClock::at(now())))
    .with_boot_time(Box::new(|_| ago(3600).0))
    .with_stop_vm(Box::new(move |_, vm| {
        stopped_c.lock().unwrap().push(vm.to_owned());
        Ok(())
    }));

    let ctx = Ctx::background();
    let st = engine.status(&ctx);
    assert_eq!(st.platform, "macos");
    assert!(st.installed);
    assert_eq!(st.network, NET_CONNECTED);
    assert_eq!(st.fence, FENCE_HELD);
    let apps = st.apps.unwrap();
    assert_eq!(apps.len(), 2);
    assert!(apps[0].can_vm);
    assert!(!apps[1].can_vm);

    engine.open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*opened.lock().unwrap(), vec![(vnc_url, "earnfm".into())]);

    // R10 Start sends "start" request; R11 Stop stops Tart directly (never sends "stop" request).
    engine.start(&ctx).unwrap();
    engine.stop(&ctx).unwrap();
    assert_eq!(*reqs.lock().unwrap(), vec!["start"]);
    assert_eq!(*stopped_vms.lock().unwrap(), vec!["CashPilot-VM-lab-2"]);
}

#[test]
fn b9_mac_place_busy_and_unreadable_guest_preserve_may_still_run() {
    let root = tempfile::tempdir().unwrap();
    let names = MacNames::at(
        &InstanceId::DEFAULT,
        root.path(),
        root.path().join("d.plist"),
    );
    std::fs::create_dir_all(&names.paths.state).unwrap();
    write_json(
        &names.paths.state.join(INSTALL_FILE),
        &Install {
            owner: "alice".into(),
            app: "4.0.0".into(),
            ..Install::default()
        },
        0o644,
    )
    .unwrap();

    // Case 1: busy VM + unreadable guest state -> MUST return MayStillRun so host copy stays stopped!
    let engine = Arc::new(
        MacVmEngine::new(
            InstanceId::DEFAULT,
            names,
            root.path().join("tart"),
            "4.0.0",
            Box::new(|| {
                vec![AppSpec {
                    slug: "earnfm".into(),
                    name: "EarnFM".into(),
                    refused: String::new(),
                    has_macos_guest: true,
                    on_host: true,
                }]
            }),
            Box::new(|_, _, _| Ok(())),
            Box::new(|_, _| Ok(())),
        )
        .with_guest_may_run(Box::new(|_, _| Err("guest unreachable".into()))),
    );
    engine.set_busy_for_test("verify");

    let ctx = Ctx::background();
    let err = engine
        .place(&ctx, "earnfm", Placement::Vm, &|_, _| {})
        .unwrap_err();
    assert!(
        matches!(err, PlaceError::MayStillRun(_)),
        "busy failure with unreadable guest state must be MayStillRun, got {err:?}"
    );

    // Through SecureVmBindings, the host copy is stopped and NEVER restarted!
    let host_ctrl = Arc::new(RecordingHostControl {
        stops: Mutex::new(Vec::new()),
        starts: Mutex::new(Vec::new()),
    });
    let bindings = SecureVmBindings::new("darwin", "en")
        .with_default_engine(engine)
        .with_host_control(host_ctrl.clone());
    assert!(bindings.secure_vm_place(&ctx, "earnfm", "vm").is_err());
    assert_eq!(*host_ctrl.stops.lock().unwrap(), vec!["earnfm"]);
    assert!(
        host_ctrl.starts.lock().unwrap().is_empty(),
        "host copy must NOT restart when guest may still run"
    );
}

/// An installed VM with its files in a temp folder, at the time of [`now`].
struct Lab {
    root: tempfile::TempDir,
    names: MacNames,
    clock: Arc<FakeClock>,
}

impl Lab {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let names = MacNames::at(
            &InstanceId::DEFAULT,
            root.path(),
            root.path().join("d.plist"),
        );
        std::fs::create_dir_all(&names.paths.state).unwrap();
        let vm_dir = names.vm_dir(&root.path().join("tart"));
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("config.json"), b"{}").unwrap();
        write_json(
            &names.paths.state.join(INSTALL_FILE),
            &Install::default(),
            0o644,
        )
        .unwrap();
        Self {
            root,
            names,
            clock: Arc::new(FakeClock::at(now())),
        }
    }

    fn guard_wrote(&self, written_at: GoTime, proving: bool) {
        write_json(
            &self.names.paths.state.join(STATUS_FILE),
            &Status {
                written_at,
                network: NET_CONNECTED.into(),
                fence: FENCE_HELD.into(),
                changes: Some(vec!["cut once".into()]),
                blocked: Some(7),
                start_error: "old".into(),
                proving,
                ..Status::default()
            },
            0o644,
        )
        .unwrap();
    }

    fn engine(&self) -> MacVmEngine {
        MacVmEngine::new(
            InstanceId::DEFAULT,
            self.names.clone(),
            self.root.path().join("tart"),
            "",
            Box::new(|| {
                vec![AppSpec {
                    slug: "earnfm".into(),
                    name: "EarnFM".into(),
                    refused: String::new(),
                    has_macos_guest: true,
                    on_host: true,
                }]
            }),
            Box::new(|_, _, _| Ok(())),
            Box::new(|_, _| Ok(())),
        )
        .with_clock(Box::new(SharedClock(self.clock.clone())))
        .with_boot_time(Box::new(|_| ago(3600).0))
    }

    fn status(&self) -> SecureVmStatus {
        self.engine().status(&Ctx::background())
    }
}

/// Go `engine.go:194-229` and `248 fromBeforeBoot`: an old reading of the
/// guard never shows as the state now.
#[test]
fn old_guard_readings_are_not_shown_as_current() {
    let lab = Lab::new();
    let silent = lab.status();
    assert_eq!(silent.network, NET_ABSENT);
    assert_eq!(silent.reason, "The guard has not reported yet.");

    // (written, proving, fence, still proving, age the reason names)
    for (secs, proving, fence, still, age) in [
        (180, false, FENCE_HELD, false, None),
        (181, false, FENCE_UNKNOWN, false, Some("3m0s")),
        (1800, true, FENCE_HELD, true, None),
        (1801, true, FENCE_UNKNOWN, false, Some("30m0s")),
    ] {
        lab.guard_wrote(ago(secs), proving);
        let st = lab.status();
        assert_eq!(st.network, NET_CONNECTED, "{secs}");
        assert_eq!((st.fence.as_str(), st.proving), (fence, still), "{secs}");
        assert_eq!(
            st.reason,
            age.map_or(String::new(), |age| format!(
                "The guard has not checked the fence for {age}. Restart the Mac if this stays."
            ))
        );
    }

    // Before this boot, or with no time at all.
    for written in [ago(3601), GoTime::ZERO] {
        lab.guard_wrote(written, false);
        let st = lab.status();
        assert_eq!(st.network, NET_OFF);
        assert_eq!(st.fence, FENCE_UNKNOWN);
        assert!(st.reason.starts_with("The Mac has just started."));
        assert_eq!((st.changes, st.blocked), (None, None));
        assert_eq!(st.start_error, "");
    }

    // No install record: whatever the file says is not this VM's state.
    lab.guard_wrote(ago(1), false);
    std::fs::remove_file(lab.names.paths.state.join(INSTALL_FILE)).unwrap();
    let st = lab.status();
    assert_eq!(st.network, NET_ABSENT);
    assert!(st.leftovers);
}

/// Go `engine.go:181`: Install writes the marker last.
#[test]
fn a_vm_without_its_prepared_marker_is_unfinished() {
    let lab = Lab::new();
    assert!(lab.status().unfinished);
    std::fs::write(lab.names.prepared_file(&lab.root.path().join("tart")), b"").unwrap();
    assert!(!lab.status().unfinished);
}

/// Go `engine.go:257-316 appList`: an app installed in the guest is placed
/// there, also while its host deployment is kept.
#[test]
fn an_app_installed_in_the_guest_is_placed_in_the_vm() {
    let lab = Lab::new();
    lab.guard_wrote(ago(1), false);
    let reading = Arc::new(Mutex::new(Ok(GuestAppState {
        installed: Tri::Yes,
        running: Tri::No,
        signed_in: Tri::Yes,
    })));
    let reads = Arc::new(Mutex::new(0));
    let (answer, count) = (reading.clone(), reads.clone());
    let engine = lab.engine().with_guest_apps(Box::new(move |ctx, slugs| {
        assert_eq!(slugs, ["earnfm"]);
        assert!(ctx.remaining().unwrap() <= Duration::from_secs(20));
        *count.lock().unwrap() += 1;
        let state = answer.lock().unwrap().clone()?;
        Ok(BTreeMap::from([("earnfm".to_owned(), state)]))
    }));
    let ctx = Ctx::background();
    let app = || engine.status(&ctx).apps.unwrap().remove(0);

    let placed = app();
    assert_eq!(placed.placement, Placement::Vm);
    assert_eq!(placed.layers, Some(guest_layers()));
    assert_eq!((placed.installed, placed.running), (Tri::Yes, Tri::No));
    assert_eq!(placed.detail, "It is not running in the Secure VM.");
    app();
    assert_eq!(*reads.lock().unwrap(), 1, "one read stands for 30 s");

    // An action's end asks again, and so does time. A failed read proves nothing.
    engine.start(&ctx).unwrap();
    app();
    assert_eq!(*reads.lock().unwrap(), 2);
    *reading.lock().unwrap() = Err::<GuestAppState, String>("no agent".into());
    lab.clock.advance(Duration::from_secs(30));
    let unread = app();
    assert_eq!(*reads.lock().unwrap(), 3);
    assert_eq!(unread.placement, Placement::Host);
    assert_eq!(unread.installed, Tri::Unknown);

    // A VM that is off is not asked.
    lab.guard_wrote(ago(3601), false);
    lab.clock.advance(Duration::from_secs(30));
    assert_eq!(app().placement, Placement::Host);
    assert_eq!(*reads.lock().unwrap(), 3);
}

/// A reading from before the boot is dropped whole, also when it is too
/// young for its age alone to say so.
#[test]
fn a_young_reading_from_before_the_boot_proves_nothing() {
    let lab = Lab::new();
    for proving in [false, true] {
        lab.guard_wrote(ago(30), proving);
        let status = |boot: u64| {
            lab.engine()
                .with_boot_time(Box::new(move |_| ago(boot).0))
                .status(&Ctx::background())
        };
        let after = status(10);
        assert_eq!(after.network, NET_OFF);
        assert_eq!(
            (after.fence.as_str(), after.proving),
            (FENCE_UNKNOWN, false),
            "written with proving={proving}"
        );
        assert!(after.reason.starts_with("The Mac has just started."));
        // The same reading, written after the boot, still counts.
        let same_boot = status(40);
        assert_eq!(
            (same_boot.fence.as_str(), same_boot.proving),
            (FENCE_HELD, proving)
        );
    }
}

/// An earner that the VM no longer takes, but that an earlier version put
/// there: nothing installs it again, its copy is still read, and its host copy
/// stays stopped for as long as the guest copy may run.
#[test]
fn a_withdrawn_guest_is_never_installed_but_keeps_its_host_copy_stopped() {
    let lab = Lab::new();
    lab.guard_wrote(ago(1), false);
    // The reason of the refusal must not matter, nor whether there is one.
    for refused in ["terms", "unsigned", "another reason", ""] {
        for (probe, starts) in [(Ok(true), 0), (Err("no agent"), 0), (Ok(false), 1)] {
            for busy in [true, false] {
                let case = format!("refused={refused:?} probe={probe:?} busy={busy}");
                let asked = Arc::new(Mutex::new(Vec::new()));
                let hook_ran = Arc::new(Mutex::new(false));
                let (slugs_read, hook) = (asked.clone(), hook_ran.clone());
                let engine = Arc::new(
                    MacVmEngine::new(
                        InstanceId::DEFAULT,
                        lab.names.clone(),
                        lab.root.path().join("tart"),
                        "",
                        Box::new(move || {
                            vec![AppSpec {
                                slug: "uprock".into(),
                                name: "UpRock".into(),
                                refused: refused.into(),
                                has_macos_guest: false,
                                on_host: true,
                            }]
                        }),
                        Box::new(|_, _, _| Ok(())),
                        Box::new(|_, _| Ok(())),
                    )
                    .with_clock(Box::new(SharedClock(lab.clock.clone())))
                    .with_boot_time(Box::new(|_| ago(3600).0))
                    .with_guest_may_run(Box::new(move |_, _| probe.map_err(String::from)))
                    .with_guest_apps(Box::new(move |_, slugs| {
                        slugs_read.lock().unwrap().extend_from_slice(slugs);
                        Ok(BTreeMap::new())
                    }))
                    .with_hooks(
                        Box::new(|_, _| Ok(())),
                        Box::new(|_, _| Err("unused".into())),
                        Box::new(|_, _| (Default::default(), Ok(()))),
                        Box::new(move |_, _, where_, _| {
                            *hook.lock().unwrap() = true;
                            assert_eq!(where_, Placement::Host, "installed again");
                            Ok(())
                        }),
                    ),
                );
                let ctx = Ctx::background();
                let app = engine.status(&ctx).apps.unwrap().remove(0);
                assert!(!app.can_vm, "{case}");
                assert_ne!(app.locked, "", "{case}");
                assert_eq!(*asked.lock().unwrap(), ["uprock"], "{case}");

                if busy {
                    engine.set_busy_for_test("verify");
                }
                let host = Arc::new(RecordingHostControl {
                    stops: Mutex::new(Vec::new()),
                    starts: Mutex::new(Vec::new()),
                });
                let bindings = SecureVmBindings::new("darwin", "en")
                    .with_default_engine(engine.clone())
                    .with_host_control(host.clone());
                assert!(
                    bindings.secure_vm_place(&ctx, "uprock", "vm").is_err(),
                    "{case}"
                );
                assert!(!*hook_ran.lock().unwrap(), "{case}");
                assert_eq!(host.starts.lock().unwrap().len(), starts, "{case}");

                // Taking it out of the VM stays possible.
                if !busy {
                    bindings.secure_vm_place(&ctx, "uprock", "host").unwrap();
                    assert!(*hook_ran.lock().unwrap(), "{case}");
                }
            }
        }
    }
}

/// The answers of an action without an install that can be read: with a
/// malformed record, with none, and with none while another action runs.
/// Nothing may reach the guard or the VM.
fn without_an_install(
    act: fn(&MacVmEngine, &Ctx) -> Result<(), String>,
) -> ([Result<(), String>; 3], Vec<String>) {
    let lab = Lab::new();
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let (asked, stopped) = (calls.clone(), calls.clone());
    let engine = MacVmEngine::new(
        InstanceId::DEFAULT,
        lab.names.clone(),
        lab.root.path().join("tart"),
        "",
        Box::new(Vec::new),
        Box::new(|_, _, _| Ok(())),
        Box::new(move |_, request| {
            asked.lock().unwrap().push(format!("asked to {request}"));
            Ok(())
        }),
    )
    .with_stop_vm(Box::new(move |_, vm| {
        stopped.lock().unwrap().push(format!("stopped {vm}"));
        Ok(())
    }));
    let ctx = Ctx::background();
    let record = lab.names.paths.state.join(INSTALL_FILE);
    std::fs::write(&record, "{").unwrap();
    assert!(!engine.status(&ctx).installed);
    let malformed = act(&engine, &ctx);
    std::fs::remove_file(&record).unwrap();
    let missing = act(&engine, &ctx);
    engine.set_busy_for_test("install");
    let busy = act(&engine, &ctx);
    assert_eq!(engine.status(&ctx).busy, "install");
    let calls = calls.lock().unwrap().clone();
    ([malformed, missing, busy], calls)
}

#[test]
fn start_is_refused_without_an_install_that_can_be_read() {
    let ([malformed, missing, busy], calls) = without_an_install(|e, ctx| e.start(ctx));
    let refused = Err("There is no Secure VM yet. Press Install first.".to_owned());
    assert_eq!(
        (malformed, missing, calls),
        (refused.clone(), refused.clone(), Vec::new())
    );
    assert!(busy.is_err() && busy != refused, "{busy:?}");
}

#[test]
fn stop_has_nothing_to_do_without_an_install_that_can_be_read() {
    let ([malformed, missing, busy], calls) = without_an_install(|e, ctx| e.stop(ctx));
    assert_eq!((malformed, missing, calls), (Ok(()), Ok(()), Vec::new()));
    assert!(busy.is_err(), "another action runs");
}
