//! The background parts around the collection: the scheduler, its restart from the settings,
//! the health step on the app's container runtime, and the link that the collectors get.

use cashpilot_desktop_app::settings::SaveSettingsOutcome;
use cashpilot_desktop_app::traits::{ContainerError, FakeContainerRuntime};
use cashpilot_desktop_app::{AppEvent, BoxFuture, SchedulerProvider};
use cashpilot_desktop_earnings::catalog::NodeReadSpec;
use cashpilot_desktop_earnings::noderead::{ERR_NOT_DECLARED, ExecRunner, NodeReadDeps, Output};
use cashpilot_desktop_earnings::testing::{Harness, NoRates, started};
use cashpilot_desktop_earnings::{
    Collected, ContainerLister, DesktopPostCycle, DeviceState, EarningsLink, PostCycle,
    RuntimeContainers, ServiceMeta, account_selector, reader_slugs,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;
const HOUR: Duration = Duration::from_secs(3600);
/// Long enough for a task that is ready to have run.
const A_MOMENT: Duration = Duration::from_millis(150);

fn svc(slug: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: slug.into(),
        status: "active".into(),
        ..Default::default()
    }
}

fn app(dir: &TempDir) -> Harness {
    started(
        dir.path(),
        vec![svc("bytelixir"), svc("honeygain")],
        NOW_MS,
        &[],
        &[],
    )
}

/// The last step of a collection, which ends only when the test lets it, also after a cancel.
struct SlowStep {
    entered: AtomicUsize,
    left: AtomicUsize,
    let_go: Semaphore,
}

impl SlowStep {
    fn install(h: &Harness) -> Arc<Self> {
        let step = Arc::new(Self {
            entered: AtomicUsize::new(0),
            left: AtomicUsize::new(0),
            let_go: Semaphore::new(0),
        });
        h.earnings.set_post_cycle(Arc::clone(&step) as Arc<_>);
        step
    }

    fn entered(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    async fn wait_entered(&self, times: usize) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.entered() < times {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("collected {} times, not {times}", self.entered()));
    }
}

impl PostCycle for SlowStep {
    fn after_collect<'a>(&'a self, _cancel: CancellationToken) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.entered.fetch_add(1, Ordering::SeqCst);
            self.let_go.acquire().await.unwrap().forget();
            self.left.fetch_add(1, Ordering::SeqCst);
        })
    }
}

#[tokio::test]
async fn a_restarted_scheduler_collects_once_the_old_collection_has_ended() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    h.earnings.run_scheduler(HOUR);
    step.wait_entered(1).await;
    h.earnings.run_scheduler(HOUR);
    tokio::time::sleep(A_MOMENT).await;
    assert_eq!(step.entered(), 1, "two collections at once");
    step.let_go.add_permits(2);
    step.wait_entered(2).await;
    h.earnings.stop_scheduler().await;
}

#[tokio::test]
async fn a_stop_waits_for_every_loop() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    h.earnings.run_scheduler(HOUR);
    step.wait_entered(1).await;
    h.earnings.run_scheduler(HOUR);
    // The caller of a stop may give up. The next stop waits as well.
    for _ in 0..2 {
        let stop = tokio::time::timeout(A_MOMENT, h.earnings.stop_scheduler());
        assert!(stop.await.is_err(), "the first loop still collects");
    }
    assert!(h.earnings.scheduler_running());
    step.let_go.add_permits(1);
    tokio::time::timeout(Duration::from_secs(20), h.earnings.stop_scheduler())
        .await
        .expect("a cancelled loop collected");
    assert_eq!(step.left.load(Ordering::SeqCst), 1);
    assert_eq!(step.entered(), 1);
    assert!(!h.earnings.scheduler_running());
}

/// Fails the first time.
struct Faulty(Arc<AtomicUsize>);

impl PostCycle for Faulty {
    fn after_collect<'a>(&'a self, _cancel: CancellationToken) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let before = self.0.fetch_add(1, Ordering::SeqCst);
            assert!(before > 0, "a fault in the test");
        })
    }
}

