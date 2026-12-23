//! Port of Go `internal/runtime/setaside.go` and `settling.go` (R40): a redeploy
//! sets the running container aside as `<name>-replaced`, and the app start puts
//! back what a deploy that did not finish left.

use crate::docker::{
    DEADLINE_EXCEEDED, Docker, DockerError, Inspect, LABEL_SERVICE, Labels, Summary, copy_name,
    desktop_owned, first_name, instance_of, is_desktop_container, is_proxied, only_on_fence,
    refuse_other_cashpilot,
};
use crate::gated::earner;
use crate::lanfence::{behind_filter, is_gated, not_behind_filter};
use cashpilot_desktop_app::{
    ContainerError, HeldSlug, SlugLocker, SlugReleaseGuard, remove_note, unproven_replacement,
    write_note,
};
use cashpilot_desktop_native::i18n::ts;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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

/// An update that recovery undoes: the container that gets its name back and may still
/// have to start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restart {
    pub id: String,
    /// The replacement that goes: the only container that a later pass may remove.
    pub replacement: Option<String>,
    pub service: String,
    /// Its last start before it was put back. A later one means that it ran since then, so
    /// that being stopped is no longer the doing of the update.
    pub started_at: String,
}

/// What a mark says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    /// A deploy did not see its replacement through. `ran`: the container that it set aside
    /// ran before (Go's only kind, an empty mark). `made`: the ID of the replacement, once
    /// Docker had said it. Only that one may be removed as the replacement.
    Unchecked { ran: bool, made: Option<String> },
    /// The update is being undone.
    Restart(Restart),
}

/// The mark of a deploy whose set-aside container did not run before.
const DID_NOT_RUN: &str = "stopped";

/// The mark of a deploy from when its replacement exists.
#[derive(Deserialize)]
struct Made {
    ran: bool,
    made: String,
}

/// Go `settlingMarks` (settling.go:17-74), by container name. Beyond Go, a mark that is
/// not empty holds [`DID_NOT_RUN`], a [`Made`] or a [`Restart`]. The Docker engine crate writes
/// and reads all of them but the last one, which it leaves alone.
#[derive(Default)]
pub struct SettlingMarks {
    inner: Mutex<(Option<PathBuf>, HashMap<String, String>)>,
}

