//! A Mysterium node whose sessions never connect directly says so on the dashboard.
//!
//! Every session tries the forwarded UDP range first ("Method:manual") and falls back to hole
//! punching, which many buyers cannot use. The node writes thousands of lines an hour, so the
//! worker filters six hours of its log and the server judges what comes back.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use cashpilot_catalog::Catalog;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::{
    ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::windowed_signals::{is_windowed, run_windowed_signals_at, window_filter, windowed_hit},
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use regex::Regex;
use rusqlite::params;
use serde_json::{Value, json};

const FAILED: &str = "2026-10-29T10:00:00Z DBG event={Identity:0xabc Method:manual Success:false}";
const PUNCHED: &str =
    "2026-10-29T10:00:01Z DBG event={Identity:0xabc Method:holepunching Success:true}";
const DIRECT: &str = "2026-10-29T12:00:00Z DBG event={Identity:0xabc Method:manual Success:true}";

type Query = Vec<(String, String)>;

/// A worker that answers every log read with `logs`, and has no health probe to offer.
struct Worker {
    logs: Mutex<Result<Value, String>>,
    asked: Mutex<Vec<(String, Query)>>,
}

impl WorkerCaller for Worker {
    fn get_json(&self, _: i64, path: String, query: Query, _: Duration) -> WorkerJsonFuture {
        if path == "/api/health-probes" {
            return Box::pin(async { Err("no probes here".to_owned()) });
        }
        self.asked.lock().unwrap().push((path, query));
        let answer = self.logs.lock().unwrap().clone();
        Box::pin(async move { answer })
    }

    fn restart_copy(&self, _: i64, _: String, _: i64, _: Option<i64>) -> WorkerRestartFuture {
        Box::pin(async { Ok(()) })
    }
}

/// One server with one worker that runs one Mysterium node.
struct Node {
    _dir: tempfile::TempDir,
    store: ServerStore,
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
        let jobs = ServerJobs::new(
            store.clone(),
            settings,
            HttpClient::default(),
            EndpointOverrides::new(),
        );
        let worker = Arc::new(Worker {
            logs: Mutex::new(Err("not set".to_owned())),
            asked: Mutex::default(),
        });
        assert!(jobs.worker_caller.set(worker.clone()).is_ok());
        let id = store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (client_id, name, url, status, containers, apps, system_info, last_heartbeat)
                     VALUES ('cid-nas', 'nas', '', 'online', '[]', '[]', '{\"docker_available\":true}', '2026-12-23 12:00:00')",
                    [],
                )?;
                Ok::<_, rusqlite::Error>(c.last_insert_rowid())
            })
            .unwrap();
        let node = Self {
            _dir: dir,
            store,
            jobs,
            worker,
            id,
        };
        node.runs("running");
        node.at("http://192.168.50.100:8081");
        node.deployed_with(json!({"UDP_PORTS": "56000:56100"}));
        node
    }

    fn update(&self, column: &str, value: &str) {
        let sql = format!("UPDATE workers SET {column} = ?1 WHERE id = ?2");
        let changed = self
            .store
            .with_connection(|c| c.execute(&sql, params![value, self.id]))
            .unwrap();
        assert_eq!(changed, 1);
    }

    fn runs(&self, status: &str) {
        let containers = json!([{
            "slug": "mysterium", "name": "cashpilot-mysterium", "status": status,
            "deployed_by": "worker", "instance": 1
        }]);
        self.update("containers", &containers.to_string());
    }

    fn at(&self, url: &str) {
        self.update("url", url);
    }

    fn deployed_with(&self, env: Value) {
        let spec = json!({"env": env}).to_string();
        let sealed = self.store.fernet().encrypt_value(&spec).unwrap();
        self.store
            .with_connection(|c| {
                c.execute(
                    "INSERT OR REPLACE INTO deployment_specs (slug, worker_id, spec_encrypted)
                     VALUES ('mysterium', ?1, ?2)",
                    params![self.id, sealed],
                )
            })
            .unwrap();
    }

    /// The hints after a sweep in which the worker sends back `logs`.
    async fn sweep(&self, logs: &str) -> Vec<String> {
        self.sweep_with(Ok(json!({"logs": logs, "filtered": true})))
            .await
    }

    async fn sweep_with(&self, answer: Result<Value, String>) -> Vec<String> {
        *self.worker.logs.lock().unwrap() = answer;
        let ran = run_windowed_signals_at(&self.jobs, 1_798_027_200.0).await;
        assert_eq!(ran, Outcome::Success);
        self.jobs.fleet.windowed_hints_for("mysterium", self.id, 1)
    }
}

fn sessions(failed: usize) -> String {
    vec![format!("{FAILED}\n{PUNCHED}"); failed].join("\n")
}

