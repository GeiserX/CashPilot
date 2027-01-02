//! A box whose worker takes every call, answers deploys and removals from a script, and
//! keeps what it was sent and what the server had saved at that moment.

use super::live_helpers::{call, local_ip};
use super::*;
use axum::body::Bytes;
use cashpilot_store_server::ServerStore;
use std::collections::VecDeque;

pub(super) const CONTAINER: &str =
    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

/// One env row of the device id ledger.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub copy: String,
    pub name: String,
    pub value: String,
    pub status: String,
    pub holders: i64,
}

pub(super) fn row(copy: &str, name: &str, value: &str, status: &str, holders: i64) -> Row {
    Row {
        copy: copy.into(),
        name: name.into(),
        value: value.into(),
        status: status.into(),
        holders,
    }
}

pub(super) fn ledger(store: &ServerStore, slug: &str, worker: i64) -> Vec<Row> {
    store.with_connection(|c| {
        let sql = "SELECT instance,name,value_encrypted,status,COALESCE(holders,1) \
             FROM device_identities WHERE slug=? AND worker_id=? AND kind='env' ORDER BY id";
        let mut stmt = c.prepare(sql).unwrap();
        stmt.query_map(rusqlite::params![slug, worker], |r| {
            Ok(Row {
                copy: r.get(0)?,
                name: r.get(1)?,
                value: store
                    .fernet()
                    .decrypt_value(&r.get::<_, String>(2)?)
                    .unwrap(),
                status: r.get(3)?,
                holders: r.get(4)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    })
}

pub(super) struct Call {
    pub method: Method,
    pub path: String,
    pub query: String,
    /// The signed approval the server sent with it.
    pub approval: Option<String>,
    pub body: Value,
}

type Hook = Box<dyn Fn(&ServerStore) + Send>;

#[derive(Default)]
pub(super) struct Script {
    /// Every POST and DELETE, in order.
    pub calls: Vec<Call>,
    /// The next answers; without one it is a plain success.
    pub answers: VecDeque<(u16, Value)>,
    /// Runs while the server waits for the answer to a POST or a DELETE.
    pub hook: Option<Hook>,
}

pub(super) struct ScriptedBox {
    pub env: TestEnv,
    pub script: Arc<Mutex<Script>>,
}

pub(super) async fn scripted_box() -> ScriptedBox {
    let env = setup_server();
    let script: Arc<Mutex<Script>> = Default::default();
    let (kept, store) = (script.clone(), env.store.clone());
    let app = Router::new().fallback(
        move |m: Method, uri: axum::http::Uri, h: HeaderMap, b: Bytes| {
            let (kept, store) = (kept.clone(), store.clone());
            async move {
                let path = uri.path().to_owned();
                if m == Method::GET {
                    return if path == "/api/status" {
                        Json(json!({"proxied_only": false})).into_response()
                    } else {
                        Json(json!({"expected_container": "none"})).into_response()
                    };
                }
                let mut script = kept.lock().unwrap();
                script.calls.push(Call {
                    method: m,
                    path,
                    query: uri.query().unwrap_or_default().to_owned(),
                    approval: h
                        .get("X-CashPilot-Step-Up")
                        .map(|v| v.to_str().unwrap().to_owned()),
                    body: serde_json::from_slice(&b).unwrap_or(Value::Null),
                });
                if let Some(hook) = &script.hook {
                    hook(&store);
                }
                let (status, answer) = script
                    .answers
                    .pop_front()
                    .unwrap_or_else(|| (200, json!({"status": "ok", "container_id": CONTAINER})));
                (StatusCode::from_u16(status).unwrap(), Json(answer)).into_response()
            }
        },
    );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let key = runtime_secret("wk", 88);
    let id = insert_worker(
        &env.store,
        "box-1",
        "Box one",
        &url,
        "online",
        Some(&key),
        "[]",
    );
    assert_eq!(id, 1);
    ScriptedBox { env, script }
}

impl ScriptedBox {
    /// A second box that only exists in the list.
    pub fn second_box(&self) {
        let url = "http://192.0.2.9:8081";
        let id = insert_worker(
            &self.env.store,
            "box-2",
            "Box two",
            url,
            "online",
            None,
            "[]",
        );
        assert_eq!(id, 2);
    }

    pub fn answer(&self, status: u16, body: Value) {
        let mut script = self.script.lock().unwrap();
        script.answers.push_back((status, body));
    }

    pub fn hook(&self, hook: impl Fn(&ServerStore) + Send + 'static) {
        self.script.lock().unwrap().hook = Some(Box::new(hook));
    }

    pub fn taken(&self) -> Vec<Call> {
        std::mem::take(&mut self.script.lock().unwrap().calls)
    }

    pub async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let (status, body) = call(&self.env, Method::POST, path, body).await;
        (status.as_u16(), body)
    }

    pub async fn delete(&self, path: &str, body: Value) -> (u16, Value) {
        let (status, body) = call(&self.env, Method::DELETE, path, body).await;
        (status.as_u16(), body)
    }

    pub fn sql(&self, sql: &str) {
        self.env
            .store
            .with_connection(|c| c.execute_batch(sql).unwrap());
    }

    pub fn identity(&self, slug: &str, worker: i64, copy: &str, name: &str, value: &str) -> i64 {
        self.identity_as(slug, worker, copy, "env", name, value, "deploy", "active")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn identity_as(
        &self,
        slug: &str,
        worker: i64,
        copy: &str,
        kind: &str,
        name: &str,
        value: &str,
        source: &str,
        status: &str,
    ) -> i64 {
        let value = self.env.store.fernet().encrypt_value(value).unwrap();
        self.env.store.with_connection(|c| {
            let sql = "INSERT INTO device_identities\
                 (slug,worker_id,instance,kind,name,value_encrypted,source,status) \
                 VALUES(?,?,?,?,?,?,?,?)";
            let args = rusqlite::params![slug, worker, copy, kind, name, value, source, status];
            c.execute(sql, args).unwrap();
            c.last_insert_rowid()
        })
    }

    pub fn ledger(&self, slug: &str) -> Vec<Row> {
        ledger(&self.env.store, slug, 1)
    }
}