fn parse_mark(text: &str) -> std::io::Result<Mark> {
    if text.is_empty() {
        return Ok(Mark::Unchecked {
            ran: true,
            made: None,
        });
    }
    if text == DID_NOT_RUN {
        return Ok(Mark::Unchecked {
            ran: false,
            made: None,
        });
    }
    if let Ok(Made { ran, made }) = serde_json::from_str(text) {
        return Ok(Mark::Unchecked {
            ran,
            made: Some(made),
        });
    }
    Ok(Mark::Restart(serde_json::from_str(text)?))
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
                g.1.insert(name.to_owned(), String::new());
                Ok(())
            }
            Some(dir) => write_note(dir, name, ""),
        }
    }

    /// Makes name's mark say `restart`: whole or not at all, so a failure or a crash
    /// leaves the mark as it was.
    pub fn mark_restart(&self, name: &str, restart: &Restart) -> std::io::Result<()> {
        let text = serde_json::to_string(restart)?;
        let mut g = self.inner.lock().unwrap();
        let Some(dir) = g.0.clone() else {
            g.1.insert(name.to_owned(), text);
            return Ok(());
        };
        write_note(&dir, name, &text)
    }

    /// name's mark, `None` when there is none. One that cannot be read is an error: it
    /// may be of either kind.
    pub fn read(&self, name: &str) -> std::io::Result<Option<Mark>> {
        let g = self.inner.lock().unwrap();
        let text = match &g.0 {
            None => g.1.get(name).cloned(),
            Some(dir) => match std::fs::read_to_string(dir.join(name)) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            },
        };
        text.as_deref().map(parse_mark).transpose()
    }

    /// Every [`Restart`] that can be read, by container name.
    fn restarts(&self) -> Vec<(String, Restart)> {
        let names: Vec<String> = {
            let g = self.inner.lock().unwrap();
            match &g.0 {
                None => g.1.keys().cloned().collect(),
                Some(dir) => std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .filter(|n| !n.contains('+'))
                    .collect(),
            }
        };
        names
            .into_iter()
            .filter_map(|name| match self.read(&name) {
                Ok(Some(Mark::Restart(r))) => Some((name, r)),
                _ => None,
            })
            .collect()
    }

    /// Go `clear`: no mark is no error.
    pub fn clear(&self, name: &str) -> std::io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        match &g.0 {
            None => {
                g.1.remove(name);
                Ok(())
            }
            Some(dir) => remove_note(dir, name),
        }
    }

    /// Go `pending`: a mark that cannot be read counts as there.
    pub fn pending(&self, name: &str) -> bool {
        let g = self.inner.lock().unwrap();
        match &g.0 {
            None => g.1.contains_key(name),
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
    /// Go `f.gated(slug)`: the catalog marks the service fence-gated.
    gated_slug: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

impl<D: Docker> SetAside<D> {
    pub fn new(
        docker: D,
        locks: Arc<FenceLocks>,
        gated_slug: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            gated_slug: Box::new(gated_slug),
            docker,
            locks,
            settling: SettlingMarks::default(),
            budget: SET_ASIDE_BUDGET,
        }
    }

    /// Go `RecoverSetAside` (setaside.go:53-82): one budget for the list, every lock
    /// wait and every Docker call. Never fails. A container put back earlier that may
    /// still have to start is settled too, or its mark dropped when it is gone. Returns what it
    /// did and what it could not do, for the user: a service can be down now, and why.
    pub async fn recover_all(&self) -> Vec<String> {
        let deadline = Instant::now() + self.budget;
        let mut said = Vec::new();
        let Ok(items) = within(deadline, self.docker.list_desktop(false)).await else {
            return said;
        };
        let mut left: Vec<(String, String)> = Vec::new();
        for c in items {
            let (base, ok) = set_aside_base(&first_name(&c.names), &c.labels);
            if ok {
                let slug = c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
                left.push((slug, base));
            }
        }
        let seen: HashSet<String> = left.iter().map(|(_, base)| base.clone()).collect();
        for (name, restart) in self.settling.restarts() {
            if !seen.contains(&name) {
                left.push((restart.service, name));
            }
        }
        for (slug, base) in left {
            let bound = deadline.min(Instant::now() + self.budget);
            let Ok((held, guard)) = lock_within(&self.locks.slugs, &slug, bound).await else {
                if Instant::now() >= deadline {
                    return said;
                }
                continue;
            };
            match self.settle(deadline, &held, &slug, &base).await {
                Ok(note) if note.is_empty() => {}
                Ok(said_now) | Err(said_now) => said.push(said_now),
            }
            drop(guard);
        }
        said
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

    /// Go `(*DockerProvider).recoverSetAside` (setaside.go:113-120). Go forgets a
    /// container that got its name back and did not start; here the mark says which one
    /// it is until it started, or until it is clear that it must not be started.
    pub async fn recover(&self, deadline: Instant, name: &str) -> Result<String, String> {
        let mark = self.settling.read(name).map_err(|e| {
            format!("could not read the update mark of {name}, so nothing was changed: {e}")
        })?;
        let note = if let Some(Mark::Restart(restart)) = &mark {
            self.finish_restart(deadline, name, restart).await?
        } else {
            let unchecked = match &mark {
                Some(Mark::Unchecked { ran, made }) => Some((*ran, made.as_deref())),
                _ => None,
            };
            settle_aside(
                &self.docker,
                deadline,
                name,
                unchecked,
                &self.gated_slug,
                &|restart| self.settling.mark_restart(name, restart),
            )
            .await?
        };
        // Settled: a mark left with it is of a deploy that is over.
        self.settling
            .clear(name)
            .map_err(|e| format!("could not remove the update mark of {name}: {e}"))?;
        Ok(note)
    }

    /// Finish what an earlier pass began: the replacement that `restart` names goes if it
    /// is still there, and the old container gets its name back and is started if it has
    /// not run since. Nothing else is ever removed. When the old container is gone or has
    /// another name, nothing is done and the mark goes. While it is still set aside and
    /// another container holds its name, nothing is done and the mark stays: without it the
    /// next pass would take the old one for a leftover of a finished deploy.
    async fn finish_restart(
        &self,
        deadline: Instant,
        name: &str,
        restart: &Restart,
    ) -> Result<String, String> {
        let look = async |what: &str| match within(deadline, self.docker.inspect(what)).await {
            Ok(c) => Ok(Some(c)),
            Err(DockerError::NotFound(_)) => Ok(None),
            Err(e) => Err(wrap("go.runtime.aside.checkFailed", &[("name", what)], &e)),
        };
        let held = look(name).await?;
        let (mut old, held) = match held {
            Some(h) if h.id == restart.id => (h, None),
            // By its id: a rename that takes effect between two looks at its names would
            // hide it from both.
            held => match look(&restart.id).await? {
                Some(c) => (c, held),
                None => return Ok(String::new()),
            },
        };
        let now = old.name.strip_prefix('/').unwrap_or(&old.name).to_owned();
        if now.is_empty() {
            return Err(unknown(name, "name"));
        }
        let mut back = false;
        if now != name {
            if now != format!("{name}{SET_ASIDE_SUFFIX}") {
                return Ok(String::new());
            }
            if let Some(h) = held {
                if restart.replacement.as_deref() != Some(h.id.as_str()) {
                    return Err(unproven_replacement(name, &now));
                }
                remove_unchecked(&self.docker, deadline, name, &h.id).await?;
            }
            old = rename_back(&self.docker, deadline, name, &restart.id).await?;
            back = true;
        }
        let again = start_again(
            &self.docker,
            deadline,
            name,
            &old,
            restart,
            &self.gated_slug,
        )
        .await?;
        Ok(match again {
            Again::No if !back => String::new(),
            again => undone(name, &again),
        })
    }

    /// Go `putBack` (setaside.go:260-292): the sentence for the deploy's error. `gated` is
    /// the ID of the filtered network for a fence-gated service, which starts only on it.
    pub async fn put_back(
        &self,
        old: &Inspect,
        was_running: bool,
        gated: Option<&str>,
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
        if let Some(net) = gated {
            let mut problem = only_on_fence(old);
            if problem.is_empty() {
                let on_it = within(deadline, self.docker.list_desktop(false))
                    .await
                    .is_ok_and(|all| {
                        all.iter()
                            .any(|c| c.id == old.id && behind_filter(&earner(c), net))
                    });
                if !on_it {
                    problem = not_behind_filter();
                }
            }
            if !problem.is_empty() {
                return ts("go.runtime.aside.previousFenced", &[("problem", &problem)]);
            }
        }
        let failed = match not_direct(&self.docker, &now) {
            Some(why) => Some(why),
            None => within(deadline, self.docker.start(&now.id))
                .await
                .err()
                .map(|e| e.to_string()),
        };
        if let Some(e) = failed {
            return ts("go.runtime.aside.previousNotStarted", &[("error", &e)]);
        }
        ts("go.runtime.aside.previousRunning", &[])
    }
}

fn wrap(key: &str, args: &[(&str, &str)], err: &DockerError) -> String {
    format!("{}: {err}", ts(key, args))
}

fn unknown(name: &str, what: &str) -> String {
    format!(
        "Docker did not say the {what} of the container that comes back as {name}, so it was not started"
    )
}

/// Removes the replacement that did not pass its check.
async fn remove_unchecked<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    id: &str,
) -> Result<(), String> {
    within(deadline, docker.remove(id, true, false))
        .await
        .map_err(|e| {
            wrap(
                "go.runtime.aside.removeUncheckedFailed",
                &[("name", name)],
                &e,
            )
        })
}

/// Gives the set-aside container `id` its name back, and says what it is after that: it
/// may have run while it was renamed.
async fn rename_back<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    id: &str,
) -> Result<Inspect, String> {
    let aside = format!("{name}{SET_ASIDE_SUFFIX}");
    within(deadline, docker.rename(id, name))
        .await
        .map_err(|e| {
            wrap(
                "go.runtime.aside.putBackFailed",
                &[("aside", &aside), ("name", name)],
                &e,
            )
        })?;
    within(deadline, docker.inspect(id))
        .await
        .map_err(|e| wrap("go.runtime.aside.checkFailed", &[("name", name)], &e))
}

