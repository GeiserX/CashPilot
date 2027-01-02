//! Catalog-driven reads from inside running copies (`app/payout_read.py`, `app/node_read.py`,
//! `app/health_probe.py`), behind `GET /api/payout-addresses` (`app/worker_api.py:4047`),
//! `GET /api/node-earnings` (`:4082`) and `GET /api/health-probes` (`:4102`).
//!
//! Which reads run, and how their output is judged, comes from
//! `cashpilot_worker_api::observations`, the same rules the 3.x replay checks. This module
//! only runs them against Docker: the command declared in the catalog this binary ships,
//! never one from a request, and only the extracted values leave the worker.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cashpilot_worker_api::observations::{
    FileReader, NodeReader, Probe, address_pattern, capture, command,
};
use cashpilot_worker_runtime::{DockerError, PROXY_POLICY_DIGEST_PATH};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    guards::{self, id_of as id, instance_of, status_of as status},
    lifecycle::service_instances,
    state::WorkerState,
    tar,
};

/// Seconds one payout or node read may take (`payout_read.READ_TIMEOUT`, `node_read.READ_TIMEOUT`).
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Seconds one health probe may take (`health_probe.READ_TIMEOUT`).
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Seconds one health-probe batch may take (`health_probe.BATCH_BUDGET`).
const BATCH_BUDGET: Duration = Duration::from_secs(40);
/// Largest keyfile archive read (`payout_read.MAX_ADDRESS_FILE_ARCHIVE_BYTES`).
const MAX_ADDRESS_FILE_ARCHIVE_BYTES: usize = 16 * 1024;

