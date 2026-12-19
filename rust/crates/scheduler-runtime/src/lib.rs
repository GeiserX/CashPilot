//! A single owner for the CashPilot scheduler, its Tokio tasks and stamp writes.
//! See [`driver`] for the lifetime contract.
#![forbid(unsafe_code)]

mod tasks;

use cashpilot_scheduler::{
    Action, BEFORE_START, Clock, CollectionHealth, Config, Job, Outcome, Restored, Run, Scheduler,
    StartupStep, retry::UpdateStamp,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tasks::Tasks;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, timeout};

/// Bound each listener operation, cleanup hook and stamp write independently.
pub const IO_LIMIT: Duration = Duration::from_secs(10);

/// Adapters own their diagnostics. The driver only needs success or failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Startup(StartupStep),
    StartFleetListener,
    StopFleetListener,
    StopScheduler,
    StopIpChecks,
    CloseDatabase,
    CloseCollectors,
}

/// Keep work inside the returned futures so cancellation also stops all I/O.
/// An error from a startup step is fatal. Handle best-effort checks in the adapter.
pub trait Jobs: Send + Sync + 'static {
    fn step(&self, step: Step) -> impl Future<Output = Result<(), Failed>> + Send;
    fn run(&self, run: Run) -> impl Future<Output = Outcome> + Send;

    /// Override when collection has fallible work after gathering. Report
    /// completion of the gather before starting that work. Simple jobs that
    /// return their gather result directly can use the default implementation.
    fn collect(&self, run: Run, _gather: Gather) -> impl Future<Output = Outcome> + Send {
        self.run(run)
    }

    /// Called in dispatch order on the owner. Must be nonblocking.
    fn observe(&self, _action: Action) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    /// Persist false before starting this collection.
    Attempt(Run),
    /// Persist true after a successful collection.
    Success,
    Vacuum(Duration),
    PrivacyPurge(Duration),
}

/// Decode unreadable or missing fields as absent. Writes must be safe to cancel.
pub trait Stamps: Send + Sync + 'static {
    fn restore(&self) -> impl Future<Output = Restored> + Send;
    fn save(&self, stamp: Stamp) -> impl Future<Output = Result<(), Failed>> + Send;
}

/// A fresh view from the owner, including collections awaiting the attempt write.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub now: Clock,
    pub health: CollectionHealth,
    pub active: BTreeMap<Job, Run>,
    pub next_at: BTreeMap<Job, Duration>,
    pub updates: BTreeMap<Job, UpdateStamp>,
    pub last_vacuum_at: Option<Duration>,
    pub pending_writes: usize,
    pub failed_writes: u64,
}

/// Await the owner for this report. A failed startup step prevents all dispatch.
#[derive(Debug, Default)]
pub struct Report {
    pub failed_steps: Vec<Step>,
    pub failed_writes: u64,
    pub health: Option<CollectionHealth>,
}

/// The driver has stopped accepting requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

/// A one-use notification tied to the collection that received it.
pub struct Gather {
    run: Run,
    recorded: Arc<AtomicBool>,
    commands: mpsc::Sender<Command>,
}

impl Gather {
    /// Wait for the owner to process the notification so a subsequent failure
    /// cannot reach the scheduler first.
    pub async fn finished(self) -> Result<(), Stopped> {
        // The owner may handle a deadline before the queued acknowledgement.
        self.recorded.store(true, Ordering::Release);
        let (send, receive) = oneshot::channel();
        self.commands
            .send(Command::Gathered(self.run, send))
            .await
            .map_err(|_| Stopped)?;
        receive.await.map_err(|_| Stopped)
    }
}

enum Command {
    Gathered(Run, oneshot::Sender<()>),
    Collect(oneshot::Sender<Option<Action>>),
    Update(Job, oneshot::Sender<Option<Action>>),
    Snapshot(oneshot::Sender<Snapshot>),
}

#[derive(Clone)]
pub struct Handle {
    commands: mpsc::Sender<Command>,
    stop: watch::Sender<()>,
}

