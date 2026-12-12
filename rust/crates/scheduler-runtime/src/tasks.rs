use super::{Command, Failed, Gather, IO_LIMIT, Jobs, Stamp, Stamps};
use cashpilot_scheduler::{Action, Job, Outcome, Run};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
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
                    let gather = Gather {
                        run,
                        commands: self.commands.clone(),
                    };
                    self.running
                        .spawn(async move { jobs.collect(run, gather).await })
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

    pub fn completed(&mut self, result: Result<(Id, Outcome), JoinError>) -> (Run, Outcome) {
        let (id, outcome) = match result {
            Ok(pair) => pair,
            Err(error) if error.is_cancelled() => (error.id(), Outcome::Cancelled),
            Err(error) => (error.id(), Outcome::Failed),
        };
        let (run, _) = self.handles.remove(&id).expect("tracked run");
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

    pub fn written(&mut self, result: Result<Result<(), Failed>, JoinError>) -> (Stamp, bool) {
        let saved = matches!(result, Ok(Ok(())));
        if !saved {
            self.failed_writes = self.failed_writes.saturating_add(1);
        }
        let stamp = self.writes.pop_front().expect("tracked write");
        self.write_front();
        (stamp, saved)
    }

    pub async fn drain(&mut self) {
        self.running.abort_all();
        self.writer.abort_all();
        while self.running.join_next().await.is_some() {}
        while self.writer.join_next().await.is_some() {}
        self.handles.clear();
        self.writes.clear();
    }
}
