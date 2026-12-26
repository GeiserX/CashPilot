//! Real-process tests for `--native-gate` (`NATIVE-RECORD-RULE.md`).
//! Uses `harness = false` so `std::env::current_exe()` handles `--native-gate` at startup,
//! matching how CashPilot Desktop's `main()` dispatches `--native-gate` before anything else.

#[cfg(unix)]
mod unix_gate_tests {
    use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{
        Downloader, NATIVE_GATE_FLAG, NativeBinary, NativeDeploySpec, NativeProvider,
        NativeService, go_os_arch,
    };
    use cashpilot_desktop_runtime::process_probe::is_pid_alive;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct StaticDownloader(BTreeMap<String, Vec<u8>>);

    impl Downloader for StaticDownloader {
        fn get<'a>(
            &'a self,
            url: &'a str,
            _max: u64,
        ) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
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

    fn make_provider(dir: &Path, files: &[(&str, Vec<u8>)]) -> Arc<NativeProvider> {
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
        p.stop_timeout = Duration::from_secs(2);
        p.list_wait = Duration::from_millis(50);
        p.set_gate_exe(std::env::current_exe().unwrap());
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

    pub async fn run_all() {
        test_gate_unwritable_registry_never_runs_binary().await;
        test_gate_normal_launch_and_crash_restart().await;
        test_gate_starting_entry_recovery_and_stop().await;
        test_gate_refuses_invalid_invocations().await;
    }

    /// NATIVE-RECORD-RULE: When the registry cannot be written (Step 3 fails), the gate closes
    /// without "go", so the service binary NEVER runs even for a millisecond.
    async fn test_gate_unwritable_registry_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let ran_marker = dir.path().join("binary-ran");
        let body = script(&format!(
            "touch '{}'\nsleep 30",
            ran_marker.display()
        ));
        let url = "https://example.invalid/earner";
        let p = make_provider(dir.path(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);

        // Make native/state.json unwritable by putting a directory in its place.
        fs::create_dir_all(dir.path().join("native/state.json")).unwrap();

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let res = p.deploy(&held, &spec, None).await;
        assert!(res.is_err(), "deploy must fail when state.json is unwritable");

        // Wait briefly to prove the binary was never exec'd.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !ran_marker.exists(),
            "service binary ran even though Step 3 (registry write) failed!"
        );
    }

    /// NATIVE-RECORD-RULE: Normal launch via `--native-gate` removes `starting` at Step 5,
    /// records the service's exe_path and pid, and updates `recorded` so crash-restart works.
    async fn test_gate_normal_launch_and_crash_restart() {
        let dir = tempfile::tempdir().unwrap();
        let starts_file = dir.path().join("starts.log");
        let body = script(&format!(
            "echo $$ >> '{}'\nwhile :; do sleep 1; done",
            starts_file.display()
        ));
        let url = "https://example.invalid/earner";
        let p = make_provider(dir.path(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p.deploy(&held, &spec, None).await.unwrap();
        let pid1: i32 = info.container_id.parse().unwrap();
        assert!(pid1 > 0 && is_pid_alive(pid1));

        let reg = p.read_registry().unwrap();
        let entry = reg.entries.get("demo").unwrap();
        assert_eq!(entry.pid, pid1);
        assert!(
            !entry.extra.contains_key("starting"),
            "starting flag must be removed after Step 5"
        );
        drop(held);

        // Crash the service and verify the supervisor respawns it via the gate.
        let _ = cashpilot_desktop_runtime::process_probe::signal_process_group(pid1 as u32, true);
        let restarted = wait_until(Duration::from_secs(5), || {
            p.read_registry()
                .ok()
                .and_then(|r| r.entries.get("demo").map(|e| e.pid))
                .is_some_and(|pid| pid > 0 && pid != pid1 && is_pid_alive(pid))
        })
        .await;
        assert!(restarted, "service did not respawn after crash under gate");

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();
    }

    /// NATIVE-RECORD-RULE: If CashPilot dies after Step 4 (leaving `starting: true` and the
    /// gate's exe_path in state.json while the service is already running), the next `start`
    /// recognises it by (pid, create_time), completes the entry without starting a second copy,
    /// and `stop` ends it.
    async fn test_gate_starting_entry_recovery_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        let p1 = make_provider(dir.path(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);

        let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p1.deploy(&held, &spec, None).await.unwrap();
        let pid: i32 = info.container_id.parse().unwrap();
        drop(held);
        // Detach p1 so the process keeps running, then simulate a `starting: true` entry
        // with the gate's exe_path (as if p1 had died right after Step 4).
        p1.detach_all().await;

        let p2 = make_provider(dir.path(), &[(url, body.clone())]);
        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        cashpilot_desktop_runtime::native_registry::update_entry(&held, |e| {
            if let Some(entry) = e {
                entry.exe_path = std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                entry
                    .extra
                    .insert("starting".into(), serde_json::Value::Bool(true));
            }
        })
        .unwrap();

        // Next start must keep the running process, complete the entry, and start no second copy.
        p2.start(&held, "demo").await.unwrap();
        let reg = p2.read_registry().unwrap();
        let entry = reg.entries.get("demo").unwrap();
        assert_eq!(entry.pid, pid, "must keep the running process, not start a second");
        assert!(
            !entry.extra.contains_key("starting"),
            "starting flag must be cleared on recovery"
        );

        // And stop() must terminate it cleanly.
        p2.stop(&held, "demo", 0).await.unwrap();
        assert!(!is_pid_alive(pid), "stop() must end recovered starting process");
    }

    /// NATIVE-RECORD-RULE: Gate started with extra args, path outside service dir, or half a
    /// message refuses to run anything and exits non-zero.
    async fn test_gate_refuses_invalid_invocations() {
        let exe = std::env::current_exe().unwrap();

        // 1. Extra argument refused.
        let out = Command::new(&exe)
            .args([NATIVE_GATE_FLAG, "--extra"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(!out.status.success(), "gate must refuse extra arguments");

        // 2. Half / invalid JSON message refused.
        let mut child = Command::new(&exe)
            .arg(NATIVE_GATE_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"{\"version\":1,\"slug\":")
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "gate must refuse truncated message");

        // 3. Path outside <app_dir>/native/<slug>/ refused.
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("native/demo")).unwrap();
        let payload = serde_json::json!({
            "version": 1,
            "app_dir": dir.path().to_string_lossy(),
            "slug": "demo",
            "bin_path": "/bin/echo",
            "args": ["nope"],
            "env": [],
            "log_path": dir.path().join("native/demo/log").to_string_lossy(),
            "expected_sha256": ""
        });
        let mut child = Command::new(&exe)
            .arg(NATIVE_GATE_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(
            !out.status.success(),
            "gate must refuse binary outside service folder"
        );
    }
}

fn main() {
    if std::env::args().nth(1).as_deref()
        == Some(cashpilot_desktop_native::native::NATIVE_GATE_FLAG)
    {
        std::process::exit(cashpilot_desktop_native::native::run_native_gate());
    }
    #[cfg(unix)]
    {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(unix_gate_tests::run_all());
        println!("native_gate: 4 passed; 0 failed");
    }
}
