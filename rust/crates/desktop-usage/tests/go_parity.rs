//! Go parity tests for `cashpilot-desktop-usage` (D02–D03).
//!
//! Vectors ported directly from Go `internal/usage/usage_test.go` and `usage_sampler.go`.

use cashpilot_desktop_app::{
    BoundContainerSession, BoxFuture, CatalogEntryMeta, ContainerDetails, ContainerError,
    ContainerEvent, ContainerInfo, ContainerRuntime, ContainerStats, DeploySpec, DesktopApp,
    Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
    HeldSlug, RecordingEventSink, RemovalPlan, RemoveOptions, RuntimeStatus, StartGate,
    StartupOptions, StopNote,
};
use cashpilot_desktop_usage::{
    ExtraUnitsReader, StallHook, USAGE_RETENTION_SECS, USAGE_SAMPLE_INTERVAL, UsageBaseline,
    UsageHour, UsageSampler, build, counter_delta, fold, get_usage_at, purge_usage, record_usage,
    sample_usage_once, sample_usage_once_with_clock, usage_hours,
};
use cashpilot_store_desktop::Store;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Behaves like `DockerEngine`: `list` returns container metadata with every
/// reading unknown, and the readings come only from `stats`
/// (`docker-engine/src/api.rs`, `fetch_container_stats`).
struct StatsRuntime {
    inner: FakeContainerRuntime,
    infos: Mutex<Vec<ContainerInfo>>,
    stats_fail: AtomicBool,
}

impl StatsRuntime {
    fn new() -> Self {
        Self {
            inner: FakeContainerRuntime::default(),
            infos: Mutex::new(Vec::new()),
            stats_fail: AtomicBool::new(false),
        }
    }

    fn set_infos(&self, infos: Vec<ContainerInfo>) {
        *self.infos.lock().unwrap() = infos;
    }
}

impl ContainerRuntime for StatsRuntime {
    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
        self.inner.status(cancel)
    }
    fn list(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>> {
        let out: Vec<ContainerInfo> = self
            .infos
            .lock()
            .unwrap()
            .iter()
            .map(|i| ContainerInfo {
                cpu_percent: 0.0,
                memory_mb: 0.0,
                cpu_known: false,
                memory_known: false,
                net_rx_bytes: None,
                net_tx_bytes: None,
                ..i.clone()
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn deploy<'a>(
        &'a self,
        held: &'a HeldSlug,
        spec: &'a DeploySpec,
        gate: StartGate<'a>,
        progress: &'a (dyn Fn(&str) + Send + Sync),
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>> {
        self.inner.deploy(held, spec, gate, progress, cancel)
    }
    fn inspect<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerDetails, ContainerError>> {
        self.inner.inspect(slug, instance, cancel)
    }
    fn stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerStats>, ContainerError>> {
        if self.stats_fail.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ContainerError::Unavailable("stats unavailable".to_owned()))
            });
        }
        let out: Vec<ContainerStats> = self
            .infos
            .lock()
            .unwrap()
            .iter()
            .map(|i| ContainerStats {
                slug: i.slug.clone(),
                container_id: i.container_id.clone(),
                instance: i.instance,
                cpu_percent: i.cpu_percent,
                cpu_known: i.cpu_known,
                memory_mb: i.memory_mb,
                memory_known: i.memory_known,
                net_rx_bytes: i.net_rx_bytes,
                net_tx_bytes: i.net_tx_bytes,
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn pull<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        self.inner.pull(image, cancel)
    }
    fn local_image<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<cashpilot_desktop_app::LocalImage>, ContainerError>> {
        self.inner.local_image(image, cancel)
    }
    fn local_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        self.inner.local_digest(image, cancel)
    }
    fn remote_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        self.inner.remote_digest(image, cancel)
    }
    fn events(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerEvent>, ContainerError>> {
        self.inner.events(cancel)
    }
    fn create_network<'a>(
        &'a self,
        name: &'a str,
        labels: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner.create_network(name, labels, cancel)
    }
    fn connect_network<'a>(
        &'a self,
        network: &'a str,
        container_id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner.connect_network(network, container_id, cancel)
    }
    fn start<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner.start(held, slug, instance, gate, cancel)
    }
    fn stop<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        timeout_secs: u32,
        note: StopNote<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner
            .stop(held, slug, instance, timeout_secs, note, cancel)
    }
    fn restart<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        timeout_secs: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner
            .restart(held, slug, instance, gate, timeout_secs, cancel)
    }
    fn direct_slugs(
        &self,
        all: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<cashpilot_desktop_app::DirectServices, ContainerError>> {
        self.inner.direct_slugs(all, cancel)
    }
    fn settle_direct<'a>(
        &'a self,
        held: &'a cashpilot_desktop_app::HeldSlug,
        slug: &'a str,
        hold: cashpilot_desktop_app::DirectHold<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<cashpilot_desktop_app::DirectSettled, ContainerError>> {
        self.inner.settle_direct(held, slug, hold, cancel)
    }
    fn remove<'a>(
        &'a self,
        held: &'a HeldSlug,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        self.inner.remove(held, plan, instance, opts, cancel)
    }
    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
        self.inner.plan_removal(slug, critical, cancel)
    }
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        self.inner.logs(slug, instance, lines, cancel)
    }
    fn open_session(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn BoundContainerSession>, ContainerError>> {
        self.inner.open_session(cancel)
    }
}