/// Without that no balance would be read any more, and nobody would know.
#[tokio::test(start_paused = true)]
async fn the_collection_goes_on_after_a_fault_and_the_user_is_told() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let times = Arc::new(AtomicUsize::new(0));
    h.earnings
        .set_post_cycle(Arc::new(Faulty(Arc::clone(&times))));
    h.earnings.run_scheduler(HOUR);
    tokio::time::sleep(HOUR + A_MOMENT).await;
    assert_eq!(times.load(Ordering::SeqCst), 2);
    assert_eq!(errors(&h).len(), 1, "{:?}", errors(&h));
    h.earnings.stop_scheduler().await;
}

/// What a collection still writes is written before the store closes, and none begins after it.
#[tokio::test]
async fn closing_the_app_waits_for_a_collection() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    h.earnings.run_scheduler(HOUR);
    step.wait_entered(1).await;
    let desktop = Arc::clone(&h.desktop);
    let closed = tokio::task::spawn_blocking(move || desktop.shutdown());
    tokio::time::sleep(A_MOMENT).await;
    assert!(!closed.is_finished(), "the store closed under it");
    step.let_go.add_permits(1);
    closed.await.unwrap().unwrap();
    assert_eq!(step.left.load(Ordering::SeqCst), 1);
    h.earnings.collect_all(CancellationToken::new()).await;
    assert!(h.earnings.collect_service("honeygain").await.is_err());
    assert_eq!(step.entered(), 1, "one began after the end");
}

/// The computer slept, or a collection took longer than the interval.
#[tokio::test(start_paused = true)]
async fn missed_intervals_are_one_collection() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    h.earnings.run_scheduler(HOUR);
    step.wait_entered(1).await;
    step.let_go.add_permits(1);
    tokio::time::sleep(HOUR + HOUR / 2).await;
    assert_eq!(step.entered(), 2);
    // The second collection ends four intervals too late.
    tokio::time::sleep(4 * HOUR).await;
    step.let_go.add_permits(100);
    tokio::time::sleep(HOUR / 4).await;
    assert_eq!(step.entered(), 3, "one collection for all missed ones");
    tokio::time::sleep(HOUR).await;
    assert_eq!(step.entered(), 4, "the interval goes on");
    h.earnings.stop_scheduler().await;
}

/// The next round comes an interval after the last one, not after the start, and each service
/// keeps its own time.
#[tokio::test(start_paused = true)]
async fn a_resumed_scheduler_keeps_the_time_of_the_last_round() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(100);
    let interval = h.earnings.collect_interval();
    let asked = |slug: &str, ago: Duration, error: &str| {
        let at = NOW_MS - i64::try_from(ago.as_millis()).unwrap();
        let at = cashpilot_desktop_earnings::payouts::rfc3339_nano(at);
        let (slug, error) = (slug.to_owned(), error.to_owned());
        let sql = "INSERT INTO earnings(platform, balance, currency, error, created_at) \
                   VALUES (?1, 0, 'USD', ?2, ?3)";
        let done = h
            .desktop
            .with_store(|s| s.connection().execute(sql, [slug, error, at]));
        done.unwrap().unwrap();
    };
    for slug in ["honeygain", "bytelixir", "earnapp"] {
        h.collectors.answer(slug, Ok(Collected::default()));
    }
    for slug in ["honeygain", "bytelixir"] {
        deploy_row(&h, slug);
    }
    // One that the user removed is not read any more, so its time does not count.
    asked("earnapp", interval / 20 * 19, "");
    // Also one that answered with an error was asked.
    asked("honeygain", interval / 4 * 3, "no answer");
    asked("bytelixir", interval / 4, "");
    h.earnings.resume_scheduler();
    step.wait_entered(1).await;
    tokio::time::sleep(interval / 4 - A_MOMENT).await;
    assert_eq!(step.entered(), 1, "too early");
    assert_eq!(
        h.collectors.calls().len(),
        0,
        "their balances are new enough"
    );
    // Real work, such as a read of the database, can take longer than this clock says.
    step.wait_entered(2).await;
    let asked = || -> Vec<String> {
        let calls = h.collectors.calls();
        calls.into_iter().map(|(slug, _)| slug).collect()
    };
    assert_eq!(asked(), ["honeygain"], "the other one was asked later");
    tokio::time::sleep(interval / 2 - 2 * A_MOMENT).await;
    assert_eq!(asked(), ["honeygain"], "too early");
    step.wait_entered(3).await;
    assert_eq!(asked(), ["honeygain", "bytelixir"]);
    tokio::time::sleep(interval).await;
    step.wait_entered(5).await;
    let twice = ["honeygain", "bytelixir", "honeygain", "bytelixir"];
    assert_eq!(asked(), twice, "the interval goes on");
    assert_eq!(step.entered(), 5);
    h.earnings.stop_scheduler().await;
}

