//! Real-process tests for `--native-gate` (`NATIVE-RECORD-RULE.md`).
//! Uses `harness = false` so `std::env::current_exe()` handles `--native-gate` at startup,
//! matching how CashPilot Desktop's `main()` dispatches `--native-gate` before anything else.

/// Run them in this order. The name comes first, so that a red one can be told from the lines before
/// it.
macro_rules! cases {
    ($($(#[$when:meta])* $case:ident),* $(,)?) => {$(
        $(#[$when])*
        {
            println!("case {}", stringify!($case));
            $case().await;
        }
    )*};
}

#[cfg(unix)]
mod unix_gate_tests {
    use cashpilot_desktop_app::i18n::say;
    use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{
        Downloader, Gate, NATIVE_GATE_FLAG, NativeBinary, NativeDeploySpec, NativeError,
        NativeProvider, NativeService, go_os_arch, os_identity,
    };
    use cashpilot_desktop_runtime::fault::set_hook;
    use cashpilot_desktop_runtime::native_registry::update_entry;
    use cashpilot_desktop_runtime::process_probe::{is_pid_alive, signal_pid};
    use cashpilot_desktop_runtime::uninstall::ProcessProbe;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{self, BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    pub const KILL9_HELPER_ENV: &str = "CASHPILOT_GATE_KILL9_HELPER";
    const NODE_HOME_ENV: &str = "CASHPILOT_GATE_NODE_HOME";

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
        p.set_gate(Gate::Through(std::env::current_exe().unwrap()));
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

    /// An ended process keeps its number until the one that started it has looked at it, and here
    /// that is these tests, a moment later.
    async fn has_ended(pid: i32) -> bool {
        wait_until(Duration::from_secs(5), || !is_pid_alive(pid)).await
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
        if mode == "node" {
            let home = PathBuf::from(std::env::var(NODE_HOME_ENV).unwrap());
            let (spec, body) = node_spec(&home, "");
            let p = make_provider_with(&app_dir, &[(NODE_URL, body)], |p| {
                p.set_gate(Gate::Through(gate_that_waits(&app_dir)));
            });
            let held = p.lock_for_change("mysterium", "", 0).await.unwrap();
            let _ = p.deploy(&held, &spec, None).await;
            return;
        }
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
                // Stop at the write of Step 3, so that the parent can be kill -9'd there.
                let gate = Arc::new(AtomicI32::new(0));
                let seen = Arc::clone(&gate);
                p.set_identity_fn(move |pid| {
                    if pid != std::process::id() as i32 {
                        seen.store(pid, Ordering::SeqCst);
                    }
                    os_identity(pid)
                });
                set_hook(Some(Box::new(move |point| {
                    if point == "write state.json" {
                        println!("@@AT_STEP3={}", gate.load(Ordering::SeqCst));
                        let _ = std::io::stdout().flush();
                        std::thread::sleep(Duration::from_secs(30));
                    }
                    Ok(())
                })));
            }
        });
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let _ = p.deploy(&held, &spec, None).await;
    }

    pub async fn run_all() {
        cases!(
            test_gate_unwritable_registry_never_runs_binary,
            test_gate_cancelled_before_go_never_runs_binary,
            test_gate_normal_launch_and_crash_restart,
            test_gate_starting_entry_recovery_and_stop,
            test_gate_stop_and_remove_directly_on_starting_entry,
            test_gate_exec_failure_reports_error_and_leaves_no_process,
            test_gate_failed_start_leaves_the_wish_of_before,
            test_gate_that_ends_before_the_program_is_no_start,
            test_gate_that_answers_late_is_a_start,
            test_gate_start_that_failed_on_the_disk_changes_no_wish,
            test_gate_start_that_is_in_the_list_is_a_good_one,
            test_gate_that_is_still_there_confirms_nothing,
            #[cfg(target_os = "linux")]
            test_gate_start_before_a_clock_change_is_confirmed,
            test_gate_start_that_nobody_noted_is_a_good_one,
            test_gate_redeploy_that_does_not_start_keeps_the_old_version,
            test_gate_roll_back_stops_when_the_mark_stays,
            test_gate_program_that_cannot_be_read_stays_recoverable,
            test_gate_program_that_cannot_be_read_is_stopped_by_its_app,
            test_gate_one_identity_has_one_node,
            test_gate_node_is_told_the_folder_that_is_locked,
            test_gate_that_is_alone_with_its_orders_keeps_the_identity,
            test_gate_identity_is_taken_while_the_node_lives,
            test_gate_what_a_node_left_behind,
            test_gate_step5_failure_kills_process_and_leaks_no_copies,
            test_gate_kill9_at_step2_never_runs_binary,
            test_gate_kill9_at_step3_never_runs_binary,
            test_gate_refuses_invalid_invocations,
        );
    }

    /// NATIVE-RECORD-RULE: When the registry cannot be written (Step 3 fails), the gate closes
    /// without "go", so the service binary NEVER runs even for a millisecond.
    async fn test_gate_unwritable_registry_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let ran_marker = dir.path().join("binary-ran");
        let body = script(&format!("touch '{}'\nsleep 30", ran_marker.display()));
        let url = "https://example.invalid/earner";
        // The list can be read before, and no longer be written once the gate is there.
        let list = dir.path().join("native/state.json");
        let gate_seen = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&gate_seen);
        let p = make_provider_with(dir.path(), &[(url, body.clone())], move |p| {
            p.set_identity_fn(move |pid| {
                if pid != std::process::id() as i32 && !seen.swap(true, Ordering::SeqCst) {
                    fs::create_dir(&list).unwrap();
                }
                os_identity(pid)
            });
        });
        let spec = make_spec("demo", url, &body);

        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let res = p.deploy(&held, &spec, None).await;
        assert!(
            res.is_err(),
            "deploy must fail when state.json is unwritable"
        );
        assert!(gate_seen.load(Ordering::SeqCst), "no gate was started");

        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !ran_marker.exists(),
            "service binary ran even though Step 3 (registry write) failed!"
        );
    }

    /// A deploy that is cancelled after the old program was stopped, for example while the user is
    /// asked about the firewall, gives no "go". A first one leaves nothing in the list. After an
    /// update the old version is there again. It does not run, and can start.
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
        let old = entry().unwrap();
        assert!(wait_until(Duration::from_secs(60), || started() == "one\n").await);
        cancelled(two, "two").await;
        assert!(!is_pid_alive(old.pid));
        assert_eq!(started(), "one\n", "it started a program after its end");
        assert_eq!(entry().unwrap(), old);
        assert_eq!(fs::read(&old.bin_path).unwrap(), body("one"));
        p.start(&held, "demo").await.unwrap();
        assert!(wait_until(Duration::from_secs(60), || started() == "one\none\n").await);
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
            has_ended(pid).await,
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
            let lives = !has_ended(pid).await;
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
        assert_eq!(reg.entries.get("demo"), None, "nothing was there before");
    }

    /// A start that fails changes no wish: what was stopped stays stopped, and what shall run
    /// still shall.
    async fn test_gate_failed_start_leaves_the_wish_of_before() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        let p = make_provider(dir.path(), &[(url, body.clone())]);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let spec = make_spec("demo", url, &body);
        p.deploy(&held, &spec, None).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();
        let program = dir.path().join("native/demo/earner");
        fs::write(&program, "#!/nonexistent/interpreter\n").unwrap();
        for wish in ["stopped", "running"] {
            cashpilot_desktop_runtime::native_registry::update_entry(&held, |e| {
                e.as_mut().unwrap().desired = wish.into();
            })
            .unwrap();
            let before = p.read_registry().unwrap().entries;
            p.start(&held, "demo").await.unwrap_err();
            assert_eq!(p.read_registry().unwrap().entries, before, "{wish}");
        }
    }

    /// The gate got its orders and ends without the program: it says nothing, only a part of its
    /// answer, or nothing for too long. That is no start, so the list is as before.
    async fn test_gate_that_ends_before_the_program_is_no_start() {
        let url = "https://example.invalid/earner";
        for (does, says) in [
            ("exit 0", "ended before its start"),
            ("printf 'ex' >&2; kill -9 $$", "ex"),
            ("exec sleep 60", "timed out"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let gate = write_program(dir.path(), &format!("cat > /dev/null\n{does}"));
            let ran = dir.path().join("ran");
            let body = script(&format!(
                "touch '{}'\nwhile :; do sleep 1; done",
                ran.display()
            ));
            let good = make_provider(dir.path(), &[(url, body.clone())]);
            let bad = make_provider_with(dir.path(), &[(url, body.clone())], |p| {
                p.set_gate(Gate::Through(gate));
            });
            let spec = make_spec("demo", url, &body);
            let held = bad.lock_for_change("demo", "Demo", 0).await.unwrap();
            let first = bad.deploy(&held, &spec, None).await.map(|_| ());
            assert_eq!(bad.read_registry().unwrap().entries.get("demo"), None);
            let first = first.expect_err(does).to_string();
            assert!(first.contains(says), "{does}: {first}");
            assert!(!ran.exists(), "{does}");
            if says != "ended before its start" {
                continue;
            }

            good.deploy(&held, &spec, None).await.unwrap();
            good.stop(&held, "demo", 0).await.unwrap();
            let before = good.read_registry().unwrap().entries;
            bad.start(&held, "demo").await.expect_err(does);
            assert_eq!(bad.read_registry().unwrap().entries, before, "{does}");
        }
    }

    /// An answer that takes a while is a good start all the same.
    async fn test_gate_that_answers_late_is_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let gate = gate_that_waits(dir.path());
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        let p = make_provider_with(dir.path(), &[(url, body.clone())], |p| {
            p.set_gate(Gate::Through(gate));
        });
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let go = dir.path().join("go");
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            fs::write(go, "").unwrap();
        });
        let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
        let entry = p.read_registry().unwrap().entries.remove("demo");
        later.join().unwrap();
        let pid: i32 = info.unwrap().container_id.parse().unwrap();
        let entry = entry.unwrap();
        let lives = is_pid_alive(pid);
        p.stop(&held, "demo", 0).await.unwrap();
        assert!(dir.path().join("has-its-orders").exists());
        assert!(pid > 0 && lives);
        assert_eq!((entry.pid, entry.desired.as_str()), (pid, "running"));
        assert!(!entry.extra.contains_key("starting"), "{entry:?}");
        assert!(!entry.extra.contains_key("wantedWhenStarted"), "{entry:?}");
    }

    /// The gate of the app, which waits in `dir` once it has its orders: see [`wait_with_orders`].
    fn gate_that_waits(dir: &Path) -> PathBuf {
        let gate = std::env::current_exe().unwrap();
        let (own, dir_text) = (gate.display(), dir.display());
        write_program(
            dir,
            &format!("export {GATE_WAITS_ENV}='{dir_text}'\nexec '{own}' \"$@\""),
        )
    }

    pub const GATE_WAITS_ENV: &str = "CASHPILOT_GATE_WAITS";

    /// In the gate: it has its orders, and it is not the program yet. It says so with one file, and
    /// goes on when the other one is there.
    pub fn wait_with_orders(dir: PathBuf) {
        set_hook(Some(Box::new(move |point| {
            if point.starts_with("becomes ") {
                fs::write(dir.join("has-its-orders"), "")?;
                let end = Instant::now() + Duration::from_secs(60);
                while !dir.join("go").exists() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            Ok(())
        })));
    }

    /// The list of the start is in its place, and the disk reports an error only after that. Or
    /// the way back cannot be written either. In no case is the service wanted because of a start
    /// that failed, and what was wanted before still is.
    async fn test_gate_start_that_failed_on_the_disk_changes_no_wish() {
        let url = "https://example.invalid/earner";
        let body = script("while :; do sleep 1; done");
        for wish in [None, Some("stopped"), Some("running")] {
            for back in [true, false] {
                let case = format!("{wish:?}, back: {back}");
                let dir = tempfile::tempdir().unwrap();
                let p = make_provider(dir.path(), &[(url, body.clone())]);
                let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
                let spec = make_spec("demo", url, &body);
                if let Some(wish) = wish {
                    p.deploy(&held, &spec, None).await.unwrap();
                    p.stop(&held, "demo", 0).await.unwrap();
                    update_entry(&held, |e| e.as_mut().unwrap().desired = wish.into()).unwrap();
                }
                let before = p.read_registry().unwrap().entries.remove("demo");
                let mut noted = false;
                set_hook(Some(Box::new(move |point| {
                    noted |= point == "noted demo";
                    match point {
                        "renamed state.json" if back => Err(io::Error::other("the disk")),
                        "noted demo" if !back => Err(io::Error::other("the disk")),
                        "write state.json" if noted => Err(io::Error::other("the disk")),
                        _ => Ok(()),
                    }
                })));
                let failed = match wish {
                    None => p.deploy(&held, &spec, None).await.map(|_| ()),
                    Some(_) => p.start(&held, "demo").await,
                };
                set_hook(None);
                failed.expect_err(&case);
                let left = p.read_registry().unwrap().entries.remove("demo");
                drop(held);
                if back {
                    assert_eq!(left, before, "{case}");
                    continue;
                }
                let left = left.expect("the case needs the entry of the start");
                assert!(!is_pid_alive(left.pid), "{case}");
                assert_eq!(left.desired, wish.unwrap_or("stopped"), "{case}");

                let next = make_provider(dir.path(), &[]);
                let held = next.lock_for_change("demo", "Demo", 0).await.unwrap();
                next.settle_start(&held, "demo").await.unwrap();
                let now = next.read_registry().unwrap().entries["demo"].clone();
                assert_eq!((now.pid, &now.desired), (0, &left.desired), "{case}");
                assert!(!now.extra.contains_key("starting"), "{case}");
                assert!(!now.extra.contains_key("wantedWhenStarted"), "{case}");
            }
        }
    }

    /// An entry can name the gate of its start. While that gate is there, the program may not have
    /// run yet, so nobody counts the start and the wish of before stays. A stop ends the program all
    /// the same. Once the gate is gone and the program is not, the start was a good one.
    async fn test_gate_that_is_still_there_confirms_nothing() {
        let url = "https://example.invalid/earner";
        let body = script("while :; do sleep 1; done");
        for end in ["stop", "gate", "both"] {
            let dir = tempfile::tempdir().unwrap();
            let p = make_provider(dir.path(), &[(url, body.clone())]);
            let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
            let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
            let program = Program::of(info.unwrap().container_id.parse().unwrap());
            p.detach_all().await;
            let mut gate = Command::new("/bin/sleep").arg("60").spawn().unwrap();
            let noted = gate.id() as i32;
            let start = os_identity(noted).unwrap().1;
            update_entry(&held, |e| {
                let e = e.as_mut().unwrap();
                e.desired = "stopped".into();
                for mark in ["starting", "wantedWhenStarted"] {
                    e.extra.insert(mark.into(), true.into());
                }
                let gate = serde_json::json!({ "pid": noted, "createTime": start });
                e.extra.insert("gate".into(), gate);
            })
            .unwrap();
            let entry = || p.read_registry().unwrap().entries["demo"].clone();
            let before = entry();

            p.settle_start(&held, "demo").await.unwrap();
            let open = entry();
            let started = p.start(&held, "demo").await;
            if end == "both" {
                program.end().await;
            }
            let stopped = match end {
                "stop" => p.stop(&held, "demo", 0).await,
                _ => Ok(()),
            };
            let _ = gate.kill();
            gate.wait().unwrap();
            p.settle_start(&held, "demo").await.unwrap();
            let (now, runs) = (entry(), program.runs());
            program.end().await;

            assert_eq!(open, before, "{end}: it was counted");
            started.expect_err("nobody can say that it runs");
            stopped.unwrap();
            let wanted = match end {
                "gate" => (program.pid, "running"),
                _ => (0, "stopped"),
            };
            assert_eq!((now.pid, now.desired.as_str()), wanted, "{end}");
            assert_eq!(runs, end == "gate", "{end}");
            for mark in ["starting", "wantedWhenStarted", "gate"] {
                assert!(!now.extra.contains_key(mark), "{end}: {now:?}");
            }
        }
    }

    /// Somebody set the clock while a start was not confirmed. On Linux the start time of every
    /// process moves with it. The program is still known, and it is not started a second time.
    #[cfg(target_os = "linux")]
    async fn test_gate_start_before_a_clock_change_is_confirmed() {
        let url = "https://example.invalid/earner";
        let body = script("while :; do sleep 1; done");
        for way in ["take over", "start"] {
            let dir = tempfile::tempdir().unwrap();
            let p = make_provider(dir.path(), &[(url, body.clone())]);
            let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
            let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
            let pid: i32 = info.unwrap().container_id.parse().unwrap();
            update_entry(&held, |e| {
                let e = e.as_mut().unwrap();
                e.create_time -= 60_000;
                e.desired = "stopped".into();
                for mark in ["starting", "wantedWhenStarted"] {
                    e.extra.insert(mark.into(), true.into());
                }
            })
            .unwrap();
            p.detach_all().await;
            let next = make_provider(dir.path(), &[]);
            let done = match way {
                "start" => {
                    let done = next.start(&held, "demo").await;
                    drop(held);
                    done.map(|()| true)
                }
                _ => {
                    drop(held);
                    next.take_over_slug("demo").await
                }
            };
            let entry = next.read_registry().unwrap().entries["demo"].clone();
            let held = next.lock_for_change("demo", "Demo", 0).await.unwrap();
            let stopped = next.stop(&held, "demo", 0).await;
            assert_eq!(done, Ok(true), "{way}");
            assert_eq!((entry.pid, entry.desired.as_str()), (pid, "running"));
            stopped.unwrap();
            assert!(!entry.extra.contains_key("starting"), "{way}: {entry:?}");
        }
    }

    /// The entry of the program that runs is in the list, and only then the disk fails, for good.
    /// The start is a good one: the program goes on, and it is the one that the list names.
    async fn test_gate_start_that_is_in_the_list_is_a_good_one() {
        let url = "https://example.invalid/earner";
        let body = script("while :; do sleep 1; done");
        let dir = tempfile::tempdir().unwrap();
        // Long enough for a second try, also when the first one takes a while.
        let p = make_provider_with(dir.path(), &[(url, body.clone())], |p| {
            p.list_wait = Duration::from_secs(2);
        });
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let (mut renamed, mut refused) = (0, false);
        let was_refused = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&was_refused);
        set_hook(Some(Box::new(move |point| {
            renamed += usize::from(point == "renamed state.json");
            refused |= renamed == 2;
            if !refused || !point.ends_with(" state.json") {
                return Ok(());
            }
            seen.store(point == "write state.json", Ordering::SeqCst);
            Err(io::Error::other("the disk"))
        })));
        let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
        set_hook(None);
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        let lives = entry.pid > 0 && is_pid_alive(entry.pid);
        p.stop(&held, "demo", 0).await.unwrap();
        assert!(was_refused.load(Ordering::SeqCst), "no later write failed");
        assert_eq!(info.unwrap().container_id, entry.pid.to_string());
        assert!(lives, "it was ended");
        assert_eq!(entry.desired, "running");
        assert!(!entry.extra.contains_key("starting"), "{entry:?}");
    }

    /// The app ended after the program ran and before it noted that. The start was a good one, so
    /// the next app keeps the program, and it is wanted. When somebody stopped it meanwhile, it is
    /// not, also when nobody could tell whether it ended.
    async fn test_gate_start_that_nobody_noted_is_a_good_one() {
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        for stopped in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let p = make_provider(dir.path(), &[(url, body.clone())]);
            let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
            let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
            let pid: i32 = info.unwrap().container_id.parse().unwrap();
            update_entry(&held, |e| {
                let e = e.as_mut().unwrap();
                e.desired = "stopped".into();
                for mark in ["starting", "wantedWhenStarted"] {
                    e.extra.insert(mark.into(), true.into());
                }
            })
            .unwrap();
            p.detach_all().await;
            if stopped {
                let blind = make_provider_with(dir.path(), &[], |p| {
                    p.set_probe_fn(|_| ProcessProbe::Unreadable {
                        create_time_ms: None,
                        reason: "no answer".into(),
                    });
                });
                blind.stop(&held, "demo", 0).await.unwrap_err();
            }
            drop(held);

            let next = make_provider(dir.path(), &[]);
            let known = next.take_over().await;
            let entry = next.read_registry().unwrap().entries["demo"].clone();
            let lived = is_pid_alive(pid);
            let _ = signal_pid(pid as u32, true);
            let held = next.lock_for_change("demo", "Demo", 0).await.unwrap();
            next.stop(&held, "demo", 0).await.unwrap();
            assert!(lived, "stopped: {stopped}");
            let (wish, slugs) = match stopped {
                true => ("stopped", vec![]),
                false => ("running", vec!["demo".to_owned()]),
            };
            assert_eq!((entry.pid, entry.desired.as_str()), (pid, wish));
            assert_eq!(known, Ok(slugs));
            assert!(!entry.extra.contains_key("starting"), "{entry:?}");
            assert!(!entry.extra.contains_key("wantedWhenStarted"), "{entry:?}");
        }
    }

    /// The new version cannot start. The version of before is back, with its files, and it runs
    /// again when it ran.
    async fn test_gate_redeploy_that_does_not_start_keeps_the_old_version() {
        let old = script("while :; do sleep 1; done");
        let new = b"#!/nonexistent/interpreter\n".to_vec();
        let (one, two) = ("https://example.invalid/1", "https://example.invalid/2");
        for ran in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let p = make_provider(dir.path(), &[(one, old.clone()), (two, new.clone())]);
            let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
            p.deploy(&held, &make_spec("demo", one, &old), None)
                .await
                .unwrap();
            if !ran {
                p.stop(&held, "demo", 0).await.unwrap();
            }
            let before = p.read_registry().unwrap().entries["demo"].clone();
            let failed = p.deploy(&held, &make_spec("demo", two, &new), None).await;
            let failed = failed.map(|_| ());
            let now = p.read_registry().unwrap().entries["demo"].clone();
            let files = fs::read(dir.path().join("native/demo/earner")).unwrap();
            let runs = now.pid > 0 && is_pid_alive(now.pid);
            let again = p.restart(&held, "demo", 0).await;
            p.stop(&held, "demo", 0).await.unwrap();
            failed.unwrap_err();
            assert!(files == old, "ran: {ran}: the new files stay");
            assert_eq!(now.sha256, before.sha256);
            assert_eq!(now.desired, before.desired);
            assert_eq!(runs, ran);
            again.unwrap();
        }
    }

    /// The new version does not start, and its mark cannot go. Then nothing else is taken back: the
    /// files stay those of the mark, and the ones of before stay beside them. The next deploy
    /// installs everything again, whichever version it is.
    async fn test_gate_roll_back_stops_when_the_mark_stays() {
        let old = script("while :; do sleep 1; done");
        let new = b"#!/nonexistent/interpreter\n".to_vec();
        let (one, two) = ("https://example.invalid/1", "https://example.invalid/2");
        let dir = tempfile::tempdir().unwrap();
        let demo = dir.path().join("native/demo");
        let p = make_provider(dir.path(), &[(one, old.clone()), (two, new.clone())]);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let (first, second) = (make_spec("demo", one, &old), make_spec("demo", two, &new));
        p.deploy(&held, &first, None).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();
        set_hook(Some(Box::new(|point| match point.starts_with("unmark ") {
            true => Err(io::Error::other("the disk")),
            false => Ok(()),
        })));
        let failed = p.deploy(&held, &second, None).await.map(|_| ());
        set_hook(None);
        failed.unwrap_err();
        let mark = fs::read_to_string(demo.join(".verified-sha256")).unwrap();
        assert_eq!(mark, second.service.binaries[0].sha256);
        assert!(fs::read(demo.join("earner")).unwrap() == new);
        let kept = demo.join(".cashpilot-staging/old/0");
        assert_eq!(fs::read_dir(&kept).unwrap().count(), 2);

        let offline = make_provider(dir.path(), &[]);
        let why = offline.deploy(&held, &second, None).await.map(|_| ());
        let why = why.unwrap_err().to_string();
        assert!(
            why.contains("404"),
            "it took the files that are there: {why}"
        );
        assert_eq!(fs::read_dir(&kept).unwrap().count(), 2);
        p.deploy(&held, &first, None).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();
        assert!(fs::read(demo.join("earner")).unwrap() == old);
        assert!(!demo.join(".cashpilot-staging").exists());
    }

    /// A Mysterium node with its identity in `home`. Each start adds its number to `home/starts`.
    fn node_spec(home: &Path, extra: &str) -> (NativeDeploySpec, Vec<u8>) {
        let body = script(&format!(
            "echo $$ >> \"$HOME/starts\"\n{extra}\nwhile :; do sleep 0.1; done"
        ));
        let mut spec = make_spec("mysterium", NODE_URL, &body);
        spec.service.binaries[0].bin = "myst".into();
        spec.env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
        (spec, body)
    }

    const NODE_URL: &str = "https://example.invalid/myst";

    fn starts_in(home: &Path) -> Vec<i32> {
        let text = fs::read_to_string(home.join("starts")).unwrap_or_default();
        text.lines().filter_map(|pid| pid.parse().ok()).collect()
    }

    /// Only the app is killed, after its gate has all orders and before it is the node. Another app
    /// with another data folder then wants the same identity. Only one node ever runs.
    async fn test_gate_that_is_alone_with_its_orders_keeps_the_identity() {
        let home = tempfile::tempdir().unwrap();
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut first = Command::new(std::env::current_exe().unwrap())
            .env(KILL9_HELPER_ENV, "node")
            .env("CASHPILOT_GATE_APP_DIR", a.path())
            .env(NODE_HOME_ENV, home.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let waits = a.path().join("has-its-orders");
        let there = wait_until(Duration::from_secs(30), || waits.exists()).await;
        let _ = signal_pid(first.id(), true);
        let _ = first.wait();
        assert!(there, "the gate never had its orders");
        assert!(starts_in(home.path()).is_empty());

        let (spec, body) = node_spec(home.path(), "");
        let second = make_provider(b.path(), &[(NODE_URL, body)]);
        let held = second.lock_for_change("mysterium", "", 0).await.unwrap();
        let early = second.deploy(&held, &spec, None).await.map(|_| ());
        fs::write(a.path().join("go"), "").unwrap();
        let first_runs = || !starts_in(home.path()).is_empty();
        let ran = wait_until(Duration::from_secs(10), first_runs).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let late = second.deploy(&held, &spec, None).await.map(|_| ());
        let started = starts_in(home.path());
        for pid in &started {
            let _ = signal_pid(*pid as u32, true);
        }
        wait_until(Duration::from_secs(5), || {
            started.iter().all(|pid| !is_pid_alive(*pid))
        })
        .await;
        let after = second.deploy(&held, &spec, None).await.map(|_| ());
        // It has its number written before it is stopped.
        let two = || starts_in(home.path()).len() > started.len();
        wait_until(Duration::from_secs(10), two).await;
        let _ = second.stop(&held, "mysterium", 0).await;
        assert!(ran, "the gate did not become the node");
        assert_eq!(started.len(), 1, "two nodes with one identity");
        for refused in [early, late] {
            let why = refused.unwrap_err().to_string();
            let identity = home.path().join(".mysterium").display().to_string();
            assert!(why.contains(&identity), "{why}");
        }
        after.unwrap();
        assert_eq!(starts_in(home.path()).len(), 2);
    }

    /// The settings of the node can change between the lock and its start. So each start names the
    /// locked folder to the node, and the list, which an earlier version reads too, does not.
    async fn test_gate_node_is_told_the_folder_that_is_locked() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let folder = home.path().join("a node");
        fs::create_dir(home.path().join(".mysterium")).unwrap();
        let settings = home.path().join(".mysterium/config-mainnet.toml");
        fs::write(settings, format!("data-dir = '{}'\n", folder.display())).unwrap();
        let (mut spec, body) = node_spec(home.path(), "printf '%s\\n' \"$@\" >> \"$HOME/told\"");
        spec.service.binaries[0].args = "--first".into();
        spec.service.command = "service --second".into();
        let p = make_provider(dir.path(), &[(NODE_URL, body)]);
        let held = p.lock_for_change("mysterium", "", 0).await.unwrap();
        let told = |times: usize| {
            let text = fs::read_to_string(home.path().join("told")).unwrap_or_default();
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            (lines.len() >= times * 4).then_some(lines)
        };
        let limit = Duration::from_secs(10);
        let deployed = p.deploy(&held, &spec, None).await.map(|_| ());
        let first = wait_until(limit, || told(1).is_some()).await;
        let again = p.restart(&held, "mysterium", 0).await;
        let second = wait_until(limit, || told(2).is_some()).await;
        let saved = p.read_registry().unwrap().entries["mysterium"].args.clone();
        let _ = p.stop(&held, "mysterium", 0).await;
        deployed.unwrap();
        again.unwrap();
        assert!(first && second);
        let real = fs::canonicalize(&folder).unwrap();
        let named = format!("--data-dir={}", real.display());
        let wanted = [named.as_str(), "--first", "service", "--second"];
        assert_eq!(told(2).unwrap(), wanted.repeat(2));
        assert_eq!(saved, &wanted[1..]);
        assert!(real.join(".cashpilot.lock").exists());
    }

    /// The node has the lock of its identity itself, and a restart by its own app is no second
    /// node. After a stop the identity is free at once, also when a program that the node started
    /// does not listen to the first signal.
    async fn test_gate_identity_is_taken_while_the_node_lives() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (spec, body) = node_spec(home.path(), CHILD_IN_ITS_GROUP);
        let p = make_provider(dir.path(), &[(NODE_URL, body)]);
        let held = p.lock_for_change("mysterium", "", 0).await.unwrap();
        let lock = home.path().join(".mysterium/.cashpilot.lock");
        let is_free = || fs::File::open(&lock).unwrap().try_lock().is_ok();
        let mut taken = Vec::new();
        let mut done = Vec::new();
        for step in ["deploy", "restart", "deploy", "stop", "start", "stop"] {
            match step {
                "deploy" => done.push(p.deploy(&held, &spec, None).await.map(|_| ())),
                "restart" => done.push(p.restart(&held, "mysterium", 0).await),
                "start" => done.push(p.start(&held, "mysterium").await),
                _ => done.push(p.stop(&held, "mysterium", 0).await),
            };
            taken.push(!is_free());
            if step != "stop" {
                child_of_the_node(home.path()).await;
            }
        }
        for result in done {
            result.unwrap();
        }
        assert_eq!(taken, [true, true, true, false, true, false]);
    }

    /// The app that started the node is gone, and then the node ends too, but not a program that it
    /// started. That one has the lock as well. It gets no signal, because nobody can say for sure
    /// whose it is. A stop and a removal end all the same and say what still runs. The start does
    /// not wait for it either: it names it, and works again once that program has ended.
    async fn test_gate_what_a_node_left_behind() {
        for (extra, group) in [(CHILD_IN_ITS_GROUP, true), (CHILD_ON_ITS_OWN, false)] {
            for first in ["stop", "start", "remove"] {
                let case = format!("{first}, in the group: {group}");
                let home = tempfile::tempdir().unwrap();
                let dir = tempfile::tempdir().unwrap();
                let (spec, body) = node_spec(home.path(), extra);
                let p = make_provider(dir.path(), &[(NODE_URL, body.clone())]);
                let held = p.lock_for_change("mysterium", "", 0).await.unwrap();
                p.deploy(&held, &spec, None).await.unwrap();
                let child = child_of_the_node(home.path()).await;
                let node = Program::of(p.read_registry().unwrap().entries["mysterium"].pid);
                p.detach_all().await;
                node.end().await;
                let there = child.runs();

                let next = make_provider(dir.path(), &[(NODE_URL, body)]);
                let said = Arc::new(std::sync::Mutex::new(Vec::new()));
                let events = Arc::clone(&said);
                next.set_event_recorder(move |_, event, detail| {
                    let said = (event.to_owned(), detail.to_owned());
                    events.lock().unwrap().push(said);
                });
                let began = Instant::now();
                let one = match first {
                    "stop" => next.stop(&held, "mysterium", 0).await,
                    "remove" => next.remove(&held, "mysterium", 0).await,
                    _ => Ok(()),
                };
                let entry = next.read_registry().unwrap().entries.remove("mysterium");
                let start = match first {
                    "remove" => next.deploy(&held, &spec, None).await.map(|_| ()),
                    _ => next.start(&held, "mysterium").await,
                };
                let took = began.elapsed();
                let lives_on = child.runs();
                child.end().await;
                let again = match first {
                    "remove" => next.deploy(&held, &spec, None).await.map(|_| ()),
                    _ => next.start(&held, "mysterium").await,
                };
                if again.is_ok() {
                    let last = child_of_the_node(home.path()).await;
                    next.stop(&held, "mysterium", 0).await.unwrap();
                    last.end().await;
                }

                assert!(there, "{case}: the case needs a program that stays");
                one.unwrap();
                let name = format!("sleep ({})", child.pid);
                let said = said.lock().unwrap();
                let tells = |(event, detail): &(String, String)| {
                    event == "left_running" && detail.contains(&name)
                };
                match first {
                    "stop" => assert_eq!((entry.unwrap().pid, said.iter().any(tells)), (0, true)),
                    "remove" => assert_eq!((entry, said.iter().any(tells)), (None, true)),
                    _ => {}
                }
                assert!(lives_on, "{case}: it got a signal");
                let why = start.unwrap_err().to_string();
                assert!(why.contains(&name), "{case}: {why}");
                assert!(took < Duration::from_secs(20), "{case}: {took:?}");
                again.unwrap();
            }
        }
    }

    /// A program as it was when the test found it. Its number can be somebody else's later.
    struct Program {
        pid: i32,
        id: (String, i64),
    }

    impl Program {
        fn of(pid: i32) -> Self {
            let id = os_identity(pid).expect("the program does not run");
            Self { pid, id }
        }

        fn runs(&self) -> bool {
            os_identity(self.pid).as_ref() == Some(&self.id)
        }

        /// Ends it if it still runs, and waits for its end.
        async fn end(&self) {
            if self.runs() {
                let _ = signal_pid(self.pid as u32, true);
            }
            let ended = wait_until(Duration::from_secs(5), || !self.runs()).await;
            assert!(ended, "process {} does not end", self.pid);
        }
    }

    /// Both do not listen to the first signal.
    const CHILD_IN_ITS_GROUP: &str = "(trap '' TERM; exec sleep 60) &\necho $! > \"$HOME/child\"";
    const CHILD_ON_ITS_OWN: &str = "if command -v setsid > /dev/null\nthen setsid sleep 60 &\n\
        else set -m; sleep 60 &\nfi\necho $! > \"$HOME/child\"\nset +m";

    /// The program that the node started, once. The next node writes it again.
    async fn child_of_the_node(home: &Path) -> Program {
        let file = home.join("child");
        let number = || fs::read_to_string(&file).ok()?.trim().parse().ok();
        wait_until(Duration::from_secs(10), || {
            number().is_some_and(|n: i32| n > 0)
        })
        .await;
        let child = number().expect("the node never started its program");
        // It has its own name by now, and does not listen to the first signal.
        tokio::time::sleep(Duration::from_millis(200)).await;
        fs::remove_file(&file).unwrap();
        Program::of(child)
    }

    fn write_program(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("gate");
        fs::write(&path, script(body)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The app that started such a program stops it. Then nothing is starting any more, so the
    /// service can be removed.
    async fn test_gate_program_that_cannot_be_read_is_stopped_by_its_app() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        let p = make_provider_with(dir.path(), &[(url, body.clone())], |p| {
            let gate_was_read = AtomicBool::new(false);
            p.set_identity_fn(move |pid| {
                let own = pid == std::process::id() as i32;
                let first = own || !gate_was_read.swap(true, Ordering::SeqCst);
                first.then(|| os_identity(pid)).flatten()
            });
        });
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p.deploy(&held, &make_spec("demo", url, &body), None).await;
        let noted = p.read_registry().unwrap().entries["demo"].clone();
        p.stop(&held, "demo", 0).await.unwrap();
        let now = p.read_registry().unwrap().entries["demo"].clone();
        let pid: i32 = info.unwrap().container_id.parse().unwrap();
        assert!(noted.extra.contains_key("starting"), "{noted:?}");
        assert!(!is_pid_alive(pid));
        assert_eq!((now.pid, now.desired.as_str()), (0, "stopped"));
        assert!(!now.extra.contains_key("starting"), "{now:?}");
    }

    /// The program runs, and nobody can read which one it is. The list never calls the program of
    /// the app the one of the service: the entry stays one that is starting, so that the next app
    /// finds the process by its number and its start time, and stops it.
    async fn test_gate_program_that_cannot_be_read_stays_recoverable() {
        let dir = tempfile::tempdir().unwrap();
        let body = script("while :; do sleep 1; done");
        let url = "https://example.invalid/earner";
        let p1 = make_provider_with(dir.path(), &[(url, body.clone())], |p| {
            let gate_was_read = AtomicBool::new(false);
            p.set_identity_fn(move |pid| {
                let own = pid == std::process::id() as i32;
                let first = own || !gate_was_read.swap(true, Ordering::SeqCst);
                first.then(|| os_identity(pid)).flatten()
            });
        });
        let spec = make_spec("demo", url, &body);
        let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p1.deploy(&held, &spec, None).await.unwrap();
        drop(held);
        p1.detach_all().await;
        let pid: i32 = info.container_id.parse().unwrap();
        let noted = p1.read_registry().unwrap().entries["demo"].clone();

        let p2 = make_provider(dir.path(), &[]);
        let known = p2.take_over_slug("demo").await;
        let now = p2.read_registry().unwrap().entries["demo"].clone();
        let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
        let stopped = p2.stop(&held, "demo", 0).await;
        let lives = !has_ended(pid).await;
        if lives {
            let _ = signal_pid(pid as u32, true);
        }
        assert_eq!(noted.pid, pid);
        assert!(noted.extra.contains_key("starting"), "{noted:?}");
        assert_eq!(known, Ok(true));
        assert!(!now.extra.contains_key("starting"), "{now:?}");
        assert_ne!(now.exe_path, noted.exe_path);
        stopped.unwrap();
        assert!(!lives, "it runs on");
    }

    /// Whoever looks after the node, in whatever data folder: one identity has one node.
    async fn test_gate_one_identity_has_one_node() {
        let home = tempfile::tempdir().unwrap();
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let body = fs::read(std::env::current_exe().unwrap()).unwrap();
        let url = "https://example.invalid/myst";
        let of = |home: &Path| {
            let mut spec = make_spec("mysterium", url, &body);
            spec.service.binaries[0].bin = "myst".into();
            spec.service.binaries[0].args = "--test-node-ticker".into();
            spec.env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
            spec
        };
        let spec = of(home.path());
        let said = Arc::new(std::sync::Mutex::new(Vec::new()));
        let first = make_provider(a.path(), &[(url, body.clone())]);
        let events = Arc::clone(&said);
        first.set_event_recorder(move |_, event, detail| {
            events
                .lock()
                .unwrap()
                .push((event.to_owned(), detail.to_owned()));
        });
        let second = make_provider(b.path(), &[(url, body.clone())]);
        let held = first.lock_for_change("mysterium", "", 0).await.unwrap();
        let info = first.deploy(&held, &spec, None).await.unwrap();
        let node: i32 = info.container_id.parse().unwrap();
        drop(held);

        // The other app, while the first one is there and after it has gone.
        let held_b = second.lock_for_change("mysterium", "", 0).await.unwrap();
        let beside = second.deploy(&held_b, &spec, None).await;
        first.detach_all().await;
        let after = second.deploy(&held_b, &spec, None).await;
        // Another identity is no reason to refuse, nor is a node with a folder of its own.
        let elsewhere = tempfile::tempdir().unwrap();
        let allowed = second.deploy(&held_b, &of(elsewhere.path()), None).await;
        let stopped = second.stop(&held_b, "mysterium", 0).await;

        // The supervisor asks too. Here a node of somebody else has taken the identity.
        assert!(first.take_over_slug("mysterium").await.unwrap());
        let foreign = a.path().join("myst");
        fs::copy(a.path().join("native/mysterium/myst"), &foreign).unwrap();
        let start = |folder: Option<&Path>| {
            let mut node = Command::new(&foreign);
            node.arg("--test-node-ticker").env("HOME", home.path());
            if let Some(folder) = folder {
                node.arg("--data-dir").arg(folder);
            }
            node.stdout(Stdio::null()).spawn().unwrap()
        };
        let mut other = start(None);
        let _ = signal_pid(node as u32, true);
        let refused = wait_until(Duration::from_secs(60), || {
            let said = said.lock().unwrap();
            said.iter()
                .any(|(e, why)| e == "restart_error" && why.contains("same identity"))
        })
        .await;
        let _ = other.kill();
        let _ = other.wait();
        // It names another folder, so the first one starts beside it.
        let mut other = start(Some(elsewhere.path()));
        let held = first.lock_for_change("mysterium", "", 0).await.unwrap();
        let again = first.start(&held, "mysterium").await;
        let running = first.list().unwrap()[0].status.clone();
        let ended = first.stop(&held, "mysterium", 0).await;
        let _ = other.kill();
        let _ = other.wait();

        for (when, result) in [("beside", beside), ("after", after)] {
            let why = result.expect_err(when).to_string();
            assert!(why.contains(&format!("({node})")), "{when}: {why}");
        }
        allowed.unwrap();
        stopped.unwrap();
        assert!(refused, "{:?}", said.lock().unwrap());
        again.unwrap();
        assert_eq!(running, "running");
        ended.unwrap();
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
        assert_eq!(reg.entries.get("demo"), None, "nothing was there before");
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

    /// A real `kill -9` of the app while it writes the entry of Step 3: the gate ends by itself, and
    /// the program never runs.
    async fn test_gate_kill9_at_step3_never_runs_binary() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(KILL9_HELPER_ENV, "step3")
            .env("CASHPILOT_GATE_APP_DIR", dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let gate = lines.map_while(Result::ok).find_map(|line| {
            let gate = line.trim().strip_prefix("@@AT_STEP3=")?;
            gate.parse::<i32>().ok()
        });
        let there = gate.is_some_and(|gate| gate > 0 && is_pid_alive(gate));
        let _ = child.kill();
        let _ = child.wait();
        assert!(there, "it did not come to the write with a gate: {gate:?}");
        let gone = || !is_pid_alive(gate.unwrap());
        assert!(wait_until(Duration::from_secs(5), gone).await, "{gate:?}");
        assert!(!dir.path().join("ran.marker").exists(), "it ran");
        assert!(!dir.path().join("native/state.json").exists());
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

        // 8. A program without a checksum refused: nobody can say whether it is the right one.
        let program = dir.path().join("native/demo/earner");
        let ran = dir.path().join("ran");
        fs::write(&program, script(&format!("touch '{}'", ran.display()))).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        fs::set_permissions(&program, mode).unwrap();
        let checksum = "0".repeat(64);
        fs::write(dir.path().join("native/demo/.verified-sha256"), &checksum).unwrap();
        for (sha256, runs) in [("", false), (checksum.as_str(), true)] {
            let payload = serde_json::json!({
                "version": 1,
                "app_dir": dir.path().to_string_lossy(),
                "slug": "demo",
                "bin_path": program.to_string_lossy(),
                "args": [],
                "env": [],
                "expected_sha256": sha256
            });
            let mut child = Command::new(&exe)
                .arg(NATIVE_GATE_FLAG)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(payload.to_string().as_bytes()).unwrap();
            drop(stdin);
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.success(), runs, "{sha256:?}: {out:?}");
            assert_eq!(ran.exists(), runs, "{sha256:?}");
        }
    }
}

