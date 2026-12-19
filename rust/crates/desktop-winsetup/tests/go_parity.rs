//! Go fixed-vector parity tests for B19g (rows R22–R34, CARRIED E, and CARRIED F).
//!
//! Reference: CashPilot-Desktop `9aeb83bc`.

use cashpilot_desktop_app::RuntimeStatus;
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_MASTER_KEY, KEYRING_SERVICE, KeychainError, Secret, windows_cred_read_via,
    windows_target_name,
};
use cashpilot_desktop_winsetup::*;
use std::io;
use std::sync::Arc;
use std::time::Duration;

const WIN_EXE: &str =
    r"C:\Users\ana\AppData\Local\Programs\CashPilot Desktop\CashPilot Desktop.exe";

fn runtime_status_running() -> RuntimeStatus {
    RuntimeStatus {
        available: true,
        kind: "docker".to_owned(),
        reason: REASON_RUNNING.to_owned(),
        message: "Connected to a Docker-compatible runtime.".to_owned(),
        ..RuntimeStatus::default()
    }
}

fn ready_windows_facts() -> HostFacts {
    let mut f = HostFacts::unknown("windows");
    f.supported = true;
    f.build = 22_631;
    f.ubr = 4317;
    f.edition_id = "Professional".to_owned();
    f.arch = "x64".to_owned();
    f.hypervisor_present = Tri::Yes;
    f.firmware = Tri::No;
    f.slat = Tri::No;
    f.wsl_feature = Tri::Yes;
    f.vm_platform_feature = Tri::Yes;
    f.wsl_installed = Tri::Yes;
    f.wsl_version = "2.3.26.0".to_owned();
    f.docker_desktop_installed = Tri::Yes;
    f.docker_desktop_running = Tri::Yes;
    f.docker_desktop_started = Tri::Yes;
    f.docker_service = "running".to_owned();
    f.docker_backend = BACKEND_WSL.to_owned();
    f.lanman_server = "auto".to_owned();
    f.other_hypervisors = Tri::No;
    f.manufacturer = "LENOVO".to_owned();
    f.model = "21CB0000US".to_owned();
    f.last_boot = "2026-11-25T07:59:58.5Z".to_owned();
    f.restart_pending = Tri::No;
    f.derive();
    f
}

fn make_service(
    goos: &str,
    facts: HostFacts,
    status: RuntimeStatus,
) -> (
    WinSetupService,
    Arc<FakeSetupRunner>,
    Arc<FakeRunOnceStore>,
    Arc<MemoryJournalStore>,
) {
    let f = facts.clone();
    let cache = Arc::new(HostFactsCache::new(Arc::new(move || f.clone())));
    let runner = Arc::new(FakeSetupRunner::new());
    let run_once = Arc::new(FakeRunOnceStore::new());
    let journal = Arc::new(MemoryJournalStore::new());
    let svc = WinSetupService::new(
        goos,
        "en",
        cache,
        Arc::new(move || status.clone()),
        Arc::clone(&runner) as Arc<dyn SetupRunner>,
        Arc::clone(&run_once) as Arc<dyn RunOnceStore>,
        Arc::clone(&journal) as Arc<dyn JournalStore>,
    )
    .with_current_exe(WIN_EXE)
    .with_file_exists(Arc::new(|_| true));
    (svc, runner, run_once, journal)
}

// ============================================================================
// R22: CheckRuntime, engine_state::classify, engine_local
// ============================================================================

#[test]
fn r22_local_docker_desktop_matches_go_vectors() {
    // Go internal/runtime/engine_local.go:35-58
    assert!(local_docker_desktop("", ""));
    assert!(local_docker_desktop("", "default"));
    assert!(local_docker_desktop("", "desktop-linux"));
    assert!(local_docker_desktop("", "DESKTOP-WINDOWS"));
    assert!(local_docker_desktop(
        "npipe:////./pipe/dockerDesktopLinuxEngine",
        "default"
    ));
    assert!(local_docker_desktop(
        "npipe:////./pipe/dockerDesktopWindowsEngine",
        "desktop-windows"
    ));
    assert!(local_docker_desktop("npipe:////./pipe/docker_engine", ""));

    // Remote / custom contexts or hosts prove nothing about this PC.
    assert!(!local_docker_desktop("", "colima"));
    assert!(!local_docker_desktop("tcp://192.168.1.5:2375", "default"));
    assert!(!local_docker_desktop("ssh://user@host", "default"));
    assert!(!local_docker_desktop(
        "npipe:////other-pc/pipe/docker_engine",
        "default"
    ));
    assert!(!local_docker_desktop(
        "npipe:////./pipe/podman-machine",
        "default"
    ));
}

