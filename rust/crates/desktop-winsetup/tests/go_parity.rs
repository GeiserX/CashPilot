//! Go fixed-vector parity tests for B19g (rows R22–R34, CARRIED E, and CARRIED F).
//!
//! Reference: CashPilot-Desktop `9aeb83bc`.

use cashpilot_desktop_app::RuntimeStatus;
use cashpilot_desktop_runtime::keychain::{
    KeychainBackend, KeychainError, MasterKeyError, Secret, resolve_master_key,
    windows_cred_read_via,
};
use cashpilot_desktop_winsetup::*;
use std::io::{self, Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const WIN_EXE: &str =
    r"C:\Users\ana\AppData\Local\Programs\CashPilot Desktop\CashPilot Desktop.exe";
const LONG_SID: &str = "S-1-5-21-3623811015-3361044348-30300820-1013";

/// Minimal temp directory helper (avoids unused `tempfile` dev-dependency, m8).
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("cp-winsetup-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
        Self { path: canonical }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// In-memory bidirectional stream for testing real HTTP `GET /_ping` parsing (M1/M2).
struct FakePipeStream {
    written: Vec<u8>,
    response: Cursor<Vec<u8>>,
}

impl FakePipeStream {
    fn new(response: &[u8]) -> Self {
        Self {
            written: Vec::new(),
            response: Cursor::new(response.to_vec()),
        }
    }
}

impl Read for FakePipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.response.read(buf)
    }
}

impl Write for FakePipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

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

fn make_service_from_probes(
    goos: &str,
    probes: Arc<dyn HostProbes>,
    status: RuntimeStatus,
) -> (
    WinSetupService,
    Arc<FakeSetupRunner>,
    Arc<FakeRunOnceStore>,
    Arc<MemoryJournalStore>,
) {
    let goos_owned = goos.to_owned();
    let cache = Arc::new(HostFactsCache::new(Arc::new(move || {
        snapshot(Arc::clone(&probes), &goos_owned, Duration::from_secs(2))
    })));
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
    let probes = Arc::new(FakeHostProbes {
        supported: facts.supported,
        facts,
        ..FakeHostProbes::default()
    });
    make_service_from_probes(goos, probes, status)
}

// ============================================================================
// R22: CheckRuntime, engine_state::classify, engine_local
// ============================================================================

