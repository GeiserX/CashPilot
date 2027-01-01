//! The browsers of this worker: containers with Chrome that keep their logins on a volume.
//!
//! What the owner asked for is in [`saved`]. [`converge`] makes one browser match it, and
//! [`guard`] looks at all of them on every guard pass: a browser runs only while this worker can
//! prove its way out, so without a proven fence (or tunnel) it does not start, and it stops when
//! the proof is lost.

mod saved;
mod stream;

pub use saved::{FILENAME, Saved};

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use cashpilot_browser_probe::{Archive, MAX_ARCHIVE, PREFERENCES, Rule, probe};
use cashpilot_browser_runtime::{
    BrowserSpec, IMAGE_REPO, LABEL_BROWSER, LABEL_CHROME_VERSION, Network, Observed,
    container_name, drift, extensions_policy, extensions_tar, profile_volume, scorecard,
};
use cashpilot_desktop_instances::{
    DesktopInstance, ExtensionId, ExtensionState, InstanceId, InstanceStatus, Route,
    SecurityScorecard,
};
use cashpilot_desktop_instances_api::{
    CreateDesktop, DesktopRuntime, Profile, RuntimeError, UpdateDesktop, Words,
};
use cashpilot_lan_fence::{MODE_ON, NETWORK_NAME};
use cashpilot_socket_policy::WRITE_DIR;
use cashpilot_worker_runtime::DockerError;
use serde_json::{Value, json};

use crate::guards::{id_of, label, name_of, status_of};
use crate::lan_fence;
use crate::proxy_tunnel::{gate, sidecar};
use crate::state::{HeldReason, LABEL_DEPLOYED_BY, WorkerState};

/// The most memory one browser gets. It takes only what it needs.
const MEMORY_MB: u32 = 2048;
const STOP_SECONDS: u64 = 10;
/// The image is large, and a pull goes on after a shorter wait ends.
const PULL_WAIT: Duration = Duration::from_secs(30 * 60);
/// After a failed start, the guard tries again this much later. The owner can start it at once.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// For one look, with its turn and its downloads.
const PROBE_WAIT: Duration = Duration::from_secs(30);
/// Between two looks into a running browser's profile.
const PROBE_EVERY: Duration = Duration::from_secs(5 * 60);
const MAX_NAME: usize = 64;
const MAX_BROWSERS: usize = 20;

/// What the worker knows about its browsers and does not write down.
#[derive(Default)]
pub struct Desktops {
    file: Mutex<()>,
    /// One change to one container at a time. Taken before the fence's and the tunnels' locks.
    changes: Mutex<HashMap<InstanceId, Arc<tokio::sync::Mutex<()>>>>,
    live: Mutex<BTreeMap<InstanceId, Live>>,
    /// One look into a profile at a time.
    probing: Arc<tokio::sync::Mutex<()>>,
    /// For tests.
    pub probe_wait: Option<Duration>,
    /// For tests, and for an image built on the box.
    pub image_override: Option<String>,
}

#[derive(Default, Clone)]
struct Live {
    /// Background changes under way.
    working: usize,
    problem: Option<Problem>,
    retry_at: Option<Instant>,
    card: Option<SecurityScorecard>,
    /// What the profile said about each extension, and when it was read.
    extensions: Vec<ExtensionState>,
    probed_at: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Problem {
    /// There is no proven way out.
    Held(Words),
    Failed(Words),
}

impl From<HeldReason> for Words {
    fn from(reason: HeldReason) -> Self {
        Self {
            text: reason.text,
            reason: reason.wire,
        }
    }
}

fn not_fenced(reason: HeldReason) -> RuntimeError {
    RuntimeError::NotFenced(reason.into())
}

impl From<RuntimeError> for Problem {
    fn from(err: RuntimeError) -> Self {
        match err {
            RuntimeError::NotFenced(why) => Self::Held(why),
            other => Self::Failed(other.words().clone()),
        }
    }
}

fn docker(err: DockerError) -> RuntimeError {
    // A 4.0 proxy knows no browser: its rules come from its own image, not from this worker.
    if let DockerError::Api {
        status: 403,
        message,
    } = &err
        && let Some(answer) = message.strip_prefix("sockguard:")
    {
        let answer = json!({ "error": answer });
        return RuntimeError::Internal(
            HeldReason::coded("reason.browser.proxy_refused", answer).into(),
        );
    }
    let error = json!({ "error": err.to_string() });
    match err {
        DockerError::Connect(_) | DockerError::Timeout => RuntimeError::Unavailable(
            HeldReason::coded("reason.browser.docker_silent", error).into(),
        ),
        _ => {
            RuntimeError::Internal(HeldReason::coded("reason.browser.docker_failed", error).into())
        }
    }
}

fn not_found(id: &InstanceId) -> RuntimeError {
    RuntimeError::NotFound(
        HeldReason::coded(
            "reason.browser.not_found",
            json!({ "browser": id.as_str() }),
        )
        .into(),
    )
}

pub fn is_browser(container: &Value) -> bool {
    label(container, LABEL_BROWSER).is_some()
}

/// Which browser a container is. `None` without the label, and when the label names none.
fn browser_id(container: &Value) -> Option<InstanceId> {
    label(container, LABEL_BROWSER).and_then(|raw| InstanceId::new(raw).ok())
}

fn is_active(container: &Value) -> bool {
    matches!(status_of(container), "running" | "restarting" | "paused")
}

fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

impl Desktops {
    fn change_lock(&self, id: &InstanceId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        locks.entry(id.clone()).or_default().clone()
    }

