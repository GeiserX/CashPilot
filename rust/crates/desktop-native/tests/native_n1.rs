//! Lane N1 regression tests for native service engine hardening.
//! Each test was written and verified RED against base 96f69837 before fixing.
#![cfg(unix)]

use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
use cashpilot_desktop_native::native::{
    Downloader, NativeBinary, NativeDeploySpec, NativeProvider, NativeService, go_os_arch,
    os_signal,
};
use cashpilot_desktop_runtime::process_probe::is_pid_alive;
use cashpilot_desktop_runtime::uninstall::ProcessProbe;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HELPER_ENV: &str = "CASHPILOT_N1_HELPER";

struct StaticDownloader(BTreeMap<String, Vec<u8>>);

impl Downloader for StaticDownloader {
    fn get<'a>(&'a self, url: &'a str, _max: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        let body = self.0.get(url).cloned();
        Box::pin(async move { Ok(body.map_or((404, Vec::new()), |b| (200, b))) })
    }
}

fn script(body: &str) -> Vec<u8> {
    let shell = if cfg!(target_os = "macos") {
        "/bin/bash"
    } else {
        "/bin/sh"
    };
    format!("#!{shell}\n{body}\n").into_bytes()
}

fn make_provider(
    dir: &Path,
    files: &[(&str, Vec<u8>)],
    configure: impl FnOnce(&mut NativeProvider),
) -> Arc<NativeProvider> {
    let map: BTreeMap<String, Vec<u8>> = files
        .iter()
        .map(|(u, b)| ((*u).to_owned(), b.clone()))
        .collect();
    let mut p = NativeProvider::new(
        dir,
        Arc::new(FakeDirectStart::default()),
        Arc::new(HostFirewall(NoWindowsFirewall)),
        Arc::new(StaticDownloader(map)),
    );
    let (os, arch) = go_os_arch();
    p.set_platform(os, arch);
    p.set_hostname("box");
    p.backoff_min = Duration::from_millis(20);
    p.backoff_max = Duration::from_millis(40);
    p.stop_timeout = Duration::from_millis(200);
    configure(&mut p);
    Arc::new(p)
}

fn make_spec(slug: &str, url: &str, body: &[u8]) -> NativeDeploySpec {
    let (os, arch) = go_os_arch();
    let sha = hex::encode(Sha256::digest(body));
    NativeDeploySpec {
        slug: slug.into(),
        service: NativeService {
            name: "Demo".into(),
            binaries: vec![NativeBinary {
                os: os.into(),
                arch: arch.into(),
                url: url.into(),
                sha256: sha,
                archive: "none".into(),
                bin: "earner".into(),
                args: String::new(),
                firewall_block: vec![],
            }],
            command: String::new(),
            ..Default::default()
        },
        ..Default::default()
    }
}

async fn wait_until(limit: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pred()
}

/// Gap 5: Helper child processes spawned by a native service must NOT outlive stop().
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap5_stop_kills_helper_child_processes_in_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let helper_pid_file = dir.path().join("helper.pid");
    let body = script(&format!(
        "sleep 60 &\necho $! > '{}'\nwhile :; do sleep 1; done",
        helper_pid_file.display()
    ));
    let url = "https://example.invalid/earner";
    let p = make_provider(dir.path(), &[(url, body.clone())], |_| {});
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    p.deploy(&held, &spec, None).await.unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || {
            fs::read_to_string(&helper_pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .is_some()
        })
        .await,
        "helper pid file was never written"
    );
    let helper_pid: i32 = fs::read_to_string(&helper_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        is_pid_alive(helper_pid),
        "helper should be alive before stop"
    );

    p.stop(&held, "demo", 0).await.unwrap();

    let dead = wait_until(Duration::from_secs(3), || !is_pid_alive(helper_pid)).await;
    if !dead {
        let _ = cashpilot_desktop_runtime::process_probe::signal_pid(helper_pid as u32, true);
    }
    assert!(
        dead,
        "helper process pid={helper_pid} outlived stop() of its parent service"
    );
}

