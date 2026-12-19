//! Drive the serial stamp writer through a shutdown and a fresh owner.
//! The tiny synchronous SQLite calls here are for this single-threaded fixture only.
use std::{
    future::pending,
    path::{Path, PathBuf},
    time::Duration,
};

use cashpilot_notification_store::Store;
use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::{Action, Clock, CollectionAlert, Config, Job, Outcome, Restored, Run};
use cashpilot_scheduler_runtime::{Failed, Jobs, Stamp, Stamps, Step, driver};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use chrono::DateTime;
use rusqlite::Connection;
use tokio::sync::mpsc;
use tokio::time::timeout;

const WALL: Duration = Duration::from_secs(1_700_000_000);
const LIMIT: Duration = Duration::from_secs(1);

fn clock() -> Clock {
    Clock {
        wall: WALL,
        monotonic: Duration::ZERO,
    }
}

fn with_store<T>(path: &Path, read: impl FnOnce(&Store<'_>) -> T) -> T {
    let mut db = Connection::open(path).unwrap();
    let masks = DeviceMasks::from_catalog([], None);
    let store = Store::new(&mut db, &masks).unwrap();
    read(&store)
}

struct Database {
    path: PathBuf,
    saved: mpsc::UnboundedSender<bool>,
}

impl Stamps for Database {
    async fn restore(&self) -> Restored {
        Restored {
            last_collection_attempt: with_store(&self.path, |s| {
                s.last_collection_attempt().unwrap()
            }),
            last_vacuum_at: Some(WALL),
            ..Restored::default()
        }
    }

    async fn save(&self, stamp: Stamp) -> Result<(), Failed> {
        let success = match stamp {
            Stamp::Attempt(_) => false,
            Stamp::Success => true,
            Stamp::Vacuum(_) => panic!("vacuum stamp is current"),
            Stamp::PrivacyPurge(_) => panic!("privacy purge is not scheduled"),
        };
        with_store(&self.path, |s| s.record_collection_attempt(success)).map_err(|_| Failed)?;
        self.saved.send(success).unwrap();
        Ok(())
    }
}

struct Cycle {
    first: bool,
    collecting: mpsc::UnboundedSender<()>,
}

impl Jobs for Cycle {
    async fn step(&self, _: Step) -> Result<(), Failed> {
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        if run.job == Job::ExchangeRates {
            // Prevent a second automatic collection before inspecting the restored bell.
            return Outcome::Cancelled;
        }
        if run.job == Job::Collect {
            self.collecting.send(()).unwrap();
            if self.first {
                return pending().await;
            }
            return Outcome::Collection {
                configured: 1,
                platforms_ok: 1,
            };
        }
        Outcome::Success
    }
}

#[tokio::test(start_paused = true)]
async fn interrupted_collection_survives_reopen_until_a_successful_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scheduler.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let bell = || {
        with_store(&path, |s| {
            let now = DateTime::from_timestamp(WALL.as_secs() as i64, 0).unwrap();
            s.bell(false, now, 0, 60).unwrap()
        })
    };
    assert!(!bell().collected);
    for first in [true, false] {
        let (saved, mut writes) = mpsc::unbounded_channel();
        let (collecting, mut runs) = mpsc::unbounded_channel();
        let (handle, owner) = driver(
            Config::default(),
            Cycle { first, collecting },
            Database {
                path: path.clone(),
                saved,
            },
            clock,
        );
        let task = tokio::spawn(owner);
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(
            snapshot.health.alert,
            (!first).then_some(CollectionAlert::Failed)
        );
        assert!(matches!(
            handle.collect_now().await,
            Ok(Some(Action::BeginCollection(_)))
        ));
        assert_eq!(timeout(LIMIT, runs.recv()).await.unwrap(), Some(()));
        assert_eq!(timeout(LIMIT, writes.recv()).await.unwrap(), Some(false));
        if !first {
            assert_eq!(timeout(LIMIT, writes.recv()).await.unwrap(), Some(true));
        }
        handle.shutdown();
        let report = timeout(LIMIT, task).await.unwrap().unwrap();
        assert_eq!(report.failed_writes, 0);
        assert!(report.failed_steps.is_empty());
        assert_eq!(writes.recv().await, None);
        let restored = bell();
        assert!(restored.collected);
        assert_eq!(
            restored.alerts.iter().any(|e| e.platform == "collection"),
            first
        );
    }
}