    fn live<T>(&self, id: &InstanceId, change: impl FnOnce(&mut Live) -> T) -> T {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        change(live.entry(id.clone()).or_default())
    }
}

fn image(state: &WorkerState) -> Result<String, RuntimeError> {
    if let Some(image) = &state.desktops.image_override {
        return Ok(image.clone());
    }
    // The same rule as for the tunnel: the build that was released with this worker.
    let tunnel = cashpilot_tunnel_spec::tunnel_image(None, &state.version).map_err(|_| {
        RuntimeError::Conflict(HeldReason::coded("reason.browser.no_image", json!({})).into())
    })?;
    let tag = tunnel.rsplit_once(':').map_or("", |(_, tag)| tag);
    Ok(format!("{IMAGE_REPO}:{tag}"))
}

// ---------------------------------------------------------------------------
// The way out
// ---------------------------------------------------------------------------

fn fence_unread(error: String) -> HeldReason {
    HeldReason::coded("reason.browser.fence_unread", json!({ "error": error }))
}

/// The fence is on and was read back just now. The owner's own bridge does not count: this
/// worker cannot know what its firewall does.
async fn proven_fence(state: &WorkerState) -> Result<Network, HeldReason> {
    if state.proxied_only {
        return Err(HeldReason::coded("reason.browser.needs_proxy", json!({})));
    }
    let mode = lan_fence::resolve_mode(state).await.map_err(fence_unread)?;
    if mode != MODE_ON {
        return Err(HeldReason::coded(
            "reason.browser.fence_off",
            json!({ "mode": mode }),
        ));
    }
    if let Some(problem) = lan_fence::fence_problem_reason(state, "this browser").await {
        let error = problem
            .wire
            .as_ref()
            .and_then(|wire| wire["params"]["error"].as_str());
        return Err(match error {
            Some(error) => fence_unread(error.to_owned()),
            None => HeldReason::coded("reason.browser.fence_missing", json!({})),
        });
    }
    let dns = crate::deploy::resolve_container_dns(state, Some(NETWORK_NAME))
        .map_err(|_| HeldReason::coded("reason.browser.dns_setting", json!({})))?;
    Ok(Network::Fenced {
        name: NETWORK_NAME.to_owned(),
        dns: dns.unwrap_or_default(),
    })
}

fn tunnel_not_ready() -> HeldReason {
    HeldReason::coded("reason.browser.tunnel_not_ready", json!({}))
}

/// The proxy's shared tunnel, up and with its exit read through it. A browser never makes a
/// tunnel: the proxy's login is not here.
async fn proven_tunnel(state: &WorkerState, proxy_id: i64) -> Result<Value, HeldReason> {
    let name = cashpilot_tunnel_spec::shared_tunnel_name(proxy_id, None);
    let found = sidecar::get_container(state, &name).await.map_err(|err| {
        HeldReason::coded(
            "reason.browser.tunnel_unread",
            json!({ "error": err.to_string() }),
        )
    })?;
    let Some(tunnel) = found.filter(|c| sidecar::is_tunnel_for(Some(c), proxy_id, None)) else {
        return Err(HeldReason::coded(
            "reason.browser.tunnel_missing",
            json!({}),
        ));
    };
    if sidecar::ready_run(state, id_of(&tunnel), true)
        .await
        .is_none()
    {
        return Err(tunnel_not_ready());
    }
    Ok(tunnel)
}

async fn proven_way_out(state: &WorkerState, route: Route) -> Result<Network, HeldReason> {
    match route {
        Route::Fenced => proven_fence(state).await,
        Route::Proxy { proxy_id } => {
            proven_tunnel(state, proxy_id)
                .await
                .map(|tunnel| Network::Tunnel {
                    container_id: id_of(&tunnel).to_owned(),
                })
        }
        // A later version saved it.
        Route::Unknown => Err(HeldReason::coded("reason.browser.route_unknown", json!({}))),
    }
}

// ---------------------------------------------------------------------------
// One browser
// ---------------------------------------------------------------------------

fn extension(state: &WorkerState, slug: &str) -> Option<Rule> {
    Rule::from_service(state.catalog.get(slug)?.data())
}

/// The saved extensions that this worker's catalog still has.
fn extensions(state: &WorkerState, saved: &Saved) -> Vec<Rule> {
    saved
        .extensions
        .iter()
        .filter_map(|slug| extension(state, slug))
        .collect()
}

fn extension_ids(state: &WorkerState, saved: &Saved) -> Vec<ExtensionId> {
    extensions(state, saved)
        .into_iter()
        .map(|rule| rule.extension_id)
        .collect()
}

fn known_extensions(state: &WorkerState, slugs: Vec<String>) -> Result<Vec<String>, RuntimeError> {
    let mut known: Vec<String> = Vec::new();
    for slug in slugs {
        if extension(state, &slug).is_none() {
            return Err(RuntimeError::InvalidInput(
                HeldReason::coded(
                    "reason.browser.not_an_extension",
                    json!({ "service": slug }),
                )
                .into(),
            ));
        }
        if !known.contains(&slug) {
            known.push(slug);
        }
    }
    Ok(known)
}

fn spec(
    state: &WorkerState,
    id: &InstanceId,
    network: Network,
) -> Result<BrowserSpec, RuntimeError> {
    Ok(BrowserSpec {
        id: id.clone(),
        image: image(state)?,
        network,
        memory_mb: MEMORY_MB,
        start_url: None,
    })
}

/// The container of browser `id`, and an error when something else has its name.
async fn find(state: &WorkerState, id: &InstanceId) -> Result<Option<Value>, RuntimeError> {
    let name = container_name(id);
    let found = sidecar::get_container(state, &name).await.map_err(docker)?;
    match found {
        Some(c) if label(&c, LABEL_BROWSER) != Some(id.as_str()) => Err(RuntimeError::Conflict(
            HeldReason::coded("reason.browser.name_taken", json!({ "name": name })).into(),
        )),
        found => Ok(found),
    }
}

async fn stop(state: &WorkerState, container: &Value) -> Result<(), RuntimeError> {
    if !is_active(container) {
        return Ok(());
    }
    let done = state
        .docker
        .stop_container(id_of(container), Some(STOP_SECONDS))
        .await;
    state.record_docker_result(&done);
    match done {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(err) => Err(docker(err)),
    }
}

/// Removes the container and the volume with its extension list. The profile has a name, so it
/// stays.
async fn remove(state: &WorkerState, container: &Value) -> Result<(), RuntimeError> {
    stop(state, container).await?;
    match state
        .docker
        .remove_container_and_anonymous_volumes(id_of(container))
        .await
    {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(err) => Err(docker(err)),
    }
}

async fn has_image(state: &WorkerState, image: &str) -> Result<bool, RuntimeError> {
    match state.docker.inspect_image_id(image).await {
        Ok(_) => Ok(true),
        Err(DockerError::NotFound(_)) => Ok(false),
        Err(err) => Err(docker(err)),
    }
}

async fn pull(state: &WorkerState, image: &str) -> Result<(), RuntimeError> {
    let pulled = state.pull_image_shared(image, PULL_WAIT).await;
    pulled.map_err(|err| {
        let params = json!({ "image": image, "error": err.to_string() });
        RuntimeError::Unavailable(HeldReason::coded("reason.browser.pull_failed", params).into())
    })
}

fn unreadable(err: impl std::fmt::Display) -> HeldReason {
    HeldReason::coded(
        "reason.browser.container_unread",
        json!({ "error": err.to_string() }),
    )
}

/// Makes the container of `id` match what is saved, and starts it when it should run.
async fn converge(state: &WorkerState, id: &InstanceId) -> Result<(), RuntimeError> {
    let wanted = || -> Result<Option<Saved>, RuntimeError> {
        Ok(saved::read(state)?.remove(id).filter(|saved| saved.running))
    };
    if wanted()?.is_none() {
        return Ok(());
    }
    // Without the lock, so that a stop does not wait for a large download.
    let image = image(state)?;
    if !has_image(state, &image).await? {
        pull(state, &image).await?;
    }

    let lock = state.desktops.change_lock(id);
    let _change = lock.lock().await;
    let Some(saved) = wanted()? else {
        return Ok(());
    };
    if saved.route == Route::Fenced && !state.proxied_only {
        // Puts the fence in place when it is not, as before any other start.
        lan_fence::network_for_deploy(state).await.map_err(|err| {
            not_fenced(HeldReason::coded(
                "reason.browser.fence_failed",
                json!({ "error": err }),
            ))
        })?;
    }
    let network = proven_way_out(state, saved.route)
        .await
        .map_err(not_fenced)?;
    let spec = spec(state, id, network)?;

    let mut container = find(state, id).await?;
    if let Some(old) = &container {
        let changed =
            drift(old, &spec).map_err(|err| RuntimeError::Internal(unreadable(err).into()))?;
        if !changed.is_empty() {
            remove(state, old).await?;
            container = None;
        } else if is_active(old) {
            return Ok(());
        }
    }
    let cid = match container {
        Some(container) => id_of(&container).to_owned(),
        None => create(state, id, &spec).await?,
    };
    let policy = extensions_tar(&extension_ids(state, &saved));
    state
        .docker
        .put_archive(&cid, WRITE_DIR, policy.into())
        .await
        .map_err(docker)?;
    start(state, &cid, &spec.network).await
}

fn is_our_volume(volume: &Value, id: &InstanceId) -> bool {
    let label = |name: &str| volume["Labels"].get(name).and_then(Value::as_str);
    label(LABEL_DEPLOYED_BY) == Some("worker") && label(LABEL_BROWSER) == Some(id.as_str())
}

fn foreign_volume(name: &str) -> RuntimeError {
    RuntimeError::Conflict(
        HeldReason::coded("reason.browser.volume_taken", json!({ "name": name })).into(),
    )
}

/// Whether the browser's profile volume is there, and an error when the one with its name is
/// not ours. Such a volume is never used and never removed.
async fn owns_volume(state: &WorkerState, id: &InstanceId) -> Result<bool, RuntimeError> {
    let name = profile_volume(id);
    match state.docker.inspect_volume(&name).await {
        Ok(volume) if is_our_volume(&volume, id) => Ok(true),
        Ok(_) => Err(foreign_volume(&name)),
        Err(DockerError::NotFound(_)) => Ok(false),
        Err(err) => Err(docker(err)),
    }
}

async fn create(
    state: &WorkerState,
    id: &InstanceId,
    spec: &BrowserSpec,
) -> Result<String, RuntimeError> {
    let labels = json!({
        "cashpilot.managed": "true",
        LABEL_DEPLOYED_BY: "worker",
        LABEL_BROWSER: id.as_str(),
    });
    // Before the container: the socket proxy refuses one that names a volume it does not know.
    let name = profile_volume(id);
    if !owns_volume(state, id).await? {
        let made = state
            .docker
            .create_volume(&name, &labels)
            .await
            .map_err(docker)?;
        // Docker answers with the volume that is there when somebody else was faster.
        if !is_our_volume(&made, id) {
            return Err(foreign_volume(&name));
        }
    }
    state.docker.create_browser(spec).await.map_err(docker)
}

/// Starts the container, and stops it again when it did not come up on its network.
async fn start(state: &WorkerState, cid: &str, network: &Network) -> Result<(), RuntimeError> {
    let tunnel_run = match network {
        Network::Tunnel { container_id } => Some((
            container_id,
            sidecar::ready_run(state, container_id, true)
                .await
                .ok_or_else(|| not_fenced(tunnel_not_ready()))?,
        )),
        Network::Fenced { .. } => None,
    };
    let started = state.docker.start_container(cid).await;
    state.record_docker_result(&started);
    let problem = match (&started, &tunnel_run) {
        (Err(err), _) => Some(docker(err.clone())),
        (Ok(()), Some((tunnel, run))) => {
            let same = sidecar::same_run(state, tunnel, run).await
                && match sidecar::get_container(state, tunnel).await {
                    Ok(Some(t)) => {
                        !gate::is_isolated(Some(&t)) || gate::gate_serves(state, &t, true).await
                    }
                    _ => false,
                };
            (!same).then(|| {
                not_fenced(HeldReason::coded(
                    "reason.browser.tunnel_restarted",
                    json!({}),
                ))
            })
        }
        (Ok(()), None) => lan_fence::started_unattached_reason(state, cid, Some(MODE_ON))
            .await
            .map(|reason| {
                let wire = reason.wire.unwrap_or_default();
                not_fenced(match wire["code"].as_str() {
                    Some("reason.held.exited_after_start") => {
                        HeldReason::coded("reason.browser.exited", json!({}))
                    }
                    Some("reason.held.no_address") => {
                        HeldReason::coded("reason.browser.no_address", json!({}))
                    }
                    _ => unreadable(wire["params"]["error"].as_str().unwrap_or(&reason.text)),
                })
            }),
    };
    let Some(problem) = problem else {
        return Ok(());
    };
    // Also after an error: a start that Docker did not answer may still happen.
    let _ = state.docker.stop_container(cid, Some(STOP_SECONDS)).await;
    Err(problem)
}

/// Runs [`converge`] in the background and keeps what went wrong for the page.
fn kick(state: &Arc<WorkerState>, id: &InstanceId) {
    in_background(state, id, false);
}

fn in_background(state: &Arc<WorkerState>, id: &InstanceId, newest_image: bool) {
    let (state, id) = (state.clone(), id.clone());
    state.desktops.live(&id, |live| live.working += 1);
    let task = tokio::spawn({
        let state = state.clone();
        async move {
            // Also after a panic, or the page would say "starting" for ever.
            let _done = Working {
                state: &state,
                id: &id,
            };
            let mut result = Ok(());
            if newest_image {
                result = take_newest_image(&state, &id).await;
            }
            if result.is_ok() {
                result = converge(&state, &id).await;
            }
            if let Err(err) = &result {
                log(&format!("WARNING: The browser {id} did not start: {err}"));
            }
            state.desktops.live(&id, |live| {
                live.retry_at = result.is_err().then(|| Instant::now() + RETRY_AFTER);
                live.problem = result.err().map(Problem::from);
            });
        }
    });
    state.track_background_round(task);
}

/// Pulls the image, and removes the container when it was made from an older build.
async fn take_newest_image(state: &WorkerState, id: &InstanceId) -> Result<(), RuntimeError> {
    let image = image(state)?;
    pull(state, &image).await?;
    let lock = state.desktops.change_lock(id);
    let _change = lock.lock().await;
    let Some(container) = find(state, id).await? else {
        return Ok(());
    };
    let newest = state
        .docker
        .inspect_image_id(&image)
        .await
        .map_err(docker)?;
    if container.get("Image").and_then(Value::as_str) != Some(newest.as_str()) {
        remove(state, &container).await?;
    }
    Ok(())
}

struct Working<'a> {
    state: &'a WorkerState,
    id: &'a InstanceId,
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        self.state.desktops.live(self.id, |live| live.working -= 1);
    }
}