#[test]
fn r22_local_docker_desktop_matches_go_vectors() {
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
fn r22_m1_m2_http_ping_stream_and_pipe_probing() {
    // M1 + M2: HTTP 200 with Ostype: linux succeeds; HTTP 500 (VM still starting)
    // is Unavailable, NEVER Ready!
    let mut ok_linux = FakePipeStream::new(
        b"HTTP/1.1 200 OK\r\nApi-Version: 1.47\r\nOstype: linux\r\nContent-Length: 2\r\n\r\nOK",
    );
    assert_eq!(
        http_ping_stream(&mut ok_linux),
        PipePingResult::Ok {
            os_type: "linux".to_owned()
        }
    );
    assert!(String::from_utf8_lossy(&ok_linux.written).starts_with("GET /_ping HTTP/1.1\r\n"));

    let mut starting_500 =
        FakePipeStream::new(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        http_ping_stream(&mut starting_500),
        PipePingResult::Unavailable
    );

    let mut ok_win =
        FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: windows\r\nContent-Length: 2\r\n\r\nOK");
    assert_eq!(
        http_ping_stream(&mut ok_win),
        PipePingResult::Ok {
            os_type: "windows".to_owned()
        }
    );

    // Pipe order + reason derivation.
    let mut visited = Vec::new();
    let reason = probe_docker_desktop_pipes(|host| {
        visited.push(host.to_owned());
        if host.ends_with("dockerDesktopLinuxEngine") {
            let mut s = FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK");
            http_ping_stream(&mut s)
        } else {
            PipePingResult::Unavailable
        }
    });
    assert_eq!(reason, REASON_RUNNING);
    assert_eq!(visited, vec!["npipe:////./pipe/dockerDesktopLinuxEngine"]);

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
    let (svc, _, _, _) = make_service("windows", ready_windows_facts(), runtime_status_running());
    let status = svc.check_runtime();
    assert!(status.available);
    assert_eq!(
        status.setup_task,
        "CashPilotClub is checking Docker Desktop on this PC."
    );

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
// R25: HostCheck, HostFacts, HostProbes, DockerSteps, M1, M5, m2, m6
// ============================================================================

#[test]
fn r25_host_facts_parsing_including_lossy_oem_cim_m6() {
    let utf16_line: Vec<u8> = "WSL version: 2.3.26.0\r\nKernel version: 5.15.167.4-1\r\n"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    assert_eq!(parse_wsl_version(&utf16_line), "2.3.26.0");

    assert_eq!(docker_backend(br#"{"wslEngineEnabled":true}"#), BACKEND_WSL);
    assert_eq!(
        docker_backend(br#"{"WslEngineEnabled":false}"#),
        BACKEND_HYPERV
    );
    assert_eq!(docker_backend(br#"{}"#), BACKEND_UNKNOWN);
    assert_eq!(docker_backend(b"not json"), BACKEND_UNKNOWN);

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

    // m6: invalid OEM code page bytes in manufacturer must NOT fail the whole CIM probe.
    let mut oem_json = br#"{"hypervisorPresent":false,"manufacturer":"Medion "#.to_vec();
    oem_json.push(0x9A); // invalid UTF-8 byte from Windows OEM code page
    oem_json.extend_from_slice(
        br#" AG","model":"Virtual Machine","lastBoot":"2026-11-25T07:59:58.5000000Z","architecture":9,"firmware":false,"slat":false,"wslFeature":1,"vmpFeature":2}"#,
    );
    let cim = parse_cim(&oem_json).expect("lossy CIM decode must handle OEM bytes");
    let mut f = HostFacts::unknown("windows");
    apply_processor_facts(&mut f, 0xAA64, true, true);
    cim.apply(&mut f);
    f.derive();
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
fn r25_m2_non_windows_host_check_serializes_steps_as_null() {
    let mac = HostFacts::unknown("darwin");
    let (svc, _, _, _) = make_service("darwin", mac, runtime_status_running());
    let hc = svc.host_check();
    assert!(hc.steps.is_none());
    let json = serde_json::to_value(&hc).unwrap();
    assert!(
        json["steps"].is_null(),
        "HostCheckResult.steps must serialize as JSON null outside Windows (m2)"
    );
}

#[test]
fn r25_m1_docker_probe_populates_desktop_engine_reason_even_with_remote_docker_host() {
    // M1: Even when DOCKER_HOST points at a remote engine (local == false), the
    // real docker probe pings Docker Desktop's own pipes and sets desktop_engine_reason,
    // so HostCheck recognizes Windows containers (a9) or Linux containers (setupFinished).
    let linux_probes = Arc::new(FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        pipe_pinger: Some(Arc::new(|host| {
            if host.ends_with("dockerDesktopLinuxEngine") {
                let mut s = FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK");
                http_ping_stream(&mut s)
            } else {
                PipePingResult::Unavailable
            }
        })),
        ..FakeHostProbes::default()
    });
    let remote_status = RuntimeStatus {
        available: true,
        reason: REASON_RUNNING.to_owned(),
        context: "remote-ssh".to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc, _, _, journal) = make_service_from_probes("windows", linux_probes, remote_status);
    let svc = svc.with_docker_host_env("tcp://10.0.0.5:2375");
    svc.begin_restart("a3").unwrap();
    let hc = svc.host_check();
    assert!(
        hc.setup_finished,
        "M1: local Docker Desktop pipe ping must finish setup even with remote DOCKER_HOST"
    );
    assert!(journal.get().is_none());
}

#[test]
fn r25_m5_run_command_bounded_kills_child_at_deadline() {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "ping -n 6 127.0.0.1 >NUL"]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "sleep 5"]);
        c
    };
    let start = Instant::now();
    let res = run_command_bounded(&mut cmd, Duration::from_millis(120));
    assert_eq!(res.unwrap_err(), BoundedExecError::TimedOut);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "bounded child must be killed at deadline, not waited to completion"
    );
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
    let mac = HostFacts::unknown("darwin");
    assert!(docker_steps(&mac, REASON_NOT_INSTALLED, true, "en").is_empty());

    let mut f = HostFacts::unknown("windows");
    f.supported = true;
    f.build = 19_044;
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
    assert!(steps.iter().all(|s| s.id != "a8"));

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

    run_once.set_disarm_error(Some("registry busy".to_owned()));
    let hc_fail = svc.host_check();
    assert!(!hc_fail.setup_finished);
    assert!(journal.get().is_some());

    run_once.set_disarm_error(None);
    let hc_ok = svc.host_check();
    assert!(hc_ok.setup_finished);
    assert!(journal.get().is_none());
}

// ============================================================================
// R26: RunSetupStep, elevated, setupsteps (including m1 byte-exact & Go tests, m9)
// ============================================================================

/// Ported from Go `internal/winvm/setupsteps_test.go:40-72` (m1).
fn hard_line_violations(script: &str) -> Vec<&'static str> {
    let lower = script.to_ascii_lowercase();
    let forbidden = [
        "--accept-license",
        "--accept-package-agreements",
        "--accept-source-agreements",
        "--silent",
        "--unregister",
        "--terminate",
        "--shutdown",
        "hypervisorlaunchtype','off'",
        "hypervisorlaunchtype off",
        "stop-computer",
        "restart-computer",
        "shutdown.exe",
    ];
    forbidden
        .into_iter()
        .filter(|needle| lower.contains(needle))
        .collect()
}

fn all_scripts() -> Vec<(&'static str, String)> {
    vec![
        ("wsl-install", setup_script(OP_WSL_INSTALL, false).unwrap()),
        (
            "wsl-install-web",
            setup_script(OP_WSL_INSTALL, true).unwrap(),
        ),
        ("wsl-update", setup_script(OP_WSL_UPDATE, false).unwrap()),
        ("wsl-update-web", setup_script(OP_WSL_UPDATE, true).unwrap()),
        (
            "docker-users",
            setup_script(OP_DOCKER_USERS, false).unwrap(),
        ),
        (
            "lanmanserver",
            setup_script(OP_LANMAN_SERVER, false).unwrap(),
        ),
        (
            "hypervisor",
            setup_script(OP_HYPERVISOR_LAUNCH, false).unwrap(),
        ),
        ("docker-install", docker_install_script()),
    ]
}

#[test]
fn r26_m1_scripts_are_byte_exact_and_pass_go_hard_line_and_command_line_tests() {
    // Byte-exact indentation checks that failed before m1 was fixed.
    let users = setup_script(OP_DOCKER_USERS, false).unwrap();
    assert!(
        users.contains("function ExitWith($err, [int]$fallback) {\n  $e = $err.Exception\n  while ($e) {\n    if ($e -is [System.ComponentModel.Win32Exception]) { exit $e.NativeErrorCode }\n"),
        "prelude indentation must match Go byte-for-byte"
    );
    assert!(
        users.contains("try { $group.Add($member) } catch {\n  $e = $_.Exception\n  while ($e -and -not ($e -is [System.Runtime.InteropServices.COMException])) { $e = $e.InnerException }\n  if (-not ($e -and $e.HResult -eq -2147023518)) { ExitWith $_ 1 }\n}\n"),
        "docker_users_script indentation must match Go byte-for-byte"
    );
    let hv = setup_script(OP_HYPERVISOR_LAUNCH, false).unwrap();
    assert!(
        hv.contains("try {\n  $opened = Invoke-CimMethod -Namespace root/wmi -ClassName BcdStore -MethodName OpenStore -Arguments @{ File = '' }\n  if ($opened.ReturnValue) {\n    $entry = Invoke-CimMethod -InputObject $opened.Store -MethodName OpenObject -Arguments @{ Id = '{fa926493-6f1c-4193-a414-58f0b2456d1e}' }\n    if ($entry.ReturnValue) {\n      $element = Invoke-CimMethod -InputObject $entry.Object -MethodName GetElement -Arguments @{ Type = [uint32]0x250000F0 }\n"),
        "hypervisor_script indentation must match Go byte-for-byte"
    );

    // Go TestNoSetupScriptCrossesAHardLine & TestTheHardLineCheckCanFail.
    for (name, s) in all_scripts() {
        let hits = hard_line_violations(&s);
        assert!(hits.is_empty(), "{name} crossed hard line: {hits:?}");
    }
    let wsl = setup_script(OP_WSL_INSTALL, false).unwrap();
    for bad in [
        docker_install_script().replace(
            "--override install",
            "--override 'install --accept-license'",
        ),
        docker_install_script().replace("--source winget", "--source winget --silent"),
        wsl.replace("'--no-distribution'", "'--unregister','Ubuntu'"),
        hv.replace("'auto'", "'off'"),
    ] {
        assert!(!hard_line_violations(&bad).is_empty());
    }

    // Go TestScriptsRunSystemToolsWithALimit.
    for op in [OP_WSL_INSTALL, OP_WSL_UPDATE, OP_HYPERVISOR_LAUNCH] {
        let s = setup_script(op, false).unwrap();
        assert!(s.contains("[Environment]::SystemDirectory"));
        assert!(s.contains("$code = Bounded "));
        assert!(s.contains(&format!("exit {EXIT_TIMEOUT}")));
        assert!(s.contains(&format!(") {}\n", tool_limit(op))));
    }

    // Go TestEveryScriptFitsOneCommandLine.
    for (name, s) in all_scripts() {
        for elevated in [false, true] {
            let args = elevated_args(&s, LONG_SID, elevated)
                .unwrap_or_else(|e| panic!("{name} elevated={elevated}: {e}"));
            let total: usize = args.iter().map(|a| a.len() + 1).sum();
            assert!(
                total <= MAX_COMMAND_LINE / 2,
                "{name} elevated={elevated}: {total} chars too near {MAX_COMMAND_LINE}"
            );
        }
    }
    assert!(elevated_args(&"#".repeat(20_000), LONG_SID, false).is_err());
}

#[test]
fn r26_m9_winget_restart_exit_code_is_unsigned_positive() {
    let res = restart_codes(Err(CommandError::ExitCode(WINGET_REBOOT_TO_FINISH))).unwrap();
    assert!(res.restart_needed);
    assert_eq!(res.exit_code, i64::from(WINGET_REBOOT_TO_FINISH));
    assert!(
        res.exit_code > 0,
        "winget exit code must not wrap negative (m9)"
    );
}

#[test]
fn r26_elevated_encoding_sid_and_args_match_go() {
    assert_eq!(encode_command("exit 0"), "ZQB4AGkAdAAgADAA");
    assert_eq!(
        windows_powershell_in(r"C:\Windows\System32\").unwrap(),
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    );
    assert!(windows_powershell_in("/usr/bin").is_err());

    assert!(is_valid_sid(LONG_SID));
    assert!(!is_valid_sid("S-1-5-21-123'; calc; #"));
    assert!(!is_valid_sid("not-a-sid"));

    let args_direct = elevated_args("exit 0", LONG_SID, true).unwrap();
    assert_eq!(args_direct[0], "-EncodedCommand");

    let args_uac = elevated_args("exit 0", LONG_SID, false).unwrap();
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
fn r26_run_setup_step_uses_real_pipe_ping_for_linux_engine_fallback() {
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

    assert!(svc.run_setup_step("nope", false).is_err());

    let stale = svc.run_setup_step(OP_LANMAN_SERVER, false).unwrap();
    assert_eq!(stale.state, OUTCOME_FAILED);
    assert!(stale.text.contains("Nothing ran"));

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

    // M1: Switch to Linux containers tested through the REAL pipe-ping probe path
    // (NOT hand-setting `desktop_engine_reason`).
    let win_probes = Arc::new(FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        pipe_pinger: Some(Arc::new(|host| {
            if host.ends_with("dockerDesktopWindowsEngine") {
                let mut s = FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: windows\r\n\r\nOK");
                http_ping_stream(&mut s)
            } else {
                PipePingResult::Unavailable
            }
        })),
        ..FakeHostProbes::default()
    });
    let win_status = RuntimeStatus {
        available: false,
        reason: REASON_WINDOWS_CONTAINERS.to_owned(),
        ..RuntimeStatus::default()
    };
    let (svc2, runner2, _, _) = make_service_from_probes("windows", win_probes, win_status);
    runner2.configure(|s| {
        s.switch_to_linux_outcome =
            RunOutcome::err(CommandError::Other(ERR_DOCKER_CLI_MISSING.to_owned()));
    });
    let sw = svc2.run_setup_step(OP_LINUX_ENGINE, false).unwrap();
    assert_eq!(sw.state, OUTCOME_FALLBACK);
    assert!(sw.text.contains("Switch to Linux containers"));
}

// ============================================================================
// R27–R34: RestartNow, SignOutNow, StartDockerDesktop (m3), EngineReady (M2),
//          OpenWindowsUpdate, RestartToFirmware, SetupResume (M6), CancelSetup
// ============================================================================

#[test]
fn r27_r28_restart_and_sign_out_require_matching_journal() {
    let (svc, runner, run_once, _) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    assert!(svc.restart_now().is_err());
    assert!(svc.sign_out_now().is_err());
    assert_eq!(runner.inspect(|s| s.restart_calls), 0);
    assert_eq!(runner.inspect(|s| s.sign_out_calls), 0);

    svc.begin_restart("a3").unwrap();
    assert!(svc.sign_out_now().is_err());
    svc.restart_now().unwrap();
    assert_eq!(runner.inspect(|s| s.restart_calls), 1);
    assert_eq!(run_once.state().arms, 2);

    svc.begin_finish("a8", FINISH_SIGNOUT).unwrap();
    svc.sign_out_now().unwrap();
    assert_eq!(runner.inspect(|s| s.sign_out_calls), 1);
}

#[test]
fn r29_m3_r30_m2_r31_r32_guide_actions_locale_and_http_ping_ready() {
    let (svc, runner, _, journal) =
        make_service("windows", ready_windows_facts(), runtime_status_running());

    // m3: StartDockerDesktop forwards the user's current locale, not hardcoded "en".
    svc.set_locale("es");
    svc.start_docker_desktop().unwrap();
    assert_eq!(
        runner.inspect(|s| s.launch_docker_locales.clone()),
        vec!["es"]
    );
    svc.set_locale("en");

    // M2: R30 uses real HTTP GET /_ping; HTTP 500 (VM starting) returns false,
    // HTTP 200 returns true.
    runner.configure(|s| {
        s.pipe_pinger = Some(Arc::new(|_| {
            let mut st = FakePipeStream::new(b"HTTP/1.1 500 Internal Server Error\r\n\r\n");
            http_ping_stream(&mut st)
        }));
    });
    assert!(
        !svc.docker_desktop_engine_ready(),
        "M2: HTTP 500 from named pipe must NOT report engine ready"
    );

    runner.configure(|s| {
        s.pipe_pinger = Some(Arc::new(|host| {
            if host.ends_with("dockerDesktopLinuxEngine") {
                let mut st = FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK");
                http_ping_stream(&mut st)
            } else {
                PipePingResult::Unavailable
            }
        }));
    });
    assert!(svc.docker_desktop_engine_ready());

    svc.open_windows_update().unwrap();
    assert_eq!(runner.inspect(|s| s.windows_update_calls), 1);

    runner.configure(|s| s.firmware_restart_result = Err("legacy BIOS".to_owned()));
    let fw = svc.restart_to_firmware("a2").unwrap();
    assert!(!fw.started);
    assert!(fw.reopens);
    assert_eq!(journal.get().unwrap().step, "a2");

    runner.configure(|s| s.firmware_supported = false);
    assert_eq!(svc.restart_to_firmware("a2").unwrap_err(), ERR_WINDOWS_ONLY);
}

#[test]
fn r33_m6_config_journal_store_persists_across_restart() {
    let dir = TempDir::new("journal-m6");
    let boot_before = ready_windows_facts();
    let probes1 = Arc::new(FakeHostProbes {
        supported: true,
        facts: boot_before.clone(),
        ..FakeHostProbes::default()
    });
    let cache1 = Arc::new(HostFactsCache::new(Arc::new(move || {
        snapshot(Arc::clone(&probes1), "windows", Duration::from_secs(2))
    })));
    let svc1 = WinSetupService::new(
        "windows",
        "en",
        cache1,
        Arc::new(runtime_status_running),
        Arc::new(FakeSetupRunner::new()),
        Arc::new(FakeRunOnceStore::new()),
        Arc::new(ConfigJournalStore::new(&dir.path)),
    )
    .with_current_exe(WIN_EXE);
    svc1.begin_restart("a3").unwrap();

    // Verify `setupJournal` is written into config.json on disk.
    let raw = std::fs::read_to_string(dir.path.join("config.json")).expect("config.json written");
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["setupJournal"]["step"], "a3");
    assert_eq!(parsed["setupJournal"]["flow"], FLOW_DOCKER);

    // Simulate a restart: brand-new WinSetupService on the same app dir with a newer boot time.
    let mut boot_after = boot_before;
    boot_after.last_boot = "2026-11-25T08:30:00Z".to_owned();
    let probes2 = Arc::new(FakeHostProbes {
        supported: true,
        facts: boot_after,
        ..FakeHostProbes::default()
    });
    let cache2 = Arc::new(HostFactsCache::new(Arc::new(move || {
        snapshot(Arc::clone(&probes2), "windows", Duration::from_secs(2))
    })));
    let svc2 = WinSetupService::new(
        "windows",
        "en",
        cache2,
        Arc::new(runtime_status_running),
        Arc::new(FakeSetupRunner::new()),
        Arc::new(FakeRunOnceStore::new()),
        Arc::new(ConfigJournalStore::new(&dir.path)),
    )
    .with_current_exe(WIN_EXE)
    .with_resume_flag(true)
    .with_file_exists(Arc::new(|_| true));

    let view = svc2.setup_resume();
    assert!(view.active);
    assert_eq!(view.step, "a3");
    assert_eq!(view.restarted, RESTARTED_YES);

    // CancelSetup removes `setupJournal` from config.json.
    svc2.cancel_setup().unwrap();
    let raw_after = std::fs::read_to_string(dir.path.join("config.json")).unwrap();
    let parsed_after: serde_json::Value = serde_json::from_str(&raw_after).unwrap();
    assert!(parsed_after.get("setupJournal").is_none());
}

#[test]
fn r33_setup_resume_matches_all_14_go_decide_vectors_and_command_cap() {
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
    let wide = format!("C:\\{}\u{1F600}", "a".repeat(MAX_COMMAND - overhead - 4));
    assert!(command(&wide).is_err());
    assert!(VALUE_NAME.starts_with('!'));
    assert!(has_flag(&[WIN_EXE, "--resume-setup"]));
    assert!(has_flag(&["-resume-setup"]));
    assert!(!has_flag(&[WIN_EXE, "--daemon"]));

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

    run_once.set_disarm_error(Some("access denied".to_owned()));
    let err = svc.cancel_setup().unwrap_err();
    assert!(err.contains("RunOnce"));
    assert!(journal.get().is_some());

    run_once.set_disarm_error(None);
    svc.cancel_setup().unwrap();
    assert!(journal.get().is_none());
    assert!(!svc.setup_resume().active);
}

// ============================================================================
// CARRIED E (M3): Production desktop-runtime resolve_master_key on error 1312
// ============================================================================

struct Win32CodeKeychainBackend {
    read_code: u32,
    set_calls: AtomicUsize,
}

impl KeychainBackend for Win32CodeKeychainBackend {
    fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
        windows_cred_read_via(service, account, |_| Err(self.read_code))
    }

    fn set(&self, _service: &str, _account: &str, _value: &Secret) -> Result<(), KeychainError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn delete(&self, _service: &str, _account: &str) -> Result<(), KeychainError> {
        Ok(())
    }

    fn is_always_present(&self) -> bool {
        true
    }
}