const T0: i64 = 1_790_000_000 / 3600 * 3600;

fn running(name: &str, id: &str, cpu: f64, mem: f64, rx: u64, tx: u64) -> ContainerInfo {
    ContainerInfo {
        slug: "honeygain".to_owned(),
        name: name.to_owned(),
        container_id: id.to_owned(),
        status: "running".to_owned(),
        cpu_percent: cpu,
        memory_mb: mem,
        cpu_known: true,
        memory_known: true,
        net_rx_bytes: Some(rx),
        net_tx_bytes: Some(tx),
        ..ContainerInfo::default()
    }
}

fn build_app(
    runtime: Arc<StatsRuntime>,
    catalog_entries: Vec<CatalogEntryMeta>,
) -> (Arc<DesktopApp>, Arc<RecordingEventSink>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(RecordingEventSink::new());
    let catalog = Arc::new(FakeCatalogProvider::new(catalog_entries));
    let engines = Engines {
        runtime,
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog,
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(engines, events.clone()));
    let mut opts = StartupOptions::new(dir.path());
    opts.allow_mint_master_key = true;
    app.startup(opts).unwrap();
    (app, events, dir)
}

#[test]
fn counter_delta_restart_counts_new_reading() {
    assert_eq!(counter_delta(1000, 1500), 500);
    assert_eq!(counter_delta(1000, 300), 300);
}

#[test]
fn fold_first_sight_only_becomes_baseline() {
    let (rows, next) = fold(
        &[running("cashpilot-honeygain", "c1", 12.5, 80.0, 1000, 100)],
        &BTreeMap::new(),
        T0 as f64,
    );
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.rx_bytes, None);
    assert_eq!(r.tx_bytes, None);
    assert_eq!(r.net_seconds, 0.0);
    assert_eq!(r.beats, 1);
    assert_eq!(r.cpu_n, 1);
    assert_eq!(r.cpu_sum, 12.5);
    assert_eq!(r.mem_n, 1);
    assert_eq!(r.mem_sum, 80.0);
    let b = next.get("c1").unwrap();
    assert_eq!(b.rx, 1000);
    assert_eq!(b.tx, 100);
}

#[test]
fn fold_differences_recent_baseline_and_restart_and_stale() {
    let mut base = BTreeMap::new();
    base.insert(
        "c1".to_owned(),
        UsageBaseline {
            rx: 1000,
            tx: 100,
            seen_at: T0 as f64,
        },
    );

    // Recent baseline: +300s
    let (rows, _) = fold(
        &[running("cashpilot-honeygain", "c1", 1.0, 1.0, 4000, 700)],
        &base,
        (T0 + 300) as f64,
    );
    let r = &rows[0];
    assert_eq!(r.rx_bytes, Some(3000));
    assert_eq!(r.tx_bytes, Some(600));
    assert_eq!(r.net_seconds, 300.0);

    // Restart: counter went backwards
    let mut base_restart = BTreeMap::new();
    base_restart.insert(
        "c1".to_owned(),
        UsageBaseline {
            rx: 9000,
            tx: 900,
            seen_at: T0 as f64,
        },
    );
    let (rows, _) = fold(
        &[running("cashpilot-honeygain", "c1", 1.0, 1.0, 250, 40)],
        &base_restart,
        (T0 + 60) as f64,
    );
    assert_eq!(rows[0].rx_bytes, Some(250));
    assert_eq!(rows[0].tx_bytes, Some(40));

    // Stale baseline (> 1 hour): counts nothing, sets traffic_lost, replaces baseline
    let (rows, next) = fold(
        &[running(
            "cashpilot-honeygain",
            "c1",
            1.0,
            1.0,
            999_999,
            99_999,
        )],
        &base,
        (T0 + 2 * 3600) as f64,
    );
    assert_eq!(rows[0].rx_bytes, None);
    assert_eq!(rows[0].net_seconds, 0.0);
    assert_eq!(rows[0].traffic_lost, 1);
    assert_eq!(next["c1"].rx, 999_999);
}

