//! What the LAN fence asks Docker for. Its rules are in `cashpilot-desktop-fence`; here are only
//! the requests, and the one container that writes its filter.

use crate::api::{
    Key, check_status, demux_docker_logs, encode_seg, inspect_raw, labelled_gated,
    map_transport_err, not_filtered, pull_image, remove_container_by_name, set_restart_policy,
    start_direct,
};
use crate::session::EngineSession;
use crate::transport::DEFAULT_REQUEST_TIMEOUT;
use crate::{DockerEngine, wallet};
use bytes::Bytes;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{ContainerError, Settled, StartGate};
use http::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// A stop that waits as long as the container was made with. The longest one of the catalog is
/// 300 s.
const STOP_TIMEOUT: Duration = Duration::from_secs(330);
/// How often a helper of another process is looked at again.
const HELPER_POLL: Duration = Duration::from_millis(250);
/// How long a helper that nobody waits for any more is still cleaned up. When Docker hangs, it
/// stays, and the next one removes it first.
const HELPER_END: Duration = Duration::from_secs(2);
const MAX_HELPER_LOG: usize = 1 << 20;

/// A container that runs once and is removed, under a name that every process uses.
pub struct OneShot {
    pub name: &'static str,
    /// The label that says that a container with the name is one of these.
    pub label: (&'static str, &'static str),
    /// The body of its create request.
    pub body: Value,
    /// How long it may run.
    pub limit: Duration,
    /// How long one of another process is waited for.
    pub patience: Duration,
    /// Whether another process still needs the one that Docker describes like this.
    pub in_use: fn(&Value) -> bool,
    /// Set right before Docker is asked to start it. Until then it has changed nothing.
    pub started: Arc<AtomicBool>,
}

async fn call(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Value>,
    what: &str,
    limit: Duration,
) -> Result<Value, ContainerError> {
    let kind = body.is_some().then_some("application/json");
    let body = body.map(|b| Bytes::from(b.to_string()));
    let sent = session.request(method, path, body, kind, limit).await;
    let resp = sent.map_err(map_transport_err)?;
    check_status(&resp, what)?;
    if resp.body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| ContainerError::Failed(format!("{what}: invalid JSON: {e}")))
}

fn filtered(path: &str, filters: &Value) -> String {
    let mark = if path.contains('?') { '&' } else { '?' };
    format!("{path}{mark}filters={}", encode_seg(&filters.to_string()))
}

fn items(all: Value) -> Vec<Value> {
    match all {
        Value::Array(all) => all,
        _ => Vec::new(),
    }
}

