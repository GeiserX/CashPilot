//! When the fence settles deploys that are not finished (Go `internal/runtime/setaside.go`,
//! R40): at the app start, and in the guard's pass. What is done with each one is
//! [`ContainerRuntime::recover_deploy`]; here are the names, the locks and the time for it.

use crate::docker::{
    DEADLINE_EXCEEDED, Docker, DockerError, LABEL_SERVICE, Summary, first_name, is_proxied, listed,
};
use crate::failed_starts::START_RETRY;
use crate::lanfence::is_gated;
use cashpilot_desktop_app::i18n::{join, say};
use cashpilot_desktop_app::{
    AllDeploys, Back, ContainerError, ContainerRuntime, HeldSlug, Noted, OpenDeploys, Recovery,
    SlugLocker, SlugReleaseGuard, StartGate, Unfinished, listed_name, own_name, wait_for_lock,
};
pub use cashpilot_desktop_app::{SET_ASIDE_SUFFIX, set_aside_base};
use cashpilot_desktop_runtime::service_lock::{LockError, ServiceLock};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Go setaside.go:41.
pub const SET_ASIDE_BUDGET: Duration = Duration::from_secs(30);
/// How much longer than its budget a recovery may take that began within it: an old container that
/// has its name back is still started.
pub const CLEANUP_SLACK: Duration = Duration::from_secs(30);

/// The locks a fence-gated change takes, in Go's order: the service's lock, the
/// fence's reconcile lock, then the name's replacement lock (setaside.go:89-101).
pub struct FenceLocks {
    pub slugs: SlugLocker,
    /// The same one as the [`crate::reconcile::Reconciler`] has.
    pub reconcile: Arc<FenceLock>,
    replacing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The lock of the LAN fence: one check or change of it at a time, in this process and among all
/// that use the data folder.
///
/// A service is waited for only before this lock. Whoever holds it may only try a service, never
/// wait for one: a deploy has its service first and then waits here.
pub struct FenceLock {
    process: tokio::sync::Mutex<()>,
    slugs: SlugLocker,
}

#[must_use = "the fence is free again as soon as this is dropped"]
pub struct FenceGuard<'a> {
    // First, so that the other process gets its turn before the next one here.
    _file: Option<ServiceLock>,
    _process: tokio::sync::MutexGuard<'a, ()>,
}

impl FenceLock {
    pub fn new(slugs: SlugLocker) -> Self {
        Self {
            process: tokio::sync::Mutex::default(),
            slugs,
        }
    }

    /// Wait for the fence up to `limit`: `None` when that is over. An error: the lock does not
    /// work or the app closes, and nothing may be changed then either. The wait never blocks the
    /// thread, and it ends with `cancel` or when this is dropped.
    pub async fn lock(
        &self,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<FenceGuard<'_>>, String> {
        let deadline = Instant::now() + limit;
        let process = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ContainerError::Cancelled.to_string()),
            process = tokio::time::timeout_at(deadline, self.process.lock()) => process,
        };
        let Ok(process) = process else {
            return Ok(None);
        };
        let file = match self.slugs.folder().map_err(|e| e.to_string())? {
            None => None,
            Some(locks) => {
                let mut waiter = locks.fence_waiter();
                let left = deadline.saturating_duration_since(Instant::now());
                match wait_for_lock(|| waiter.poll(), left, cancel).await {
                    Ok(None) => return Ok(None),
                    Ok(file) => file,
                    Err(LockError::Cancelled { .. }) => {
                        return Err(ContainerError::Cancelled.to_string());
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
        };
        Ok(Some(FenceGuard {
            _file: file,
            _process: process,
        }))
    }
}

impl FenceLocks {
    pub fn new(slugs: SlugLocker, reconcile: Arc<FenceLock>) -> Self {
        Self {
            slugs,
            reconcile,
            replacing: Mutex::default(),
        }
    }

    /// Go `lockReplacing`: name's replacement lock.
    pub async fn lock_replacing(&self, name: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self
            .replacing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name.to_owned())
            .or_default()
            .clone();
        m.lock_owned().await
    }
}

/// Go `Locker.LockWithin` (slughold.go:212-229): waits for slug's lock until
/// `deadline`. A deadline already past is refused before the lock is tried, and a
/// wait that reaches it ends with Go's `"{slug}: context deadline exceeded"`. It ends with
/// `cancel` too: the app closes.
pub async fn lock_within(
    locks: &SlugLocker,
    slug: &str,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<(HeldSlug, SlugReleaseGuard), String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(format!("{slug}: {DEADLINE_EXCEEDED}"));
    }
    let lock = locks.lock(slug, left, cancel).await;
    lock.map_err(|e| match e {
        ContainerError::Busy(_) => format!("{slug}: {DEADLINE_EXCEEDED}"),
        e => format!("{slug}: {e}"),
    })
}

async fn within<T>(
    deadline: Instant,
    f: impl Future<Output = Result<T, DockerError>>,
) -> Result<T, DockerError> {
    // A Go call made with a context already done fails at once, even when the
    // daemon would answer at once.
    if Instant::now() >= deadline {
        return Err(DockerError::Other(DEADLINE_EXCEEDED.into()));
    }
    match tokio::time::timeout_at(deadline, f).await {
        Ok(r) => r,
        Err(_) => Err(DockerError::Other(DEADLINE_EXCEEDED.into())),
    }
}

/// The deploys that are not finished, on every engine. Something is done with them only
/// [`Self::on`] one engine.
pub struct SetAsides {
    pub locks: Arc<FenceLocks>,
    /// The same notes that the Docker engine crate writes.
    pub settling: Arc<OpenDeploys>,
    /// Go `f.gated(slug)`: the catalog marks the service fence-gated.
    gated_slug: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    running: Arc<tokio::sync::Mutex<()>>,
    /// The engine of the last pass, and what its passes left. Another one begins with nothing.
    last: Mutex<(String, Arc<Mutex<Passes>>)>,
}

/// The deploys that are not finished, on one engine.
pub struct SetAside<D: Docker> {
    pub docker: D,
    pub runtime: Arc<dyn ContainerRuntime>,
    pub locks: Arc<FenceLocks>,
    /// The notes for a session with this engine.
    pub settling: OpenDeploys,
    pub budget: Duration,
    gated_slug: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    running: Arc<tokio::sync::Mutex<()>>,
    passes: Arc<Mutex<Passes>>,
}

