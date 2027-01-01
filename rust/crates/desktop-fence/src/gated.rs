//! Port of Go `internal/runtime/fence_gated_start.go` (R39, the guard half): a
//! fence-gated earner (Mysterium) has no Docker restart policy, so CashPilot starts it
//! itself, only right after it applied the LAN fence. The record of the user's stops
//! (a file in the app's data folder), the containers that wait for the fence, their
//! start under each service's lock, the guard's decision, and the move of an older
//! node off Docker's restart policy. The reconcile that applies the fence calls
//! [`GatedStarts::start_gated`] and [`GatedStarts::pin_gated_restart`]; the guard's
//! "run a reconcile" is the caller's, from [`GatedStarts::guard`].

use crate::docker::{Docker, DockerError, LABEL_SERVICE, Summary, first_name, listed};
use crate::lanfence::{
    FENCE_MODE_ON, FenceEarner, FenceStatus, behind_filter, earner_from_summary, fenced_alone,
    is_gated, not_behind_filter,
};
use cashpilot_desktop_app::{
    ContainerError, FilteredNetwork, HeldSlug, OpenDeploys, Settled, SlugLocker, StartedBy,
    unsettled,
};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_runtime::service_lock::{ServiceLock, ServiceLocks};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Go fence_gated_start.go:53.
pub const FENCE_GUARD: Duration = Duration::from_secs(30);
/// Go `MaxStopGrace` (fence_gated_start.go:325).
pub const MAX_STOP_GRACE: Duration = Duration::from_secs(10 * 60);
/// Go `heldChangeBound` (fence_gated_start.go:333).
pub const HELD_CHANGE_BOUND: Duration = Duration::from_secs(2 * 60 + MAX_STOP_GRACE.as_secs());

/// Go `fence.stoppedPath` / `stoppedMem` under `stoppedMu`: the fence-gated
/// containers the user stopped. With no file the record lives only in memory. With one, the
/// memory has the stops that could not be written, so that the guard knows them too.
#[derive(Default)]
pub struct StopRecord {
    /// Locked after `to_clear` where both are.
    inner: Mutex<(Option<PathBuf>, BTreeSet<String>)>,
    /// The stops that the user took back, and the file still has them.
    pub(crate) to_clear: Mutex<BTreeSet<String>>,
    /// `None` only in tests of the file itself.
    locker: Option<SlugLocker>,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl StopRecord {
    /// The list for the time of one change: every process that uses the data folder writes it.
    fn alone(&self) -> Result<Option<ServiceLock>, String> {
        let Some(locker) = &self.locker else {
            return Ok(None);
        };
        let locks = locker.folder().map_err(|e| e.to_string())?;
        let lock = locks.map(ServiceLocks::lock_stop_list).transpose();
        lock.map_err(|e| e.to_string())
    }

    /// Go `SetGatedStoppedFile`.
    pub fn set_file(&self, path: PathBuf) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).0 = Some(path);
    }

    /// Go `userStopped`: an error means nothing may be started.
    pub fn read(&self) -> Result<BTreeSet<String>, String> {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names = read_file(g.0.as_deref())?;
        names.extend(g.1.iter().cloned());
        Ok(names)
    }

    /// Save the stops that could not be saved before, so that they still count after the next
    /// start of the app. Nobody can take one back meanwhile.
    fn save_left(&self) {
        let mut to_clear = self.to_clear.lock().unwrap_or_else(PoisonError::into_inner);
        let left = {
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            // Without a file they are in memory anyway.
            g.0.as_ref().and_then(|_| g.1.first().cloned())
        };
        // One save has all of them. The user was told when the first one failed.
        if let Some(name) = left {
            let _ = self.note(&mut to_clear, &name, true);
        }
    }

    /// Try once more to clear the stop of `name`. `None`: that is not wanted, or a stop was noted
    /// since. Nobody can note one between this look and the clearing.
    pub fn clear_again(&self, name: &str) -> Option<Result<bool, String>> {
        let mut to_clear = self.to_clear.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = to_clear.contains(name);
        wanted.then(|| self.note(&mut to_clear, name, false))
    }

    #[cfg(all(test, unix))]
    fn still_to_clear(&self, name: &str) -> bool {
        self.to_clear
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(name)
    }

    /// Go `markStopped`: records (`stopped`) or clears the user's stop of `name`. Answers
    /// whether that changed the record.
    pub fn mark(&self, name: &str, stopped: bool) -> Result<bool, String> {
        self.note(
            &mut self.to_clear.lock().unwrap_or_else(PoisonError::into_inner),
            name,
            stopped,
        )
    }

    /// [`Self::mark`], with the lock on `to_clear` held from the look to the end.
    fn note(
        &self,
        to_clear: &mut BTreeSet<String>,
        name: &str,
        stopped: bool,
    ) -> Result<bool, String> {
        // This is the newest wish.
        let took_back = to_clear.remove(name);
        let done = self.save(name, stopped);
        if !stopped && done.is_err() {
            to_clear.insert(name.to_owned());
        }
        done.map(|changed| changed || took_back)
    }

    fn save(&self, name: &str, stopped: bool) -> Result<bool, String> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // In memory first: that part cannot fail.
        let in_memory = if stopped {
            !g.1.insert(name.to_owned())
        } else {
            g.1.remove(name)
        };
        // From the read to the rename, or a change of the other process is lost.
        let _list = match &g.0 {
            Some(_) => self.alone()?,
            None => None,
        };
        let written = read_file(g.0.as_deref())?;
        let changed = (in_memory || written.contains(name)) != stopped;
        let mut names: BTreeSet<String> = written.union(&g.1).cloned().collect();
        if !stopped {
            names.remove(name);
        }
        let Some(path) = g.0.clone() else {
            return Ok(changed);
        };
        if names == written {
            g.1.clear();
            return Ok(changed);
        }
        // BTreeSet is sorted, as Go's sort.Strings.
        let body = names.iter().fold(String::new(), |mut b, n| {
            b.push_str(n);
            b.push('\n');
            b
        });
        // Written whole and renamed into place (Go os.CreateTemp, 0600).
        let dir = path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let tmp = dir.join(format!(
            ".fence-gated-stopped-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let written = opts
            .open(&tmp)
            .and_then(|mut f| f.write_all(body.as_bytes()).map(|()| f))
            .and_then(|f| f.sync_all());
        if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        cashpilot_desktop_app::sync_dir(&dir).map_err(|e| e.to_string())?;
        g.1.clear();
        Ok(changed)
    }
}