#[test]
fn fold_host_network_and_stopped_and_unread() {
    let mut host = running("cashpilot-mysterium", "c9", 3.0, 40.0, 0, 0);
    host.net_rx_bytes = None;
    host.net_tx_bytes = None;
    let (rows, next) = fold(&[host], &BTreeMap::new(), T0 as f64);
    assert_eq!(rows[0].no_counters, 1);
    assert_eq!(rows[0].rx_bytes, None);
    assert!(next.is_empty());

    let mut stopped = running("cashpilot-stopped", "c2", 0.0, 0.0, 1, 1);
    stopped.status = "exited".to_owned();
    let mut unread = running("cashpilot-honeygain", "c1", 0.0, 0.0, 1, 1);
    unread.cpu_known = false;
    unread.memory_known = false;
    let (rows, _) = fold(&[stopped, unread], &BTreeMap::new(), T0 as f64);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].container, "cashpilot-honeygain");
    assert_eq!(rows[0].cpu_n, 0);
    assert_eq!(rows[0].mem_n, 0);
    assert_eq!(rows[0].beats, 1);
}

#[test]
fn build_gap_is_null_and_total_without_counters_and_30_days_merge() {
    let h = T0;
    let rows = vec![
        UsageHour {
            container: "a".to_owned(),
            slug: "honeygain".to_owned(),
            hour: h - 2 * 3600,
            beats: 12,
            cpu_sum: 120.0,
            cpu_n: 12,
            mem_sum: 1200.0,
            mem_n: 12,
            rx_bytes: Some(3600),
            tx_bytes: Some(360),
            net_seconds: 3600.0,
            ..UsageHour::default()
        },
        UsageHour {
            container: "a".to_owned(),
            slug: "honeygain".to_owned(),
            hour: h,
            beats: 12,
            cpu_sum: 240.0,
            cpu_n: 12,
            mem_sum: 1200.0,
            mem_n: 12,
            rx_bytes: Some(7200),
            tx_bytes: Some(720),
            net_seconds: 3600.0,
            ..UsageHour::default()
        },
    ];
    let v = build(&rows, 7, "", T0 + 1800);
    assert_eq!(v.hours.len(), 168);
    assert_eq!(v.step, 3600);
    let last = v.hours.len() - 1;
    assert_eq!(v.hours[last], h);
    assert_eq!(v.cpu_percent[last - 1], None);
    assert_eq!(v.memory_mb[last - 1], None);
    assert_eq!(v.rx_rate[last - 1], None);
    assert_eq!(v.cpu_percent[last], Some(20.0));
    assert_eq!(v.cpu_percent[last - 2], Some(10.0));
    assert_eq!(v.rx_rate[last], Some(2.0));
    assert_eq!(v.tx_rate[last], Some(0.2));
    assert!(!v.traffic_partial[last]);

    // Total without counters is a minimum
    let rows2 = vec![
        UsageHour {
            container: "a".to_owned(),
            slug: "honeygain".to_owned(),
            hour: h,
            beats: 6,
            cpu_sum: 60.0,
            cpu_n: 6,
            mem_sum: 600.0,
            mem_n: 6,
            rx_bytes: Some(600),
            tx_bytes: Some(60),
            net_seconds: 300.0,
            ..UsageHour::default()
        },
        UsageHour {
            container: "m".to_owned(),
            slug: "mysterium".to_owned(),
            hour: h,
            beats: 6,
            cpu_sum: 30.0,
            cpu_n: 6,
            mem_sum: 300.0,
            mem_n: 6,
            no_counters: 6,
            ..UsageHour::default()
        },
    ];
    let v2 = build(&rows2, 7, "", T0);
    let last2 = v2.hours.len() - 1;
    assert!(v2.traffic_partial[last2]);
    assert_eq!(v2.rx_rate[last2], Some(2.0));
    assert_eq!(v2.cpu_percent[last2], Some(15.0));
    assert_eq!(v2.memory_mb[last2], Some(150.0));
    assert!(!v2.containers[0].no_counters);
    assert!(v2.containers[1].no_counters);

    let m = build(&rows2, 7, "m", T0);
    assert_eq!(m.container, "m");
    assert_eq!(m.cpu_percent[last2], Some(5.0));
    assert_eq!(m.rx_rate[last2], None);
    assert!(m.traffic_partial[last2]);
    assert_eq!(build(&rows2, 7, "gone", T0).container, "");

    // 30 days merges 6 hours into one point
    let step6 = 6 * 3600;
    let p = T0 / step6 * step6;
    let rows3 = vec![
        UsageHour {
            container: "a".to_owned(),
            slug: "x".to_owned(),
            hour: p,
            beats: 12,
            cpu_sum: 120.0,
            cpu_n: 12,
            mem_n: 11,
            mem_sum: 110.0,
            ..UsageHour::default()
        },
        UsageHour {
            container: "a".to_owned(),
            slug: "x".to_owned(),
            hour: p + 3600,
            beats: 12,
            cpu_sum: 360.0,
            cpu_n: 12,
            mem_n: 12,
            mem_sum: 120.0,
            ..UsageHour::default()
        },
        UsageHour {
            container: "b".to_owned(),
            slug: "y".to_owned(),
            hour: p + 3600,
            beats: 4,
            cpu_sum: 240.0,
            cpu_n: 4,
            mem_n: 4,
            mem_sum: 40.0,
            ..UsageHour::default()
        },
    ];
    let v3 = build(&rows3, 30, "", p + 3600);
    assert_eq!(v3.step, step6);
    assert_eq!(v3.hours.len(), 120);
    let last3 = v3.hours.len() - 1;
    assert_eq!(v3.cpu_percent[last3], Some(30.0));
    assert!(v3.memory_partial[last3]);
    assert!(!v3.cpu_partial[last3]);
}