fn strings(spec: &Value) -> Vec<String> {
    command(spec)
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

enum Read {
    Output(Option<i64>, String),
    TimedOut,
    Failed(DockerError),
}

async fn exec(state: &WorkerState, container: &str, cmd: &[String], limit: Duration) -> Read {
    match timeout(limit, state.docker.exec_run(container, cmd)).await {
        Ok(Ok((code, output))) => Read::Output(code, output),
        Ok(Err(err)) => Read::Failed(err),
        Err(_) => Read::TimedOut,
    }
}

/// `orchestrator.service_instances` as docker-py answers it: `containers.list` inspects every
/// listed copy, and a copy it cannot inspect fails the whole listing. A copy whose inspect no
/// longer describes the listed one (another id, service or copy, unmanaged or proxied) is never
/// read from: the read runs in the copy the row names, or not at all.
async fn inspected_copies(state: &WorkerState, slug: &str) -> Result<Vec<Value>, DockerError> {
    let mut copies = Vec::new();
    for listed in service_instances(state, slug).await? {
        let res = state.docker.inspect_container(id(&listed)).await;
        state.record_docker_result(&res);
        let inspected = res?;
        if guards::same_copy(&inspected, slug, instance_of(&listed), id(&listed)) {
            copies.push(inspected);
        }
    }
    Ok(copies)
}

/// Copies of `slug` that run, or `None` when Docker could not list them: one service never
/// fails the rest (`except Exception: continue`).
async fn running(state: &WorkerState, slug: &str) -> Option<Vec<Value>> {
    let copies = inspected_copies(state, slug).await.ok()?;
    Some(
        copies
            .into_iter()
            .filter(|c| status(c) == "running")
            .collect(),
    )
}

/// `payout_read._read_one_file`: one keyfile as the observation `FileReader::extract` judges.
async fn read_keyfile(state: &WorkerState, container: &str, path: &str) -> Option<Value> {
    let archive = match timeout(
        READ_TIMEOUT,
        state
            .docker
            .get_archive(container, path, MAX_ADDRESS_FILE_ARCHIVE_BYTES),
    )
    .await
    {
        Err(_) => return None,
        Ok(Err(DockerError::ResponseTooLarge { .. })) => {
            return Some(
                json!({"failure": null, "archive_bytes": MAX_ADDRESS_FILE_ARCHIVE_BYTES + 1}),
            );
        }
        Ok(Err(_)) => return Some(json!({"failure": "error"})),
        Ok(Ok(bytes)) => bytes,
    };
    let Ok(members) = tar::members(&archive, false) else {
        return Some(json!({"failure": "error"}));
    };
    let mut file = json!({
        "failure": null,
        "archive_bytes": archive.len(),
        "members": members.len(),
    });
    if let [member] = members.as_slice() {
        file["kind"] = json!(if member.is_file() { "file" } else { "other" });
        file["member_bytes"] = json!(member.size);
        if member.is_file()
            && let Ok(data) = tar::data(&archive, member)
        {
            file["payload"] = json!(std::str::from_utf8(data).ok());
        }
    }
    Some(file)
}

pub async fn api_payout_addresses(State(state): State<Arc<WorkerState>>) -> Response {
    let mut commands = BTreeMap::new();
    let mut files = BTreeMap::new();
    for service in state.catalog.services().iter().map(|s| s.data()) {
        let Some(slug) = service["slug"].as_str() else {
            continue;
        };
        let spec = &service["payout"]["address_read"];
        if let Some(pattern) = address_pattern(spec) {
            commands.insert(slug, (strings(spec), pattern));
        }
        if let Some(reader) = FileReader::from_service(service) {
            let path = service["payout"]["address_file"]["path"]
                .as_str()
                .unwrap_or_default();
            files.insert(slug, (normpath(path), reader));
        }
    }
    let mut rows = Vec::new();
    for (slug, (cmd, pattern)) in &commands {
        let Some(copies) = running(&state, slug).await else {
            continue;
        };
        for copy in copies {
            let mut row = json!({"slug": slug, "instance": instance_of(&copy), "address": null});
            match exec(&state, id(&copy), cmd, READ_TIMEOUT).await {
                Read::Output(Some(0), text) => row["address"] = json!(capture(pattern, &text)),
                Read::Output(..) => {}
                Read::TimedOut => row["error"] = json!("timed out"),
                Read::Failed(_) => row["error"] = json!("read failed"),
            }
            rows.push(row);
        }
    }
    for (slug, (path, reader)) in &files {
        if commands.contains_key(slug) {
            continue;
        }
        let Some(copies) = running(&state, slug).await else {
            continue;
        };
        for copy in copies {
            let mut row = json!({"slug": slug, "instance": instance_of(&copy), "address": null});
            match read_keyfile(&state, id(&copy), path).await {
                None => row["error"] = json!("timed out"),
                Some(file) => match reader.extract(&file) {
                    Some(address) => row["address"] = json!(address),
                    None => row["error"] = json!("unreadable"),
                },
            }
            rows.push(row);
        }
    }
    Json(json!({"addresses": rows})).into_response()
}

/// `posixpath.normpath` for an absolute catalog path.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `worker_api._node_accounts`: a persistent random source id per managed copy, kept in
/// `.node-accounts.db` beside `.worker_id`.
fn node_accounts(data_dir: &Path, rows: &mut [Value]) -> rusqlite::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut db = rusqlite::Connection::open(data_dir.join(".node-accounts.db"))?;
    let tx = db.transaction()?;
    tx.execute(
        "CREATE TABLE IF NOT EXISTS accounts(
            slug TEXT, instance INTEGER, account_id TEXT NOT NULL, PRIMARY KEY(slug,instance))",
        [],
    )?;
    for row in rows.iter_mut() {
        if !row["error"].is_null() || row["node"].as_str().is_none_or(str::is_empty) {
            continue;
        }
        let slug = row["slug"].as_str().unwrap_or_default().to_owned();
        let instance = row["instance"].as_i64().unwrap_or(1);
        tx.execute(
            "INSERT OR IGNORE INTO accounts VALUES (?,?,?)",
            rusqlite::params![slug, instance, uuid::Uuid::new_v4().to_string()],
        )?;
        let account: String = tx.query_row(
            "SELECT account_id FROM accounts WHERE slug=? AND instance=?",
            rusqlite::params![slug, instance],
            |r| r.get(0),
        )?;
        row["account_id"] = json!(account);
    }
    tx.commit()?;
    drop(db);
    // The worker's own write: reseal, so the next start does not read it as a 3.x worker's
    // change and mark the pre-4.0.0 snapshot stale (`WorkerStore::node_account_id` does too).
    cashpilot_store_worker::reseal_existing(data_dir);
    Ok(())
}

pub async fn api_node_earnings(State(state): State<Arc<WorkerState>>) -> Response {
    let readers: BTreeMap<&str, (Vec<String>, NodeReader)> = state
        .catalog
        .services()
        .iter()
        .map(|s| s.data())
        .filter_map(|s| {
            let spec = &s["collector"]["node_read"];
            Some((
                s["slug"].as_str()?,
                (strings(spec), NodeReader::from_spec(spec)?),
            ))
        })
        .collect();
    let mut rows = Vec::new();
    for (slug, (cmd, reader)) in &readers {
        let Some(copies) = running(&state, slug).await else {
            continue;
        };
        for copy in copies {
            let mut row = json!({"slug": slug, "instance": instance_of(&copy)});
            match exec(&state, id(&copy), cmd, READ_TIMEOUT).await {
                Read::Output(code, text) => {
                    if code != Some(0) || reader.figures(&text, &mut row).is_none() {
                        row["error"] = json!("no figures in the node's answer");
                    }
                }
                Read::TimedOut => row["error"] = json!("timed out"),
                Read::Failed(_) => row["error"] = json!("read failed"),
            }
            rows.push(row);
        }
    }
    let data_dir = state.data_dir.clone();
    // A stop of the worker waits for this write, also when nobody waits for the answer any more.
    let writing = state.register_cleanup_task("node accounts");
    let stored = tokio::task::spawn_blocking(move || {
        let _writing = writing;
        let res = node_accounts(&data_dir, &mut rows);
        (res, rows)
    })
    .await;
    match stored {
        Ok((Ok(()), rows)) => Json(json!({"nodes": rows})).into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Node account storage unavailable"})),
        )
            .into_response(),
    }
}

