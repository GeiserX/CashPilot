//! The catalog-driven reads and the critical-state routes against a recording fake Docker
//! Engine: `GET /api/payout-addresses`, `/api/node-earnings`, `/api/health-probes`
//! (`app/worker_api.py:4047-4119`), `POST /api/containers/{slug}/wallet-seed` (`:3366`),
//! `/backup` (`:3709`) and `/backup/verify` (`:3762`).
//!
//! Every test reads back what the worker did to Docker (which container it ran a command in,
//! which path it read, what it paused), not only the HTTP answer. The vectors come from the
//! 3.x helpers (`app/payout_read.py`, `app/node_read.py`, `app/health_probe.py`,
//! `app/wallet_seed.py`, `app/state_backup.py`) run on the same inputs.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_backup::OpenCredential;
use cashpilot_catalog::Catalog;
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    state::bundled_catalog,
    step_up::{self, ACTION_REVEAL_WALLET_SEED},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower::ServiceExt;

const WORKER_KEY: &str = "worker-own-key-test";

/// What the fake engine holds, and every call it was asked to make.
#[derive(Default)]
struct Engine {
    /// Containers in list shape: `Id`, `Names`, `State`, `Labels`, `HostConfig`, `Mounts`.
    containers: Vec<Value>,
    /// What an exec in a container (by name) prints, and its exit code.
    exec_outputs: HashMap<String, (Option<i64>, Vec<u8>)>,
    execs: HashMap<String, String>,
    archives: HashMap<(String, String), Vec<u8>>,
    volumes: HashMap<String, Value>,
    /// Every request, as `METHOD /path`.
    calls: Vec<String>,
    /// Every exec started: (container name, command).
    exec_log: Vec<(String, Vec<String>)>,
    /// Every archive read: (container name, path).
    archive_reads: Vec<(String, String)>,
    paused: Vec<String>,
    unpaused: Vec<String>,
    /// What inspecting an id answers instead of the container listed under it: an engine or
    /// proxy whose answers disagree.
    inspect_as: HashMap<String, Value>,
    /// Ids whose inspect Docker answers with a 500.
    inspect_fails: Vec<String>,
    /// Answer every list with every container, whatever the label filter asked.
    ignore_filters: bool,
}

fn name_of(c: &Value) -> String {
    c["Names"][0]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('/')
        .to_owned()
}

impl Engine {
    fn find(&self, id_or_name: &str) -> Option<usize> {
        self.containers
            .iter()
            .position(|c| c["Id"] == id_or_name || name_of(c) == id_or_name)
    }

    /// Calls that are not one of the read-only calls the routes under test may make.
    fn writes(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|c| {
                !(c.starts_with("GET ")
                    || c.ends_with("/exec")
                    || c.ends_with("/start") && c.starts_with("POST /exec/")
                    || c.ends_with("/pause")
                    || c.ends_with("/unpause"))
            })
            .cloned()
            .collect()
    }
}

fn container(id: &str, name: &str, state: &str, labels: Value) -> Value {
    json!({
        "Id": id,
        "Names": [format!("/{name}")],
        "State": state,
        "Labels": labels,
        "HostConfig": {"NetworkMode": "bridge"},
        "Mounts": [],
    })
}

fn managed(slug: &str, instance: u32) -> Value {
    json!({
        "cashpilot.managed": "true",
        "cashpilot.service": slug,
        "cashpilot.instance": instance.to_string(),
        "cashpilot.version": "3.9.0",
    })
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![1, 0, 0, 0];
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn not_found(what: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": format!("No such {what}")})),
    )
        .into_response()
}

async fn handle(
    State(st): State<Arc<Mutex<Engine>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let mut e = st.lock().unwrap();
    let path = uri.path().to_owned();
    e.calls.push(format!("{method} {path}"));
    let query: HashMap<String, String> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), parts.as_slice()) {
        ("GET", ["containers", "json"]) => {
            let filters: Vec<String> = query
                .get("filters")
                .and_then(|f| serde_json::from_str::<Value>(f).ok())
                .and_then(|v| v["label"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect();
            let list: Vec<Value> = e
                .containers
                .iter()
                .filter(|c| {
                    e.ignore_filters
                        || filters.iter().all(|f| match f.split_once('=') {
                            Some((k, v)) => c["Labels"][k] == v,
                            None => c["Labels"].get(f).is_some(),
                        })
                })
                .cloned()
                .collect();
            Json(list).into_response()
        }
        ("GET", ["containers", id, "json"]) if e.inspect_fails.iter().any(|f| f == id) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"message": "inspect failed"})),
        )
            .into_response(),
        ("GET", ["containers", id, "json"]) => match e
            .inspect_as
            .get(*id)
            .cloned()
            .or_else(|| e.find(id).map(|i| e.containers[i].clone()))
        {
            Some(found) => Json(json!({
                "Id": found["Id"],
                "Name": format!("/{}", name_of(&found)),
                "State": {"Status": found["State"], "Running": found["State"] == "running"},
                "Config": {"Labels": found["Labels"]},
                "HostConfig": found["HostConfig"],
                "Mounts": found["Mounts"],
            }))
            .into_response(),
            None => not_found("container"),
        },
        ("POST", ["containers", id, "exec"]) => match e.find(id) {
            Some(i) => {
                let name = name_of(&e.containers[i]);
                let exec_id = format!("exec-{}", e.execs.len() + 1);
                let spec: Value = serde_json::from_slice(&body).unwrap_or_default();
                let cmd: Vec<String> = spec["Cmd"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                e.exec_log.push((name.clone(), cmd));
                e.execs.insert(exec_id.clone(), name);
                (StatusCode::CREATED, Json(json!({"Id": exec_id}))).into_response()
            }
            None => not_found("container"),
        },
        ("POST", ["exec", id, "start"]) => match e.execs.get(*id) {
            Some(name) => {
                let out = e
                    .exec_outputs
                    .get(name)
                    .map(|o| o.1.clone())
                    .unwrap_or_default();
                (StatusCode::OK, frame(&out)).into_response()
            }
            None => not_found("exec instance"),
        },
        ("GET", ["exec", id, "json"]) => match e.execs.get(*id) {
            Some(name) => {
                let code = e.exec_outputs.get(name).map_or(Some(0), |o| o.0);
                Json(json!({"ExitCode": code, "Running": false})).into_response()
            }
            None => not_found("exec instance"),
        },
        ("GET", ["containers", id, "archive"]) => match e.find(id) {
            Some(i) => {
                let name = name_of(&e.containers[i]);
                let path = query.get("path").cloned().unwrap_or_default();
                e.archive_reads.push((name.clone(), path.clone()));
                match e.archives.get(&(name, path)) {
                    Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
                    None => not_found("file or directory"),
                }
            }
            None => not_found("container"),
        },
        ("POST", ["containers", id, action @ ("pause" | "unpause")]) => match e.find(id) {
            Some(i) => {
                let name = name_of(&e.containers[i]);
                let paused = *action == "pause";
                e.containers[i]["State"] = json!(if paused { "paused" } else { "running" });
                if paused {
                    e.paused.push(name);
                } else {
                    e.unpaused.push(name);
                }
                StatusCode::NO_CONTENT.into_response()
            }
            None => not_found("container"),
        },
        ("GET", ["volumes", name]) => match e.volumes.get(*name) {
            Some(v) => Json(v.clone()).into_response(),
            None => not_found("volume"),
        },
        _ => not_found("route"),
    }
}

