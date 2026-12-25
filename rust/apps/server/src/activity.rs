//! The per-server Activity round is deliberately independent of sample retention:
//! an empty or duplicate window still reports the state of the worker's probes.
use crate::pycompat::{Errors, internal_server_error, query_int};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use cashpilot_activity_api::{Period, Records};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct RoundsState {
    last: BTreeMap<i64, Value>,
    generation: BTreeMap<i64, u64>,
}

#[derive(Clone)]
pub struct Rounds {
    state: Arc<Mutex<RoundsState>>,
    fixed_now: Option<DateTime<Utc>>,
}
impl Rounds {
    pub fn new(fixed_now: Option<DateTime<Utc>>) -> Self {
        Self {
            fixed_now,
            state: Default::default(),
        }
    }
    /// Runs in its own task, so a client that disconnects cannot skip the second half.
    pub(crate) async fn purge<T, E>(
        &self,
        wid: i64,
        always_clear: bool,
        delete: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        let rounds = self.clone();
        let purge = async move { rounds.purge_inner(wid, always_clear, delete).await };
        match crate::detached::spawn(purge).await {
            Ok(res) => res,
            Err(err) => std::panic::resume_unwind(err.into_panic()),
        }
    }
    /// `generation` moves on before the delete starts. `receive` compares it inside its
    /// own write transaction, so a round read before the delete never lands after it.
    async fn purge_inner<T, E>(
        &self,
        wid: i64,
        always_clear: bool,
        delete: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let generation = state.generation.entry(wid).or_insert(0);
            *generation = generation.wrapping_add(1);
            if always_clear {
                state.last.remove(&wid);
            }
        }
        let res = match tokio::task::spawn_blocking(delete).await {
            Ok(res) => res,
            Err(err) => std::panic::resume_unwind(err.into_panic()),
        };
        if always_clear || res.is_ok() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let generation = state.generation.entry(wid).or_insert(0);
            *generation = generation.wrapping_add(1);
            state.last.remove(&wid);
        }
        res
    }
    fn generation(&self, wid: i64) -> u64 {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation.get(&wid).copied().unwrap_or(0)
    }
    fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(Utc::now).timestamp()
    }

    pub(crate) fn now_f64(&self) -> f64 {
        let dt = self.fixed_now.unwrap_or_else(Utc::now);
        dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1_000_000_000.0
    }

    pub(crate) fn receive(
        &self,
        store: &Arc<ServerStore>,
        wid: i64,
        cid: &str,
        worker_name: &str,
        window: &Value,
        reply: &mut Map<String, Value>,
    ) {
        let gen_before = self.generation(wid);
        let Ok(enabled) = store.with_connection(|db| window::enabled(db, wid, cid)) else {
            return;
        };
        let mut setting = json!({"enabled":enabled});
        let mut written_samples = Vec::new();
        if enabled && window.is_object() {
            let now = self.now();
            let stored = if let Some(round) = sanitise(window, now) {
                let end = round["window_end"].as_i64().unwrap();
                // A window the owner cleared meanwhile is dropped, and answered as stored so
                // the worker does not send it again.
                let current = || self.generation(wid) == gen_before;
                let res = window::record(store, wid, cid, now, end, &window["samples"], current);
                let ok = res.is_ok();
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.generation.get(&wid).copied().unwrap_or(0) == gen_before {
                    state.last.insert(wid, round);
                    written_samples = res.unwrap_or_default();
                }
                ok
            } else {
                true
            };
            setting["stored"] = json!(stored);
        }
        reply.insert("activity".into(), setting);
        if !written_samples.is_empty() {
            let now_dt = self.fixed_now.unwrap_or_else(Utc::now);
            alerts::raise_for_window(store, cid, worker_name, &written_samples, now_dt, None);
        }
    }
}

mod alerts;
mod window;
fn clip(v: &Value, n: usize) -> String {
    if v.is_null() {
        String::new()
    } else {
        crate::placement::py_str(v).chars().take(n).collect()
    }
}
fn sanitise(window: &Value, now: i64) -> Option<Value> {
    // Python measures compact json.dumps with its default ASCII escaping.
    let size: usize = window
        .to_string()
        .chars()
        .map(|c| match c {
            ' '..='~' => 1,
            c => 6 * c.len_utf16(),
        })
        .sum();
    if !(window["v"].as_f64() == Some(1.0) || window["v"] == true) || size > 256 * 1024 {
        return None;
    }
    let end = window["window_end"].as_i64()?;
    if end < 0 || end > now + 600 || end < now - 86400 {
        return None;
    }
    let status = clip(&window["worker_status"], 32);
    let probes = window["leftover_probes"]
        .as_array()
        .into_iter()
        .flatten()
        .take(16)
        .map(|v| clip(v, 128))
        .collect::<Vec<_>>();
    Some(
        json!({"worker_status":if status.is_empty(){"ok"}else{&status},"leftover_probes":probes,"window_end":end-end%300}),
    )
}