impl DockerEngine {
    async fn fence_call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        what: &str,
        limit: Duration,
    ) -> Result<Value, ContainerError> {
        let session = self.open_engine_session().await?;
        let answer = call(&session, method, path, body, what, limit).await;
        session.close().await;
        answer
    }

    async fn get(&self, path: &str, what: &str) -> Result<Value, ContainerError> {
        let limit = DEFAULT_REQUEST_TIMEOUT;
        self.fence_call(Method::GET, path, None, what, limit).await
    }

    /// The containers that match `filters`, stopped ones too, as Docker lists them. Who reads
    /// notes next reads those of the engine that answered here.
    pub async fn containers(&self, filters: &Value) -> Result<Vec<Value>, ContainerError> {
        let session = self.open_engine_session().await?;
        let path = filtered("/containers/json?all=1", filters);
        let limit = DEFAULT_REQUEST_TIMEOUT;
        let all = call(&session, Method::GET, &path, None, "list containers", limit).await;
        if all.is_ok() {
            self.settling.engine().asked(&crate::folder(&session));
        }
        session.close().await;
        all.map(items)
    }

    /// The container `id`, which can be a name, as Docker describes it.
    pub async fn container(&self, id: &str) -> Result<Value, ContainerError> {
        let path = format!("/containers/{}/json", encode_seg(id));
        self.get(&path, &format!("inspect {id}")).await
    }

    /// Start the container of `settled` for the app itself, when `gate` allows it. Its network
    /// counts only for a container that runs behind the filter alone: `gated`, or labelled so.
    pub async fn start_settled(
        &self,
        settled: Settled<'_>,
        gate: StartGate<'_>,
        gated: bool,
    ) -> Result<(), ContainerError> {
        let session = self.open_engine_session().await?;
        let started = async {
            self.may_start(&session)?;
            let c = inspect_raw(&session, settled.id()).await?;
            let gated = gated || labelled_gated(&c.config.labels);
            // The label alone does not tell: one from before the label has only `gated`.
            if gated && gate.fence_network.is_none() {
                return Err(not_filtered());
            }
            let gate = StartGate {
                fence_network: gate.fence_network.filter(|_| gated),
                ..gate
            };
            let name = c.name.trim_start_matches('/').to_owned();
            start_direct(&session, gate, &name, Key::Settled(settled), Some(&c)).await
        }
        .await;
        session.close().await;
        started
    }

    /// Docker does not start the container `id` by itself any more.
    pub async fn never_restart(&self, id: &str) -> Result<(), ContainerError> {
        let session = self.open_engine_session().await?;
        let done = set_restart_policy(&session, id, "no").await;
        session.close().await;
        done.map(drop)
    }

    /// Stop the container `id`, with the time that it was made with.
    pub async fn stop_by_id(&self, id: &str) -> Result<(), ContainerError> {
        let path = format!("/containers/{}/stop", encode_seg(id));
        let what = format!("stop {id}");
        self.fence_call(Method::POST, &path, None, &what, STOP_TIMEOUT)
            .await
            .map(drop)
    }

    /// Whether the engine is Podman, which names itself in its version. One that does not answer
    /// is not.
    pub async fn is_podman(&self) -> bool {
        let Ok(v) = self.get("/version", "version").await else {
            return false;
        };
        names_podman(&v)
    }

    /// The network with exactly this name, first one that has the label `key=value`, and the
    /// engine that it is on.
    pub async fn network_named(
        &self,
        name: &str,
        label: (&str, &str),
    ) -> Result<Option<(String, Value)>, ContainerError> {
        let session = self.open_engine_session().await?;
        let found = async {
            let path = filtered("/networks", &json!({ "name": [name] }));
            let limit = DEFAULT_REQUEST_TIMEOUT;
            let all = call(&session, Method::GET, &path, None, "list networks", limit).await?;
            let mut all = items(all);
            // Docker's filter takes a part of the name too.
            all.retain(|n| n["Name"] == name);
            all.sort_by_key(|n| n["Labels"][label.0] != label.1);
            let Some(id) = all.first().and_then(|n| n["Id"].as_str()) else {
                return Ok(None);
            };
            let path = format!("/networks/{}", encode_seg(id));
            let what = format!("inspect network {name}");
            let net = call(&session, Method::GET, &path, None, &what, limit).await?;
            Ok(Some((crate::folder(&session), net)))
        }
        .await;
        session.close().await;
        found
    }

    /// Create the network that `body` describes, and look at it by the ID that Docker gave it. A
    /// name that is taken is an error. When the app closes, the answer is not waited for like that to
    /// another change: a network that Docker makes all the same is found by the next check.
    pub async fn new_network(&self, body: Value) -> Result<(String, Value), ContainerError> {
        let session = self.open_engine_session().await?;
        let made = async {
            let what = "create the network";
            let limit = DEFAULT_REQUEST_TIMEOUT;
            let to = "/networks/create";
            let new = call(&session, Method::POST, to, Some(body), what, limit).await?;
            let id = new["Id"].as_str().unwrap_or_default();
            if id.is_empty() {
                return Err(ContainerError::Failed(format!("{what}: Docker gave no ID")));
            }
            let path = format!("/networks/{}", encode_seg(id));
            let net = call(&session, Method::GET, &path, None, what, limit).await?;
            Ok((crate::folder(&session), net))
        };
        let made = self.closing.ask(made).await;
        session.close().await;
        made.unwrap_or(Err(ContainerError::Cancelled))
    }

    /// Take the container `id` off the network, also when it is stopped.
    pub async fn disconnect(&self, network: &str, id: &str) -> Result<(), ContainerError> {
        let path = format!("/networks/{}/disconnect", encode_seg(network));
        let body = Some(json!({ "Container": id, "Force": true }));
        let what = format!("disconnect {id}");
        let limit = DEFAULT_REQUEST_TIMEOUT;
        self.fence_call(Method::POST, &path, body, &what, limit)
            .await
            .map(drop)
    }

    /// The text of one small file in a container, without the space around it. Empty when it
    /// cannot be read.
    pub async fn small_file(&self, id: &str, file: &str) -> String {
        let Ok(session) = self.open_engine_session().await else {
            return String::new();
        };
        let read = wallet::read_container_file(&session, id, file).await;
        session.close().await;
        let text = read.ok().flatten().unwrap_or_default();
        String::from_utf8_lossy(&text).trim().to_owned()
    }

    /// Run `one` on the engine `on`, and return what it printed. It is removed on every path,
    /// also when this is dropped: the work goes on in a task of its own until then, for
    /// [`HELPER_END`] at most, and that keeps `work`.
    pub async fn run_one_shot(
        &self,
        one: OneShot,
        on: &str,
        work: impl Send + 'static,
    ) -> Result<String, ContainerError> {
        let cancel = CancellationToken::new();
        let _ended = cancel.clone().drop_guard();
        let (engine, on) = (self.clone(), on.to_owned());
        let run = tokio::spawn(async move {
            let _work = work;
            let late = async {
                cancel.cancelled().await;
                tokio::time::sleep(HELPER_END).await;
            };
            tokio::select! {
                biased;
                ran = engine.one_shot(&one, &on, &cancel) => ran,
                () = late => Err(ContainerError::Cancelled),
            }
        });
        run.await
            .unwrap_or_else(|e| Err(ContainerError::Failed(e.to_string())))
    }

    async fn one_shot(
        &self,
        one: &OneShot,
        on: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ContainerError> {
        let cancelled = || ContainerError::Cancelled;
        let session = self.open_engine_session().await?;
        // Its filter would be for the network of another Docker.
        if crate::folder(&session) != on {
            return Err(starting());
        }
        let id = make(&session, one, cancel).await?;
        let ran = if cancel.is_cancelled() {
            Err(cancelled())
        } else {
            one.started.store(true, Ordering::SeqCst);
            let ran = cancel.run_until_cancelled(run(&session, &id, one.limit));
            ran.await.ok_or_else(cancelled).and_then(|ran| ran)
        };
        // By its ID, so that it can never be another one.
        if remove_container_by_name(&session, &id, true, true)
            .await
            .is_err()
            && let Ok(again) = self.open_engine_session().await
        {
            let _ = remove_container_by_name(&again, &id, true, true).await;
            again.close().await;
        }
        session.close().await;
        ran
    }
}