/// One service was asked 59 minutes ago and is due in a moment. The other one was never asked, so
/// the start asks it, and the turn of the first one must not ask it again.
#[tokio::test(start_paused = true)]
async fn a_service_that_is_due_brings_no_other_one_forward() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(100);
    let interval = h.earnings.collect_interval();
    for slug in ["honeygain", "bytelixir"] {
        h.collectors.answer(slug, Ok(Collected::default()));
        deploy_row(&h, slug);
    }
    let at = NOW_MS - i64::try_from((interval / 60 * 59).as_millis()).unwrap();
    let at = cashpilot_desktop_earnings::payouts::rfc3339_nano(at);
    let sql = "INSERT INTO earnings(platform, balance, currency, error, created_at) \
               VALUES ('honeygain', 0, 'USD', '', ?1)";
    let done = h.desktop.with_store(|s| s.connection().execute(sql, [at]));
    done.unwrap().unwrap();
    let asked = || -> Vec<String> {
        let calls = h.collectors.calls();
        calls.into_iter().map(|(slug, _)| slug).collect()
    };
    h.earnings.resume_scheduler();
    step.wait_entered(1).await;
    assert_eq!(asked(), ["bytelixir"]);
    tokio::time::sleep(interval / 2).await;
    assert_eq!(asked(), ["bytelixir", "honeygain"]);
    // Now both are due once more, a minute apart.
    tokio::time::sleep(interval).await;
    assert_eq!(
        asked(),
        ["bytelixir", "honeygain", "bytelixir", "honeygain"]
    );
    assert_eq!(step.entered(), 4);
    h.earnings.stop_scheduler().await;
}

/// The services of one round were asked seconds apart. They stay one round, and none is early.
#[tokio::test(start_paused = true)]
async fn services_of_one_round_stay_one_round_after_a_change() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(100);
    let interval = h.earnings.collect_interval();
    for (slug, ago) in [
        ("honeygain", interval / 2),
        ("bytelixir", interval / 2 - HOUR / 60),
    ] {
        h.collectors.answer(slug, Ok(Collected::default()));
        deploy_row(&h, slug);
        let at = NOW_MS - i64::try_from(ago.as_millis()).unwrap();
        let at = cashpilot_desktop_earnings::payouts::rfc3339_nano(at);
        let sql = "INSERT INTO earnings(platform, balance, currency, error, created_at) \
                   VALUES (?1, 0, 'USD', '', ?2)";
        let row = [slug.to_owned(), at];
        let done = h.desktop.with_store(|s| s.connection().execute(sql, row));
        done.unwrap().unwrap();
    }
    h.earnings.resume_scheduler();
    step.wait_entered(1).await;
    tokio::time::sleep(interval / 2 + A_MOMENT).await;
    assert_eq!(h.collectors.calls().len(), 0, "the second one is early");
    tokio::time::sleep(HOUR / 60).await;
    step.wait_entered(2).await;
    assert_eq!(h.collectors.calls().len(), 2);
    assert_eq!(step.entered(), 2);
    h.earnings.stop_scheduler().await;
}

/// Another program keeps the settings locked when a round begins. The provider gets its next
/// request a whole interval after the one before, not after the beginning of the round.
///
/// The lock is a real one, and only the test moves the clock while it is held. So a slow computer
/// changes nothing here.
#[tokio::test(start_paused = true)]
async fn a_wait_for_the_settings_brings_the_next_request_no_nearer() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(100);
    h.collectors.answer("honeygain", Ok(Collected::default()));
    deploy_row(&h, "honeygain");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    *h.collectors.during.lock().unwrap() = Some(Box::new(move |_| {
        seen.lock().unwrap().push(tokio::time::Instant::now());
    }));
    let lock = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_LOCK_FILE);
    let held = std::fs::File::create(lock).unwrap();
    held.lock().unwrap();
    h.earnings.run_scheduler(HOUR);
    // The round begins, and waits for the lock.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(HOUR / 2).await;
    assert!(requests.lock().unwrap().is_empty());
    held.unlock().unwrap();
    step.wait_entered(1).await;
    tokio::time::sleep(HOUR).await;
    step.wait_entered(2).await;
    h.earnings.stop_scheduler().await;
    let requests = requests.lock().unwrap();
    let between = requests[1] - requests[0];
    // Counted from the beginning of the round it is half an hour.
    assert!(between > HOUR - A_MOMENT, "{between:?}");
}

