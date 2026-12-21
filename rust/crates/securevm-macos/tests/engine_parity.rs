//! Parity tests for `MacVmEngine` (R01, R04–R11) and Blocker 9 (`MayStillRun`
//! host-restart safeguard on busy and unreadable guest state).

use cashpilot_desktop_app::securevm::{
    HostServiceControl, PlaceError, Placement, SecureVmBindings, SecureVmEngine,
};
use cashpilot_securevm_core::{Ctx, InstanceId, write_json};
use cashpilot_securevm_macos::engine::{AppSpec, MacVmEngine};
use cashpilot_securevm_macos::names::{INSTALL_FILE, MacNames, STATUS_FILE};
use cashpilot_securevm_macos::status::{FENCE_HELD, Install, NET_CONNECTED, Status};
use std::sync::{Arc, Mutex};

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