// ---------------------------------------------------------------------------
// The guard
// ---------------------------------------------------------------------------

/// Every guard pass: stop each browser without a proven way out, and start the ones that
/// should run and can.
pub async fn guard(state: &Arc<WorkerState>) {
    let filters = json!({ "label": [LABEL_BROWSER] });
    let listed = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&listed);
    let Ok(mut listed) = listed else {
        return;
    };
    // The filter is the word of Docker, of Podman or of a proxy in between. This guard stops what
    // it has no record of, so it looks at each label itself: a wrong stop costs the owner money.
    listed.retain(|item| browser_id(item).is_some());
    let saved = saved::read(state);
    if listed.is_empty() && saved.as_ref().is_ok_and(BTreeMap::is_empty) {
        return;
    }
    // One look for every browser of this pass. Each proxy has its own tunnel.
    let mut ways: Vec<(Route, Result<Network, HeldReason>)> = Vec::new();
    let mut running: Vec<InstanceId> = Vec::new();

    for item in &listed {
        let container = match state.docker.inspect_container(id_of(item)).await {
            Ok(container) => container,
            Err(DockerError::NotFound(_)) => continue,
            // The list said enough to stop it, and not enough to prove it.
            Err(_) => item.clone(),
        };
        if !is_active(&container) {
            continue;
        }
        let Some(id) = browser_id(&container) else {
            continue;
        };
        if let Ok(saved) = &saved
            && saved.get(&id).is_some_and(|entry| !entry.running)
        {
            // A stop that Docker did not finish.
            let _ = stop(state, &container).await;
            continue;
        }
        let problem = match saved.as_ref().map(|all| all.get(&id)) {
            Ok(Some(entry)) => {
                let way = way_out(state, &mut ways, entry.route).await;
                check(state, &id, entry, &container, way).await.err()
            }
            Err(err) => Some(err.words().clone()),
            Ok(None) => Some(HeldReason::coded("reason.browser.no_record", json!({})).into()),
        };
        let Some(problem) = problem else {
            state.desktops.live(&id, |live| {
                if matches!(live.problem, Some(Problem::Held(_))) {
                    live.problem = None;
                }
            });
            let due = state.desktops.live(&id, |live| {
                live.probed_at.is_none_or(|at| at.elapsed() >= PROBE_EVERY)
            });
            if due && let Some(entry) = saved.as_ref().ok().and_then(|all| all.get(&id)) {
                // In the background: nothing an extension writes may hold up this guard.
                state
                    .desktops
                    .live(&id, |live| live.probed_at = Some(Instant::now()));
                let (state, id) = (state.clone(), id.clone());
                let rules = extensions(&state, entry);
                let round = state.clone();
                round.track_background_round(tokio::spawn(async move {
                    probe_extensions(&state, &id, rules, &container).await;
                }));
            }
            running.push(id);
            continue;
        };
        // No lock here: a browser without a fence does not wait for another change.
        log(&format!(
            "WARNING: Stopping {}: {problem}",
            name_of(&container)
        ));
        let stopped = stop(state, &container).await;
        let text = match stopped {
            Ok(()) => problem,
            Err(err) => HeldReason::coded(
                "reason.browser.not_stopped",
                json!({ "error": err.to_string() }),
            )
            .into(),
        };
        state.desktops.live(&id, |live| {
            live.problem = Some(Problem::Held(text));
            live.card = None;
        });
    }

    for (id, entry) in saved.unwrap_or_default() {
        if !entry.running || running.contains(&id) {
            continue;
        }
        let due = state.desktops.live(&id, |live| {
            live.working == 0 && live.retry_at.is_none_or(|at| at <= Instant::now())
        });
        if !due {
            continue;
        }
        if entry.route == Route::Fenced
            && !state.proxied_only
            && matches!(lan_fence::resolve_mode(state).await, Ok(MODE_ON))
        {
            // The start itself puts the fence back.
            kick(state, &id);
            continue;
        }
        match way_out(state, &mut ways, entry.route).await {
            Ok(_) => kick(state, &id),
            Err(why) => state.desktops.live(&id, |live| {
                live.problem = Some(Problem::Held(why.clone().into()));
            }),
        }
    }
}

