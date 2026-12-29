//! Go parity tests for `cashpilot-desktop-health` (D10–D11).
//!
//! Vectors ported from Go `internal/health/{producer_test.go, windowed_test.go, copies_test.go}`,
//! `internal/runtime/native.go`, and `internal/store/store.go`.

use cashpilot_desktop_app::{
    BoxFuture, ContainerInfo, DesktopApp, Engines, FakeCatalogProvider, FakeContainerRuntime,
    FakeFirewall, FakeKeychain, FakeLanFence, FakePairingEnroller, FakeSchedulerProvider,
    FakeServiceRegistrar, FakeUpstreamProvider, RecordingEventSink, StartupOptions,
};
use cashpilot_desktop_health::{
    AppEventRecorder, CopyRestarter, CopyTarget, CopyWindowReader, DETAIL_NATIVE_RESPAWN, Deployed,
    EVENT_PROCESS_ERROR, EVENT_RESTART_ERROR, EVENT_RESTARTED, ExitOutcome, HealthSignal, Input,
    LogReader, NATIVE_RUNTIME, NativeEventEmitter, ProxiedCopyStatus, RESTART_EVERY, RestartError,
    Restarted, Restarter, RunLogReader, RuntimeLogAdapter, SIGNAL_ACCOUNT_DISABLED, ServiceLookup,
    State, WINDOW_EVERY, WindowCache, WindowReader, assess, check_copies, collect, exit_detail,
    exit_detail_outcome, fill_vars_with, health_scores, list_runtime_events, match_refusal,
    match_signals, other_copies, remote_docker, tunnel_name, windowed_hit,
};
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const FAILED_DIRECT: &str =
    "2026-10-29T10:00:00Z DBG event={Identity:0xabc Method:manual Success:false}";
const PUNCHED: &str =
    "2026-10-29T10:00:01Z DBG event={Identity:0xabc Method:holepunching Success:true}";
const DIRECT: &str = "2026-10-29T12:00:00Z DBG event={Identity:0xabc Method:manual Success:true}";

fn mysterium_signals() -> Vec<HealthSignal> {
    vec![HealthSignal {
        pattern: r"Method:manual\s+Success:false".to_owned(),
        means: "forward the UDP port range ${UDP_PORTS} to ${HOST_ADDRESS}".to_owned(),
        state: "failing".to_owned(),
        window_hours: 6.0,
        min_matches: 5,
        unless: r"Method:manual\s+Success:true".to_owned(),
        restart: false,
    }]
}

fn proxybase_signals() -> Vec<HealthSignal> {
    vec![HealthSignal {
        pattern: r"relay disconnected".to_owned(),
        means: "ProxyBase has not reached its relay".to_owned(),
        state: "failing".to_owned(),
        window_hours: 6.0,
        min_matches: 3,
        unless: r"Balance:\s*\$[0-9]".to_owned(),
        restart: true,
    }]
}

struct FakeLookup(HashMap<String, Vec<HealthSignal>>);

impl ServiceLookup for FakeLookup {
    fn signals(&self, slug: &str) -> Option<Vec<HealthSignal>> {
        self.0.get(slug).cloned()
    }
}

struct FakeWindow {
    window: Mutex<String>,
    fail: Mutex<bool>,
    since: Mutex<Option<Duration>>,
    vars: BTreeMap<String, String>,
    restarts: Mutex<Vec<String>>,
    copy_windows: Mutex<HashMap<String, String>>,
    copy_reads: Mutex<Vec<String>>,
    copy_restarts: Mutex<Vec<String>>,
}

impl FakeWindow {
    fn new(vars: BTreeMap<String, String>) -> Self {
        Self {
            window: Mutex::new(String::new()),
            fail: Mutex::new(false),
            since: Mutex::new(None),
            vars,
            restarts: Mutex::new(Vec::new()),
            copy_windows: Mutex::new(HashMap::new()),
            copy_reads: Mutex::new(Vec::new()),
            copy_restarts: Mutex::new(Vec::new()),
        }
    }

