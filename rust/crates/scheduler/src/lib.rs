//! CashPilot server scheduling as a single-owner state machine. The driver
//! supplies both clocks, executes returned actions in order and reports each
//! asynchronous completion with the original run handle. No I/O or sleeping.
#![forbid(unsafe_code)]

mod collection;
pub mod retry;
mod schedule;

pub use collection::{COLLECTOR_CONCURRENCY, CollectionAlert, CollectionHealth, Restored};
use retry::UpdateStamp;
use schedule::{BACKGROUND, Timer, WEEK};
pub use schedule::{BEFORE_START, Config, Job, MISFIRE_GRACE, Schedule, StartupStep};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// UTC time since the Unix epoch, for triggers and persistent stamps.
    pub wall: Duration,
    /// Elapsed process time, for deadlines and collection health.
    pub monotonic: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Startup,
    Interval { scheduled_at: Duration },
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub job: Job,
    pub origin: Origin,
    sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    /// A normal collection including any individual provider failures.
    Collection {
        configured: usize,
        platforms_ok: usize,
    },
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Save an unsuccessful attempt, then call collection_started with the result.
    BeginCollection(Run),
    /// Start asynchronously. Return its outcome through finish.
    Run(Run),
    /// Persist success in dispatch order. A write failure leaves health intact.
    SaveCollectionSuccess,
    /// Persist the UTC finish time, then report the result with
    /// `vacuum_saved`. Only a saved stamp moves the weekly cooldown.
    SaveVacuumStamp(Duration),
    /// Persist the UTC finish time of `PrivacyPurge`, then report the result
    /// with `privacy_purge_saved`.
    SavePrivacyPurgeStamp(Duration),
    /// Cancel the task, then acknowledge with finish. Shutdown needs no ack.
    Cancel(Run),
    Missed {
        job: Job,
        scheduled_at: Duration,
    },
    Overlap(Job),
    CollectionSkipped {
        consecutive: u64,
    },
    Failed(Run),
    StartFleetListener,
    StopFleetListener,
    StopScheduler,
    StopIpChecks,
    CloseDatabase,
    CloseCollectors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollectionState {
    Idle,
    WritingAttempt,
    Running { deadline: Duration },
    Cancelling,
}

pub struct Scheduler {
    config: Config,
    running: bool,
    timers: Vec<Timer>,
    active: BTreeMap<Job, Run>,
    sequence: u64,
    collection: CollectionState,
    health: CollectionHealth,
    updates: BTreeMap<Job, UpdateStamp>,
    last_vacuum: Option<Duration>,
    /// The newest stamp handed to the host and not yet reported.
    pending_vacuum: Option<Duration>,
    last_privacy_purge: Option<Duration>,
    pending_privacy_purge: Option<Duration>,
}

impl Scheduler {
    /// Call after BEFORE_START. Spawn the returned background actions without
    /// awaiting their completion, then start the fleet listener.
    pub fn start(
        config: Config,
        boot: Clock,
        now: Clock,
        restored: Restored,
    ) -> (Self, Vec<Action>) {
        let mut timers: Vec<Timer> = config
            .jobs()
            .into_iter()
            .filter(|spec| config.is_job_enabled(spec.job))
            .map(|spec| Timer {
                next: now.wall.saturating_add(spec.first),
                spec,
            })
            .collect();
        let privacy_purge_enabled = config
            .enabled_jobs
            .is_some_and(|list| list.contains(&Job::PrivacyPurge));
        let privacy_purge_due_at_start = privacy_purge_enabled
            && restored
                .last_privacy_purge_at
                .is_none_or(|last| now.wall.saturating_sub(last) >= schedule::HOUR);
        if privacy_purge_enabled {
            let first = match restored.last_privacy_purge_at {
                Some(last) if now.wall.saturating_sub(last) < schedule::HOUR => {
                    schedule::HOUR - now.wall.saturating_sub(last)
                }
                _ => schedule::HOUR,
            };
            let spec = Schedule {
                job: Job::PrivacyPurge,
                interval: schedule::HOUR,
                first,
            };
            timers.push(Timer {
                next: now.wall.saturating_add(spec.first),
                spec,
            });
        }
        let mut scheduler = Self {
            config,
            running: true,
            timers,
            active: BTreeMap::new(),
            sequence: 0,
            collection: CollectionState::Idle,
            health: CollectionHealth::new(boot, restored),
            updates: BTreeMap::new(),
            last_vacuum: restored.last_vacuum_at,
            pending_vacuum: None,
            last_privacy_purge: restored.last_privacy_purge_at,
            pending_privacy_purge: None,
        };
        let mut actions = Vec::new();
        for &job in BACKGROUND {
            if config.is_job_enabled(job) {
                scheduler.dispatch(job, Origin::Startup, now, &mut actions);
            }
        }
        if privacy_purge_due_at_start {
            scheduler.dispatch(Job::PrivacyPurge, Origin::Startup, now, &mut actions);
        }
        actions.push(Action::StartFleetListener);
        (scheduler, actions)
    }

