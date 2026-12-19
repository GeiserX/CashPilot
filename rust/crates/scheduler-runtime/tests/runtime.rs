use cashpilot_scheduler::{
    Action, BEFORE_START, Clock, CollectionAlert, Config, Job, Origin, Outcome, Restored, Run,
    StartupStep,
};
use cashpilot_scheduler_runtime::{
    Failed, Gather, Handle, IO_LIMIT, Jobs, Report, Snapshot, Stamp, Stamps, Step, Stopped, driver,
};
use std::collections::{BTreeMap, VecDeque};
use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::{JoinHandle, yield_now};
use tokio::time::{Instant, advance, timeout};

const EPOCH: Duration = Duration::from_secs(1_000_000);

enum Reply {
    Finish(Outcome),
    Hang,
    Panic,
}

enum Write {
    Fail,
    Block,
}

#[derive(Default)]
struct Log {
    steps: Vec<Step>,
    actions: Vec<Action>,
    writes: Vec<Stamp>,
    restored: Restored,
    jobs: BTreeMap<Job, VecDeque<Reply>>,
    saves: VecDeque<Option<Write>>,
    fail: Option<Step>,
    hang: Option<Step>,
    live: usize,
    fail_after_gather: bool,
}

#[derive(Default, Clone)]
struct Fake {
    log: Arc<Mutex<Log>>,
    release: Arc<Notify>,
    hanging: Arc<Notify>,
    scheduled: Arc<Notify>,
}

struct Guard(Fake);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.log().live -= 1;
    }
}

impl Fake {
    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap()
    }

    fn enter(&self) -> Guard {
        self.log().live += 1;
        Guard(self.clone())
    }

    fn reply(&self, job: Job, reply: Reply) {
        self.log().jobs.entry(job).or_default().push_back(reply);
    }

    fn start(&self, config: Config) -> (Handle, JoinHandle<Report>) {
        let start = Instant::now();
        let (handle, owner) = driver(config, self.clone(), self.clone(), move || Clock {
            wall: EPOCH + start.elapsed(),
            monotonic: start.elapsed(),
        });
        (handle, tokio::spawn(owner))
    }

    fn dispatched(&self, job: Job) -> Vec<Run> {
        self.log()
            .actions
            .iter()
            .filter_map(|action| match action {
                Action::Run(run) if run.job == job => Some(*run),
                _ => None,
            })
            .collect()
    }
}

impl Jobs for Fake {
    async fn step(&self, step: Step) -> Result<(), Failed> {
        let hang = {
            let mut log = self.log();
            log.steps.push(step);
            if step == Step::StopIpChecks {
                assert_eq!(log.live, 0, "work survived the drain");
            }
            if log.fail == Some(step) {
                return Err(Failed);
            }
            log.hang == Some(step)
        };
        if hang {
            let _guard = self.enter();
            self.hanging.notify_one();
            pending::<()>().await;
        }
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        let _guard = self.enter();
        let reply = self.log().jobs.entry(run.job).or_default().pop_front();
        match reply {
            None => Outcome::Success,
            Some(Reply::Finish(result)) => result,
            Some(Reply::Hang) => pending().await,
            Some(Reply::Panic) => panic!("synthetic worker panic"),
        }
    }

    async fn collect(&self, run: Run, gather: Gather) -> Outcome {
        if self.log().fail_after_gather {
            gather.finished().await.unwrap();
            self.release.notified().await;
            return Outcome::Failed;
        }
        self.run(run).await
    }

    fn observe(&self, action: Action) {
        self.log().actions.push(action);
        if matches!(action, Action::Run(run) if run.job == Job::Collect && matches!(run.origin, Origin::Interval { .. }))
        {
            self.scheduled.notify_one();
        }
    }
}

impl Stamps for Fake {
    async fn restore(&self) -> Restored {
        self.log().restored
    }