    fn set(&self, window: &str, fail: bool) {
        *self.window.lock().unwrap() = window.to_owned();
        *self.fail.lock().unwrap() = fail;
    }

    fn set_copy(&self, c: &CopyTarget, logs: &str) {
        self.copy_windows
            .lock()
            .unwrap()
            .insert(c.label(), logs.to_owned());
    }
}

impl LogReader for FakeWindow {
    fn logs<'a>(
        &'a self,
        _slug: &'a str,
        _lines: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async { Ok(String::new()) })
    }
}

impl WindowReader for FakeWindow {
    fn logs_matching<'a>(
        &'a self,
        _slug: &'a str,
        since: Duration,
        filter: &'a Regex,
        _lines: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            *self.since.lock().unwrap() = Some(since);
            if *self.fail.lock().unwrap() {
                return Err("container runtime is not answering".to_owned());
            }
            let text = self.window.lock().unwrap().clone();
            let kept: Vec<&str> = text
                .split('\n')
                .filter(|line| filter.is_match(line))
                .collect();
            Ok(kept.join("\n"))
        })
    }

    fn signal_vars(&self, _slug: &str) -> BTreeMap<String, String> {
        self.vars.clone()
    }
}

impl Restarter for FakeWindow {
    fn restart_stuck<'a>(
        &'a self,
        slug: &'a str,
        _listed_at: SystemTime,
        reason: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(async move {
            self.restarts
                .lock()
                .unwrap()
                .push(format!("{slug}: {reason}"));
            Ok(true)
        })
    }
}

impl CopyWindowReader for FakeWindow {
    fn copy_logs_matching<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        _since: Duration,
        filter: &'a Regex,
        _lines: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let label = CopyTarget {
                slug: slug.to_owned(),
                instance,
                proxy_id,
                state: String::new(),
            }
            .label();
            self.copy_reads.lock().unwrap().push(label.clone());
            let Some(window) = self.copy_windows.lock().unwrap().get(&label).cloned() else {
                return Err("no such copy".to_owned());
            };
            let kept: Vec<&str> = window
                .split('\n')
                .filter(|line| filter.is_match(line))
                .collect();
            Ok(kept.join("\n"))
        })
    }

    fn signal_vars(&self, _slug: &str) -> BTreeMap<String, String> {
        self.vars.clone()
    }
}

impl CopyRestarter for FakeWindow {
    fn restart_stuck_copy<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        proxy_id: i64,
        _listed_at: SystemTime,
        reason: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(async move {
            let label = CopyTarget {
                slug: slug.to_owned(),
                instance,
                proxy_id,
                state: String::new(),
            }
            .label();
            self.copy_restarts
                .lock()
                .unwrap()
                .push(format!("{label}: {reason}"));
            Ok(true)
        })
    }
}

struct FakeRunLogs(String);