async fn engine(e: Engine) -> (Arc<Mutex<Engine>>, DockerClient) {
    let st = Arc::new(Mutex::new(e));
    let app = Router::new().fallback(handle).with_state(st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port,
    });
    (st, docker)
}

fn auth() -> WorkerAuthConfig {
    WorkerAuthConfig {
        worker_key: Some(Secret::new(WORKER_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    }
}

struct Worker {
    app: Router,
    state: Arc<WorkerState>,
    engine: Arc<Mutex<Engine>>,
    _dir: tempfile::TempDir,
}

/// A worker on `e`, with the bundled catalog plus `extra` services appended.
async fn worker(e: Engine, extra: Vec<Value>, restore_marks: Option<&str>) -> Worker {
    let (engine, docker) = engine(e).await;
    let dir = tempfile::tempdir().unwrap();
    if let Some(marks) = restore_marks {
        std::fs::write(dir.path().join(".restore_unfinished"), marks).unwrap();
    }
    let mut ws = WorkerState::new(auth(), docker);
    ws.data_dir = dir.path().to_path_buf();
    ws.catalog = catalog_with(&extra);
    let state = Arc::new(ws);
    Worker {
        app: build_worker_router_with_state(state.clone()),
        state,
        engine,
        _dir: dir,
    }
}

/// The bundled catalog with `extra` services after it, each written as its own file (JSON is
/// YAML), so the worker validates and indexes them as it does any catalog folder.
fn catalog_with(extra: &[Value]) -> Arc<Catalog> {
    let files: Vec<(std::path::PathBuf, Vec<u8>)> = extra
        .iter()
        .map(|svc| {
            (
                format!("zz-test/{}.yml", svc["slug"].as_str().unwrap()).into(),
                serde_json::to_vec(svc).unwrap(),
            )
        })
        .collect();
    let entries = cashpilot_bundled_assets::service_entries()
        .map(|(p, b)| (std::path::PathBuf::from(p), b))
        .chain(files.iter().map(|(p, b)| (p.clone(), b.as_slice())));
    let catalog = Catalog::load_entries(entries, cashpilot_bundled_assets::ratings_yml()).unwrap();
    for svc in extra {
        let slug = svc["slug"].as_str().unwrap();
        assert!(
            catalog.get(slug).is_some(),
            "extra service {slug} was refused"
        );
    }
    Arc::new(catalog)
}

impl Worker {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        headers: &[(&str, String)],
    ) -> (StatusCode, Value, header::HeaderMap) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {WORKER_KEY}"));
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let bytes = to_bytes(resp.into_body(), 256 * 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value, headers)
    }

    fn engine(&self) -> std::sync::MutexGuard<'_, Engine> {
        self.engine.lock().unwrap()
    }
}

fn service(slug: &str) -> Value {
    bundled_catalog().get(slug).unwrap().data().clone()
}