    pub fn running(&self) -> bool {
        self.running
    }

    pub fn health(&self) -> CollectionHealth {
        self.health
    }

    pub fn update_stamp(&self, job: Job) -> Option<UpdateStamp> {
        self.updates.get(&job).copied()
    }

    /// The durable vacuum stamp the cooldown gate uses: restored or saved.
    pub fn last_vacuum_at(&self) -> Option<Duration> {
        self.last_vacuum
    }

    /// The durable privacy-purge stamp: restored or saved.
    pub fn last_privacy_purge_at(&self) -> Option<Duration> {
        self.last_privacy_purge
    }

    pub fn next_at(&self, job: Job) -> Option<Duration> {
        self.timers
            .iter()
            .find(|timer| timer.spec.job == job)
            .map(|timer| timer.next)
    }

    /// Recompute after processing actions, including the collection start ack.
    pub fn next_wake_in(&self, now: Clock) -> Option<Duration> {
        let timeout = match self.collection {
            CollectionState::Running { deadline } => Some(deadline.saturating_sub(now.monotonic)),
            _ => None,
        };
        self.timers
            .iter()
            .map(|timer| timer.next.saturating_sub(now.wall))
            .chain(timeout)
            .min()
    }

    pub fn tick(&mut self, now: Clock) -> Vec<Action> {
        let mut actions = Vec::new();
        if matches!(self.collection, CollectionState::Running { deadline } if now.monotonic >= deadline)
        {
            self.collection = CollectionState::Cancelling;
            actions.push(Action::Cancel(self.active[&Job::Collect]));
        }
        for index in 0..self.timers.len() {
            let timer = &mut self.timers[index];
            let Some(scheduled_at) = timer.take_due(now.wall) else {
                continue;
            };
            let job = timer.spec.job;
            if now.wall - scheduled_at > MISFIRE_GRACE {
                actions.push(Action::Missed { job, scheduled_at });
            } else {
                self.dispatch(job, Origin::Interval { scheduled_at }, now, &mut actions);
            }
        }
        actions
    }

    /// Manual collection shares the same lock as startup and interval runs.
    pub fn collect_now(&mut self, now: Clock) -> Vec<Action> {
        let mut actions = Vec::new();
        self.dispatch(Job::Collect, Origin::Manual, now, &mut actions);
        actions
    }

    /// Force one release track past its cooldown. Opt-out still takes precedence.
    pub fn force_update(&mut self, job: Job, now: Clock) -> Vec<Action> {
        let mut actions = Vec::new();
        if job.is_update() {
            self.dispatch(job, Origin::Manual, now, &mut actions);
        }
        actions
    }

    fn dispatch(&mut self, job: Job, origin: Origin, now: Clock, actions: &mut Vec<Action>) {
        if !self.running || !self.config.is_job_enabled(job) {
            return;
        }
        if job.is_update()
            && (!self.config.updates_enabled
                || (origin != Origin::Manual
                    && self.update_stamp(job).is_some_and(|s| !s.due(now.wall))))
        {
            return;
        }
        if job == Job::DbVacuum
            && self
                .last_vacuum
                .is_some_and(|last| now.wall.saturating_sub(last) < WEEK)
        {
            return;
        }
        if let Some(active) = self.active.get(&job) {
            // APScheduler suppresses two scheduled instances before the job
            // sees the lock. Manual and startup calls enter the lock check.
            if job == Job::Collect
                && !matches!(
                    (active.origin, origin),
                    (Origin::Interval { .. }, Origin::Interval { .. })
                )
            {
                self.health.skip();
                actions.push(Action::CollectionSkipped {
                    consecutive: self.health.consecutive_skips,
                });
            } else {
                actions.push(Action::Overlap(job));
            }
            return;
        }
        self.sequence += 1;
        let run = Run {
            job,
            origin,
            sequence: self.sequence,
        };
        self.active.insert(job, run);
        if job == Job::Collect {
            self.collection = CollectionState::WritingAttempt;
            actions.push(Action::BeginCollection(run));
        } else {
            actions.push(Action::Run(run));
        }
    }

    pub fn collection_started(&mut self, run: Run, now: Clock, saved: bool) -> Vec<Action> {
        if self.active.get(&Job::Collect) != Some(&run)
            || self.collection != CollectionState::WritingAttempt
        {
            return vec![];
        }
        if saved {
            self.collection = CollectionState::Running {
                deadline: now.monotonic.saturating_add(self.config.timeout()),
            };
            vec![Action::Run(run)]
        } else {
            self.collection = CollectionState::Idle;
            self.active.remove(&Job::Collect);
            self.health.alert = Some(CollectionAlert::CouldNotStart);
            vec![Action::Failed(run)]
        }
    }