#[test]
fn record_usage_round_trip_and_retention_purge() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();

    let mut rec = |infos: Vec<ContainerInfo>, at: i64| {
        record_usage(&mut store, |b| fold(&infos, b, at as f64)).unwrap();
    };
    rec(
        vec![running("cashpilot-honeygain", "c1", 10.0, 100.0, 1000, 100)],
        T0,
    );
    rec(
        vec![running("cashpilot-honeygain", "c1", 20.0, 200.0, 4000, 400)],
        T0 + 300,
    );
    // Redeployed under the same name with a new id: first reading becomes baseline.
    rec(
        vec![running("cashpilot-honeygain", "c2", 30.0, 300.0, 50, 5)],
        T0 + 600,
    );
    rec(
        vec![running("cashpilot-honeygain", "c2", 30.0, 300.0, 650, 65)],
        T0 + 900,
    );

    let rows = usage_hours(&store, T0).unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.beats, 4);
    assert_eq!(r.cpu_sum, 90.0);
    assert_eq!(r.cpu_n, 4);
    assert_eq!(r.mem_sum, 900.0);
    assert_eq!(r.rx_bytes, Some(3600));
    assert_eq!(r.tx_bytes, Some(360));
    assert_eq!(r.net_seconds, 600.0);

    purge_usage(&mut store, T0 + USAGE_RETENTION_SECS + 7200).unwrap();
    assert!(usage_hours(&store, 0).unwrap().is_empty());
}