/// Why the container `c` may not run from this computer's own IP now.
fn not_direct<D: Docker + ?Sized>(docker: &D, c: &Inspect) -> Option<String> {
    let slug = c.labels.as_ref().and_then(|l| l.get(LABEL_SERVICE));
    docker
        .direct_start_allowed(slug.map_or("", String::as_str), None)
        .err()
        .map(|e| e.to_string())
}

/// What [`start_again`] did.
enum Again {
    Started,
    /// Not for it to start.
    No,
    /// It may not run from this computer's own IP, and stays stopped until the user starts it.
    Refused(String),
}

fn undone(name: &str, again: &Again) -> String {
    let mut note = ts("go.runtime.aside.updateUndone", &[("name", name)]);
    if let Again::Refused(why) = again {
        note.push(' ');
        note.push_str(&ts(
            "go.runtime.aside.previousNotStarted",
            &[("error", why)],
        ));
    }
    note
}

/// Starts `old`, which has its name back, if the update is what stopped it: it ran
/// before, has not run since `restart` was recorded, and is not fence-gated by its label
/// or by the catalog (the fence guard starts those). What Docker does not say is an error,
/// so that the mark stays. A service that may not run from this computer's own IP is not: the
/// undo is complete, and a later pass must not start what the user left stopped.
async fn start_again<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    old: &Inspect,
    restart: &Restart,
    gated_slug: &(dyn Fn(&str) -> bool + Send + Sync),
) -> Result<Again, String> {
    let labels = old
        .labels
        .as_ref()
        .filter(|l| l.get(LABEL_SERVICE).is_some_and(|s| !s.is_empty()))
        .ok_or_else(|| unknown(name, "service"))?;
    if old.started_at.is_empty() {
        return Err(unknown(name, "last start"));
    }
    match old.state.as_deref() {
        Some("exited") => {}
        Some("created" | "running" | "restarting" | "paused") => return Ok(Again::No),
        _ => return Err(unknown(name, "state")),
    }
    if old.started_at != restart.started_at || is_gated(labels, gated_slug) {
        return Ok(Again::No);
    }
    if let Some(why) = not_direct(docker, old) {
        return Ok(Again::Refused(why));
    }
    within(deadline, docker.start(&old.id)).await.map_err(|e| {
        ts(
            "go.runtime.aside.previousNotStarted",
            &[("error", &e.to_string())],
        )
    })?;
    Ok(Again::Started)
}