    async fn save(&self, stamp: Stamp) -> Result<(), Failed> {
        let _guard = self.enter();
        let reply = self.log().saves.pop_front().flatten();
        match reply {
            Some(Write::Block) => self.release.notified().await,
            Some(Write::Fail) => return Err(Failed),
            None => {}
        }
        let mut log = self.log();
        log.writes.push(stamp);
        match stamp {
            Stamp::Attempt(_) => log.restored.last_collection_attempt = Some(false),
            Stamp::Success => log.restored.last_collection_attempt = Some(true),
            Stamp::Vacuum(at) => log.restored.last_vacuum_at = Some(at),
            Stamp::PrivacyPurge(at) => log.restored.last_privacy_purge_at = Some(at),
        }
        Ok(())
    }
}

async fn until(handle: &Handle, done: impl Fn(&Snapshot) -> bool) -> Snapshot {
    for _ in 0..100 {
        let view = handle.snapshot().await.unwrap();
        if done(&view) {
            return view;
        }
        yield_now().await;
    }
    panic!("condition not reached before the next clock advance");
}

async fn idle(handle: &Handle) -> Snapshot {
    until(handle, |s| s.active.is_empty() && s.pending_writes == 0).await
}

async fn stop(handle: &Handle, owner: JoinHandle<Report>) -> Report {
    handle.shutdown();
    let report = timeout(Duration::from_secs(1), owner)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(handle.snapshot().await, Err(Stopped)));
    report
}