async fn way_out<'a>(
    state: &WorkerState,
    ways: &'a mut Vec<(Route, Result<Network, HeldReason>)>,
    route: Route,
) -> &'a Result<Network, HeldReason> {
    let at = match ways.iter().position(|(known, _)| *known == route) {
        Some(at) => at,
        None => {
            ways.push((route, proven_way_out(state, route).await));
            ways.len() - 1
        }
    };
    &ways[at].1
}

/// Why this running browser must stop, and otherwise its new scorecard.
async fn check(
    state: &WorkerState,
    id: &InstanceId,
    saved: &Saved,
    container: &Value,
    way: &Result<Network, HeldReason>,
) -> Result<Option<SecurityScorecard>, Words> {
    let network = way.clone()?;
    let mut spec = spec(state, id, network).map_err(|err| err.words().clone())?;
    // A newer image waits for the next start. It is no reason to stop.
    if let Some(image) = container.pointer("/Config/Image").and_then(Value::as_str) {
        image.clone_into(&mut spec.image);
    }
    let changed: Vec<&str> = drift(container, &spec)
        .map_err(unreadable)?
        .into_iter()
        .filter(|change| change.breaks_fence)
        .map(|change| change.field)
        .collect();
    if !changed.is_empty() {
        let fields = json!({ "fields": changed.join(", ") });
        return Err(HeldReason::coded("reason.browser.changed", fields).into());
    }
    let observed = Observed {
        network_proven: Some(true),
        socket_proxy: Some(crate::read_routes::proxy_policy_current(state) == Some(true)),
        policy_matches: policy_matches(state, saved, container).await,
    };
    let card = scorecard(container, &spec, observed, now());
    state.desktops.live(id, |live| live.card = card.clone());
    Ok(card)
}