/// What earlier passes over one engine leave for the next one.
#[derive(Default)]
struct Passes {
    /// By container name, the notes with a step that failed.
    waits: HashMap<String, Wait>,
    /// What the user was told in this run of the app.
    told: HashSet<String>,
    /// The first container that the last pass had no time for. The next one begins with it, so
    /// that a slow one does not keep the others from their turn.
    next: Option<String>,
}

/// A note with a step that failed.
struct Wait {
    /// Its service. A name does not tell: `cashpilot-a-2` is copy 2 of `a`, or the first of `a-2`.
    slug: String,
    note: Unfinished,
    /// When the step is tried again.
    until: Instant,
}

impl SetAsides {
    pub fn new(
        locks: Arc<FenceLocks>,
        settling: Arc<OpenDeploys>,
        gated_slug: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            gated_slug: Arc::new(gated_slug),
            locks,
            settling,
            running: Arc::default(),
            last: Mutex::default(),
        }
    }

    /// The ones on the engine with the folder `engine`. `docker` and `runtime` answer for that
    /// engine only.
    pub fn on<D: Docker>(
        &self,
        engine: &str,
        docker: D,
        runtime: Arc<dyn ContainerRuntime>,
    ) -> SetAside<D> {
        let mut last = self.last();
        if last.0 != engine {
            // A pass that still runs over the other one keeps what it has.
            *last = (engine.to_owned(), Arc::default());
        }
        SetAside {
            docker,
            runtime,
            locks: Arc::clone(&self.locks),
            settling: self.settling.on(engine),
            budget: SET_ASIDE_BUDGET,
            gated_slug: Arc::clone(&self.gated_slug),
            running: Arc::clone(&self.running),
            passes: Arc::clone(&last.1),
        }
    }

    /// A round in which no engine answers, and why: what needs none is done. Returns what the user
    /// was not told yet.
    pub fn without_engine(&self, why: &str) -> Vec<String> {
        save_stops(&self.settling, &self.locks.slugs);
        let mut said = not_listed(&self.settling, why);
        let passes = Arc::clone(&self.last().1);
        said.retain(|s| lock_passes(&passes).told.insert(s.clone()));
        said
    }

    /// The user did something with a container of `slug`, so the next pass does not wait for the
    /// time of a step that failed. The waits are of the engine of the last pass, and another one
    /// begins without any.
    pub fn acted(&self, slug: &str) {
        let passes = Arc::clone(&self.last().1);
        lock_passes(&passes).waits.retain(|_, w| w.slug != slug);
    }

    fn last(&self) -> std::sync::MutexGuard<'_, (String, Arc<Mutex<Passes>>)> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn lock_passes(passes: &Mutex<Passes>) -> std::sync::MutexGuard<'_, Passes> {
    passes.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Save the stops that are not in their notes yet. One that is busy is saved by a later round.
fn save_stops(settling: &OpenDeploys, slugs: &SlugLocker) {
    for (slug, name) in settling.unsaved_stops() {
        if let Ok((_held, _guard)) = slugs.try_lock(slug) {
            settling.save_stop(&name);
        }
    }
}

fn notes_unread(unread: &[String]) -> Vec<String> {
    let one = |e: &String| say("go.runtime.guard.notesUnread", &[("why", e)]);
    unread.iter().map(one).collect()
}

/// What the user reads about the notes when Docker does not list its containers. Before an engine
/// was asked, nobody knows whose they are.
fn not_listed(settling: &OpenDeploys, why: &str) -> Vec<String> {
    let AllDeploys { notes, unread } = settling.all();
    let mut said = notes_unread(&unread);
    let asked = settling.engine().name().is_some();
    let own = notes.iter().filter(|n| n.own || !asked);
    let names: Vec<&str> = own.map(|n| n.name.as_str()).collect();
    if !names.is_empty() {
        said.push(say(
            "go.runtime.guard.notListed",
            &[("names", &names.join(", ")), ("error", why)],
        ));
    }
    said
}

impl<D: Docker> SetAside<D> {
    /// The notes of this engine, the service and the name of each container that has one or a
    /// set-aside container of ours, and what could not be read.
    async fn left(&self, deadline: Instant) -> (OpenDeploys, Vec<(String, String)>, Vec<String>) {
        let mut settling = self.settling.clone();
        let items = match within(deadline, self.docker.list_desktop(false)).await {
            Ok(items) => items,
            Err(e) => {
                let said = not_listed(&settling, &e.to_string());
                return (settling, Vec::new(), said);
            }
        };
        settling.find(listed(&items));
        let AllDeploys { mut notes, unread } = settling.all();
        let mut said = notes_unread(&unread);
        // The others are about another Docker.
        notes.retain(|n| n.is_about(listed(&items)));
        said.extend(self.renamed(&items, &notes));
        let mut left: Vec<(String, String)> = Vec::new();
        for c in items {
            if let Some(base) = set_aside_base(&first_name(&c.names), &c.labels) {
                let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
                left.push((slug, base));
            }
        }
        for Noted { name, note, .. } in notes {
            if left.iter().any(|(_, seen)| *seen == name) {
                continue;
            }
            match note {
                Unfinished::Open(note) | Unfinished::Done(note) => left.push((note.service, name)),
                // It names no service, so nobody knows whose lock it needs. The user is told.
                Unfinished::Unreadable { why, .. } => said.push(join(
                    &say(
                        "go.runtime.recover.noteUnread",
                        &[("name", &name), ("why", &why)],
                    ),
                    &say("go.runtime.recover.hintRemove", &[("name", &name)]),
                )),
                // A deploy or a removal of the service ends it.
                Unfinished::Empty { .. } | Unfinished::No => {}
            }
        }
        (settling, left, said)
    }

    /// The stopped containers that the guard of the LAN fence would start, if they still had the
    /// name of their copy. For the user, once in this run of the app. One that a note is about is
    /// told by the recovery of that deploy.
    fn renamed(&self, items: &[Summary], notes: &[Noted]) -> Vec<String> {
        let noted = |id: &str| {
            notes.iter().any(|n| match &n.note {
                Unfinished::Open(note) | Unfinished::Done(note) => note.old == id,
                _ => false,
            })
        };
        let mut said = Vec::new();
        for c in items {
            let name = listed_name(&c.names);
            let slug = c.labels.get(LABEL_SERVICE).map_or("", String::as_str);
            let own = own_name(&c.labels);
            if slug.is_empty()
                || own.as_deref() == Some(name)
                || set_aside_base(name, &c.labels).is_some()
                || is_proxied(&c.labels)
                || !is_gated(&c.labels, |s| (self.gated_slug)(s))
                || !["exited", "created"].contains(&c.state.as_str())
                || noted(&c.id)
                || !self.lock_passes().told.insert(format!("renamed {}", c.id))
            {
                continue;
            }
            let taken = |own: &str| items.iter().any(|c| listed_name(&c.names) == own);
            said.push(match own {
                Some(own) if taken(&own) => say(
                    "go.runtime.guard.nameClash",
                    &[("name", name), ("own", &own)],
                ),
                Some(own) => say(
                    "go.runtime.guard.otherName",
                    &[("name", name), ("own", &own), ("slug", slug)],
                ),
                None => say("go.runtime.guard.noCopy", &[("name", name), ("slug", slug)]),
            });
        }
        said
    }

    /// Go `RecoverSetAside` (setaside.go:53-82), at the app start: one budget for the list, every
    /// lock wait and every deploy that is settled. Never fails. Returns what it did and what it
    /// could not do, for the user: a service can be down now, and why. With `cancel` it ends
    /// between two services: one that began is seen through.
    pub async fn recover_all(&self, cancel: &CancellationToken) -> Vec<String> {
        let deadline = Instant::now() + self.budget;
        let left = cancel.run_until_cancelled(self.left(deadline)).await;
        let Some((_, left, mut said)) = left else {
            return Vec::new();
        };
        for (slug, name) in left {
            let locked = lock_within(&self.locks.slugs, &slug, deadline, cancel).await;
            let Ok((held, guard)) = locked else {
                if Instant::now() >= deadline || cancel.is_cancelled() {
                    break;
                }
                continue;
            };
            let settled = self.settle(deadline, &held, &slug, &name, cancel).await;
            drop(guard);
            if settled.is_err() && cancel.is_cancelled() {
                break;
            }
            said.push(settled.map_or_else(|e| e, |done| done.text(&name)));
        }
        said.retain(|s| !s.is_empty());
        // The guard does not say it again.
        self.lock_passes().told.extend(said.iter().cloned());
        said
    }

    /// One pass of the guard over the notes: a service that is busy is left for the next one, and
    /// a step that failed is not tried again for [`START_RETRY`]. One at a time. Returns what the
    /// user was not told yet in this run of the app, and each time that two copies run.
    pub async fn guard_pass(&self, cancel: &CancellationToken) -> Vec<String> {
        let Ok(_running) = self.running.try_lock() else {
            return Vec::new();
        };
        save_stops(&self.settling, &self.locks.slugs);
        if self.settling.all() == AllDeploys::default() {
            self.lock_passes().waits.clear();
            return Vec::new();
        }
        let deadline = Instant::now() + self.budget;
        let left = cancel.run_until_cancelled(self.left(deadline)).await;
        let Some((settling, mut left, mut said)) = left else {
            return Vec::new();
        };
        said.retain(|s| self.lock_passes().told.insert(s.clone()));
        if let Some(next) = self.lock_passes().next.take()
            && let Some(at) = left.iter().position(|(_, name)| *name == next)
        {
            left.rotate_left(at);
        }
        for (slug, name) in left {
            if cancel.is_cancelled() {
                break;
            }
            let Ok((held, guard)) = self.locks.slugs.try_lock(slug.clone()) else {
                continue;
            };
            let note = settling.unfinished(&name);
            let waits = self.lock_passes().waits.remove(&name);
            if let Some(wait) = waits
                && wait.note == note
                && Instant::now() < wait.until
            {
                self.lock_passes().waits.insert(name, wait);
                continue;
            }
            let settled = self.settle(deadline, &held, &slug, &name, cancel).await;
            if settled.is_err() && cancel.is_cancelled() {
                break;
            }
            let failed = match &settled {
                Ok(done) => matches!(done, Recovery::Undone(Back::NotStarted(_))),
                // The time of this pass was over before anything was tried.
                Err(e) if e == DEADLINE_EXCEEDED => {
                    self.lock_passes().next = Some(name);
                    break;
                }
                Err(_) => true,
            };
            if failed {
                let wait = Wait {
                    slug: slug.clone(),
                    note: settling.unfinished(&name),
                    until: Instant::now() + START_RETRY,
                };
                self.lock_passes().waits.insert(name.clone(), wait);
            }
            // After the wait is there, so that what the user does next ends it.
            drop(guard);
            let each_time = matches!(
                settled,
                Ok(Recovery::Stays {
                    each_time: true,
                    ..
                })
            );
            let what = settled.map_or_else(|e| e, |done| done.text(&name));
            if !what.is_empty() && (self.lock_passes().told.insert(what.clone()) || each_time) {
                said.push(what);
            }
        }
        said
    }

    fn lock_passes(&self) -> std::sync::MutexGuard<'_, Passes> {
        lock_passes(&self.passes)
    }

    /// Go `settleSetAside` (setaside.go:89-101). `cancel` ends the waits, never the change itself.
    pub async fn settle(
        &self,
        deadline: Instant,
        held: &HeldSlug,
        slug: &str,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<Recovery, String> {
        held.verify(slug).map_err(|e| e.to_string())?;
        // Go ctxMutex.LockCtx: a context already done is refused before the lock.
        if Instant::now() >= deadline {
            return Err(DEADLINE_EXCEEDED.to_owned());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let fence = self.locks.reconcile.lock(left, cancel).await?;
        let _reconcile = fence.ok_or_else(|| DEADLINE_EXCEEDED.to_owned())?;
        // Go waits here without a bound; every wait counts against the one budget.
        let _replacing = tokio::time::timeout_at(deadline, self.locks.lock_replacing(name))
            .await
            .map_err(|_| DEADLINE_EXCEEDED.to_owned())?;
        // A gated one is left to the guard, so the network is not needed.
        let gate = StartGate {
            direct: &self.docker,
            leaving: None,
            fence_network: None,
            container: None,
        };
        let gated = (self.gated_slug)(slug);
        // Not `cancel`: an undo that is cut off leaves no version running.
        let seen_through = CancellationToken::new();
        let done = self
            .runtime
            .recover_deploy(held, slug, name, gate, gated, seen_through);
        match tokio::time::timeout_at(deadline + CLEANUP_SLACK, done).await {
            Ok(done) => done.map_err(|e| e.to_string()),
            Err(_) => Err(format!("{name}: {DEADLINE_EXCEEDED}")),
        }
    }
}

/// Go `withoutSetAside` (setaside.go:250-264).
pub fn without_set_aside(items: Vec<Summary>) -> Vec<Summary> {
    let names: std::collections::HashSet<String> =
        items.iter().map(|c| first_name(&c.names)).collect();
    items
        .into_iter()
        .filter(|c| {
            let base = set_aside_base(&first_name(&c.names), &c.labels);
            !base.is_some_and(|base| names.contains(&base))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::fake::{Container, FakeDocker};
    use crate::docker::{DESKTOP_RUNTIME, LABEL_MANAGED, LABEL_RUNTIME};
    use cashpilot_desktop_app::{FakeContainerRuntime, OpenDeploy};

    const PAWNS: &str = "cashpilot-pawns";
    /// The folder of the engine that a test is about.
    const HERE: &str = "id-here";

    /// The app does not close.
    fn never() -> CancellationToken {
        CancellationToken::new()
    }

    fn aside(slug: &str) -> Container {
        Container {
            id: format!("id-old-{slug}"),
            name: format!("cashpilot-{slug}-replaced"),
            labels: [
                (LABEL_MANAGED, "true"),
                (LABEL_RUNTIME, DESKTOP_RUNTIME),
                (LABEL_SERVICE, slug),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
            state: "exited".into(),
            ..Default::default()
        }
    }

    /// All locks, as the app makes them from its one locker.
    fn locks(slugs: SlugLocker) -> Arc<FenceLocks> {
        let fence = Arc::new(FenceLock::new(slugs.clone()));
        Arc::new(FenceLocks::new(slugs, fence))
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn note(attempt: &str) -> OpenDeploy {
        OpenDeploy {
            service: "pawns".into(),
            old: "id-old-pawns".into(),
            attempt: attempt.into(),
            ..OpenDeploy::default()
        }
    }

    /// The fence over a Docker with these containers.
    fn fence(asides: &[&str]) -> (SetAside<FakeDocker>, Arc<FakeContainerRuntime>) {
        let (_, one, runtime) = fence_of_all(asides);
        (one, runtime)
    }

    fn fence_of_all(
        asides: &[&str],
    ) -> (SetAsides, SetAside<FakeDocker>, Arc<FakeContainerRuntime>) {
        let d = FakeDocker::default();
        for slug in asides {
            d.add(aside(slug));
        }
        let runtime = Arc::new(FakeContainerRuntime::default());
        let locks = locks(SlugLocker::new());
        let all = SetAsides::new(locks, Arc::default(), |s| s == "node");
        let one = all.on(HERE, d, runtime.clone());
        (all, one, runtime)
    }

    fn recovered(runtime: &FakeContainerRuntime) -> Vec<String> {
        let calls = runtime.calls().into_iter();
        calls
            .filter_map(|c| c.strip_prefix("recover_deploy:").map(str::to_owned))
            .collect()
    }

    #[test]
    fn set_aside_base_is_gos() {
        let c = aside("foo");
        assert_eq!(
            set_aside_base("/cashpilot-foo-replaced", &c.labels),
            Some("cashpilot-foo".into())
        );
        // A service slugged foo-replaced is not foo's.
        let c2 = aside("foo-replaced");
        assert_eq!(set_aside_base("cashpilot-foo-replaced", &c2.labels), None);
        let mut p = c.labels.clone();
        p.insert("cashpilot.proxy".into(), "1".into());
        assert_eq!(set_aside_base("cashpilot-foo-replaced", &p), None);
    }

    // Go slughold take (slughold.go:212-229) and ctxMutex.LockCtx: a budget already spent is
    // refused before any lock or call, and a wait that outlives it ends with Go's deadline error.
    #[tokio::test(start_paused = true)]
    async fn an_expired_budget_is_a_deadline_error_not_a_panic() {
        let locks = SlugLocker::default();
        let expired = "pawns: context deadline exceeded";
        let spent = lock_within(&locks, "pawns", Instant::now(), &never()).await;
        assert_eq!(spent.err().unwrap(), expired, "a free lock is not taken");
        let (_h, _g) = locks.try_lock("pawns").unwrap();
        let soon = Instant::now() + Duration::from_millis(15);
        let late = lock_within(&locks, "pawns", soon, &never()).await;
        assert_eq!(late.err().unwrap(), expired, "a held lock is waited for");
        let (s, runtime) = fence(&["pawns"]);
        let (held, _release) = s.locks.slugs.try_lock("pawns").unwrap();
        let late = s
            .settle(Instant::now(), &held, "pawns", PAWNS, &never())
            .await;
        assert_eq!(late.unwrap_err(), "context deadline exceeded");
        assert!(recovered(&runtime).is_empty());
    }

    /// Whoever holds the reconcile lock or the replacement lock does not hold a recovery past its
    /// budget, and it works again once the lock is free.
    #[tokio::test(start_paused = true)]
    async fn each_lock_is_waited_for_within_the_budget() {
        let (s, runtime) = fence(&["pawns"]);
        let (held, _release) = s.locks.slugs.try_lock("pawns").unwrap();
        for lock in ["reconcile", "replacing"] {
            let (mut reconcile, mut replacing) = (None, None);
            match lock {
                "reconcile" => {
                    reconcile = Some(s.locks.reconcile.lock(SET_ASIDE_BUDGET, &never()).await)
                }
                _ => replacing = Some(s.locks.lock_replacing(PAWNS).await),
            }
            let soon = Instant::now() + Duration::from_millis(50);
            let late = s.settle(soon, &held, "pawns", PAWNS, &never()).await;
            assert_eq!(late.unwrap_err(), "context deadline exceeded", "{lock}");
            assert!(recovered(&runtime).is_empty(), "{lock}");
            drop((reconcile, replacing));
        }
        s.settle(far(), &held, "pawns", PAWNS, &never())
            .await
            .unwrap();
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// Go TestRecoveryWaitsForLocksWithinOneBudget: a busy service takes the budget with it.
    #[tokio::test(start_paused = true)]
    async fn recovery_waits_for_locks_within_one_budget() {
        let (s, runtime) = fence(&["orderly", "pending"]);
        let (_h, _g) = s.locks.slugs.try_lock("orderly").unwrap();
        assert!(s.recover_all(&never()).await.is_empty());
        assert!(recovered(&runtime).is_empty());
    }

    /// Go TestRecoveryDockerCallsCountAgainstTheBudget and
    /// TestAnUndoneUpdateStartsTheOldContainerWhenTheBudgetEndsAtTheRename: a recovery that began
    /// in time may still finish, but does not run for ever, and no other one begins after it.
    #[tokio::test(start_paused = true)]
    async fn a_recovery_that_began_in_time_may_finish() {
        for (takes, said) in [
            (
                SET_ASIDE_BUDGET + CLEANUP_SLACK / 2,
                "Undid the last deploy",
            ),
            (
                SET_ASIDE_BUDGET + CLEANUP_SLACK * 2,
                "cashpilot-orderly: context deadline exceeded",
            ),
        ] {
            let (s, runtime) = fence(&["orderly", "pending"]);
            runtime.set_recover(move |_, _| {
                Box::pin(async move {
                    tokio::time::sleep(takes).await;
                    Ok(Recovery::Undone(Back::Started))
                })
            });
            let got = s.recover_all(&never()).await;
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].starts_with(said), "{got:?}");
            assert_eq!(recovered(&runtime), ["cashpilot-orderly"]);
        }
    }

    /// Each name comes once, from a note as well as from a container, with the catalog's word on
    /// whether it is gated, and what the user has to know is said.
    #[tokio::test]
    async fn the_app_start_settles_each_name_once_and_says_what_it_did() {
        let (s, runtime) = fence(&["pawns", "node"]);
        s.settling.write(PAWNS, &note("a")).unwrap();
        let mut gone = note("b");
        gone.service = "gone".into();
        s.settling.write("cashpilot-gone", &gone).unwrap();
        runtime.set_recover(|name, gated| {
            Box::pin(async move {
                assert_eq!(gated, name == "cashpilot-node");
                match name.as_str() {
                    PAWNS => Ok(Recovery::Undone(Back::Refused("its route".into()))),
                    "cashpilot-node" => Err(ContainerError::Failed("no answer".into())),
                    _ => Ok(Recovery::Nothing),
                }
            })
        });
        let said = s.recover_all(&never()).await;
        assert_eq!(
            recovered(&runtime),
            [PAWNS, "cashpilot-node", "cashpilot-gone"]
        );
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("Undid the last deploy of cashpilot-pawns"));
        assert!(said[0].ends_with("is kept stopped: its route"));
        assert!(said[1].contains("no answer"), "{said:?}");
    }

    /// Docker can list the name that a link gives before the own one. The set-aside container is
    /// found at the app start all the same, also without a note.
    #[tokio::test]
    async fn a_set_aside_container_that_has_a_link_is_found() {
        let (s, runtime) = fence(&[]);
        let mut c = aside("pawns");
        c.links = vec!["/db/earner".into()];
        s.docker.add(c);
        s.recover_all(&never()).await;
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// A stopped container that the guard would start and that has another name now is told once,
    /// with what to do. Anything that the guard does not start anyway is not mentioned.
    #[tokio::test]
    async fn one_that_has_another_name_now_is_told_once() {
        let own = "cashpilot-node";
        for name in ["0123456789ab_cashpilot-node-replaced", "kept-by-me"] {
            for (case, says) in [
                ("alone", "Rename it back to cashpilot-node"),
                ("beside", "Remove kept in Docker when"),
                ("unclear", "do not say which copy"),
                ("runs", ""),
                ("proxied", ""),
                ("not gated", ""),
                ("noted", ""),
            ] {
                let (s, _) = fence(&[]);
                let mut c = aside("node");
                (c.id, c.name) = ("old".into(), name.into());
                let mut label = |key: &str, to: &str| c.labels.insert(key.into(), to.into());
                match case {
                    "beside" => {
                        let mut new = aside("node");
                        (new.id, new.name, new.state) =
                            ("new".into(), own.into(), "running".into());
                        s.docker.add(new);
                    }
                    "unclear" => drop(label("cashpilot.instance", "two")),
                    "proxied" => drop(label("cashpilot.proxy", "7")),
                    "not gated" => drop(label(LABEL_SERVICE, "pawns")),
                    "noted" => {
                        let mut note = note("a");
                        (note.service, note.old) = ("node".into(), "old".into());
                        s.settling.write(own, &note).unwrap();
                    }
                    "runs" => c.state = "running".into(),
                    _ => {}
                }
                s.docker.add(c);
                let said = s.recover_all(&never()).await;
                let told = said.iter().filter(|t| t.contains(name)).collect::<Vec<_>>();
                assert_eq!(
                    told.len(),
                    usize::from(!says.is_empty()),
                    "{case}: {said:?}"
                );
                let says = says.replace("kept", name);
                assert!(told.iter().all(|t| t.contains(&says)), "{case}: {said:?}");
                // What its note keeps from being told is told when the note is over.
                if case == "noted" {
                    s.settling.over(own, false).unwrap();
                    let said = s.recover_all(&never()).await;
                    assert!(said.iter().any(|t| t.contains(name)), "{said:?}");
                }
                // Neither another start of the list nor the pass says it again.
                assert!(
                    !s.recover_all(&never())
                        .await
                        .iter()
                        .any(|t| t.contains(name))
                );
                s.settling.write(PAWNS, &note("b")).unwrap();
                assert!(
                    !s.guard_pass(&never())
                        .await
                        .iter()
                        .any(|t| t.contains(name))
                );
            }
        }
    }

    /// A rename while the app runs is told by the pass that has something to settle.
    #[tokio::test]
    async fn a_pass_tells_of_another_name_too() {
        let (s, _) = fence(&[]);
        assert!(s.recover_all(&never()).await.is_empty());
        let mut c = aside("node");
        c.name = "kept-by-me".into();
        s.docker.add(c);
        s.settling.write(PAWNS, &note("a")).unwrap();
        let said = s.guard_pass(&never()).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("kept-by-me was made as cashpilot-node"));
        assert!(s.guard_pass(&never()).await.is_empty());
    }

    /// Docker does not list the containers, or the notes cannot be read: the user is told while
    /// there is something to settle, and never otherwise.
    #[tokio::test]
    async fn a_list_that_fails_is_said_while_a_note_is_there() {
        let (s, runtime) = fence(&["pawns"]);
        s.docker.fail_call("GET /containers/json", "daemon down");
        assert!(s.recover_all(&never()).await.is_empty());
        s.settling.write(PAWNS, &note("a")).unwrap();
        let said = s.recover_all(&never()).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains(PAWNS) && said[0].contains("daemon down"));
        assert!(
            s.guard_pass(&never()).await.is_empty(),
            "once in a run of the app"
        );
        assert!(recovered(&runtime).is_empty());

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("id-here"), "not a folder").unwrap();
        s.settling.set_root(dir.path().to_owned());
        s.docker.fail.lock().unwrap().clear();
        let said = s.recover_all(&never()).await;
        assert!(said[0].contains("cannot be read"), "{said:?}");
        assert!(s.guard_pass(&never()).await.is_empty());
    }

    /// A stop of the user that could not be saved in the note of a deploy is saved by a later round,
    /// also while Docker does not answer. Not while something else has the service.
    #[tokio::test]
    async fn a_stop_that_was_not_saved_is_saved_by_a_later_round() {
        let (s, _) = fence(&["pawns"]);
        let dir = tempfile::tempdir().unwrap();
        s.settling.set_root(dir.path().to_owned());
        s.docker.fail_call("GET /containers/json", "daemon down");
        let mut open = note("a");
        open.started_at = "then".into();
        s.settling.write(PAWNS, &open).unwrap();
        let in_the_way = dir.path().join("id-here").join(format!("{PAWNS}+new"));
        std::fs::create_dir(&in_the_way).unwrap();
        s.settling.stop_wanted(PAWNS, open).unwrap_err();
        let saved = || {
            // As the next start of the app reads it.
            let next = OpenDeploys::default();
            next.set_root(dir.path().to_owned());
            let Unfinished::Open(open) = next.on("id-here").unfinished(PAWNS) else {
                panic!("no note");
            };
            open.started_at.is_empty()
        };
        s.guard_pass(&never()).await;
        assert!(!saved());
        std::fs::remove_dir(&in_the_way).unwrap();
        let busy = s.locks.slugs.try_lock("pawns").unwrap();
        s.guard_pass(&never()).await;
        assert!(!saved());
        drop(busy);
        s.guard_pass(&never()).await;
        assert!(saved());
    }

    /// A note about another Docker is neither tried nor told. One of this Docker from before its ID
    /// changed is settled. A folder that cannot be read is named once, and the rest goes on.
    #[tokio::test]
    async fn notes_of_other_engines_are_settled_only_when_they_are_ours() {
        let (s, runtime) = fence(&["pawns"]);
        let dir = tempfile::tempdir().unwrap();
        s.settling.set_root(dir.path().to_owned());
        let old = s.settling.on("id-old");
        let mut ours = note("a");
        ours.old = "id-old-pawns".into();
        old.write(PAWNS, &ours).unwrap();
        let mut other = note("b");
        (other.service, other.old) = ("other".into(), "not here".into());
        old.write("cashpilot-other", &other).unwrap();
        std::fs::write(dir.path().join("id-broken"), "").unwrap();
        let said = s.recover_all(&never()).await;
        assert_eq!(recovered(&runtime), [PAWNS]);
        let named = said.iter().filter(|t| t.contains("id-broken")).count();
        assert_eq!(named, 1, "{said:?}");
        assert!(!said.iter().any(|t| t.contains("cashpilot-other")));
        assert!(!(s.guard_pass(&never()).await.iter()).any(|t| t.contains("id-broken")));
        s.docker.fail_call("GET /containers/json", "daemon down");
        let said = s.recover_all(&never()).await;
        assert!(
            !said.iter().any(|t| t.contains("cashpilot-other")),
            "{said:?}"
        );
    }

    /// The app has just started, and no engine answered yet: nobody knows whose the notes are, and
    /// the user is told of all, once. When one answers, a note of another one is not settled there,
    /// and one of this one is.
    #[tokio::test]
    async fn at_a_cold_start_only_our_notes_are_settled() {
        let locks = locks(SlugLocker::new());
        let all = SetAsides::new(locks, Arc::default(), |_| false);
        let dir = tempfile::tempdir().unwrap();
        all.settling.set_root(dir.path().to_owned());
        let mut other = note("b");
        (other.service, other.old) = ("other".into(), "not here".into());
        // Not from `all.settling`: that would count as an engine that was asked.
        let first = OpenDeploys::default();
        first.set_root(dir.path().to_owned());
        let first = first.on("id-first");
        first.write("cashpilot-other", &other).unwrap();
        first.write(PAWNS, &note("a")).unwrap();
        let said = all.without_engine("daemon down").concat();
        for part in ["cashpilot-other", PAWNS, "daemon down"] {
            assert!(said.contains(part), "{said}");
        }
        assert!(all.without_engine("daemon down").is_empty());
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let runtime = Arc::new(FakeContainerRuntime::default());
        let s = all.on(HERE, d, runtime.clone());
        s.recover_all(&never()).await;
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// Two engines have the same service, and the same goes wrong on both. What the one waits for
    /// and what was told about it say nothing about the other one. The same one again goes on with
    /// what it had.
    #[tokio::test(start_paused = true)]
    async fn each_engine_has_its_own_waits_and_messages() {
        let all = SetAsides::new(locks(SlugLocker::new()), Arc::default(), |_| false);
        let dir = tempfile::tempdir().unwrap();
        all.settling.set_root(dir.path().to_owned());
        let runtime = Arc::new(FakeContainerRuntime::default());
        runtime.set_recover(|_, _| {
            Box::pin(async { Err(ContainerError::Failed("could not stop it".into())) })
        });
        let on = |engine: &str| {
            let d = FakeDocker::default();
            d.add(aside("pawns"));
            all.on(engine, d, runtime.clone())
        };
        for engine in ["id-one", "id-two"] {
            on(engine).settling.write(PAWNS, &note("a")).unwrap();
        }
        for (engine, tries, told) in [("id-one", 1, 1), ("id-one", 1, 0), ("id-two", 2, 1)] {
            let said = on(engine).guard_pass(&never()).await;
            assert_eq!(said.len(), told, "{engine}: {said:?}");
            assert_eq!(recovered(&runtime).len(), tries, "{engine}");
        }
    }

    /// The engine that was asked before has notes too. The user reads only of those of this one.
    #[tokio::test]
    async fn the_notes_of_a_pass_are_those_of_its_engine() {
        for listed in [true, false] {
            let all = SetAsides::new(locks(SlugLocker::new()), Arc::default(), |_| false);
            let dir = tempfile::tempdir().unwrap();
            all.settling.set_root(dir.path().to_owned());
            for (engine, name) in [("id-before", "cashpilot-before"), (HERE, PAWNS)] {
                std::fs::create_dir(dir.path().join(engine)).unwrap();
                std::fs::write(dir.path().join(engine).join(name), "half a rec").unwrap();
            }
            all.settling.engine().asked("id-before");
            let d = FakeDocker::default();
            if !listed {
                d.fail_call("GET /containers/json", "daemon down");
            }
            let s = all.on(HERE, d, Arc::new(FakeContainerRuntime::default()));
            let said = s.recover_all(&never()).await.concat();
            assert!(said.contains(PAWNS), "{listed}: {said}");
            assert!(!said.contains("cashpilot-before"), "{listed}: {said}");
        }
    }

    /// A note that cannot be read names no service. The user is told which file it is, and an empty
    /// one is left for the next deploy or removal.
    #[tokio::test]
    async fn a_note_that_cannot_be_read_is_said() {
        let (s, runtime) = fence(&[]);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("id-here");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(PAWNS), "half a rec").unwrap();
        std::fs::write(folder.join("cashpilot-empty"), "").unwrap();
        s.settling.set_root(dir.path().to_owned());
        let said = s.recover_all(&never()).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains(&folder.join(PAWNS).display().to_string()));
        assert!(
            s.guard_pass(&never()).await.is_empty(),
            "once in a run of the app"
        );
        assert!(recovered(&runtime).is_empty());
    }

    /// The pass looks at nothing while there is no note, and leaves a busy service alone.
    #[tokio::test(start_paused = true)]
    async fn a_pass_runs_only_for_a_note_and_never_waits() {
        let (s, runtime) = fence(&["pawns"]);
        assert!(s.guard_pass(&never()).await.is_empty());
        assert!(s.docker.calls.lock().unwrap().is_empty());
        s.settling.write(PAWNS, &note("a")).unwrap();
        let busy = s.locks.slugs.try_lock("pawns").unwrap();
        let before = Instant::now();
        assert!(s.guard_pass(&never()).await.is_empty());
        assert_eq!(Instant::now(), before);
        assert!(recovered(&runtime).is_empty());
        drop(busy);
        s.guard_pass(&never()).await;
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// A second pass that comes during the first does nothing.
    #[tokio::test(start_paused = true)]
    async fn one_pass_at_a_time() {
        let (s, runtime) = fence(&["pawns"]);
        s.settling.write(PAWNS, &note("a")).unwrap();
        runtime.set_recover(|_, _| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(Recovery::Nothing)
            })
        });
        let calls = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let lists = s.docker.calls.lock().unwrap().len();
            assert!(s.guard_pass(&never()).await.is_empty());
            assert_eq!(s.docker.calls.lock().unwrap().len(), lists);
        };
        let never = never();
        tokio::join!(s.guard_pass(&never), calls);
        assert_eq!(recovered(&runtime).len(), 1);
    }

    /// The first service takes all the time of a pass. The second one was not tried, so it does not
    /// wait: the next pass tries it.
    #[tokio::test(start_paused = true)]
    async fn a_service_that_was_not_tried_does_not_wait() {
        let (s, runtime) = fence(&[]);
        for slug in ["pawns", "second"] {
            let mut note = note("a");
            note.service = slug.into();
            let name = format!("cashpilot-{slug}");
            s.settling.write(&name, &note).unwrap();
        }
        runtime.set_recover(|name, _| {
            Box::pin(async move {
                if name == PAWNS {
                    tokio::time::sleep(SET_ASIDE_BUDGET + CLEANUP_SLACK * 2).await;
                }
                Ok(Recovery::Nothing)
            })
        });
        assert_eq!(s.guard_pass(&never()).await.len(), 1);
        assert_eq!(recovered(&runtime), [PAWNS]);
        assert!(s.guard_pass(&never()).await.is_empty());
        assert_eq!(recovered(&runtime), [PAWNS, "cashpilot-second"]);
    }

    /// The first service takes the time of each pass and waits for the user, so no pause follows.
    /// The others have their turn all the same, and it does too.
    #[tokio::test(start_paused = true)]
    async fn a_slow_service_does_not_take_the_turn_of_the_others() {
        let (s, runtime) = fence(&[]);
        for slug in ["pawns", "second", "third"] {
            let mut note = note("a");
            note.service = slug.into();
            let name = format!("cashpilot-{slug}");
            s.settling.write(&name, &note).unwrap();
        }
        runtime.set_recover(|_, _| {
            Box::pin(async move {
                tokio::time::sleep(SET_ASIDE_BUDGET + CLEANUP_SLACK / 2).await;
                Ok(Recovery::Stays {
                    why: "look at it".into(),
                    each_time: false,
                })
            })
        });
        for _ in 0..4 {
            s.guard_pass(&never()).await;
        }
        let order = [PAWNS, "cashpilot-second", "cashpilot-third", PAWNS];
        assert_eq!(recovered(&runtime), order);
    }

    /// After a failed step a pass waits, unless the note is another one or the user did something.
    #[tokio::test(start_paused = true)]
    async fn a_pass_waits_after_a_failed_step() {
        for failed in [
            Err(ContainerError::Failed("could not stop it".into())),
            Ok(Recovery::Undone(Back::NotStarted("no port".into()))),
        ] {
            let (all, s, runtime) = fence_of_all(&["pawns"]);
            s.settling.write(PAWNS, &note("a")).unwrap();
            let case = format!("{failed:?}");
            runtime.set_recover(move |_, _| {
                let failed = failed.clone();
                Box::pin(async move { failed })
            });
            let tries = || recovered(&runtime).len();
            assert_eq!(s.guard_pass(&never()).await.len(), 1, "{case}");
            tokio::time::advance(START_RETRY - Duration::from_secs(1)).await;
            s.guard_pass(&never()).await;
            assert_eq!(tries(), 1, "{case}");
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(
                s.guard_pass(&never()).await.is_empty(),
                "{case}: told before"
            );
            assert_eq!(tries(), 2, "{case}");
            all.acted("pawns-2");
            s.guard_pass(&never()).await;
            assert_eq!(tries(), 2, "{case}: another service");
            all.acted("pawns");
            s.guard_pass(&never()).await;
            assert_eq!(tries(), 3, "{case}");
            s.settling.write(PAWNS, &note("b")).unwrap();
            s.guard_pass(&never()).await;
            assert_eq!(tries(), 4, "{case}");
            s.guard_pass(&never()).await;
            assert_eq!(tries(), 4, "{case}");
        }
    }

    /// A service whose own name ends in a number is not a copy of the one without it.
    #[tokio::test(start_paused = true)]
    async fn an_action_ends_only_the_waits_of_its_own_service() {
        let first_of_second = "cashpilot-pawns-2";
        for (acted, tried) in [("pawns", PAWNS), ("pawns-2", first_of_second)] {
            let (all, s, runtime) = fence_of_all(&["pawns", "pawns-2"]);
            for (slug, name) in [("pawns", PAWNS), ("pawns-2", first_of_second)] {
                let mut note = note("a");
                note.service = slug.into();
                s.settling.write(name, &note).unwrap();
            }
            runtime.set_recover(|_, _| {
                Box::pin(async { Err(ContainerError::Failed("could not stop it".into())) })
            });
            s.guard_pass(&never()).await;
            assert_eq!(recovered(&runtime), [PAWNS, first_of_second]);
            all.acted(acted);
            s.guard_pass(&never()).await;
            assert_eq!(recovered(&runtime)[2..], [tried], "{acted}");
        }
        // Copy 2 of the service itself waits for its own service.
        let (all, s, runtime) = fence_of_all(&[]);
        s.settling.write(first_of_second, &note("a")).unwrap();
        runtime.set_recover(|_, _| {
            Box::pin(async { Err(ContainerError::Failed("could not stop it".into())) })
        });
        for (acted, tries) in [("pawns-2", 1), ("pawns", 2)] {
            s.guard_pass(&never()).await;
            all.acted(acted);
            s.guard_pass(&never()).await;
            assert_eq!(recovered(&runtime).len(), tries, "{acted}");
        }
    }

    /// What waits for the user is said once in a run of the app. That two copies run is said each
    /// time.
    #[tokio::test]
    async fn a_pass_repeats_only_that_two_copies_run() {
        for each_time in [false, true] {
            let (s, runtime) = fence(&["pawns"]);
            s.settling.write(PAWNS, &note("a")).unwrap();
            runtime.set_recover(move |_, _| {
                let why = "look at it".to_owned();
                Box::pin(async move { Ok(Recovery::Stays { why, each_time }) })
            });
            assert_eq!(s.guard_pass(&never()).await, ["look at it"]);
            assert_eq!(s.guard_pass(&never()).await.len(), usize::from(each_time));
            assert_eq!(recovered(&runtime).len(), 2);
        }
    }

    #[test]
    fn a_set_aside_container_beside_its_replacement_is_not_listed() {
        let named = |name: &str, slug: &str| Summary {
            names: vec![format!("/{name}")],
            labels: aside(slug).labels,
            ..Default::default()
        };
        let left = without_set_aside(vec![
            named(PAWNS, "pawns"),
            named("cashpilot-pawns-replaced", "pawns"),
            named("cashpilot-other-replaced", "other"),
        ]);
        let names: Vec<String> = left.iter().map(|c| first_name(&c.names)).collect();
        assert_eq!(names, ["cashpilot-pawns", "cashpilot-other-replaced"]);
    }

    /// Another process has a service while it deploys it. Its new container is not finished yet,
    /// and that must not look like a deploy that died.
    #[tokio::test(start_paused = true)]
    async fn a_deploy_of_another_process_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = SlugLocker::in_folder(dir.path());
        let (mut s, runtime) = fence(&["pawns"]);
        s.locks = locks(SlugLocker::in_folder(dir.path()));
        let deploys = theirs.try_lock("pawns").unwrap();
        s.recover_all(&never()).await;
        s.guard_pass(&never()).await;
        assert!(recovered(&runtime).is_empty());
        drop(deploys);
        s.recover_all(&never()).await;
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// The fence is for one process at a time, a wait for it does not block the thread, and one
    /// that is given up leaves nothing behind.
    #[tokio::test]
    async fn the_fence_is_for_one_process_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let new = || FenceLock::new(SlugLocker::in_folder(dir.path()));
        let (ours, theirs) = (new(), new());
        let moment = Duration::from_millis(50);
        let held = theirs.lock(moment, &never()).await.unwrap().unwrap();
        assert!(
            ours.lock(moment, &never()).await.unwrap().is_none(),
            "the limit"
        );
        let given_up = tokio::time::timeout(moment, ours.lock(SET_ASIDE_BUDGET, &never())).await;
        assert!(given_up.is_err());
        let never = never();
        let (got, ()) = tokio::join!(ours.lock(SET_ASIDE_BUDGET, &never), async {
            tokio::time::sleep(moment).await;
            drop(held);
        });
        let _ours = got.unwrap().unwrap();
        assert!(theirs.lock(moment, &never).await.unwrap().is_none());
        // Without a lock that works, nobody has the fence.
        let broken = tempfile::tempdir().unwrap();
        std::fs::create_dir(broken.path().join("data")).unwrap();
        std::fs::write(broken.path().join("data/locks"), b"").unwrap();
        let broken = FenceLock::new(SlugLocker::in_folder(broken.path()));
        assert!(broken.lock(moment, &never).await.is_err());
    }

    /// A wait for a lock ends when the app closes, and nothing was changed. The user is not told:
    /// the next start of the app does it.
    #[tokio::test(start_paused = true)]
    async fn a_wait_for_a_lock_ends_when_the_app_closes() {
        let dir = tempfile::tempdir().unwrap();
        for case in ["service", "fence here", "fence of the other process"] {
            let d = FakeDocker::default();
            d.add(aside("pawns"));
            let runtime = Arc::new(FakeContainerRuntime::default());
            let locks = locks(SlugLocker::in_folder(dir.path()));
            let all = SetAsides::new(locks, Arc::default(), |_| false);
            let s = all.on(HERE, d, runtime.clone());
            let theirs = FenceLock::new(SlugLocker::in_folder(dir.path()));
            let (mut service, mut fence) = (None, None);
            match case {
                "service" => service = Some(s.locks.slugs.try_lock("pawns").unwrap()),
                "fence here" => fence = Some(s.locks.reconcile.lock(s.budget, &never()).await),
                _ => fence = Some(theirs.lock(s.budget, &never()).await),
            }
            let cancel = CancellationToken::new();
            let began = Instant::now();
            let closes = async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                cancel.cancel();
            };
            let (said, ()) = tokio::join!(s.recover_all(&cancel), closes);
            assert!(said.is_empty(), "{case}: {said:?}");
            assert!(began.elapsed() < Duration::from_secs(2), "{case}");
            assert!(s.guard_pass(&cancel).await.is_empty(), "{case}");
            assert!(recovered(&runtime).is_empty(), "{case}");
            drop((service, fence));
            assert!(s.recover_all(&cancel).await.is_empty(), "{case}");
            assert!(recovered(&runtime).is_empty(), "{case}: none begins");
            s.recover_all(&never()).await;
            assert_eq!(recovered(&runtime), [PAWNS], "{case}");
        }
    }
}
