use super::{Command, Failed, Gather, IO_LIMIT, Jobs, Stamp, Stamps};
use cashpilot_scheduler::{Action, Job, Outcome, Run, Scheduler};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};
use tokio::time::timeout;

/// Join errors do not carry the task output. Keep run identity outside each
/// future so panics and aborted jobs can still release exactly their own lock.
pub(super) struct Tasks<J, S> {
    commands: mpsc::Sender<Command>,
    pub jobs: Arc<J>,
    pub stamps: Arc<S>,
    pub running: JoinSet<Outcome>,
    gather: Option<(Run, Arc<AtomicBool>)>,
    handles: HashMap<Id, (Run, AbortHandle)>,
    pub writer: JoinSet<Result<(), Failed>>,
    writes: VecDeque<Stamp>,
    pub failed_writes: u64,
}

impl<J: Jobs, S: Stamps> Tasks<J, S> {
    pub fn new(jobs: J, stamps: S, commands: mpsc::Sender<Command>) -> Self {
        Self {
            commands,
            jobs: Arc::new(jobs),
            stamps: Arc::new(stamps),
            running: JoinSet::new(),
            gather: None,
            handles: HashMap::new(),
            writer: JoinSet::new(),
            writes: VecDeque::new(),
            failed_writes: 0,
        }
    }

    pub fn dispatch(&mut self, action: Action) {
        self.jobs.observe(action);
        match action {
            Action::Run(run) => {
                let jobs = self.jobs.clone();
                let handle = if run.job == Job::Collect {
                    let recorded = Arc::new(AtomicBool::new(false));
                    self.gather = Some((run, recorded.clone()));
                    let gather = Gather {
                        run,
                        recorded: recorded.clone(),
                        commands: self.commands.clone(),
                    };
                    self.running.spawn(async move {
                        let outcome = jobs.collect(run, gather).await;
                        // Simple adapters return the gather result directly.
                        if matches!(outcome, Outcome::Success | Outcome::Collection { .. }) {
                            recorded.store(true, Ordering::Release);
                        }
                        outcome
                    })
                } else {
                    self.running.spawn(async move { jobs.run(run).await })
                };
                self.handles.insert(handle.id(), (run, handle));
            }
            Action::Cancel(run) => {
                if let Some((_, handle)) = self.handles.values().find(|(r, _)| *r == run) {
                    handle.abort();
                }
            }
            Action::BeginCollection(run) => self.enqueue(Stamp::Attempt(run)),
            Action::SaveCollectionSuccess => self.enqueue(Stamp::Success),
            Action::SaveVacuumStamp(at) => self.enqueue(Stamp::Vacuum(at)),
            Action::SavePrivacyPurgeStamp(at) => self.enqueue(Stamp::PrivacyPurge(at)),
            Action::Missed { .. }
            | Action::Overlap(_)
            | Action::CollectionSkipped { .. }
            | Action::Failed(_)
            | Action::StartFleetListener
            | Action::StopFleetListener
            | Action::StopScheduler
            | Action::StopIpChecks
            | Action::CloseDatabase
            | Action::CloseCollectors => {}
        }
    }

    pub fn apply_gather(&self, scheduler: &mut Scheduler) {
        if let Some((run, _)) = self
            .gather
            .as_ref()
            .filter(|(_, flag)| flag.load(Ordering::Acquire))
        {
            scheduler.collectors_ran(*run);
        }
    }

    pub fn completed(
        &mut self,
        result: Result<(Id, Outcome), JoinError>,
        scheduler: &mut Scheduler,
    ) -> (Run, Outcome) {
        let (id, outcome) = match result {
            Ok(pair) => pair,
            Err(error) if error.is_cancelled() => (error.id(), Outcome::Cancelled),
            Err(error) => (error.id(), Outcome::Failed),
        };
        let (run, _) = self.handles.remove(&id).expect("tracked run");
        if self
            .gather
            .as_ref()
            .is_some_and(|(active, _)| *active == run)
        {
            self.apply_gather(scheduler);
            self.gather = None;
        }
        (run, outcome)
    }

    pub fn active(&self) -> BTreeMap<Job, Run> {
        let mut active: BTreeMap<_, _> = self
            .handles
            .values()
            .map(|(run, _)| (run.job, *run))
            .collect();
        for stamp in &self.writes {
            if let Stamp::Attempt(run) = stamp {
                active.insert(run.job, *run);
            }
        }
        active
    }

    pub fn pending_writes(&self) -> usize {
        self.writes.len()
    }

    fn enqueue(&mut self, stamp: Stamp) {
        self.writes.push_back(stamp);
        if self.writes.len() == 1 {
            self.write_front();
        }
    }

