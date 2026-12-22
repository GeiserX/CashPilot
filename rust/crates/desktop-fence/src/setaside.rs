//! Port of Go `internal/runtime/setaside.go` and `settling.go` (R40): a redeploy
//! sets the running container aside as `<name>-replaced`, and the app start puts
//! back what a deploy that did not finish left.

use crate::docker::{
    DEADLINE_EXCEEDED, Docker, DockerError, Inspect, LABEL_FENCE_GATED, LABEL_SERVICE, Labels,
    Summary, copy_name, desktop_owned, first_name, instance_of, is_desktop_container, is_proxied,
    only_on_fence, refuse_other_cashpilot,
};
use cashpilot_desktop_app::{ContainerError, HeldSlug, SlugLocker, SlugReleaseGuard};
use cashpilot_desktop_native::i18n::ts;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// Go setaside.go:25.
pub const SET_ASIDE_SUFFIX: &str = "-replaced";
/// Go setaside.go:41.
pub const SET_ASIDE_BUDGET: Duration = Duration::from_secs(30);
/// Go proxied.go:996.
pub const CLEANUP_SLACK: Duration = Duration::from_secs(30);

/// Go `setAsideBase` (setaside.go:30-36).
pub fn set_aside_base(name: &str, labels: &Labels) -> (String, bool) {
    let trimmed = name.strip_prefix('/').unwrap_or(name);
    let Some(base) = trimmed.strip_suffix(SET_ASIDE_SUFFIX) else {
        return (String::new(), false);
    };
    let service = labels.get(LABEL_SERVICE).map_or("", String::as_str);
    if !is_desktop_container(labels) || service.is_empty() || is_proxied(labels) {
        return (String::new(), false);
    }
    let ok = base == copy_name(service, instance_of(labels));
    (base.to_owned(), ok)
}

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

/// Go `settlingMarks` (settling.go:17-74).
#[derive(Default)]
pub struct SettlingMarks {
    inner: Mutex<(Option<PathBuf>, HashMap<String, bool>)>,
}

impl SettlingMarks {
    /// Go `SetSettlingDir`.
    pub fn set_dir(&self, dir: PathBuf) {
        self.inner.lock().unwrap().0 = Some(dir);
    }