/// What Docker gave for one file of a profile.
enum Read {
    Tar(bytes::Bytes),
    Missing,
    Unreadable,
}

impl Read {
    fn archive(&self) -> Archive<'_> {
        match self {
            Self::Tar(tar) => Archive::Tar(tar),
            Self::Missing => Archive::Missing,
            Self::Unreadable => Archive::Unreadable,
        }
    }
}

/// Reads, then looks at what was read on a blocking thread, one at a time. `None` after `wait`,
/// which covers the wait for the turn as well.
///
/// Nobody can stop a blocking thread. It keeps the turn until it really ends, so a stuck one
/// leaves the others without an answer and never gets a second one beside it.
async fn in_turn<R: Send + 'static, T: Send + 'static>(
    turns: &Arc<tokio::sync::Mutex<()>>,
    wait: Duration,
    read: impl Future<Output = R>,
    look: impl FnOnce(R) -> T + Send + 'static,
) -> Option<T> {
    let looked = tokio::time::timeout(wait, async {
        let turn = turns.clone().lock_owned().await;
        let files = read.await;
        let look = move || {
            let _turn = turn;
            look(files)
        };
        tokio::task::spawn_blocking(look).await.ok()
    });
    looked.await.ok().flatten()
}

/// Looks into the profile for each extension: is it there, and is somebody signed in.
///
/// An extension can write these files, so they may hold anything and may never end. The worker
/// looks into one profile at a time, away from its other work, and gives up after a while.
async fn probe_extensions(
    state: &WorkerState,
    id: &InstanceId,
    rules: Vec<Rule>,
    container: &Value,
) {
    let unknown: Vec<ExtensionState> = rules.iter().map(Rule::unprobed).collect();
    let wait = state.desktops.probe_wait.unwrap_or(PROBE_WAIT);
    let read_all = async {
        let read = async |path: &str| {
            let file = state
                .docker
                .get_archive(id_of(container), path, MAX_ARCHIVE);
            match file.await {
                Ok(tar) => Read::Tar(tar),
                Err(DockerError::NotFound(_)) => Read::Missing,
                Err(_) => Read::Unreadable,
            }
        };
        let preferences = match rules.is_empty() {
            true => Read::Missing,
            false => read(PREFERENCES).await,
        };
        let mut files = Vec::new();
        for rule in rules {
            let store = match rule.sign_in {
                Some(_) => read(&rule.store_path()).await,
                None => Read::Missing,
            };
            files.push((rule, store));
        }
        (preferences, files)
    };
    let look = |(preferences, files): (Read, Vec<(Rule, Read)>)| -> Vec<ExtensionState> {
        files
            .iter()
            .map(|(rule, store)| probe(rule, preferences.archive(), store.archive(), now()))
            .collect()
    };
    let found = in_turn(&state.desktops.probing, wait, read_all, look).await;
    let found = found.unwrap_or(unknown);
    state.desktops.live(id, |live| {
        live.extensions = found;
        live.probed_at = Some(Instant::now());
    });
}