impl RunLogReader for FakeRunLogs {
    fn last_run_logs<'a>(
        &'a self,
        _slug: &'a str,
        _lines: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

#[test]
fn assess_precedence_tail_signals_refusal_and_json_shape() {
    let refusal_sig = HealthSignal {
        pattern: "user is disabled".to_owned(),
        means: "Provider disabled this account.".to_owned(),
        state: SIGNAL_ACCOUNT_DISABLED.to_owned(),
        ..HealthSignal::default()
    };
    assert_eq!(
        match_refusal(
            "...user is disabled",
            std::slice::from_ref(&refusal_sig),
            "en"
        ),
        "Provider disabled this account."
    );
    // Tail matcher skips refusal and windowed signals
    assert!(match_signals("user is disabled", &[refusal_sig], "en").is_empty());
    assert!(match_signals(FAILED_DIRECT, &mysterium_signals(), "en").is_empty());

    let rep = assess(
        &Input {
            slug: "pawns".to_owned(),
            container_state: "exited".to_owned(),
            refusal: "Provider disabled this account.".to_owned(),
            ..Input::default()
        },
        "en",
    );
    assert_eq!(rep.state, State::AccountDisabled);
    assert!(rep.state.not_earning());
    let json = serde_json::to_value(&rep).unwrap();
    assert_eq!(json["slug"], "pawns");
    assert_eq!(json["state"], "account_disabled");
    assert_eq!(json["reasons"][0], "Provider disabled this account.");

    // Native process is not-checked
    let native_rep = assess(
        &Input {
            slug: "mysterium".to_owned(),
            container_state: "running".to_owned(),
            native: true,
            ..Input::default()
        },
        "en",
    );
    assert_eq!(native_rep.state, State::NotChecked);
    assert!(!native_rep.state.not_earning());

    // Helper functions
    assert_eq!(
        fill_vars_with(
            "forward ${UDP_PORTS} to ${HOST_ADDRESS} (${NOPE})",
            &BTreeMap::from([("UDP_PORTS".to_owned(), "1:2".to_owned())]),
            || "192.168.1.20".to_owned()
        ),
        "forward 1:2 to 192.168.1.20 (${NOPE})"
    );
    for t in ["utun5", "tun0", "wg0", "tailscale0", "gpd0", "ppp0"] {
        assert!(tunnel_name(t));
    }
    for n in ["en0", "eth0", "wlan0", "Ethernet"] {
        assert!(!tunnel_name(n));
    }
    assert!(!remote_docker(""));
    assert!(!remote_docker("unix:///var/run/docker.sock"));
    assert!(!remote_docker("npipe:////./pipe/docker_engine"));
    assert!(remote_docker("tcp://192.168.1.50:2375"));
    assert!(remote_docker("ssh://me@nas"));
    assert!(!windowed_hit(
        "bad",
        &HealthSignal {
            pattern: "(".to_owned(),
            window_hours: 1.0,
            ..HealthSignal::default()
        }
    ));
}

#[tokio::test]
async fn windowed_checks_and_copy_restarts_match_go_vectors() {
    let clock_val = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_790_000_000)));
    let clock_for_cache = clock_val.clone();
    let cache = WindowCache::with_clock_and_lan(
        Arc::new(move || *clock_for_cache.lock().unwrap()),
        Arc::new(|_| "192.168.1.20".to_owned()),
    );

    let lookup = FakeLookup(HashMap::from([
        ("mysterium".to_owned(), mysterium_signals()),
        ("proxybase".to_owned(), proxybase_signals()),
    ]));
    let reader = Arc::new(FakeWindow::new(BTreeMap::from([(
        "UDP_PORTS".to_owned(),
        "56000:56100".to_owned(),
    )])));
    let failing = format!("{FAILED_DIRECT}\n{PUNCHED}\n").repeat(5);
    reader.set(&failing, false);

    let deployed = vec![Deployed {
        slug: "mysterium".to_owned(),
        container_state: "running".to_owned(),
        runtime: "docker".to_owned(),
        ..Deployed::default()
    }];
    let cancel = CancellationToken::new();

    // First collect schedules background refresh; second reads verdict.
    let _ = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    cache.wait_all().await;
    let got = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    let rep = &got["mysterium"];
    assert_eq!(rep.state, State::Failing);
    let text = rep.reasons.join(" ");
    assert!(text.contains("forward the UDP port range 56000:56100"));
    assert!(text.contains("to 192.168.1.20"));
    assert_eq!(
        *reader.since.lock().unwrap(),
        Some(Duration::from_secs(6 * 3600))
    );

    // Failed read retains verdict
    reader.set("", true);
    *clock_val.lock().unwrap() += WINDOW_EVERY;
    let _ = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        None,
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    cache.wait_all().await;
    let kept = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        None,
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    assert_eq!(kept["mysterium"].state, State::Failing);

    // Direct connection clears it
    reader.set(&format!("{failing}{DIRECT}"), false);
    *clock_val.lock().unwrap() += WINDOW_EVERY;
    let _ = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        None,
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    cache.wait_all().await;
    let cleared = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        None,
        Some(&lookup),
        &deployed,
        "en",
        cancel.clone(),
    )
    .await;
    assert_eq!(cleared["mysterium"].state, State::NotChecked);

    // Copy restarts & per-copy 6h cooldown & unlisted eviction
    let copy2 = CopyTarget {
        slug: "proxybase".to_owned(),
        instance: 2,
        proxy_id: 0,
        state: "running".to_owned(),
    };
    let proxied = CopyTarget {
        slug: "proxybase".to_owned(),
        instance: 0,
        proxy_id: 4,
        state: "running".to_owned(),
    };
    let dead_relay = "relay disconnected\n".repeat(4);
    reader.set_copy(&copy2, &dead_relay);
    reader.set_copy(&proxied, &dead_relay);
    check_copies(
        &cache,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &[copy2.clone(), proxied.clone()],
        "en",
    );
    cache.wait_all().await;
    assert_eq!(reader.copy_restarts.lock().unwrap().len(), 2);

    // Unlisted copies drop verdict immediately, keep restart wait until RESTART_EVERY
    check_copies(
        &cache,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &[],
        "en",
    );
    assert_eq!(cache.cached(&copy2.key()), (false, true));
    assert_eq!(cache.cached(&proxied.key()), (false, true));

    *clock_val.lock().unwrap() += RESTART_EVERY;
    check_copies(
        &cache,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &[],
        "en",
    );
    assert_eq!(cache.cached(&copy2.key()), (false, false));
    assert_eq!(cache.cached(&proxied.key()), (false, false));

    // other_copies handles tunnel down properly
    let mut copies_map = BTreeMap::new();
    copies_map.insert(
        "proxybase".to_owned(),
        vec![ContainerInfo {
            slug: "proxybase".to_owned(),
            instance: 2,
            status: "running".to_owned(),
            ..ContainerInfo::default()
        }],
    );
    let others = other_copies(
        &copies_map,
        &[ProxiedCopyStatus {
            slug: "proxybase".to_owned(),
            proxy_id: 5,
            status: "running".to_owned(),
            tunnel_status: "exited".to_owned(),
            exit_ip: String::new(),
        }],
    );
    assert_eq!(others.len(), 2);
    assert_eq!(others[1].state, "tunnel exited");
}