/// The stop comes while the last service is read: nothing is left to start.
#[tokio::test]
async fn a_collection_that_is_stopped_midway_starts_no_step() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(10);
    let login = BTreeMap::from([("BYTELIXIR_SESSION".to_owned(), "mine".to_owned())]);
    h.earnings.save_credentials("bytelixir", &login).unwrap();
    for slug in ["bytelixir", "honeygain"] {
        deploy_row(&h, slug);
        let answer = Collected {
            platform: slug.into(),
            balance: 4.25,
            currency: "USD".into(),
            ..Collected::default()
        };
        h.collectors.answer(slug, Ok(answer));
    }
    let stop = CancellationToken::new();
    let stopping = stop.clone();
    *h.collectors.during.lock().unwrap() = Some(Box::new(move |slug| {
        if slug == "honeygain" {
            stopping.cancel();
        }
    }));
    h.earnings.collect_all(stop).await;
    assert_eq!(h.collectors.calls().len(), 2);
    let saved: i64 = h
        .desktop
        .with_store(|s| {
            let sql = "SELECT COUNT(*) FROM earnings WHERE platform='bytelixir'";
            s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
        })
        .unwrap();
    assert_eq!(saved, 1, "the first service was read before the stop");
    let told = h.events.events();
    assert_eq!(
        told,
        [("earnings:changed".to_owned(), serde_json::json!(1))]
    );
    assert_eq!(step.entered(), 0);

    *h.collectors.during.lock().unwrap() = None;
    h.earnings.collect_all(CancellationToken::new()).await;
    let told = h.events.events();
    assert!(told.iter().any(|(name, _)| name == "earnings:changed"));
    assert_eq!(step.entered(), 1);
}

/// Counts how often somebody asks which services run.
#[derive(Default)]
struct CountedLists(AtomicUsize);

impl ContainerLister for CountedLists {
    fn list_running_copy1_slugs<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<BTreeSet<String>, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(BTreeSet::new()) })
    }
}

#[tokio::test]
async fn a_cancelled_cycle_does_not_begin_the_health_step() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    deploy_row(&h, "honeygain");
    let lists = Arc::new(CountedLists::default());
    let post = DesktopPostCycle::new(&h.earnings, Some(Arc::clone(&lists) as Arc<_>), None, None);
    let stopping = CancellationToken::new();
    stopping.cancel();
    post.after_collect(stopping).await;
    assert_eq!(lists.0.load(Ordering::SeqCst), 0);
    post.after_collect(CancellationToken::new()).await;
    assert_eq!(lists.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn nothing_starts_a_stopped_scheduler_again() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    let link = EarningsLink::default();
    link.attach(&h.earnings);
    h.earnings.stop_scheduler().await;
    h.earnings.start_scheduler();
    save_settings(&link, true, false).await;
    tokio::time::sleep(A_MOMENT).await;
    assert!(!h.earnings.scheduler_running());
    assert_eq!(step.entered(), 0);
}

async fn save_settings(link: &EarningsLink, interval_changed: bool, pairing_left: bool) {
    let outcome = SaveSettingsOutcome {
        interval_changed,
        pairing_left,
        ..SaveSettingsOutcome::default()
    };
    link.on_settings_saved(&outcome, 15, CancellationToken::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_new_interval_or_a_leave_collects_at_once() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let step = SlowStep::install(&h);
    step.let_go.add_permits(10);
    let link = EarningsLink::default();
    // Settings can be saved before the earnings exist.
    save_settings(&link, true, true).await;
    link.attach(&h.earnings);
    save_settings(&link, false, false).await;
    tokio::time::sleep(A_MOMENT).await;
    assert_eq!(step.entered(), 0, "another setting started a collection");
    save_settings(&link, true, false).await;
    step.wait_entered(1).await;
    save_settings(&link, false, true).await;
    step.wait_entered(2).await;
    h.earnings.stop_scheduler().await;
}

#[tokio::test]
async fn a_joined_computer_offers_no_balance_reader() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    assert_eq!(h.earnings.balance_readers(), reader_slugs());
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_FILE);
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cfg["mode"] = "follower".into();
    cfg["upstreamUrl"] = "https://club.example.com/".into();
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    h.desktop.reload_config().unwrap();
    assert!(h.earnings.balance_readers().is_empty());
}

