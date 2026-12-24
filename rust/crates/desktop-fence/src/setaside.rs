//! When the fence settles deploys that are not finished (Go `internal/runtime/setaside.go`,
//! R40): at the app start, and in the guard's pass. What is done with each one is
//! [`ContainerRuntime::recover_deploy`]; here are the names, the locks and the time for it.

use crate::docker::{
    DEADLINE_EXCEEDED, Docker, DockerError, LABEL_SERVICE, Summary, first_name, is_proxied,
};
use crate::failed_starts::START_RETRY;
use crate::lanfence::is_gated;
use cashpilot_desktop_app::{
    Back, ContainerError, ContainerRuntime, HeldSlug, OpenDeploys, Recovery, SlugLocker,
    SlugReleaseGuard, StartGate, Unfinished, listed_name, own_name,
};
pub use cashpilot_desktop_app::{SET_ASIDE_SUFFIX, set_aside_base};
use cashpilot_desktop_native::i18n::ts;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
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
#[derive(Default)]
pub struct FenceLocks {
    pub slugs: SlugLocker,
    pub reconcile: Arc<tokio::sync::Mutex<()>>,
    replacing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl FenceLocks {
    /// Go `lockReplacing`: name's replacement lock.
    pub async fn lock_replacing(&self, name: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self
            .replacing
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default()
            .clone();
        m.lock_owned().await
    }
}

/// Go `Locker.LockWithin` (slughold.go:212-229): waits for slug's lock until
/// `deadline`. A deadline already past is refused before the lock is tried, and a
/// wait that reaches it ends with Go's `"{slug}: context deadline exceeded"`. The
/// time left is read once per turn, saturating at zero, so a deadline that passes
/// between two reads is an error, never a panic.
pub async fn lock_within(
    locks: &SlugLocker,
    slug: &str,
    deadline: Instant,
) -> Result<(HeldSlug, SlugReleaseGuard), String> {
    let expired = || format!("{slug}: {DEADLINE_EXCEEDED}");
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(expired());
        }
        match locks.try_lock(slug.to_owned()) {
            Ok(pair) => return Ok(pair),
            Err(ContainerError::Busy(_)) => {
                tokio::time::sleep(Duration::from_millis(10).min(left)).await;
            }
            Err(e) => return Err(format!("{slug}: {e}")),
        }
    }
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

/// The deploys that are not finished, on one Docker.
pub struct SetAside<D: Docker> {
    pub docker: D,
    pub runtime: Arc<dyn ContainerRuntime>,
    pub locks: Arc<FenceLocks>,
    /// The same notes that the Docker engine crate writes.
    pub settling: Arc<OpenDeploys>,
    pub budget: Duration,
    /// Go `f.gated(slug)`: the catalog marks the service fence-gated.
    gated_slug: Box<dyn Fn(&str) -> bool + Send + Sync>,
    running: tokio::sync::Mutex<()>,
    passes: Mutex<Passes>,
}

/// What earlier passes of the guard leave for the next one.
#[derive(Default)]
struct Passes {
    /// The notes with a step that failed, and when it is tried again.
    waits: HashMap<String, (Unfinished, Instant)>,
    /// What the user was told in this run of the app.
    told: HashSet<String>,
    /// The first container that the last pass had no time for. The next one begins with it, so
    /// that a slow one does not keep the others from their turn.
    next: Option<String>,
}