/// Gap 2: stop() must NOT hang indefinitely when a child refuses to exit, and must keep
/// the registry entry's PID (with desired="stopped") until termination is confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap2_stop_bounds_wait_and_keeps_registry_pid_when_child_stuck() {
    let dir = tempfile::tempdir().unwrap();
    let body = script("while :; do sleep 1; done");
    let url = "https://example.invalid/earner";
    let stuck_pid = Arc::new(Mutex::new(0u32));
    let stuck_pid_c = Arc::clone(&stuck_pid);
    let p = make_provider(dir.path(), &[(url, body.clone())], |p| {
        p.stop_timeout = Duration::from_millis(100);
        // Simulate a child stuck in the kernel: signal_fn records the PID and does nothing.
        p.set_signal_fn(move |pid, _kill| {
            *stuck_pid_c.lock().unwrap() = pid;
            Ok(())
        });
    });
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    let info = p.deploy(&held, &spec, None).await.unwrap();
    let pid: i32 = info.container_id.parse().unwrap();

    // Must return within a bounded time (not hang forever!).
    let stop_res = tokio::time::timeout(Duration::from_secs(8), p.stop(&held, "demo", 0)).await;
    // Clean up the real OS process regardless of assertion outcome.
    let _ = cashpilot_desktop_runtime::process_probe::signal_pid(pid as u32, true);

    let stop_res = stop_res.expect("stop() hung past bounded wait on stuck child");
    assert!(
        stop_res.is_err(),
        "stop() must return an error when child exit cannot be confirmed"
    );
    let reg = p.read_registry().unwrap();
    let entry = reg.entries.get("demo").expect("registry entry must remain");
    assert_eq!(
        entry.pid, pid,
        "registry entry must keep pid until confirmed dead"
    );
    assert_eq!(entry.desired, "stopped");
}

/// Gap 1: pid_to_record during persist_running must retry asynchronously when look_at_pid
/// returns Unreadable transiently for a just-ended child, instead of recording a stale PID.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap1_persist_running_retries_async_when_probe_unreadable_once() {
    let dir = tempfile::tempdir().unwrap();
    let body = script("exit 0");
    let url = "https://example.invalid/earner";
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_c = Arc::clone(&probe_calls);
    let p = make_provider(dir.path(), &[(url, body.clone())], |p| {
        // Simulate a child that ended before its identity was read: identity_fn returns None,
        // and the first probe_fn call returns Unreadable (mid-exit), second returns NotFound.
        p.set_identity_fn(|_| None);
        p.set_probe_fn(move |_| {
            let n = probe_calls_c.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                ProcessProbe::Unreadable {
                    create_time_ms: None,
                    reason: "transient mid-exit".into(),
                }
            } else {
                ProcessProbe::NotFound
            }
        });
    });
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    p.deploy(&held, &spec, None).await.unwrap();

    let reg = p.read_registry().unwrap();
    let entry = reg.entries.get("demo").unwrap();
    assert_eq!(
        entry.pid, 0,
        "a child whose probe settles from Unreadable to NotFound must record pid 0, not stale pid"
    );
}

/// Helper sub-process entry point for real parent-exit survival tests.
/// Does nothing in a normal test run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_parent_exit_helper() {
    let Ok(app_dir) = std::env::var(HELPER_ENV) else {
        return;
    };
    let app_dir = PathBuf::from(app_dir);
    let body = script("i=0; while :; do i=$((i+1)); echo \"tick-$i\"; sleep 0.05; done");
    let url = "https://example.invalid/earner";
    let p = make_provider(&app_dir, &[(url, body.clone())], |_| {});
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    let info = p.deploy(&held, &spec, None).await.unwrap();
    println!("@@PID={}", info.container_id);
    std::io::stdout().flush().unwrap();
    // Wait briefly so at least one tick is written, then exit the parent process abruptly!
    tokio::time::sleep(Duration::from_millis(150)).await;
    std::process::exit(0);
}

