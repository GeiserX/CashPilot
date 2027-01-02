//! What the dashboard says about a Mysterium node when its health probe is read, unread or
//! read by a worker of another version.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{
    ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::windowed_signals::{probe_fingerprint, run_windowed_signals_at},
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};

const SLUG: &str = "mysterium";
const START: f64 = 1_781_524_800.0;
const HOUR: f64 = 3600.0;
const MONITORING: &str = "monitoring marks the node";
const SESSIONS: &str = "having moved no data";
const LOG: &str = "forward the UDP port range";
const UNREAD: &str = "has not been able to read";

type Answer = Result<Value, String>;

struct Worker {
    probes: Mutex<Answer>,
    logs: Mutex<Answer>,
}

impl WorkerCaller for Worker {
    fn get_json(
        &self,
        _worker_id: i64,
        path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let answer = if path == "/api/health-probes" {
            self.probes.lock().unwrap().clone()
        } else {
            self.logs.lock().unwrap().clone()
        };
        Box::pin(async move { answer })
    }

    fn restart_copy(&self, _: i64, _: String, _: i64, _: Option<i64>) -> WorkerRestartFuture {
        Box::pin(async { Err(500) })
    }
}

struct Node {
    _dir: tempfile::TempDir,
    jobs: ServerJobs,
    worker: Arc<Worker>,
    id: i64,
}

impl Node {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
        let settings = ServerSettings::read(&env).into_result().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let id = store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info)
                     VALUES ('attic-nas', 'http://192.168.50.100:8081', 'c1', 'online', '2026-06-15 12:00:00',
                             ?1, '[]', '{\"docker_available\":true}')",
                    [json!([{"slug": SLUG, "name": "cashpilot-mysterium", "status": "running",
                             "deployed_by": "worker", "instance": 1}])
                    .to_string()],
                )?;
                Ok::<i64, rusqlite::Error>(c.last_insert_rowid())
            })
            .unwrap();
        let jobs = ServerJobs::new(
            store,
            settings,
            HttpClient::default(),
            EndpointOverrides::new(),
        );
        let worker = Arc::new(Worker {
            probes: Mutex::new(Ok(json!({"probes": []}))),
            logs: Mutex::new(Ok(json!({"filtered": true, "logs": ""}))),
        });
        assert!(jobs.worker_caller.set(worker.clone()).is_ok());
        Self {
            _dir: dir,
            jobs,
            worker,
            id,
        }
    }

    /// The worker's row for this copy, with the definition the server has.
    fn row(&self, answer: Value) -> Value {
        let spec = &self.jobs.catalog.get(SLUG).unwrap().data()["docker"]["health_probe"];
        let mut row = json!({"slug": SLUG, "instance": 1, "definition": probe_fingerprint(spec)});
        row.as_object_mut()
            .unwrap()
            .extend(answer.as_object().unwrap().clone());
        row
    }

    /// One sweep, `hours` after the first, in which the worker gives this row.
    async fn sweep(&self, hours: f64, answer: Value) -> Vec<String> {
        let probes = json!({"probes": [self.row(answer)]});
        self.sweep_answer(hours, Ok(probes)).await
    }

    async fn sweep_answer(&self, hours: f64, answer: Answer) -> Vec<String> {
        *self.worker.probes.lock().unwrap() = answer;
        let at = START + hours * HOUR;
        assert_eq!(
            run_windowed_signals_at(&self.jobs, at).await,
            Outcome::Success
        );
        self.jobs.fleet.windowed_hints_for(SLUG, self.id, 1)
    }

    fn logs(&self, answer: Answer) {
        *self.worker.logs.lock().unwrap() = answer;
    }

    fn failing_logs(&self) {
        let line = "DBG event={Identity:0xabc Method:manual Success:false}";
        let logs = [line; 5].join("\n");
        self.logs(Ok(json!({"filtered": true, "logs": logs})));
    }
}

fn hits(hits: Value) -> Value {
    json!({"hits": hits, "unread": []})
}

fn timed_out() -> Value {
    json!({"error": "timed out"})
}

fn no_answer() -> Answer {
    Err("HTTP 504".into())
}

/// Each hint holds its part, in order, and there is no other hint.
#[track_caller]
fn assert_says(said: &[String], parts: &[&str]) {
    let ok = said.len() == parts.len()
        && said
            .iter()
            .zip(parts)
            .all(|(hint, part)| hint.contains(part));
    assert!(ok, "expected {parts:?}, got {said:?}");
}

#[tokio::test]
async fn both_checks_of_a_failing_node_show_and_a_healthy_node_says_nothing() {
    let node = Node::new();
    let said = node.sweep(0.0, hits(json!([0, 1]))).await;
    assert_says(&said, &[MONITORING, SESSIONS]);
    assert!(said.iter().all(|h| h.contains("attic-nas")), "{said:?}");
    assert_says(&node.sweep(0.5, hits(json!([]))).await, &[]);
}