#[test]
fn r22_probe_docker_desktop_pipes_order_and_reasons() {
    // Go internal/runtime/engine_local.go:60-78
    let mut visited = Vec::new();
    let reason = probe_docker_desktop_pipes(|host| {
        visited.push(host.to_owned());
        if host.ends_with("dockerDesktopLinuxEngine") {
            PipePingResult::Ok {
                os_type: "linux".to_owned(),
            }
        } else {
            PipePingResult::Unavailable
        }
    });
    assert_eq!(reason, REASON_RUNNING);
    assert_eq!(visited, vec!["npipe:////./pipe/dockerDesktopLinuxEngine"]);

    let reason_win = probe_docker_desktop_pipes(|host| {
        if host.ends_with("dockerDesktopWindowsEngine") {
            PipePingResult::Ok {
                os_type: "linux".to_owned(),
            }
        } else {
            PipePingResult::Unavailable
        }
    });
    assert_eq!(reason_win, REASON_WINDOWS_CONTAINERS);

    let reason_denied = probe_docker_desktop_pipes(|host| {
        if host.ends_with("docker_engine") {
            PipePingResult::PermissionDenied
        } else {
            PipePingResult::Unavailable
        }
    });
    assert_eq!(reason_denied, REASON_ACCESS_DENIED);
}

#[test]
fn r22_classify_matches_go_engine_state_matrix() {
    // Go internal/runtime/engine_state.go:79-175
    let (r, m) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            ping_ok: true,
            os_type: "linux".to_owned(),
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_RUNNING);
    assert_eq!(m, "Connected to a Docker-compatible runtime.");

    let (r, _) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            ping_ok: true,
            os_type: "Windows".to_owned(),
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_WINDOWS_CONTAINERS);

    let (r, m) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            endpoint: EndpointState::Denied,
            host: HostHints {
                docker_users_listed: HINT_YES.to_owned(),
                docker_users_token: HINT_NO.to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_ACCESS_DENIED);
    assert!(m.contains("docker-users"));
    assert!(m.contains("Sign out and back in"));

    let (r, m) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            tools: true,
            host: HostHints {
                virtualization: HINT_NO.to_owned(),
                restart_pending: HINT_YES.to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_VIRTUALIZATION_OFF);
    assert!(m.ends_with("Windows is also waiting for a restart. Restart the PC first."));

    let (r, m) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            tools: true,
            host: HostHints {
                wsl: WSL_OUTDATED.to_owned(),
                wsl_version: "1.2.5".to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_WSL_OUTDATED);
    assert!(m.contains("1.2.5"));
    assert!(m.contains("2.1.5"));
    assert!(m.contains("wsl --update"));

    // Hyper-V backend skips WSL check and falls through to first-start.
    let (r, _) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            tools: true,
            host: HostHints {
                wsl: WSL_MISSING.to_owned(),
                docker_backend: BACKEND_HYPERV.to_owned(),
                docker_installed: HINT_YES.to_owned(),
                docker_started: HINT_NO.to_owned(),
                docker_running: HINT_NO.to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    assert_eq!(r, REASON_FIRST_START);
}

#[test]
fn r22_check_runtime_cache_only_and_windows_checking_fallback() {
    // Before first HostCheck, cached facts are empty -> on Windows with available=true,
    // CheckRuntime sets setupTask = go.app.setup.checking (Go host_check.go:94-96).
    let (svc, _, _, _) = make_service("windows", ready_windows_facts(), runtime_status_running());
    let status = svc.check_runtime();
    assert!(status.available);
    assert_eq!(
        status.setup_task,
        "CashPilotClub is checking Docker Desktop on this PC."
    );

    // After HostCheck populates cache, setupTask clears when all steps are done.
    let hc = svc.host_check();
    assert!(hc.setup_finished);
    let status_after = svc.check_runtime();
    assert_eq!(status_after.setup_task, "");
}

// ============================================================================
// R23: GetRuntimeGuides & R24: ManagedRuntimePlan
// ============================================================================

#[test]
fn r23_get_runtime_guides_matches_go_per_os() {
    let win = install_guides_for_os("windows", "en");
    let win_ids: Vec<&str> = win.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(win_ids, vec!["docker-desktop-windows", "podman"]);
    assert!(win[0].commands.is_none());
    assert_eq!(win[0].notes.len(), 3);

    let mac = install_guides_for_os("darwin", "en");
    let mac_ids: Vec<&str> = mac.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(
        mac_ids,
        vec!["docker-desktop-macos", "colima", "lima", "podman"]
    );

    let linux = install_guides_for_os("linux", "en");
    let linux_ids: Vec<&str> = linux.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(linux_ids, vec!["docker-engine", "podman"]);
    assert_eq!(linux[0].commands.as_ref().unwrap().len(), 3);

    // JSON wire shape check (camelCase keys).
    let json_val = serde_json::to_value(&win[0]).unwrap();
    assert_eq!(json_val["id"], "docker-desktop-windows");
    assert_eq!(json_val["name"], "Docker Desktop");
    assert!(json_val["commands"].is_null());
}