#[tokio::test]
async fn runtime_log_adapter_and_native_event_recorder_feed_health_scores() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Arc::new(FakeContainerRuntime::default());
    runtime.push_log("pawns", 1, "login failed: invalid token");
    let events = Arc::new(RecordingEventSink::new());
    let engines = Engines {
        runtime: runtime.clone(),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(engines, events));
    let mut opts = StartupOptions::new(dir.path());
    opts.allow_mint_master_key = true;
    app.startup(opts).unwrap();

    // RuntimeLogAdapter + RunLogReader with FakeContainerRuntime
    let adapter = Arc::new(RuntimeLogAdapter::new(runtime));
    let lookup = FakeLookup(HashMap::from([(
        "pawns".to_owned(),
        vec![
            HealthSignal {
                pattern: "login failed".to_owned(),
                means: "Bad credentials".to_owned(),
                state: "failing".to_owned(),
                ..HealthSignal::default()
            },
            HealthSignal {
                pattern: "user is disabled".to_owned(),
                means: "Account disabled".to_owned(),
                state: SIGNAL_ACCOUNT_DISABLED.to_owned(),
                ..HealthSignal::default()
            },
        ],
    )]));
    let cache = WindowCache::new();
    let rep = collect(
        &cache,
        Some(adapter),
        Some(Arc::new(FakeRunLogs(String::new()))),
        None,
        None,
        None,
        Some(&lookup),
        &[Deployed {
            slug: "pawns".to_owned(),
            container_state: "running".to_owned(),
            runtime: "docker".to_owned(),
            ..Deployed::default()
        }],
        "en",
        CancellationToken::new(),
    )
    .await;
    assert_eq!(rep["pawns"].state, State::Failing);
    assert_eq!(rep["pawns"].reasons, vec!["Bad credentials"]);

    // D11: NativeEventEmitter wired via set_event_recorder -> runtime_events -> health_scores
    let emitter = NativeEventEmitter::new();
    emitter.set_event_recorder(Arc::new(AppEventRecorder::new(app.clone())));
    assert_eq!(exit_detail(Some(0), None), "exited cleanly (status 0)");
    assert_eq!(exit_detail(Some(137), None), "exited: exit status 137");

    emitter.emit_process_crash("mysterium", Some(1), None);
    emitter.emit_respawn("mysterium");
    emitter.emit_restart_gave_up("mysterium", 5, Some("exec failed"));
    emitter.emit_health_up("mysterium");
    emitter.emit_health_up("mysterium");
    emitter.emit_health_down("mysterium");

    let rows = app
        .with_store(|store| list_runtime_events(store, "mysterium", 10))
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 6);
    let names: Vec<&str> = rows.iter().map(|r| r.event.as_str()).collect();
    assert!(names.contains(&EVENT_PROCESS_ERROR));
    assert!(names.contains(&EVENT_RESTARTED));
    assert!(names.contains(&EVENT_RESTART_ERROR));
    assert!(rows.iter().any(|r| r.detail == DETAIL_NATIVE_RESPAWN));
    assert!(
        rows.iter()
            .any(|r| r.detail == "gave up after 5 restarts: exec failed")
    );

    // HealthScores formula:
    // 2 crashes (process_error + restart_error) = -40, 1 restart = -5 -> event_score = 55
    // uptime = 2/3 * 100 = 66.666...% (rounded 66.7)
    // blended = round(0.4 * 55 + 0.6 * 66.666...) = round(22 + 40) = 62
    let scores = app
        .with_store(|store| health_scores(store, 7))
        .unwrap()
        .unwrap();
    let hs = &scores["mysterium"];
    assert_eq!(hs.crashes, 2);
    assert_eq!(hs.restarts, 1);
    assert_eq!(hs.stops, 0);
    assert_eq!(hs.samples, 3);
    assert_eq!(hs.uptime_percent, 66.7);
    assert_eq!(hs.score, 62);
    assert_eq!(NATIVE_RUNTIME, "native");

    // M2: uptimePercent rounds half away from zero like Go `store.go:1014,1047`:
    // 1 up / 15 down = 6.25 -> 6.3 (NOT 6.2 ties-to-even)
    // 5 up / 11 down = 31.25 -> 31.3 (NOT 31.2 ties-to-even)
    emitter.emit_health_up("tie1");
    for _ in 0..15 {
        emitter.emit_health_down("tie1");
    }
    for _ in 0..5 {
        emitter.emit_health_up("tie5");
    }
    for _ in 0..11 {
        emitter.emit_health_down("tie5");
    }
    let tie_scores = app
        .with_store(|store| health_scores(store, 7))
        .unwrap()
        .unwrap();
    assert_eq!(tie_scores["tie1"].uptime_percent, 6.3);
    assert_eq!(tie_scores["tie5"].uptime_percent, 31.3);

    // m9: signal death formatting matches Go `ProcessState.String()` (`native.go:212-221`)
    assert_eq!(
        exit_detail_outcome(&ExitOutcome::Signal("killed".to_owned())),
        "exited: signal: killed"
    );
    emitter.emit_process_crash_outcome("sigtest", &ExitOutcome::Signal("killed".to_owned()));
    let sig_rows = app
        .with_store(|store| list_runtime_events(store, "sigtest", 5))
        .unwrap()
        .unwrap();
    assert_eq!(sig_rows.len(), 1);
    assert_eq!(sig_rows[0].event, EVENT_PROCESS_ERROR);
    assert_eq!(sig_rows[0].detail, "exited: signal: killed");
}