/// Gap 8a: When the CashPilot parent process really exits, the native service must keep
/// running and keep writing to its log file (no broken stdout/stderr pipe).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap8_child_survives_parent_process_exit_and_keeps_writing_log() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "n1_parent_exit_helper", "--nocapture"])
        .env(HELPER_ENV, dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut reader = BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    let mut service_pid: i32 = 0;
    while reader.read_line(&mut line).unwrap() > 0 {
        if let Some(rest) = line.trim().strip_prefix("@@PID=") {
            service_pid = rest.parse().unwrap();
            break;
        }
        line.clear();
    }
    assert!(service_pid > 0, "helper did not report service pid");

    // Wait for the parent CashPilot process to REALLY exit.
    let status = parent.wait().unwrap();
    assert!(status.success(), "helper exited with {status}");

    let log_path = dir.path().join("native").join("demo").join("log");
    let size_after_exit = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    // Give the service time to write multiple lines AFTER the parent process is completely gone.
    let grew = wait_until(Duration::from_secs(3), || {
        is_pid_alive(service_pid)
            && fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0) > size_after_exit + 20
    })
    .await;

    let still_alive = is_pid_alive(service_pid);
    // Clean up the service process.
    let _ = cashpilot_desktop_runtime::process_probe::signal_pid(service_pid as u32, true);

    assert!(
        still_alive,
        "service pid={service_pid} died after parent exited"
    );
    assert!(
        grew,
        "service log at {} stopped growing after parent exited (size_after_exit={size_after_exit})",
        log_path.display()
    );
}

/// Gap 8b: A second CashPilot process takes over a running service from state.json without
/// restarting it (same PID), supervises it, and stops it cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap8_second_process_takes_over_and_stops_without_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "n1_parent_exit_helper", "--nocapture"])
        .env(HELPER_ENV, dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut reader = BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    let mut service_pid: i32 = 0;
    while reader.read_line(&mut line).unwrap() > 0 {
        if let Some(rest) = line.trim().strip_prefix("@@PID=") {
            service_pid = rest.parse().unwrap();
            break;
        }
        line.clear();
    }
    assert!(service_pid > 0);
    assert!(parent.wait().unwrap().success());
    assert!(
        is_pid_alive(service_pid),
        "service must survive parent exit"
    );

    // Second provider takes over without restarting.
    let p2 = make_provider(dir.path(), &[], |p| {
        p.adopt_poll_interval = Duration::from_millis(30);
    });
    let adopted = p2.take_over().await.unwrap();
    assert_eq!(adopted, vec!["demo".to_owned()]);
    assert_eq!(
        p2.read_registry().unwrap().entries.get("demo").unwrap().pid,
        service_pid,
        "take_over must NOT restart the running service"
    );

    // Stop via second provider.
    let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
    p2.stop(&held, "demo", 0).await.unwrap();
    assert!(
        !is_pid_alive(service_pid),
        "second provider stop() must terminate adopted process"
    );
    assert_eq!(
        p2.read_registry().unwrap().entries.get("demo").unwrap().pid,
        0
    );
}