    /// Required as soon as gather returns, before any fallible postprocessing.
    /// A run that fails before gather must not call it. A completed gather can
    /// be reported while cancellation of that same run is still in flight.
    pub fn collectors_ran(&mut self, run: Run) {
        if self.active.get(&Job::Collect) == Some(&run)
            && matches!(
                self.collection,
                CollectionState::Running { .. } | CollectionState::Cancelling
            )
        {
            self.health.collectors_ran_since_start = true;
        }
    }

    /// Late and duplicate replies cannot release a newer run's lock.
    pub fn finish(&mut self, run: Run, now: Clock, mut outcome: Outcome) -> Vec<Action> {
        if self.active.get(&run.job) != Some(&run) {
            return vec![];
        }
        if run.job == Job::Collect {
            match self.collection {
                CollectionState::WritingAttempt | CollectionState::Idle => return vec![],
                CollectionState::Cancelling => outcome = Outcome::TimedOut,
                CollectionState::Running { deadline } if now.monotonic >= deadline => {
                    outcome = Outcome::TimedOut
                }
                CollectionState::Running { .. } => {}
            }
            self.collection = CollectionState::Idle;
        }
        self.active.remove(&run.job);
        let mut actions = Vec::new();
        if run.job == Job::Collect {
            if self.health.finish(now, outcome) {
                actions.push(Action::SaveCollectionSuccess);
            }
        } else if run.job.is_update() && outcome != Outcome::Cancelled {
            let failed = outcome != Outcome::Success;
            let last_success = if failed {
                self.update_stamp(run.job)
                    .and_then(|stamp| stamp.last_success)
            } else {
                Some(now.wall)
            };
            self.updates.insert(
                run.job,
                UpdateStamp {
                    checked_at: now.wall,
                    failed,
                    last_success,
                },
            );
        } else if run.job == Job::DbVacuum && outcome == Outcome::Success {
            // The server rereads the durable stamp, so a failed write leaves
            // the next weekly tick eligible. Wait for `vacuum_saved`.
            self.pending_vacuum = Some(now.wall);
            actions.push(Action::SaveVacuumStamp(now.wall));
        } else if run.job == Job::PrivacyPurge && outcome == Outcome::Success {
            self.pending_privacy_purge = Some(now.wall);
            actions.push(Action::SavePrivacyPurgeStamp(now.wall));
        }
        // A normal release lookup failure is quiet. Other errors and missed
        // ticks are surfaced to the host's scheduler listener.
        if !run.job.is_update() && matches!(outcome, Outcome::Failed | Outcome::TimedOut) {
            actions.push(Action::Failed(run));
        }
        // Even a failed rate fetch returns from refresh. Cancellation aborts
        // the startup chain. Later rate ticks never trigger extra collections.
        if run.job == Job::ExchangeRates
            && run.origin == Origin::Startup
            && outcome != Outcome::Cancelled
        {
            self.dispatch(Job::Collect, Origin::Startup, now, &mut actions);
        }
        actions
    }

    /// Report the write result for `SaveVacuumStamp(at)`. A failure keeps the
    /// previous stamp. Reports for any other stamp are stale and ignored.
    pub fn vacuum_saved(&mut self, at: Duration, saved: bool) {
        if self.pending_vacuum != Some(at) {
            return;
        }
        self.pending_vacuum = None;
        if saved && self.last_vacuum.is_none_or(|last| last < at) {
            self.last_vacuum = Some(at);
        }
    }

    /// Report the write result for `SavePrivacyPurgeStamp(at)`.
    pub fn privacy_purge_saved(&mut self, at: Duration, saved: bool) {
        if self.pending_privacy_purge != Some(at) {
            return;
        }
        self.pending_privacy_purge = None;
        if saved && self.last_privacy_purge.is_none_or(|last| last < at) {
            self.last_privacy_purge = Some(at);
        }
    }

    /// Stop accepting work, invalidate outstanding handles and emit the ordered
    /// non-waiting shutdown plan. Closing IP checks precedes closing the DB.
    pub fn shutdown(&mut self, now: Clock) -> Vec<Action> {
        if !self.running {
            return vec![];
        }
        self.running = false;
        self.timers.clear();
        let mut actions = vec![Action::StopFleetListener, Action::StopScheduler];
        for run in self.active.values() {
            if run.job != Job::Collect || self.collection != CollectionState::Cancelling {
                actions.push(Action::Cancel(*run));
            }
        }
        if matches!(
            self.collection,
            CollectionState::Running { .. } | CollectionState::Cancelling
        ) {
            self.health.finish(now, Outcome::Cancelled);
        }
        self.collection = CollectionState::Idle;
        self.active.clear();
        actions.extend([
            Action::StopIpChecks,
            Action::CloseDatabase,
            Action::CloseCollectors,
        ]);
        actions
    }
}
