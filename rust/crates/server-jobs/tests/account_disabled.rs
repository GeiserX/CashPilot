//! When an account counts as disabled by its provider, and what ends that.

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{
    ServerJobs, jobs::health_check::run_health_check_at, startup::warm_collector_alerts,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};

const SLUG: &str = "honeygain";

/// A time of the test day. The checks run at 12:00.
fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, hour, minute, 0).unwrap()
}

/// A stopped copy whose log ends on the provider's refusal.
fn refused(time: Option<DateTime<Utc>>) -> Value {
    let mut row = json!({"slug": SLUG, "name": "cashpilot-honeygain", "status": "exited",
                         "deployed_by": "worker", "instance": 1, "fatal": "account_disabled"});
    if let Some(time) = time {
        row["fatal_at"] = json!(time.to_rfc3339());
    }
    row
}

fn up() -> Value {
    json!({"slug": SLUG, "name": "cashpilot-honeygain", "status": "running",
           "deployed_by": "worker", "instance": 1})
}

/// A copy that is down for hours for a reason of its own.
fn down() -> Value {
    json!({"slug": SLUG, "name": "cashpilot-honeygain", "status": "exited", "deployed_by": "worker",
           "instance": 1, "finished_at": at(6, 0).to_rfc3339(), "exit_code": 1})
}

struct Fleet {
    dir: tempfile::TempDir,
    store: ServerStore,
    jobs: ServerJobs,
}

fn jobs(dir: &tempfile::TempDir, store: &ServerStore) -> ServerJobs {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    )
}

impl Fleet {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        for name in ["alpha", "bravo"] {
            store
                .with_connection(|c| {
                    c.execute(
                        "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
                         VALUES (?1, '', ?1, 'offline', '2026-06-15 12:00:00', '[]', '[]',
                                 '{\"docker_available\":true,\"containers_listed\":true}')",
                        [name],
                    )
                })
                .unwrap();
        }
        let jobs = jobs(&dir, &store);
        Self { dir, store, jobs }
    }

    fn sql(&self, statement: &str) {
        self.store
            .with_connection(|c| c.execute_batch(statement))
            .unwrap();
    }

    /// One check. A box without a row is offline.
    async fn check(&self, alpha: Option<Value>, bravo: Option<Value>) {
        for (name, row) in [("alpha", alpha), ("bravo", bravo)] {
            let status = if row.is_some() { "online" } else { "offline" };
            let rows = json!(row.into_iter().collect::<Vec<_>>()).to_string();
            self.store
                .with_connection(|c| {
                    c.execute(
                        "UPDATE workers SET status = ?1, containers = ?2 WHERE name = ?3",
                        params![status, rows, name],
                    )
                })
                .unwrap();
        }
        let outcome = run_health_check_at(&self.jobs, at(12, 0)).await;
        assert_eq!(outcome, Outcome::Success);
    }

    /// The collector read a balance then, and saved the time.
    fn balance_read(&self, time: DateTime<Utc>) {
        self.jobs.fleet.record_balance_read(SLUG, time);
        self.store
            .set_config(&format!("_balance_read_at:{SLUG}"), &time.to_rfc3339())
            .unwrap();
    }

    /// Whether the last collection reads this service's balance.
    fn collected(&self, ok: bool) {
        let read = ok.then(|| SLUG.to_owned());
        self.jobs.fleet.record_collected_ok(read);
    }

    fn restart(&mut self) {
        self.jobs = jobs(&self.dir, &self.store);
        warm_collector_alerts(&self.jobs);
    }

    fn disabled(&self) -> bool {
        let state = self.jobs.fleet.inner.lock().unwrap();
        state.account_disabled.contains_key(SLUG)
    }

    fn rows(&self, kind: &str) -> usize {
        self.store.list_alerts_by_kind(kind, 10).unwrap().len()
    }

    /// The state in memory and the stored alert agree.
    #[track_caller]
    fn assert_disabled(&self, expected: bool, why: &str) {
        assert_eq!(self.disabled(), expected, "{why}");
        let rows = self.rows("account_disabled");
        assert_eq!(rows, usize::from(expected), "the stored alert: {why}");
    }
}