impl Handle {
    async fn request<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, Stopped> {
        let (send, receive) = oneshot::channel();
        self.commands
            .send(command(send))
            .await
            .map_err(|_| Stopped)?;
        receive.await.map_err(|_| Stopped)
    }

    /// Acknowledge dispatch or a lock skip, without waiting for the collection.
    pub async fn collect_now(&self) -> Result<Option<Action>, Stopped> {
        self.request(Command::Collect).await
    }

    /// Returns None when opted out or when the job is not a release track.
    pub async fn force_update(&self, job: Job) -> Result<Option<Action>, Stopped> {
        self.request(|reply| Command::Update(job, reply)).await
    }

    pub async fn snapshot(&self) -> Result<Snapshot, Stopped> {
        self.request(Command::Snapshot).await
    }

    /// Signal shutdown independently of command backpressure. Await the owner to join.
    pub fn shutdown(&self) {
        let _ = self.stop.send(());
    }
}

/// UTC wall time and a stable, Tokio-based elapsed time source.
pub fn system_clock() -> impl Fn() -> Clock {
    let start = Instant::now();
    move || Clock {
        wall: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
        monotonic: start.elapsed(),
    }
}

/// Poll the returned future on a Tokio runtime with time enabled. Keep and await
/// its join handle if spawning it. Explicit shutdown or dropping every control
/// handle interrupts startup or normal operation and triggers ordered cleanup.
pub fn driver(
    config: Config,
    jobs: impl Jobs,
    stamps: impl Stamps,
    clock: impl Fn() -> Clock + Send + Sync + 'static,
) -> (Handle, impl Future<Output = Report> + Send + 'static) {
    driver_with_steps(config, BEFORE_START, jobs, stamps, clock)
}

/// Like [`driver`], but runs only `startup_steps` before starting the scheduler.
pub fn driver_with_steps(
    config: Config,
    startup_steps: &'static [StartupStep],
    jobs: impl Jobs,
    stamps: impl Stamps,
    clock: impl Fn() -> Clock + Send + Sync + 'static,
) -> (Handle, impl Future<Output = Report> + Send + 'static) {
    let (commands, mut requests) = mpsc::channel(32);
    let (stop, mut stopping) = watch::channel(());
    let handle = Handle {
        commands: commands.clone(),
        stop,
    };
    let owner = async move {
        let boot = clock();
        let mut report = Report::default();
        let mut tasks = Tasks::new(jobs, stamps, commands);
        let mut scheduler = None;
        // The task sets live outside this cancellable branch. No pending hook,
        // stamp or blocked job can prevent the owner from entering shutdown.
        tokio::select! {
            biased;
            _ = stopping.changed() => {}
            _ = async {
                for &step in startup_steps {
                    if tasks.jobs.step(Step::Startup(step)).await.is_err() {
                        report.failed_steps.push(Step::Startup(step));
                        return;
                    }
                }
                let restored = tasks.stamps.restore().await;
                let (state, startup) = Scheduler::start(config, boot, clock(), restored);
                let state = scheduler.insert(state);
                for action in startup {
                    tasks.dispatch(action);
                    if action == Action::StartFleetListener {
                        hook(&*tasks.jobs, Step::StartFleetListener, &mut report).await;
                    }
                }
                serve(state, &mut tasks, &mut requests, config, &clock).await;
            } => {}
        }
        drop(requests);
        if let Some(mut state) = scheduler {
            tasks.apply_gather(&mut state);
            for action in state.shutdown(clock()) {
                if action == Action::StopIpChecks {
                    // All Cancel actions have been issued, including for any
                    // collection whose attempt is still queued for writing.
                    tasks.drain().await;
                }
                tasks.dispatch(action);
                let step = match action {
                    Action::StopFleetListener => Step::StopFleetListener,
                    Action::StopScheduler => Step::StopScheduler,
                    Action::StopIpChecks => Step::StopIpChecks,
                    Action::CloseDatabase => Step::CloseDatabase,
                    Action::CloseCollectors => Step::CloseCollectors,
                    Action::Cancel(_) => continue,
                    _ => unreachable!("unexpected shutdown action"),
                };
                hook(&*tasks.jobs, step, &mut report).await;
            }
            report.health = Some(state.health());
        } else {
            // Startup might have opened only some resources. Cleanup is idempotent.
            for step in [
                Step::StopIpChecks,
                Step::CloseDatabase,
                Step::CloseCollectors,
            ] {
                hook(&*tasks.jobs, step, &mut report).await;
            }
        }
        report.failed_writes = tasks.failed_writes;
        report
    };
    (handle, owner)
}