/// The extension list in the container, read back. `None` when it could not be read.
async fn policy_matches(state: &WorkerState, saved: &Saved, container: &Value) -> Option<bool> {
    let ids = extension_ids(state, saved);
    let written = extensions_tar(&ids);
    let name = String::from_utf8_lossy(&written[..100]);
    let path = format!("{WRITE_DIR}/{}", name.trim_end_matches('\0'));
    let read = state
        .docker
        .get_archive(id_of(container), &path, 64 * 1024)
        .await
        .ok()?;
    let policy = extensions_policy(&ids).into_bytes();
    let members = crate::tar::members(&read, false).ok()?;
    let [file] = members.as_slice() else {
        return Some(false);
    };
    Some(file.is_file() && crate::tar::data(&read, file).ok()? == policy)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

// ---------------------------------------------------------------------------
// The API
// ---------------------------------------------------------------------------

/// The routes that manage browsers. The caller puts the key check in front.
pub fn routes(state: Arc<WorkerState>) -> Router {
    cashpilot_desktop_instances_api::worker_routes(Arc::new(Runtime(state.clone())))
        .merge(stream::routes(state))
}

pub struct Runtime(pub Arc<WorkerState>);

impl Runtime {
    fn saved(&self, id: &InstanceId) -> Result<Saved, RuntimeError> {
        saved::read(&self.0)?
            .remove(id)
            .ok_or_else(|| not_found(id))
    }

    async fn view(&self, id: &InstanceId, saved: Saved) -> Result<DesktopInstance, RuntimeError> {
        let state = &self.0;
        let mut live = state.desktops.live(id, |live| live.clone());
        let container = match find(state, id).await {
            // Something else has its name. That must not hide the other browsers.
            Err(RuntimeError::Conflict(why)) => {
                live.problem = Some(Problem::Failed(why));
                None
            }
            found => found?,
        };
        let is_up = container.as_ref().is_some_and(is_active);
        let (status, status_detail) = match live.problem {
            _ if live.working > 0 => (InstanceStatus::Starting, None),
            _ if is_up => (InstanceStatus::Running, None),
            Some(Problem::Held(why)) => (InstanceStatus::Held, Some(why)),
            Some(Problem::Failed(why)) => (InstanceStatus::Error, Some(why)),
            None if saved.running => (InstanceStatus::Starting, None),
            None => (InstanceStatus::Stopped, None),
        };
        let (status_detail, status_reason) =
            status_detail.map_or((None, None), |why: Words| (Some(why.text), why.reason));
        let created_from = container.as_ref().map(sidecar::image_of);
        Ok(DesktopInstance {
            id: id.clone(),
            status,
            status_detail,
            status_reason,
            route: saved.route,
            extensions: extensions(state, &saved)
                .into_iter()
                .map(|rule| {
                    let known = live.extensions.iter().find(|known| {
                        known.slug == rule.slug && known.extension_id == rule.extension_id
                    });
                    known.cloned().unwrap_or_else(|| rule.unprobed())
                })
                .collect(),
            security: live.card.filter(|_| is_up),
            chrome_version: container
                .as_ref()
                .and_then(|c| label(c, LABEL_CHROME_VERSION))
                .map(str::to_owned),
            warnings: Vec::new(),
            update_available: created_from
                .is_some_and(|used| image(state).is_ok_and(|newest| newest != used)),
            name: saved.name,
        })
    }

    /// Saves the change, then takes the container down for it. It comes up again when it should
    /// run.
    async fn change(
        &self,
        id: &InstanceId,
        change: impl FnOnce(&mut Saved),
    ) -> Result<DesktopInstance, RuntimeError> {
        let state = &self.0;
        let lock = state.desktops.change_lock(id);
        let saved = {
            let _change = lock.lock().await;
            let saved = saved::change(state, |all| {
                let saved = all.get_mut(id).ok_or_else(|| not_found(id))?;
                change(saved);
                Ok(saved.clone())
            })?;
            if let Some(container) = find(state, id).await? {
                stop(state, &container).await?;
            }
            state.desktops.live(id, |live| {
                live.problem = None;
                live.retry_at = None;
                live.card = None;
                live.probed_at = None;
            });
            saved
        };
        if saved.running {
            kick(state, id);
        }
        self.view(id, saved).await
    }
}

fn name(raw: &str) -> Result<String, RuntimeError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        let params = json!({ "max": MAX_NAME });
        return Err(RuntimeError::InvalidInput(
            HeldReason::coded("reason.browser.name_length", params).into(),
        ));
    }
    Ok(name.to_owned())
}