/// The catalog's command for `slug` at `pointer`, as the worker must run it.
fn command(slug: &str, pointer: &str) -> Vec<String> {
    service(slug)
        .pointer(pointer)
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

fn hex40(pair: &str) -> String {
    format!("0x{}", pair.repeat(20))
}

/// A ustar archive of `(name, typeflag, data, link)` entries, as Docker's archive API returns.
fn ustar(entries: &[(&str, u8, &[u8], &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, kind, data, link) in entries {
        let mut block = [0u8; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        let octal = |field: &mut [u8], value: u64| {
            let text = format!("{value:0width$o}\0", width = field.len() - 1);
            field.copy_from_slice(text.as_bytes());
        };
        octal(
            &mut block[100..108],
            if *kind == b'5' { 0o700 } else { 0o600 },
        );
        octal(&mut block[108..116], 1000);
        octal(&mut block[116..124], 1000);
        octal(&mut block[124..136], data.len() as u64);
        octal(&mut block[136..148], 1_700_000_000);
        block[148..156].copy_from_slice(b"        ");
        block[156] = *kind;
        block[157..157 + link.len()].copy_from_slice(link.as_bytes());
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&block);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

// ---------------------------------------------------------------------------
// payout-addresses, node-earnings, health-probes
// ---------------------------------------------------------------------------

/// Copies the three reads must tell apart: two running managed Mysterium copies, a stopped
/// one, a proxied copy (3.x labels), an Anyone relay, and a hand-made `cashpilot-*` container
/// with no managed label.
fn reader_fleet() -> Engine {
    let mut e = Engine::default();
    e.containers.push(container(
        "mys1",
        "cashpilot-mysterium",
        "running",
        managed("mysterium", 1),
    ));
    e.containers.push(container(
        "mys2",
        "cashpilot-mysterium-2",
        "running",
        managed("mysterium", 2),
    ));
    e.containers.push(container(
        "mys3",
        "cashpilot-mysterium-3",
        "exited",
        managed("mysterium", 3),
    ));
    let mut proxied = container(
        "mysp",
        "cashpilot-mysterium-p3",
        "running",
        json!({"cashpilot.managed": "true", "cashpilot.service": "mysterium", "cashpilot.proxy": "3"}),
    );
    proxied["HostConfig"]["NetworkMode"] = json!("container:cashpilot-tunnel-p3");
    e.containers.push(proxied);
    e.containers.push(container(
        "any1",
        "cashpilot-anyone-protocol",
        "running",
        managed("anyone-protocol", 1),
    ));
    e.containers.push(container(
        "handmade",
        "cashpilot-anyone-protocol-2",
        "running",
        json!({"cashpilot.service": "anyone-protocol", "cashpilot.instance": "2"}),
    ));
    e
}

fn ran_in(e: &Engine) -> Vec<String> {
    let mut names: Vec<String> = e.exec_log.iter().map(|(n, _)| n.clone()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn payout_addresses_run_the_catalog_read_in_each_running_managed_copy_only() {
    let mut e = reader_fleet();
    let beneficiary = hex40("cd");
    e.exec_outputs.insert(
        "cashpilot-mysterium".into(),
        (
            Some(0),
            format!(r#"{{"beneficiary":"{beneficiary}"}}"#).into_bytes(),
        ),
    );
    // Copy 2 answers without a beneficiary: the read ran and found none.
    e.exec_outputs
        .insert("cashpilot-mysterium-2".into(), (Some(0), b"{}".to_vec()));
    let contact = hex40("EF");
    e.exec_outputs.insert(
        "cashpilot-anyone-protocol".into(),
        (
            Some(0),
            format!("Nickname x\nContactInfo me @anon:{contact}\n").into_bytes(),
        ),
    );
    let w = worker(e, vec![], None).await;

    let (st, body, _) = w
        .call(Method::GET, "/api/payout-addresses", None, &[])
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body,
        json!({"addresses": [
            {"slug": "anyone-protocol", "instance": 1, "address": contact},
            {"slug": "mysterium", "instance": 1, "address": beneficiary},
            {"slug": "mysterium", "instance": 2, "address": null},
        ]})
    );
    let e = w.engine();
    // Never the stopped copy, the proxied copy or the hand-made container.
    assert_eq!(
        ran_in(&e),
        [
            "cashpilot-anyone-protocol",
            "cashpilot-mysterium",
            "cashpilot-mysterium-2"
        ]
    );
    for (name, cmd) in &e.exec_log {
        let slug = if name.contains("anyone") {
            "anyone-protocol"
        } else {
            "mysterium"
        };
        assert_eq!(
            cmd,
            &command(slug, "/payout/address_read/command"),
            "{name}"
        );
    }
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

#[tokio::test]
async fn node_earnings_parse_the_node_answer_and_keep_one_account_id_per_copy() {
    let mut e = reader_fleet();
    let node = hex40("ab");
    let answer = format!(
        concat!(
            r#"{{"id":"{node}","earnings_tokens":{{"wei":"1","ether":"1.5","human":"x"}},"#,
            r#""earnings_total_tokens":{{"wei":"2","ether":"10.25","human":"y"}}}}"#,
            "\n",
            r#"{{"items":[{{"amount":3000000000000000000,"fees":100000000000000000}},"#,
            r#"{{"amount":1000000000000000000,"fees":0}}]}}"#
        ),
        node = node
    );
    e.exec_outputs
        .insert("cashpilot-mysterium".into(), (Some(0), answer.into_bytes()));
    // Copy 2's read fails inside the container: a row with an error, never figures.
    e.exec_outputs.insert(
        "cashpilot-mysterium-2".into(),
        (Some(1), b"wget: error".to_vec()),
    );
    let w = worker(e, vec![], None).await;

    let (st, body, _) = w.call(Method::GET, "/api/node-earnings", None, &[]).await;
    assert_eq!(st, StatusCode::OK);
    let rows = body["nodes"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{body}");
    let account = rows[0]["account_id"].as_str().unwrap().to_owned();
    assert_eq!(account.len(), 36, "a uuid4: {account}");
    // node_read.extract on the same text gives these figures.
    assert_eq!(
        rows[0],
        json!({"slug": "mysterium", "instance": 1, "node": node, "balance": 1.5, "lifetime": 10.25,
               "settled_net": 4e18, "settled_fees": 1e17, "account_id": account})
    );
    assert_eq!(
        rows[1],
        json!({"slug": "mysterium", "instance": 2, "error": "no figures in the node's answer"})
    );
    {
        let e = w.engine();
        assert_eq!(ran_in(&e), ["cashpilot-mysterium", "cashpilot-mysterium-2"]);
        assert!(
            e.exec_log
                .iter()
                .all(|(_, c)| *c == command("mysterium", "/collector/node_read/command"))
        );
        assert!(e.writes().is_empty(), "{:?}", e.writes());
    }
    assert!(w.state.data_dir.join(".node-accounts.db").is_file());

    // The same copy keeps its account id across reads.
    let (_, again, _) = w.call(Method::GET, "/api/node-earnings", None, &[]).await;
    assert_eq!(again["nodes"][0]["account_id"], json!(account));
}

#[tokio::test]
async fn health_probes_judge_each_running_copy_by_the_catalog_checks() {
    let mut e = reader_fleet();
    let sessions: String = (0..5)
        .map(|i| {
            format!(
                r#"{{"id":"s{i}","direction":"Provided","duration":61,"bytes_received":0,"bytes_sent":0,"x":1}}"#
            ) + "\n"
        })
        .collect();
    let failing =
        format!("monitoring read: {{\"status\":\"failed\"}}\n{sessions}sessions read: all\n");
    e.exec_outputs.insert(
        "cashpilot-mysterium".into(),
        (Some(0), failing.into_bytes()),
    );
    // Ran out of time after the first check: the second is unread, nothing holds.
    e.exec_outputs.insert(
        "cashpilot-mysterium-2".into(),
        (
            Some(124),
            b"monitoring read: {\"status\":\"success\"}\n".to_vec(),
        ),
    );
    let w = worker(e, vec![], None).await;

    let (st, body, _) = w.call(Method::GET, "/api/health-probes", None, &[]).await;
    assert_eq!(st, StatusCode::OK);
    // health_probe.fingerprint(spec) of the shipped Mysterium probe, and its judge() verdicts.
    let definition = "b05a4e965acdb72c";
    assert_eq!(
        body,
        json!({"probes": [
            {"slug": "mysterium", "instance": 1, "definition": definition, "hits": [0, 1], "unread": []},
            {"slug": "mysterium", "instance": 2, "definition": definition, "hits": [], "unread": [1]},
        ]})
    );
    {
        let e = w.engine();
        assert_eq!(ran_in(&e), ["cashpilot-mysterium", "cashpilot-mysterium-2"]);
        assert!(
            e.exec_log
                .iter()
                .all(|(_, c)| *c == command("mysterium", "/docker/health_probe/command"))
        );
        assert!(e.writes().is_empty(), "{:?}", e.writes());
    }

    // A node that answers none of the checks is no verdict.
    w.engine()
        .exec_outputs
        .insert("cashpilot-mysterium".into(), (Some(0), Vec::new()));
    let (_, body, _) = w.call(Method::GET, "/api/health-probes", None, &[]).await;
    assert_eq!(body["probes"][0]["error"], "the node did not answer");
    assert!(body["probes"][0].get("hits").is_none());
}

// ---------------------------------------------------------------------------
// wallet-seed
// ---------------------------------------------------------------------------

fn approval(state: &WorkerState, slug: &str, nonce: &str) -> (&'static str, String) {
    let token = step_up::sign(
        WORKER_KEY,
        ACTION_REVEAL_WALLET_SEED,
        &step_up::reveal_target(slug, &state.client_id),
        300,
        None,
        nonce,
    )
    .unwrap();
    (step_up::APPROVAL_HEADER, token)
}

/// A catalog entry `slug` that keeps its seed and its state where Sia hostd does.
fn like_hostd(slug: &str) -> Value {
    let mut svc = service("sia-hostd");
    svc["slug"] = json!(slug);
    svc
}

fn seed_words() -> String {
    let mut words = vec!["abandon"; 11];
    words.push("about");
    words.join(" ")
}

fn hostd_file() -> Vec<u8> {
    let words = seed_words().to_uppercase().replace(' ', "  ");
    ustar(&[(
        "hostd.yml",
        b'0',
        format!("http:\n  address: :9980\nrecoveryPhrase: \"{words}\"\n").as_bytes(),
        "",
    )])
}

#[tokio::test]
async fn wallet_seed_reads_the_seed_file_of_the_managed_copy_and_nothing_else() {
    let mut e = Engine::default();
    e.containers.push(container(
        "sia1",
        "cashpilot-sia-hostd",
        "exited",
        managed("sia-hostd", 1),
    ));
    e.archives.insert(
        ("cashpilot-sia-hostd".into(), "/data/hostd.yml".into()),
        hostd_file(),
    );
    // The platform's own container, named as a "worker" service's copy 1 would be, holding a
    // file at the same path, and a hand-made copy of a second hostd-like service.
    e.containers.push(container(
        "self",
        "cashpilot-worker",
        "running",
        json!({"com.docker.compose.service": "cashpilot-worker"}),
    ));
    e.archives.insert(
        ("cashpilot-worker".into(), "/data/hostd.yml".into()),
        hostd_file(),
    );
    e.containers.push(container(
        "hand",
        "cashpilot-hostd-b",
        "running",
        json!({"cashpilot.service": "hostd-b"}),
    ));
    e.archives.insert(
        ("cashpilot-hostd-b".into(), "/data/hostd.yml".into()),
        hostd_file(),
    );
    let w = worker(e, vec![like_hostd("worker"), like_hostd("hostd-b")], None).await;

    let (st, body, headers) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "n1")],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // wallet_seed.normalize: lowercase words, one space apart.
    assert_eq!(body, json!({"phrase": seed_words()}));
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(
        w.engine().archive_reads,
        [(
            "cashpilot-sia-hostd".to_owned(),
            "/data/hostd.yml".to_owned()
        )]
    );

    // _find_container refuses a name hit without the managed label: ContainerNotFoundError
    // escapes the 3.x handler as a bare 500, and no file is read.
    for slug in ["worker", "hostd-b"] {
        let (st, body, _) = w
            .call(
                Method::POST,
                &format!("/api/containers/{slug}/wallet-seed"),
                None,
                &[approval(&w.state, slug, slug)],
            )
            .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{slug}");
        assert_eq!(body, json!("Internal Server Error"));
    }
    let e = w.engine();
    assert_eq!(e.archive_reads.len(), 1, "{:?}", e.archive_reads);
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

#[tokio::test]
async fn wallet_seed_answers_3x_refusals() {
    let mut e = Engine::default();
    e.containers.push(container(
        "sia1",
        "cashpilot-sia-hostd",
        "running",
        managed("sia-hostd", 1),
    ));
    let w = worker(e, vec![], None).await;

    // No file at the path: wallet_missing.
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "a")],
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({"detail": {"error": "wallet_missing", "message": "This node has no wallet file."}})
    );

    // A file that is not a YAML mapping: 409 wallet_file_invalid.
    w.engine().archives.insert(
        ("cashpilot-sia-hostd".into(), "/data/hostd.yml".into()),
        ustar(&[("hostd.yml", b'0', b"- a\n- b\n", "")]),
    );
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "b")],
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["detail"]["error"], "wallet_file_invalid");

    // A service with no seed file: wallet_none, before Docker is asked anything.
    let before = w.engine().calls.len();
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/wallet-seed",
            None,
            &[approval(&w.state, "mysterium", "c")],
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({"detail": {"error": "wallet_none", "message": "mysterium keeps no wallet seed."}})
    );
    assert_eq!(w.engine().calls.len(), before);

    // A replayed approval: worker.nothing_read around err.step_up.replay.
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "a")],
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        body,
        json!({"detail": {"error": "step_up_rejected",
                          "message": "The password confirmation was already used; confirm again. Nothing was read."}})
    );
}