#[cfg(windows)]
mod windows_gate_tests {
    use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{
        Downloader, Gate, NATIVE_GATE_FLAG, NativeBinary, NativeDeploySpec, NativeProvider,
        NativeService, go_os_arch, os_identity,
    };
    use cashpilot_desktop_runtime::process_probe::{
        is_pid_alive, look_at_pid, signal_pid, signal_verified_pid,
    };
    use cashpilot_desktop_runtime::uninstall::ProcessProbe;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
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
        p.set_gate(Gate::Through(gate_exe));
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
        cases!(
            test_windows_gate_exits_unlocks_exe_and_node_survives_hard_kill,
            test_windows_node_never_runs_without_a_yes,
            test_windows_start_that_nobody_can_confirm_is_looked_at_again,
            test_windows_starting_entry_takes_over_nothing_by_its_path,
            test_windows_unwritten_entry_never_lets_the_node_run,
            test_windows_unwritable_registry_never_starts_node,
        );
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

    /// The gate has made the node, and the node has not run: its log stays empty.
    struct Made {
        gate: std::process::Child,
        yes: Option<std::process::ChildStdin>,
        node: i32,
    }

    /// What the app says to a gate, up to its yes.
    fn made_by_a_gate(dir: &Path, sha256: &str) -> Made {
        let folder = dir.join("native/demo");
        let message = serde_json::json!({
            "version": 1,
            "app_dir": dir.to_string_lossy(),
            "slug": "demo",
            "bin_path": folder.join("earner.exe").to_string_lossy(),
            "args": ["--test-node-ticker"],
            "env": [],
            "expected_sha256": sha256,
        });
        let mut gate = Command::new(std::env::current_exe().unwrap())
            .arg(NATIVE_GATE_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut yes = gate.stdin.take().unwrap();
        writeln!(yes, "{message}").unwrap();
        let mut line = String::new();
        let mut said = BufReader::new(gate.stderr.take().unwrap());
        said.read_line(&mut line).unwrap();
        let node = line.trim().strip_prefix("OK:");
        let node = node.unwrap_or_else(|| panic!("the gate said {line:?}"));
        let node: serde_json::Value = serde_json::from_str(node).unwrap();
        Made {
            gate,
            yes: Some(yes),
            node: node["pid"].as_i64().unwrap() as i32,
        }
    }

    /// The node waits for the list. When the app or the gate ends before the yes, it ends too and
    /// has never run. With the yes it runs, and the gate ends and leaves it alone.
    async fn test_windows_node_never_runs_without_a_yes() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("native/demo");
        let log = folder.join("log");
        fs::create_dir_all(&folder).unwrap();
        fs::copy(std::env::current_exe().unwrap(), folder.join("earner.exe")).unwrap();
        let sha256 = "0".repeat(64);
        fs::write(folder.join(".verified-sha256"), &sha256).unwrap();
        let lines = || fs::metadata(&log).map_or(0, |m| m.len());

        for who in ["the app", "the gate"] {
            let mut made = made_by_a_gate(dir.path(), &sha256);
            tokio::time::sleep(Duration::from_millis(700)).await;
            let waits = is_pid_alive(made.node) && lines() == 0;
            match who {
                "the app" => drop(made.yes.take()),
                _ => made.gate.kill().unwrap(),
            }
            let ended = wait_until(Duration::from_secs(5), || !is_pid_alive(made.node)).await;
            if !ended {
                let _ = signal_pid(made.node as u32, true);
            }
            assert!(!made.gate.wait().unwrap().success(), "{who}");
            assert!(waits, "{who}: it did not wait");
            assert!(ended, "{who} ended, and the node stayed");
            assert_eq!(lines(), 0, "{who}: it ran");
        }

        let mut made = made_by_a_gate(dir.path(), &sha256);
        made.yes.as_mut().unwrap().write_all(b"go\n").unwrap();
        let gate = made.gate.wait().unwrap();
        let ran = wait_until(Duration::from_secs(5), || lines() > 0).await;
        let at_first = lines();
        let runs_on = wait_until(Duration::from_secs(5), || lines() > at_first).await;
        let _ = signal_pid(made.node as u32, true);
        assert!(gate.success() && ran && runs_on, "{gate} {ran} {runs_on}");
    }

