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

#[derive(Clone)]
pub struct Rounds {
    last: Arc<Mutex<BTreeMap<i64, Value>>>,
    fixed_now: Option<DateTime<Utc>>,
}
impl Rounds {
    pub fn new(fixed_now: Option<DateTime<Utc>>) -> Self {
        Self {
            fixed_now,
            last: Default::default(),
        }
    }
    pub(crate) fn purge<T, E>(
        &self,
        wid: i64,
        always_clear: bool,
        delete: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let mut last = self.last.lock().unwrap();
        let res = delete();
        if always_clear || res.is_ok() {
            last.remove(&wid);
        }
        res
    }
    fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(Utc::now).timestamp()
    }

    pub(crate) fn receive(
        &self,
        store: &ServerStore,
        wid: i64,
        cid: &str,
        window: &Value,
        reply: &mut Map<String, Value>,
    ) {
        // Serialize the flag read and sample write with purge/disable so a
        // concurrent purge cannot be overwritten by an in-flight heartbeat.
        let mut last = self.last.lock().unwrap();
        let Ok(enabled) = store.with_connection(|db| window::enabled(db, wid, cid)) else {
            return;
        };
        let mut setting = json!({"enabled":enabled});
        if enabled && window.is_object() {
            let now = self.now();
            let stored = if let Some(round) = sanitise(window, now) {
                let end = round["window_end"].as_i64().unwrap();
                last.insert(wid, round);
                window::record(store, wid, cid, now, end, &window["samples"]).is_ok()
            } else {
                true
            };
            setting["stored"] = json!(stored);
        }
        reply.insert("activity".into(), setting);
    }
}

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
    let data = json!({"now":now,"last_status":*rounds.last.lock().unwrap(),"asn":asn(&store,now)});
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