#[tokio::test]
async fn wallet_seed_refuses_a_file_over_the_read_cap_in_plain_words() {
    // 3.x reads the archive with no limit and answers 200. The worker keeps its 32 MiB cap
    // (rust/PLAN.md section 7) and says why it stopped, instead of a bare 500.
    let mut e = Engine::default();
    e.containers.push(container(
        "sia1",
        "cashpilot-sia-hostd",
        "exited",
        managed("sia-hostd", 1),
    ));
    let mut yaml = format!("recoveryPhrase: \"{}\"\n#", seed_words()).into_bytes();
    yaml.resize(33 * 1024 * 1024, b'x');
    yaml.push(b'\n');
    e.archives.insert(
        ("cashpilot-sia-hostd".into(), "/data/hostd.yml".into()),
        ustar(&[("hostd.yml", b'0', &yaml, "")]),
    );
    let w = worker(e, vec![], None).await;
    let (st, body, headers) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "big")],
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({"detail": {"error": "wallet_file_too_large",
                          "message": "The node's wallet file /data/hostd.yml is larger than 32 MB, so CashPilotClub did not read it. A seed file is a few hundred bytes: check that file. Nothing was read."}})
    );
    assert!(!body.to_string().contains("abandon"));
    assert!(headers.get(header::CACHE_CONTROL).is_none());
    let e = w.engine();
    assert_eq!(e.archive_reads.len(), 1);
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