    /// Go `mark`: name's replacement is in its check period.
    pub fn mark(&self, name: &str) -> std::io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        match &g.0 {
            None => {
                g.1.insert(name.to_owned(), true);
                Ok(())
            }
            Some(dir) => {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    b.mode(0o700);
                }
                b.create(dir)?;
                let p = dir.join(name);
                std::fs::write(&p, b"")?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
                }
                Ok(())
            }
        }
    }

    /// Go `clear`: no mark is no error.
    pub fn clear(&self, name: &str) -> std::io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        match &g.0 {
            None => {
                g.1.remove(name);
                Ok(())
            }
            Some(dir) => match std::fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// Go `pending`: a mark that cannot be read counts as there.
    pub fn pending(&self, name: &str) -> bool {
        let g = self.inner.lock().unwrap();
        match &g.0 {
            None => g.1.get(name).copied().unwrap_or(false),
            Some(dir) => {
                !matches!(std::fs::metadata(dir.join(name)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            }
        }
    }
}

/// The Docker provider state the set-aside rows share.
pub struct SetAside<D: Docker> {
    pub docker: D,
    pub locks: Arc<FenceLocks>,
    pub settling: SettlingMarks,
    pub budget: Duration,
}

impl<D: Docker> SetAside<D> {
    pub fn new(docker: D, locks: Arc<FenceLocks>) -> Self {
        Self {
            docker,
            locks,
            settling: SettlingMarks::default(),
            budget: SET_ASIDE_BUDGET,
        }
    }

    /// Go `RecoverSetAside` (setaside.go:53-82): one budget for the list, every lock
    /// wait and every Docker call. Never fails.
    pub async fn recover_all(&self) {
        let deadline = Instant::now() + self.budget;
        let Ok(items) = within(deadline, self.docker.list_desktop(false)).await else {
            return;
        };
        for c in items {
            let (base, ok) = set_aside_base(&first_name(&c.names), &c.labels);
            if !ok {
                continue;
            }
            let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
            let bound = deadline.min(Instant::now() + self.budget);
            let Ok((held, guard)) = lock_within(&self.locks.slugs, &slug, bound).await else {
                if Instant::now() >= deadline {
                    return;
                }
                continue;
            };
            let _ = self.settle(deadline, &held, &slug, &base).await;
            drop(guard);
        }
    }

    /// Go `settleSetAside` (setaside.go:89-101).
    pub async fn settle(
        &self,
        deadline: Instant,
        held: &HeldSlug,
        slug: &str,
        name: &str,
    ) -> Result<String, String> {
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
        self.recover(deadline, name).await
    }

    /// Go `(*DockerProvider).recoverSetAside` (setaside.go:113-120).
    pub async fn recover(&self, deadline: Instant, name: &str) -> Result<String, String> {
        let r = recover_set_aside(&self.docker, deadline, name, self.settling.pending(name)).await;
        if r.is_ok() {
            let _ = self.settling.clear(name);
        }
        r
    }

    /// Go `putBack` (setaside.go:260-292): the sentence for the deploy's error.
    pub async fn put_back(
        &self,
        old: &Inspect,
        was_running: bool,
        gated: bool,
        name: &str,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(120) + CLEANUP_SLACK;
        let aside = format!("{name}{SET_ASIDE_SUFFIX}");
        let now = match within(deadline, self.docker.inspect(&old.id)).await {
            Ok(n) => n,
            Err(e) => {
                return ts(
                    "go.runtime.aside.previousUnchecked",
                    &[("error", &e.to_string()), ("aside", &aside), ("name", name)],
                );
            }
        };
        if now.name.strip_prefix('/').unwrap_or(&now.name) != name
            && let Err(e) = within(deadline, self.docker.rename(&old.id, name)).await
        {
            return ts(
                "go.runtime.aside.previousNotPutBack",
                &[("error", &e.to_string()), ("aside", &aside), ("name", name)],
            );
        }
        if !was_running {
            return ts("go.runtime.aside.previousStopped", &[]);
        }
        if gated {
            let problem = only_on_fence(old);
            if !problem.is_empty() {
                return ts("go.runtime.aside.previousFenced", &[("problem", &problem)]);
            }
        }
        if let Err(e) = within(deadline, self.docker.start(&old.id)).await {
            return ts(
                "go.runtime.aside.previousNotStarted",
                &[("error", &e.to_string())],
            );
        }
        ts("go.runtime.aside.previousRunning", &[])
    }
}

fn wrap(key: &str, args: &[(&str, &str)], err: &DockerError) -> String {
    format!("{}: {err}", ts(key, args))
}

/// Go `recoverSetAside` (setaside.go:122-198).
pub async fn recover_set_aside<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    unchecked: bool,
) -> Result<String, String> {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match within(deadline, docker.inspect(&aside)).await {
        Ok(l) => l,
        Err(DockerError::NotFound(_)) => return Ok(String::new()),
        Err(e) => {
            return Err(wrap(
                "go.runtime.aside.checkFailed",
                &[("name", &aside)],
                &e,
            ));
        }
    };
    let Some(labels) = left.labels.clone() else {
        return Ok(String::new());
    };
    let (base, ok) = set_aside_base(&aside, &labels);
    if !ok || base != name {
        return Ok(String::new());
    }
    let held = match within(deadline, docker.inspect(name)).await {
        Ok(h) => Some(h),
        Err(DockerError::NotFound(_)) => None,
        Err(e) => return Err(wrap("go.runtime.aside.checkFailed", &[("name", name)], &e)),
    };
    if let Some(h) = &held {
        refuse_other_cashpilot(name, h)?;
        desktop_owned(name, h)?;
        let hl = h.labels.clone().unwrap_or_default();
        if is_proxied(&hl)
            || hl.get(LABEL_SERVICE) != labels.get(LABEL_SERVICE)
            || instance_of(&hl) != instance_of(&labels)
        {
            return Ok(String::new());
        }
    }
    if unchecked {
        if let Some(h) = &held {
            within(deadline, docker.remove(&h.id, true, false))
                .await
                .map_err(|e| {
                    wrap(
                        "go.runtime.aside.removeUncheckedFailed",
                        &[("name", name)],
                        &e,
                    )
                })?;
        }
        // From the rename on, the calls get their own bound (setaside.go:162-165).
        let pdeadline = Instant::now() + CLEANUP_SLACK;
        within(pdeadline, docker.rename(&left.id, name))
            .await
            .map_err(|e| {
                wrap(
                    "go.runtime.aside.putBackFailed",
                    &[("aside", &aside), ("name", name)],
                    &e,
                )
            })?;
        if labels.get(LABEL_FENCE_GATED).map(String::as_str) != Some("true") {
            within(pdeadline, docker.start(&left.id))
                .await
                .map_err(|e| {
                    ts(
                        "go.runtime.aside.previousNotStarted",
                        &[("error", &e.to_string())],
                    )
                })?;
        }
        return Ok(ts("go.runtime.aside.updateUndone", &[("name", name)]));
    }
    if let Some(h) = &held {
        if h.state.as_deref() != Some("created") {
            within(deadline, docker.remove(&left.id, false, false))
                .await
                .map_err(|e| wrap("go.runtime.aside.removeLeftFailed", &[("name", &aside)], &e))?;
            return Ok(ts("go.runtime.aside.removedLeft", &[("name", &aside)]));
        }
        within(deadline, docker.remove(&h.id, false, false))
            .await
            .map_err(|e| {
                wrap(
                    "go.runtime.aside.removeUnstartedFailed",
                    &[("name", name)],
                    &e,
                )
            })?;
    }
    within(deadline, docker.rename(&left.id, name))
        .await
        .map_err(|e| {
            wrap(
                "go.runtime.aside.putBackFailed",
                &[("aside", &aside), ("name", name)],
                &e,
            )
        })?;
    Ok(ts(
        "go.runtime.aside.putBack",
        &[("name", name), ("aside", &aside)],
    ))
}

/// Go `removeSetAside` (setaside.go:203-221).
pub async fn remove_set_aside<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    volumes: bool,
) -> Result<(), String> {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match within(deadline, docker.inspect(&aside)).await {
        Ok(l) => l,
        Err(DockerError::NotFound(_)) => return Ok(()),
        Err(e) => {
            return Err(wrap(
                "go.runtime.aside.checkFailed",
                &[("name", &aside)],
                &e,
            ));
        }
    };
    let Some(labels) = &left.labels else {
        return Ok(());
    };
    let (base, ok) = set_aside_base(&aside, labels);
    if !ok || base != name {
        return Ok(());
    }
    match within(deadline, docker.remove(&left.id, true, volumes)).await {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(e) => Err(wrap(
            "go.runtime.aside.removeAsideFailed",
            &[("name", &aside)],
            &e,
        )),
    }
}