    // Only the front entry may have an in-flight write. Keeping this off the
    // owner loop lets unrelated timers and shutdown proceed during slow I/O.
    fn write_front(&mut self) {
        if let Some(&stamp) = self.writes.front() {
            let stamps = self.stamps.clone();
            self.writer.spawn(async move {
                timeout(IO_LIMIT, stamps.save(stamp))
                    .await
                    .unwrap_or(Err(Failed))
            });
        }
    }

    fn record_write(&mut self, result: Result<Result<(), Failed>, JoinError>) -> bool {
        match result {
            Ok(Ok(())) => true,
            Err(error) if error.is_cancelled() => false,
            _ => {
                self.failed_writes = self.failed_writes.saturating_add(1);
                false
            }
        }
    }

    pub fn written(&mut self, result: Result<Result<(), Failed>, JoinError>) -> (Stamp, bool) {
        let saved = self.record_write(result);
        let stamp = self.writes.pop_front().expect("tracked write");
        self.write_front();
        (stamp, saved)
    }

    pub async fn drain(&mut self) {
        self.running.abort_all();
        self.writer.abort_all();
        while self.running.join_next().await.is_some() {}
        // Account for a write that finished before shutdown won the select.
        // Never advance the queue or count a cancellation as a failed save.
        while let Some(result) = self.writer.join_next().await {
            self.record_write(result);
        }
        self.gather = None;
        self.handles.clear();
        self.writes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Step;
    use cashpilot_scheduler::{Clock, CollectionAlert, Config, Restored};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct Adapter {
        entered: Notify,
        block: bool,
    }

    impl Jobs for Adapter {
        async fn step(&self, _: Step) -> Result<(), Failed> {
            Ok(())
        }

        async fn run(&self, _: Run) -> Outcome {
            unreachable!()
        }

        async fn collect(&self, _: Run, gather: Gather) -> Outcome {
            let _ = gather.finished().await;
            Outcome::Failed
        }
    }

    impl Stamps for Adapter {
        async fn restore(&self) -> Restored {
            Restored::default()
        }

        async fn save(&self, _: Stamp) -> Result<(), Failed> {
            self.entered.notify_one();
            if self.block {
                std::future::pending::<()>().await;
            }
            Err(Failed)
        }
    }

    fn setup(block: bool) -> (Tasks<Adapter, Adapter>, mpsc::Receiver<Command>) {
        let (tx, rx) = mpsc::channel(1);
        let adapter = || Adapter {
            entered: Notify::new(),
            block,
        };
        (Tasks::new(adapter(), adapter(), tx), rx)
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_before_gather_ack_preserves_both_timeout_and_settling_state() {
        let (mut tasks, mut requests) = setup(false);
        let now = Clock {
            wall: Duration::ZERO,
            monotonic: Duration::ZERO,
        };
        let config = Config {
            collection_timeout: Some(Duration::from_secs(1)),
            ..Config::default()
        };
        let (mut scheduler, _) = Scheduler::start(config, now, now, Restored::default());
        let Action::BeginCollection(run) = scheduler.collect_now(now)[0] else {
            panic!("expected collection")
        };
        for action in scheduler.collection_started(run, now, true) {
            tasks.dispatch(action);
        }
        // Hold the acknowledgement until after the timeout and the cancelled
        // task's exit. The owner never sees the queued notification in time.
        let Some(Command::Gathered(id, _reply)) = requests.recv().await else {
            panic!("expected gather")
        };
        assert_eq!(id, run);
        let deadline = Clock {
            monotonic: config.timeout(),
            ..now
        };
        let actions = scheduler.tick(deadline);
        assert_eq!(actions, [Action::Cancel(run)]);
        tasks.dispatch(actions[0]);
        let result = tasks.running.join_next_with_id().await.unwrap();
        let (finished, outcome) = tasks.completed(result, &mut scheduler);
        scheduler.finish(finished, deadline, outcome);
        let health = scheduler.health();
        assert_eq!(health.alert, Some(CollectionAlert::TimedOut));
        assert!(health.collectors_ran_since_start);
        assert_eq!(health.last_success_wall, None);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_counts_finished_errors_but_neither_cancellation_nor_queued_writes() {
        for block in [false, true] {
            let (mut tasks, _requests) = setup(block);
            tasks.dispatch(Action::SaveCollectionSuccess);
            tasks.dispatch(Action::SaveVacuumStamp(Duration::ZERO));
            tasks.stamps.entered.notified().await;
            tasks.drain().await;
            assert_eq!(tasks.failed_writes, u64::from(!block));
            assert_eq!(tasks.pending_writes(), 0);
            assert!(tasks.writer.is_empty());
        }
    }
}