// ---------------------------------------------------------------------------
// backup and backup/verify
// ---------------------------------------------------------------------------

const MYS_TARGET: &str = "/var/lib/mysterium-node";
const VOLUME_CREATED: &str = "2026-01-01T00:00:00Z";

fn mysterium_state(extra: &[u8]) -> Vec<u8> {
    ustar(&[
        ("mysterium-node", b'5', b"", ""),
        ("mysterium-node/keystore", b'5', b"", ""),
        ("mysterium-node/keystore/identity.json", b'0', extra, ""),
    ])
}

fn mysterium_box(state: Vec<u8>, labels: Value) -> Engine {
    let mut e = Engine::default();
    let mut c = container("mys1", "cashpilot-mysterium", "running", labels);
    c["Mounts"] = json!([{"Type": "volume", "Name": "mysterium-data", "Destination": MYS_TARGET}]);
    e.containers.push(c);
    e.archives
        .insert(("cashpilot-mysterium".into(), MYS_TARGET.into()), state);
    e.volumes.insert(
        "mysterium-data".into(),
        json!({"Name": "mysterium-data", "CreatedAt": VOLUME_CREATED, "Labels": null}),
    );
    e
}

fn passphrase() -> String {
    ["correct", "horse", "battery", "staple"].join("-")
}

/// The worker labels a volume it makes again for a restore, and that label beats Docker's date.
#[tokio::test]
async fn the_state_id_follows_the_label_of_the_volume() {
    let created = "2026-05-06T07:08:09Z";
    let mut engine = mysterium_box(mysterium_state(b"{}"), managed("mysterium", 1));
    engine.volumes.get_mut("mysterium-data").unwrap()["Labels"] =
        json!({"cashpilot.state-created": created});
    let w = worker(engine, vec![], None).await;
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let where_ = format!("{MYS_TARGET}|volume|mysterium-data|{created}");
    assert_eq!(
        body["state_id"],
        hex::encode(Sha256::digest(where_.as_bytes()))[..16]
    );
}

#[tokio::test]
async fn backup_pauses_reads_and_seals_the_critical_mount_and_verify_checks_it() {
    let live = mysterium_state(b"{\"address\":\"x\"}");
    let w = worker(
        mysterium_box(live.clone(), managed("mysterium", 1)),
        vec![],
        None,
    )
    .await;

    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let bundle = STANDARD
        .decode(body["bundle_b64"].as_str().unwrap())
        .unwrap();
    // orchestrator.state_id: where the state lives, hashed.
    let where_ = format!("{MYS_TARGET}|volume|mysterium-data|{VOLUME_CREATED}");
    let state_id = &hex::encode(Sha256::digest(where_.as_bytes()))[..16];
    assert_eq!(
        body,
        json!({"slug": "mysterium", "targets": [MYS_TARGET], "bytes": bundle.len(),
               "bundle_b64": body["bundle_b64"], "state_id": state_id})
    );
    // The round trip: the bundle opens to the exact bytes Docker gave for the mount.
    let opened =
        cashpilot_backup::open_bundle(&bundle, OpenCredential::Passphrase(&passphrase())).unwrap();
    assert_eq!(opened, live);
    {
        let e = w.engine();
        assert_eq!(e.paused, ["cashpilot-mysterium"]);
        assert_eq!(e.unpaused, ["cashpilot-mysterium"]);
        assert_eq!(
            e.archive_reads,
            [("cashpilot-mysterium".to_owned(), MYS_TARGET.to_owned())]
        );
        assert_eq!(e.containers[0]["State"], "running");
        assert!(e.writes().is_empty(), "{:?}", e.writes());
    }

    let b64 = STANDARD.encode(&bundle);
    let verify =
        |pass: String, bundle_b64: String| json!({"bundle_b64": bundle_b64, "passphrase": pass});
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup/verify",
            Some(verify(passphrase(), b64.clone())),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let digest = hex::encode(Sha256::digest(&live));
    assert_eq!(
        body,
        json!({"ok": true, "matches": true, "backup_sha256": digest, "live_sha256": digest,
               "reason": "This backup matches the state currently on disk."})
    );

    // A wrong passphrase and an altered bundle both fail to open, and change nothing.
    let mut altered = bundle.clone();
    *altered.last_mut().unwrap() ^= 1;
    let refused = "Could not decrypt this bundle. Either the passphrase or key is wrong, or the file has been altered. There is no recovery path — that is the point of the design.";
    for (pass, b) in [
        (format!("{}!", passphrase()), b64.clone()),
        (passphrase(), STANDARD.encode(&altered)),
    ] {
        let (st, body, _) = w
            .call(
                Method::POST,
                "/api/containers/mysterium/backup/verify",
                Some(verify(pass, b)),
                &[],
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            body,
            json!({"ok": false, "matches": false, "reason": refused})
        );
    }

    // The live state moved on: the bundle opens but no longer matches.
    let moved = mysterium_state(b"{\"address\":\"y\"}");
    w.engine().archives.insert(
        ("cashpilot-mysterium".into(), MYS_TARGET.into()),
        moved.clone(),
    );
    let (_, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup/verify",
            Some(verify(passphrase(), b64)),
            &[],
        )
        .await;
    assert_eq!(body["ok"], true);
    assert_eq!(body["matches"], false);
    assert_eq!(
        body["live_sha256"],
        json!(hex::encode(Sha256::digest(&moved)))
    );

    let e = w.engine();
    // Each verify paused and unpaused the copy once; nothing was written anywhere.
    assert_eq!(e.paused.len(), 5);
    assert_eq!(e.unpaused.len(), 5);
    assert_eq!(e.containers[0]["State"], "running");
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

/// A deploy may be replacing the container the backup would read.
#[tokio::test]
async fn backup_is_refused_while_a_deploy_runs() {
    let w = worker(
        mysterium_box(mysterium_state(b"{}"), managed("mysterium", 1)),
        vec![],
        None,
    )
    .await;
    let deploy = cashpilot_worker::guards::route_lock(&w.state, "mysterium")
        .lock_owned()
        .await;
    let uri = "/api/containers/mysterium/backup";
    let body = || Some(json!({"passphrase": passphrase()}));
    let (st, answer, _) = w.call(Method::POST, uri, body(), &[]).await;
    assert_eq!(st, StatusCode::CONFLICT, "{answer}");
    assert!(
        answer
            .to_string()
            .contains("A deploy of mysterium is running")
    );
    assert!(w.engine().paused.is_empty());

    drop(deploy);
    let (st, answer, _) = w.call(Method::POST, uri, body(), &[]).await;
    assert_eq!(st, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn backup_refuses_an_entry_the_restore_would_refuse_and_still_unpauses() {
    let unsafe_state = ustar(&[
        ("mysterium-node", b'5', b"", ""),
        ("mysterium-node/escape", b'2', b"", "../../etc/shadow"),
    ]);
    let w = worker(
        mysterium_box(unsafe_state, managed("mysterium", 1)),
        vec![],
        None,
    )
    .await;
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"detail": "The backup holds an unsafe entry and was not restored: 'mysterium-node/escape' links to '../../etc/shadow', outside its folder."})
    );
    let e = w.engine();
    assert_eq!(e.paused, ["cashpilot-mysterium"]);
    assert_eq!(e.unpaused, ["cashpilot-mysterium"]);
    assert_eq!(e.containers[0]["State"], "running");
}