pub(crate) fn starting() -> ContainerError {
    ContainerError::Unavailable(say("go.runtime.lock.starting", &[]))
}

/// Create the container of `one`. Its ID. `cancel` ends what comes before the create. The create
/// itself is waited for: Docker can have made the container, and only the answer says which one it
/// is, so that it can be removed.
async fn make(
    session: &EngineSession,
    one: &OneShot,
    cancel: &CancellationToken,
) -> Result<String, ContainerError> {
    let cancelled = || ContainerError::Cancelled;
    let image = one.body["Image"].as_str().unwrap_or_default();
    let limit = DEFAULT_REQUEST_TIMEOUT;
    let path = format!("/images/{}/json", encode_seg(image));
    let what = "inspect the image";
    let image = async {
        let known = call(session, Method::GET, &path, None, what, limit).await;
        match known {
            Ok(_) => Ok(()),
            Err(_) => pull_image(session, image).await.map(drop),
        }
    };
    let image = cancel.run_until_cancelled(image).await;
    image.ok_or_else(cancelled)??;
    let path = format!("/containers/create?name={}", encode_seg(one.name));
    let what = format!("create {}", one.name);
    let mut again = true;
    loop {
        let room = cancel.run_until_cancelled(make_room(session, one)).await;
        room.ok_or_else(cancelled)??;
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let body = Some(one.body.clone());
        match call(session, Method::POST, &path, body, &what, limit).await {
            // Another process was faster.
            Err(ContainerError::Conflict(_)) if again => again = false,
            made => {
                let id = made?["Id"].as_str().unwrap_or_default().to_owned();
                if id.is_empty() {
                    return Err(ContainerError::Failed(format!("{what}: Docker gave no ID")));
                }
                return Ok(id);
            }
        }
    }
}