/// An app that has stopped does not know whether it joined, so it offers none.
#[tokio::test]
async fn an_app_without_settings_offers_no_balance_reader() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.desktop.shutdown().unwrap();
    assert!(h.earnings.balance_readers().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_loop_runs_in_the_interval_of_the_settings() {
    const MINUTE: Duration = Duration::from_secs(60);
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let minutes = [("collectIntervalMinutes".to_owned(), "17".to_owned())];
    h.desktop.save_settings(&minutes.into()).await.unwrap();
    let step = SlowStep::install(&h);
    step.let_go.add_permits(10);
    h.earnings.start_scheduler();
    tokio::time::sleep(16 * MINUTE).await;
    assert_eq!(step.entered(), 1);
    tokio::time::sleep(2 * MINUTE).await;
    assert_eq!(step.entered(), 2);
    h.earnings.stop_scheduler().await;
}

fn errors(h: &Harness) -> Vec<String> {
    let events = h.sink.events().into_iter();
    events
        .filter_map(|e| match e {
            AppEvent::Error { scope, error } => Some(format!("{scope}: {error}")),
            _ => None,
        })
        .collect()
}

fn health_events(h: &Harness) -> i64 {
    h.desktop
        .with_store(|s| {
            s.connection()
                .query_row(
                    "SELECT COUNT(*) FROM runtime_events WHERE event LIKE 'health_%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .unwrap()
}

fn deploy_row(h: &Harness, slug: &str) {
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                     VALUES(?1, 'c1', ?1, 'img', 'running', 'existing-docker', '', '')",
                    [slug],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();
}

/// A list that the shutdown cuts short says nothing about the services.
#[tokio::test]
async fn a_cancelled_cycle_reports_nothing_and_starts_no_step() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    deploy_row(&h, "honeygain");
    let runtime = Arc::new(FakeContainerRuntime::default());
    let swept = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&swept);
    let post = DesktopPostCycle::new(
        &h.earnings,
        Some(Arc::new(RuntimeContainers {
            runtime: Arc::clone(&runtime) as Arc<_>,
            and_programs: Box::new(|_, docker| docker),
        })),
        Some(Arc::new(move |_: i64, _: i64, _: i64| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok((0, 0))
        })),
        None,
    );
    let stopping = CancellationToken::new();
    stopping.cancel();
    post.after_collect(stopping).await;
    assert_eq!(errors(&h), Vec::<String>::new());
    assert_eq!(health_events(&h), 0);
    assert_eq!(swept.load(Ordering::SeqCst), 0);

    // Not cancelled, a failure is told, and the other steps still run.
    runtime.set_failure(Some(ContainerError::Failed("engine gone".to_owned())));
    post.after_collect(CancellationToken::new()).await;
    let told = errors(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("health: ") && told[0].contains("engine gone"));
    assert_eq!(health_events(&h), 0);
    assert_eq!(swept.load(Ordering::SeqCst), 1);

    runtime.set_failure(None);
    post.after_collect(CancellationToken::new()).await;
    assert_eq!(health_events(&h), 1);
}

/// Answers with one node and keeps what it was asked.
#[derive(Default)]
struct OneNode(Mutex<Vec<(String, Vec<String>)>>);

impl ExecRunner for OneNode {
    fn exec_running<'a>(
        &'a self,
        slug: &'a str,
        cmd: &'a [String],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<Vec<Output>, String>> {
        self.0.lock().unwrap().push((slug.into(), cmd.to_vec()));
        Box::pin(async {
            Ok(vec![Output {
                instance: 1,
                text: "node=n1 balance=1.5 lifetime=4".into(),
                ..Output::default()
            }])
        })
    }
}