async fn hook(jobs: &impl Jobs, step: Step, report: &mut Report) {
    if !matches!(timeout(IO_LIMIT, jobs.step(step)).await, Ok(Ok(()))) {
        report.failed_steps.push(step);
    }
}

async fn serve(
    scheduler: &mut Scheduler,
    tasks: &mut Tasks<impl Jobs, impl Stamps>,
    requests: &mut mpsc::Receiver<Command>,
    config: Config,
    clock: &impl Fn() -> Clock,
) {
    loop {
        let wait = scheduler.next_wake_in(clock());
        let actions = tokio::select! {
            biased;
            _ = async {
                match wait {
                    Some(d) if !d.is_zero() => sleep(d).await,
                    Some(_) => {}
                    None => std::future::pending::<()>().await,
                }
            } => {
                tasks.apply_gather(scheduler);
                scheduler.tick(clock())
            }
            Some(result) = tasks.running.join_next_with_id(), if !tasks.running.is_empty() => {
                let (run, outcome) = tasks.completed(result, scheduler);
                scheduler.finish(run, clock(), outcome)
            }
            Some(result) = tasks.writer.join_next(), if !tasks.writer.is_empty() => {
                match tasks.written(result) {
                    (Stamp::Attempt(run), saved) => scheduler.collection_started(run, clock(), saved),
                    (Stamp::Vacuum(at), saved) => {
                        scheduler.vacuum_saved(at, saved);
                        continue;
                    }
                    (Stamp::PrivacyPurge(at), saved) => {
                        scheduler.privacy_purge_saved(at, saved);
                        continue;
                    }
                    (Stamp::Success, _) => continue,
                }
            }
            command = requests.recv() => match command {
                None => return,
                Some(Command::Gathered(run, reply)) => {
                    scheduler.collectors_ran(run);
                    let _ = reply.send(());
                    continue;
                }
                Some(Command::Snapshot(reply)) => {
                    let mut next_at = BTreeMap::new();
                    let mut updates = BTreeMap::new();
                    for spec in config.jobs() {
                        if let Some(at) = scheduler.next_at(spec.job) {
                            next_at.insert(spec.job, at);
                        }
                        if let Some(stamp) = scheduler.update_stamp(spec.job) {
                            updates.insert(spec.job, stamp);
                        }
                    }
                    if let Some(at) = scheduler.next_at(Job::PrivacyPurge) {
                        next_at.insert(Job::PrivacyPurge, at);
                    }
                    let _ = reply.send(Snapshot {
                        now: clock(),
                        health: scheduler.health(),
                        active: tasks.active(),
                        next_at,
                        updates,
                        last_vacuum_at: scheduler.last_vacuum_at(),
                        pending_writes: tasks.pending_writes(),
                        failed_writes: tasks.failed_writes,
                    });
                    continue;
                }
                Some(Command::Collect(reply)) => {
                    let actions = scheduler.collect_now(clock());
                    let _ = reply.send(actions.first().copied());
                    actions
                }
                Some(Command::Update(job, reply)) => {
                    let actions = scheduler.force_update(job, clock());
                    let _ = reply.send(actions.first().copied());
                    actions
                }
            }
        };
        for action in actions {
            tasks.dispatch(action);
        }
    }
}
