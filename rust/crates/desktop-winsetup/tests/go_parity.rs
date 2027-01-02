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
use std::path::{Path, PathBuf};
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

impl FakePipeStream {
    /// Response bytes the client never read.
    fn unread(&self) -> usize {
        self.response.get_ref().len() - self.response.position() as usize
    }
}

/// A stream that hands out its response one small piece per read, then reports
/// the deadline (`TimedOut`) instead of EOF, like a pipe whose body stalls.
struct TrickleStream {
    pieces: std::collections::VecDeque<Vec<u8>>,
    written: Vec<u8>,
}

impl Read for TrickleStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.pieces.pop_front() {
            Some(p) => {
                buf[..p.len()].copy_from_slice(&p);
                Ok(p.len())
            }
            None => Err(io::Error::new(io::ErrorKind::TimedOut, "deadline")),
        }
    }
}

impl Write for TrickleStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// moby's ping over canned connections: the HEAD connection answers `head`, the GET
/// connection answers `get`. Returns the result and the request lines sent.
fn ping_canned2(head: &[u8], get: &[u8]) -> (PipePingResult, Vec<String>) {
    let answers = std::cell::RefCell::new(vec![get.to_vec(), head.to_vec()]);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sent_in = std::rc::Rc::clone(&sent);
    struct Recording {
        inner: FakePipeStream,
        sent: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    }
    impl Read for Recording {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }
    impl Write for Recording {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let line = String::from_utf8_lossy(buf);
            self.sent
                .borrow_mut()
                .push(line.lines().next().unwrap_or("").to_owned());
            self.inner.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let res = ping_with_connect(|| {
        let next = answers.borrow_mut().pop().expect("at most two connections");
        Ok::<_, PipeConnectError>(Recording {
            inner: FakePipeStream::new(&next),
            sent: std::rc::Rc::clone(&sent_in),
        })
    });
    let lines = sent.borrow().clone();
    (res, lines)
}

/// [`ping_canned2`] with one canned answer for both requests.
fn ping_canned(resp: &[u8]) -> PipePingResult {
    ping_canned2(resp, resp).0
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
        snapshot(Arc::clone(&probes), &goos_owned, PROBE_TIMEOUT)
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
    // A GET response is read to its end: headers, then the Content-Length body.
    let mut ok_linux = FakePipeStream::new(
        b"HTTP/1.1 200 OK\r\nApi-Version: 1.47\r\nOstype: linux\r\nContent-Length: 2\r\n\r\nOK",
    );
    let resp = http_ping_stream(&mut ok_linux, "GET").unwrap();
    assert_eq!((resp.status, resp.os_type.as_str()), (200, "linux"));
    assert_eq!(
        ok_linux.unread(),
        0,
        "the body must be read, not left on the pipe"
    );
    assert!(String::from_utf8_lossy(&ok_linux.written).starts_with("GET /_ping HTTP/1.1\r\n"));

    // A body that arrives in pieces after the headers is still read to the end.
    let mut trickle = TrickleStream {
        pieces: [
            &b"HTTP/1.1 200 OK\r\nOstype: linux\r\nContent-Length: 6\r\n\r\n"[..],
            b"OK",
            b"OK",
            b"OK",
        ]
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect(),
        written: Vec::new(),
    };
    assert_eq!(http_ping_stream(&mut trickle, "GET").unwrap().status, 200);
    assert!(trickle.pieces.is_empty(), "every body piece must be read");

    // Chunked framing is read to the zero-size chunk; no read past it.
    let mut chunked = FakePipeStream::new(
        b"HTTP/1.1 200 OK\r\nOstype: linux\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nOK\r\n0\r\n\r\n",
    );
    assert_eq!(
        http_ping_stream(&mut chunked, "GET").unwrap().os_type,
        "linux"
    );
    assert_eq!(chunked.unread(), 0);

    // No Content-Length: read to EOF (Connection: close).
    let mut to_eof = FakePipeStream::new(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK and more");
    http_ping_stream(&mut to_eof, "GET").unwrap();
    assert_eq!(to_eof.unread(), 0);

    // A HEAD response has no body, whatever Content-Length says.
    let mut head = TrickleStream {
        pieces: [&b"HTTP/1.1 200 OK\r\nOstype: linux\r\nContent-Length: 2\r\n\r\n"[..]]
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect(),
        written: Vec::new(),
    };
    assert_eq!(http_ping_stream(&mut head, "HEAD").unwrap().status, 200);
    assert!(String::from_utf8_lossy(&head.written).starts_with("HEAD /_ping HTTP/1.1\r\n"));

    // A body that stalls past the deadline: the headers already decided (moby reads
    // the headers, then only discards the body until the context ends).
    let mut stalled = TrickleStream {
        pieces: [&b"HTTP/1.1 200 OK\r\nOstype: windows\r\nContent-Length: 2\r\n\r\n"[..]]
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect(),
        written: Vec::new(),
    };
    assert_eq!(
        http_ping_stream(&mut stalled, "GET").unwrap().os_type,
        "windows"
    );
    // Headers that never complete are an error.
    let mut no_head = TrickleStream {
        pieces: [&b"HTTP/1.1 200 OK\r\nOst"[..]]
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect(),
        written: Vec::new(),
    };
    assert!(http_ping_stream(&mut no_head, "GET").is_err());

    // moby client v0.6.4 ping.go:108-144: HEAD 200 succeeds without a GET.
    let ok = b"HTTP/1.1 200 OK\r\nOstype: linux\r\nContent-Length: 0\r\n\r\n";
    let (res, sent) = ping_canned2(ok, ok);
    assert_eq!(
        res,
        PipePingResult::Ok {
            os_type: "linux".to_owned()
        }
    );
    assert_eq!(sent, vec!["HEAD /_ping HTTP/1.1"]);
    // HEAD not 200 -> GET; GET 2xx/3xx succeeds (checkResponseErr).
    let not_allowed = b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n";
    let (res, sent) = ping_canned2(
        not_allowed,
        b"HTTP/1.1 200 OK\r\nOstype: windows\r\nContent-Length: 2\r\n\r\nOK",
    );
    assert_eq!(
        res,
        PipePingResult::Ok {
            os_type: "windows".to_owned()
        }
    );
    assert_eq!(sent, vec!["HEAD /_ping HTTP/1.1", "GET /_ping HTTP/1.1"]);
    let (res, _) = ping_canned2(
        not_allowed,
        b"HTTP/1.1 204 No Content\r\nOstype: linux\r\n\r\n",
    );
    assert_eq!(
        res,
        PipePingResult::Ok {
            os_type: "linux".to_owned()
        }
    );
    // HTTP 500 (VM still starting) on both: never ready.
    let starting = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 8\r\n\r\nstarting";
    assert_eq!(ping_canned(starting), PipePingResult::Unavailable);
    assert_eq!(
        parse_ping_http_response(starting),
        PipePingResult::Unavailable
    );
    // An open refused with access denied is PermissionDenied.
    assert_eq!(
        ping_with_connect(|| Err::<FakePipeStream, _>(PipeConnectError::PermissionDenied)),
        PipePingResult::PermissionDenied
    );

    // Pipe order + reason derivation.
    let mut visited = Vec::new();
    let reason = probe_docker_desktop_pipes(|host| {
        visited.push(host.to_owned());
        if host.ends_with("dockerDesktopLinuxEngine") {
            ping_canned(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK")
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
        "CashPilot Club is checking Docker Desktop on this PC."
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

    // A machine is what macOS and Windows need. On Linux Podman runs by itself, and the
    // app looks for the socket of the user's own Podman.
    let podman = |guides: &[InstallGuide]| {
        let guide = guides.iter().find(|g| g.id == "podman").unwrap();
        guide.commands.clone().unwrap()
    };
    assert_eq!(podman(&win), ["podman machine init --now"]);
    assert_eq!(podman(&mac), ["podman machine init --now"]);
    let linux_podman = podman(&linux);
    assert!(!linux_podman.iter().any(|c| c.contains("podman machine")));
    for install in [
        "sudo apt-get update &&\nsudo apt-get install podman",
        "dnf install podman",
        "pacman -S podman",
    ] {
        assert!(
            linux_podman.iter().any(|c| c.contains(install)),
            "{install}"
        );
    }
    assert_eq!(
        linux_podman.last().unwrap(),
        "# After the installation\nsystemctl --user enable --now podman.socket"
    );

    let json_val = serde_json::to_value(&win[0]).unwrap();
    assert_eq!(json_val["id"], "docker-desktop-windows");
    assert_eq!(json_val["name"], "Docker Desktop");
    assert!(json_val["commands"].is_null());
}

/// Each box of the guide is copied whole. It must run as it stands on a system that has
/// no Docker source yet, and end with a Docker that the user may use.
#[test]
fn linux_docker_commands_work_on_a_clean_system() {
    let linux = install_guides_for_os("linux", "en");
    let boxes = linux[0].commands.clone().unwrap();

    for (system, source) in [
        ("Ubuntu", "https://download.docker.com/linux/ubuntu"),
        ("Debian", "https://download.docker.com/linux/debian"),
        ("Fedora", "https://download.docker.com/linux/fedora"),
    ] {
        let found = boxes
            .iter()
            .find(|c| c.starts_with(&format!("# {system}\n")))
            .unwrap_or_else(|| panic!("no commands for {system}: {boxes:#?}"));
        let added = found
            .find(source)
            .unwrap_or_else(|| panic!("{system}: Docker's source is not added: {found}"));
        let installed = found.find("install docker-ce ").unwrap();
        assert!(added < installed, "{system}: the source comes first");
    }

    // Fedora and Arch install Docker without starting it.
    for system in ["Fedora", "Arch"] {
        let found = boxes
            .iter()
            .find(|c| c.starts_with(&format!("# {system}\n")))
            .unwrap();
        assert!(
            found.ends_with("sudo systemctl enable --now docker"),
            "{found}"
        );
    }

    assert_eq!(
        boxes.last().unwrap(),
        "# After the installation\nsudo usermod -aG docker $USER"
    );
    // A label that is not a comment breaks the copied command.
    for guide in &linux {
        for command in guide.commands.iter().flatten() {
            let first = command
                .lines()
                .find(|line| !line.starts_with('#'))
                .unwrap()
                .split(' ')
                .next()
                .unwrap();
            assert!(["sudo", "systemctl"].contains(&first), "{command}");
        }
    }
}

#[test]
fn r24_managed_runtime_plan_matches_go_verbatim_vector() {
    let plan = managed_runtime_roadmap();
    let json = serde_json::to_value(&plan).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "summary": "CashPilot Club will first support existing Docker-compatible runtimes, then add a managed VM appliance so untrusted passive-income containers can run away from the host OS.",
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
                ping_canned(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK")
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
    assert!(docker_steps(&mac, REASON_NOT_INSTALLED, true, false, "en").is_empty());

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

    let steps = docker_steps(&f, REASON_NOT_INSTALLED, true, false, "en");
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
    let hv_steps = docker_steps(&f, REASON_ACCESS_DENIED, true, false, "en");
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

/// The two texts of the screens themselves are in dockerguide_render_check.mjs and
/// onboarding_render_check.mjs.
#[test]
fn an_app_without_docker_is_promised_only_when_this_version_has_one() {
    let mut facts = ready_windows_facts();
    facts.firmware = Tri::Yes;
    facts.hypervisor_present = Tri::No;
    facts.slat = Tri::No;
    facts.docker_desktop_installed = Tri::No;
    facts.docker_desktop_running = Tri::No;
    facts.derive();
    let files = std::fs::read_dir(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../apps/desktop/frontend/src/locales"
    ));
    let mut locales: Vec<_> = files
        .unwrap()
        .map(|file| file.unwrap().path().file_stem().unwrap().to_owned())
        .map(|name| name.into_string().unwrap())
        .collect();
    locales.sort();
    assert_eq!(locales.len(), 20);
    let mut texts = std::collections::BTreeSet::new();
    for locale in locales.iter().map(String::as_str) {
        let look = |native_available| {
            let status = RuntimeStatus {
                reason: REASON_NOT_INSTALLED.to_owned(),
                native_available,
                ..RuntimeStatus::default()
            };
            let (svc, _, _, _) = make_service("windows", facts.clone(), status);
            svc.set_locale(locale);
            let seen = svc.host_check();
            let steps = seen.steps.unwrap();
            let step = steps.into_iter().find(|s| s.id == "a2").unwrap();
            assert_eq!(step.state, STEP_NEEDS_YOU, "{locale}");
            (step.text, seen.runtime_notice.unwrap().title)
        };
        let text = |key| cashpilot_desktop_app::i18n::t(locale, key, &[]);
        let title = text("go.app.notify.dockerNotReady.title");
        let (with, notice) = look(true);
        assert_eq!(with, text("go.winvm.guide.a2.noSLAT"), "{locale}");
        assert_eq!(notice, title, "{locale}");

        let (without, notice) = look(false);
        assert_ne!(notice, title, "{locale}");
        // The same text, only without its last sentence.
        let promise = with.strip_prefix(&without).unwrap().trim();
        assert!(promise.contains("Docker"), "{locale}: {promise}");
        assert!(texts.insert(without), "{locale} has no text of its own");
    }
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
    // m1: every script is compared byte for byte with Go's own output in
    // `r26_m1_scripts_match_go_vectors_byte_for_byte`.
    let hv = setup_script(OP_HYPERVISOR_LAUNCH, false).unwrap();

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
    // A command (`Verb-Noun`) makes PowerShell look through its modules before the prompt.
    let command = args_uac[1]
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .find(|word| word.trim_matches('-').contains('-'));
    assert_eq!(command, None);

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
    assert_eq!(res.state, OUTCOME_RESTART, "{}", res.text);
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
                ping_canned(b"HTTP/1.1 200 OK\r\nOstype: windows\r\n\r\nOK")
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
            ping_canned(b"HTTP/1.1 500 Internal Server Error\r\n\r\n")
        }));
    });
    assert!(
        !svc.docker_desktop_engine_ready(),
        "M2: HTTP 500 from named pipe must NOT report engine ready"
    );

    runner.configure(|s| {
        s.pipe_pinger = Some(Arc::new(|host| {
            if host.ends_with("dockerDesktopLinuxEngine") {
                ping_canned(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK")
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
        snapshot(
            Arc::clone(&probes1) as Arc<dyn HostProbes>,
            "windows",
            PROBE_TIMEOUT,
        )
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
        snapshot(
            Arc::clone(&probes2) as Arc<dyn HostProbes>,
            "windows",
            PROBE_TIMEOUT,
        )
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
fn r33_setup_resume_decide_vectors_and_command_cap() {
    assert_eq!(
        command(WIN_EXE, None).unwrap(),
        format!("\"{WIN_EXE}\" --resume-setup")
    );
    assert!(command(r"\\server\share\CashPilot Desktop.exe", None).is_ok());
    for bad in [
        "CashPilot Desktop.exe",
        "/usr/bin/cashpilot",
        "",
        "C:\\a\"b\\CashPilot.exe",
        "C:\\a\nb\\CashPilot.exe",
    ] {
        assert!(command(bad, None).is_err(), "{bad:?} should be rejected");
    }
    let overhead = "\"\" --resume-setup".len();
    let fits = format!("C:\\{}", "a".repeat(MAX_COMMAND - overhead - 3));
    assert_eq!(command(&fits, None).unwrap().len(), MAX_COMMAND);
    assert!(command(&format!("{fits}a"), None).is_err());
    let wide = format!("C:\\{}\u{1F600}", "a".repeat(MAX_COMMAND - overhead - 4));
    assert!(command(&wide, None).is_err());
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
        // The flag asks for the checklist; without the group in the token the sign-out
        // is still to come, so RunOnce stays armed.
        (
            Some(&j_signout),
            "2026-11-25T07:59:58.5Z",
            true,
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

/// A launch with `--resume-setup` asks for the checklist. It is no proof that the
/// pending sign-out happened, whether it opened the app before the sign-out was asked
/// for, came from a second launch, or was typed by hand.
#[test]
fn r33_a_resume_request_does_not_prove_the_sign_out() {
    let facts = |token: Tri| {
        let mut f = ready_windows_facts();
        f.docker_users_token = token;
        f
    };
    for token in [Tri::No, Tri::Unknown] {
        // RunOnce opened the app for an earlier restart; then a sign-out is asked for.
        let (svc, _, run_once, _) = make_service("windows", facts(token), runtime_status_running());
        svc.set_resume_flag(true);
        assert!(svc.setup_resume().from_run_once);
        assert!(svc.begin_finish("a8", FINISH_SIGNOUT).unwrap());
        let view = svc.setup_resume();
        assert!(view.active);
        assert!(!view.signed_in, "{token:?}: {view:?}");
        assert!(
            !view.from_run_once,
            "the launch belongs to the earlier setup"
        );
        assert_eq!(run_once.state().armed, WIN_EXE, "RunOnce must stay armed");
        assert_eq!(run_once.state().disarms, 0);

        // A second launch asks for the checklist while the sign-out still waits.
        svc.set_resume_flag(true);
        let view = svc.setup_resume();
        assert!(view.from_run_once);
        assert!(!view.signed_in, "{token:?}: {view:?}");
        assert_eq!(run_once.state().armed, WIN_EXE);
    }

    // The group in the session token is the proof, with or without the request.
    for flag in [true, false] {
        let (svc, _, run_once, _) =
            make_service("windows", facts(Tri::Yes), runtime_status_running());
        svc.begin_finish("a8", FINISH_SIGNOUT).unwrap();
        svc.set_resume_flag(flag);
        assert!(svc.setup_resume().signed_in);
        assert_eq!(run_once.state().armed, "");
    }
}

/// A journal that cannot be saved starts no new setup, so the request that opened the
/// app still belongs to the one on disk.
#[test]
fn r33_a_failed_journal_save_keeps_the_resume_request() {
    let (svc, _, _, journal) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    svc.set_resume_flag(true);
    journal.set_write_error(Some("disk full".to_owned()));
    assert!(svc.begin_finish("a8", FINISH_SIGNOUT).is_err());
    assert!(svc.setup_resume().from_run_once);
}

/// The setup journal is in the data folder the app serves, so RunOnce reopens the app
/// on that folder, and every path that arms RunOnce names it.
#[test]
fn r33_run_once_reopens_the_chosen_data_folder() {
    let dir = PathBuf::from(r"C:\Custom Data");
    assert_eq!(
        command(WIN_EXE, Some(&dir)).unwrap(),
        format!(r#""{WIN_EXE}" --resume-setup --data-dir "C:\Custom Data""#)
    );
    // A backslash before the closing quote would escape it.
    assert_eq!(
        command(WIN_EXE, Some(Path::new(r"D:\"))).unwrap(),
        format!(r#""{WIN_EXE}" --resume-setup --data-dir "D:\\""#)
    );
    for bad in ["Custom", "", "C:\\a\"b", "C:\\a\nb"] {
        assert!(command(WIN_EXE, Some(Path::new(bad))).is_err(), "{bad:?}");
    }
    // The limit is on the whole command.
    let overhead = command(WIN_EXE, Some(Path::new(r"C:\x"))).unwrap().len() - 1;
    let longest = format!(r"C:\{}", "x".repeat(MAX_COMMAND - overhead));
    assert_eq!(
        command(WIN_EXE, Some(Path::new(&longest))).unwrap().len(),
        MAX_COMMAND
    );
    assert!(command(WIN_EXE, Some(Path::new(&format!("{longest}x")))).is_err());

    let (svc, _, run_once, _) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    let svc = svc.with_data_dir(Some(dir.clone()));
    let armed = || run_once.state().armed_data_dir;
    svc.begin_finish("a8", FINISH_SIGNOUT).unwrap();
    assert_eq!(armed(), Some(dir.clone()), "begin_finish");
    run_once.disarm().unwrap();
    svc.sign_out_now().unwrap();
    assert_eq!(armed(), Some(dir.clone()), "sign_out_now");
    run_once.disarm().unwrap();
    assert!(!svc.setup_resume().signed_in);
    assert_eq!(armed(), Some(dir), "setup_resume");

    // The default folder adds nothing to the command.
    let (svc, _, run_once, _) =
        make_service("windows", ready_windows_facts(), runtime_status_running());
    svc.begin_restart("a2").unwrap();
    assert_eq!(run_once.state().armed, WIN_EXE);
    assert_eq!(run_once.state().armed_data_dir, None);
}

/// Text that is not a boot time gives the fallback, wherever a multi-byte character
/// falls, and never a panic.
#[test]
fn a_boot_time_with_non_ascii_text_is_unreadable() {
    let good = "2026-01-01T00:00:00Z";
    assert_eq!(normalize_boot_time(good), good);
    let mut bad = vec!["2026-01-01T00:00:0\u{e9}Z".to_owned()];
    for at in 0..good.len() {
        for width in 1..=2 {
            let end = (at + width).min(good.len());
            bad.push(format!("{}\u{e9}{}", &good[..at], &good[end..]));
        }
    }
    for text in bad {
        assert_eq!(normalize_boot_time(&text), "", "{text:?}");
        assert_eq!(restarted(&text, good), RESTARTED_UNKNOWN, "{text:?}");
        assert_eq!(restarted(good, &text), RESTARTED_UNKNOWN, "{text:?}");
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
    fn list_distros_raw(&self, deadline: Instant) -> Result<Vec<u8>, String> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list_distros_raw(deadline)
    }

    fn probe_distro_engine(
        &self,
        distro: &str,
        deadline: Instant,
    ) -> Result<Option<WslDistroEngineInfo>, String> {
        self.inner.probe_distro_engine(distro, deadline)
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
    // With no offer, the binding JSON is exactly Go's runtime.Status JSON.
    assert_eq!(
        serde_json::to_string(&svc.check_runtime_binding()).unwrap(),
        serde_json::to_string(&before).unwrap()
    );

    // HostCheck runs the bounded WSL probe once and caches the offer.
    let hc = svc.host_check();
    assert_eq!(counting.list_calls.load(Ordering::SeqCst), 1);
    assert!(
        !hc.runtime.available,
        "C1: unreachable WSL2 engine must NOT claim runtime.available=true"
    );
    let offer = hc
        .wsl_engine
        .clone()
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
    assert_eq!(svc.wsl_engine_offer(), Some(offer.clone()));

    // C1 production wiring: the binding JSON the frontend reads carries the offer
    // as `wslEngine` with Go-style (lowerCamel) keys, next to Go's Status keys, and
    // HostCheck uses the same key.
    let expected_offer = serde_json::json!({
        "distro": "Ubuntu-24.04",
        "isDefault": false,
        "osType": "linux",
        "version": "27.3.1",
        "gpuAvailable": true,
        "reachable": false
    });
    let binding = serde_json::to_value(svc.check_runtime_binding()).unwrap();
    assert_eq!(binding["wslEngine"], expected_offer);
    assert_eq!(binding["available"], false);
    for key in [
        "nativeAvailable",
        "nativeServices",
        "kind",
        "reason",
        "message",
        "version",
        "context",
        "tools",
    ] {
        assert!(
            binding.get(key).is_some(),
            "Go Status key {key} missing: {binding}"
        );
    }
    let hc_json = serde_json::to_value(&hc).unwrap();
    assert_eq!(hc_json["wslEngine"], expected_offer);
    assert!(hc_json.get("wslEngineOffer").is_none());
    assert_eq!(offer.distro, "Ubuntu-24.04");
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
    let (svc, _, _, _) = make_service_from_probes("windows", probes, offline.clone());

    // Minor (round 2): before any host reading, "no engine" is not known, so the
    // cache-only CheckRuntime shows no preflight line (Go host_check.go:90-105).
    let first = svc.check_runtime();
    assert_eq!(first.message, real_classify_msg);
    assert!(!first.message.contains(&preflight));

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

    // A WSL probe that did not finish proves nothing: no line.
    let mut slow = ready_windows_facts();
    slow.docker_desktop_running = Tri::No;
    slow.derive();
    let mut slow_probes = FakeHostProbes {
        supported: true,
        facts: slow,
        wsl_probe: Some(Arc::new(FakeWslEngineProbe::empty())),
        ..FakeHostProbes::default()
    };
    slow_probes
        .errors
        .insert("wsl".to_owned(), ProbeError::TimedOut);
    let (svc2, _, _, _) =
        make_service_from_probes("windows", Arc::new(slow_probes), offline.clone());
    let hc2 = svc2.host_check();
    assert!(hc2.wsl_preflight.is_empty());
    assert_eq!(hc2.runtime.message, real_classify_msg);

    // An engine scan cut short by the deadline proves nothing either.
    let mut cut = ready_windows_facts();
    cut.docker_desktop_running = Tri::No;
    cut.derive();
    let mut failing = FakeWslEngineProbe::empty();
    failing.list_output = Err("timed out".to_owned());
    let cut_probes = Arc::new(FakeHostProbes {
        supported: true,
        facts: cut,
        wsl_probe: Some(Arc::new(failing)),
        ..FakeHostProbes::default()
    });
    let (svc3, _, _, _) = make_service_from_probes("windows", cut_probes, offline);
    let hc3 = svc3.host_check();
    assert_eq!(
        hc3.facts.problems.get("wslEngine").map(String::as_str),
        Some("timed out")
    );
    assert!(hc3.wsl_preflight.is_empty());
}

// ============================================================================
// Round 3: Go script vectors, one-in-flight probes, one WSL deadline, M6 wiring
// ============================================================================

/// Go vectors: `tests/fixtures/go_setup_scripts.json` is the output of
/// CashPilot-Desktop 9aeb83bc `internal/winvm/setupsteps.go` (`SetupScript` for every
/// admin op, with and without --web-download, and `DockerInstallScript`), built from
/// the verbatim Go source.
#[test]
fn r26_m1_scripts_match_go_vectors_byte_for_byte() {
    let raw = include_str!("fixtures/go_setup_scripts.json");
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    let rows = v["setupScripts"].as_array().unwrap();
    assert_eq!(rows.len(), 10);
    for row in rows {
        let op = row["op"].as_str().unwrap();
        let web = row["webDownload"].as_bool().unwrap();
        let want = row["script"].as_str().unwrap();
        let got = setup_script(op, web).unwrap();
        assert_eq!(got, want, "{op} web_download={web}");
    }
    assert_eq!(
        docker_install_script(),
        v["dockerInstallScript"].as_str().unwrap()
    );
}

#[test]
fn r25_m5_snapshot_keeps_one_wmi_read_per_kind() {
    // Go lockWMI (internal/winvm/probe_wmi.go:22-33): one cpu and one features read
    // at a time. Every other probe starts again in each snapshot (probe.go:50-113).
    let mut fake = FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        ..FakeHostProbes::default()
    };
    fake.delays
        .insert("cpu".to_owned(), Duration::from_millis(600));
    fake.delays
        .insert("docker".to_owned(), Duration::from_millis(600));
    let probes = Arc::new(fake);
    let read = |timeout| {
        snapshot(
            Arc::clone(&probes) as Arc<dyn HostProbes>,
            "windows",
            timeout,
        )
    };

    let first = read(Duration::from_millis(50));
    assert_eq!(
        first.problems.get("cpu").map(String::as_str),
        Some("timed out")
    );
    assert!(probes.slots.busy("cpu"));

    let second = read(Duration::from_millis(50));
    assert_eq!(
        second.problems.get("cpu").map(String::as_str),
        Some("previous WMI read is still running")
    );
    assert_eq!(
        probes.call_count("cpu"),
        1,
        "one WMI read of a kind at a time"
    );
    // A non-WMI probe is never held back by its earlier worker.
    assert_eq!(
        second.problems.get("docker").map(String::as_str),
        Some("timed out")
    );
    assert_eq!(probes.call_count("docker"), 2);
    assert!(!probes.slots.busy("docker"));
    assert_eq!(probes.call_count("os"), 2, "the other probes run again");

    // When the WMI read ends, its slot frees and the next reading runs it.
    let wait = Instant::now();
    while probes.slots.busy("cpu") && wait.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!probes.slots.busy("cpu"));
    let third = read(Duration::from_secs(3));
    assert!(!third.problems.contains_key("cpu"), "{:?}", third.problems);
    assert_eq!(probes.call_count("cpu"), 2);
}

#[test]
fn r25_m5_a_native_probe_that_never_returns_never_blocks_a_later_snapshot() {
    // A registry or service call that hangs for good. Go abandons its goroutine at
    // the deadline and starts the probe again in the next snapshot
    // (internal/winvm/probe.go:50-113).
    let mut fake = FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        ..FakeHostProbes::default()
    };
    fake.hangs.insert("services".to_owned());
    fake.hangs.insert("restart".to_owned());
    let probes = Arc::new(fake);
    let read = |timeout| {
        let start = Instant::now();
        let facts = snapshot(
            Arc::clone(&probes) as Arc<dyn HostProbes>,
            "windows",
            timeout,
        );
        (facts, start.elapsed())
    };

    for round in 1..=3 {
        let (facts, took) = read(Duration::from_millis(150));
        assert!(took < Duration::from_secs(2), "round {round} took {took:?}");
        for name in ["services", "restart"] {
            assert_eq!(
                facts.problems.get(name).map(String::as_str),
                Some("timed out"),
                "round {round}: {:?}",
                facts.problems
            );
            assert_eq!(
                probes.call_count(name),
                round,
                "{name} starts again each time"
            );
        }
        assert!(!facts.problems.contains_key("os"), "{:?}", facts.problems);
        assert_eq!(facts.build, ready_windows_facts().build);
    }

    // Once the stuck calls return, the next snapshot reads those facts again.
    probes.release_hangs();
    let (facts, _) = read(Duration::from_secs(3));
    assert!(
        !facts.problems.contains_key("services"),
        "{:?}",
        facts.problems
    );
    assert!(
        !facts.problems.contains_key("restart"),
        "{:?}",
        facts.problems
    );
    assert_eq!(probes.call_count("services"), 4);
}

/// A WSL probe whose distro calls take `delay` and, like a `wsl.exe` killed at its
/// deadline, return at the deadline they are given. The `fast` distro answers at once.
struct SlowWslProbe {
    list: Vec<u8>,
    delay: Duration,
    fast: &'static str,
    engine_on: &'static str,
    calls: std::sync::Mutex<Vec<(String, Instant)>>,
    last_return: std::sync::Mutex<Option<Instant>>,
}

impl WslEngineProbe for SlowWslProbe {
    fn list_distros_raw(&self, deadline: Instant) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push(("<list>".to_owned(), deadline));
        Ok(self.list.clone())
    }

    fn probe_distro_engine(
        &self,
        distro: &str,
        deadline: Instant,
    ) -> Result<Option<WslDistroEngineInfo>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((distro.to_owned(), deadline));
        let left = deadline.saturating_duration_since(Instant::now());
        let res = if distro == self.fast {
            Ok(None)
        } else if left < self.delay {
            std::thread::sleep(left);
            Err("timed out".to_owned())
        } else {
            std::thread::sleep(self.delay);
            Ok((distro == self.engine_on).then(|| WslDistroEngineInfo {
                os_type: "linux".to_owned(),
                server_version: "27.3.1".to_owned(),
                docker_host: None,
                gpu_available: false,
            }))
        };
        *self.last_return.lock().unwrap() = Some(Instant::now());
        res
    }
}

fn slow_wsl_probe() -> SlowWslProbe {
    SlowWslProbe {
        list: b"  NAME      STATE     VERSION\n* Ubuntu    Running   2\n  Debian    Running   2\n  Alpine    Running   2\n"
            .to_vec(),
        delay: Duration::from_millis(250),
        fast: "",
        engine_on: "Alpine",
        calls: std::sync::Mutex::new(Vec::new()),
        last_return: std::sync::Mutex::new(None),
    }
}

#[test]
fn carried_f_m5_wsl_scan_shares_one_deadline_across_distros() {
    // Ubuntu answers at once and Debian outlasts the deadline, so the cut falls
    // between Debian and Alpine without depending on how fast the runner sleeps.
    let mut probe = slow_wsl_probe();
    probe.fast = "Ubuntu";
    probe.delay = Duration::from_secs(1);
    let start = Instant::now();
    let deadline = start + Duration::from_millis(400);
    let res = discover_wsl_docker_engine(&probe, deadline);
    let elapsed = start.elapsed();

    assert!(res.engine.is_none(), "Alpine is past the deadline: {res:?}");
    assert!(
        !res.completed,
        "a scan cut short must not prove 'no engine'"
    );
    let calls = probe.calls.lock().unwrap().clone();
    let names: Vec<&str> = calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["<list>", "Ubuntu", "Debian"],
        "no distro starts after the deadline"
    );
    assert!(
        calls.iter().all(|(_, d)| *d == deadline),
        "every call gets the same deadline: {calls:?}"
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "scan ran past the deadline toward the full probe time: {elapsed:?}"
    );

    // With time for all three, the engine in the third distro is found.
    let probe = slow_wsl_probe();
    let res = discover_wsl_docker_engine(&probe, Instant::now() + Duration::from_secs(5));
    assert!(res.completed);
    assert_eq!(res.engine.map(|e| e.distro), Some("Alpine".to_owned()));
}

#[test]
fn carried_f_m5_wsl_scan_ends_inside_the_host_snapshot_deadline() {
    let probe = Arc::new(slow_wsl_probe());
    let probes = Arc::new(FakeHostProbes {
        supported: true,
        facts: ready_windows_facts(),
        wsl_probe: Some(Arc::clone(&probe) as Arc<dyn WslEngineProbe>),
        ..FakeHostProbes::default()
    });
    let start = Instant::now();
    let timeout = Duration::from_millis(400);
    let facts = snapshot(
        Arc::clone(&probes) as Arc<dyn HostProbes>,
        "windows",
        timeout,
    );
    assert!(facts.wsl_docker_engine.is_none());
    assert!(
        facts.problems.contains_key("wsl") || facts.problems.contains_key("wslEngine"),
        "an unfinished scan is reported: {:?}",
        facts.problems
    );

    // The WSL worker itself ends by the snapshot deadline, not a full timeout per
    // distro later.
    let wait = Instant::now();
    while probes.slots.busy("wsl") && wait.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let last = probe.last_return.lock().unwrap().expect("distros probed");
    // Room for a busy machine, but less than the one more timeout that a fault would take.
    assert!(
        last.duration_since(start) < timeout + Duration::from_millis(350),
        "WSL scan outlived the snapshot deadline by {:?}",
        last.duration_since(start).saturating_sub(timeout)
    );
    let deadlines: Vec<Instant> = probe.calls.lock().unwrap().iter().map(|c| c.1).collect();
    assert!(deadlines.windows(2).all(|w| w[0] == w[1]));
    assert!(deadlines[0] <= start + timeout + Duration::from_millis(20));
}

#[test]
fn r33_m6_production_service_keeps_the_journal_in_config_json() {
    let dir = TempDir::new("for-app-dir");
    let saved = SetupJournal {
        flow: FLOW_DOCKER.to_owned(),
        step: "a8".to_owned(),
        boot_time_before: "2026-11-25T07:59:58.5Z".to_owned(),
        exe_path: WIN_EXE.to_owned(),
        attempts: 1,
        finish: FINISH_SIGNOUT.to_owned(),
    };
    // What an earlier run of the app left in config.json.
    ConfigJournalStore::new(&dir.path)
        .set(Some(saved.clone()))
        .unwrap();

    // The constructor the app uses reads it back from the folder: no in-memory store.
    let svc = WinSetupService::for_app_dir(&dir.path, "en", Arc::new(runtime_status_running));
    assert_eq!(svc.setup_journal(), Some(saved));

    // Writing through the production service lands in config.json, and a new
    // service (the app after a restart) reads it. Not on Windows: there the
    // production RunOnce store would write this user's registry.
    #[cfg(not(windows))]
    {
        svc.begin_restart("a3").unwrap();
        let raw = std::fs::read_to_string(dir.path.join("config.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["setupJournal"]["step"], "a3");
        let after_restart =
            WinSetupService::for_app_dir(&dir.path, "en", Arc::new(runtime_status_running));
        assert_eq!(after_restart.setup_journal().unwrap().step, "a3");
    }
}

/// While a stand-in answers for Docker, no step changes the PC: no script, restart,
/// sign-out, RunOnce entry or journal. Opening Windows Update and forgetting a setup
/// stay possible, and the host check makes no alert.
#[test]
fn no_setup_step_changes_the_pc_while_docker_is_a_stand_in() {
    let stand_in = RuntimeStatus {
        reason: cashpilot_desktop_app::STAND_IN_REASON.to_owned(),
        message: "a stand-in".to_owned(),
        ..RuntimeStatus::default()
    };
    // Docker Desktop is missing, so each step would have something to do.
    let mut facts = ready_windows_facts();
    facts.docker_desktop_installed = Tri::No;
    facts.docker_desktop_running = Tri::No;
    facts.wsl_feature = Tri::No;
    facts.derive();
    let (svc, runner, run_once, journal) = make_service("windows", facts, stand_in);
    let waiting = SetupJournal {
        finish: FINISH_SIGNOUT.to_owned(),
        ..SetupJournal::default()
    };
    journal.set(Some(waiting.clone())).unwrap();
    // How often each thing ran that changes this PC.
    let ran = || {
        let armed = run_once.state();
        runner.inspect(|r| {
            [
                r.elevated_scripts.len(),
                r.install_docker_calls,
                r.switch_to_linux_calls,
                r.restart_calls,
                r.sign_out_calls,
                r.launch_docker_calls,
                r.firmware_restart_calls,
                armed.arms,
                armed.disarms,
            ]
        })
    };

    let text = "This version cannot set up Docker yet.";
    let refused = [
        svc.run_setup_step("docker-install", false).map(|_| ()),
        svc.run_setup_step("no-such-step", true).map(|_| ()),
        svc.restart_now(),
        svc.sign_out_now(),
        svc.start_docker_desktop(),
        svc.restart_to_firmware("firmware").map(|_| ()),
    ];
    for answer in refused {
        assert_eq!(answer.unwrap_err(), text);
    }
    assert_eq!(ran(), [0; 9]);
    assert_eq!(journal.get(), Some(waiting));

    let checked = svc.host_check();
    assert!(checked.runtime_notice.is_none() && !checked.setup_finished);
    svc.open_windows_update().unwrap();
    svc.cancel_setup().unwrap();
    assert_eq!(journal.get(), None);
}

/// Nor does the host check end a setup that waits: with Docker Desktop running on this
/// PC a real engine ends it, and a stand-in leaves the journal and the RunOnce entry.
#[test]
fn a_stand_in_for_docker_ends_no_setup() {
    for (reason, ended) in [
        (cashpilot_desktop_app::STAND_IN_REASON, false),
        (REASON_RUNNING, true),
    ] {
        let probes = Arc::new(FakeHostProbes {
            supported: true,
            facts: ready_windows_facts(),
            pipe_pinger: Some(Arc::new(|_| {
                ping_canned(b"HTTP/1.1 200 OK\r\nOstype: linux\r\n\r\nOK")
            })),
            ..FakeHostProbes::default()
        });
        let status = RuntimeStatus {
            reason: reason.to_owned(),
            ..RuntimeStatus::default()
        };
        let (svc, _, run_once, journal) = make_service_from_probes("windows", probes, status);
        svc.begin_restart("a3").unwrap();
        let waiting = journal.get();
        assert!(waiting.is_some());

        assert_eq!(svc.host_check().setup_finished, ended, "{reason}");
        let left = if ended { None } else { waiting };
        assert_eq!(journal.get(), left, "{reason}");
        assert_eq!(run_once.state().disarms > 0, ended, "{reason}");
    }
}