#[tokio::test]
async fn backup_never_pauses_or_reads_a_container_that_is_not_the_managed_copy() {
    // A hand-made cashpilot-mysterium with no managed label, the platform's own container under
    // a catalog slug "worker", and a proxied Mysterium copy carrying the 3.x proxy label.
    let mut e = mysterium_box(
        mysterium_state(b"k"),
        json!({"cashpilot.service": "mysterium"}),
    );
    let mut proxied = container(
        "mysp",
        "cashpilot-mysterium-p3",
        "running",
        json!({"cashpilot.managed": "true", "cashpilot.service": "mysterium", "cashpilot.proxy": "3"}),
    );
    proxied["HostConfig"]["NetworkMode"] = json!("container:cashpilot-tunnel-p3");
    e.containers.push(proxied);
    e.archives.insert(
        ("cashpilot-mysterium-p3".into(), MYS_TARGET.into()),
        mysterium_state(b"k"),
    );
    e.containers.push(container(
        "self",
        "cashpilot-worker",
        "running",
        json!({"com.docker.compose.service": "cashpilot-worker"}),
    ));
    e.archives.insert(
        ("cashpilot-worker".into(), "/data".into()),
        mysterium_state(b"k"),
    );
    let w = worker(e, vec![like_hostd("worker")], None).await;

    for (slug, text) in [
        ("mysterium", "Container for mysterium not found"),
        ("worker", "Container for worker not found"),
    ] {
        let (st, body, _) = w
            .call(
                Method::POST,
                &format!("/api/containers/{slug}/backup"),
                Some(json!({"passphrase": passphrase()})),
                &[],
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{slug}");
        assert_eq!(body, json!({"detail": text}));
    }
    let e = w.engine();
    assert!(e.paused.is_empty(), "{:?}", e.paused);
    assert!(e.archive_reads.is_empty(), "{:?}", e.archive_reads);
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

/// A managed copy of `slug` with the 3.x labels of `instance`, under `name`, running.
fn copy(id: &str, name: &str, slug: &str, instance: u32) -> Value {
    container(id, name, "running", managed(slug, instance))
}

#[tokio::test]
async fn backup_and_wallet_seed_never_touch_a_copy_of_another_instance() {
    // Both routes act on copy 1. Copy 2 sits under the name copy 1 would have
    // (`cashpilot-<slug>`, the name-hit path), and copy 1 is only found by its labels.
    let mut e = Engine::default();
    for (slug, path) in [("mysterium", MYS_TARGET), ("sia-hostd", "/data/hostd.yml")] {
        let state = if slug == "mysterium" {
            mysterium_state(b"k")
        } else {
            hostd_file()
        };
        for name in [format!("cashpilot-{slug}"), format!("cashpilot-{slug}-a")] {
            e.archives
                .insert((name.clone(), path.to_owned()), state.clone());
        }
        e.containers.push(copy(
            &format!("{slug}2"),
            &format!("cashpilot-{slug}"),
            slug,
            2,
        ));
        e.containers.push(copy(
            &format!("{slug}1"),
            &format!("cashpilot-{slug}-a"),
            slug,
            1,
        ));
    }
    e.volumes.insert(
        "mysterium-data".into(),
        json!({"Name": "mysterium-data", "CreatedAt": VOLUME_CREATED, "Labels": null}),
    );
    for c in &mut e.containers {
        if c["Labels"]["cashpilot.service"] == "mysterium" {
            c["Mounts"] =
                json!([{"Type": "volume", "Name": "mysterium-data", "Destination": MYS_TARGET}]);
        }
    }
    let w = worker(e, vec![], None).await;

    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "i1")],
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"phrase": seed_words()}));
    {
        let e = w.engine();
        assert_eq!(e.paused, ["cashpilot-mysterium-a"]);
        assert_eq!(e.unpaused, ["cashpilot-mysterium-a"]);
        assert_eq!(
            e.archive_reads,
            [
                ("cashpilot-mysterium-a".to_owned(), MYS_TARGET.to_owned()),
                (
                    "cashpilot-sia-hostd-a".to_owned(),
                    "/data/hostd.yml".to_owned()
                ),
            ]
        );
        assert!(e.writes().is_empty(), "{:?}", e.writes());
    }

    // Only copies 2 and 3 left, under their own names (the label-lookup path): copy 1 is not
    // found, and neither other copy is paused or read.
    let mut e = Engine::default();
    for (slug, path) in [("mysterium", MYS_TARGET), ("sia-hostd", "/data/hostd.yml")] {
        for n in [3, 2] {
            let name = format!("cashpilot-{slug}-{n}");
            e.archives
                .insert((name.clone(), path.to_owned()), hostd_file());
            e.containers
                .push(copy(&format!("{slug}{n}"), &name, slug, n));
        }
    }
    let w = worker(e, vec![], None).await;
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"detail": "Container for mysterium not found"}));
    // 3.x lets ContainerNotFoundError escape the wallet-seed handler as a bare 500.
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/sia-hostd/wallet-seed",
            None,
            &[approval(&w.state, "sia-hostd", "i2")],
        )
        .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!("Internal Server Error"));
    let e = w.engine();
    assert!(e.paused.is_empty(), "{:?}", e.paused);
    assert!(e.archive_reads.is_empty(), "{:?}", e.archive_reads);
    assert!(e.writes().is_empty(), "{:?}", e.writes());
}