#[tokio::test]
async fn get_usage_json_shape_and_sampler_end_to_end() {
    assert_eq!(USAGE_SAMPLE_INTERVAL, Duration::from_secs(300));

    let runtime = Arc::new(StatsRuntime::new());
    runtime.set_infos(vec![running(
        "cashpilot-honeygain",
        "c1",
        15.0,
        120.5,
        1000,
        200,
    )]);
    let mut meta = CatalogEntryMeta::default();
    meta.slug = "honeygain".to_owned();
    meta.name = "Honeygain".to_owned();

    let (app, events, _dir) = build_app(runtime.clone(), vec![meta]);
    let cancel = CancellationToken::new();

    // First sample: establishes baseline
    sample_usage_once(&app, None, None, cancel.clone(), T0 as f64).await;
    // Update counters and take second sample 300s later
    runtime.set_infos(vec![running(
        "cashpilot-honeygain",
        "c1",
        25.0,
        140.5,
        4000,
        800,
    )]);
    sample_usage_once(&app, None, None, cancel.clone(), (T0 + 300) as f64).await;

    let view = get_usage_at(&app, 7, "", T0 + 300).unwrap();
    assert_eq!(view.containers.len(), 1);
    assert_eq!(view.containers[0].name, "cashpilot-honeygain");
    assert_eq!(view.containers[0].slug, "honeygain");
    assert_eq!(view.containers[0].service, "Honeygain");
    assert!(!view.containers[0].no_counters);

    // Check exact Go JSON field names
    let json_val = serde_json::to_value(&view).unwrap();
    for key in [
        "days",
        "step",
        "hours",
        "containers",
        "container",
        "cpuPercent",
        "memoryMb",
        "rxRate",
        "txRate",
        "rxBytes",
        "txBytes",
        "trafficPartial",
        "cpuPartial",
        "memoryPartial",
    ] {
        assert!(json_val.get(key).is_some(), "missing JSON key {key}");
    }
    let last = view.hours.len() - 1;
    assert_eq!(view.cpu_percent[last], Some(20.0));
    assert_eq!(view.memory_mb[last], Some(130.5));
    assert_eq!(view.rx_rate[last], Some(10.0));
    assert_eq!(view.tx_rate[last], Some(2.0));
    assert_eq!(view.rx_bytes[last], Some(3000));
    assert_eq!(view.tx_bytes[last], Some(600));
    assert!(events.events().is_empty());

    // Start & cleanly stop background sampler, verifying it actually persists readings (m12).
    let sampler_runtime = Arc::new(StatsRuntime::new());
    sampler_runtime.set_infos(vec![running("cashpilot-bg", "bg1", 5.0, 50.0, 500, 50)]);
    let (bg_app, _bg_events, _bg_dir) = build_app(sampler_runtime, vec![]);
    let bg_cancel = CancellationToken::new();
    let sampler = UsageSampler::start_with_interval(
        bg_app.clone(),
        bg_cancel,
        Duration::from_millis(25),
        None,
        None,
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    sampler.stop().await;
    let bg_rows = bg_app.with_store(|s| usage_hours(s, 0)).unwrap().unwrap();
    // The sampler reads the wall clock, so this window may cross a UTC hour boundary and
    // correctly write one row per hour (Go `usage_sampler.go:58-66`): accept one or two rows.
    assert!(
        !bg_rows.is_empty() && bg_rows.len() <= 2,
        "unexpected bg rows: {}",
        bg_rows.len()
    );
    assert!(
        bg_rows
            .iter()
            .all(|r| r.container == "cashpilot-bg" && r.beats >= 1)
    );
}

#[tokio::test]
async fn failed_proxied_reader_fails_whole_reading_and_skips_stall_hook() {
    // M3: Go `heartbeat_traffic.go:156-172` — a failed proxied read fails the whole reading
    // so no stall alert of a proxied copy is cleared as gone while it may still run.
    let runtime = Arc::new(StatsRuntime::new());
    runtime.set_infos(vec![running(
        "cashpilot-honeygain",
        "c1",
        10.0,
        80.0,
        1000,
        100,
    )]);
    let (app, _events, _dir) = build_app(runtime, vec![]);

    let stall_called = Arc::new(AtomicBool::new(false));
    let stall_flag = stall_called.clone();
    let stall_hook: StallHook = Arc::new(move |_, _| {
        stall_flag.store(true, Ordering::SeqCst);
    });
    let failing_extra: ExtraUnitsReader =
        Arc::new(|_| Box::pin(async { Err("proxied store locked".to_owned()) }));

    sample_usage_once(
        &app,
        Some(&failing_extra),
        Some(&stall_hook),
        CancellationToken::new(),
        T0 as f64,
    )
    .await;

    assert!(
        !stall_called.load(Ordering::SeqCst),
        "stall hook must not run when proxied read fails"
    );
    let rows = app.with_store(|s| usage_hours(s, 0)).unwrap().unwrap();
    assert!(
        rows.is_empty(),
        "no usage row may be recorded when proxied read fails"
    );
}

#[tokio::test]
async fn clock_is_read_after_list_and_extra_units() {
    // m8: Go `usage_sampler.go:66` — `now` is sampled after `list` returns.
    let runtime = Arc::new(StatsRuntime::new());
    runtime.set_infos(vec![running(
        "cashpilot-honeygain",
        "c1",
        10.0,
        80.0,
        1000,
        100,
    )]);
    let (app, _events, _dir) = build_app(runtime, vec![]);

    let step = Arc::new(AtomicUsize::new(0));
    let step_extra = step.clone();
    let extra: ExtraUnitsReader = Arc::new(move |_| {
        let s = step_extra.clone();
        Box::pin(async move {
            s.store(1, Ordering::SeqCst);
            Ok(vec![])
        })
    });
    let step_clock = step.clone();
    sample_usage_once_with_clock(
        &app,
        Some(&extra),
        None,
        CancellationToken::new(),
        move || {
            assert_eq!(
                step_clock.load(Ordering::SeqCst),
                1,
                "clock must be read after list + extra_units complete"
            );
            T0 as f64
        },
    )
    .await;
}

#[tokio::test]
async fn sampler_reads_stats_and_keeps_unknown_when_stats_fail() {
    // Go `runtime.go:1233-1266`: the Docker listing carries every container's CPU,
    // memory and network reading. The Rust runtime lists metadata only, so the
    // sampler must merge `stats` by container id; a failed stats read leaves the
    // readings unknown (cpu_n/mem_n 0, no counters), never zero.
    let runtime = Arc::new(StatsRuntime::new());
    runtime.set_infos(vec![running(
        "cashpilot-honeygain",
        "c1",
        15.0,
        120.5,
        1000,
        200,
    )]);
    let (app, _events, _dir) = build_app(runtime.clone(), vec![]);
    let cancel = CancellationToken::new();

    sample_usage_once(&app, None, None, cancel.clone(), T0 as f64).await;
    let rows = app.with_store(|s| usage_hours(s, 0)).unwrap().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cpu_n, 1);
    assert_eq!(rows[0].cpu_sum, 15.0);
    assert_eq!(rows[0].mem_n, 1);
    assert_eq!(rows[0].mem_sum, 120.5);
    assert_eq!(rows[0].no_counters, 0);

    runtime.stats_fail.store(true, Ordering::SeqCst);
    sample_usage_once(&app, None, None, cancel.clone(), (T0 + 300) as f64).await;
    let rows = app.with_store(|s| usage_hours(s, 0)).unwrap().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].beats, 2);
    assert_eq!(rows[0].cpu_n, 1, "unknown CPU is not averaged in");
    assert_eq!(rows[0].mem_n, 1, "unknown memory is not averaged in");
    assert_eq!(
        rows[0].no_counters, 1,
        "unread counters are not recorded as zero"
    );
}