#[async_trait]
impl DesktopRuntime for Runtime {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError> {
        let mut all = Vec::new();
        for (id, saved) in saved::read(&self.0)? {
            all.push(self.view(&id, saved).await?);
        }
        Ok(all)
    }

    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.view(id, self.saved(id)?).await
    }

    async fn create(&self, request: CreateDesktop) -> Result<DesktopInstance, RuntimeError> {
        let state = &self.0;
        let entry = Saved {
            name: name(&request.name)?,
            route: request.route,
            extensions: known_extensions(state, request.extensions)?,
            running: true,
        };
        // Said now, while the person looks, and checked again by the start.
        proven_way_out(state, entry.route)
            .await
            .map_err(not_fenced)?;
        let id = saved::change(state, |all| {
            if all.len() >= MAX_BROWSERS {
                let params = json!({ "max": MAX_BROWSERS });
                return Err(RuntimeError::Conflict(
                    HeldReason::coded("reason.browser.too_many", params).into(),
                ));
            }
            let id = match request.id {
                Some(id) if all.contains_key(&id) => {
                    let params = json!({ "browser": id.as_str() });
                    return Err(RuntimeError::Conflict(
                        HeldReason::coded("reason.browser.exists", params).into(),
                    ));
                }
                Some(id) => id,
                None => free_id(all),
            };
            all.insert(id.clone(), entry.clone());
            Ok(id)
        })?;
        kick(state, &id);
        self.view(&id, entry).await
    }

    async fn update(
        &self,
        id: &InstanceId,
        request: UpdateDesktop,
    ) -> Result<DesktopInstance, RuntimeError> {
        let new_name = request.name.as_deref().map(name).transpose()?;
        let old = self.saved(id)?;
        let route = request.route.unwrap_or(old.route);
        if route == old.route {
            let saved = saved::change(&self.0, |all| {
                let saved = all.get_mut(id).ok_or_else(|| not_found(id))?;
                if let Some(name) = new_name {
                    saved.name = name;
                }
                Ok(saved.clone())
            })?;
            return self.view(id, saved).await;
        }
        proven_way_out(&self.0, route).await.map_err(not_fenced)?;
        self.change(id, |saved| {
            saved.route = route;
            if let Some(name) = new_name {
                saved.name = name;
            }
        })
        .await
    }

    async fn start(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        let saved = self.saved(id)?;
        proven_way_out(&self.0, saved.route)
            .await
            .map_err(not_fenced)?;
        let saved = saved::change(&self.0, |all| {
            let saved = all.get_mut(id).ok_or_else(|| not_found(id))?;
            saved.running = true;
            Ok(saved.clone())
        })?;
        kick(&self.0, id);
        self.view(id, saved).await
    }

    async fn stop(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |saved| saved.running = false).await
    }

    async fn update_image(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        let saved = self.saved(id)?;
        in_background(&self.0, id, true);
        self.view(id, saved).await
    }

    async fn set_extensions(
        &self,
        id: &InstanceId,
        slugs: Vec<String>,
    ) -> Result<DesktopInstance, RuntimeError> {
        let slugs = known_extensions(&self.0, slugs)?;
        self.change(id, |saved| saved.extensions = slugs).await
    }

    async fn verify(&self, id: &InstanceId) -> Result<Option<SecurityScorecard>, RuntimeError> {
        let state = &self.0;
        let saved = self.saved(id)?;
        let Some(container) = find(state, id).await?.filter(is_active) else {
            return Ok(None);
        };
        let way = proven_way_out(state, saved.route).await;
        match check(state, id, &saved, &container, &way).await {
            Ok(card) => {
                probe_extensions(state, id, extensions(state, &saved), &container).await;
                Ok(card)
            }
            Err(why) => {
                // Not the guard's next pass: it must not run now.
                stop(state, &container).await?;
                state.desktops.live(id, |live| {
                    live.problem = Some(Problem::Held(why.clone()));
                    live.card = None;
                });
                Err(RuntimeError::NotFenced(why))
            }
        }
    }

    async fn delete(&self, id: &InstanceId, profile: Profile) -> Result<(), RuntimeError> {
        let state = &self.0;
        let lock = state.desktops.change_lock(id);
        let _change = lock.lock().await;
        // Off first: if a step below fails, the browser is still listed and does not run.
        saved::change(state, |all| {
            all.get_mut(id).ok_or_else(|| not_found(id))?.running = false;
            Ok(())
        })?;
        if let Some(container) = find(state, id).await? {
            remove(state, &container).await?;
        }
        if profile == Profile::Delete && owns_volume(state, id).await? {
            state
                .docker
                .remove_volume(&profile_volume(id))
                .await
                .map_err(docker)?;
        }
        saved::change(state, |all| {
            all.remove(id);
            Ok(())
        })?;
        let mut live = state
            .desktops
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A start still in the background ends by itself, and needs its counter.
        if live.get(id).is_some_and(|live| live.working == 0) {
            live.remove(id);
        }
        Ok(())
    }
}