/// Go `onlySetAside` (setaside.go:226-246).
pub async fn only_set_aside<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    slug: &str,
    n: i64,
) -> Result<Option<Inspect>, String> {
    match within(deadline, docker.inspect(name)).await {
        Err(DockerError::NotFound(_)) => {}
        Ok(_) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    let left = match within(deadline, docker.inspect(&aside)).await {
        Ok(l) => l,
        Err(DockerError::NotFound(_)) => return Ok(None),
        Err(e) => {
            return Err(wrap(
                "go.runtime.aside.checkFailed",
                &[("name", &aside)],
                &e,
            ));
        }
    };
    let Some(labels) = &left.labels else {
        return Ok(None);
    };
    let (base, ok) = set_aside_base(&aside, labels);
    if !ok
        || base != name
        || labels.get(LABEL_SERVICE).map(String::as_str) != Some(slug)
        || instance_of(labels) != n
    {
        return Ok(None);
    }
    Ok(Some(left))
}

/// Go `withoutSetAside` (setaside.go:250-264).
pub fn without_set_aside(items: Vec<Summary>) -> Vec<Summary> {
    let names: std::collections::HashSet<String> = items
        .iter()
        .map(|c| first_name(&c.names).trim_start_matches('/').to_owned())
        .collect();
    items
        .into_iter()
        .filter(|c| {
            let (base, ok) = set_aside_base(&first_name(&c.names), &c.labels);
            !(ok && names.contains(&base))
        })
        .collect()
}

/// Go `refusedReplacement` (setaside.go:296-305).
pub fn refused_replacement(err: &str, restored: &str) -> String {
    format!("{}. {restored}.", err.strip_suffix('.').unwrap_or(err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::fake::{Container, FakeDocker};
    use crate::docker::{DESKTOP_RUNTIME, LABEL_MANAGED, LABEL_RUNTIME};

    fn earner(slug: &str, name: &str, state: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            name: name.into(),
            labels: [
                (LABEL_MANAGED, "true"),
                (LABEL_RUNTIME, DESKTOP_RUNTIME),
                (LABEL_SERVICE, slug),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
            state: state.into(),
            ..Default::default()
        }
    }

    fn aside(slug: &str) -> Container {
        let mut c = earner(slug, &format!("cashpilot-{slug}-replaced"), "exited");
        c.id = format!("id-old-{slug}");
        c
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn set_aside_base_is_gos() {
        let c = earner("foo", "x", "");
        assert_eq!(
            set_aside_base("/cashpilot-foo-replaced", &c.labels),
            ("cashpilot-foo".into(), true)
        );
        // A service slugged foo-replaced is not foo's.
        let c2 = earner("foo-replaced", "x", "");
        assert_eq!(
            set_aside_base("cashpilot-foo-replaced", &c2.labels),
            ("cashpilot-foo".into(), false)
        );
        let mut p = c.labels.clone();
        p.insert("cashpilot.proxy".into(), "1".into());
        assert!(!set_aside_base("cashpilot-foo-replaced", &p).1);
        assert_eq!(
            refused_replacement("port is taken.", "The previous container was put back"),
            "port is taken. The previous container was put back."
        );
    }

    // setaside.go:122-198, each case: what Docker records and the note.
    #[tokio::test]
    async fn nothing_holds_the_name_so_the_old_one_comes_back_stopped() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let note = recover_set_aside(&d, far(), "cashpilot-pawns", false)
            .await
            .unwrap();
        assert_eq!(
            note,
            "Put back cashpilot-pawns, which a deploy that did not finish had set aside as cashpilot-pawns-replaced. It is stopped."
        );
        assert_eq!(d.container("cashpilot-pawns").unwrap().state, "exited");
        assert_eq!(
            *d.calls.lock().unwrap(),
            [
                "GET /containers/cashpilot-pawns-replaced/json",
                "GET /containers/cashpilot-pawns/json",
                "POST /containers/cashpilot-pawns-replaced/rename",
            ]
        );
    }

    #[tokio::test]
    async fn a_started_replacement_removes_the_old_one_keeping_volumes() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", "cashpilot-pawns", "running"));
        let note = recover_set_aside(&d, far(), "cashpilot-pawns", false)
            .await
            .unwrap();
        assert_eq!(
            note,
            "Removed cashpilot-pawns-replaced, the container a deploy that did not finish had replaced. Its volumes were kept."
        );
        assert_eq!(
            d.calls.lock().unwrap()[2],
            "DELETE /containers/cashpilot-pawns-replaced?force=false&v=false"
        );
        assert_eq!(d.names(), ["cashpilot-pawns"]);
    }

    #[tokio::test]
    async fn an_unstarted_replacement_goes_and_the_old_one_comes_back() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", "cashpilot-pawns", "created"));
        recover_set_aside(&d, far(), "cashpilot-pawns", false)
            .await
            .unwrap();
        assert_eq!(d.names(), ["cashpilot-pawns"]);
        assert_eq!(d.container("cashpilot-pawns").unwrap().id, "id-old-pawns");
    }

    #[tokio::test]
    async fn an_unchecked_update_is_undone_and_the_old_one_runs() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", "cashpilot-pawns", "running"));
        let note = recover_set_aside(&d, far(), "cashpilot-pawns", true)
            .await
            .unwrap();
        assert_eq!(
            note,
            "Undid the update of cashpilot-pawns: the app stopped before the new build passed its check, so the previous container is back."
        );
        let c = d.container("cashpilot-pawns").unwrap();
        assert_eq!(
            (c.id.as_str(), c.state.as_str()),
            ("id-old-pawns", "running")
        );
        assert_eq!(
            d.calls.lock().unwrap()[2],
            "DELETE /containers/cashpilot-pawns?force=true&v=false"
        );
    }

    #[tokio::test]
    async fn a_worker_container_under_the_name_is_refused() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let mut w = earner("pawns", "cashpilot-pawns", "running");
        w.labels.remove(LABEL_RUNTIME);
        w.labels
            .insert("cashpilot.deployed-by".into(), "compose".into());
        d.add(w);
        assert_eq!(
            recover_set_aside(&d, far(), "cashpilot-pawns", false)
                .await
                .unwrap_err(),
            "cashpilot-pawns was started from a CashPilotClub compose file, not by CashPilotClub Desktop. It was left running. Stop it with docker compose down first"
        );
        d.fail_call("GET /containers/cashpilot-x-replaced/json", "daemon down");
        assert_eq!(
            recover_set_aside(&d, far(), "cashpilot-x", false)
                .await
                .unwrap_err(),
            "could not check cashpilot-x-replaced: daemon down"
        );
    }

    // Go slughold take (slughold.go:212-229) and ctxMutex.LockCtx: a budget already
    // spent is refused before any lock or Docker call, and a wait that outlives it
    // ends with Go's deadline error. Neither panics.
    #[tokio::test]
    async fn an_expired_budget_is_a_deadline_error_not_a_panic() {
        let locks = SlugLocker::default();
        let spent = Instant::now();
        assert_eq!(
            lock_within(&locks, "pawns", spent)
                .await
                .err()
                .unwrap_or_default(),
            "pawns: context deadline exceeded",
            "a free lock is not taken past the budget"
        );
        let (_h, _g) = locks.try_lock("pawns").unwrap();
        let soon = Instant::now() + Duration::from_millis(15);
        assert_eq!(
            lock_within(&locks, "pawns", soon)
                .await
                .err()
                .unwrap_or_default(),
            "pawns: context deadline exceeded",
            "a held lock is waited for until the budget ends"
        );
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()));
        let (held, _release) = s.locks.slugs.try_lock("pawns").unwrap();
        assert_eq!(
            s.settle(Instant::now(), &held, "pawns", "cashpilot-pawns")
                .await
                .unwrap_err(),
            "context deadline exceeded"
        );
        assert!(
            d.calls.lock().unwrap().is_empty(),
            "no Docker call past the budget"
        );
    }

    // A deploy that holds the replacement lock does not hold recovery past its budget,
    // and recovery works again once the lock is free.
    #[tokio::test]
    async fn the_replacement_lock_is_waited_for_within_the_budget() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()));
        let (held, _release) = s.locks.slugs.try_lock("pawns").unwrap();
        let deploy = s.locks.lock_replacing("cashpilot-pawns").await;
        let soon = Instant::now() + Duration::from_millis(50);
        let got = tokio::time::timeout(
            Duration::from_secs(5),
            s.settle(soon, &held, "pawns", "cashpilot-pawns"),
        )
        .await
        .expect("the wait ends with the budget");
        assert_eq!(got.unwrap_err(), "context deadline exceeded");
        assert!(d.calls.lock().unwrap().is_empty());
        assert!(s.locks.reconcile.try_lock().is_ok());
        drop(deploy);
        s.settle(far(), &held, "pawns", "cashpilot-pawns")
            .await
            .unwrap();
        assert_eq!(d.names(), ["cashpilot-pawns"]);
    }

    // Go TestRecoveryWaitsForLocksWithinOneBudget.
    #[tokio::test]
    async fn recovery_waits_for_locks_within_one_budget() {
        let d = FakeDocker::default();
        d.add(aside("orderly"));
        d.add(aside("pending"));
        let locks = Arc::new(FenceLocks::default());
        let mut s = SetAside::new(d.clone(), locks.clone());
        s.budget = Duration::from_millis(100);
        let (_h, _g) = locks.slugs.try_lock("orderly").unwrap();
        s.recover_all().await;
        assert!(
            d.container("cashpilot-orderly").is_none()
                && d.container("cashpilot-pending").is_none()
        );
    }

    // Go TestRecoveryDockerCallsCountAgainstTheBudget.
    #[tokio::test]
    async fn recovery_docker_calls_count_against_the_budget() {
        let d = FakeDocker::default();
        d.add(aside("orderly"));
        d.add(aside("pending"));
        d.before_call("GET /containers/cashpilot-orderly-replaced/json", || {
            Box::pin(std::future::pending())
        });
        let mut s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()));
        s.budget = Duration::from_millis(100);
        tokio::time::timeout(Duration::from_secs(10), s.recover_all())
            .await
            .expect("the recovery ends at its budget");
        assert!(d.container("cashpilot-pending").is_none());
    }

    // Go TestAnUndoneUpdateStartsTheOldContainerWhenTheBudgetEndsAtTheRename.
    #[tokio::test]
    async fn an_undone_update_starts_the_old_container_past_the_budget() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let deadline = Instant::now() + Duration::from_millis(50);
        d.before_call("POST /containers/cashpilot-pawns-replaced/rename", || {
            Box::pin(tokio::time::sleep(Duration::from_millis(100)))
        });
        recover_set_aside(&d, deadline, "cashpilot-pawns", true)
            .await
            .unwrap();
        assert_eq!(d.container("cashpilot-pawns").unwrap().state, "running");
    }

    // Go TestRecoveryWaitsForTheReconcileLockWithinItsBudget.
    #[tokio::test]
    async fn recovery_waits_for_the_reconcile_lock_within_its_budget() {
        let d = FakeDocker::default();
        d.add(aside("orderly"));
        let locks = Arc::new(FenceLocks::default());
        let mut s = SetAside::new(d.clone(), locks.clone());
        s.budget = Duration::from_millis(100);
        let _held = locks.reconcile.lock().await;
        tokio::time::timeout(Duration::from_secs(10), s.recover_all())
            .await
            .expect("ends at its budget");
        assert!(d.container("cashpilot-orderly").is_none());
    }

    // settling.go: marks in a folder outlive the process; a mark is cleared once settled.
    #[tokio::test]
    async fn the_marks_outlive_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let m = SettlingMarks::default();
        m.set_dir(dir.path().join("settling"));
        m.mark("cashpilot-pawns").unwrap();
        let again = SettlingMarks::default();
        again.set_dir(dir.path().join("settling"));
        assert!(again.pending("cashpilot-pawns"));
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", "cashpilot-pawns", "running"));
        let mut s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()));
        s.settling = again;
        let note = s.recover(far(), "cashpilot-pawns").await.unwrap();
        assert!(note.starts_with("Undid the update"), "{note}");
        assert!(!s.settling.pending("cashpilot-pawns"));
        s.settling.clear("cashpilot-pawns").unwrap();
    }

    #[tokio::test]
    async fn put_back_says_what_became_of_the_old_container() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()));
        let old = Inspect {
            id: "id-old-pawns".into(),
            network_mode: Some("host".into()),
            ..Default::default()
        };
        assert_eq!(
            s.put_back(&old, true, true, "cashpilot-pawns").await,
            "The previous container was put back and is kept stopped: it runs only behind the LAN fence, but its network mode is \"host\""
        );
        assert_eq!(
            s.put_back(&old, true, false, "cashpilot-pawns").await,
            "The previous container was put back and is running again"
        );
        assert_eq!(
            without_set_aside(vec![
                Summary {
                    id: "a".into(),
                    names: vec!["/cashpilot-pawns".into()],
                    labels: earner("pawns", "", "").labels,
                    state: String::new(),
                    ..Default::default()
                },
                Summary {
                    id: "b".into(),
                    names: vec!["/cashpilot-pawns-replaced".into()],
                    labels: earner("pawns", "", "").labels,
                    state: String::new(),
                    ..Default::default()
                },
            ])
            .len(),
            1
        );
    }
}