impl<D: Docker> SetAside<D> {
    pub fn new(
        docker: D,
        runtime: Arc<dyn ContainerRuntime>,
        locks: Arc<FenceLocks>,
        settling: Arc<OpenDeploys>,
        gated_slug: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            gated_slug: Box::new(gated_slug),
            docker,
            runtime,
            locks,
            settling,
            budget: SET_ASIDE_BUDGET,
            running: tokio::sync::Mutex::default(),
            passes: Mutex::default(),
        }
    }

    /// The service and the name of each container that has a note or a set-aside container of ours,
    /// and what could not be read.
    async fn left(&self, deadline: Instant) -> (Vec<(String, String)>, Vec<String>) {
        let mut said = Vec::new();
        let notes = self.settling.all().unwrap_or_else(|e| {
            said.push(format!(
                "The notes about deploys that did not finish could not be read ({e}), so nothing was changed"
            ));
            Vec::new()
        });
        let items = match within(deadline, self.docker.list_desktop(false)).await {
            Ok(items) => items,
            Err(e) => {
                if !notes.is_empty() {
                    let names: Vec<&str> = notes.iter().map(|(name, _)| name.as_str()).collect();
                    said.push(format!(
                        "The last deploy of {} is not finished, and Docker did not list the containers ({e}), so nothing was changed",
                        names.join(", ")
                    ));
                }
                return (Vec::new(), said);
            }
        };
        said.extend(self.renamed(&items, &notes));
        let mut left: Vec<(String, String)> = Vec::new();
        for c in items {
            if let Some(base) = set_aside_base(&first_name(&c.names), &c.labels) {
                let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
                left.push((slug, base));
            }
        }
        for (name, note) in notes {
            if left.iter().any(|(_, seen)| *seen == name) {
                continue;
            }
            match note {
                Unfinished::Open(note) | Unfinished::Done(note) => left.push((note.service, name)),
                // It names no service, so nobody knows whose lock it needs. The user is told.
                Unfinished::Unreadable { why, .. } => said.push(format!(
                    "The note about the last deploy of {name} cannot be read ({why}), so nothing was changed. Choose Remove for this service, keep its data, and deploy it again"
                )),
                // A deploy or a removal of the service ends it.
                Unfinished::Empty { .. } | Unfinished::No => {}
            }
        }
        (left, said)
    }

    /// The stopped containers that the guard of the LAN fence would start, if they still had the
    /// name of their copy. For the user, once in this run of the app. One that a note is about is
    /// told by the recovery of that deploy.
    fn renamed(&self, items: &[Summary], notes: &[(String, Unfinished)]) -> Vec<String> {
        let noted = |id: &str| {
            notes.iter().any(|(_, note)| match note {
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
                Some(own) if taken(&own) => format!(
                    "{name} was made as {own}, and another container has that name now. CashPilot Desktop does not start {name}, because both use the same account and data. Remove {name} in Docker when you do not need it"
                ),
                Some(own) => format!(
                    "{name} was made as {own} and has another name now, so CashPilot Desktop does not start it. Rename it back to {own}, or remove it in Docker and deploy {slug} again"
                ),
                None => format!(
                    "The labels of {name} do not say which copy of {slug} it is, so CashPilot Desktop does not start it. Remove it in Docker, and deploy {slug} again when you need it"
                ),
            });
        }
        said
    }

    /// Go `RecoverSetAside` (setaside.go:53-82), at the app start: one budget for the list, every
    /// lock wait and every deploy that is settled. Never fails. Returns what it did and what it
    /// could not do, for the user: a service can be down now, and why.
    pub async fn recover_all(&self) -> Vec<String> {
        let deadline = Instant::now() + self.budget;
        let (left, mut said) = self.left(deadline).await;
        for (slug, name) in left {
            let Ok((held, guard)) = lock_within(&self.locks.slugs, &slug, deadline).await else {
                if Instant::now() >= deadline {
                    break;
                }
                continue;
            };
            let settled = self.settle(deadline, &held, &slug, &name).await;
            drop(guard);
            said.push(settled.map_or_else(|e| e, |done| text(&name, &done)));
        }
        said.retain(|s| !s.is_empty());
        // The guard does not say it again.
        self.lock_passes().told.extend(said.iter().cloned());
        said
    }

    /// One pass of the guard over the notes: a service that is busy is left for the next one, and
    /// a step that failed is not tried again for [`START_RETRY`]. One at a time. Returns what the
    /// user was not told yet in this run of the app, and each time that two copies run.
    pub async fn guard_pass(&self) -> Vec<String> {
        let Ok(_running) = self.running.try_lock() else {
            return Vec::new();
        };
        if matches!(self.settling.all(), Ok(notes) if notes.is_empty()) {
            self.lock_passes().waits.clear();
            return Vec::new();
        }
        let deadline = Instant::now() + self.budget;
        let (mut left, mut said) = self.left(deadline).await;
        said.retain(|s| self.lock_passes().told.insert(s.clone()));
        if let Some(next) = self.lock_passes().next.take()
            && let Some(at) = left.iter().position(|(_, name)| *name == next)
        {
            left.rotate_left(at);
        }
        for (slug, name) in left {
            let Ok((held, guard)) = self.locks.slugs.try_lock(slug.clone()) else {
                continue;
            };
            let note = self.settling.unfinished(&name);
            let waits = self.lock_passes().waits.remove(&name);
            if let Some((of, until)) = waits
                && of == note
                && Instant::now() < until
            {
                self.lock_passes().waits.insert(name, (of, until));
                continue;
            }
            let settled = self.settle(deadline, &held, &slug, &name).await;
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
                let until = Instant::now() + START_RETRY;
                let note = self.settling.unfinished(&name);
                self.lock_passes().waits.insert(name.clone(), (note, until));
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
            let what = settled.map_or_else(|e| e, |done| text(&name, &done));
            if !what.is_empty() && (self.lock_passes().told.insert(what.clone()) || each_time) {
                said.push(what);
            }
        }
        said
    }

    /// The user did something with the container `name`, so the next pass does not wait.
    pub fn acted(&self, name: &str) {
        self.lock_passes().waits.remove(name);
    }

    fn lock_passes(&self) -> std::sync::MutexGuard<'_, Passes> {
        self.passes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Go `settleSetAside` (setaside.go:89-101).
    pub async fn settle(
        &self,
        deadline: Instant,
        held: &HeldSlug,
        slug: &str,
        name: &str,
    ) -> Result<Recovery, String> {
        held.verify(slug).map_err(|e| e.to_string())?;
        // Go ctxMutex.LockCtx: a context already done is refused before the lock.
        if Instant::now() >= deadline {
            return Err(DEADLINE_EXCEEDED.to_owned());
        }
        let _reconcile = tokio::time::timeout_at(deadline, self.locks.reconcile.lock())
            .await
            .map_err(|_| DEADLINE_EXCEEDED.to_owned())?;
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
        let cancel = CancellationToken::new();
        let done = self
            .runtime
            .recover_deploy(held, slug, name, gate, gated, cancel);
        match tokio::time::timeout_at(deadline + CLEANUP_SLACK, done).await {
            Ok(done) => done.map_err(|e| e.to_string()),
            Err(_) => Err(format!("{name}: {DEADLINE_EXCEEDED}")),
        }
    }
}

