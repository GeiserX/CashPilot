//! Parity tests for `MacVmEngine` (R01, R04–R11) preserving the `InstanceId` +
//! `vnc_endpoint()` multi-instance seam.

use cashpilot_desktop_app::securevm::SecureVmEngine;
use cashpilot_securevm_core::{Ctx, InstanceId, write_json};
use cashpilot_securevm_macos::engine::{AppSpec, MacVmEngine};
use cashpilot_securevm_macos::names::{INSTALL_FILE, MacNames, STATUS_FILE};
use cashpilot_securevm_macos::status::{FENCE_HELD, Install, NET_CONNECTED, Status};
use std::sync::{Arc, Mutex};

#[test]
fn mac_engine_status_open_screen_and_multi_instance_vnc() {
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

    // Write a valid VNC endpoint at the instance's vnc_endpoint().
    let vnc_url = format!("vnc://{}@127.0.0.1:5901", "user");
    std::fs::write(names.vnc_endpoint(), format!("{vnc_url}\n")).unwrap();

    let opened = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let opened_c = opened.clone();
    let reqs = Arc::new(Mutex::new(Vec::<String>::new()));
    let reqs_c = reqs.clone();

    let engine = MacVmEngine::new(
        id.clone(),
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
    );

    let ctx = Ctx::background();
    let st = engine.status(&ctx);
    assert_eq!(st.platform, "macos");
    assert!(st.installed);
    assert!(!st.update_needed);
    assert!(!st.unfinished);
    assert_eq!(st.network, NET_CONNECTED);
    assert_eq!(st.fence, FENCE_HELD);
    let apps = st.apps.unwrap();
    assert_eq!(apps.len(), 2);
    assert!(apps[0].can_vm);
    assert!(!apps[1].can_vm);

    // R09 OpenScreen uses instance vnc_endpoint().
    engine.open_screen(&ctx, "earnfm").unwrap();
    assert_eq!(*opened.lock().unwrap(), vec![(vnc_url, "earnfm".into())]);

    // R10 / R11 Start & Stop send daemon requests.
    engine.start(&ctx).unwrap();
    engine.stop(&ctx).unwrap();
    assert_eq!(*reqs.lock().unwrap(), vec!["start", "stop"]);
}