fn asn(store: &ServerStore, now: i64) -> Value {
    let enabled = std::env::var("CASHPILOT_ACTIVITY_ASN_URL")
        .ok()
        .is_none_or(|v| !v.trim().is_empty());
    let mut status =
        json!({"present":false,"age_seconds":null,"rows":null,"download_enabled":enabled});
    let Some(path) = store.db_path().map(|p| p.with_file_name("ipgeo.sqlite")) else {
        return status;
    };
    let Ok(modified) = path.metadata().and_then(|m| m.modified()) else {
        return status;
    };
    let Ok(conn) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return status;
    };
    if let Ok(rows) = conn
        .query_row(
            "SELECT CAST(v AS INTEGER) FROM meta WHERE k='rows'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()
    {
        status["present"] = json!(true);
        status["rows"] = json!(rows);
        status["age_seconds"] = json!(now - DateTime::<Utc>::from(modified).timestamp());
    }
    status
}

fn summary(
    db: &Connection,
    mut data: Value,
    period: Period,
    since: i64,
) -> rusqlite::Result<Value> {
    // Bound the input to the requested period, plus the last sample of
    // otherwise quiet workers for last_window. No raw destinations are read.
    let rows = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> rusqlite::Result<Value> {
        let raw: String = db.query_row(sql, params, |r| r.get(0))?;
        serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)
    };
    data["workers"] = rows(
        "SELECT json_group_array(json_object('id',id,'name',name,'client_id',client_id,
        'status',status,'system_info',system_info)) FROM workers",
        &[],
    )?;
    data["config"] = rows(
        "SELECT json_group_object(key,value) FROM config WHERE key GLOB 'worker_*_activity'",
        &[],
    )?;
    data["alerts"]=rows("SELECT json_group_array(json_object('id',id,'kind',kind,'subject',subject,'created_at',created_at))
        FROM (SELECT id,kind,subject,created_at FROM alerts ORDER BY id DESC LIMIT 500)",&[])?;
    data["samples"]=rows("SELECT json_group_array(json_object('worker_id',worker_id,'container',container,'window_end',window_end,
        'status',status,'reason',reason,'members',members,'network_mode',network_mode,'listen_ports',listen_ports,
        'est_max',est_max,'remotes_total',remotes_total,'truncated',truncated,'opens',opens,'attempt_fails',attempt_fails))
        FROM activity_samples WHERE window_end>=? OR rowid IN
        (SELECT rowid FROM activity_samples GROUP BY worker_id HAVING max(window_end)<?)",&[&since,&since])?;
    data["dims"]=rows("SELECT json_group_array(json_object('worker_id',worker_id,'container',container,'hour',hour,
        'dim',dim,'value',value,'sightings',sightings)) FROM activity_hourly WHERE hour>=?",&[&(since-since.rem_euclid(3600))])?;
    let records: Records =
        serde_json::from_value(data).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(records.summary(period))
}