#[tokio::test]
async fn m7_shared_window_timeout_and_m12_primary_copy_restart_through_collect() {
    // m12: primary-copy restart through `collect` + 6h cooldown
    let clock_val = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_790_000_000)));
    let clock_c = clock_val.clone();
    let cache = WindowCache::with_clock_and_lan(
        Arc::new(move || *clock_c.lock().unwrap()),
        Arc::new(|_| "192.168.1.20".to_owned()),
    );
    let lookup = FakeLookup(HashMap::from([(
        "proxybase".to_owned(),
        proxybase_signals(),
    )]));
    let reader = Arc::new(FakeWindow::new(BTreeMap::new()));
    let dead_relay = "relay disconnected\n".repeat(4);
    reader.set(&dead_relay, false);
    let deployed = vec![Deployed {
        slug: "proxybase".to_owned(),
        container_state: "running".to_owned(),
        runtime: "docker".to_owned(),
        ..Deployed::default()
    }];
    let _ = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &deployed,
        "en",
        CancellationToken::new(),
    )
    .await;
    cache.wait_all().await;
    assert_eq!(reader.restarts.lock().unwrap().len(), 1);
    assert!(
        reader.restarts.lock().unwrap()[0]
            .starts_with("proxybase: ProxyBase has not reached its relay")
    );

    // 30 min later: re-checks window, still inside 6h cooldown -> no second restart
    *clock_val.lock().unwrap() += WINDOW_EVERY;
    let _ = collect(
        &cache,
        Some(reader.clone()),
        None,
        None,
        Some(reader.clone()),
        Some(reader.clone()),
        Some(&lookup),
        &deployed,
        "en",
        CancellationToken::new(),
    )
    .await;
    cache.wait_all().await;
    assert_eq!(reader.restarts.lock().unwrap().len(), 1);

    // m7: one shared timeout bounds the entire multi-signal refresh (not per-read)
    struct SlowWindow;
    impl LogReader for SlowWindow {
        fn logs<'a>(
            &'a self,
            _slug: &'a str,
            _lines: usize,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }
    }
    impl WindowReader for SlowWindow {
        fn logs_matching<'a>(
            &'a self,
            _slug: &'a str,
            _since: Duration,
            _filter: &'a Regex,
            _lines: usize,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move {
                tokio::select! {
                    _ = cancel.cancelled() => Err("cancelled".to_owned()),
                    _ = tokio::time::sleep(Duration::from_millis(45)) => Ok("err\n".repeat(3)),
                }
            })
        }
        fn signal_vars(&self, _slug: &str) -> BTreeMap<String, String> {
            BTreeMap::new()
        }
    }

    let two_signals = vec![
        HealthSignal {
            pattern: "err".to_owned(),
            means: "first".to_owned(),
            state: "failing".to_owned(),
            window_hours: 1.0,
            min_matches: 1,
            ..HealthSignal::default()
        },
        HealthSignal {
            pattern: "err".to_owned(),
            means: "second".to_owned(),
            state: "failing".to_owned(),
            window_hours: 1.0,
            min_matches: 1,
            ..HealthSignal::default()
        },
    ];
    let slow_lookup = FakeLookup(HashMap::from([("slow".to_owned(), two_signals)]));
    // Each read takes 45ms (total 90ms), shared timeout is 65ms -> whole refresh times out.
    let slow_cache = WindowCache::new().with_window_timeout(Duration::from_millis(65));
    let slow_reader = Arc::new(SlowWindow);
    let slow_dep = vec![Deployed {
        slug: "slow".to_owned(),
        container_state: "running".to_owned(),
        runtime: "docker".to_owned(),
        ..Deployed::default()
    }];
    let _ = collect(
        &slow_cache,
        Some(slow_reader.clone()),
        None,
        None,
        Some(slow_reader.clone()),
        None,
        Some(&slow_lookup),
        &slow_dep,
        "en",
        CancellationToken::new(),
    )
    .await;
    slow_cache.wait_all().await;
    // The window reader is passed too, so this collect reads `slow_cache`: hits a
    // per-read timeout had committed would show as Failing here.
    let rep = collect(
        &slow_cache,
        Some(slow_reader.clone()),
        None,
        None,
        Some(slow_reader),
        None,
        Some(&slow_lookup),
        &slow_dep,
        "en",
        CancellationToken::new(),
    )
    .await;
    // Because the shared timeout expired during the 2nd read, hits were NOT committed.
    assert_eq!(rep["slow"].state, State::NotChecked);
}