#[test]
fn carried_e_m3_production_resolve_master_key_1312_needs_signed_in_session() {
    let dir = TempDir::new("carried-e-1312");
    let backend = Win32CodeKeychainBackend {
        read_code: WIN32_ERROR_NO_SUCH_LOGON_SESSION,
        set_calls: AtomicUsize::new(0),
    };

    // Both without ciphertext AND with ciphertext, production resolve_master_key
    // must return MasterKeyError::NeedsSignedInSession, NEVER "unreadable", and
    // NEVER mint or write a key.
    for has_ciphertext in [false, true] {
        let err = resolve_master_key(&backend, &dir.path, has_ciphertext, true)
            .expect_err("1312 must refuse");
        assert!(
            matches!(err, MasterKeyError::NeedsSignedInSession(_)),
            "has_ciphertext={has_ciphertext}: got {err:?}, expected NeedsSignedInSession"
        );
        let msg = err.to_string();
        assert!(
            !msg.to_ascii_lowercase().contains("unreadable"),
            "1312 must never report 'existing key unreadable': {msg}"
        );
        assert!(msg.contains("signed-in Windows session"));
        assert_eq!(backend.set_calls.load(Ordering::SeqCst), 0);
        assert!(!dir.path.join(".credential_key").exists());

        let view = MasterKeySessionView::from_master_key_error(&err);
        assert_eq!(view.state, "needs-signed-in-session");
        assert_eq!(view.win32_code, Some(1312));
    }

    // Contrast: Win32 error 5 (access denied) stays KeychainLocked / existing-key-unreadable.
    let denied = Win32CodeKeychainBackend {
        read_code: 5,
        set_calls: AtomicUsize::new(0),
    };
    let err_denied = resolve_master_key_for_session(&denied, &dir.path, false, true).unwrap_err();
    assert!(matches!(err_denied, MasterKeyError::KeychainLocked(_)));
    assert_eq!(
        MasterKeySessionView::from_master_key_error(&err_denied).state,
        "existing-key-unreadable"
    );
    assert_eq!(denied.set_calls.load(Ordering::SeqCst), 0);
}

