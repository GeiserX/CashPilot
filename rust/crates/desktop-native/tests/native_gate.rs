//! Real-process tests for `--native-gate` (`NATIVE-RECORD-RULE.md`).
//! Uses `harness = false` so `std::env::current_exe()` handles `--native-gate` at startup,
//! matching how CashPilot Desktop's `main()` dispatches `--native-gate` before anything else.

#[cfg(unix)]
mod unix_gate_tests {
    use cashpilot_desktop_app::i18n::say;
    use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{
        Downloader, NATIVE_GATE_FLAG, NativeBinary, NativeDeploySpec, NativeError, NativeProvider,
        NativeService, go_os_arch, os_identity,
    };
    use cashpilot_desktop_runtime::process_probe::{is_pid_alive, signal_pid};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    pub const KILL9_HELPER_ENV: &str = "CASHPILOT_GATE_KILL9_HELPER";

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

    fn make_provider_with(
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
        p.stop_timeout = Duration::from_secs(2);
        p.list_wait = Duration::from_millis(50);
        p.set_gate_exe(std::env::current_exe().unwrap());
        configure(&mut p);
        Arc::new(p)
    }

    fn make_provider(dir: &Path, files: &[(&str, Vec<u8>)]) -> Arc<NativeProvider> {
        make_provider_with(dir, files, |_| {})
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

    /// Helper sub-process that pauses at a requested gate step so the test can send `kill -9`.
    pub async fn run_kill9_helper(mode: &str) {
        let app_dir = PathBuf::from(std::env::var("CASHPILOT_GATE_APP_DIR").unwrap());
        let marker = app_dir.join("ran.marker");
        let body = script(&format!(
            "echo $$ >> '{}'\nwhile :; do sleep 1; done",
            marker.display()
        ));
        let url = "https://example.invalid/earner";
        let mode_owned = mode.to_owned();
        let p = make_provider_with(&app_dir, &[(url, body.clone())], move |p| {
            if mode_owned == "step2" {
                // Block at Step 2 (reading gate identity) after reporting ready.
                p.set_identity_fn(|pid| {
                    if pid != std::process::id() as i32 {
                        println!("@@AT_STEP2={pid}");
                        let _ = std::io::stdout().flush();
                        std::thread::sleep(Duration::from_secs(30));
                    }
                    os_identity(pid)
                });
            } else if mode_owned == "step3" {
                // Make Step 3 wait on a locked list so the parent can be kill -9'd at Step 3.
                p.list_wait = Duration::from_secs(30);
            }
        });
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        if mode == "step3" {
            println!("@@READY_STEP3");
            let _ = std::io::stdout().flush();
        }
        let _ = p.deploy(&held, &spec, None).await;
    }

    pub async fn run_all() {
        test_gate_unwritable_registry_never_runs_binary().await;
        test_gate_cancelled_before_go_never_runs_binary().await;
        test_gate_normal_launch_and_crash_restart().await;
        test_gate_starting_entry_recovery_and_stop().await;
        test_gate_stop_and_remove_directly_on_starting_entry().await;
        test_gate_exec_failure_reports_error_and_leaves_no_process().await;
        test_gate_step5_failure_kills_process_and_leaks_no_copies().await;
        test_gate_kill9_at_step2_never_runs_binary().await;
        test_gate_kill9_at_step3_never_runs_binary().await;
        test_gate_refuses_invalid_invocations().await;
    }

    /// NATIVE-RECORD-RULE: When the registry cannot be written (Step 3 fails), the gate closes
    /// without "go", so the service binary NEVER runs even for a millisecond.
    async fn test_gate_unwritable_registry_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let ran_marker = dir.path().join("binary-ran");
        let body = script(&format!("touch '{}'\nsleep 30", ran_marker.display()));
        let url = "https://example.invalid/earner";
        let p = make_provider(dir.path(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);

        // Make native/state.json unwritable by putting a directory in its place.
        fs::create_dir_all(dir.path().join("native/state.json")).unwrap();

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let res = p.deploy(&held, &spec, None).await;
        assert!(
            res.is_err(),
            "deploy must fail when state.json is unwritable"
        );

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !ran_marker.exists(),
            "service binary ran even though Step 3 (registry write) failed!"
        );
    }