#[tokio::test]
async fn the_link_reads_the_nodes_the_catalog_declares() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.catalog.insert(ServiceMeta {
        node_read: Some(NodeReadSpec {
            command: vec!["read".into()],
            node: r"node=(\S+)".into(),
            balance: r"balance=(\S+)".into(),
            lifetime: r"lifetime=(\S+)".into(),
            ..NodeReadSpec::default()
        }),
        ..svc("mysterium")
    });
    let runner = Arc::new(OneNode::default());
    let link = EarningsLink::default();
    let read = link.node_reader(Arc::new(NodeReadDeps {
        runner: Arc::clone(&runner) as Arc<_>,
        local_http: Arc::new(NoRates),
        node_url: String::new(),
    }));
    assert!(read("mysterium".into()).await.is_err(), "no app yet");
    link.attach(&h.earnings);
    let nodes = read("mysterium".into()).await.unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!((nodes[0].node.as_str(), nodes[0].balance), ("n1", 1.5));
    let not_declared = read("honeygain".into()).await;
    assert_eq!(not_declared.unwrap_err(), ERR_NOT_DECLARED);
    assert_eq!(
        *runner.0.lock().unwrap(),
        [("mysterium".to_owned(), vec!["read".to_owned()])]
    );
}

#[tokio::test]
async fn the_link_knows_the_last_balance_of_an_account() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let link = EarningsLink::default();
    let last = link.previous_balance();
    assert!(last("anyone").is_err());
    link.attach(&h.earnings);
    let login = |who: &str| BTreeMap::from([("BYTELIXIR_SESSION".to_owned(), who.to_owned())]);
    let (mine, other) = (login("mine"), login("other"));
    let selector = account_selector("bytelixir", &mine);
    assert_eq!(last(&selector), Ok(None), "nothing was read yet");
    h.earnings.save_credentials("bytelixir", &mine).unwrap();
    let answer = Collected {
        platform: "bytelixir".into(),
        balance: 4.25,
        currency: "USD".into(),
        ..Collected::default()
    };
    h.collectors.answer("bytelixir", Ok(answer));
    h.earnings.collect_service("bytelixir").await.unwrap();
    assert_eq!(last(&selector), Ok(Some(4.25)));
    let other = account_selector("bytelixir", &other);
    assert_ne!(selector, other);
    assert_eq!(last(&other), Ok(None), "the balance of another account");
}

/// The app owns what holds the link, so the link must not hold the app.
#[tokio::test]
async fn the_link_does_not_keep_the_app_alive() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let link = EarningsLink::default();
    link.attach(&h.earnings);
    let gone = Arc::downgrade(&h.earnings);
    drop(h);
    assert!(gone.upgrade().is_none());
    save_settings(&link, true, true).await;
}

#[test]
fn an_added_device_is_shown_until_a_registration_fails() {
    let devices = DeviceState::default();
    let login = BTreeMap::from([("API_KEY".to_owned(), "example".to_owned())]);
    let added = || devices.added(|_| Some(login.clone()));
    devices.set_added("proxyrack", &login, Some(" dev-1 "));
    assert_eq!(
        added(),
        BTreeMap::from([("proxyrack".to_owned(), "dev-1".to_owned())])
    );
    devices.set_added("proxyrack", &login, Some("dev-2"));
    assert_eq!(added()["proxyrack"], "dev-2");
    devices.set_added("proxyrack", &login, None);
    assert!(added().is_empty());
}

/// The same device in another account needs the manual step there.
#[test]
fn an_added_device_is_shown_only_for_the_account_that_it_was_added_to() {
    let devices = DeviceState::default();
    let login = |account: &str, more: &str| {
        let all = [("API_KEY", account), ("UUID", "dev"), ("TZ", more)];
        BTreeMap::from(all.map(|(k, v)| (k.to_owned(), v.to_owned())))
    };
    let shown = |account: &str| {
        let added = devices.added(|_| Some(login(account, "saved")));
        added.contains_key("proxyrack")
    };
    // A container gets more fields than the saved login has.
    devices.set_added("proxyrack", &login("one", "container"), Some("dev"));
    assert!(shown("one"));
    assert!(!shown("two"), "added to the other account");
    assert!(devices.added(|_| None).is_empty(), "without a login");

    // A registration in one account says nothing about the other.
    devices.set_added("proxyrack", &login("two", ""), None);
    assert!(shown("one") && !shown("two"));
    devices.set_added("proxyrack", &login("two", ""), Some("dev"));
    devices.set_added("proxyrack", &login("one", ""), None);
    assert!(shown("two") && !shown("one"));
}