/// What inspecting the listed copy answers instead, given the slug and the platform's container.
type InspectAs = fn(&str, &Value) -> Option<Value>;

#[tokio::test]
async fn backup_and_wallet_seed_refuse_when_docker_names_another_container() {
    // Copy 1 is found only by its labels (`cashpilot-<slug>-a`). Then Docker's answers
    // disagree: inspecting the listed id describes the platform's own container or copy 2,
    // or the list ignores its label filter and returns a hand-made container. Each time the
    // routes find no copy 1 and pause, read and write nothing.
    let worker_record = container(
        "self",
        "cashpilot-worker",
        "running",
        json!({"com.docker.compose.service": "cashpilot-worker"}),
    );
    let cases: [(&str, InspectAs, bool); 3] = [
        (
            "inspect names the platform's container",
            |_, w| Some(w.clone()),
            false,
        ),
        (
            "inspect names copy 2",
            |slug, _| {
                Some(copy(
                    &format!("{slug}-a"),
                    &format!("cashpilot-{slug}-a"),
                    slug,
                    2,
                ))
            },
            false,
        ),
        ("the list ignores its label filter", |_, _| None, true),
    ];
    for (case, inspect_as, ignore_filters) in cases {
        let mut e = Engine {
            ignore_filters,
            ..Engine::default()
        };
        e.containers.push(worker_record.clone());
        for (slug, path) in [("mysterium", MYS_TARGET), ("sia-hostd", "/data/hostd.yml")] {
            e.archives
                .insert(("cashpilot-worker".into(), path.to_owned()), hostd_file());
            let name = if ignore_filters {
                // Hand-made: the service's label, no managed label.
                let hand = format!("cashpilot-{slug}-h");
                e.containers.push(container(
                    &format!("{slug}-h"),
                    &hand,
                    "running",
                    json!({"cashpilot.service": slug, "cashpilot.instance": "1"}),
                ));
                hand
            } else {
                let listed = format!("cashpilot-{slug}-a");
                e.containers
                    .push(copy(&format!("{slug}-a"), &listed, slug, 1));
                if let Some(other) = inspect_as(slug, &worker_record) {
                    e.inspect_as.insert(format!("{slug}-a"), other);
                }
                listed
            };
            e.archives.insert((name, path.to_owned()), hostd_file());
        }
        let w = worker(e, vec![], None).await;
        let (st, body, _) = w
            .call(
                Method::POST,
                "/api/containers/mysterium/backup",
                Some(json!({"passphrase": passphrase()})),
                &[],
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{case}: {body}");
        assert_eq!(
            body,
            json!({"detail": "Container for mysterium not found"}),
            "{case}"
        );
        let (st, body, _) = w
            .call(
                Method::POST,
                "/api/containers/sia-hostd/wallet-seed",
                None,
                &[approval(&w.state, "sia-hostd", case)],
            )
            .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{case}: {body}");
        assert_eq!(body, json!("Internal Server Error"), "{case}");
        let e = w.engine();
        assert!(e.paused.is_empty(), "{case}: {:?}", e.paused);
        assert!(e.archive_reads.is_empty(), "{case}: {:?}", e.archive_reads);
        assert!(e.writes().is_empty(), "{case}: {:?}", e.writes());
    }
}

#[tokio::test]
async fn backup_refuses_a_service_a_restore_left_half_written() {
    let w = worker(
        mysterium_box(mysterium_state(b"k"), managed("mysterium", 1)),
        vec![],
        Some("mysterium mysterium-data:abc\n"),
    )
    .await;
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": passphrase()})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({"detail": "A restore of mysterium did not finish, so its data may be half-written and it was not read for a backup. Remove the service with its data (Remove from this box, in the service's dashboard panel, offers it), then restore the backup again."})
    );
    let e = w.engine();
    assert!(e.paused.is_empty());
    assert!(e.archive_reads.is_empty());
}

#[tokio::test]
async fn backup_and_verify_answer_3x_input_refusals_before_touching_the_copy() {
    let w = worker(
        mysterium_box(mysterium_state(b"k"), managed("mysterium", 1)),
        vec![],
        None,
    )
    .await;
    let cases = [
        (
            "/api/containers/honeygain/backup",
            json!({"passphrase": passphrase()}),
            json!({"detail": "honeygain declares no critical_volumes, so there is no irreplaceable state to export. Adding a backup for a service whose state is re-downloadable would teach a false habit."}),
        ),
        (
            "/api/containers/mysterium/backup/verify",
            json!({"bundle_b64": "not base64!", "passphrase": passphrase()}),
            json!({"detail": "Bundle is not valid base64"}),
        ),
        (
            "/api/containers/mysterium/backup/verify",
            json!({"bundle_b64": STANDARD.encode(b"junk"), "passphrase": passphrase()}),
            json!({"detail": "That file is not a CashPilotClub backup bundle"}),
        ),
    ];
    for (uri, body, expected) in cases {
        let (st, got, _) = w.call(Method::POST, uri, Some(body), &[]).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(got, expected, "{uri}");
    }
    {
        let e = w.engine();
        assert!(e.paused.is_empty());
        assert!(e.archive_reads.is_empty());
    }

    // Seal refusals come after the read, as in 3.x, and the copy is unpaused again.
    let (st, body, _) = w
        .call(
            Method::POST,
            "/api/containers/mysterium/backup",
            Some(json!({"passphrase": "short"})),
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"detail": "Passphrase must be at least 12 characters. This is the only thing standing between a stolen bundle and a node identity."})
    );
    let e = w.engine();
    assert_eq!(e.paused, e.unpaused);
    assert_eq!(e.containers[0]["State"], "running");
}