/// Ends each try with the same answer: at once, or not before it is cancelled.
struct Tries {
    count: Mutex<usize>,
    ends: Restarted,
    hangs: bool,
}

impl Tries {
    async fn next(&self, cancel: CancellationToken) -> Restarted {
        *self.count.lock().unwrap() += 1;
        if self.hangs {
            cancel.cancelled().await;
        }
        self.ends.clone()
    }
}

impl Restarter for Tries {
    fn restart_stuck<'a>(
        &'a self,
        _: &'a str,
        _: SystemTime,
        _: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(self.next(cancel))
    }
}

impl CopyRestarter for Tries {
    fn restart_stuck_copy<'a>(
        &'a self,
        _: &'a str,
        _: u32,
        _: i64,
        _: SystemTime,
        _: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Restarted> {
        Box::pin(self.next(cancel))
    }
}

/// The six hours are for a Docker that got the restart, or may have got it. Without that, the
/// next look tries again. While one try runs, no other one begins.
#[tokio::test(start_paused = true)]
async fn only_a_restart_that_docker_never_got_is_tried_at_the_next_look() {
    let fails = |asked| {
        let why = "it failed".to_owned();
        Err(RestartError { why, asked })
    };
    let mut wrong = Vec::new();
    for (case, ends, hangs, again) in [
        ("refused before it was sent", fails(false), false, true),
        ("Docker cannot be read", Ok(false), false, true),
        ("sent, and it failed", fails(true), false, false),
        ("restarted", Ok(true), false, false),
        (
            "no answer in time after it was sent",
            fails(true),
            true,
            false,
        ),
        ("no time left before it was sent", fails(false), true, true),
    ] {
        for copy in [1, 2] {
            let time = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_790_000_000)));
            let clock = time.clone();
            let cache = WindowCache::with_clock_and_lan(
                Arc::new(move || *clock.lock().unwrap()),
                Arc::new(|_| String::new()),
            );
            let lookup = FakeLookup(HashMap::from([("proxybase".into(), proxybase_signals())]));
            let reader = Arc::new(FakeWindow::new(BTreeMap::new()));
            let target = CopyTarget {
                slug: "proxybase".to_owned(),
                instance: 2,
                proxy_id: 0,
                state: "running".to_owned(),
            };
            let stuck = "relay disconnected\n".repeat(4);
            reader.set(&stuck, false);
            reader.set_copy(&target, &stuck);
            let ends = ends.clone();
            let count = Mutex::new(0);
            let tries = Arc::new(Tries { count, ends, hangs });
            let look = || {
                if copy == 1 {
                    let signals = proxybase_signals();
                    let at = *time.lock().unwrap();
                    let (reader, tries) = (reader.clone(), tries.clone());
                    cache.hits(reader, Some(tries), "proxybase", signals, at, "en");
                } else {
                    let (reader, tries) = (reader.clone(), tries.clone());
                    let copies = [target.clone()];
                    check_copies(
                        &cache,
                        Some(reader),
                        Some(tries),
                        Some(&lookup),
                        &copies,
                        "en",
                    );
                }
            };
            let count = || *tries.count.lock().unwrap();
            look();
            if hangs {
                while count() == 0 {
                    tokio::task::yield_now().await;
                }
                *time.lock().unwrap() += WINDOW_EVERY;
                look();
            }
            cache.wait_all().await;
            assert_eq!(count(), 1, "{case}, copy {copy}: while it runs");
            *time.lock().unwrap() += WINDOW_EVERY;
            look();
            cache.wait_all().await;
            if count() != 1 + usize::from(again) {
                wrong.push((case, copy, count()));
            }
            let before = count();
            *time.lock().unwrap() += RESTART_EVERY;
            look();
            cache.wait_all().await;
            assert_eq!(count(), before + 1, "{case}, copy {copy}: six hours later");
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