fn signal(catalog: &Catalog) -> Value {
    catalog.get("mysterium").unwrap().data()["docker"]["health_signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| is_windowed(s))
        .unwrap()
        .clone()
}

#[tokio::test]
async fn only_failed_direct_connections_raise_the_hint_with_the_rule_to_create() {
    let node = Node::new();
    let hints = node.sweep(&sessions(5)).await;
    assert_eq!(hints.len(), 1, "{hints:?}");
    assert!(
        hints[0].contains("forward the UDP port range 56000:56100"),
        "{hints:?}"
    );
    assert!(hints[0].contains("to 192.168.50.100"), "{hints:?}");
    assert!(!hints[0].contains("redeploy"), "{hints:?}");

    // The worker is asked for six hours, and for the two lines that matter only.
    let (path, query) = node.worker.asked.lock().unwrap()[0].clone();
    assert_eq!(path, "/api/containers/mysterium/logs");
    let value = |name: &str| query.iter().find(|(k, _)| k == name).unwrap().1.clone();
    assert_eq!(value("since_hours"), "6");
    let filter = Regex::new(&value("match")).unwrap();
    assert!(filter.is_match(FAILED) && filter.is_match(DIRECT));
    assert!(!filter.is_match(PUNCHED));

    // A few failures are not a pattern yet, and a node without sessions stays quiet.
    assert!(node.sweep(&sessions(4)).await.is_empty());
    assert!(node.sweep("").await.is_empty());
}

#[tokio::test]
async fn the_hint_names_what_this_copy_was_deployed_with() {
    let node = Node::new();
    node.deployed_with(json!({"UDP_PORTS": "41000:41050"}));
    let hints = node.sweep(&sessions(5)).await;
    assert!(
        hints[0].contains("forward the UDP port range 41000:41050"),
        "{hints:?}"
    );

    // A name, or the worker's own address on a Docker bridge, is nothing to forward to.
    for url in ["http://nas.example.ts.net:8081", "http://172.18.0.5:8081"] {
        node.at(url);
        let hints = node.sweep(&sessions(5)).await;
        assert!(
            hints[0].contains("to this machine's LAN address"),
            "{url}: {hints:?}"
        );
    }

    // Without the setting the node does not use the range, so forwarding alone changes nothing.
    node.deployed_with(json!({"UI_ADDRESS": "127.0.0.1"}));
    let hints = node.sweep(&sessions(5)).await;
    assert!(
        hints[0].starts_with("This copy was deployed before CashPilotClub set these values"),
        "{hints:?}"
    );
    assert!(
        hints[0].contains("redeploy it from the dashboard first"),
        "{hints:?}"
    );
}

#[tokio::test]
async fn the_hint_stays_through_a_failed_read_and_ends_with_the_problem() {
    let node = Node::new();
    let raised = node.sweep(&sessions(5)).await;
    assert_eq!(raised.len(), 1);
    let unread = node.sweep_with(Err("worker unreachable".to_owned())).await;
    assert_eq!(
        unread, raised,
        "a short outage must not clear a real problem"
    );

    let connected = format!("{}\n{DIRECT}\n{FAILED}", sessions(5));
    assert!(node.sweep(&connected).await.is_empty());

    assert_eq!(node.sweep(&sessions(5)).await.len(), 1);
    let asked = node.worker.asked.lock().unwrap().len();
    node.runs("exited");
    assert!(node.sweep(&sessions(5)).await.is_empty());
    assert_eq!(
        node.worker.asked.lock().unwrap().len(),
        asked,
        "a stopped node is not read"
    );
}

#[tokio::test]
async fn a_signal_needs_its_pattern_often_enough_and_never_its_exception() {
    let node = Node::new();
    let mysterium = signal(&node.jobs.catalog);
    assert!(windowed_hit(&sessions(5), &mysterium));

    for (lines, extra, wanted) in [
        ("bad\nbad", json!({"min_matches": 3}), false),
        ("bad\nbad\nbad", json!({"min_matches": 3}), true),
        ("x BAD y", json!({}), true),
        ("bad\ngood", json!({}), false),
        ("", json!({}), false),
        ("fine", json!({}), false),
        // A broken exception cannot be ruled out, so the signal says nothing.
        ("bad", json!({"unless": "("}), false),
        ("bad", json!({"pattern": "("}), false),
        ("bad", json!({"pattern": ""}), false),
    ] {
        let mut signal = json!({"pattern": "bad", "unless": "good", "window_hours": 1});
        for (key, value) in extra.as_object().unwrap() {
            signal[key] = value.clone();
        }
        assert_eq!(windowed_hit(lines, &signal), wanted, "{lines:?} {signal}");
    }

    let filter = window_filter(&json!({"pattern": "a|b", "unless": "c"}));
    let filter = Regex::new(&filter).unwrap();
    for (line, sent) in [("xBx", true), ("C", true), ("d", false)] {
        assert_eq!(filter.is_match(line), sent, "{line}");
    }

    for (hours, windowed) in [
        (json!(6), true),
        (json!("6"), true),
        (json!(0), false),
        (json!(-1), false),
        (json!("x"), false),
        (Value::Null, false),
    ] {
        assert_eq!(
            is_windowed(&json!({"window_hours": hours})),
            windowed,
            "{hours}"
        );
    }
}