#[tokio::test]
async fn only_a_refusal_after_the_last_balance_read_counts() {
    for restart in [false, true] {
        let mut fleet = Fleet::new();
        fleet.balance_read(at(9, 0));
        if restart {
            fleet.restart();
        }
        fleet.check(Some(refused(Some(at(8, 0)))), None).await;
        fleet.assert_disabled(false, "the balance was read after it");
        fleet.check(Some(refused(Some(at(9, 0)))), None).await;
        fleet.assert_disabled(false, "read at the same moment");
        fleet.check(Some(refused(Some(at(10, 0)))), None).await;
        fleet.assert_disabled(true, "refused after the read");
    }
}

#[tokio::test]
async fn an_old_refusal_stays_over_across_a_failed_collection_and_a_restart() {
    let mut fleet = Fleet::new();
    let stopped = || Some(refused(Some(at(8, 0))));
    fleet.check(stopped(), stopped()).await;
    fleet.assert_disabled(true, "no balance was ever read");

    fleet.balance_read(at(9, 0));
    fleet.collected(true);
    fleet.check(stopped(), stopped()).await;
    fleet.assert_disabled(false, "the account is back");

    fleet.collected(false);
    fleet.check(stopped(), stopped()).await;
    fleet.assert_disabled(false, "a collection that fails says nothing new");
    fleet.restart();
    fleet.check(stopped(), stopped()).await;
    fleet.assert_disabled(false, "the read is known after a restart");
}

#[tokio::test]
async fn a_healthy_box_does_not_clear_the_refusal_of_another() {
    let fleet = Fleet::new();
    fleet.balance_read(at(9, 0));
    fleet.check(Some(refused(Some(at(10, 0)))), None).await;
    fleet.check(None, Some(up())).await;
    fleet.assert_disabled(true, "alpha is offline, not recovered");
    fleet.check(Some(refused(Some(at(8, 0)))), None).await;
    fleet.assert_disabled(
        true,
        "a late report of alpha does not replace its newer one",
    );
    fleet.check(None, Some(refused(Some(at(8, 0))))).await;
    fleet.assert_disabled(true, "an older refusal does not replace it");
    fleet.check(None, None).await;
    fleet.assert_disabled(true, "no box reports");

    let mut foreign = up();
    foreign["deployed_by"] = json!("external");
    fleet.check(Some(foreign), None).await;
    fleet.assert_disabled(true, "a container of someone else proves nothing");

    fleet.check(Some(up()), None).await;
    fleet.assert_disabled(false, "alpha stayed up");
}

#[tokio::test]
async fn a_restart_keeps_the_latest_refusal_of_each_box() {
    let mut fleet = Fleet::new();
    fleet.balance_read(at(9, 0));
    fleet.check(Some(refused(Some(at(10, 0)))), None).await;
    fleet.restart();
    fleet.check(None, Some(refused(Some(at(8, 0))))).await;
    fleet.assert_disabled(true, "alpha refused after the read");
    fleet.check(Some(up()), Some(up())).await;
    fleet.assert_disabled(false, "both are up");
}

#[tokio::test]
async fn a_known_old_refusal_replaces_one_without_a_time_after_a_restart() {
    let mut fleet = Fleet::new();
    fleet.check(Some(refused(None)), None).await;
    fleet.assert_disabled(true, "refused, and no balance was read");
    fleet.balance_read(at(9, 0));
    fleet.restart();
    fleet.check(Some(refused(Some(at(8, 0)))), None).await;
    fleet.assert_disabled(false, "the balance was read after it");
}

#[tokio::test]
async fn a_refusal_time_that_was_not_saved_is_saved_by_the_next_check() {
    let mut fleet = Fleet::new();
    fleet.balance_read(at(9, 0));
    fleet.check(Some(refused(Some(at(10, 0)))), None).await;
    let later = || Some(refused(Some(at(11, 0))));
    fleet.sql(
        "CREATE TRIGGER locked BEFORE UPDATE ON alerts BEGIN SELECT RAISE(ABORT, 'locked'); END;",
    );
    fleet.check(later(), None).await;
    fleet.sql("DROP TRIGGER locked;");
    fleet.check(later(), None).await;

    // The balance of 10:30 is older than the refusal that could not be saved at first.
    fleet.balance_read(at(10, 30));
    fleet.restart();
    fleet.check(None, Some(up())).await;
    fleet.assert_disabled(true, "the refusal of 11:00 was saved");
}