/// `default`, then `browser-2` and on.
fn free_id(taken: &BTreeMap<InstanceId, Saved>) -> InstanceId {
    std::iter::once(InstanceId::default_id())
        .chain((2..).filter_map(|n| InstanceId::new(format!("browser-{n}")).ok()))
        .find(|id| !taken.contains_key(id))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look that is stuck costs the next ones their answer and not more: none of them starts
    /// beside it, and none waits longer than its own limit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stuck_look_keeps_its_turn_until_it_ends() {
        let turns = Arc::new(tokio::sync::Mutex::new(()));
        let wait = Duration::from_millis(100);
        let (release, stuck) = std::sync::mpsc::channel::<()>();
        let first = in_turn(&turns, wait, async {}, move |()| stuck.recv().is_ok());
        assert_eq!(first.await, None);

        let started = Instant::now();
        let next = (0..20).map(|_| {
            let turns = turns.clone();
            tokio::spawn(async move { in_turn(&turns, wait, async {}, |()| ()).await })
        });
        for next in next.collect::<Vec<_>>() {
            assert_eq!(next.await.unwrap(), None, "a second look ran beside it");
        }
        assert!(started.elapsed() < Duration::from_secs(5));

        release.send(()).unwrap();
        let after = in_turn(&turns, Duration::from_secs(20), async {}, |()| "looked");
        assert_eq!(after.await, Some("looked"));
    }
}