#[tokio::test]
async fn an_unread_probe_keeps_the_last_verdict() {
    let node = Node::new();
    node.sweep(0.0, hits(json!([1]))).await;
    assert_says(&node.sweep_answer(0.5, no_answer()).await, &[SESSIONS]);
    assert_says(&node.sweep(1.0, timed_out()).await, &[SESSIONS]);
    assert_says(&node.sweep(1.5, hits(json!([]))).await, &[]);
}

#[tokio::test]
async fn a_day_unread_drops_the_verdict_and_names_the_unread_node() {
    let node = Node::new();
    node.sweep(0.0, hits(json!([1]))).await;
    assert_says(&node.sweep(23.0, timed_out()).await, &[SESSIONS]);
    // The day ends also when the worker itself does not answer.
    assert_says(&node.sweep_answer(24.0, no_answer()).await, &[]);
    let said = node.sweep(25.0, timed_out()).await;
    assert_says(&said, &[UNREAD]);
    for part in ["attic-nas", "timed out, for 25 hours", "look at its logs"] {
        assert!(said[0].contains(part), "{said:?}");
    }
    // A worker that does not answer at all says nothing about the node.
    assert_says(&node.sweep_answer(25.5, no_answer()).await, &[]);
}

#[tokio::test]
async fn a_node_unread_from_the_start_is_named_only_after_a_day() {
    let node = Node::new();
    assert_says(&node.sweep(0.0, timed_out()).await, &[]);
    assert_says(&node.sweep(23.0, timed_out()).await, &[]);
    assert_says(&node.sweep(24.0, timed_out()).await, &[UNREAD]);
}

#[tokio::test]
async fn one_unread_check_keeps_its_verdict_while_the_other_updates() {
    let node = Node::new();
    node.sweep(0.0, hits(json!([0, 1]))).await;
    let said = node.sweep(0.5, json!({"hits": [], "unread": [0]})).await;
    assert_says(&said, &[MONITORING]);
    let said = node.sweep(25.0, json!({"hits": [1], "unread": [0]})).await;
    assert_says(&said, &[SESSIONS, UNREAD]);
    assert!(said[1].contains("did not answer every read"), "{said:?}");
}

#[tokio::test]
async fn hits_that_name_no_check_are_ignored() {
    let node = Node::new();
    let said = node.sweep(0.0, hits(json!([5, -1, true, "0"]))).await;
    assert_says(&said, &[]);
}

#[tokio::test]
async fn an_old_worker_without_the_probe_keeps_its_log_signals() {
    let node = Node::new();
    let missing = || Err("HTTP 404".to_owned());
    assert_says(&node.sweep_answer(0.0, missing()).await, &[]);
    node.failing_logs();
    assert_says(&node.sweep_answer(0.5, missing()).await, &[LOG]);
    // Also after a day: nothing was ever read, so nothing is claimed.
    assert_says(&node.sweep_answer(30.0, missing()).await, &[LOG]);
}

#[tokio::test]
async fn a_failed_log_read_keeps_the_log_verdict_while_the_probe_updates() {
    let node = Node::new();
    node.failing_logs();
    assert_says(&node.sweep(0.0, hits(json!([]))).await, &[LOG]);
    node.logs(no_answer());
    assert_says(&node.sweep(0.5, hits(json!([1]))).await, &[LOG, SESSIONS]);
    assert_says(&node.sweep(1.0, hits(json!([]))).await, &[LOG]);
}

#[tokio::test]
async fn hits_read_with_another_definition_are_no_verdict() {
    let node = Node::new();
    node.sweep(0.0, hits(json!([1]))).await;
    for other in [
        json!({"hits": [], "unread": [], "definition": "another"}),
        json!({"hits": [0, 1], "unread": [], "definition": "another"}),
        json!({"hits": [0], "unread": [], "definition": null}),
    ] {
        assert_says(&node.sweep(0.5, other.clone()).await, &[SESSIONS]);
    }

    let other = json!({"hits": [], "unread": [], "definition": "another"});
    let said = node.sweep(25.0, other).await;
    assert_says(&said, &["another version of CashPilot"]);
    assert!(
        said[0].contains("Update CashPilotClub on attic-nas"),
        "{said:?}"
    );
    assert!(
        !said[0].contains("look at its logs"),
        "the node is fine: {said:?}"
    );
}

#[tokio::test]
async fn a_verdict_kept_from_an_older_catalogue_is_dropped() {
    for answer in [
        Ok(json!({"probes": null})),
        no_answer(),
        Ok(json!({"probes": []})),
    ] {
        let node = Node::new();
        node.failing_logs();
        assert_says(&node.sweep(0.0, hits(json!([1]))).await, &[LOG, SESSIONS]);
        // The catalogue changed since: index 1 may now name another check.
        for (definition, _) in node
            .jobs
            .fleet
            .inner
            .lock()
            .unwrap()
            .probe_state
            .values_mut()
        {
            *definition = "older".into();
        }
        assert_says(&node.sweep_answer(0.5, answer).await, &[LOG]);
    }
}