/// Gap 8c: Log size limit holds via copy-truncate rotation across handover (`take_over`),
/// and `logs()` keeps reading both `.1` and the current log file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap8_log_stays_under_limit_across_handover() {
    let dir = tempfile::tempdir().unwrap();
    let body =
        script("i=0; while :; do i=$((i+1)); echo \"line-$i-0123456789abcdef\"; sleep 0.01; done");
    let url = "https://example.invalid/earner";
    let p1 = make_provider(dir.path(), &[(url, body.clone())], |p| {
        p.log_cap = 256;
        p.log_check_interval = Duration::from_millis(30);
    });
    let spec = make_spec("demo", url, &body);
    let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
    let info = p1.deploy(&held, &spec, None).await.unwrap();
    let pid: i32 = info.container_id.parse().unwrap();
    drop(held);

    let log_path = dir.path().join("native/demo/log");
    let backup_path = dir.path().join("native/demo/log.1");
    assert!(
        wait_until(Duration::from_secs(4), || backup_path.exists()).await,
        "copy-truncate rotation must create log.1 while running"
    );

    // Detach p1 without stopping the child, then take over with p2.
    p1.detach_all().await;
    assert!(is_pid_alive(pid), "detach_all must not stop the service");

    let p2 = make_provider(dir.path(), &[(url, body.clone())], |p| {
        p.log_cap = 256;
        p.log_check_interval = Duration::from_millis(30);
    });
    assert!(p2.take_over_slug("demo").await.unwrap());
    // It rotates again under p2, by itself.
    fs::remove_file(&backup_path).unwrap();
    assert!(
        wait_until(Duration::from_secs(4), || backup_path.exists()).await,
        "the log must be cut while the adopted service runs"
    );
    let tail = p2.logs("demo", 20);
    assert!(
        tail.contains("line-"),
        "logs() must still read rotated + active log: {tail}"
    );

    let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
    p2.stop(&held, "demo", 0).await.unwrap();
    assert!(!is_pid_alive(pid));
    assert!(log_path.exists() && backup_path.exists());
    // Trigger one final rotation check and verify the active log stays under cap and .1 is populated.
    let _ = cashpilot_desktop_native::native::rotate_log_if_needed(&log_path, 256);
    let active_len = fs::metadata(&log_path).unwrap().len();
    let backup_len = fs::metadata(&backup_path).unwrap().len();
    assert!(
        active_len <= 256,
        "active log must stay <= 256 bytes after rotation, got {active_len}"
    );
    assert!(backup_len > 0, "backup log.1 must contain rotated output");
}

/// Gap 5 (hardened): A helper child that traps/ignores SIGTERM while its leader exits
/// immediately on SIGTERM must STILL be killed (via SIGKILL to the process group before
/// reaping the leader) before stop() returns Ok.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_gap5_stop_kills_sigterm_ignoring_helper_after_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let helper_pid_file = dir.path().join("stubborn-helper.pid");
    let ignores = dir.path().join("ignores-the-first-signal");
    let body = script(&format!(
        "(trap '' TERM; : > '{}'; sleep 60) &\necho $! > '{}'\ntrap 'exit 0' TERM\nwhile :; do sleep 0.05; done",
        ignores.display(),
        helper_pid_file.display()
    ));
    let url = "https://example.invalid/earner";
    let p = make_provider(dir.path(), &[(url, body.clone())], |_| {});
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    p.deploy(&held, &spec, None).await.unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || {
            fs::read_to_string(&helper_pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .is_some()
                && ignores.exists()
        })
        .await,
        "stubborn helper pid file was never written"
    );
    let helper_pid: i32 = fs::read_to_string(&helper_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(is_pid_alive(helper_pid));

    p.stop(&held, "demo", 0).await.unwrap();

    let dead = wait_until(Duration::from_secs(2), || !is_pid_alive(helper_pid)).await;
    if !dead {
        let _ = cashpilot_desktop_runtime::process_probe::signal_pid(helper_pid as u32, true);
    }
    assert!(
        dead,
        "SIGTERM-ignoring helper pid={helper_pid} survived stop() after leader exited"
    );
}