/// The store is on the disk. The other tasks go on meanwhile, and the app waits for the step, also
/// when nobody waits for the reading any more.
#[tokio::test]
async fn a_reading_is_written_off_the_async_worker_and_the_app_waits_for_it() {
    let runtime = Arc::new(StatsRuntime::new());
    runtime.set_infos(vec![running("cashpilot-a", "c1", 1.0, 2.0, 3, 4)]);
    let (app, _events, _dir) = build_app(runtime, vec![]);
    let (tell, began) = tokio::sync::oneshot::channel();
    let tell = std::sync::Mutex::new(Some(tell));
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let worker = std::thread::current().id();
    let hook: StallHook = Arc::new(move |_, _| {
        // This test has one worker, so waiting on it would never end.
        assert_ne!(std::thread::current().id(), worker, "on the async worker");
        let _ = tell.lock().unwrap().take().unwrap().send(());
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(60));
    });
    let reads = Arc::clone(&app);
    let reading = tokio::spawn(async move {
        let cancel = CancellationToken::new();
        sample_usage_once(&reads, None, Some(&hook), cancel, T0 as f64).await;
    });
    let began = tokio::time::timeout(Duration::from_secs(60), began).await;
    began.unwrap().expect("the step ended early");
    reading.abort();
    assert!(reading.await.unwrap_err().is_cancelled());
    assert_eq!(app.running().count(), 1, "the app would close meanwhile");
    go_on.send(()).unwrap();
    while app.running().count() > 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