// ---------------------------------------------------------------------------
// restore (not ported)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restore_refuses_before_its_approval_is_spent_or_docker_is_touched() {
    let w = worker(
        mysterium_box(mysterium_state(b"k"), managed("mysterium", 1)),
        vec![],
        None,
    )
    .await;
    let bundle = STANDARD.encode(b"any bundle");
    let digest = hex::encode(Sha256::digest(b"any bundle"));
    let token = step_up::sign(
        WORKER_KEY,
        step_up::ACTION_RESTORE,
        &step_up::restore_target("mysterium", &w.state.client_id, &digest),
        300,
        None,
        "restore-once",
    )
    .unwrap();
    // A non-catalog image is refused before the one-time approval is spent or Docker is touched.
    let body = json!({"bundle_b64": bundle, "passphrase": passphrase(), "approval": token, "image": "mysteriumnetwork/myst:latest"});
    for _ in 0..2 {
        let (st, got, _) = w
            .call(
                Method::POST,
                "/api/containers/mysterium/restore",
                Some(body.clone()),
                &[],
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{got}");
        assert!(
            got["detail"]
                .as_str()
                .unwrap_or("")
                .contains("this worker's catalog pins"),
            "{got}"
        );
    }
    let calls = w.engine().calls.clone();
    assert!(calls.is_empty(), "{calls:?}");
    // The approval was never checked, so it is still unused.
    assert!(
        step_up::check(
            &w.state.step_up_nonces,
            Some(WORKER_KEY),
            Some(token.as_str()),
            step_up::ACTION_RESTORE,
            &step_up::restore_target("mysterium", &w.state.client_id, &digest),
            None,
        )
        .is_ok()
    );
}

/// A copy whose inspect no longer describes the listed one is never read from: no command runs
/// in it and no row names it.
#[tokio::test]
async fn node_reads_run_only_in_the_copy_the_inspect_confirms() {
    let mut e = reader_fleet();
    let node = hex40("cd");
    let answer = format!(r#"{{"id":"{node}"}}"#);
    for name in ["cashpilot-mysterium", "cashpilot-mysterium-2"] {
        e.exec_outputs
            .insert(name.into(), (Some(0), answer.clone().into_bytes()));
    }
    // Copy 1's id inspects as copy 2; copy 2's id inspects as another service.
    e.inspect_as.insert(
        "mys1".into(),
        container(
            "mys1",
            "cashpilot-mysterium",
            "running",
            managed("mysterium", 2),
        ),
    );
    e.inspect_as.insert(
        "mys2".into(),
        container(
            "mys2",
            "cashpilot-mysterium-2",
            "running",
            managed("anyone-protocol", 2),
        ),
    );
    let w = worker(e, vec![], None).await;
    for (route, key) in [
        ("/api/payout-addresses", "addresses"),
        ("/api/node-earnings", "nodes"),
        ("/api/health-probes", "probes"),
    ] {
        let (st, body, _) = w.call(Method::GET, route, None, &[]).await;
        assert_eq!(st, StatusCode::OK, "{route}: {body}");
        let rows = body[key].as_array().cloned().unwrap_or_default();
        assert!(
            rows.iter().all(|r| r["slug"] != "mysterium"),
            "{route}: {body}"
        );
    }
    let e = w.engine();
    assert!(
        !e.exec_log
            .iter()
            .any(|(name, _)| name.starts_with("cashpilot-mysterium")),
        "{:?}",
        e.exec_log
    );
    assert!(
        e.calls.iter().any(|c| c == "GET /containers/mys1/json"),
        "{:?}",
        e.calls
    );
}

/// The worker's own write to `.node-accounts.db` keeps the pre-4.0.0 snapshot current: the
/// next start does not read it as a 3.x worker's change.
#[tokio::test]
async fn node_earnings_reseal_the_worker_store() {
    let mut e = reader_fleet();
    let node = hex40("ef");
    let answer = format!(
        concat!(
            r#"{{"id":"{node}","earnings_tokens":{{"wei":"1","ether":"1.5","human":"x"}},"#,
            r#""earnings_total_tokens":{{"wei":"2","ether":"10.25","human":"y"}}}}"#,
            "\n",
            r#"{{"items":[]}}"#
        ),
        node = node
    );
    e.exec_outputs
        .insert("cashpilot-mysterium".into(), (Some(0), answer.into_bytes()));
    let w = worker(e, vec![], None).await;
    let dir = w.state.data_dir.clone();
    let open = || cashpilot_store_worker::WorkerStore::open(&dir, "box-1", false).unwrap();
    let (store, first) = open();
    drop(store);
    assert!(matches!(
        first.backup,
        cashpilot_backup::BackupOutcome::Created { .. }
    ));
    let (st, body, _) = w.call(Method::GET, "/api/node-earnings", None, &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["nodes"][0]["account_id"].is_string(), "{body}");
    let (_store, again) = open();
    assert_eq!(
        again.backup,
        cashpilot_backup::BackupOutcome::AlreadyExists,
        "the worker's own account write marked the snapshot stale and took another"
    );
}

/// A copy Docker cannot inspect (500) fails its whole service, as docker-py's `containers.list`
/// raises in 3.x: no copy of that service is read, not even the one that inspects cleanly.
#[tokio::test]
async fn an_inspect_error_fails_only_that_service() {
    let mut e = reader_fleet();
    let node = hex40("ab");
    let answer = format!(r#"{{"id":"{node}"}}"#);
    for name in ["cashpilot-mysterium", "cashpilot-mysterium-2"] {
        e.exec_outputs
            .insert(name.into(), (Some(0), answer.clone().into_bytes()));
    }
    e.inspect_fails.push("mys2".into());
    let w = worker(e, vec![], None).await;
    for (route, key) in [
        ("/api/payout-addresses", "addresses"),
        ("/api/node-earnings", "nodes"),
        ("/api/health-probes", "probes"),
    ] {
        let (st, body, _) = w.call(Method::GET, route, None, &[]).await;
        assert_eq!(st, StatusCode::OK, "{route}: {body}");
        let rows = body[key].as_array().cloned().unwrap_or_default();
        assert!(
            rows.iter().all(|r| r["slug"] != "mysterium"),
            "{route}: {body}"
        );
    }
    let e = w.engine();
    assert!(
        !e.exec_log
            .iter()
            .any(|(name, _)| name.starts_with("cashpilot-mysterium")),
        "{:?}",
        e.exec_log
    );
    assert!(e.calls.iter().any(|c| c == "GET /containers/mys2/json"));
    // The other service is still read.
    assert!(
        e.exec_log
            .iter()
            .any(|(name, _)| name == "cashpilot-anyone-protocol"),
        "{:?}",
        e.exec_log
    );
}