#[test]
fn r24_managed_runtime_plan_matches_go_verbatim_vector() {
    let plan = managed_runtime_roadmap();
    let json = serde_json::to_value(&plan).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "summary": "CashPilotClub will first support existing Docker-compatible runtimes, then add a managed VM appliance so untrusted passive-income containers can run away from the host OS.",
            "providers": ["cashpilot-vm-docker", "cashpilot-vm-containerd", "rootless-linux"],
            "phases": [
                "macOS: Lima-style VM using Apple Virtualization where available.",
                "Windows: WSL2 distro appliance with a private Docker-compatible daemon.",
                "Linux: rootless runtime first, rootful opt-in for services that need host networking or capabilities."
            ],
            "risks": [
                "VM lifecycle, networking, disk growth, image updates, and support bundles become product responsibilities.",
                "Privileged containers may still require explicit compatibility warnings.",
                "Bundling Docker Desktop itself remains out of scope; the managed runtime uses open building blocks."
            ]
        })
    );
}

// ============================================================================
// R25: HostCheck, HostFacts, HostProbes, DockerSteps
// ============================================================================

#[test]
fn r25_host_facts_parsing_and_derivations_match_go() {
    // parse_wsl_version handles UTF-16LE with NUL bytes (Go probe.go:365-368).
    let utf16_line: Vec<u8> = "WSL version: 2.3.26.0\r\nKernel version: 5.15.167.4-1\r\n"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    assert_eq!(parse_wsl_version(&utf16_line), "2.3.26.0");

    // docker_backend matches both settings.json and settings-store.json case-insensitively.
    assert_eq!(docker_backend(br#"{"wslEngineEnabled":true}"#), BACKEND_WSL);
    assert_eq!(
        docker_backend(br#"{"WslEngineEnabled":false}"#),
        BACKEND_HYPERV
    );
    assert_eq!(docker_backend(br#"{}"#), BACKEND_UNKNOWN);
    assert_eq!(docker_backend(b"not json"), BACKEND_UNKNOWN);

    // restart_pending ignores file-rename alone (Go probe.go:278-288).
    assert_eq!(restart_pending(&["file-rename".to_owned()], true), Tri::No);
    assert_eq!(
        restart_pending(&["file-rename".to_owned()], false),
        Tri::Unknown
    );
    assert_eq!(restart_pending(&["cbs".to_owned()], false), Tri::Yes);
    assert_eq!(
        restart_pending(&["windows-update".to_owned()], false),
        Tri::Yes
    );

    // settings_file_found (Go probe.go:119-136).
    assert_eq!(settings_file_found(&[]), Tri::Unknown);
    assert_eq!(
        settings_file_found(&[Err(io::ErrorKind::NotFound), Ok(())]),
        Tri::Yes
    );
    assert_eq!(
        settings_file_found(&[Err(io::ErrorKind::NotFound), Err(io::ErrorKind::NotFound)]),
        Tri::No
    );
    assert_eq!(
        settings_file_found(&[
            Err(io::ErrorKind::NotFound),
            Err(io::ErrorKind::PermissionDenied)
        ]),
        Tri::Unknown
    );

    // parse_cim + native processor precedence (Go probe.go:213-251).
    let cim = parse_cim(
        br#"{"hypervisorPresent":false,"manufacturer":" Microsoft Corporation ","model":" Virtual Machine ","lastBoot":"2026-11-25T07:59:58.5000000Z","architecture":9,"firmware":false,"slat":false,"wslFeature":1,"vmpFeature":2}"#,
    )
    .unwrap();
    let mut f = HostFacts::unknown("windows");
    apply_processor_facts(&mut f, 0xAA64, true, true);
    cim.apply(&mut f);
    f.derive();
    // Native processor probe wins arch/firmware/slat over CIM.
    assert_eq!(f.arch, "arm64");
    assert_eq!(f.firmware, Tri::Yes);
    assert_eq!(f.slat, Tri::Yes);
    assert_eq!(f.last_boot, "2026-11-25T07:59:58.5Z");
    assert_eq!(f.is_vm, Tri::Yes);
    assert_eq!(f.wsl_feature, Tri::Yes);
    assert_eq!(f.vm_platform_feature, Tri::No);
    assert_eq!(f.wsl, WSL_MISSING);
    assert_eq!(f.secure_vm_host.eligible, Tri::No);
    assert_eq!(f.secure_vm_host.reason, HOST_ARM);
}

#[test]
fn r25_snapshot_records_timeout_and_errors_without_blocking() {
    let mut fake = FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        ..FakeHostProbes::default()
    };
    fake.errors.insert(
        "os".to_owned(),
        ProbeError::Message("access denied".to_owned()),
    );
    fake.delays
        .insert("features".to_owned(), Duration::from_millis(250));

    let facts = snapshot(Arc::new(fake), "windows", Duration::from_millis(60));
    assert!(facts.supported);
    assert_eq!(
        facts.problems.get("os").map(String::as_str),
        Some("access denied")
    );
    assert_eq!(
        facts.problems.get("features").map(String::as_str),
        Some("timed out")
    );
    assert_eq!(facts.build, 0);
    assert_eq!(facts.vm_platform_feature, Tri::Unknown);
    assert_eq!(facts.arch, "x64");
}

#[test]
fn r25_docker_steps_and_blocking_match_go() {
    // Non-Windows returns empty.
    let mac = HostFacts::unknown("darwin");
    assert!(docker_steps(&mac, REASON_NOT_INSTALLED, true, "en").is_empty());

    // Windows PC with old build, virt off, WSL missing, Docker missing:
    // a5 blocked by a1, a4 blocked by a3, a6 blocked by a2, a7 blocked by a5, a9 blocked by a6.
    let mut f = HostFacts::unknown("windows");
    f.supported = true;
    f.build = 19_044; // older than Windows 10 22H2 (19045)
    f.hypervisor_present = Tri::No;
    f.firmware = Tri::No;
    f.vm_platform_feature = Tri::No;
    f.wsl_installed = Tri::No;
    f.docker_desktop_installed = Tri::No;
    f.docker_desktop_running = Tri::No;
    f.lanman_server = "manual".to_owned();
    f.other_hypervisors = Tri::No;
    f.manufacturer = "Dell Inc.".to_owned();
    f.model = "XPS 15".to_owned();
    f.derive();

    let steps = docker_steps(&f, REASON_NOT_INSTALLED, true, "en");
    let by_id = |id: &str| steps.iter().find(|s| s.id == id).unwrap();
    assert_eq!(by_id("a1").state, STEP_NEEDS_YOU);
    assert_eq!(by_id("a1").action.kind, ACTION_WINDOWS_UPDATE);
    assert_eq!(by_id("a2").state, STEP_NEEDS_YOU);
    assert_eq!(by_id("a2").action.kind, ACTION_FIRMWARE);
    assert_eq!(by_id("a3").state, STEP_NEEDS_YOU);
    assert_eq!(by_id("a3").action.op, OP_WSL_INSTALL);
    assert_eq!(by_id("a4").state, STEP_BLOCKED);
    assert_eq!(by_id("a4").blocked_by, "a3");
    assert_eq!(by_id("a5").state, STEP_BLOCKED);
    assert_eq!(by_id("a5").blocked_by, "a1");
    assert_eq!(by_id("a6").state, STEP_BLOCKED);
    assert_eq!(by_id("a6").blocked_by, "a2");
    assert_eq!(by_id("a7").state, STEP_BLOCKED);
    assert_eq!(by_id("a7").blocked_by, "a5");
    assert_eq!(by_id("a9").state, STEP_BLOCKED);
    assert_eq!(by_id("a9").blocked_by, "a6");
    assert_eq!(by_id("a12").state, STEP_NEEDS_YOU);
    assert_eq!(by_id("a12").action.op, OP_LANMAN_SERVER);
    // a8 appears only on access-denied.
    assert!(steps.iter().all(|s| s.id != "a8"));

    // Hyper-V backend omits a3 and a4.
    f.docker_backend = BACKEND_HYPERV.to_owned();
    let hv_steps = docker_steps(&f, REASON_ACCESS_DENIED, true, "en");
    assert!(hv_steps.iter().all(|s| s.id != "a3" && s.id != "a4"));
    assert!(hv_steps.iter().any(|s| s.id == "a8"));
}

#[test]
fn r25_host_check_ends_setup_only_when_local_linux_engine_and_disarm_succeeds() {
    let (svc, _, run_once, journal) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    svc.begin_restart("a3").unwrap();
    assert!(journal.get().is_some());

    // If RunOnce disarm fails, setupFinished stays false and journal stays intact.
    run_once.set_disarm_error(Some("registry busy".to_owned()));
    let hc_fail = svc.host_check();
    assert!(!hc_fail.setup_finished);
    assert!(journal.get().is_some());

    // Once RunOnce disarm succeeds, setupFinished is true and journal is cleared.
    run_once.set_disarm_error(None);
    let hc_ok = svc.host_check();
    assert!(hc_ok.setup_finished);
    assert!(journal.get().is_none());
}

// ============================================================================
// R26: RunSetupStep, elevated, setupsteps
// ============================================================================

#[test]
fn r26_elevated_encoding_sid_and_args_match_go() {
    assert_eq!(encode_command("exit 0"), "ZQB4AGkAdAAgADAA");
    assert_eq!(
        windows_powershell_in(r"C:\Windows\System32\").unwrap(),
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    );
    assert!(windows_powershell_in("/usr/bin").is_err());

    assert!(is_valid_sid("S-1-5-21-3623811015-3361044348-30300820-1013"));
    assert!(!is_valid_sid("S-1-5-21-123'; calc; #"));
    assert!(!is_valid_sid("not-a-sid"));

    let args_direct = elevated_args("exit 0", "S-1-5-21-100-200-300-1001", true).unwrap();
    assert_eq!(args_direct[0], "-EncodedCommand");

    let args_uac = elevated_args("exit 0", "S-1-5-21-100-200-300-1001", false).unwrap();
    assert_eq!(args_uac[0], "-Command");
    assert!(args_uac[1].contains("$si.Verb = 'runas'"));
    assert!(args_uac[1].contains("exit $e.NativeErrorCode"));

    assert_eq!(
        elevated_outcome(Err(CommandError::ExitCode(EXIT_REBOOT_REQUIRED))).unwrap(),
        ElevatedResult {
            restart_needed: true,
            exit_code: 3010,
        }
    );
    assert_eq!(
        elevated_outcome(Err(CommandError::ExitCode(EXIT_REBOOT_INITIATED))).unwrap(),
        ElevatedResult {
            restart_needed: true,
            exit_code: 1641,
        }
    );
}

#[test]
fn r26_setup_scripts_and_outcomes_match_go() {
    let wsl_inst = setup_script(OP_WSL_INSTALL, true).unwrap();
    assert!(wsl_inst.contains("'--install','--no-distribution','--web-download'"));
    assert!(wsl_inst.contains("AllowWSL"));
    assert!(wsl_inst.contains("if (RebootPending) { exit 3010 }"));

    let wsl_upd = setup_script(OP_WSL_UPDATE, false).unwrap();
    assert!(wsl_upd.contains("'--update'"));
    assert!(!wsl_upd.contains("RebootPending) { exit 3010 }"));

    let winget_ps = docker_install_script();
    assert!(
        winget_ps.contains("--id Docker.DockerDesktop --exact --source winget --override install")
    );

    // Timeout uses ICU plural ("15 minutes").
    let out_to = setup_outcome(
        OP_WSL_INSTALL,
        ElevatedResult::default(),
        None,
        true,
        false,
        "en",
    );
    assert_eq!(out_to.state, OUTCOME_TIMEOUT);
    assert_eq!(out_to.retry, RETRY_WEB_DOWNLOAD);
    assert!(out_to.text.contains("15 minutes"));

    // Cancelled (1223).
    let out_cancel = setup_outcome(
        OP_WSL_INSTALL,
        ElevatedResult::default(),
        Some(&CommandError::ExitCode(EXIT_CANCELLED)),
        false,
        false,
        "en",
    );
    assert_eq!(out_cancel.state, OUTCOME_CANCELLED);

    // Store failure code offers web-download retry only when web_download == false.
    let out_store = setup_outcome(
        OP_WSL_UPDATE,
        ElevatedResult::default(),
        Some(&CommandError::ExitCode(0x8007_2EE2)),
        false,
        false,
        "en",
    );
    assert_eq!(out_store.state, OUTCOME_FAILED);
    assert_eq!(out_store.code, "0x80072EE2");
    assert_eq!(out_store.retry, RETRY_WEB_DOWNLOAD);

    let out_store_retried = setup_outcome(
        OP_WSL_UPDATE,
        ElevatedResult::default(),
        Some(&CommandError::ExitCode(0x8007_2EE2)),
        false,
        true,
        "en",
    );
    assert_eq!(out_store_retried.retry, "");

    // Winget gone -> fallback with Docker download URL.
    let out_wg = setup_outcome(
        OP_DOCKER_INSTALL,
        ElevatedResult::default(),
        Some(&CommandError::ExitCode(CODE_WINGET_GONE)),
        false,
        false,
        "en",
    );
    assert_eq!(out_wg.state, OUTCOME_FALLBACK);
    assert_eq!(out_wg.url, DOCKER_DOWNLOAD_URL);
}

#[test]
fn r26_run_setup_step_writes_journal_on_restart_and_signout_and_handles_stale() {
    let mut facts = ready_windows_facts();
    facts.vm_platform_feature = Tri::No;
    facts.wsl_installed = Tri::No;
    facts.docker_desktop_running = Tri::No;
    facts.derive();
    let status = RuntimeStatus {
        available: false,
        reason: REASON_WSL_MISSING.to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc, runner, run_once, journal) = make_service("windows", facts, status);

    // Unknown op rejected.
    assert!(svc.run_setup_step("nope", false).is_err());

    // Step not currently asking -> stale.
    let stale = svc.run_setup_step(OP_LANMAN_SERVER, false).unwrap();
    assert_eq!(stale.state, OUTCOME_FAILED);
    assert!(stale.text.contains("Nothing ran"));

    // Run wsl-install returning RestartNeeded -> writes journal + arms RunOnce.
    runner.configure(|s| {
        s.elevated_outcome = RunOutcome::ok(ElevatedResult {
            restart_needed: true,
            exit_code: 3010,
        });
    });
    let res = svc.run_setup_step(OP_WSL_INSTALL, false).unwrap();
    assert_eq!(res.step, "a3");
    assert_eq!(res.state, OUTCOME_RESTART);
    assert!(res.reopens);
    let j = journal.get().unwrap();
    assert_eq!(j.step, "a3");
    assert_eq!(j.finish, "");
    assert_eq!(run_once.state().arms, 1);

    // Switch to Linux containers failure falls back to Docker Desktop menu instructions.
    let mut win_facts = ready_windows_facts();
    win_facts.desktop_engine_reason = REASON_WINDOWS_CONTAINERS.to_owned();
    let win_status = RuntimeStatus {
        available: false,
        reason: REASON_WINDOWS_CONTAINERS.to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc2, runner2, _, _) = make_service("windows", win_facts, win_status);
    runner2.configure(|s| {
        s.switch_to_linux_outcome =
            RunOutcome::err(CommandError::Other(ERR_DOCKER_CLI_MISSING.to_owned()));
    });
    let sw = svc2.run_setup_step(OP_LINUX_ENGINE, false).unwrap();
    assert_eq!(sw.state, OUTCOME_FALLBACK);
    assert!(sw.text.contains("Switch to Linux containers"));
}

// ============================================================================
// R27–R34: RestartNow, SignOutNow, StartDockerDesktop, EngineReady,
//          OpenWindowsUpdate, RestartToFirmware, SetupResume, CancelSetup
// ============================================================================

#[test]
fn r27_r28_restart_and_sign_out_require_matching_journal() {
    let (svc, runner, run_once, _) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    // Refused when no journal waits.
    assert!(svc.restart_now().is_err());
    assert!(svc.sign_out_now().is_err());
    assert_eq!(runner.snapshot().restart_calls, 0);
    assert_eq!(runner.snapshot().sign_out_calls, 0);

    // Restart journal allows RestartNow, refuses SignOutNow.
    svc.begin_restart("a3").unwrap();
    assert!(svc.sign_out_now().is_err());
    svc.restart_now().unwrap();
    assert_eq!(runner.snapshot().restart_calls, 1);
    assert_eq!(run_once.state().arms, 2);

    // SignOut journal allows both SignOutNow and RestartNow.
    svc.begin_finish("a8", FINISH_SIGNOUT).unwrap();
    svc.sign_out_now().unwrap();
    assert_eq!(runner.snapshot().sign_out_calls, 1);
}

#[test]
fn r29_r30_r31_r32_guide_actions_and_firmware_restart() {
    let (svc, runner, _, journal) =
        make_service("windows", ready_windows_facts(), runtime_status_running());

    svc.start_docker_desktop().unwrap();
    assert_eq!(runner.snapshot().launch_docker_calls, 1);

    assert!(!svc.docker_desktop_engine_ready());
    runner.configure(|s| s.engine_ready = true);
    assert!(svc.docker_desktop_engine_ready());

    svc.open_windows_update().unwrap();
    assert_eq!(runner.snapshot().windows_update_calls, 1);

    // Legacy BIOS / policy refusal returns started=false and keeps journal.
    runner.configure(|s| s.firmware_restart_result = Err("legacy BIOS".to_owned()));
    let fw = svc.restart_to_firmware("a2").unwrap();
    assert!(!fw.started);
    assert!(fw.reopens);
    assert_eq!(journal.get().unwrap().step, "a2");

    // Non-Windows returns ERR_WINDOWS_ONLY.
    runner.configure(|s| s.firmware_supported = false);
    assert_eq!(svc.restart_to_firmware("a2").unwrap_err(), ERR_WINDOWS_ONLY);
}

#[test]
fn r33_setup_resume_matches_all_14_go_decide_vectors_and_command_cap() {
    // Go internal/setupresume/resume_test.go:12-62
    assert_eq!(
        command(WIN_EXE).unwrap(),
        format!("\"{WIN_EXE}\" --resume-setup")
    );
    assert!(command(r"\\server\share\CashPilot Desktop.exe").is_ok());
    for bad in [
        "CashPilot Desktop.exe",
        "/usr/bin/cashpilot",
        "",
        "C:\\a\"b\\CashPilot.exe",
        "C:\\a\nb\\CashPilot.exe",
    ] {
        assert!(command(bad).is_err(), "{bad:?} should be rejected");
    }
    let overhead = "\"\" --resume-setup".len();
    let fits = format!("C:\\{}", "a".repeat(MAX_COMMAND - overhead - 3));
    assert_eq!(command(&fits).unwrap().len(), MAX_COMMAND);
    assert!(command(&format!("{fits}a")).is_err());
    // Emoji is 2 UTF-16 code units.
    let wide = format!("C:\\{}\u{1F600}", "a".repeat(MAX_COMMAND - overhead - 4));
    assert!(command(&wide).is_err());
    assert!(VALUE_NAME.starts_with('!'));
    assert!(has_flag(&[WIN_EXE, "--resume-setup"]));
    assert!(has_flag(&["-resume-setup"]));
    assert!(!has_flag(&[WIN_EXE, "--daemon"]));

    // Go internal/setupresume/resume_test.go:90-135 (all 14 cases)
    let j_restart = SetupJournal {
        flow: FLOW_DOCKER.to_owned(),
        step: "a2".to_owned(),
        boot_time_before: "2026-11-25T07:59:58.5Z".to_owned(),
        exe_path: WIN_EXE.to_owned(),
        attempts: 1,
        finish: String::new(),
    };
    let j_signout = SetupJournal {
        flow: FLOW_DOCKER.to_owned(),
        step: "a8".to_owned(),
        boot_time_before: "2026-11-25T07:59:58.5Z".to_owned(),
        exe_path: WIN_EXE.to_owned(),
        attempts: 1,
        finish: FINISH_SIGNOUT.to_owned(),
    };
    let cases = [
        (
            None,
            "2026-11-25T08:00:00Z",
            false,
            false,
            true,
            false,
            "",
            false,
            false,
            false,
        ),
        (
            None,
            "2026-11-25T08:00:00Z",
            true,
            false,
            true,
            true,
            RESTARTED_UNKNOWN,
            false,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-25T07:59:58.5Z",
            false,
            false,
            true,
            true,
            RESTARTED_NO,
            true,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-25T07:59:59Z",
            false,
            false,
            true,
            true,
            RESTARTED_NO,
            true,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-25T08:30:00Z",
            true,
            false,
            true,
            true,
            RESTARTED_YES,
            false,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "",
            true,
            false,
            true,
            true,
            RESTARTED_UNKNOWN,
            false,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-24T08:00:00Z",
            false,
            false,
            true,
            true,
            RESTARTED_UNKNOWN,
            false,
            false,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-25T08:30:00Z",
            false,
            false,
            false,
            true,
            RESTARTED_YES,
            false,
            true,
            false,
        ),
        (
            Some(&j_restart),
            "2026-11-25T07:59:58.5Z",
            false,
            false,
            false,
            true,
            RESTARTED_NO,
            true,
            true,
            false,
        ),
        (
            Some(&j_signout),
            "2026-11-25T07:59:58.5Z",
            false,
            false,
            true,
            true,
            RESTARTED_NO,
            true,
            false,
            false,
        ),
        (
            Some(&j_signout),
            "2026-11-25T07:59:58.5Z",
            true,
            false,
            true,
            true,
            RESTARTED_NO,
            false,
            false,
            true,
        ),
        (
            Some(&j_signout),
            "2026-11-25T08:30:00Z",
            true,
            false,
            true,
            true,
            RESTARTED_YES,
            false,
            false,
            false,
        ),
        (
            Some(&j_signout),
            "2026-11-25T07:59:58.5Z",
            false,
            true,
            true,
            true,
            RESTARTED_NO,
            false,
            false,
            true,
        ),
        (
            Some(&j_restart),
            "2026-11-25T07:59:58.5Z",
            false,
            true,
            true,
            true,
            RESTARTED_NO,
            true,
            false,
            false,
        ),
    ];
    for (idx, (j, boot, flag, token, exists_val, active, rest, rearm, moved, signed_in)) in
        cases.into_iter().enumerate()
    {
        let v = decide(j, boot, flag, token, Some(move |_: &str| exists_val));
        assert_eq!(v.active, active, "case {idx} active");
        assert_eq!(v.restarted, rest, "case {idx} restarted");
        assert_eq!(v.rearm, rearm, "case {idx} rearm");
        assert_eq!(v.exe_moved, moved, "case {idx} exe_moved");
        assert_eq!(v.signed_in, signed_in, "case {idx} signed_in");
        // Ensure `rearm` is omitted from JSON (Go `json:"-"`).
        let json = serde_json::to_value(&v).unwrap();
        assert!(json.get("rearm").is_none());
    }
}

#[test]
fn r34_cancel_setup_disarms_before_clearing_journal() {
    let (svc, _, run_once, journal) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    svc.begin_restart("a2").unwrap();
    svc.set_resume_flag(true);

    // Failed disarm keeps journal and returns disarmFailed error.
    run_once.set_disarm_error(Some("access denied".to_owned()));
    let err = svc.cancel_setup().unwrap_err();
    assert!(err.contains("RunOnce"));
    assert!(journal.get().is_some());

    // Succeeding disarm clears journal and resume flag.
    run_once.set_disarm_error(None);
    svc.cancel_setup().unwrap();
    assert!(journal.get().is_none());
    assert!(!svc.setup_resume().active);
}

// ============================================================================
// CARRIED E: Credential Manager error 1312 (ERROR_NO_SUCH_LOGON_SESSION)
// ============================================================================

#[test]
fn carried_e_error_1312_gives_needs_signed_in_session_and_never_mints() {
    let creds = FakeCredentialManager::with_read_error(WIN32_ERROR_NO_SUCH_LOGON_SESSION);
    let mut minted = false;
    let state = load_or_mint_master_key(&creds, false, || {
        minted = true;
        Secret::new(String::from_utf8(vec![b'x'; 32]).unwrap())
    });

    assert!(state.is_needs_signed_in_session());
    assert!(!state.is_existing_key_unreadable());
    assert!(!state.may_mint_new_key());
    assert!(!minted, "1312 must never mint a new key");
    assert_eq!(
        creds.write_calls(),
        0,
        "1312 must perform zero Credential Manager writes"
    );

    let view = state.view();
    assert_eq!(view.state, "needs-signed-in-session");
    assert_eq!(view.win32_code, Some(1312));
    assert!(view.message.contains("signed-in Windows session"));

    // Also verify integration with desktop-runtime's windows_cred_read_via error mapping.
    let rt_err =
        windows_cred_read_via(KEYRING_SERVICE, ACCOUNT_MASTER_KEY, |_| Err(1312)).unwrap_err();
    let classified = classify_desktop_keychain_error(&rt_err);
    assert!(classified.is_needs_signed_in_session());
    assert!(!classified.is_existing_key_unreadable());

    // Contrast: non-1312 error (e.g. Win32 error 5 access denied) is ExistingKeyUnreadable
    // and also never mints.
    let denied = FakeCredentialManager::with_read_error(5);
    let st_denied = load_or_mint_master_key(&denied, false, || {
        Secret::new(String::from_utf8(vec![b'y'; 32]).unwrap())
    });
    assert!(st_denied.is_existing_key_unreadable());
    assert!(!st_denied.is_needs_signed_in_session());
    assert_eq!(denied.write_calls(), 0);

    // Missing (1168) with ciphertext present refuses (no-mint rule).
    let empty = FakeCredentialManager::new();
    let st_cipher = load_or_mint_master_key(&empty, true, || {
        Secret::new(String::from_utf8(vec![b'z'; 32]).unwrap())
    });
    assert!(st_cipher.is_existing_key_unreadable());
    assert_eq!(empty.write_calls(), 0);

    // Missing (1168) without ciphertext mints and writes once.
    let generated = String::from_utf8(vec![b'm'; 32]).unwrap();
    let st_mint = load_or_mint_master_key(&empty, false, || Secret::new(generated.clone()));
    assert_eq!(empty.write_calls(), 1);
    assert!(matches!(st_mint, MasterKeySessionState::Loaded(s) if s.expose() == generated));
    let target = windows_target_name(KEYRING_SERVICE, ACCOUNT_MASTER_KEY);
    assert_eq!(empty.read_generic(&target).unwrap(), generated.as_bytes());
    let _ = KeychainError::NotFound;
}

// ============================================================================
// CARRIED F: WSL2 Docker Engine discovery & preflight message
// ============================================================================

#[test]
fn carried_f_discovers_wsl2_docker_engine_and_offers_as_runtime() {
    // Realistic UTF-16LE (with BOM) `wsl -l -v` output.
    let text = "  NAME                   STATE           VERSION\r\n\
                * docker-desktop         Stopped         2\r\n\
                  Ubuntu-24.04           Running         2\r\n\
                  Debian                 Running         1\r\n";
    let mut utf16le = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        utf16le.extend_from_slice(&u.to_le_bytes());
    }

    let parsed = parse_wsl_list_verbose(&utf16le);
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].name, "docker-desktop");
    assert!(parsed[0].is_default);
    assert!(parsed[0].is_docker_desktop_internal());
    assert_eq!(parsed[1].name, "Ubuntu-24.04");
    assert!(parsed[1].is_running_wsl2());
    assert_eq!(parsed[2].version, 1);
    assert!(!parsed[2].is_running_wsl2());

    let mut fake_wsl = FakeWslEngineProbe {
        list_output: Ok(utf16le),
        engines: std::collections::BTreeMap::new(),
    };
    fake_wsl.engines.insert(
        "Ubuntu-24.04".to_owned(),
        WslDistroEngineInfo {
            os_type: "linux".to_owned(),
            server_version: "27.3.1".to_owned(),
            host: "wsl://Ubuntu-24.04/var/run/docker.sock".to_owned(),
            gpu_available: true,
        },
    );

    let disc = discover_wsl_docker_engine(&fake_wsl);
    assert!(disc.preflight_message.is_empty());
    let engine = disc.engine.expect("should find Ubuntu-24.04 engine");
    assert_eq!(engine.distro, "Ubuntu-24.04");
    assert_eq!(engine.version, "27.3.1");
    assert!(engine.gpu_available);

    // Wired into WinSetupService::check_runtime when Docker Desktop is unavailable.
    let offline = RuntimeStatus {
        available: false,
        reason: REASON_NOT_RUNNING.to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc, _, _, _) = make_service("windows", ready_windows_facts(), offline);
    let svc = svc.with_wsl_probe(Arc::new(fake_wsl));
    let rt = svc.check_runtime();
    assert!(rt.available);
    assert_eq!(rt.kind, "wsl2-docker");
    assert_eq!(rt.reason, REASON_RUNNING);
    assert_eq!(rt.context, "wsl:Ubuntu-24.04");
    assert_eq!(rt.version, "27.3.1");
    assert!(rt.message.contains("GPU available"));
}

#[test]
fn carried_f_no_engine_shows_signed_in_session_preflight_message() {
    let fake_wsl = FakeWslEngineProbe::empty();
    let disc = discover_wsl_docker_engine(&fake_wsl);
    assert!(disc.engine.is_none());
    assert_eq!(
        disc.preflight_message,
        PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION
    );

    let offline = RuntimeStatus {
        available: false,
        reason: REASON_NOT_RUNNING.to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc, _, _, _) = make_service("windows", ready_windows_facts(), offline);
    let svc = svc.with_wsl_probe(Arc::new(fake_wsl));
    let rt = svc.check_runtime();
    assert!(!rt.available);
    assert_eq!(rt.message, PREFLIGHT_NO_ENGINE_SIGNED_IN_SESSION);
}