/// The service ends just when its time is over, so the kill meets a first process that has ended
/// already. macOS then says that it leads no group. What it started must end all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_ends_with_its_time_leaves_no_helper() {
    use cashpilot_desktop_runtime::process_probe::{signal_pid, wait_child_no_reap};
    let dir = tempfile::tempdir().unwrap();
    let helper_pid_file = dir.path().join("helper.pid");
    let body = script(&format!(
        "sleep 60 &\necho $! > '{}'\nwhile :; do sleep 0.05; done",
        helper_pid_file.display()
    ));
    let url = "https://example.invalid/earner";
    let was_ended = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&was_ended);
    let p = make_provider(dir.path(), &[(url, body.clone())], |p| {
        p.set_signal_fn(move |pid, kill| {
            if !kill {
                return Ok(());
            }
            signal_pid(pid, true)?;
            let late = Instant::now() + Duration::from_secs(5);
            while !wait_child_no_reap(pid)? && Instant::now() < late {
                std::thread::sleep(Duration::from_millis(5));
            }
            *seen.lock().unwrap() = Some(wait_child_no_reap(pid)?);
            os_signal(pid, kill)
        });
    });
    let spec = make_spec("demo", url, &body);
    let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
    p.deploy(&held, &spec, None).await.unwrap();
    let helper = || {
        let text = fs::read_to_string(&helper_pid_file).ok()?;
        text.trim().parse::<i32>().ok()
    };
    assert!(wait_until(Duration::from_secs(5), || helper().is_some()).await);
    let helper_pid = helper().unwrap();

    p.stop(&held, "demo", 0).await.unwrap();

    let ended = wait_until(Duration::from_secs(5), || !is_pid_alive(helper_pid)).await;
    if !ended {
        let _ = signal_pid(helper_pid as u32, true);
    }
    assert_eq!(
        *was_ended.lock().unwrap(),
        Some(true),
        "the kill came too early"
    );
    assert!(ended, "the helper {helper_pid} still ran after the stop");
}

/// The first process of an adopted group has ended, and this app never was its parent: its number,
/// and the group with it, can be somebody else's by now. So what stays there gets no signal, and
/// the list of events says that something stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_without_its_first_process_gets_no_signal() {
    let dir = tempfile::tempdir().unwrap();
    let helper_pid_file = dir.path().join("adopted-stubborn-helper.pid");
    let ignores = dir.path().join("ignores-the-first-signal");
    let body = script(&format!(
        "(trap '' TERM; : > '{}'; sleep 60) &\necho $! > '{}'\ntrap 'exit 0' TERM\nwhile :; do sleep 0.05; done",
        ignores.display(),
        helper_pid_file.display()
    ));
    let url = "https://example.invalid/earner";
    let p1 = make_provider(dir.path(), &[(url, body.clone())], |_| {});
    let spec = make_spec("demo", url, &body);
    let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
    let info = p1.deploy(&held, &spec, None).await.unwrap();
    let leader_pid: i32 = info.container_id.parse().unwrap();
    drop(held);

    assert!(
        wait_until(Duration::from_secs(5), || {
            fs::read_to_string(&helper_pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .is_some()
                && ignores.exists()
        })
        .await,
        "adopted stubborn helper pid file was never written"
    );
    let helper_pid: i32 = fs::read_to_string(&helper_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(is_pid_alive(helper_pid));

    // Hand over to a second provider without restarting.
    p1.detach_all().await;
    let p2 = make_provider(dir.path(), &[(url, body.clone())], |p| {
        p.adopt_poll_interval = Duration::from_millis(30);
    });
    let said = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events = Arc::clone(&said);
    p2.set_event_recorder(move |_, event, detail| {
        events
            .lock()
            .unwrap()
            .push((event.to_owned(), detail.to_owned()));
    });
    assert!(p2.take_over_slug("demo").await.unwrap());

    let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
    p2.stop(&held, "demo", 0).await.unwrap();

    let helper_ended = wait_until(Duration::from_millis(500), || !is_pid_alive(helper_pid)).await;
    let _ = cashpilot_desktop_runtime::process_probe::signal_pid(helper_pid as u32, true);
    assert!(!is_pid_alive(leader_pid));
    assert!(!helper_ended, "it got a signal");
    let group = format!("programs that it started may still run (process group {leader_pid})");
    let said = said.lock().unwrap();
    assert!(
        said.contains(&("left_running".to_owned(), group)),
        "{said:?}"
    );
}