    /// The gate has said yes, and then nobody can read the program. It runs on, and the start is not
    /// confirmed. Once it can be read, the start is settled and the program is looked after.
    async fn test_windows_start_that_nobody_can_confirm_is_looked_at_again() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let mut p = make_provider(dir.path(), self_exe, &[(url, body.clone())]);
        let hidden = Arc::new(AtomicBool::new(true));
        let hides = Arc::clone(&hidden);
        Arc::get_mut(&mut p)
            .unwrap()
            .set_probe_fn(move |pid| match hides.load(Ordering::SeqCst) {
                true => ProcessProbe::Unreadable {
                    create_time_ms: None,
                    reason: "no".into(),
                },
                false => look_at_pid(pid).into(),
            });
        let entry = || p.read_registry().unwrap().entries["demo"].clone();
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let spec = make_spec("demo", url, &body);
        let info = p.deploy(&held, &spec, None).await.unwrap();
        let node: i32 = info.container_id.parse().unwrap();
        drop(held);
        let (open, supervised) = (entry(), p.is_supervised("demo"));
        let early = p.take_over_slug("demo").await;
        hidden.store(false, Ordering::SeqCst);
        let taken = p.take_over_slug("demo").await;
        let (settled, lives) = (entry(), is_pid_alive(node));
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let stopped = p.stop(&held, "demo", 0).await;
        if stopped.is_err() {
            let _ = signal_verified_pid(node as u32, &open.exe_path, open.create_time, true);
        }