/// Whether the socket proxy runs an older policy than this worker (`proxy_policy_current() is
/// False`).
fn policy_stale(state: &WorkerState) -> bool {
    if !state.docker_proxied {
        return false;
    }
    let path = std::env::var("CP_PROXY_DIGEST_PATH")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| PROXY_POLICY_DIGEST_PATH.to_owned());
    let actual = std::fs::read_to_string(path).unwrap_or_default();
    let actual = actual.trim();
    actual.is_empty() || cashpilot_socket_policy::digest().ok().as_deref() != Some(actual)
}

/// Whether a Docker error is the socket proxy's refusal (`orchestrator.proxy_refusal`).
fn proxy_refused(err: &DockerError) -> bool {
    matches!(err, DockerError::Api { status: 403, message }
        if message.contains("sockguard") || message.contains("policy denied"))
}

pub async fn api_health_probes(State(state): State<Arc<WorkerState>>) -> Response {
    let declared: BTreeMap<&str, (Vec<String>, Probe)> = state
        .catalog
        .services()
        .iter()
        .map(|s| s.data())
        .filter_map(|s| {
            let spec = &s["docker"]["health_probe"];
            Some((
                s["slug"].as_str()?,
                (strings(spec), Probe::from_spec(spec)?),
            ))
        })
        .collect();
    let mut declared: Vec<_> = declared.into_iter().collect();
    let deadline = Instant::now() + BATCH_BUDGET;
    let mut resume = state.probe_resume.lock().await;
    if let Some(first) = resume.service.take()
        && let Some(k) = declared.iter().position(|(slug, _)| *slug == first)
    {
        declared.rotate_left(k);
    }
    let left =
        |deadline: Instant| PROBE_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
    let mut rows: Vec<Value> = Vec::new();
    for (n, (slug, (cmd, probe))) in declared.iter().enumerate() {
        let slug = *slug;
        let budget = left(deadline);
        let Some(slot) = (!budget.is_zero())
            .then(|| state.probe_slots.clone().try_acquire_owned().ok())
            .flatten()
        else {
            resume.service.get_or_insert_with(|| slug.to_owned());
            break;
        };
        let listed = timeout(budget, inspected_copies(&state, slug)).await;
        drop(slot);
        let copies = match listed {
            Err(_) => {
                resume
                    .service
                    .get_or_insert_with(|| declared[(n + 1) % declared.len()].0.to_owned());
                break;
            }
            Ok(Err(_)) => continue,
            Ok(Ok(copies)) => copies,
        };
        let running: Vec<Value> = copies
            .into_iter()
            .filter(|c| status(c) == "running")
            .collect();
        if running.is_empty() {
            continue;
        }
        let base = rows.len();
        rows.extend(running.iter().map(
            |c| json!({"slug": slug, "instance": instance_of(c), "definition": probe.definition}),
        ));
        let start = resume.copies.remove(slug).unwrap_or(0) % running.len();
        for i in (start..running.len()).chain(0..start) {
            let row = &mut rows[base + i];
            let budget = left(deadline);
            let error = if budget.is_zero() {
                Some("not reached in time")
            } else if let Ok(slot) = state.probe_slots.clone().try_acquire_owned() {
                let read = exec(&state, id(&running[i]), cmd, budget).await;
                drop(slot);
                match read {
                    Read::TimedOut => Some("timed out"),
                    Read::Failed(err) if proxy_refused(&err) => {
                        let read =
                            json!({"failure": "proxy", "policy_stale": policy_stale(&state)});
                        probe.judge(&read, row).err()
                    }
                    Read::Failed(_) => Some("read failed"),
                    Read::Output(code, output) => {
                        let mut read = json!({"output": output});
                        if code != Some(0) {
                            read["exit_code"] = json!(code);
                        }
                        probe.judge(&read, row).err()
                    }
                }
            } else {
                Some("busy with earlier reads")
            };
            if let Some(error) = error {
                row["error"] = json!(error);
                if matches!(error, "not reached in time" | "busy with earlier reads") {
                    resume.copies.entry(slug.to_owned()).or_insert(i);
                    resume.service.get_or_insert_with(|| slug.to_owned());
                }
            }
        }
    }
    Json(json!({"probes": rows})).into_response()
}

#[cfg(test)]
mod tests {
    use super::normpath;

    #[test]
    fn normpath_matches_posixpath() {
        assert_eq!(
            normpath("/home/x/./.wallet//key.json"),
            "/home/x/.wallet/key.json"
        );
        assert_eq!(normpath("/a/b/../c"), "/a/c");
    }
}