/// Remove what an earlier run left under the name. One that another process still needs is waited
/// for, and a container of somebody else stays: then the create fails.
async fn make_room(session: &EngineSession, one: &OneShot) -> Result<(), ContainerError> {
    let until = Instant::now() + one.patience;
    let path = format!("/containers/{}/json", encode_seg(one.name));
    let limit = DEFAULT_REQUEST_TIMEOUT;
    loop {
        let there = match call(session, Method::GET, &path, None, one.name, limit).await {
            Err(ContainerError::NotFound(_)) => return Ok(()),
            there => there?,
        };
        if there["Config"]["Labels"][one.label.0] != one.label.1 {
            return Ok(());
        }
        if !(one.in_use)(&there) || Instant::now() >= until {
            let id = there["Id"].as_str().filter(|id| !id.is_empty());
            // Never by the name, which another one can have by now.
            let id = id.ok_or_else(|| {
                ContainerError::Failed(format!("Docker gave no ID for {}", one.name))
            })?;
            return remove_container_by_name(session, id, true, true).await;
        }
        tokio::time::sleep(HELPER_POLL).await;
    }
}

/// Start the container `id`, wait for its end, and return what it printed. `limit` is for the
/// start and the wait together: it can run before Docker answers the start. What it printed is
/// read after its end, so that takes nothing from its time.
async fn run(session: &EngineSession, id: &str, limit: Duration) -> Result<String, ContainerError> {
    let id = encode_seg(id);
    let start = format!("/containers/{id}/start");
    let what = "start the helper";
    let request = DEFAULT_REQUEST_TIMEOUT;
    let until = Instant::now() + limit;
    call(
        session,
        Method::POST,
        &start,
        None,
        what,
        request.min(limit),
    )
    .await?;
    // It has started, so "not running" is its end, also when that was before this request.
    let wait = format!("/containers/{id}/wait?condition=not-running");
    let what = "wait for the helper";
    let left = until.saturating_duration_since(Instant::now());
    let ended = call(session, Method::POST, &wait, None, what, left).await?;
    let printed = async |stream: &str| {
        let path = format!("/containers/{id}/logs?{stream}=1");
        let read = session.request_bounded(Method::GET, &path, request, MAX_HELPER_LOG);
        let resp = read.await.map_err(map_transport_err)?;
        check_status(&resp, "read the helper's output")?;
        Ok(demux_docker_logs(&resp.body))
    };
    match ended["StatusCode"].as_i64() {
        Some(0) => printed("stdout").await,
        code => {
            let err = printed("stderr").await.unwrap_or_default();
            let err = err.trim();
            let from = err.char_indices().rev().nth(299).map_or(0, |(at, _)| at);
            Err(ContainerError::Failed(format!(
                "the fence helper exited with status {}: {}",
                code.unwrap_or(-1),
                &err[from..]
            )))
        }
    }
}
/// Whether an engine that says this about its version is Podman.
pub(crate) fn names_podman(version: &Value) -> bool {
    let podman = |name: &Value| {
        let name = name.as_str().unwrap_or_default();
        name.to_ascii_lowercase().contains("podman")
    };
    let parts = version["Components"].as_array();
    podman(&version["Platform"]["Name"])
        || parts.is_some_and(|c| c.iter().any(|c| podman(&c["Name"])))
}