#[tokio::test(start_paused = true)]
async fn ordered_startup_rates_failure_and_restore() {
    let fake = Fake::default();
    fake.reply(Job::ExchangeRates, Reply::Finish(Outcome::Failed));
    let (handle, owner) = fake.start(Config::default());
    let first = idle(&handle).await;
    assert_eq!(first.health.last_success_wall, Some(EPOCH));
    assert_eq!(first.last_vacuum_at, Some(EPOCH));
    let mut steps: Vec<_> = BEFORE_START.iter().copied().map(Step::Startup).collect();
    steps.push(Step::StartFleetListener);
    assert_eq!(fake.log().steps, steps);
    let actions = fake.log().actions.clone();
    let jobs: Vec<_> = actions
        .iter()
        .take_while(|a| **a != Action::StartFleetListener)
        .map(|a| match a {
            Action::Run(r) => r.job,
            _ => panic!("unexpected startup action"),
        })
        .collect();
    assert_eq!(
        jobs,
        [
            Job::UpdateCheck,
            Job::UpdateCheckAndroid,
            Job::UpdateCheckSecurity,
            Job::DataRetention,
            Job::RateBackfill,
            Job::DbVacuum,
            Job::ActivityPurge,
            Job::ProxyCapResets,
            Job::ExchangeRates,
            Job::WindowedSignals
        ]
    );
    assert_eq!(fake.dispatched(Job::Collect)[0].origin, Origin::Startup);
    assert_eq!(fake.log().restored.last_collection_attempt, Some(true));
    assert_eq!(fake.log().restored.last_vacuum_at, Some(EPOCH));
    stop(&handle, owner).await;

    fake.reply(Job::ExchangeRates, Reply::Hang);
    let (handle, owner) = fake.start(Config::default());
    let view = until(&handle, |s| s.active.len() == 1).await;
    assert!(view.active.contains_key(&Job::ExchangeRates));
    assert!(view.health.collected);
    assert!(!view.health.collectors_ran_since_start);
    assert_eq!(fake.dispatched(Job::Collect).len(), 1);
    assert_eq!(fake.dispatched(Job::DbVacuum).len(), 1);
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn timers_coalesce_without_drift_and_manual_updates_respect_overlap() {
    let fake = Fake::default();
    let (handle, owner) = fake.start(Config::default());
    let first = idle(&handle).await;
    assert_eq!(first.updates[&Job::UpdateCheck].last_success, Some(EPOCH));
    fake.reply(Job::UpdateCheck, Reply::Hang);
    assert!(matches!(
        handle.force_update(Job::UpdateCheck).await,
        Ok(Some(Action::Run(_)))
    ));
    assert_eq!(
        handle.force_update(Job::UpdateCheck).await,
        Ok(Some(Action::Overlap(Job::UpdateCheck)))
    );
    assert_eq!(handle.force_update(Job::Collect).await, Ok(None));
    advance(Duration::from_secs(599)).await;
    let view = until(&handle, |s| {
        s.next_at[&Job::StaleWorkers] == EPOCH + Duration::from_secs(600)
            && !s.active.contains_key(&Job::StaleWorkers)
    })
    .await;
    assert_eq!(view.active[&Job::UpdateCheck].origin, Origin::Manual);
    assert_eq!(fake.dispatched(Job::StaleWorkers).len(), 1);
    assert_eq!(
        fake.dispatched(Job::StaleWorkers)[0].origin,
        Origin::Interval {
            scheduled_at: EPOCH + Duration::from_secs(480)
        }
    );
    assert!(fake.log().actions.contains(&Action::Missed {
        job: Job::IpChecksHourly,
        scheduled_at: EPOCH + Duration::from_secs(135)
    }));
    advance(Duration::from_secs(1)).await;
    until(&handle, |_| fake.dispatched(Job::StaleWorkers).len() == 2).await;
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn attempt_ack_starts_deadline_and_timeout_drains_before_retry() {
    let fake = Fake::default();
    fake.log().restored.last_vacuum_at = Some(EPOCH);
    fake.log().saves.push_back(Some(Write::Block));
    fake.reply(Job::Collect, Reply::Hang);
    let (handle, owner) = fake.start(Config {
        collection_timeout: Some(Duration::from_secs(2)),
        updates_enabled: false,
        ..Config::default()
    });
    let view = until(&handle, |s| s.pending_writes == 1 && fake.log().live == 1).await;
    let run = view.active[&Job::Collect];
    assert_eq!(handle.force_update(Job::UpdateCheck).await, Ok(None));
    advance(Duration::from_secs(3)).await;
    assert!(fake.dispatched(Job::Collect).is_empty());
    assert_eq!(
        handle.collect_now().await,
        Ok(Some(Action::CollectionSkipped { consecutive: 1 }))
    );
    fake.release.notify_one();
    until(&handle, |s| s.pending_writes == 0 && fake.log().live == 1).await;
    assert_eq!(fake.log().writes, [Stamp::Attempt(run)]);
    advance(Duration::from_secs(2)).await;
    let view = idle(&handle).await;
    assert_eq!(view.health.alert, Some(CollectionAlert::TimedOut));
    assert!(!view.health.collectors_ran_since_start);
    assert_eq!(fake.log().live, 0);
    assert!(fake.log().actions.contains(&Action::Cancel(run)));
    assert_eq!(fake.log().restored.last_collection_attempt, Some(false));
    assert!(matches!(
        handle.collect_now().await,
        Ok(Some(Action::BeginCollection(_)))
    ));
    assert_eq!(idle(&handle).await.health.alert, None);
    assert_eq!(fake.log().restored.last_collection_attempt, Some(true));
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn slow_success_never_overwrites_next_attempt_even_on_total_outage() {
    let fake = Fake::default();
    fake.log().restored.last_vacuum_at = Some(EPOCH);
    fake.log().saves.extend([None, Some(Write::Block)]);
    let (handle, owner) = fake.start(Config::default());
    until(&handle, |s| s.health.collected && s.pending_writes == 1).await;
    fake.reply(
        Job::Collect,
        Reply::Finish(Outcome::Collection {
            configured: 3,
            platforms_ok: 0,
        }),
    );
    let Some(Action::BeginCollection(second)) = handle.collect_now().await.unwrap() else {
        panic!()
    };
    assert_eq!(handle.snapshot().await.unwrap().pending_writes, 2);
    assert_eq!(fake.dispatched(Job::Collect).len(), 1);
    fake.release.notify_one();
    idle(&handle).await;
    let first = fake.dispatched(Job::Collect)[0];
    assert_eq!(
        fake.log().writes,
        [
            Stamp::Attempt(first),
            Stamp::Success,
            Stamp::Attempt(second)
        ]
    );
    assert_eq!(fake.log().restored.last_collection_attempt, Some(false));
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn failed_writes_and_panics_release_only_their_own_run() {
    let fake = Fake::default();
    fake.log().restored.last_vacuum_at = Some(EPOCH);
    fake.log()
        .saves
        .extend([Some(Write::Fail), None, None, Some(Write::Fail)]);
    let (handle, owner) = fake.start(Config::default());
    let view = idle(&handle).await;
    assert_eq!(view.health.alert, Some(CollectionAlert::CouldNotStart));
    assert!(fake.dispatched(Job::Collect).is_empty());
    fake.reply(Job::Collect, Reply::Panic);
    assert!(handle.collect_now().await.unwrap().is_some());
    assert_eq!(
        idle(&handle).await.health.alert,
        Some(CollectionAlert::Failed)
    );
    assert!(handle.collect_now().await.unwrap().is_some());
    let view = idle(&handle).await;
    assert_eq!(view.health.last_success_wall, Some(EPOCH));
    assert_eq!(view.failed_writes, 2);
    assert_eq!(fake.log().restored.last_collection_attempt, Some(false));
    assert_eq!(stop(&handle, owner).await.failed_writes, 2);
}

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_hung_collection_and_background_jobs_before_cleanup() {
    let fake = Fake::default();
    fake.reply(Job::Collect, Reply::Hang);
    fake.reply(Job::DataRetention, Reply::Hang);
    fake.log().fail = Some(Step::StopIpChecks);
    let (handle, owner) = fake.start(Config::default());
    let view = until(&handle, |s| {
        s.active.len() == 2
            && s.pending_writes == 0
            && s.active.contains_key(&Job::Collect)
            && fake.log().live == 2
    })
    .await;
    let report = stop(&handle, owner).await;
    assert_eq!(report.failed_steps, [Step::StopIpChecks]);
    assert_eq!(report.health.unwrap().last_success_wall, None);
    assert_eq!(fake.log().live, 0);
    assert_eq!(fake.log().restored.last_collection_attempt, Some(false));
    for run in view.active.values() {
        assert!(fake.log().actions.contains(&Action::Cancel(*run)));
    }
    assert!(fake.log().steps.ends_with(&[
        Step::StopFleetListener,
        Step::StopScheduler,
        Step::StopIpChecks,
        Step::CloseDatabase,
        Step::CloseCollectors,
    ]));
    let count = fake.log().actions.len();
    advance(Duration::from_secs(7200)).await;
    assert_eq!(fake.log().actions.len(), count);
}

#[tokio::test(start_paused = true)]
async fn last_handle_drop_interrupts_hung_write_and_drains_it() {
    let fake = Fake::default();
    fake.log().restored.last_vacuum_at = Some(EPOCH);
    fake.log().saves.push_back(Some(Write::Block));
    let (handle, owner) = fake.start(Config::default());
    until(&handle, |s| {
        s.active.len() == 1 && s.pending_writes == 1 && fake.log().live == 1
    })
    .await;
    drop(handle);
    timeout(Duration::from_secs(1), owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fake.log().live, 0);
    fake.release.notify_one();
    yield_now().await;
    assert!(fake.log().writes.is_empty());
    assert!(fake.dispatched(Job::Collect).is_empty());
}

#[tokio::test(start_paused = true)]
async fn startup_is_interruptible_and_fatal_errors_never_dispatch() {
    let fake = Fake::default();
    let step = Step::Startup(StartupStep::ConnectShared);
    fake.log().hang = Some(step);
    let (handle, owner) = fake.start(Config::default());
    timeout(Duration::from_secs(1), fake.hanging.notified())
        .await
        .unwrap();
    assert_eq!(fake.log().live, 1);
    assert!(stop(&handle, owner).await.health.is_none());
    assert_eq!(fake.log().live, 0);
    assert!(fake.log().actions.is_empty());
    fake.log().hang = None;
    fake.log().fail = Some(step);
    let (handle, owner) = fake.start(Config::default());
    assert_eq!(owner.await.unwrap().failed_steps, [step]);
    assert_eq!(handle.collect_now().await, Err(Stopped));
    assert!(fake.log().actions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn hung_cleanup_hook_is_bounded_and_later_steps_still_run() {
    let fake = Fake::default();
    fake.log().hang = Some(Step::StopFleetListener);
    let (handle, owner) = fake.start(Config::default());
    idle(&handle).await;
    handle.shutdown();
    let report = timeout(IO_LIMIT * 2, owner).await.unwrap().unwrap();
    assert_eq!(report.failed_steps, [Step::StopFleetListener]);
    assert_eq!(fake.log().live, 0);
    assert_eq!(fake.log().steps.last(), Some(&Step::CloseCollectors));
}

#[tokio::test(start_paused = true)]
async fn collection_timer_wakes_without_a_control_message() {
    let fake = Fake::default();
    fake.reply(Job::ExchangeRates, Reply::Finish(Outcome::Cancelled));
    let (handle, owner) = fake.start(Config {
        collection_interval_minutes: std::num::NonZeroU32::new(1).unwrap(),
        ..Config::default()
    });
    idle(&handle).await;
    assert!(fake.dispatched(Job::Collect).is_empty());
    timeout(Duration::from_secs(61), fake.scheduled.notified())
        .await
        .unwrap();
    let view = idle(&handle).await;
    assert_eq!(
        view.next_at[&Job::Collect],
        EPOCH + Duration::from_secs(120)
    );
    assert_eq!(fake.dispatched(Job::Collect).len(), 1);
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn aborting_the_owner_does_not_detach_its_children() {
    let fake = Fake::default();
    fake.reply(Job::ExchangeRates, Reply::Hang);
    fake.log().saves.push_back(Some(Write::Block));
    let (handle, owner) = fake.start(Config::default());
    until(&handle, |s| {
        s.pending_writes == 1 && s.active.len() == 1 && fake.log().live == 2
    })
    .await;
    owner.abort();
    assert!(owner.await.unwrap_err().is_cancelled());
    for _ in 0..100 {
        if fake.log().live == 0 {
            break;
        }
        yield_now().await;
    }
    assert_eq!(fake.log().live, 0);
    assert_eq!(handle.collect_now().await, Err(Stopped));
}

#[tokio::test(start_paused = true)]
async fn gathered_is_visible_before_postprocessing_can_fail() {
    let fake = Fake::default();
    fake.log().fail_after_gather = true;
    let (handle, owner) = fake.start(Config::default());
    let view = until(&handle, |s| s.health.collectors_ran_since_start).await;
    assert!(view.active.contains_key(&Job::Collect));
    assert_eq!(view.health.last_success_wall, None);
    fake.release.notify_one();
    let view = idle(&handle).await;
    assert!(view.health.collectors_ran_since_start);
    assert_eq!(view.health.alert, Some(CollectionAlert::Failed));
    assert_eq!(fake.log().restored.last_collection_attempt, Some(false));
    stop(&handle, owner).await;
}

#[tokio::test(start_paused = true)]
async fn failed_and_timed_out_vacuum_writes_never_start_the_cooldown() {
    for write in [Write::Fail, Write::Block] {
        let fake = Fake::default();
        // Keep the collection attempt out of the stamp queue.
        fake.reply(Job::ExchangeRates, Reply::Hang);
        let block = matches!(write, Write::Block);
        fake.log().saves.push_back(Some(write));
        let (handle, owner) = fake.start(Config::default());
        if block {
            let view = until(&handle, |s| {
                s.pending_writes == 1 && fake.log().saves.is_empty()
            })
            .await;
            assert_eq!(view.last_vacuum_at, None);
            advance(IO_LIMIT).await;
        }
        let view = until(&handle, |s| s.failed_writes == 1).await;
        assert_eq!(view.last_vacuum_at, None);
        assert_eq!(fake.log().restored.last_vacuum_at, None);
        assert_eq!(fake.dispatched(Job::DbVacuum).len(), 1);
        stop(&handle, owner).await;
    }
}