        assert_eq!((open.pid, open.desired.as_str()), (node, "running"));
        for mark in ["starting", "gate"] {
            assert!(open.extra.contains_key(mark), "{open:?}");
            assert!(!settled.extra.contains_key(mark), "{settled:?}");
        }
        assert!(!supervised, "it was taken for one that runs");
        assert_eq!((early, taken), (Ok(false), Ok(true)));
        assert!(lives, "it was ended");
        assert_eq!((settled.pid, settled.desired.as_str()), (node, "running"));
        stopped.unwrap();
    }

    /// What the list calls starting has never run on Windows. A program with the same path is not
    /// taken for it, whether the noted number is free or somebody else's: it gets no signal, and
    /// no entry names it.
    async fn test_windows_starting_entry_takes_over_nothing_by_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p1 = make_provider(dir.path(), self_exe.clone(), &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p1.lock_for_change("demo", "Demo", 0).await.unwrap();
        let info = p1.deploy(&held, &spec, None).await.unwrap();
        let node: i32 = info.container_id.parse().unwrap();
        drop(held);
        p1.detach_all().await;
        let started = p1.read_registry().unwrap().entries["demo"].create_time;

        let p2 = make_provider(dir.path(), self_exe, &[]);
        let mut seen = Vec::new();
        for noted in [999_999, std::process::id() as i32] {
            let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
            cashpilot_desktop_runtime::native_registry::update_entry(&held, |e| {
                let entry = e.as_mut().unwrap();
                entry.pid = noted;
                entry.create_time = started - 1_000;
                entry.desired = "running".into();
                entry.extra.insert("starting".into(), true.into());
            })
            .unwrap();
            drop(held);
            let taken = p2.take_over_slug("demo").await;
            let held = p2.lock_for_change("demo", "Demo", 0).await.unwrap();
            let stopped = p2.stop(&held, "demo", 0).await;
            seen.push((noted, taken, stopped, is_pid_alive(node)));
        }
        let _ = signal_pid(node as u32, true);
        for (noted, taken, stopped, lives) in seen {
            assert_eq!(taken, Ok(false), "{noted}");
            stopped.unwrap();
            assert!(lives, "{noted}: it was ended by its path");
        }
    }

    /// The entry of the new node cannot be written: the node ends without having run, and the
    /// list still says what the user wanted before.
    async fn test_windows_unwritten_entry_never_lets_the_node_run() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let p = make_provider(dir.path(), self_exe, &[(url, body.clone())]);
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        p.deploy(&held, &spec, None).await.unwrap();
        p.stop(&held, "demo", 0).await.unwrap();
        let before = p.read_registry().unwrap().entries;
        let log = dir.path().join("native/demo/log");
        let lines = fs::metadata(&log).unwrap().len();

        // Everybody can read the list, and nobody can replace it.
        let mut open = fs::OpenOptions::new();
        let list = dir.path().join("native/state.json");
        let blocked = open.read(true).share_mode(FILE_SHARE_READ).open(&list);
        let started = p.start(&held, "demo").await;
        drop(blocked.unwrap());
        // Windows deletes no program that has a process.
        let program = dir.path().join("native/demo/earner.exe");
        let no_node = fs::remove_file(&program);
        if no_node.is_err() {
            let _ = p.stop(&held, "demo", 0).await;
        }
        let why = started.expect_err("nobody was told").to_string();
        assert!(!why.contains("gate"), "it did not come to the list: {why}");
        assert!(no_node.is_ok(), "the node is there: {no_node:?}");
        assert_eq!(fs::metadata(&log).unwrap().len(), lines, "it ran");
        assert_eq!(p.read_registry().unwrap().entries, before);

        fs::write(&program, &body).unwrap();
        p.start(&held, "demo").await.unwrap();
        let entry = p.read_registry().unwrap().entries["demo"].clone();
        assert!(!entry.extra.contains_key("starting"));
        assert!(entry.pid > 0 && is_pid_alive(entry.pid));
        p.stop(&held, "demo", 0).await.unwrap();
        assert!(!is_pid_alive(entry.pid));
        fs::remove_file(&program).unwrap();
    }

    /// The list can be read before the start, and something else has its place once the gate is
    /// there. The node ends without having run.
    async fn test_windows_unwritable_registry_never_starts_node() {
        let dir = tempfile::tempdir().unwrap();
        let self_exe = std::env::current_exe().unwrap();
        let body = fs::read(&self_exe).unwrap();
        let url = "https://example.invalid/earner.exe";
        let mut p = make_provider(dir.path(), self_exe, &[(url, body.clone())]);
        let list = dir.path().join("native/state.json");
        let gate_seen = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&gate_seen);
        Arc::get_mut(&mut p).unwrap().set_identity_fn(move |pid| {
            if pid != std::process::id() as i32 && !seen.swap(true, Ordering::SeqCst) {
                fs::create_dir(&list).unwrap();
            }
            os_identity(pid)
        });
        let spec = make_spec("demo", url, &body);
        let held = p.lock_for_change("demo", "Demo", 0).await.unwrap();
        let why = p.deploy(&held, &spec, None).await.map(|_| ()).unwrap_err();
        assert!(gate_seen.load(Ordering::SeqCst), "no gate was started");
        assert!(why.to_string().contains("state.json"), "{why}");
        // Windows deletes no program that has a process.
        fs::remove_file(dir.path().join("native/demo/earner.exe")).unwrap();
        let log = fs::metadata(dir.path().join("native/demo/log"));
        assert_eq!(log.map_or(0, |log| log.len()), 0, "it ran");
    }
}

fn main() {
    // A node is told its folder before its own arguments.
    if std::env::args().any(|arg| arg == "--test-node-ticker") {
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
        #[cfg(unix)]
        if let Some(dir) = std::env::var_os(unix_gate_tests::GATE_WAITS_ENV) {
            unix_gate_tests::wait_with_orders(dir.into());
        }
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
        let count = 25 + usize::from(cfg!(target_os = "linux"));
        println!("native_gate: {count} passed; 0 failed");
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
        println!("native_gate (windows): 6 passed; 0 failed");
    }
}