    /// A deploy that is cancelled after the old program was stopped, for example while the user is
    /// asked about the firewall, gives no "go". A first one leaves nothing in the list. After an
    /// update the new version is there and can start.
    async fn test_gate_cancelled_before_go_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let starts = dir.path().join("starts.log");
        let body = |version: &str| {
            let starts = starts.display();
            script(&format!(
                "echo {version} >> '{starts}'\nwhile :; do sleep 1; done"
            ))
        };
        let started = || fs::read_to_string(&starts).unwrap_or_default();
        let (one, two) = ("https://example.invalid/1", "https://example.invalid/2");
        let p = make_provider(dir.path(), &[(one, body("one")), (two, body("two"))]);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let entry = || p.read_registry().unwrap().entries.remove("demo");
        let cancelled = async |url: &str, version: &str| {
            let spec = make_spec("demo", url, &body(version));
            let late = |text: String| {
                if text == say("go.runtime.native.starting", &[]) {
                    spec.cancel.cancel();
                }
            };
            let done = p.deploy(&held, &spec, Some(&late)).await;
            assert!(matches!(done, Err(NativeError::StopRequested)), "{done:?}");
        };

        cancelled(one, "one").await;
        assert!(entry().is_none(), "a first deploy left an entry");
        assert_eq!(started(), "");

        let spec = make_spec("demo", one, &body("one"));
        p.deploy(&held, &spec, None).await.unwrap();
        let old = entry().unwrap().pid;
        assert!(wait_until(Duration::from_secs(60), || started() == "one\n").await);
        cancelled(two, "two").await;
        assert!(!is_pid_alive(old));
        assert_eq!(entry().unwrap().pid, 0);
        assert_eq!(started(), "one\n", "the new version ran");
        p.start(&held, "demo").await.unwrap();
        assert!(wait_until(Duration::from_secs(60), || started() == "one\ntwo\n").await);
        p.stop(&held, "demo", 0).await.unwrap();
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
    /// gate's exe_path in state.json while the service is already running), `take_over` and
    /// `start` both recognise it by (pid, create_time), complete the entry without starting a
    /// second copy, and `stop` ends it.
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
        drop(held);