// ============================================================================
// CARRIED F (C1 + M4 + m10): Cache-only CheckRuntime, WSL offer, i18n preflight
// ============================================================================

struct CountingWslProbe {
    inner: FakeWslEngineProbe,
    list_calls: AtomicUsize,
}

impl WslEngineProbe for CountingWslProbe {
    fn list_distros_raw(&self, timeout: Duration) -> Result<Vec<u8>, String> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list_distros_raw(timeout)
    }

    fn probe_distro_engine(
        &self,
        distro: &str,
        timeout: Duration,
    ) -> Result<Option<WslDistroEngineInfo>, String> {
        self.inner.probe_distro_engine(distro, timeout)
    }
}

#[test]
fn carried_f_c1_wsl_engine_is_offered_separately_and_check_runtime_stays_cache_only() {
    let text = "  NAME                   STATE           VERSION\r\n\
                * docker-desktop         Stopped         2\r\n\
                  Ubuntu-24.04           Running         2\r\n\
                  Debian                 Running         1\r\n";
    let mut utf16le = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        utf16le.extend_from_slice(&u.to_le_bytes());
    }

    let mut inner = FakeWslEngineProbe {
        list_output: Ok(utf16le),
        engines: std::collections::BTreeMap::new(),
    };
    inner.engines.insert(
        "Ubuntu-24.04".to_owned(),
        WslDistroEngineInfo {
            os_type: "linux".to_owned(),
            server_version: "27.3.1".to_owned(),
            docker_host: None,
            gpu_available: true,
        },
    );
    let counting = Arc::new(CountingWslProbe {
        inner,
        list_calls: AtomicUsize::new(0),
    });

    let mut facts = ready_windows_facts();
    facts.docker_desktop_running = Tri::No;
    facts.derive();
    let probes = Arc::new(FakeHostProbes {
        supported: true,
        facts,
        wsl_probe: Some(Arc::clone(&counting) as Arc<dyn WslEngineProbe>),
        ..FakeHostProbes::default()
    });

    // Build a realistic classify() unavailable status (non-empty message!).
    let (reason, msg) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            tools: true,
            host: HostHints {
                docker_installed: HINT_YES.to_owned(),
                docker_started: HINT_YES.to_owned(),
                docker_running: HINT_NO.to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    let offline = RuntimeStatus {
        available: false,
        reason: reason.to_owned(),
        message: msg,
        ..RuntimeStatus::default()
    };

    let (svc, _, _, _) = make_service_from_probes("windows", probes, offline);

    // C1: CheckRuntime BEFORE HostCheck must never invoke wsl.exe.
    let before = svc.check_runtime();
    assert!(!before.available);
    assert_eq!(counting.list_calls.load(Ordering::SeqCst), 0);

    // HostCheck runs the bounded WSL probe once and caches the offer.
    let hc = svc.host_check();
    assert_eq!(counting.list_calls.load(Ordering::SeqCst), 1);
    assert!(
        !hc.runtime.available,
        "C1: unreachable WSL2 engine must NOT claim runtime.available=true"
    );
    let offer = hc
        .wsl_engine_offer
        .expect("Ubuntu-24.04 engine should be offered");
    assert_eq!(offer.distro, "Ubuntu-24.04");
    assert_eq!(offer.version, "27.3.1");
    assert!(offer.gpu_available);
    assert!(!offer.reachable);
    assert!(offer.docker_host.is_none());

    // Calling CheckRuntime repeatedly stays cache-only (0 additional WSL calls) and
    // never fakes available=true.
    for _ in 0..3 {
        let rt = svc.check_runtime();
        assert!(!rt.available);
        assert_ne!(rt.reason, REASON_RUNNING);
        assert!(!rt.context.starts_with("wsl:"));
    }
    assert_eq!(counting.list_calls.load(Ordering::SeqCst), 1);
    assert_eq!(svc.wsl_engine_offer(), Some(offer));
}