fn read_file(path: Option<&Path>) -> Result<BTreeSet<String>, String> {
    let Some(path) = path else {
        return Ok(BTreeSet::new());
    };
    match cashpilot_desktop_app::if_there(path, std::fs::read(path)) {
        Ok(Some(raw)) => Ok(String::from_utf8_lossy(&raw)
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()),
        Ok(None) => Ok(BTreeSet::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// The containers that were stopped on purpose.
pub struct Stops {
    /// By name, from the [`StopRecord`].
    pub(crate) names: BTreeSet<String>,
    /// By ID, from [`Docker::open_stops`].
    pub(crate) ids: BTreeSet<String>,
}

/// Go `containerLabel`: the name without Docker's leading slash.
pub fn container_label(c: &Summary) -> String {
    first_name(&c.names)
}

/// Go `serviceLabels`: containers by service, each once, sorted.
pub fn service_labels(nodes: &[Summary]) -> Vec<String> {
    nodes
        .iter()
        .map(|c| match c.labels.get(LABEL_SERVICE) {
            Some(s) if !s.is_empty() => s.clone(),
            _ => container_label(c),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Go `errNotWaiting` and the other errors of `startWaiting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartWaiting {
    NotWaiting,
    Failed(String),
}

/// Go `FenceStatus.Waiting` as `serviceLabels` leaves it: no waiting earner is a nil
/// slice, written as JSON null.
fn waiting_field(labels: Vec<String>) -> Option<Vec<String>> {
    (!labels.is_empty()).then_some(labels)
}

/// The parts of a listed container the fence decides on.
pub(crate) fn earner(c: &Summary) -> FenceEarner {
    earner_from_summary(
        &c.id,
        &c.names,
        &c.state,
        &c.labels,
        &c.network_mode,
        Some(&c.networks),
    )
}

/// The fence-gated starts of one Docker provider.
pub struct GatedStarts<D: Docker> {
    pub docker: D,
    pub slugs: SlugLocker,
    pub stopped: StopRecord,
    /// The earners that the reconcile itself stopped, because they ran without the filter. Only
    /// these are started again when it holds.
    pub held: StopRecord,
    /// The deploys that are not finished: nothing with the name of one is started here.
    pub settling: Arc<OpenDeploys>,
    /// Go `startRefused`, under `stateMu`.
    pub(crate) refused: Mutex<BTreeSet<String>>,
    /// Go `f.gated(slug)`: the catalog marks the service fence-gated.
    pub(crate) gated_slug: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Go `fence.status`, the status the dashboard reads; the reconcile shares it.
    pub status: Arc<Mutex<FenceStatus>>,
}

pub(crate) async fn bounded<T>(
    f: impl Future<Output = Result<T, DockerError>>,
) -> Result<T, DockerError> {
    tokio::time::timeout(HELD_CHANGE_BOUND, f)
        .await
        .unwrap_or_else(|_| Err(DockerError::Other(crate::docker::DEADLINE_EXCEEDED.into())))
}

impl<D: Docker> GatedStarts<D> {
    pub fn new(
        docker: D,
        slugs: SlugLocker,
        gated_slug: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            docker,
            stopped: StopRecord {
                locker: Some(slugs.clone()),
                ..StopRecord::default()
            },
            held: StopRecord {
                locker: Some(slugs.clone()),
                ..StopRecord::default()
            },
            slugs,
            settling: Arc::default(),
            refused: Mutex::new(BTreeSet::new()),
            gated_slug: Box::new(gated_slug),
            status: Arc::new(Mutex::new(FenceStatus::default())),
        }
    }

    /// The fence status, as the dashboard reads it.
    pub fn status(&self) -> FenceStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_waiting(&self, labels: Vec<String>) {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .waiting = waiting_field(labels);
    }

    /// Go `refusedStarts`.
    pub fn refused_starts(&self) -> BTreeSet<String> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Go `startedByUser`: a Start or Deploy from the user lifts the guard's hold.
    pub fn started_by_user(&self, name: &str) {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
    }

    /// What may not be started now. An error means nothing may be. The notes first: who settles
    /// one writes the record before the note goes.
    pub(crate) fn stops(&self) -> Result<Stops, String> {
        let ids = self.docker.open_stops()?;
        let names = self.stopped.read()?;
        Ok(Stops { names, ids })
    }

    /// Go `waitsForFence` (fence_gated_start.go:202-221).
    fn waits_for_fence(&self, c: &Summary, all: &[Summary], stopped: &Stops) -> bool {
        if !is_gated(&c.labels, |s| (self.gated_slug)(s)) {
            return false;
        }
        if c.state != "exited" && c.state != "created" {
            return false;
        }
        let label = container_label(c);
        if stopped.names.contains(&label) || stopped.ids.contains(&c.id) {
            return false;
        }
        fenced_alone(&earner(c))
            && unsettled(&c.id, listed(all), &self.settling, StartedBy::App).is_none()
    }

    /// Go `waitingNodes` (fence_gated_start.go:233-250).
    pub async fn waiting_nodes(&self) -> Result<Vec<Summary>, String> {
        let items = self
            .docker
            .list_desktop(false)
            .await
            .map_err(|e| e.to_string())?;
        let stopped = self.stops()?;
        let waits = |c: &&Summary| self.waits_for_fence(c, &items, &stopped);
        Ok(items.iter().filter(waits).cloned().collect())
    }

    /// Go `waiting` (fence_gated_start.go:253-260): the waiting earners by service.
    pub async fn waiting(&self) -> Result<Vec<String>, String> {
        Ok(service_labels(&self.waiting_nodes().await?))
    }

    /// Go `refreshWaiting` (fence_gated_start.go:284-290), which the reconcile runs
    /// at its end (lanfence.go:1141): the waiting earners into the status. A failed
    /// read leaves the last list.
    pub async fn refresh_waiting(&self) {
        if let Ok(waiting) = self.waiting().await {
            self.set_waiting(waiting);
        }
    }

    /// Go `GuardFenceGated` (fence_gated_start.go:65-85): nothing unless isolation is
    /// on and the last check applied the fence, or when Docker cannot be read; else
    /// the waiting list goes into the status, and the answer is whether a reconcile
    /// should run now: one waiting node's start was not refused. Before that, the stops that are
    /// not in the file yet are saved.
    pub async fn guard(&self) -> bool {
        self.stopped.save_left();
        self.held.save_left();
        let st = self.status();
        if st.mode != FENCE_MODE_ON || st.state != "applied" {
            return false;
        }
        let Ok(nodes) = self.waiting_nodes().await else {
            return false;
        };
        self.set_waiting(service_labels(&nodes));
        let refused = self.refused_starts();
        nodes.iter().any(|c| !refused.contains(&container_label(c)))
    }

    /// Go `tryHold`: only if nobody holds the service's lock now.
    fn try_hold(
        &self,
        slug: &str,
    ) -> Result<(HeldSlug, cashpilot_desktop_app::SlugReleaseGuard), ContainerError> {
        self.slugs.try_lock(slug.to_owned())
    }

    /// Go `startGated` (fence_gated_start.go:270-312). The caller holds the fence's
    /// reconcile lock and has just applied the fence to the network `net`.
    pub async fn start_gated(&self, net: &FilteredNetwork) -> Result<(), String> {
        let items = self
            .docker
            .list_desktop(false)
            .await
            .map_err(|e| format!("{}: {e}", ts("go.runtime.fence.listGatedFailed", &[])))?;
        let stopped = self
            .stops()
            .map_err(|e| format!("{}: {e}", ts("go.runtime.fence.readStoppedFailed", &[])))?;
        let mut failed = Vec::new();
        let mut refused = BTreeSet::new();
        for c in &items {
            if !self.waits_for_fence(c, &items, &stopped) {
                continue;
            }
            let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
            let label = container_label(c);
            let (held, release) = match self.try_hold(&slug) {
                Ok(pair) => pair,
                Err(ContainerError::Busy(_)) => continue,
                Err(e) => {
                    failed.push(format!("{label} ({e})"));
                    refused.insert(label);
                    continue;
                }
            };
            let r = self.start_waiting(&held, &slug, &c.id, net).await;
            drop(release);
            match r {
                Ok(()) | Err(StartWaiting::NotWaiting) => {}
                Err(StartWaiting::Failed(e)) => {
                    failed.push(format!("{label} ({e})"));
                    refused.insert(label);
                }
            }
        }
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = refused;
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ts(
                "go.runtime.fence.startGatedFailed",
                &[("names", &failed.join(", "))],
            ))
        }
    }

    /// Go `startWaiting` (fence_gated_start.go:380-404): the node and then what was
    /// stopped read again under the service's lock, which `held` proves, whether it is
    /// on the filtered network `net`, and whether the service may run from this computer's own IP.
    pub async fn start_waiting(
        &self,
        held: &HeldSlug,
        slug: &str,
        id: &str,
        net: &FilteredNetwork,
    ) -> Result<(), StartWaiting> {
        held.verify(slug)
            .map_err(|e| StartWaiting::Failed(e.to_string()))?;
        let items = bounded(self.docker.list_desktop(false))
            .await
            .map_err(|e| StartWaiting::Failed(e.to_string()))?;
        let Some(c) = items.iter().find(|c| c.id == id) else {
            return Err(StartWaiting::NotWaiting);
        };
        let stopped = self.stops().map_err(StartWaiting::Failed)?;
        if !self.waits_for_fence(c, &items, &stopped) {
            return Err(StartWaiting::NotWaiting);
        }
        if !behind_filter(&earner(c), net.id()) {
            return Err(StartWaiting::Failed(not_behind_filter()));
        }
        let settled = Settled::of(held, id, listed(&items), &self.settling, StartedBy::App);
        let settled = settled.map_err(StartWaiting::Failed)?;
        self.docker
            .direct_start_allowed(slug, None)
            .map_err(|e| StartWaiting::Failed(e.to_string()))?;
        bounded(self.docker.start(settled, Some(net)))
            .await
            .map_err(|e| StartWaiting::Failed(e.to_string()))
    }

    /// Go `pinHeld` (fence_gated_start.go:315-335).
    async fn pin_held(
        &self,
        held: &HeldSlug,
        slug: &str,
        id: &str,
        name: &str,
    ) -> Result<(), String> {
        held.verify(slug).map_err(|e| e.to_string())?;
        let got = bounded(self.docker.inspect(id))
            .await
            .map_err(|e| e.to_string())?;
        // Go RestartPolicy.IsNone: "no" or "".
        if matches!(got.restart_policy.as_deref(), None | Some("no" | "")) {
            return Ok(());
        }
        // Go State.Running is true for a paused or restarting container too.
        let state = got.state.as_deref();
        let up = state.map(|s| matches!(s, "running" | "paused" | "restarting"));
        if cashpilot_desktop_app::stopped_by_user(up, &got.state_error) {
            self.stopped.mark(name, true)?;
        }
        bounded(self.docker.disable_restart(id))
            .await
            .map_err(|e| e.to_string())
    }

    /// Go `pinGatedRestart` (fence_gated_start.go:459-486). A Docker it cannot list is
    /// left to the reconcile's own report.
    pub async fn pin_gated_restart(&self) -> Result<(), String> {
        let Ok(items) = self.docker.list_desktop(false).await else {
            return Ok(());
        };
        let mut failed = Vec::new();
        for c in &items {
            if !is_gated(&c.labels, |s| (self.gated_slug)(s)) {
                continue;
            }
            let name = container_label(c);
            let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
            let Ok((held, release)) = self.try_hold(&slug) else {
                continue;
            };
            let r = self.pin_held(&held, &slug, &c.id, &name).await;
            drop(release);
            if let Err(e) = r {
                failed.push(format!("{name} ({e})"));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ts(
                "go.runtime.fence.restartPolicyFailed",
                &[("names", &failed.join(", "))],
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::fake::{Container, FakeDocker};
    use crate::docker::{
        DESKTOP_RUNTIME, FENCE_NETWORK, LABEL_FENCE_GATED, LABEL_MANAGED, LABEL_RUNTIME,
    };

    const NODE: &str = "cashpilot-mysterium";
    const NET: &str = "cashpilot-isolated-id";

    fn net() -> FilteredNetwork {
        FilteredNetwork::applied(NET)
    }

    // Go gatedSummary (fence_start_waiting_test.go:31-39), the node a deploy left.
    /// The names that Docker Compose and a user give to the previous container.
    const RENAMED: [&str; 2] = ["0123456789ab_cashpilot-mysterium-replaced", "kept-by-me"];

    fn node(state: &str) -> Container {
        Container {
            id: "myst".into(),
            name: NODE.into(),
            labels: [
                (LABEL_MANAGED, "true"),
                (LABEL_RUNTIME, DESKTOP_RUNTIME),
                (LABEL_SERVICE, "mysterium"),
                (LABEL_FENCE_GATED, "true"),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
            state: state.into(),
            network_mode: FENCE_NETWORK.into(),
            networks: vec![FENCE_NETWORK.into()],
            ..Default::default()
        }
    }

    fn gated(d: &FakeDocker, record: Option<PathBuf>) -> GatedStarts<FakeDocker> {
        let g = GatedStarts::new(d.clone(), SlugLocker::default(), |s| s == "mysterium");
        if let Some(p) = record {
            g.stopped.set_file(p);
        }
        g
    }

    fn state(d: &FakeDocker) -> String {
        d.container(NODE).unwrap().state
    }

    fn applied(g: &GatedStarts<FakeDocker>) {
        let mut st = g.status.lock().unwrap();
        st.mode = FENCE_MODE_ON.into();
        st.state = "applied".into();
    }

    /// A container whose last deploy is not finished is left to its recovery, also when the note
    /// comes after the list. Then the guard starts it as before.
    #[tokio::test]
    async fn the_guard_starts_nothing_whose_last_deploy_is_not_finished() {
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, None);
        applied(&g);
        for done in [false, true] {
            let note = cashpilot_desktop_app::OpenDeploy {
                service: "mysterium".into(),
                old: "old".into(),
                attempt: "a".into(),
                done,
                ..Default::default()
            };
            g.settling.write(NODE, &note).unwrap();
            assert!(!g.guard().await);
            g.start_gated(&net()).await.unwrap();
            let (held, _release) = g.slugs.try_lock("mysterium").unwrap();
            let late = g.start_waiting(&held, "mysterium", "myst", &net()).await;
            assert_eq!(late, Err(StartWaiting::NotWaiting));
            assert_eq!(state(&d), "exited");
        }
        g.settling.over(NODE, false).unwrap();
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
    }

    /// The same while the container that the last deploy replaced is still beside it, with a note
    /// that nobody can read, or with none.
    #[tokio::test]
    async fn the_guard_starts_nothing_beside_the_container_it_replaced() {
        for noted in [false, true] {
            let (d, dir) = (FakeDocker::default(), tempfile::tempdir().unwrap());
            d.add(node("exited"));
            let mut old = node("exited");
            old.id = "old".into();
            old.name = format!("{NODE}{}", crate::setaside::SET_ASIDE_SUFFIX);
            d.add(old);
            let g = gated(&d, None);
            applied(&g);
            if noted {
                let folder = dir.path().join("id-here");
                std::fs::create_dir(&folder).unwrap();
                std::fs::write(folder.join(NODE), "{").unwrap();
                g.settling.set_root(dir.path().to_owned());
            }
            assert!(!g.guard().await);
            g.start_gated(&net()).await.unwrap();
            let (held, _release) = g.slugs.try_lock("mysterium").unwrap();
            let late = g.start_waiting(&held, "mysterium", "myst", &net()).await;
            assert_eq!(late, Err(StartWaiting::NotWaiting));
            assert_eq!(state(&d), "exited", "noted: {noted}");
        }
    }

    /// The user stopped one that Docker lists with the name of a link first. It stays down.
    #[tokio::test]
    async fn a_stop_counts_for_one_that_has_a_link() {
        let d = FakeDocker::default();
        let mut linked = node("exited");
        linked.links = vec!["/db/earner".into()];
        d.add(linked);
        let g = gated(&d, None);
        g.stopped.mark(NODE, true).unwrap();
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "exited");
        g.stopped.mark(NODE, false).unwrap();
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
    }

    /// Somebody gave one of our containers another name. It can be the previous one of the copy, so
    /// it is not started: beside the new one or alone, with a note or without.
    #[tokio::test]
    async fn the_guard_starts_nothing_that_has_another_name_now() {
        for name in RENAMED {
            for (noted, beside) in [(false, false), (false, true), (true, false), (true, true)] {
                let case = format!("{name}, noted {noted}, beside {beside}");
                let d = FakeDocker::default();
                let mut old = node("exited");
                (old.id, old.name) = ("old".into(), name.into());
                d.add(old);
                if beside {
                    d.add(node("running"));
                }
                let g = gated(&d, None);
                applied(&g);
                if noted {
                    let note = cashpilot_desktop_app::OpenDeploy {
                        service: "mysterium".into(),
                        old: "old".into(),
                        attempt: "a".into(),
                        done: true,
                        ..Default::default()
                    };
                    g.settling.write(NODE, &note).unwrap();
                }
                assert!(!g.guard().await, "{case}");
                assert_eq!(g.status().waiting, None, "{case}");
                g.start_gated(&net()).await.unwrap();
                let (held, _release) = g.slugs.try_lock("mysterium").unwrap();
                let late = g.start_waiting(&held, "mysterium", "old", &net()).await;
                assert_eq!(late, Err(StartWaiting::NotWaiting), "{case}");
                assert_eq!(d.container(name).unwrap().state, "exited", "{case}");
            }
        }
    }

    // Go GuardFenceGated sets the status's waiting list (fence_gated_start.go:79-80)
    // and the reconcile's refreshWaiting (lanfence.go:1141) puts it back to null once
    // the node runs. TestTheGuardStartsACrashedNode, with the status it publishes.
    #[tokio::test]
    async fn the_guard_publishes_the_waiting_earners() {
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, None);
        // Not applied: no status change and no reconcile.
        assert!(!g.guard().await);
        assert_eq!(g.status().waiting, None);
        applied(&g);
        assert!(g.guard().await, "a crashed node asks for a reconcile");
        assert_eq!(g.status().waiting, Some(vec!["mysterium".to_owned()]));
        assert_eq!(
            serde_json::to_value(g.status()).unwrap()["waiting"],
            serde_json::json!(["mysterium"])
        );
        // The reconcile starts it, then refreshes the list.
        g.start_gated(&net()).await.unwrap();
        g.refresh_waiting().await;
        assert_eq!(g.status().waiting, None);
        assert_eq!(
            serde_json::to_value(g.status()).unwrap()["waiting"],
            serde_json::Value::Null
        );
        assert!(!g.guard().await, "a running node needs nothing");
        // A Docker that cannot be read leaves the last list.
        d.containers.lock().unwrap()[0].state = "exited".into();
        g.refresh_waiting().await;
        d.fail_call("GET /containers/json", "daemon down");
        g.refresh_waiting().await;
        assert!(!g.guard().await);
        assert_eq!(g.status().waiting, Some(vec!["mysterium".to_owned()]));
    }

    // Go TestStartWaitingRereadsUnderTheLock.
    #[tokio::test]
    async fn start_waiting_rereads_under_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("stopped");
        let d = FakeDocker::default();
        let g = gated(&d, Some(record.clone()));
        let (h, _release) = g.slugs.try_lock("mysterium").unwrap();
        assert_eq!(
            g.start_waiting(&h, "mysterium", "myst", &net()).await,
            Err(StartWaiting::NotWaiting),
            "a node that is gone"
        );
        d.fail_call("GET /containers/json", "daemon down");
        assert_eq!(
            g.start_waiting(&h, "mysterium", "myst", &net()).await,
            Err(StartWaiting::Failed("daemon down".into()))
        );
        d.fail.lock().unwrap().clear();
        d.add(node("exited"));
        std::fs::write(&record, "cashpilot-mysterium\n").unwrap();
        assert_eq!(
            g.start_waiting(&h, "mysterium", "myst", &net()).await,
            Err(StartWaiting::NotWaiting),
            "a node the user stopped"
        );
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        assert!(
            matches!(
                g.start_waiting(&h, "mysterium", "myst", &net()).await,
                Err(StartWaiting::Failed(_))
            ),
            "an unreadable stop record"
        );
        assert_eq!(state(&d), "exited");
        std::fs::remove_dir(&record).unwrap();
        assert_eq!(
            g.start_waiting(&h, "mysterium", "myst", &net()).await,
            Ok(())
        );
        assert_eq!(state(&d), "running");
        assert!(
            g.start_waiting(
                &HeldSlug::mint_for_test("other"),
                "mysterium",
                "myst",
                &net()
            )
            .await
            .is_err()
        );
    }

    /// Another process reads the record while it is saved. That must not stop the save, on
    /// Windows too.
    #[test]
    fn a_stop_is_saved_while_somebody_reads_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("stopped");
        let stops = StopRecord::default();
        stops.set_file(record.clone());
        stops.mark("cashpilot-a", true).unwrap();
        let reader = std::fs::File::open(&record).unwrap();
        stops.mark(NODE, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "cashpilot-a\ncashpilot-mysterium\n"
        );
        drop(reader);
    }

    /// A record that is a link to nowhere cannot be read, so nothing is started. No record is none.
    #[cfg(unix)]
    #[test]
    fn a_record_behind_a_link_to_nowhere_is_not_none() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("stopped");
        let stops = StopRecord::default();
        stops.set_file(record.clone());
        assert!(stops.read().unwrap().is_empty());
        std::os::unix::fs::symlink(dir.path().join("gone"), &record).unwrap();
        stops.read().unwrap_err();
        stops.mark(NODE, true).unwrap_err();
    }

    // Go TestAReconcileStartsANodeLeftDownOnlyAfterTheFence and
    // TestAStopFromTheUserStaysAStop: the record file is Go's, sorted, one per line.
    #[tokio::test]
    async fn a_reconcile_starts_the_node_unless_the_user_stopped_it() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("stopped");
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, Some(record.clone()));
        g.stopped.mark(NODE, true).unwrap();
        g.stopped.mark("cashpilot-a", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "cashpilot-a\ncashpilot-mysterium\n"
        );
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "exited", "a stop from the user stays a stop");
        assert!(g.waiting().await.unwrap().is_empty());
        g.stopped.mark(NODE, false).unwrap();
        assert_eq!(std::fs::read_to_string(&record).unwrap(), "cashpilot-a\n");
        assert_eq!(g.waiting().await.unwrap(), ["mysterium"]);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
        // A node on the host's network, made before the fence, is never started.
        let mut host = node("exited");
        host.id = "old".into();
        host.name = "cashpilot-mysterium-2".into();
        host.labels
            .insert(crate::docker::LABEL_INSTANCE.into(), "2".into());
        host.network_mode = "host".into();
        host.networks = vec!["host".into()];
        d.add(host);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(
            d.container("cashpilot-mysterium-2").unwrap().state,
            "exited"
        );
        // In memory, with no file.
        let m = gated(&d, None);
        m.stopped.mark(NODE, true).unwrap();
        assert!(m.stopped.read().unwrap().contains(NODE));
    }

    // Go TestAnUnreadableStopRecordStartsNothing.
    #[tokio::test]
    async fn an_unreadable_stop_record_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, Some(dir.path().to_path_buf()));
        let err = g.start_gated(&net()).await.unwrap_err();
        assert!(
            err.starts_with("could not read which fence-gated earners were stopped from CashPilotClub, so none was started: "),
            "{err}"
        );
        assert_eq!(state(&d), "exited");
        d.fail_call("GET /containers/json", "daemon down");
        assert_eq!(
            g.start_gated(&net()).await.unwrap_err(),
            "could not list the fence-gated earners to start them: daemon down"
        );
    }

    // A stop that cannot be written counts all the same while the app runs, until the user
    // starts the container, and it is written with the next one that can be.
    #[tokio::test]
    async fn a_stop_that_cannot_be_written_still_holds_the_guard() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("later");
        let record = folder.join("stopped");
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, Some(record.clone()));
        applied(&g);
        g.stopped.mark(NODE, true).unwrap_err();
        assert!(g.stopped.read().unwrap().contains(NODE));
        assert!(!g.guard().await);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "exited");

        assert_eq!(g.stopped.mark(NODE, false), Ok(true));
        assert!(g.stopped.read().unwrap().is_empty());
        g.stopped.mark(NODE, true).unwrap_err();
        // Each round of the guard tries to save it.
        assert!(!g.guard().await);
        std::fs::create_dir(&folder).unwrap();
        assert!(!g.guard().await);
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "cashpilot-mysterium\n"
        );
        g.stopped.mark("cashpilot-a", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "cashpilot-a\ncashpilot-mysterium\n"
        );
        g.stopped.mark(NODE, false).unwrap();
        assert!(!g.stopped.read().unwrap().contains(NODE));
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
    }

    /// A fault (a panic) while something has one of these locks does not make every later round
    /// fail: what they protect is whole at any moment.
    #[tokio::test]
    async fn the_guard_goes_on_after_a_fault_under_a_lock() {
        fn fault<T: Send>(lock: &Mutex<T>) {
            std::thread::scope(|s| {
                let held = s.spawn(|| {
                    let _held = lock.lock();
                    panic!("a fault in the test");
                });
                held.join().unwrap_err();
            });
        }
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, Some(dir.path().join("stopped")));
        applied(&g);
        fault(&g.stopped.inner);
        fault(&g.stopped.to_clear);
        fault(&g.status);
        fault(&g.refused);
        g.stopped.mark(NODE, true).unwrap();
        assert!(!g.guard().await);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "exited", "the user stopped it");
        g.stopped.mark(NODE, false).unwrap();
        assert!(g.guard().await);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
    }

    /// The user took a stop back, and that could not be saved. A stop that is noted since, here by
    /// the move of an older node off its restart policy, is newer: it is not taken back later. A
    /// stop that then fails is new again, so that it can be taken back.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_noted_since_ends_what_was_still_to_clear() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let may = |mode| {
            let to = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(dir.path(), to).unwrap();
        };
        let d = FakeDocker::default();
        let mut n = node("exited");
        n.restart_policy = "unless-stopped".into();
        d.add(n);
        let g = gated(&d, Some(dir.path().join("stopped")));
        g.stopped.mark(NODE, true).unwrap();
        may(0o500);
        g.stopped.mark(NODE, false).unwrap_err();
        assert!(g.stopped.still_to_clear(NODE));
        may(0o700);
        g.pin_gated_restart().await.unwrap();
        assert!(!g.stopped.still_to_clear(NODE));
        assert!(g.stopped.read().unwrap().contains(NODE));

        may(0o500);
        g.stopped.mark(NODE, false).unwrap_err();
        assert_eq!(g.stopped.mark(NODE, true), Ok(true));
        assert_eq!(g.stopped.mark(NODE, true), Ok(false));
        may(0o700);
        g.stopped.mark(NODE, false).unwrap();
        assert!(!g.stopped.still_to_clear(NODE));
    }

    // The hold stopped the node, and neither that nor a second stop by the user could be
    // recorded. The user's stop takes back only its own word: the note of the hold still counts.
    #[tokio::test]
    async fn a_noted_stop_counts_after_a_failed_stop_by_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, Some(dir.path().join("later").join("stopped")));
        applied(&g);
        g.stopped.mark(NODE, true).unwrap_err();
        d.open_stops.lock().unwrap().insert("myst".into());
        g.stopped.mark(NODE, true).unwrap_err();
        g.stopped.mark(NODE, false).unwrap();
        assert!(g.stopped.read().unwrap().is_empty());
        assert!(!g.guard().await);
        g.start_gated(&net()).await.unwrap();
        assert_eq!(d.starts(), 0);
    }

    // What was stopped is read after the node, right before the start: a stop, or a note that
    // cannot be read, that comes while Docker is asked counts too.
    #[tokio::test]
    async fn a_stop_noted_while_docker_is_asked_counts() {
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, None);
        let (h, _release) = g.slugs.try_lock("mysterium").unwrap();
        let noted = d.clone();
        d.before_call("GET /containers/json", move || {
            noted.open_stops.lock().unwrap().insert("myst".into());
            Box::pin(async {})
        });
        let net = net();
        let start = || g.start_waiting(&h, "mysterium", "myst", &net);
        assert_eq!(start().await, Err(StartWaiting::NotWaiting));
        d.fail_call("open stops", "access denied");
        assert_eq!(
            start().await,
            Err(StartWaiting::Failed("access denied".into()))
        );
        assert_eq!(d.starts(), 0);
    }

    // Go TestAStartTheDaemonRefusesIsNamed, TestTheGuardDoesNotRetryARefusedStart and
    // TestAUserStartLiftsTheRefusedStartHold.
    #[tokio::test]
    async fn a_refused_start_is_named_and_left_to_the_recheck() {
        let d = FakeDocker::default();
        d.add(node("exited"));
        let g = gated(&d, None);
        d.fail_call(
            "POST /containers/cashpilot-mysterium/start",
            "port is already allocated",
        );
        assert_eq!(
            g.start_gated(&net()).await.unwrap_err(),
            "could not start cashpilot-mysterium (port is already allocated) behind the LAN fence"
        );
        applied(&g);
        assert!(!g.guard().await, "the guard does not retry a refused start");
        assert_eq!(
            g.status().waiting,
            Some(vec!["mysterium".to_owned()]),
            "a refused start stays waiting (Go TestTheGuardDoesNotRetryARefusedStart)"
        );
        g.started_by_user(NODE);
        assert!(g.guard().await);
        d.fail.lock().unwrap().clear();
        g.start_gated(&net()).await.unwrap();
        assert!(g.refused_starts().is_empty());
        // Nothing unless isolation is on and the fence applied.
        g.status.lock().unwrap().state = "failed".into();
        assert!(!g.guard().await);
        // A service whose lock another change holds is left to the next reconcile.
        d.containers.lock().unwrap()[0].state = "exited".into();
        let (_h, _r) = g.slugs.try_lock("mysterium").unwrap();
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "exited");
    }

    // Go TestAnUpgradedNodeLosesItsRestartPolicy,
    // TestAnUpgradedNodeDockerFailedToStartIsNotRecordedAsStopped and
    // TestARestartPolicyThatCannotBeChangedIsNamed.
    #[tokio::test]
    async fn an_upgraded_node_loses_its_restart_policy() {
        let d = FakeDocker::default();
        let mut n = node("exited");
        n.restart_policy = "unless-stopped".into();
        d.add(n);
        let g = gated(&d, None);
        g.pin_gated_restart().await.unwrap();
        assert_eq!(d.container(NODE).unwrap().restart_policy, "no");
        assert!(
            g.stopped.read().unwrap().contains(NODE),
            "down with no start error: the user's stop"
        );

        let d = FakeDocker::default();
        let mut n = node("exited");
        n.restart_policy = "unless-stopped".into();
        n.state_error = "network 0123abcd not found".into();
        d.add(n);
        let g = gated(&d, None);
        g.pin_gated_restart().await.unwrap();
        assert_eq!(d.container(NODE).unwrap().restart_policy, "no");
        assert!(g.stopped.read().unwrap().is_empty());
        g.start_gated(&net()).await.unwrap();
        assert_eq!(state(&d), "running");
        assert_eq!(
            *d.calls.lock().unwrap(),
            [
                "GET /containers/json",
                "GET /containers/myst/json",
                "POST /containers/cashpilot-mysterium/update",
                "GET /containers/json",
                "GET /containers/json",
                "POST /containers/cashpilot-mysterium/start",
            ]
        );

        d.fail_call("GET /containers/myst/json", "boom");
        assert_eq!(
            g.pin_gated_restart().await.unwrap_err(),
            "could not take Docker's restart policy off cashpilot-mysterium (boom), so Docker may start it after a reboot before the LAN fence is back"
        );
    }

    /// Both processes write the whole list, so neither may read it while the other one changes it.
    #[test]
    fn two_processes_lose_no_stop() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("stopped");
        std::thread::scope(|all| {
            for process in ["a", "b"] {
                let locker = SlugLocker::in_folder(dir.path());
                let record = record.clone();
                all.spawn(move || {
                    let g = GatedStarts::new(FakeDocker::default(), locker, |_| true);
                    g.stopped.set_file(record);
                    for n in 0..100 {
                        // On a busy computer one process can wait too long for its turn.
                        while g.stopped.mark(&format!("{process}{n}"), true).is_err() {}
                    }
                });
            }
        });
        let list = std::fs::read_to_string(&record).unwrap();
        assert_eq!(list.lines().count(), 200, "a stop was lost");
    }

    /// The lock is broken: the stop is not in the file, but this process knows it.
    #[test]
    fn a_stop_that_cannot_be_locked_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/locks"), b"").unwrap();
        let locker = SlugLocker::in_folder(dir.path());
        let g = GatedStarts::new(FakeDocker::default(), locker, |_| true);
        g.stopped.set_file(dir.path().join("stopped"));
        g.stopped.mark(NODE, true).unwrap_err();
        assert!(g.stopped.read().unwrap().contains(NODE));
        assert!(!dir.path().join("stopped").exists());
    }
}