#[tokio::test]
async fn a_clear_that_fails_is_tried_again_and_only_one_alert_shows_meanwhile() {
    let fleet = Fleet::new();
    fleet.check(Some(refused(Some(at(10, 0)))), None).await;
    fleet.sql(
        "CREATE TRIGGER locked BEFORE DELETE ON alerts BEGIN SELECT RAISE(ABORT, 'locked'); END;",
    );
    fleet.check(Some(down()), None).await;
    fleet.assert_disabled(true, "the row is still there");
    assert_eq!(fleet.rows("container"), 0, "one alert for one cause");

    fleet.sql("DROP TRIGGER locked;");
    fleet.check(Some(down()), None).await;
    fleet.assert_disabled(false, "the next check clears it");
    assert_eq!(fleet.rows("container"), 1, "now the stopped copy shows");
}

#[tokio::test]
async fn a_disabled_alert_that_cannot_be_saved_keeps_the_stopped_alert() {
    let fleet = Fleet::new();
    fleet.check(Some(down()), None).await;
    assert_eq!(fleet.rows("container"), 1);
    fleet.sql(
        "CREATE TRIGGER locked BEFORE INSERT ON alerts WHEN NEW.kind = 'account_disabled'
         BEGIN SELECT RAISE(ABORT, 'locked'); END;",
    );
    let bravo = || Some(refused(Some(at(10, 0))));
    fleet.check(Some(down()), bravo()).await;
    fleet.assert_disabled(false, "nothing was saved");
    assert_eq!(fleet.rows("container"), 1, "the owner still sees an alert");

    fleet.sql("DROP TRIGGER locked;");
    fleet.check(Some(down()), bravo()).await;
    fleet.assert_disabled(true, "the next check saves it");
    assert_eq!(fleet.rows("container"), 0);
}

#[tokio::test]
async fn a_restart_drops_a_collector_refusal_older_than_the_saved_balance() {
    for (refusal, stays) in [(at(8, 0), false), (at(10, 0), true)] {
        let mut fleet = Fleet::new();
        let health = &fleet.jobs.fleet;
        health.set_collector_says_disabled(SLUG, Some(refusal));
        fleet.check(None, None).await;
        fleet.assert_disabled(true, "the collector said so");
        fleet.balance_read(at(9, 0));
        fleet.restart();
        assert_eq!(fleet.disabled(), stays, "refused at {refusal}");

        fleet.sql(
            "CREATE TRIGGER locked BEFORE DELETE ON alerts BEGIN SELECT RAISE(ABORT, 'locked'); END;",
        );
        fleet.check(None, None).await;
        assert_eq!(fleet.rows("account_disabled"), 1, "nothing can be deleted");
        fleet.sql("DROP TRIGGER locked;");
        fleet.check(None, None).await;
        fleet.assert_disabled(stays, "after the next check");
    }
}

#[tokio::test]
async fn a_restart_keeps_a_newer_log_refusal_beside_an_old_collector_one() {
    let mut fleet = Fleet::new();
    let health = &fleet.jobs.fleet;
    health.set_collector_says_disabled(SLUG, Some(at(9, 0)));
    fleet.check(Some(refused(Some(at(9, 31)))), None).await;
    let source = |fleet: &Fleet| {
        let mut rows = fleet.store.list_alerts_by_kind("account_disabled", 10);
        rows.as_mut().unwrap().remove(0).category
    };
    assert_eq!(source(&fleet).as_deref(), Some("collector"));

    fleet.balance_read(at(9, 30));
    fleet.restart();
    fleet.check(None, Some(up())).await;
    fleet.assert_disabled(true, "the log refused after the read");
    assert_eq!(source(&fleet).as_deref(), Some("log"));
    fleet.check(Some(up()), None).await;
    fleet.assert_disabled(false, "the refusing copy is up");
}

#[tokio::test]
async fn an_alert_of_an_older_release_survives_a_check_without_reports() {
    let mut fleet = Fleet::new();
    fleet.sql(
        "INSERT INTO alerts (kind, subject, message, created_at)
         VALUES ('account_disabled', 'honeygain', 'Honeygain has disabled this account.',
                 '2026-06-15 10:00:00');",
    );
    fleet.restart();
    fleet.check(None, None).await;
    fleet.assert_disabled(true, "nothing says that it is over");
}