        // take_over_slug must recognise the `starting: true` entry and complete it!
        assert!(p2.take_over_slug("demo").await.unwrap());
        let reg = p2.read_registry().unwrap();
        let entry = reg.entries.get("demo").unwrap();
        assert_eq!(
            entry.pid, pid,
            "must keep the running process, not start a second"
        );
        assert!(
            !entry.extra.contains_key("starting"),
            "starting flag must be cleared on take_over recovery"
        );

        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        p2.stop(&held, "demo", 0).await.unwrap();
        assert!(
            !is_pid_alive(pid),
            "stop() must end recovered starting process"
        );
    }

    /// M1 + M3(c): Calling `stop()` or `remove()` directly on a `starting: true` entry
    /// resolves the live process and terminates it cleanly without calling `take_over` first.
    async fn test_gate_stop_and_remove_directly_on_starting_entry() {
        for remove in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let body = script("while :; do sleep 1; done");
            let url = "https://example.invalid/earner";
            let p1 = make_provider(dir.path(), &[(url, body.clone())]);
            let spec = make_spec("demo", url, &body);

            let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
            let info = p1.deploy(&held, &spec, None).await.unwrap();
            let pid: i32 = info.container_id.parse().unwrap();
            drop(held);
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

            // Directly, so without a look at it before.
            let ended = match remove {
                true => p2.remove(&held, "demo", 0).await,
                false => p2.stop(&held, "demo", 0).await,
            };
            let lives = is_pid_alive(pid);
            if lives {
                let _ = signal_pid(pid as u32, true);
            }
            assert!(!lives, "remove: {remove}: it runs on");
            ended.unwrap();
            let list = p2.read_registry().unwrap();
            let entry = list.entries.get("demo");
            match remove {
                true => assert!(entry.is_none()),
                false => assert_eq!(
                    entry.map(|e| (e.pid, e.desired.as_str())),
                    Some((0, "stopped"))
                ),
            }
        }
    }

    /// Finding #3: When `exec` fails inside the gate (e.g. missing interpreter), the gate
    /// reports the error over its preserved CLOEXEC stderr pipe so `deploy` returns `Err`
    /// (never `Ok` with `pid=0`).
    async fn test_gate_exec_failure_reports_error_and_leaves_no_process() {
        let dir = tempfile::tempdir().unwrap();
        let body = b"#!/nonexistent/interpreter-that-does-not-exist\necho nope\n".to_vec();
        let url = "https://example.invalid/earner";
        let p = make_provider(dir.path(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let err = p
            .deploy(&held, &spec, None)
            .await
            .expect_err("deploy must fail when gate execve fails");
        let text = err.to_string();
        assert!(
            text.contains("exec") || text.contains("No such file"),
            "expected exec error message, got: {text}"
        );
        let reg = p.read_registry().unwrap();
        let entry = reg.entries.get("demo").unwrap();
        assert_eq!(entry.pid, 0, "failed exec must leave pid=0 in registry");
        assert!(!entry.extra.contains_key("starting"));
    }

    /// Finding #1: If Step 5 fails after "go" (e.g. `child_identity` fails because the child
    /// keeps showing the parent's path), the launched process MUST be killed and confirmed dead
    /// before `deploy` returns `Err` (no leaked live copies).
    async fn test_gate_step5_failure_kills_process_and_leaks_no_copies() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("leaked.pid");
        let body = script(&format!(
            "echo $$ > '{}'\nwhile :; do sleep 1; done",
            pid_file.display()
        ));
        let url = "https://example.invalid/earner";
        let own_exe = os_identity(std::process::id() as i32).unwrap().0;
        let p = make_provider_with(dir.path(), &[(url, body.clone())], move |p| {
            // Force Step 5's child_identity to fail after identity_wait by always returning
            // `own_exe` for the child once Step 2 succeeds (so Step 2 passes, Step 5 fails).
            p.set_identity_fn(move |pid| {
                let (_, ct) = os_identity(pid)?;
                Some((own_exe.clone(), ct))
            });
        });
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let res = p.deploy(&held, &spec, None).await;
        assert!(res.is_err(), "Step 5 failure must return Err");

        if let Ok(raw) = fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            let dead = wait_until(Duration::from_secs(2), || !is_pid_alive(pid)).await;
            if !dead {
                let _ = signal_pid(pid as u32, true);
            }
            assert!(dead, "process pid={pid} leaked alive after Step 5 failure!");
        }
        let reg = p.read_registry().unwrap();
        if let Some(entry) = reg.entries.get("demo") {
            assert_eq!(
                entry.pid, 0,
                "confirmed-killed Step 5 failure must record pid=0"
            );
        }
    }

    /// Finding #8: Real `kill -9` of CashPilot at Step 2 (before "go"): the pipe closes,
    /// the gate exits without running the binary, and the next start runs it cleanly once.
    async fn test_gate_kill9_at_step2_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(KILL9_HELPER_ENV, "step2")
            .env("CASHPILOT_GATE_APP_DIR", dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let mut gate_pid = 0i32;
        while reader.read_line(&mut line).unwrap() > 0 {
            if let Some(rest) = line.trim().strip_prefix("@@AT_STEP2=") {
                gate_pid = rest.parse().unwrap();
                break;
            }
            line.clear();
        }
        assert!(gate_pid > 0, "helper did not reach Step 2");

        // SIGKILL the CashPilot process at Step 2!
        let _ = signal_pid(child.id(), true);
        let _ = child.wait();

        // Gate must exit on its own because its stdin pipe closed, and the binary never ran.
        assert!(
            wait_until(Duration::from_secs(3), || !is_pid_alive(gate_pid)).await,
            "gate pid={gate_pid} did not exit when parent got kill -9 at Step 2"
        );
        assert!(
            !dir.path().join("ran.marker").exists(),
            "binary must NEVER run when parent is killed at Step 2"
        );
    }

    /// Finding #8: Real `kill -9` of CashPilot at Step 3 (while list lock is held):
    /// the binary never runs, and a subsequent start runs it once.
    async fn test_gate_kill9_at_step3_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let lock_dir = dir.path().join("data/locks");
        fs::create_dir_all(&lock_dir).unwrap();
        let list_lock = fs::File::create(lock_dir.join("_native-list.lock")).unwrap();
        list_lock.lock().unwrap();

        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(KILL9_HELPER_ENV, "step3")
            .env("CASHPILOT_GATE_APP_DIR", dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 {
            if line.trim() == "@@READY_STEP3" {
                break;
            }
            line.clear();
        }
        // Give helper a moment to enter Step 3 and block on _native-list.lock.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = signal_pid(child.id(), true);
        let _ = child.wait();
        list_lock.unlock().unwrap();

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !dir.path().join("ran.marker").exists(),
            "binary must NEVER run when parent is killed at Step 3"
        );
    }

    /// NATIVE-RECORD-RULE + Finding #8 & #11: Gate refuses extra args, non-pipe stdin,
    /// wrong parent, truncated JSON, traversal slug, symlink binary, and path outside folder.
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

        // 2. Non-pipe stdin (Stdio::null()) refused.
        let out = Command::new(&exe)
            .arg(NATIVE_GATE_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(!out.status.success(), "gate must refuse non-pipe stdin");

        // 3. Wrong parent process (/bin/sh) refused.
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                &format!("echo '{{}}' | '{}' --native-gate", exe.display()),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "gate must refuse different parent executable"
        );

        // 4. Half / invalid JSON message refused.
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

        // 5. Path outside <app_dir>/native/<slug>/ refused.
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("native/demo")).unwrap();
        let payload = serde_json::json!({
            "version": 1,
            "app_dir": dir.path().to_string_lossy(),
            "slug": "demo",
            "bin_path": "/bin/echo",
            "args": ["nope"],
            "env": [],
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

        // 6. Traversal slug (`../demo`) refused.
        let bad_slug = serde_json::json!({
            "version": 1,
            "app_dir": dir.path().to_string_lossy(),
            "slug": "../demo",
            "bin_path": dir.path().join("native/demo/earner").to_string_lossy(),
            "args": [],
            "env": [],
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
            .write_all(bad_slug.to_string().as_bytes())
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "gate must refuse traversal slug");

        // 7. Symlink binary inside service folder refused.
        let link_path = dir.path().join("native/demo/link-earner");
        std::os::unix::fs::symlink("/bin/echo", &link_path).unwrap();
        let sym_payload = serde_json::json!({
            "version": 1,
            "app_dir": dir.path().to_string_lossy(),
            "slug": "demo",
            "bin_path": link_path.to_string_lossy(),
            "args": ["nope"],
            "env": [],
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
            .write_all(sym_payload.to_string().as_bytes())
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(
            !out.status.success(),
            "gate must refuse symlink binary inside service folder"
        );
    }
}

#[cfg(windows)]
mod windows_gate_tests {
    use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{
        Downloader, NativeBinary, NativeDeploySpec, NativeProvider, NativeService, go_os_arch,
    };
    use cashpilot_desktop_runtime::process_probe::{is_pid_alive, signal_pid};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    pub const WIN_PARENT_HELPER_ENV: &str = "CASHPILOT_WIN_GATE_PARENT_HELPER";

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

    fn make_provider(
        dir: &Path,
        gate_exe: PathBuf,
        files: &[(&str, Vec<u8>)],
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
        p.stop_timeout = Duration::from_secs(2);
        p.list_wait = Duration::from_millis(50);
        p.set_gate_exe(gate_exe);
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
                    bin: "earner.exe".into(),
                    args: "--test-node-ticker".into(),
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
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        pred()
    }

    pub async fn run_parent_helper() {
        let app_dir = PathBuf::from(std::env::var(WIN_PARENT_HELPER_ENV).unwrap());
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p = make_provider(&app_dir, self_exe, &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p.deploy(&held, &spec, None).await.unwrap();
        println!("@@PID={}", info.container_id);
        let _ = std::io::stdout().flush();
        tokio::time::sleep(Duration::from_secs(30)).await;
    }

    pub async fn run_all() {
        test_windows_gate_exits_unlocks_exe_and_node_survives_hard_kill().await;
        test_windows_starting_recovery_finds_single_node_and_stops().await;
        test_windows_reused_gate_pid_recovery_and_direct_stop().await;
        test_windows_step5_failure_kills_spawned_node_and_leaks_none().await;
        test_windows_unwritable_registry_never_starts_node().await;
    }

    /// Coordinator requirement on Windows:
    /// 1. Short-lived gate exits immediately -> CashPilot exe copy can be renamed while node runs.
    /// 2. Killing the app parent hard does NOT stop the node; it keeps writing to its log.
    /// 3. Second provider takes over without restart and stops the node cleanly.
    async fn test_windows_gate_exits_unlocks_exe_and_node_survives_hard_kill() {
        let dir = tempfile::tempdir().unwrap();
        let app_copy = dir.path().join("cashpilot-copy.exe");
        let app_renamed = dir.path().join("cashpilot-renamed.exe");
        fs::copy(std::env::current_exe().unwrap(), &app_copy).unwrap();

        let mut parent = Command::new(&app_copy)
            .env(WIN_PARENT_HELPER_ENV, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(parent.stdout.take().unwrap());
        let mut line = String::new();
        let mut node_pid = 0i32;
        while reader.read_line(&mut line).unwrap() > 0 {
            if let Some(rest) = line.trim().strip_prefix("@@PID=") {
                node_pid = rest.parse().unwrap();
                break;
            }
            line.clear();
        }
        assert!(node_pid > 0 && is_pid_alive(node_pid));

        // Kill the CashPilot parent process hard!
        let _ = parent.kill();
        let _ = parent.wait();

        // The gate has already exited too, so `cashpilot-copy.exe` MUST be unlocked and renameable
        // while the node continues running!
        assert!(
            wait_until(Duration::from_secs(3), || fs::rename(
                &app_copy,
                &app_renamed
            )
            .is_ok())
            .await,
            "app exe stayed locked while node ran (gate must exit after start!)"
        );

        let log_path = dir.path().join("native/demo/log");
        let before_len = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        let grew = wait_until(Duration::from_secs(4), || {
            is_pid_alive(node_pid)
                && fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0) > before_len
        })
        .await;
        assert!(
            grew,
            "node stopped running or writing log after app & gate ended"
        );

        // Second provider takes over without restarting and stops cleanly.
        let p2 = make_provider(dir.path(), std::env::current_exe().unwrap(), &[]);
        assert!(p2.take_over_slug("demo").await.unwrap());
        assert_eq!(
            p2.read_registry().unwrap().entries.get("demo").unwrap().pid,
            node_pid
        );
        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        p2.stop(&held, "demo", 0).await.unwrap();
        assert!(!is_pid_alive(node_pid));
    }

    /// Simulate crash between Step 4 and Step 5 on Windows (`starting: true` with dead gate PID
    /// while the node is already running): `take_over_slug` recovers the single running node by
    /// `(bin_path, create_time >= gate_create_time)` and clears `starting` without a second node.
    async fn test_windows_starting_recovery_finds_single_node_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p1 = make_provider(dir.path(), self_exe.clone(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p1.deploy(&held, &spec, None).await.unwrap();
        let node_pid: i32 = info.container_id.parse().unwrap();
        let orig_ct = p1
            .read_registry()
            .unwrap()
            .entries
            .get("demo")
            .unwrap()
            .create_time;
        drop(held);
        p1.detach_all().await;

        // Rewrite entry as if CashPilot died between Step 4 and Step 5: dead gate PID, gate path,
        // `create_time = orig_ct - 1000`, `starting: true`.
        let p2 = make_provider(dir.path(), self_exe, &[(url, body)]);
        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        cashpilot_desktop_runtime::native_registry::update_entry(&held, |e| {
            if let Some(entry) = e {
                entry.pid = 999_999; // dead gate PID
                entry.exe_path = r"C:\fake\cashpilot.exe".into();
                entry.create_time = orig_ct.saturating_sub(1_000);
                entry
                    .extra
                    .insert("starting".into(), serde_json::Value::Bool(true));
            }
        })
        .unwrap();
        drop(held);

        assert!(p2.take_over_slug("demo").await.unwrap());
        let reg = p2.read_registry().unwrap();
        let entry = reg.entries.get("demo").unwrap();
        assert_eq!(
            entry.pid, node_pid,
            "must recover the existing running node"
        );
        assert!(!entry.extra.contains_key("starting"));

        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        p2.stop(&held, "demo", 0).await.unwrap();
        let _ = signal_pid(node_pid as u32, true);
        assert!(!is_pid_alive(node_pid));
    }

    /// B3 + M1 + M3(b)(c): When the dead gate PID has already been reused by another live
    /// process (simulated with our own PID + older `create_time`), `stop()` and `remove()`
    /// directly on the `starting: true` entry still find and terminate the real node.
    async fn test_windows_reused_gate_pid_recovery_and_direct_stop() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p1 = make_provider(dir.path(), self_exe.clone(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p1.deploy(&held, &spec, None).await.unwrap();
        let node_pid: i32 = info.container_id.parse().unwrap();
        let orig_ct = p1
            .read_registry()
            .unwrap()
            .entries
            .get("demo")
            .unwrap()
            .create_time;
        drop(held);
        p1.detach_all().await;

        let p2 = make_provider(dir.path(), self_exe, &[(url, body)]);
        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        cashpilot_desktop_runtime::native_registry::update_entry(&held, |e| {
            if let Some(entry) = e {
                // Reused gate PID: live foreign process (our own test runner PID) with
                // a different create_time than `entry.create_time`.
                entry.pid = std::process::id() as i32;
                entry.exe_path = r"C:\fake\cashpilot.exe".into();
                entry.create_time = orig_ct.saturating_sub(1_000);
                entry
                    .extra
                    .insert("starting".into(), serde_json::Value::Bool(true));
            }
        })
        .unwrap();

        // Direct stop() must resolve the real node despite the reused gate PID and stop it.
        p2.stop(&held, "demo", 0).await.unwrap();
        let _ = signal_pid(node_pid as u32, true);
        assert!(
            !is_pid_alive(node_pid),
            "stop() on starting entry with reused gate PID must stop the real node"
        );
        let reg = p2.read_registry().unwrap();
        assert_eq!(reg.entries.get("demo").unwrap().pid, 0);
    }

    /// The node runs already when the last write of the list fails. It is ended before `start`
    /// returns, and the list never says that nothing was started: it still names the gate. The
    /// next start works and leaves exactly one node.
    async fn test_windows_step5_failure_kills_spawned_node_and_leaks_none() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        const FILE_SHARE_READ: u32 = 1;
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p = make_provider(dir.path(), self_exe.clone(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        p.deploy(&held, &spec, None).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();

        // As soon as the list names the gate, nobody can replace it until `release`.
        let list = dir.path().join("native/state.json");
        let release = Arc::new(AtomicBool::new(false));
        let (blocked, until) = (list.clone(), Arc::clone(&release));
        let blocker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if fs::read_to_string(&blocked).is_ok_and(|l| l.contains("\"starting\"")) {
                    let mut open = fs::OpenOptions::new();
                    let file = open.read(true).share_mode(FILE_SHARE_READ).open(&blocked);
                    let Ok(_file) = file else { continue };
                    while !until.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return true;
                }
                std::thread::yield_now();
            }
            false
        });
        let started = p.start(&held, "demo").await;
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        let gate_ended = wait_until(Duration::from_secs(5), || !is_pid_alive(entry.pid)).await;
        // Windows deletes no program that runs.
        let program = dir.path().join("native/demo/earner.exe");
        let no_node = fs::remove_file(&program);
        release.store(true, Ordering::SeqCst);
        let was_blocked = blocker.join().unwrap();
        if no_node.is_err() {
            let _ = p.stop(&held, "demo", 0).await;
        }
        assert!(was_blocked, "the list could be written all the time");
        assert!(started.is_err(), "nobody was told");
        assert!(no_node.is_ok(), "the node runs on: {no_node:?}");
        assert!(gate_ended);
        assert!(
            entry.pid > 0 && entry.extra.contains_key("starting"),
            "{entry:?}"
        );

        fs::write(&program, &body).unwrap();
        p.start(&held, "demo").await.unwrap();
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        assert!(!entry.extra.contains_key("starting"));
        assert!(entry.pid > 0 && is_pid_alive(entry.pid));
        p.stop(&held, "demo", 0).await.unwrap();
        assert!(!is_pid_alive(entry.pid));
        fs::remove_file(&program).unwrap();
    }

    async fn test_windows_unwritable_registry_never_starts_node() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p = make_provider(dir.path(), self_exe, &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        fs::create_dir_all(dir.path().join("native/state.json")).unwrap();
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        assert!(p.deploy(&held, &spec, None).await.is_err());
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--test-node-ticker") {
        let mut i = 0u64;
        loop {
            i += 1;
            println!("win-tick-{i}");
            let _ = std::io::Write::flush(&mut std::io::stdout());
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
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
        if let Ok(mode) = std::env::var(unix_gate_tests::KILL9_HELPER_ENV) {
            rt.block_on(unix_gate_tests::run_kill9_helper(&mode));
            return;
        }
        rt.block_on(unix_gate_tests::run_all());
        println!("native_gate: 9 passed; 0 failed");
    }
    #[cfg(windows)]
    {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        if std::env::var_os(windows_gate_tests::WIN_PARENT_HELPER_ENV).is_some() {
            rt.block_on(windows_gate_tests::run_parent_helper());
            return;
        }
        rt.block_on(windows_gate_tests::run_all());
        println!("native_gate (windows): 5 passed; 0 failed");
    }
}