#[test]
fn carried_f_m4_preflight_line_appears_with_real_classify_message_and_i18n_key() {
    let preflight = wsl_no_engine_preflight("en");
    assert_ne!(
        preflight, KEY_WSL_NO_ENGINE_PREFLIGHT,
        "M4: i18n key must exist in desktop_messages.json"
    );
    assert!(preflight.contains("signed-in Windows session"));

    let (reason, real_classify_msg) = classify(
        "en",
        &DockerEvidence {
            goos: "windows".to_owned(),
            tools: true,
            host: HostHints {
                docker_installed: HINT_YES.to_owned(),
                docker_started: HINT_YES.to_owned(),
                docker_running: HINT_NO.to_owned(),
                ..HostHints::default()
            },
            ..DockerEvidence::default()
        },
    );
    assert!(!real_classify_msg.is_empty());

    let mut facts = ready_windows_facts();
    facts.docker_desktop_running = Tri::No;
    facts.derive();
    let probes = Arc::new(FakeHostProbes {
        supported: true,
        facts,
        wsl_probe: Some(Arc::new(FakeWslEngineProbe::empty())),
        ..FakeHostProbes::default()
    });
    let offline = RuntimeStatus {
        available: false,
        reason: reason.to_owned(),
        message: real_classify_msg.clone(),
        ..RuntimeStatus::default()
    };
    let (svc, _, _, _) = make_service_from_probes("windows", probes, offline);

    // M4: Even though classify() produced a non-empty message, the localized
    // preflight line MUST appear in both HostCheck and CheckRuntime.
    let hc = svc.host_check();
    assert!(!hc.runtime.available);
    assert_eq!(hc.wsl_preflight, preflight);
    assert!(hc.runtime.message.contains(&real_classify_msg));
    assert!(hc.runtime.message.contains(&preflight));

    let rt = svc.check_runtime();
    assert!(!rt.available);
    assert!(rt.message.contains(&real_classify_msg));
    assert!(rt.message.contains(&preflight));
}
