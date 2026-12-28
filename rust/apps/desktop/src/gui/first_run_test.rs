//! The first run on a computer without Docker: what the check of this computer gives the window.

use super::*;
use cashpilot_desktop_app::engine_state::{DockerEvidence, EndpointState};
use cashpilot_desktop_app::{FakeContainerRuntime, RecordingEventSink, RuntimeStatus};
use cashpilot_desktop_winsetup::{
    BACKEND_HYPERV, FakeHostProbes, FakeRunOnceStore, FakeSetupRunner, HostFacts, HostFactsCache,
    MemoryJournalStore, PROBE_TIMEOUT, Tri, WSL_MISSING, WSL_OUTDATED, snapshot,
};
use serde_json::{Value, json};
use tauri::async_runtime::block_on;

/// What the window's page is checked with, see `first_run_dom_check.mjs`.
fn known_to_the_page() -> Value {
    let file = include_str!("../../frontend/scripts/first_run_host_checks.json");
    serde_json::from_str(file).unwrap()
}

/// What `host_check` answers where no Docker is and `programs` run without it. The state of the
/// window says the same.
fn checked(programs: &[&str]) -> Value {
    let dir = tempfile::TempDir::new().unwrap();
    let mut engines = secrets_test::engines(Arc::default());
    engines.runtime = Arc::new(FakeContainerRuntime::new(RuntimeStatus {
        kind: "docker".to_owned(),
        reason: "not-installed".to_owned(),
        message: "No Docker is here.".to_owned(),
        ..RuntimeStatus::default()
    }));
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let app = Arc::new(app);
    app.set_native_services(programs.iter().map(|&name| name.to_owned()).collect());
    app.startup(StartupOptions::new(dir.path())).unwrap();
    let facts = HostFactsCache::new(Arc::new(|| {
        let probes = FakeHostProbes {
            supported: false,
            ..FakeHostProbes::default()
        };
        snapshot(Arc::new(probes), "linux", PROBE_TIMEOUT)
    }));
    let setup = WinSetupService::new(
        "linux",
        "en",
        Arc::new(facts),
        engine_status(Arc::clone(&app)),
        Arc::new(FakeSetupRunner::new()),
        Arc::new(FakeRunOnceStore::new()),
        Arc::new(MemoryJournalStore::new()),
    );
    let check = setup.host_check();
    let state = block_on(app.get_app_state()).unwrap();
    assert_eq!(json!(check.runtime), json!(state.runtime));
    let bell = state.notifications.iter().find(|n| n.runtime);
    assert_eq!(json!(check.runtime_notice), json!(bell));
    json!({"facts": {"supported": false}, "runtime": check.runtime, "runtimeNotice": check.runtime_notice, "steps": check.steps})
}

#[test]
fn the_check_of_this_computer_keeps_what_runs_without_docker() {
    let known = known_to_the_page();
    assert_eq!(checked(&["MystNodes"]), known["withPrograms"]);
    // And nothing to go on with is said as before.
    assert_eq!(checked(&[]), known["withoutPrograms"]);
}

/// A Windows PC with Docker Desktop, which was opened before and runs, and nothing is missing.
fn ready_pc() -> HostFacts {
    let mut pc = HostFacts::unknown("windows");
    pc.supported = true;
    pc.virtualization = Tri::Yes;
    pc.docker_desktop_installed = Tri::Yes;
    pc.docker_desktop_started = Tri::Yes;
    pc.docker_desktop_running = Tri::Yes;
    pc
}

/// What the window reads about Docker on `pc`, first of all and after the reading of the PC in
/// the background said that there is news.
fn on_windows(seen: DockerEvidence, pc: HostFacts) -> [RuntimeStatus; 2] {
    let dir = tempfile::TempDir::new().unwrap();
    let mut engines = secrets_test::engines(Arc::default());
    engines.runtime = Arc::new(FakeContainerRuntime::new(RuntimeStatus {
        seen: Some(DockerEvidence {
            goos: "windows".to_owned(),
            ..seen
        }),
        ..RuntimeStatus::default()
    }));
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let app = Arc::new(app);
    app.startup(StartupOptions::new(dir.path())).unwrap();
    let setup = WinSetupService::new(
        "windows",
        "en",
        Arc::new(HostFactsCache::new(Arc::new(move || pc.clone()))),
        engine_status(Arc::clone(&app)),
        Arc::new(FakeSetupRunner::new()),
        Arc::new(FakeRunOnceStore::new()),
        Arc::new(MemoryJournalStore::new()),
    );
    let (told, news) = std::sync::mpsc::channel();
    let setup = setup.on_host_read(Arc::new(move || told.send(()).unwrap()));
    app.set_this_pc(setup.this_pc());
    let read = || block_on(app.get_app_state()).unwrap().runtime;
    let first = read();
    news.recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    let then = read();
    // The check of the first run says the same.
    let check = setup.host_check().runtime;
    assert_eq!(
        (check.available, &check.reason, &check.setup_task),
        (then.available, &then.reason, &then.setup_task)
    );
    [first, then]
}

/// The window can say what to do in each state, as 2.3.0 did, and the dashboard names the next
/// step of the setup without a look at the page of the setup.
#[test]
fn the_window_reads_why_docker_is_not_ready_on_this_pc() {
    let with = |change: fn(&mut HostFacts)| {
        let mut pc = ready_pc();
        change(&mut pc);
        pc
    };
    let stopped = |pc: &mut HostFacts| pc.docker_desktop_running = Tri::No;
    let absent = EndpointState::Absent;
    for (reason, endpoint, pc) in [
        ("not-running", absent, with(|_| {})),
        ("not-running", absent, with(stopped)),
        ("access-denied", EndpointState::Denied, with(|_| {})),
        (
            "not-installed",
            absent,
            with(|pc| {
                pc.docker_desktop_installed = Tri::No;
                pc.docker_desktop_running = Tri::No;
            }),
        ),
        (
            "virtualization-off",
            absent,
            with(|pc| pc.virtualization = Tri::No),
        ),
        (
            "wsl-missing",
            absent,
            with(|pc| pc.wsl = WSL_MISSING.to_owned()),
        ),
        (
            "wsl-outdated",
            absent,
            with(|pc| {
                pc.wsl = WSL_OUTDATED.to_owned();
                pc.wsl_version = "1.2.5".to_owned();
            }),
        ),
        (
            "first-start-pending",
            absent,
            with(|pc| {
                pc.docker_desktop_started = Tri::No;
                pc.docker_desktop_running = Tri::No;
                // Docker on Hyper-V needs no WSL.
                pc.wsl = WSL_MISSING.to_owned();
                pc.docker_backend = BACKEND_HYPERV.to_owned();
            }),
        ),
    ] {
        let seen = DockerEvidence {
            endpoint,
            ..DockerEvidence::default()
        };
        let [_, then] = on_windows(seen, pc);
        assert!(!then.available, "{reason}");
        assert_eq!(then.reason, reason);
        assert_ne!(then.message, "", "{reason}");
        assert_ne!(then.setup_task, "", "{reason}");
    }
}

/// Docker Desktop answers. With Windows containers no service can run there.
#[test]
fn the_window_reads_which_containers_docker_runs() {
    let answers = |os: &str| DockerEvidence {
        ping_ok: true,
        os_type: os.to_owned(),
        ..DockerEvidence::default()
    };
    for (os, reason) in [("windows", "windows-containers"), ("linux", "running")] {
        let [first, then] = on_windows(answers(os), ready_pc());
        for read in [&first, &then] {
            assert_eq!((read.available, &*read.reason), (os == "linux", reason));
        }
    }
}