async fn read(
    State((store, rounds)): State<(Arc<ServerStore>, Rounds)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    deferred: Option<axum::Extension<cashpilot_server_auth::GuardDeferred>>,
) -> Response {
    let mut errs = Errors::new();
    let Some(days) = query_int(query.as_deref(), "days", &mut errs) else {
        return errs.into_response();
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let days = days.map_or(1, |d| d.small.unwrap_or(0));
    let Some(period) = Period::from_days(days) else {
        return crate::metadata_routes::t_detail(
            &headers,
            StatusCode::BAD_REQUEST,
            "api.days_must_1_7_30",
            &json!({}),
        );
    };
    let now = rounds.now();
    let last_status = rounds
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last
        .clone();
    let data = json!({"now":now,"last_status":last_status,"asn":asn(&store,now)});
    match store.with_connection(|db| summary(db, data, period, now - days * 86400)) {
        Ok(v) => Json(v).into_response(),
        Err(_) => internal_server_error(),
    }
}

pub fn routes(store: Arc<ServerStore>, rounds: Rounds) -> Router {
    Router::new()
        .route("/api/activity/summary", get(read))
        .with_state((store, rounds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn purge_does_not_hold_round_mutex_across_blocking_delete() {
        let rounds = Rounds::new(None);
        {
            let mut st = rounds.state.lock().unwrap();
            st.last.insert(1, json!({"window_end": 300}));
            st.last.insert(2, json!({"window_end": 600}));
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let r_purge = rounds.clone();
        let purge_task = tokio::spawn(async move {
            r_purge
                .purge(1, false, move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    Ok::<usize, ()>(1)
                })
                .await
        });

        // Wait until the blocking delete closure is actively running.
        tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("delete closure should enter");

        // Reading rounds state for worker 2 must NOT block while worker 1's purge runs.
        let snap = rounds
            .state
            .try_lock()
            .expect("reading rounds must not block during purge")
            .last
            .get(&2)
            .cloned();
        assert_eq!(snap, Some(json!({"window_end": 600})));

        let _ = release_tx.send(());
        assert_eq!(purge_task.await.unwrap(), Ok(1));

        let st = rounds.state.lock().unwrap();
        assert!(!st.last.contains_key(&1), "purged worker 1 must be cleared");
        assert!(
            st.last.contains_key(&2),
            "other worker 2 must never be lost during worker 1 purge"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receive_does_not_repopulate_purged_worker_when_purge_runs_mid_call() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let wid = 7i64;
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat)
                     VALUES (?1, 'box-act', 'http://10.0.0.7:1', 'cid-7', 'online', datetime('now'))",
                    [wid],
                )
            })
            .unwrap();
        store.set_config("worker_cid-7_activity", "1").unwrap();
        let now = chrono::Utc::now();
        let rounds = Rounds::new(Some(now));
        let window = json!({
            "v": 1,
            "window_end": now.timestamp(),
            "samples": [{"container": "cashpilot-honeygain", "status": "ok"}]
        });

        // Hold a SQLite write lock on a second connection so `receive()` reads `gen_before` and
        // `window::enabled` (SELECT), then blocks inside `window::record` (BEGIN IMMEDIATE) until we purge.
        let blocker = rusqlite::Connection::open(store.db_path().unwrap()).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

        let r_recv = rounds.clone();
        let s_recv = store.clone();
        let recv_handle = std::thread::spawn(move || {
            let mut reply = Map::new();
            r_recv.receive(&s_recv, wid, "cid-7", "box-7", &window, &mut reply);
            reply
        });

        // Allow `receive()` to pass `gen_before` and `window::enabled` and block on `window::record`.
        // A second, because a busy CI runner can start the thread late.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(rounds.purge(wid, false, || Ok::<usize, ()>(1)).await, Ok(1));

        // Release the SQLite write lock so `receive()` finishes `window::record` and reaches the
        // generation check before `state.last.insert`.
        blocker.execute_batch("COMMIT;").unwrap();
        drop(blocker);

        let reply = tokio::task::spawn_blocking(move || recv_handle.join().unwrap())
            .await
            .unwrap();
        assert_eq!(reply["activity"]["enabled"], json!(true));
        assert_eq!(reply["activity"]["stored"], json!(true));
        assert!(
            !rounds.state.lock().unwrap().last.contains_key(&wid),
            "receive() must not re-insert a round into state.last after a concurrent purge"
        );
        let samples: i64 = store
            .with_connection(|c| {
                c.query_row("SELECT count(*) FROM activity_samples", [], |r| r.get(0))
            })
            .unwrap();
        assert_eq!(
            samples, 0,
            "a round read before the purge must not be stored after it"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn purge_finishes_after_its_client_disconnects() {
        let rounds = Rounds::new(None);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let r_purge = rounds.clone();
        let request = tokio::spawn(async move {
            r_purge
                .purge(1, false, move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    Ok::<usize, ()>(1)
                })
                .await
        });
        tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("delete closure should enter");
        rounds
            .state
            .lock()
            .unwrap()
            .last
            .insert(1, json!({"window_end": 300}));
        request.abort();
        let _ = request.await;
        let _ = release_tx.send(());
        for _ in 0..200 {
            if !rounds.state.lock().unwrap().last.contains_key(&1) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the purge must clear the cached round after the client left");
    }
}
