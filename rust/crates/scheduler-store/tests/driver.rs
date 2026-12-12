//! The driver runs on a single Tokio thread. All fixture SQL and blocking
//! worker joins happen outside block_on.
use cashpilot_notification_store::Store;
use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::{Action, Clock, CollectionAlert, Config, Job, Outcome, Run};
use cashpilot_scheduler_runtime::{Failed, Handle, Jobs, Snapshot, Step, driver};
use cashpilot_scheduler_store::start;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::sync::Notify;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
struct Cycle {
    started: Arc<Notify>,
    finish: Arc<Notify>,
}

impl Jobs for Cycle {
    async fn step(&self, _: Step) -> Result<(), Failed> {
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        match run.job {
            // Suppress the automatic startup collection.
            Job::ExchangeRates => Outcome::Cancelled,
            Job::Collect => {
                self.started.notify_one();
                self.finish.notified().await;
                Outcome::Collection {
                    configured: 1,
                    platforms_ok: 1,
                }
            }
            _ => Outcome::Success,
        }
    }
}

async fn settle(handle: &Handle) -> Snapshot {
    timeout(LIMIT, async {
        loop {
            let view = handle.snapshot().await.unwrap();
            if view.pending_writes == 0 && !view.active.contains_key(&Job::Collect) {
                return view;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

fn attempt(db: &mut Connection) -> Option<bool> {
    Store::new(db, &DeviceMasks::from_catalog([], None))
        .unwrap()
        .last_collection_attempt()
        .unwrap()
}

#[test]
fn failed_attempt_blocks_dispatch_and_failed_success_survives_until_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut inspection = Connection::open(&path).unwrap();
    inspection
        .execute_batch(
            "INSERT INTO collection_status(id,succeeded) VALUES (1,1);
         CREATE TRIGGER refuse_attempt BEFORE INSERT ON collection_status
         WHEN NEW.succeeded=0 BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let rt = Builder::new_current_thread().enable_time().build().unwrap();
    for first in [true, false] {
        let (stamps, worker) = start(Connection::open(&path).unwrap()).unwrap();
        let jobs = Cycle::default();
        let (handle, owner) = driver(Config::default(), jobs.clone(), stamps, Clock::default);
        let task = rt.spawn(owner);
        let view = rt.block_on(handle.snapshot()).unwrap();
        assert_eq!(
            view.health.alert,
            (!first).then_some(CollectionAlert::Failed)
        );
        if first {
            assert!(matches!(
                rt.block_on(handle.collect_now()),
                Ok(Some(Action::BeginCollection(_)))
            ));
            let view = rt.block_on(settle(&handle));
            assert_eq!(view.failed_writes, 1);
            assert_eq!(view.health.alert, Some(CollectionAlert::CouldNotStart));
            assert_eq!(attempt(&mut inspection), Some(true));
            inspection
                .execute_batch(
                    "DROP TRIGGER refuse_attempt;
                 CREATE TRIGGER refuse_success BEFORE INSERT ON collection_status
                 WHEN NEW.succeeded=1 BEGIN SELECT RAISE(ABORT,'fixture'); END;",
                )
                .unwrap();
        } else {
            inspection
                .execute_batch("DROP TRIGGER refuse_success")
                .unwrap();
        }
        rt.block_on(async {
            assert!(matches!(
                handle.collect_now().await,
                Ok(Some(Action::BeginCollection(_)))
            ));
            timeout(LIMIT, jobs.started.notified()).await.unwrap();
        });
        // An independent reader sees the committed false before the job can finish.
        assert_eq!(attempt(&mut inspection), Some(false));
        jobs.finish.notify_one();
        let view = rt.block_on(settle(&handle));
        assert_eq!(view.health.alert, None);
        assert_eq!(view.health.last_success_wall, Some(Duration::ZERO));
        handle.shutdown();
        let report = rt.block_on(async { timeout(LIMIT, task).await.unwrap().unwrap() });
        worker.shutdown().unwrap();
        assert!(report.failed_steps.is_empty());
        assert_eq!(report.failed_writes, if first { 2 } else { 0 });
        assert_eq!(attempt(&mut inspection), Some(!first));
    }
}