/// [`Recovery::text`], in the language of the user where there is a translation.
fn text(name: &str, done: &Recovery) -> String {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    match done {
        Recovery::RemovedLeft => ts("go.runtime.aside.removedLeft", &[("name", &aside)]),
        Recovery::PutBack => ts(
            "go.runtime.aside.putBack",
            &[("name", name), ("aside", &aside)],
        ),
        done => done.text(name),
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
        let d = FakeDocker::default();
        for slug in asides {
            d.add(aside(slug));
        }
        let runtime = Arc::new(FakeContainerRuntime::default());
        let locks = Arc::new(FenceLocks::default());
        let s = SetAside::new(d, runtime.clone(), locks, Arc::default(), |s| s == "node");
        (s, runtime)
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
        let spent = lock_within(&locks, "pawns", Instant::now()).await;
        assert_eq!(spent.err().unwrap(), expired, "a free lock is not taken");
        let (_h, _g) = locks.try_lock("pawns").unwrap();
        let soon = Instant::now() + Duration::from_millis(15);
        let late = lock_within(&locks, "pawns", soon).await;
        assert_eq!(late.err().unwrap(), expired, "a held lock is waited for");
        let (s, runtime) = fence(&["pawns"]);
        let (held, _release) = s.locks.slugs.try_lock("pawns").unwrap();
        let late = s.settle(Instant::now(), &held, "pawns", PAWNS).await;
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
                "reconcile" => reconcile = Some(s.locks.reconcile.lock().await),
                _ => replacing = Some(s.locks.lock_replacing(PAWNS).await),
            }
            let soon = Instant::now() + Duration::from_millis(50);
            let late = s.settle(soon, &held, "pawns", PAWNS).await;
            assert_eq!(late.unwrap_err(), "context deadline exceeded", "{lock}");
            assert!(recovered(&runtime).is_empty(), "{lock}");
            drop((reconcile, replacing));
        }
        s.settle(far(), &held, "pawns", PAWNS).await.unwrap();
        assert_eq!(recovered(&runtime), [PAWNS]);
    }

    /// Go TestRecoveryWaitsForLocksWithinOneBudget: a busy service takes the budget with it.
    #[tokio::test(start_paused = true)]
    async fn recovery_waits_for_locks_within_one_budget() {
        let (s, runtime) = fence(&["orderly", "pending"]);
        let (_h, _g) = s.locks.slugs.try_lock("orderly").unwrap();
        assert!(s.recover_all().await.is_empty());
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
            let got = s.recover_all().await;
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
        let said = s.recover_all().await;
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
        s.recover_all().await;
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
                let said = s.recover_all().await;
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
                    let said = s.recover_all().await;
                    assert!(said.iter().any(|t| t.contains(name)), "{said:?}");
                }
                // Neither another start of the list nor the pass says it again.
                assert!(!s.recover_all().await.iter().any(|t| t.contains(name)));
                s.settling.write(PAWNS, &note("b")).unwrap();
                assert!(!s.guard_pass().await.iter().any(|t| t.contains(name)));
            }
        }
    }

    /// A rename while the app runs is told by the pass that has something to settle.
    #[tokio::test]
    async fn a_pass_tells_of_another_name_too() {
        let (s, _) = fence(&[]);
        assert!(s.recover_all().await.is_empty());
        let mut c = aside("node");
        c.name = "kept-by-me".into();
        s.docker.add(c);
        s.settling.write(PAWNS, &note("a")).unwrap();
        let said = s.guard_pass().await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("kept-by-me was made as cashpilot-node"));
        assert!(s.guard_pass().await.is_empty());
    }

    /// Docker does not list the containers, or the notes cannot be read: the user is told while
    /// there is something to settle, and never otherwise.
    #[tokio::test]
    async fn a_list_that_fails_is_said_while_a_note_is_there() {
        let (s, runtime) = fence(&["pawns"]);
        s.docker.fail_call("GET /containers/json", "daemon down");
        assert!(s.recover_all().await.is_empty());
        s.settling.write(PAWNS, &note("a")).unwrap();
        let said = s.recover_all().await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains(PAWNS) && said[0].contains("daemon down"));
        assert!(s.guard_pass().await.is_empty(), "once in a run of the app");
        assert!(recovered(&runtime).is_empty());

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("here"), "not a folder").unwrap();
        s.settling.set_dir(dir.path().to_owned(), "here");
        s.docker.fail.lock().unwrap().clear();
        let said = s.recover_all().await;
        assert!(said[0].contains("could not be read"), "{said:?}");
        assert!(s.guard_pass().await.is_empty());
    }

    /// A note that cannot be read names no service. The user is told which file it is, and an empty
    /// one is left for the next deploy or removal.
    #[tokio::test]
    async fn a_note_that_cannot_be_read_is_said() {
        let (s, runtime) = fence(&[]);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("here");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(PAWNS), "half a rec").unwrap();
        std::fs::write(folder.join("cashpilot-empty"), "").unwrap();
        s.settling.set_dir(dir.path().to_owned(), "here");
        let said = s.recover_all().await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains(&folder.join(PAWNS).display().to_string()));
        assert!(s.guard_pass().await.is_empty(), "once in a run of the app");
        assert!(recovered(&runtime).is_empty());
    }

    /// The pass looks at nothing while there is no note, and leaves a busy service alone.
    #[tokio::test(start_paused = true)]
    async fn a_pass_runs_only_for_a_note_and_never_waits() {
        let (s, runtime) = fence(&["pawns"]);
        assert!(s.guard_pass().await.is_empty());
        assert!(s.docker.calls.lock().unwrap().is_empty());
        s.settling.write(PAWNS, &note("a")).unwrap();
        let busy = s.locks.slugs.try_lock("pawns").unwrap();
        let before = Instant::now();
        assert!(s.guard_pass().await.is_empty());
        assert_eq!(Instant::now(), before);
        assert!(recovered(&runtime).is_empty());
        drop(busy);
        s.guard_pass().await;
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
            assert!(s.guard_pass().await.is_empty());
            assert_eq!(s.docker.calls.lock().unwrap().len(), lists);
        };
        tokio::join!(s.guard_pass(), calls);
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
        assert_eq!(s.guard_pass().await.len(), 1);
        assert_eq!(recovered(&runtime), [PAWNS]);
        assert!(s.guard_pass().await.is_empty());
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
            s.guard_pass().await;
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
            let (s, runtime) = fence(&["pawns"]);
            s.settling.write(PAWNS, &note("a")).unwrap();
            let case = format!("{failed:?}");
            runtime.set_recover(move |_, _| {
                let failed = failed.clone();
                Box::pin(async move { failed })
            });
            let tries = || recovered(&runtime).len();
            assert_eq!(s.guard_pass().await.len(), 1, "{case}");
            tokio::time::advance(START_RETRY - Duration::from_secs(1)).await;
            s.guard_pass().await;
            assert_eq!(tries(), 1, "{case}");
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(s.guard_pass().await.is_empty(), "{case}: told before");
            assert_eq!(tries(), 2, "{case}");
            s.acted(PAWNS);
            s.guard_pass().await;
            assert_eq!(tries(), 3, "{case}");
            s.settling.write(PAWNS, &note("b")).unwrap();
            s.guard_pass().await;
            assert_eq!(tries(), 4, "{case}");
            s.guard_pass().await;
            assert_eq!(tries(), 4, "{case}");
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
            assert_eq!(s.guard_pass().await, ["look at it"]);
            assert_eq!(s.guard_pass().await.len(), usize::from(each_time));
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
}