/// Go `recoverSetAside` (setaside.go:122-198). `unchecked`: a deploy did not see its
/// replacement through, whether the old container ran before, and the ID of the replacement
/// if the mark has it. Any other container under the name ends the undo before it begins. `record` is told which container an undone
/// update brings back and which one goes, before anything is changed: a pass that ends
/// halfway leaves the next one those two to act on, and no other. When it fails, nothing
/// is changed.
async fn settle_aside<D: Docker + ?Sized>(
    docker: &D,
    deadline: Instant,
    name: &str,
    unchecked: Option<(bool, Option<&str>)>,
    gated_slug: &(dyn Fn(&str) -> bool + Send + Sync),
    record: &(dyn Fn(&Restart) -> std::io::Result<()> + Send + Sync),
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
    let labels = left.labels.clone().unwrap_or_default();
    if unchecked.is_some()
        && (labels.is_empty() || is_desktop_container(&labels))
        && labels.get(LABEL_SERVICE).is_none_or(String::is_empty)
    {
        // It can be the old container, so the mark has to stay.
        return Err(format!(
            "Docker did not say what {aside} is, and an earlier deploy of {name} did not finish, so nothing was changed"
        ));
    }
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
            return match unchecked {
                Some(_) => Err(unproven_replacement(name, &aside)),
                None => Ok(String::new()),
            };
        }
    }
    if let Some((ran, made)) = unchecked {
        if held.as_ref().is_some_and(|h| made != Some(h.id.as_str())) {
            return Err(unproven_replacement(name, &aside));
        }
        if left.started_at.is_empty() {
            return Err(unknown(name, "last start"));
        }
        let restart = Restart {
            id: left.id.clone(),
            replacement: held.as_ref().map(|h| h.id.clone()),
            service: labels.get(LABEL_SERVICE).cloned().unwrap_or_default(),
            // No start fits an empty one, so nothing is started.
            started_at: if ran {
                left.started_at.clone()
            } else {
                String::new()
            },
        };
        record(&restart).map_err(|e| {
            format!("could not record that {name} comes back, so nothing was changed: {e}")
        })?;
        if let Some(h) = &held {
            remove_unchecked(docker, deadline, name, &h.id).await?;
        }
        // From the rename on, the calls get their own bound (setaside.go:162-165).
        let pdeadline = Instant::now() + CLEANUP_SLACK;
        let old = rename_back(docker, pdeadline, name, &left.id).await?;
        let again = start_again(docker, pdeadline, name, &old, &restart, gated_slug).await?;
        return Ok(undone(name, &again));
    }
    if let Some(h) = &held {
        let started = match h.state.as_deref() {
            Some("created" | "configured") => false,
            Some("running" | "restarting" | "paused" | "exited" | "stopped" | "dead") => true,
            _ => {
                return Err(format!(
                    "Docker did not say the state of {name}, so nothing was changed: {name} and {aside} are kept as they are"
                ));
            }
        };
        if started {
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
    use crate::docker::{DESKTOP_RUNTIME, LABEL_FENCE_GATED, LABEL_MANAGED, LABEL_RUNTIME};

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

    /// Recovery without marks and without a catalog.
    async fn recover_set_aside(
        d: &FakeDocker,
        deadline: Instant,
        name: &str,
        unchecked: bool,
    ) -> Result<String, String> {
        settle_aside(
            d,
            deadline,
            name,
            unchecked.then_some((true, Some("id-cashpilot-pawns"))),
            &|_| false,
            &|_| Ok(()),
        )
        .await
    }

    fn aside(slug: &str) -> Container {
        let mut c = earner(slug, &format!("cashpilot-{slug}-replaced"), "exited");
        c.id = format!("id-old-{slug}");
        c.started_at = "before the update".into();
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
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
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
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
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
        let mut s = SetAside::new(d.clone(), locks.clone(), |_| false);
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
        let mut s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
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
        let mut s = SetAside::new(d.clone(), locks.clone(), |_| false);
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
        assert!(m.pending("cashpilot-pawns"));
        std::fs::write(dir.path().join("settling/cashpilot-pawns"), MADE).unwrap();
        let again = SettlingMarks::default();
        again.set_dir(dir.path().join("settling"));
        assert!(again.pending("cashpilot-pawns"));
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", "cashpilot-pawns", "running"));
        let mut s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
        s.settling = again;
        let note = s.recover(far(), "cashpilot-pawns").await.unwrap();
        assert!(note.starts_with("Undid the update"), "{note}");
        assert!(!s.settling.pending("cashpilot-pawns"));
        s.settling.clear("cashpilot-pawns").unwrap();
    }

    const PAWNS: &str = "cashpilot-pawns";
    /// The mark of a deploy that made the container [`earner`] gives for `pawns`.
    const MADE: &str = r#"{"ran":true,"made":"id-cashpilot-pawns"}"#;
    const RENAME: &str = "POST /containers/cashpilot-pawns-replaced/rename";
    const START: &str = "POST /containers/cashpilot-pawns/start";

    /// A new process over the same Docker and the same marks folder.
    fn app(d: &FakeDocker, dir: &std::path::Path) -> SetAside<FakeDocker> {
        app_with(d, dir, |_| false)
    }

    fn app_with(
        d: &FakeDocker,
        dir: &std::path::Path,
        gated: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> SetAside<FakeDocker> {
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), gated);
        s.settling.set_dir(dir.to_path_buf());
        s
    }

    fn calls(d: &FakeDocker, call: &str) -> usize {
        let calls = d.calls.lock().unwrap();
        calls.iter().filter(|c| c.starts_with(call)).count()
    }

    fn state(d: &FakeDocker) -> String {
        d.container(PAWNS).unwrap().state
    }

    /// An update undone up to `call`, which Docker refuses.
    async fn undone_up_to(dir: &std::path::Path, call: &str) -> FakeDocker {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", PAWNS, "running"));
        d.fail_call(call, "daemon timed out");
        let s = app(&d, dir);
        std::fs::write(dir.join(PAWNS), MADE).unwrap();
        let err = s.recover(far(), PAWNS).await.unwrap_err();
        assert!(err.contains("daemon timed out"), "{err}");
        d.fail.lock().unwrap().clear();
        d
    }

    // The base name is back, so nothing is set aside any more: the app start still has to
    // find the container, for as long as its start fails, and never after it ran.
    #[tokio::test]
    async fn a_restart_that_failed_twice_is_tried_a_third_time() {
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), START).await;
        assert_eq!(state(&d), "exited");
        d.fail_call(START, "daemon timed out");
        app(&d, dir.path()).recover_all().await;
        assert_eq!((calls(&d, START), state(&d).as_str()), (2, "exited"));
        d.fail.lock().unwrap().clear();
        app(&d, dir.path()).recover_all().await;
        assert_eq!((calls(&d, START), state(&d).as_str()), (3, "running"));
        assert_eq!(d.container(PAWNS).unwrap().id, "id-old-pawns");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        d.containers.lock().unwrap()[0].state = "exited".into();
        app(&d, dir.path()).recover_all().await;
        assert_eq!((calls(&d, START), state(&d).as_str()), (3, "exited"));
    }

    // Marks kept in memory do the same within one process.
    #[tokio::test]
    async fn a_restart_that_failed_is_tried_again_without_a_folder() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.fail_call(START, "daemon timed out");
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
        s.settling.mark(PAWNS).unwrap();
        s.recover(far(), PAWNS).await.unwrap_err();
        d.fail.lock().unwrap().clear();
        s.recover_all().await;
        assert_eq!(state(&d), "running");
        assert!(!s.settling.pending(PAWNS));
    }

    // The app dies between the rename and the start.
    #[tokio::test]
    async fn a_crash_after_the_rename_keeps_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.before_call(START, || Box::pin(std::future::pending()));
        let s = app(&d, dir.path());
        s.settling.mark(PAWNS).unwrap();
        tokio::time::timeout(Duration::from_millis(100), s.recover(far(), PAWNS))
            .await
            .unwrap_err();
        assert_eq!(state(&d), "exited");
        d.before_call(START, || Box::pin(async {}));
        app(&d, dir.path()).recover_all().await;
        assert_eq!(state(&d), "running");
    }

    // The replacement is gone and Docker refused the rename.
    #[tokio::test]
    async fn a_rename_that_failed_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), RENAME).await;
        assert_eq!(d.names(), ["cashpilot-pawns-replaced"]);
        app(&d, dir.path()).recover_all().await;
        assert_eq!((d.names().len(), state(&d).as_str()), (1, "running"));
        assert!(!app(&d, dir.path()).settling.pending(PAWNS));
    }

    // A newer container of the same service took the name after either failure. It is
    // never removed or started, and the old one is not started beside it. While the old one is
    // still set aside, that is said and the mark stays, at every pass: without the mark the
    // next one would delete the old container.
    #[tokio::test]
    async fn a_newer_container_under_the_name_is_left_alone() {
        for failed in [RENAME, START] {
            for newer in ["running", "exited", "created"] {
                let dir = tempfile::tempdir().unwrap();
                let d = undone_up_to(dir.path(), failed).await;
                if failed == START {
                    d.containers.lock().unwrap().clear();
                }
                let mut c = earner("pawns", PAWNS, newer);
                c.id = "id-newer".into();
                c.started_at = "before the update".into();
                d.add(c);
                d.calls.lock().unwrap().clear();
                let s = app(&d, dir.path());
                let case = format!("{failed}, {newer}");
                let first = s.recover(far(), PAWNS).await;
                let second = s.recover_all().await;
                if failed == START {
                    assert_eq!((first.unwrap().as_str(), second.len()), ("", 0), "{case}");
                } else {
                    assert_eq!(first.unwrap_err(), second[0], "{case}");
                    assert!(second[0].contains("Choose Remove"), "{second:?}");
                    assert_eq!(d.names().len(), 2, "{case}");
                }
                assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0, "{case}");
                assert_eq!(d.container(PAWNS).unwrap().id, "id-newer", "{case}");
                assert_eq!(state(&d), newer, "{case}");
                assert_eq!(s.settling.pending(PAWNS), failed == RENAME, "{case}");
            }
        }
    }

    // A later deploy's own leftover is not the container the mark names.
    #[tokio::test]
    async fn another_set_aside_container_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), RENAME).await;
        d.containers.lock().unwrap()[0].id = "id-later".into();
        d.calls.lock().unwrap().clear();
        app(&d, dir.path()).recover_all().await;
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert_eq!(d.names(), ["cashpilot-pawns-replaced"]);
        assert!(!app(&d, dir.path()).settling.pending(PAWNS));
    }

    // The owner started it by hand, and stopped it or left it running: the retry is over.
    #[tokio::test]
    async fn a_container_that_ran_since_is_not_started_again() {
        for (then, started_at) in [
            ("exited", Some("by the owner")),
            ("running", Some("by the owner")),
            ("paused", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let d = undone_up_to(dir.path(), START).await;
            {
                let mut all = d.containers.lock().unwrap();
                all[0].state = then.into();
                if let Some(at) = started_at {
                    all[0].started_at = at.into();
                }
            }
            app(&d, dir.path()).recover_all().await;
            assert_eq!(calls(&d, START), 1, "{then}, {started_at:?}");
            assert_eq!(state(&d), then);
            assert!(!app(&d, dir.path()).settling.pending(PAWNS));
        }
    }

    // One Docker never started did not run before the update either.
    #[tokio::test]
    async fn a_container_that_never_ran_is_put_back_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        let mut old = aside("pawns");
        old.state = "created".into();
        d.add(old);
        let s = app(&d, dir.path());
        s.settling.mark(PAWNS).unwrap();
        s.recover(far(), PAWNS).await.unwrap();
        assert_eq!((calls(&d, START), state(&d).as_str()), (0, "created"));
    }

    // Gated by its label, or only by the catalog as one made before the label existed:
    // left stopped for the fence guard, at the first pass and at a retry.
    #[tokio::test]
    async fn a_fence_gated_container_is_never_started_here() {
        for labelled in [true, false] {
            for retry in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let d = FakeDocker::default();
                let mut old = aside("pawns");
                if labelled {
                    old.labels.insert(LABEL_FENCE_GATED.into(), "true".into());
                }
                d.add(old);
                let s = app_with(&d, dir.path(), move |slug| !labelled && slug == "pawns");
                s.settling.mark(PAWNS).unwrap();
                if retry {
                    d.fail_call(RENAME, "daemon timed out");
                    s.recover(far(), PAWNS).await.unwrap_err();
                    d.fail.lock().unwrap().clear();
                }
                s.recover_all().await;
                let case = format!("labelled {labelled}, retry {retry}");
                assert_eq!(calls(&d, START), 0, "{case}");
                assert_eq!(state(&d), "exited", "{case}");
                assert_eq!(s.settling.read(PAWNS).unwrap(), None, "{case}");
            }
        }
    }

    // The mark of a deploy says whether the old container ran before. One that did not comes
    // back stopped, at the first pass and at a retry.
    #[tokio::test]
    async fn an_undone_deploy_starts_the_old_container_only_if_it_ran() {
        for (content, retry, starts) in [
            (MADE, false, 1),
            (r#"{"ran":false,"made":"id-cashpilot-pawns"}"#, false, 0),
            (r#"{"ran":false,"made":"id-cashpilot-pawns"}"#, true, 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let d = FakeDocker::default();
            d.add(aside("pawns"));
            d.add(earner("pawns", PAWNS, "created"));
            std::fs::write(dir.path().join(PAWNS), content).unwrap();
            if retry {
                d.fail_call(RENAME, "daemon timed out");
                app(&d, dir.path()).recover_all().await;
                d.fail.lock().unwrap().clear();
            }
            app(&d, dir.path()).recover_all().await;
            let case = format!("{content:?}, retry {retry}");
            assert_eq!(d.container(PAWNS).unwrap().id, "id-old-pawns", "{case}");
            assert_eq!(calls(&d, START), starts, "{case}");
            assert_eq!(app(&d, dir.path()).settling.read(PAWNS).unwrap(), None);
        }
    }

    // The app start tells what it did and what it could not do: a service can be down now.
    #[tokio::test]
    async fn the_app_start_says_why_an_old_container_stays_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", PAWNS, "running"));
        let s = app(&d, dir.path());
        std::fs::write(dir.path().join(PAWNS), MADE).unwrap();
        d.fail_call(RENAME, "daemon timed out");
        let said = s.recover_all().await;
        assert!(
            said.len() == 1 && said[0].contains("daemon timed out"),
            "{said:?}"
        );
        d.fail.lock().unwrap().clear();
        *d.no_direct.lock().unwrap() = Some("only through a proxy".into());
        let said = s.recover_all().await;
        assert!(
            said.len() == 1 && said[0].contains("only through a proxy"),
            "{said:?}"
        );
        assert_eq!(state(&d), "exited");
        assert!(s.recover_all().await.is_empty());
    }

    // The container is gone, or its service has another one now: the app start drops the
    // mark, which no listing leads to any more.
    #[tokio::test]
    async fn the_app_start_drops_a_mark_whose_container_is_gone_or_replaced() {
        for replaced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let d = undone_up_to(dir.path(), START).await;
            d.containers.lock().unwrap().clear();
            if replaced {
                d.add(earner("pawns", PAWNS, "exited"));
            }
            app(&d, dir.path()).recover_all().await;
            assert_eq!(calls(&d, START), 1);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    // Not readable is not "no mark", whichever kind it was: nothing is touched and the
    // mark stays.
    #[tokio::test]
    async fn a_mark_that_cannot_be_read_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", PAWNS, "running"));
        let s = app(&d, dir.path());
        let mark = dir.path().join(PAWNS);
        std::fs::create_dir(&mark).unwrap();
        for half in [false, true] {
            if half {
                std::fs::remove_dir(&mark).unwrap();
                std::fs::write(&mark, "{\"id\":").unwrap();
            }
            let err = s.recover(far(), PAWNS).await.unwrap_err();
            assert!(err.contains("could not read the update mark"), "{err}");
            s.recover_all().await;
            assert!(s.settling.pending(PAWNS));
        }
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert_eq!(d.names().len(), 2);
    }

    // Not recorded, nothing changed: the replacement keeps running, and the next pass does
    // it all.
    #[tokio::test]
    async fn an_undo_that_cannot_be_recorded_is_not_begun() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        d.add(earner("pawns", PAWNS, "running"));
        let s = app(&d, dir.path());
        std::fs::write(dir.path().join(PAWNS), MADE).unwrap();
        let blocker = dir.path().join(format!("{PAWNS}+new"));
        std::fs::create_dir(&blocker).unwrap();
        let err = s.recover(far(), PAWNS).await.unwrap_err();
        assert!(err.contains("so nothing was changed"), "{err}");
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert_eq!((d.names().len(), state(&d).as_str()), (2, "running"));
        assert_eq!(
            s.settling.read(PAWNS).unwrap(),
            Some(Mark::Unchecked {
                ran: true,
                made: Some("id-cashpilot-pawns".into())
            })
        );
        std::fs::remove_dir(&blocker).unwrap();
        s.recover_all().await;
        assert_eq!(d.container(PAWNS).unwrap().id, "id-old-pawns");
        assert_eq!(state(&d), "running");
    }

    // The removal of the replacement ended without an answer. The next pass finds it gone,
    // still there, or a newer container in its place; or the old container is gone, and
    // the replacement is all that is left.
    #[tokio::test]
    async fn after_a_failed_removal_only_that_replacement_goes() {
        for (then, left, removals) in [
            ("gone", "id-old-pawns", 0),
            ("still there", "id-old-pawns", 1),
            ("newer", "id-newer", 0),
            ("old one gone", "id-cashpilot-pawns", 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let delete = "DELETE /containers/cashpilot-pawns?force=true&v=false";
            let d = undone_up_to(dir.path(), delete).await;
            {
                let mut all = d.containers.lock().unwrap();
                match then {
                    "gone" => all.retain(|c| c.name != PAWNS),
                    "newer" => all[1].id = "id-newer".into(),
                    "old one gone" => all.retain(|c| c.name == PAWNS),
                    _ => {}
                }
            }
            d.calls.lock().unwrap().clear();
            let s = app(&d, dir.path());
            let done = s.recover(far(), PAWNS).await;
            assert_eq!(done.is_err(), then == "newer", "{then}: {done:?}");
            assert_eq!(d.container(PAWNS).unwrap().id, left, "{then}");
            assert_eq!(state(&d), "running", "{then}");
            assert_eq!(calls(&d, "DELETE"), removals, "{then}");
            assert_eq!(s.settling.pending(PAWNS), then == "newer", "{then}");
        }
    }

    // The rename had no answer and takes effect while recovery looks: after the look at
    // the base name, the container has it.
    #[tokio::test]
    async fn a_rename_that_lands_late_does_not_lose_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), RENAME).await;
        for look in ["cashpilot-pawns-replaced", "id-old-pawns"] {
            let all = d.containers.clone();
            d.before_call(&format!("GET /containers/{look}/json"), move || {
                all.lock().unwrap()[0].name = PAWNS.into();
                Box::pin(async {})
            });
        }
        app(&d, dir.path()).recover(far(), PAWNS).await.unwrap();
        assert_eq!((calls(&d, START), state(&d).as_str()), (1, "running"));
    }

    // Docker does not answer for the id: that is not "gone". A container that got another
    // name is not the update's any more.
    #[tokio::test]
    async fn the_mark_goes_only_when_docker_says_where_the_container_is() {
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), RENAME).await;
        d.fail_call("GET /containers/id-old-pawns/json", "daemon timed out");
        let s = app(&d, dir.path());
        s.recover(far(), PAWNS).await.unwrap_err();
        assert!(s.settling.pending(PAWNS));
        d.fail.lock().unwrap().clear();
        d.containers.lock().unwrap()[0].name = "kept-by-the-owner".into();
        d.calls.lock().unwrap().clear();
        assert_eq!(s.recover(far(), PAWNS).await.unwrap(), "");
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert!(!s.settling.pending(PAWNS));
    }

    // The owner started and stopped it while it was renamed, at the first pass or at a
    // retry: what it was before the rename no longer decides.
    #[tokio::test]
    async fn a_run_during_the_rename_ends_the_restart() {
        for retry in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let d = if retry {
                undone_up_to(dir.path(), RENAME).await
            } else {
                let d = FakeDocker::default();
                d.add(aside("pawns"));
                app(&d, dir.path()).settling.mark(PAWNS).unwrap();
                d
            };
            let all = d.containers.clone();
            d.before_call(RENAME, move || {
                all.lock().unwrap()[0].started_at = "by the owner".into();
                Box::pin(async {})
            });
            let s = app(&d, dir.path());
            s.recover(far(), PAWNS).await.unwrap();
            assert_eq!(calls(&d, START), 0, "retry {retry}");
            assert_eq!(state(&d), "exited", "retry {retry}");
            assert!(!s.settling.pending(PAWNS), "retry {retry}");
        }
    }

    // What Docker leaves out decides nothing: the container stays stopped and the mark
    // stays, until an answer that is whole.
    #[tokio::test]
    async fn an_answer_that_is_not_whole_starts_nothing_and_keeps_the_mark() {
        for missing in ["service", "last start", "state"] {
            let dir = tempfile::tempdir().unwrap();
            let d = undone_up_to(dir.path(), START).await;
            let whole = d.container(PAWNS).unwrap();
            {
                let mut all = d.containers.lock().unwrap();
                match missing {
                    "service" => drop(all[0].labels.remove(LABEL_SERVICE)),
                    "last start" => all[0].started_at.clear(),
                    _ => all[0].state.clear(),
                }
            }
            let s = app(&d, dir.path());
            let got = s.recover(far(), PAWNS).await;
            assert_eq!(calls(&d, START), 1, "{missing}");
            assert!(got.unwrap_err().contains(missing), "{missing}");
            assert!(s.settling.pending(PAWNS), "{missing}");
            d.containers.lock().unwrap()[0] = whole;
            s.recover(far(), PAWNS).await.unwrap();
            assert_eq!(state(&d), "running", "{missing}");
        }
    }

    // Without its last start, a later run could not be told: the update is not undone yet.
    #[tokio::test]
    async fn an_undo_without_the_last_start_is_not_begun() {
        let dir = tempfile::tempdir().unwrap();
        let d = FakeDocker::default();
        let mut old = aside("pawns");
        old.started_at.clear();
        d.add(old);
        d.add(earner("pawns", PAWNS, "running"));
        let s = app(&d, dir.path());
        std::fs::write(dir.path().join(PAWNS), MADE).unwrap();
        s.recover(far(), PAWNS).await.unwrap_err();
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert!(s.settling.pending(PAWNS));
    }

    // The mark cannot be removed after the start: that is said, and the mark that stays
    // starts nothing once the owner stopped the container.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_mark_that_cannot_be_removed_is_reported_and_starts_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let d = undone_up_to(dir.path(), START).await;
        let mode = |m: u32| {
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(0o500);
        let s = app(&d, dir.path());
        let first = s.recover(far(), PAWNS).await;
        let started = state(&d);
        d.containers.lock().unwrap()[0].state = "exited".into();
        s.recover_all().await;
        mode(0o700);
        let err = first.unwrap_err();
        assert!(err.contains("could not remove the update mark"), "{err}");
        assert_eq!(started, "running");
        assert_eq!((calls(&d, START), state(&d).as_str()), (2, "exited"));
        s.recover_all().await;
        assert_eq!(s.settling.read(PAWNS).unwrap(), None);
    }

    // Whatever holds the name goes only if the mark has its ID. A mark without one (as Go
    // writes it, or from before the replacement existed) or with another one: both containers
    // stay, and every pass says so and what to do. Once the service is removed, the mark goes.
    #[tokio::test]
    async fn a_holder_that_the_mark_does_not_name_is_never_removed() {
        for content in ["", DID_NOT_RUN, r#"{"ran":true,"made":"id-another"}"#] {
            for holder in ["created", "running", "exited"] {
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join(PAWNS), content).unwrap();
                let d = FakeDocker::default();
                d.add(aside("pawns"));
                d.add(earner("pawns", PAWNS, holder));
                for _ in 0..2 {
                    let said = app(&d, dir.path()).recover_all().await;
                    assert_eq!(
                        said,
                        [unproven_replacement(PAWNS, "cashpilot-pawns-replaced")]
                    );
                }
                let case = format!("{content:?}, {holder}");
                assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0, "{case}");
                assert_eq!((d.names().len(), state(&d).as_str()), (2, holder), "{case}");
                d.containers.lock().unwrap().clear();
                let s = app(&d, dir.path());
                assert_eq!(s.recover(far(), PAWNS).await.unwrap(), "", "{case}");
                assert!(!s.settling.pending(PAWNS), "{case}");
            }
        }
    }

    // Without a mark the old container goes only when Docker says that the new one started.
    // With one, an old container that Docker does not describe keeps its mark.
    #[tokio::test]
    async fn what_docker_leaves_out_removes_nothing() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        for state in ["", "removing", "a new word"] {
            d.containers.lock().unwrap().truncate(1);
            d.add(earner("pawns", PAWNS, state));
            let err = recover_set_aside(&d, far(), PAWNS, false).await;
            assert!(err.unwrap_err().contains("the state of"), "{state}");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PAWNS), MADE).unwrap();
        for (case, text) in [
            ("another service", "are both kept"),
            ("no service", "did not say what"),
            ("no labels", "did not say what"),
        ] {
            {
                let mut all = d.containers.lock().unwrap();
                match case {
                    "another service" => {
                        drop(all[1].labels.insert(LABEL_SERVICE.into(), "other".into()));
                    }
                    "no service" => drop(all[0].labels.remove(LABEL_SERVICE)),
                    _ => all[0].labels.clear(),
                }
            }
            let s = app(&d, dir.path());
            let err = s.recover(far(), PAWNS).await.unwrap_err();
            assert!(err.contains(text), "{case}: {err}");
            assert!(s.settling.pending(PAWNS));
        }
        assert_eq!(calls(&d, "POST") + calls(&d, "DELETE"), 0);
        assert_eq!(d.names().len(), 2);
    }

    // A mark that may not survive a power cut is a failure, so that the step which needs it
    // is not done.
    #[cfg(unix)]
    #[test]
    fn a_mark_that_is_not_safe_on_disk_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let s = SettlingMarks::default();
        s.set_dir(dir.path().to_path_buf());
        let mode = |m: u32| {
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(m)).unwrap();
        };
        // Files can be made and removed in it, but it cannot be opened to be synced.
        mode(0o300);
        if std::fs::File::open(dir.path()).is_ok() {
            return; // Nothing is refused to this user.
        }
        let made = (s.mark(PAWNS), s.mark_restart(PAWNS, &Restart::default()));
        let stops = crate::gated::StopRecord::default();
        stops.set_file(dir.path().join("stopped"));
        let stopped = stops.mark(PAWNS, true);
        let cleared = s.clear(PAWNS);
        mode(0o700);
        assert!(made.0.is_err() && made.1.is_err() && cleared.is_err());
        assert!(stopped.is_err());
    }

    // A mark as Go writes it, an empty file, with nothing under the name: the update is
    // undone. With nothing set aside it only goes away.
    #[tokio::test]
    async fn an_empty_mark_brings_back_an_old_container_that_is_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PAWNS), b"").unwrap();
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        app(&d, dir.path()).recover_all().await;
        assert_eq!(d.container(PAWNS).unwrap().id, "id-old-pawns");
        assert_eq!((d.names().len(), state(&d).as_str()), (1, "running"));
        d.containers.lock().unwrap()[0].state = "exited".into();
        std::fs::write(dir.path().join(PAWNS), b"").unwrap();
        let s = app(&d, dir.path());
        assert_eq!(s.recover(far(), PAWNS).await.unwrap(), "");
        assert_eq!((calls(&d, START), state(&d).as_str()), (1, "exited"));
        assert!(!s.settling.pending(PAWNS));
    }

    /// An update that is undone, at once or by a later pass, starts nothing from this IP when
    /// that is not allowed. The answer says so, and the mark goes: no later pass starts it.
    #[tokio::test]
    async fn an_undone_update_does_not_start_from_this_ip_when_not_allowed() {
        for later in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let d = if later {
                let d = undone_up_to(dir.path(), START).await;
                d.calls.lock().unwrap().clear();
                d
            } else {
                let d = FakeDocker::default();
                d.add(aside("pawns"));
                app(&d, dir.path()).settling.mark(PAWNS).unwrap();
                d
            };
            *d.no_direct.lock().unwrap() = Some("only proxies".into());
            let s = app(&d, dir.path());
            let said = s.recover(far(), PAWNS).await.unwrap();
            assert!(said.contains("only proxies"), "{said}");
            assert_eq!((d.starts(), state(&d).as_str()), (0, "exited"), "{later}");
            assert!(!s.settling.pending(PAWNS), "{later}");
            *d.no_direct.lock().unwrap() = None;
            app(&d, dir.path()).recover_all().await;
            assert_eq!((d.starts(), state(&d).as_str()), (0, "exited"), "{later}");
        }
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        *d.no_direct.lock().unwrap() = Some("only proxies".into());
        let old = Inspect {
            id: "id-old-pawns".into(),
            ..Default::default()
        };
        let said = put_back_direct(&d, &old).await;
        assert!(said.contains("only proxies"), "{said}");
        assert_eq!((d.starts(), state(&d).as_str()), (0, "exited"));
    }

    /// A gated one comes back running only on the network that the filter holds, by its ID.
    #[tokio::test]
    async fn a_gated_container_is_put_back_running_only_behind_the_filter() {
        for (net, runs) in [
            ("cashpilot-isolated-id", true),
            ("another", false),
            ("", false),
        ] {
            let d = FakeDocker::default();
            let mut c = aside("pawns");
            c.network_mode = crate::docker::FENCE_NETWORK.into();
            c.networks = vec![crate::docker::FENCE_NETWORK.into()];
            d.add(c);
            let old = d.inspect("id-old-pawns").await.unwrap();
            let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| true);
            let said = s.put_back(&old, true, Some(net), PAWNS).await;
            assert_eq!(d.starts(), usize::from(runs), "{net:?}: {said}");
            assert_eq!(said.contains("is kept stopped"), !runs, "{net:?}: {said}");
        }
    }

    async fn put_back_direct(d: &FakeDocker, old: &Inspect) -> String {
        SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false)
            .put_back(old, true, None, PAWNS)
            .await
    }

    #[tokio::test]
    async fn put_back_says_what_became_of_the_old_container() {
        let d = FakeDocker::default();
        d.add(aside("pawns"));
        let s = SetAside::new(d.clone(), Arc::new(FenceLocks::default()), |_| false);
        let old = Inspect {
            id: "id-old-pawns".into(),
            network_mode: Some("host".into()),
            ..Default::default()
        };
        assert_eq!(
            s.put_back(&old, true, Some("cashpilot-isolated-id"), PAWNS)
                .await,
            "The previous container was put back and is kept stopped: it runs only behind the LAN fence, but its network mode is \"host\""
        );
        assert_eq!(
            s.put_back(&old, true, None, PAWNS).await,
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
