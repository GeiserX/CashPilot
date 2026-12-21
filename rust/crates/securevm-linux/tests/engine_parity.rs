//! Parity tests for `securevm-linux` (R01, R07, R08, R09, R12) against Go
//! `internal/linuxvm` at `9aeb83bc`.

use cashpilot_desktop_app::securevm::{Placement, SecureVmEngine};
use cashpilot_desktop_app::securevm_sweep::{
    EngineRef, GateState, HostCopy, HostCopySweeper, HostScan, InMemorySweepStore, PHASE_READY,
    read_sweep_gate,
};
use cashpilot_securevm_core::{Ctx, InstanceId};
use cashpilot_securevm_linux::{
    ALLOW_SLUGS, LinuxAppSpec, LinuxVmEngine, LinuxVmNames, allow_image, is_allowed, repository,
};
use std::sync::{Arc, Mutex};

#[test]
fn allowlist_repository_and_names_match_go() {
    assert_eq!(ALLOW_SLUGS.len(), 7);
    assert!(is_allowed("earnfm"));
    assert!(is_allowed("traffmonetizer"));
    assert!(!is_allowed("proxybase-xyz"));
    assert_eq!(allow_image("earnfm"), Some("earnfm/earnfm-client"));
    assert_eq!(
        repository("docker.io/earnfm/earnfm-client:latest"),
        "earnfm/earnfm-client"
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
        Box::new(|| {
            vec![LinuxAppSpec {
                slug: "earnfm".into(),
                name: "EarnFM".into(),
                on_host: true,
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
                earners: vec!["earnfm".into()],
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
            .place(&ctx, "earnfm", Placement::Vm, &|_, _| {})
            .is_err()
    );

    // R12: RemoveHostCopies removes the managed host copy.
    assert_eq!(engine.remove_host_copies(&ctx).unwrap(), vec!["earnfm"]);
    assert!(!engine.status(&ctx).remove_host_copies);

    // Now Place into VM succeeds.
    engine
        .place(&ctx, "earnfm", Placement::Vm, &|_, _| {})
        .unwrap();

    // R08: UndoPlan returns preview.
    let up = engine.undo_plan(&ctx).unwrap();
    assert_eq!(up.earners, vec!["earnfm"]);

    // R09: OpenScreen refused because Linux VM has no screen.
    assert!(engine.open_screen(&ctx, "earnfm").is_err());
}

fn checked_engine() -> EngineRef {
    EngineRef {
        addr: "unix:///var/run/docker.sock".into(),
        engine_id: "docker".into(),
        ..Default::default()
    }
}
