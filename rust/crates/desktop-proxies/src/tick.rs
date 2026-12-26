//! The regular pass over all proxied copies. A sampled copy is only
//! a candidate for action. Recheck the record and runtime under its slug lock.
use crate::{
    bindings::*,
    db::{CopyRecord, Db, MISSING, Mark},
    ledger::*,
    policy::{check_ticks, not_gated},
    probe::SeenTests,
};
use cashpilot_desktop_app::{BoxFuture, HeldSlug, Notification};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_services::lifecycle::record_runtime_event;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    pin::pin,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    task::Poll,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// What became of a try to stop a copy.
#[derive(PartialEq)]
enum Took {
    Done,
    /// The service is not free for it.
    Busy,
    /// One that runs waits for the service, and goes first.
    Due,
}
/// Passes that are closer than this count as one.
const PASS_APART: Duration = Duration::from_secs(50);
/// Passes that are further apart than this do not follow one another. They come each minute, and
/// one that has much to stop and start takes some more. After this long the computer slept.
const PASS_GAP: u64 = 300;
const TELL_SLOW: Duration = Duration::from_secs(600);
const BUSY: &str = "another change of the service is running";

/// Rows of stops side by side: how many of them wait for their service, and how many stops
/// are over.
#[derive(Default)]
struct Rows {
    waiting: AtomicUsize,
    ended: AtomicUsize,
}
impl Rows {
    /// Wait until a stop is over, for a second at most.
    async fn wait(&self) {
        let ended = self.ended.load(SeqCst);
        let mut second = pin!(tokio::time::sleep(Duration::from_secs(1)));
        self.waiting.fetch_add(1, SeqCst);
        poll_fn(|cx| {
            if self.ended.load(SeqCst) != ended {
                return Poll::Ready(());
            }
            second.as_mut().poll(cx)
        })
        .await;
        self.waiting.fetch_sub(1, SeqCst);
    }
    /// Run them in this task: whoever drops it drops them all. It is over when each is, or
    /// waits and was refused after the last stop was over.
    async fn run(&self, rows: impl Iterator<Item = impl Future<Output = ()>>) {
        let mut rows = rows.map(Box::pin).collect::<Vec<_>>();
        poll_fn(|cx| {
            loop {
                let ended = self.ended.load(SeqCst);
                rows.retain_mut(|f| f.as_mut().poll(cx).is_pending());
                if self.ended.load(SeqCst) != ended {
                    continue;
                }
                return if rows.len() == self.waiting.load(SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                };
            }
        })
        .await
    }
}
fn running(s: &str) -> bool {
    matches!(s, "running" | "restarting")
}
/// Whether neither part of a copy runs or can go on by itself. Paused, or a state that is
/// not known, is not stopped.
pub(crate) fn stopped(c: &LiveCopy) -> bool {
    [&c.status, &c.tunnel_status]
        .iter()
        .all(|s| matches!(s.as_str(), "exited" | "created" | "dead" | "missing"))
}

impl ProxyBindings {
    /// Whether it is down and the app brings it back: what it starts itself, and what it
    /// stopped because the use could not be saved.
    fn comes_back(&self, c: &LiveCopy) -> bool {
        !c.tripped
            && c.status != "missing"
            && c.tunnel_status != "missing"
            && !running(&c.tunnel_status)
            && (c.app_starts || self.cut.lock().unwrap().contains(&(c.id, c.slug.clone())))
    }
    pub(crate) fn check_copy(&self, r: &CopyRecord) -> Result<(), String> {
        if let Some(s) = self.catalog.get(&r.slug) {
            not_gated(&s)?;
            check_ticks(&s, &r.acknowledged)?
        }
        Ok(())
    }

    fn trip(&self, h: &HeldSlug, id: i64) {
        match self.mark(h, id, Mark::Trip) {
            Ok(()) => self.event(h, id, "proxied_tripped"),
            Err(e) => record_runtime_event(&self.app, h.slug(), "proxied_mark_error", &e),
        }
    }

    async fn automatic(
        &self,
        p: &dyn ProxyProvider,
        h: &HeldSlug,
        id: i64,
        own: &str,
    ) -> Result<(), String> {
        let logins = self.logins();
        let clean = |text: &str| self.clean(&logins, &ProxyError::Failed(text.into()));
        let counted = self.counted(id);
        let (d, revision) = self.write(|db| db.starting(h, id, false))?;
        let req = Start {
            copy: self.copy(h, id),
            definition: &d,
            own_ip: own,
            unless_tripped: true,
            clean: &clean,
            counted: &counted,
        };
        match p.start(req).await {
            Ok(tunnel) => {
                self.has_started(id, h.slug());
                self.write(|db| {
                    db.installed(
                        h,
                        id,
                        Tunnel {
                            id: tunnel.clone(),
                            revision,
                        },
                    )
                })
            }
            Err(e) => {
                if matches!(e, ProxyError::Tripped(_)) {
                    self.trip(h, id)
                }
                Err(self.clean(&logins, &e))
            }
        }
    }

    /// A change of a copy, after what is still owed to it, in one write. Its slug is held,
    /// so nothing else changes the marks meanwhile.
    pub(crate) fn settle<T>(
        &self,
        h: &HeldSlug,
        id: i64,
        mut f: impl FnMut(&Db<'_>) -> cashpilot_store_desktop::Result<T>,
    ) -> Result<T, String> {
        let key = (id, h.slug().to_owned());
        let owed = self.owed.lock().unwrap().get(&key).copied();
        let done = self.write(|db| {
            if let Some(until) = owed {
                db.owe_start(h, id, until)?
            }
            f(&db)
        })?;
        self.owed.lock().unwrap().remove(&key);
        Ok(done)
    }

    /// How a change of the owner takes the services of a release.
    pub(crate) fn waits<'a>(
        &'a self,
    ) -> impl Fn(String) -> BoxFuture<'a, Result<Option<Held<'a>>, String>> {
        move |slug| Box::pin(async move { self.wait_for(&slug, true).await.map(Some) })
    }

    /// `take` gets the service for each start, or nothing for one that is left out.
    pub(crate) async fn release<'a, F>(
        &'a self,
        id: i64,
        take: impl Fn(String) -> F,
    ) -> Result<Vec<String>, String>
    where
        F: Future<Output = Result<Option<Held<'a>>, String>>,
    {
        self.unstopped.lock().unwrap().remove(&id);
        let owed = self.owed.lock().unwrap().clone();
        let owed = |r: &CopyRecord| owed.contains_key(&(id, r.slug.clone()));
        let records = self
            .read(|db| db.records(id))
            .map_err(|e| format!("{}: {e}", ts("go.services.proxy.capLiftedNoList", &[])))?;
        if !records.iter().any(|r| r.capped || owed(r)) {
            return Ok(vec![]);
        }
        let p = self
            .docker()
            .map_err(|e| format!("{}: {e}", ts("go.services.proxy.capLiftedNoStart", &[])))?;
        // They keep their marks, and a later pass starts them.
        let Some(own) = self.own_ip_or_told(p).await else {
            return Ok(vec![]);
        };
        let mut started = vec![];
        let back = |r: &CopyRecord| (r.capped || owed(r)) && !r.tripped;
        for r in records.into_iter().filter(back) {
            let Some((h, _guard)) = take(r.slug.clone()).await? else {
                continue;
            };
            // Told already when it failed first.
            let _ = self.settle(&h, id, |_| Ok(()));
            let result = bounded(self.auto_limit(&r.slug), async {
                let ((_, s), record) = self.read(|db| {
                    Ok((
                        db.load(id)?,
                        db.records(id)?.into_iter().find(|c| c.slug == r.slug),
                    ))
                })?;
                let Some(c) = record else { return Ok(false) };
                let quiet = s.no_counters.contains(&r.slug);
                if !s.capped_at.is_empty() || !c.capped || c.tripped || c.owner || quiet {
                    return Ok(false);
                }
                self.check_copy(&c)?;
                let asked = (self.now)();
                self.automatic(p, &h, id, &own).await?;
                self.write(|db| db.released(&h, id, Mark::Uncap, asked))?;
                Ok(true)
            })
            .await;
            match result {
                Ok(true) => started.push(r.slug),
                Err(e) => record_runtime_event(&self.app, &r.slug, "proxied_start_error", &e),
                Ok(false) => {}
            }
        }
        Ok(started)
    }

    /// Without `own`, because nobody asked for this machine's IP, it starts nothing: a
    /// tunnel cannot tell then that its exit is this machine's.
    pub(crate) async fn recover(
        &self,
        p: &dyn ProxyProvider,
        r: &CopyRecord,
        own: Option<&str>,
        trip_only: bool,
        (h, _guard): Held<'_>,
    ) -> Result<(), String> {
        let id = r.id;
        let logins = self.logins();
        let ((_, s), record) = self.read(|db| {
            Ok((
                db.load(id)?,
                db.records(id)?.into_iter().find(|c| c.slug == r.slug),
            ))
        })?;
        let Some(c) = record else { return Ok(()) };
        let asked = (self.now)();
        let live = self
            .status(p, false)
            .await
            .map_err(|e| self.clean(&logins, &e))?
            .into_iter()
            .find(|x| x.id == id && x.slug == r.slug);
        if !c.tripped && live.as_ref().is_some_and(|x| x.tripped) {
            self.trip(&h, id);
            return Ok(());
        }
        if trip_only || c.tripped || c.owner || c.capped != r.capped || !s.capped_at.is_empty() {
            return Ok(());
        }
        if c.capped && live.as_ref().is_some_and(LiveCopy::runs) {
            return self.write(|db| db.released(&h, id, Mark::Uncap, asked));
        }
        if !c.capped && !live.as_ref().is_some_and(|x| self.comes_back(x)) {
            return Ok(());
        }
        self.check_copy(&c)?;
        // It was up in the listing. The next one shows it down, and its pass asks first.
        let Some(own) = own else { return Ok(()) };
        let asked = (self.now)();
        self.automatic(p, &h, id, own).await?;
        if c.capped {
            self.write(|db| {
                if db.load(id)?.1.capped_at.is_empty() {
                    db.released(&h, id, Mark::Uncap, asked)?
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Have a copy done what it needs. `held` is a copy whose use is not to grow now.
    async fn repair(&self, p: &dyn ProxyProvider, c: &LiveCopy, held: bool, h: &HeldSlug) {
        // Without the record nobody knows whether it may run.
        let down = self.read(|db| {
            let records = db.records(c.id)?;
            let Some(r) = records.iter().find(|r| r.slug == c.slug) else {
                return Ok(true);
            };
            let marked = r.owner || r.capped || r.tripped || self.check_copy(r).is_err();
            let s = db.load(c.id)?.1;
            Ok(marked || !s.capped_at.is_empty() || s.no_counters.contains(&c.slug))
        });
        let logins = self.logins();
        let copy = self.copy(h, c.id);
        let counted = self.counted(c.id);
        let limit = Duration::from_secs(self.auto_limit(&c.slug));
        let down = held || down.unwrap_or(true);
        let done = answered(limit, p.repair(copy, down, &counted)).await;
        let key = (c.id, c.slug.clone());
        let Err(e) = done else {
            self.troubled.lock().unwrap().remove(&key);
            return;
        };
        let e = clipped(&self.clean(&logins, &e), 400);
        let before = self.troubled.lock().unwrap().insert(key, e.clone());
        if before.as_ref() != Some(&e) {
            record_runtime_event(&self.app, &c.slug, "proxied_repair_error", &e)
        }
    }

    /// Which copies of the proxies with a limit Docker has no counters for, three passes in a
    /// row. One that does not answer is only slow: that stops nothing, and those three begin
    /// again. When there was no reading for long, for whichever reason, it is said once.
    fn silent(
        &self,
        status: &[LiveCopy],
        limited: impl Fn(i64) -> bool,
        ended: Option<i64>,
    ) -> BTreeSet<(i64, String)> {
        let mut all = self.silences.lock().unwrap();
        let (now, clock) = (tokio::time::Instant::now(), (self.now)());
        let asked = |c: &&LiveCopy| {
            c.tunnel_status == "running" && c.counters != Counters::Read && limited(c.id)
        };
        let asked = status.iter().filter(asked).collect::<Vec<_>>();
        all.retain(|(id, slug), _| asked.iter().any(|c| (c.id, &c.slug) == (*id, slug)));
        let mut out = BTreeSet::new();
        for c in asked {
            let key = (c.id, c.slug.clone());
            let s = all.entry(key.clone()).or_default();
            let since = *s.since.get_or_insert(now);
            if c.counters == Counters::None {
                // The pass before can itself have taken long, which is no gap. The timer stands
                // still while the computer sleeps, so a sleep during that pass shows there.
                let slept = |(at, was): (tokio::time::Instant, i64)| {
                    (clock - was).abs_diff((now - at).as_secs() as i64) > PASS_GAP
                };
                if ended.is_none_or(|at| clock.abs_diff(at) > PASS_GAP) || s.at.is_some_and(slept) {
                    s.none = 0
                }
                // A pass can follow the one before it at once.
                if s.none == 0 || s.at.is_none_or(|(at, _)| now - at >= PASS_APART) {
                    s.none += 1;
                    s.at = Some((now, clock))
                }
                if s.none >= 3 {
                    out.insert(key);
                    continue;
                }
            } else {
                s.none = 0
            }
            if now - since >= TELL_SLOW && !s.told {
                s.told = true;
                let text = format!(
                    "Docker has not said for 10 minutes how much {} uses its proxy. The data limit is held again as soon as it does.",
                    c.slug
                );
                self.app.emit_error("proxy-count", &text)
            }
        }
        out
    }

    /// How a stop ended: confirmed, or with an error.
    pub(crate) fn stop_ended(&self, id: i64, slug: &str, error: Option<String>) {
        let mut all = self.unstopped.lock().unwrap();
        // Gone when the cap was lifted meanwhile.
        let Some(open) = all.get_mut(&id) else { return };
        let Some(e) = error else {
            open.remove(slug);
            return;
        };
        // Its owner can have stopped or removed it meanwhile.
        if let Some(why) = open.get_mut(slug) {
            *why = e
        }
    }
    /// Whether a copy of a capped proxy is still to be stopped, also for its owner.
    fn is_open(&self, id: i64, slug: &str) -> bool {
        let all = self.unstopped.lock().unwrap();
        all.get(&id).is_some_and(|open| open.contains_key(slug))
    }

    /// See to it that a copy is stopped, of a proxy that is `capped` or whose use cannot be
    /// saved. `live` is whether the listing had it running. One that was started since is as
    /// good as that. One that is down only gets the service while nobody of it is `due`.
    async fn stop_capped(
        &self,
        p: &dyn ProxyProvider,
        id: i64,
        capped: bool,
        slug: &str,
        mut live: bool,
        due: impl Fn(&str) -> bool,
    ) -> Took {
        let runs = live || self.is_started(id, slug);
        let turn = if runs { TURN } else { TURN_TO_LOOK };
        #[cfg(test)]
        self.seam("before");
        let Some((h, guard)) = self.try_hold(slug, turn) else {
            #[cfg(test)]
            self.seam("refused");
            self.stop_ended(id, slug, Some(BUSY.into()));
            return Took::Busy;
        };
        // Only now nobody else changes this.
        if !self.is_open(id, slug) {
            guard.give_back();
            return Took::Done;
        }
        if !runs && due(slug) {
            guard.give_back();
            return Took::Due;
        }
        self.has_tried(Try::Stop, id, slug);
        let logins = self.logins();
        live |= self.is_started(id, slug);
        if !live {
            // Nothing of the app can start it while its slug is held.
            let now = match self.status(p, false).await {
                Ok(all) => all.into_iter().find(|x| x.id == id && x.slug == slug),
                Err(e) => {
                    let e = clipped(&self.clean(&logins, &e), 200);
                    self.stop_ended(id, slug, Some(e));
                    return Took::Done;
                }
            };
            // Its proxy can be gone by now, or the cap lifted.
            let Some(now) = now.filter(|x| !stopped(x) && !self.lifted(id, capped)) else {
                self.stop_ended(id, slug, None);
                return Took::Done;
            };
            live = running(&now.status) || running(&now.tunnel_status);
        }
        let copy = self.copy(&h, id);
        if !capped {
            // The store takes no mark now, so only the app knows that this copy comes back.
            let key = (id, slug.to_owned());
            let new = self.cut.lock().unwrap().insert(key.clone());
            let error = match self.stop(p, copy).await {
                Ok(true) => None,
                Ok(false) | Err(ProxyError::Missing(_)) => {
                    // It was down before this stop, unless an earlier one did it.
                    if new {
                        self.cut.lock().unwrap().remove(&key);
                    }
                    None
                }
                Err(e) => Some(clipped(&self.clean(&logins, &e), 200)),
            };
            self.stop_ended(id, slug, error);
            return Took::Done;
        }
        // Written first: whatever becomes of the answer, a copy that ran comes back when the
        // cap is lifted, also when that happens during the stop.
        // The call ends within its limit, and what it asked Docker for within another.
        let until = (self.now)() + 2 * stop_limit(&copy).as_secs() as i64;
        let key = (id, slug.to_owned());
        let before = self.owed.lock().unwrap().get(&key).copied();
        // What was used since the pass read it, after all waiting.
        let last = if live {
            self.last_count(p, self.copy(&h, id)).await
        } else {
            Default::default()
        };
        let asked = self.settle(&h, id, |db| {
            let asked = db.ask_stop(&h, id, live, until)?;
            if asked.is_some() {
                db.count(id, &last, (self.now)())?;
            }
            Ok(asked)
        });
        let asked = match asked {
            Ok(Some(asked)) => Some(asked),
            Ok(None) => {
                self.stop_ended(id, slug, None);
                return Took::Done;
            }
            Err(e) => {
                // The cap is known and holds all the same.
                record_runtime_event(&self.app, slug, "proxied_mark_error", &e);
                if live || before.is_some() {
                    let until = before.flatten().map_or(until, |t| until.max(t));
                    self.owed.lock().unwrap().insert(key.clone(), Some(until));
                }
                None
            }
        };
        let change = match self.stop(p, copy).await {
            Ok(true) => Some(Mark::Cap),
            // It was down before this stop, and no stop before this one can have done it.
            Ok(false) | Err(ProxyError::Missing(_)) => asked
                .is_some_and(|(marked, _)| marked)
                .then_some(Mark::Uncap),
            Err(e) => {
                let e = clipped(&self.clean(&logins, &e), 200);
                self.stop_ended(id, slug, Some(e));
                return Took::Done;
            }
        };
        self.stop_ended(id, slug, None);
        if asked.is_none() {
            // Only what was owed before this stop is left of it.
            let mut owed = self.owed.lock().unwrap();
            owed.remove(&key);
            owed.extend(before.map(|b| (key.clone(), b)));
        }
        let written = self.settle(&h, id, |db| {
            if let Some(change) = change {
                db.mark(&h, id, change)?
            }
            match asked {
                Some((_, earlier)) => db.stop_answered(&h, id, earlier),
                // What is stored is from the stops before this one.
                None => Ok(()),
            }
        });
        match written {
            Ok(()) if matches!(change, Some(Mark::Cap)) => self.event(&h, id, "proxied_capped"),
            Ok(()) => {}
            Err(e) => {
                record_runtime_event(&self.app, slug, "proxied_mark_error", &e);
                if matches!(change, Some(Mark::Cap)) {
                    self.owed.lock().unwrap().entry(key).or_insert(None);
                }
            }
        }
        Took::Done
    }

    #[cfg(test)]
    pub(crate) fn seam(&self, point: &'static str) {
        let mut all = self.seams.lock().unwrap();
        let Some((left, _)) = all.get_mut(point) else {
            return;
        };
        *left -= 1;
        if *left == 0 {
            let (_, act) = all.remove(point).unwrap();
            drop(all);
            act(self)
        }
    }

    fn message(&self, id: i64, d: &Definition, s: &State) -> String {
        let reason = if s.cap_reason.is_empty() {
            format!("{} reached its traffic cap", d.name)
        } else {
            s.cap_reason.clone()
        };
        let all = self.unstopped.lock().unwrap();
        let Some(open) = all.get(&id) else {
            return format!("{reason}. Its copies are not confirmed as stopped yet.");
        };
        if open.is_empty() {
            return format!("Stopped: {reason}.");
        }
        let names = open
            .iter()
            .map(|(slug, why)| {
                if why.is_empty() {
                    slug.clone()
                } else {
                    format!("{slug} ({why})")
                }
            })
            .collect::<Vec<_>>();
        format!(
            "{reason}. Not confirmed as stopped yet, trying every minute: {}.",
            names.join(", ")
        )
    }

    pub fn proxy_notifications(&self) -> Vec<Notification> {
        self.read(|db| db.readable())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, _, s)| !s.capped_at.is_empty())
            .map(|(id, d, s)| Notification {
                level: "warning".into(),
                title: ts("go.app.notify.proxyCap.title", &[("name", &d.name)]),
                message: self.message(id, &d, &s),
                runtime: false,
                reminder: None,
                dynamic: None,
            })
            .collect()
    }

    pub async fn tick_once(&self) {
        self.tick(&self.app.cancellation_token()).await
    }
    /// One pass. After `cancel` it begins nothing new, but it ends what it has begun: a stop
    /// that is cut off could lose the use before it.
    async fn tick(&self, cancel: &CancellationToken) {
        let Some(mut ended) = cancel.run_until_cancelled(self.ticking.lock()).await else {
            return;
        };
        let owed = self.owed.lock().unwrap().clone();
        for (id, slug) in owed.keys() {
            // Over before anybody can look, so it takes no turn.
            if let Ok((h, _guard)) = self.slugs.try_lock(slug) {
                let _ = self.settle(&h, *id, |_| Ok(()));
            }
        }
        let Ok(p) = self.docker() else { return };
        let known = self
            .read(|db| {
                let known = |id| Some((id, db.load(id).ok()?));
                Ok(db.ids()?.into_iter().filter_map(known).collect())
            })
            .unwrap_or_else(|_| BTreeMap::new());
        self.started.lock().unwrap().clear();
        let Some(status) = cancel.run_until_cancelled(self.status(p, true)).await else {
            return;
        };
        self.unlisted.store(status.is_err(), SeqCst);
        let Ok(status) = status else {
            for s in self.silences.lock().unwrap().values_mut() {
                s.none = 0
            }
            // What was confirmed as stopped may run again by now.
            let mut all = self.unstopped.lock().unwrap();
            all.retain(|_, open| !open.is_empty());
            return;
        };
        let before = |c: &LiveCopy| known.get(&c.id)?.1.tunnels.get(&c.slug);
        *self.last.lock().unwrap() = status
            .iter()
            .map(|c| (c.clone(), before(c).cloned()))
            .collect();
        let now = (self.now)();
        let today = Date::from_unix(now);
        if let Ok(records) = self.read(|db| db.records(0)) {
            // One whose stop is open can be missing in a single listing.
            let open = self.unstopped.lock().unwrap().clone();
            self.keep_tries(|id, slug| {
                status.iter().any(|c| c.id == id && c.slug == slug)
                    || records.iter().any(|r| r.id == id && r.slug == slug)
                    || open.get(&id).is_some_and(|o| o.contains_key(slug))
            });
        }
        let ids = self.read(|db| db.ids());
        if let Ok(ids) = &ids {
            // A stop that was open when its proxy was deleted can leave something.
            let mut owed = self.owed.lock().unwrap();
            owed.retain(|(id, _), _| ids.contains(id));
        }
        // Without the store every proxy that can have a copy that runs is one whose use
        // cannot be saved.
        let ids = ids.unwrap_or_else(|_| {
            let mut all = status.iter().map(|c| c.id).collect::<BTreeSet<_>>();
            all.extend(self.started.lock().unwrap().iter().map(|c| c.0));
            all.extend(self.unstopped.lock().unwrap().keys());
            all.into_iter().collect()
        });
        // First the whole listing is counted, without waiting for anything. Then the caps
        // are held, and only then comes what can start a copy, which can take minutes.
        let (mut held, mut stops, mut others) = (BTreeMap::new(), vec![], vec![]);
        let mut failed = vec![];
        let limited = |id: i64| {
            let stored = known.get(&id);
            stored.is_some_and(|(d, _)| threshold_bytes(d).is_some())
        };
        let silent = self.silent(&status, limited, *ended);
        let none = BTreeMap::new();
        let count = |db: &Db<'_>, id: i64, (d, mut s): (Definition, State)| {
            let reset = reset_due(&d, &s, today);
            if reset {
                s = reset_state(&s, today)
            }
            let readings = status
                .iter()
                .filter(|x| x.id == id)
                .map(|x| {
                    let mut t = x.traffic.clone();
                    if !s.owns_exit(&x.slug, before(x), &t.tunnel_id) {
                        t.exit_ip.clear();
                    }
                    t
                })
                .collect::<Vec<_>>();
            let before = known.get(&id).map_or(&none, |(_, s)| &s.counters);
            let (mut next, crossed) = account(&s, &d, &readings, before, now);
            if threshold_bytes(&d).is_some() {
                let quiet = silent.iter().filter(|(proxy, _)| *proxy == id);
                next.no_counters.extend(quiet.map(|(_, slug)| slug.clone()))
            }
            db.save_state(id, &next)?;
            Ok((d, next, crossed, reset))
        };
        // In one write, so that a busy store is waited for once and not for each proxy. Only
        // what cannot be read is left out of it.
        let counted = self.write_twice(|db| {
            let one = |id: &i64| match db.load(*id) {
                Ok(row) => count(&db, *id, row).map(|counted| (*id, Ok(counted))),
                Err(e) => Ok((*id, Err(e.to_string()))),
            };
            ids.iter().map(one).collect::<Result<Vec<_>, _>>()
        });
        let counted = counted.unwrap_or_else(|e| {
            let all = ids.iter().map(|id| (*id, Err(e.clone())));
            all.collect()
        });
        let mut quiet = BTreeSet::new();
        for (id, saved) in counted {
            let mine = status.iter().filter(|x| x.id == id).collect::<Vec<_>>();
            // Saved in the last pass too, so before this listing.
            if saved.is_ok() && !self.uncounted.lock().unwrap().contains(&id) {
                let runs = |slug: &str| mine.iter().any(|x| x.slug == slug && x.runs());
                let mut cut = self.cut.lock().unwrap();
                cut.retain(|(proxy, slug)| *proxy != id || !runs(slug));
            }
            let (cap, crossed) = match saved {
                Ok((_, next, _, reset)) if next.capped_at.is_empty() => {
                    self.unstopped.lock().unwrap().remove(&id);
                    self.untold.lock().unwrap().remove(&id);
                    quiet.extend(next.no_counters.into_iter().map(|slug| (id, slug)));
                    others.push((id, mine, reset));
                    continue;
                }
                Ok((d, next, crossed, _)) => (Some((d, next)), crossed),
                Err(e) if e == MISSING => continue,
                Err(e) => {
                    failed.push((id, e));
                    let stored = self.read(|db| db.load(id)).ok();
                    (stored.filter(|(_, s)| !s.capped_at.is_empty()), false)
                }
            };
            if crossed {
                self.untold.lock().unwrap().insert(id);
            }
            let records = self.read(|db| db.records(id)).unwrap_or_else(|e| {
                if crossed {
                    self.app.emit_error("proxy-cap", &e)
                }
                vec![]
            });
            let mut targets = mine
                .iter()
                .filter(|x| !stopped(x))
                .map(|x| x.slug.clone())
                .collect::<BTreeSet<_>>();
            // Its record and its place in the listing can both be missing.
            let started = self.started.lock().unwrap().clone();
            targets.extend(started.into_iter().filter(|c| c.0 == id).map(|c| c.1));
            {
                let mut all = self.unstopped.lock().unwrap();
                // A listing can be older than a start, so one that is down is looked at
                // again below: at first all of them, later those that are open. One that
                // has no record, or none that can be read, is a copy all the same.
                if crossed || !all.contains_key(&id) {
                    targets.extend(mine.iter().map(|c| c.slug.clone()));
                    targets.extend(records.into_iter().map(|c| c.slug))
                }
                let open = all.entry(id).or_default();
                targets.extend(open.keys().cloned());
                for slug in &targets {
                    open.entry(slug.clone()).or_default();
                }
            }
            for slug in targets {
                let live = mine
                    .iter()
                    .any(|x| x.slug == slug && (running(&x.status) || running(&x.tunnel_status)));
                stops.push((id, slug, live));
            }
            held.insert(id, cap);
        }
        self.tell_uncounted(&failed);
        stops.sort_by_key(|(id, slug, _)| self.tried(Try::Stop, *id, slug));
        let due = Mutex::new(stops);
        // Told once nothing of the proxy is left to stop, or the pass is over.
        let tell = |id: i64| {
            let left = due.lock().unwrap().iter().any(|x| x.0 == id);
            if left || held[&id].is_none() || !self.untold.lock().unwrap().remove(&id) {
                return;
            }
            // As it is now: it can have been edited during the stops.
            let now = self.read(|db| db.load(id)).ok();
            if let Some((d, s)) = now.as_ref().or(held[&id].as_ref())
                && !self.lifted(id, true)
            {
                self.app.emit_notice("proxy-cap", &self.message(id, d, s))
            }
        };
        held.keys().for_each(|id| tell(*id));
        // Those that run use their proxies.
        let runs = |x: &(i64, String, bool)| x.2 || self.is_started(x.0, &x.1);
        // Asked while the service is held: only then does the answer hold.
        let wanted = |slug: &str| {
            let due = due.lock().unwrap();
            due.iter().any(|x| x.1 == slug && runs(x))
        };
        let stop = async |id: i64, slug: &str, live: bool| {
            if cancel.is_cancelled() {
                return Took::Done;
            }
            // Its owner can have stopped or removed it meanwhile.
            let capped = held[&id].is_some();
            let took = if !self.is_open(id, slug) || self.lifted(id, capped) {
                Took::Done
            } else {
                self.stop_capped(p, id, capped, slug, live, wanted).await
            };
            if took == Took::Done {
                due.lock().unwrap().retain(|x| (x.0, &*x.1) != (id, slug));
                tell(id)
            }
            took
        };
        // No service waits for another one with these. Within a service they take turns. One
        // whose service is busy is tried again while others are stopped, and then before
        // whatever the pass does next.
        let hold = || async {
            let mut rows = BTreeMap::<_, Vec<_>>::new();
            for x in due.lock().unwrap().iter().filter(|x| runs(x)) {
                rows.entry(x.1.clone()).or_default().push(x.clone())
            }
            let all = Rows::default();
            // Nobody goes ahead of one that waits for the service.
            all.run(rows.values().map(async |row| {
                for x in row {
                    while runs(x) && stop(x.0, &x.1, x.2).await == Took::Busy {
                        all.wait().await
                    }
                    all.ended.fetch_add(1, SeqCst);
                }
            }))
            .await;
            // Those behind it wait for the same.
            let mut open = self.unstopped.lock().unwrap();
            for (id, slug, _) in due.lock().unwrap().iter().filter(|x| runs(x)) {
                if let Some(why) = open.get_mut(id).and_then(|o| o.get_mut(slug)) {
                    *why = BUSY.into()
                }
            }
        };
        // The service for what comes after them, if it is free for it. Its holder can let go of
        // it at any moment, so whether one of them still waits is asked again under the hold.
        let take = |start: Option<i64>, slug: String| {
            let (hold, wanted) = (&hold, &wanted);
            async move {
                loop {
                    hold().await;
                    if cancel.is_cancelled() {
                        return None;
                    }
                    let (h, guard) = self.try_hold(&slug, TURN)?;
                    if wanted(&slug) {
                        guard.give_back();
                        continue;
                    }
                    if let Some(id) = start {
                        self.has_tried(Try::Start, id, &slug)
                    }
                    return Some((h, guard));
                }
            }
        };
        hold().await;
        let mut looks = BTreeMap::<_, Vec<_>>::new();
        for x in due.lock().unwrap().iter().filter(|x| !runs(x)) {
            looks.entry(x.1.clone()).or_default().push(x.clone())
        }
        // A look can take a minute, so no service waits for another one. One of each at a
        // time: what runs meanwhile is stopped before the next ones.
        while !looks.is_empty() {
            hold().await;
            let round = looks.values_mut().map(async |row| {
                let (id, slug, live) = &row[0];
                let there = due.lock().unwrap().contains(&row[0]);
                if !there || stop(*id, slug, *live).await != Took::Due {
                    row.remove(0);
                }
            });
            Rows::default().run(round).await;
            looks.retain(|_, row| !row.is_empty());
        }
        // Each looks again first, and that can take a minute. A cap stop takes no trip away.
        if status.iter().any(|c| c.tripped) {
            for r in self.read(|db| db.records(0)).unwrap_or_default() {
                if !r.tripped
                    && status
                        .iter()
                        .any(|c| c.id == r.id && c.slug == r.slug && c.tripped)
                    && let Some(held) = take(None, r.slug.clone()).await
                {
                    let look = self.recover(p, &r, None, true, held);
                    let _ = bounded(self.auto_limit(&r.slug), look).await;
                }
            }
        }
        // Those that Docker has no counters for. The reason is stored, so that a stop that
        // fails is tried again and the copy stays down after the app was closed.
        for (id, slug) in &quiet {
            let live = status.iter().find(|c| c.id == *id && c.slug == *slug);
            if live.is_none_or(stopped) {
                continue;
            }
            let Some((h, _guard)) = take(None, slug.clone()).await else {
                continue;
            };
            // Its owner can have started it meanwhile, or taken the limit away.
            let holds = self.read(|db| Ok(db.load(*id)?.1.no_counters.contains(slug)));
            if holds != Ok(true) {
                continue;
            }
            // Docker can have counters again by now, and forgets them with the stop.
            let last = self.last_count(p, self.copy(&h, *id)).await;
            let crossed = self.write(|db| db.count(*id, &last, (self.now)()));
            self.reached(*id, crossed == Ok(true));
            let logins = self.logins();
            let end = match self.stop(p, self.copy(&h, *id)).await {
                Ok(_) => format!("Stopped {slug}: {NO_COUNTERS}."),
                Err(e) => {
                    let e = clipped(&self.clean(&logins, &e), 200);
                    format!("{slug} could not be stopped ({e}). {NO_COUNTERS}.")
                }
            };
            if silent.contains(&(*id, slug.clone())) {
                self.app.emit_notice("proxy-cap", &end);
            }
            self.silences.lock().unwrap().remove(&(*id, slug.clone()));
        }
        // What a copy needs beside a start. Its marks are written by now, so nothing starts
        // that is to be down.
        let mut needs = status.iter().filter(|c| c.needs).collect::<Vec<_>>();
        let known = |k: &(i64, String)| needs.iter().any(|c| (c.id, &c.slug) == (k.0, &k.1));
        self.troubled.lock().unwrap().retain(|k, _| known(k));
        needs.sort_by_key(|c| (!c.outside, self.tried(Try::Start, c.id, &c.slug)));
        let records = self.read(|db| db.records(0)).unwrap_or_default();
        for c in needs {
            let holds = held.contains_key(&c.id);
            let free = |r: &CopyRecord| {
                let marked =
                    r.owner || r.capped || r.tripped || quiet.contains(&(c.id, c.slug.clone()));
                r.id == c.id && r.slug == c.slug && !marked
            };
            // The start below does all of it, if it comes. What is outside does not wait for it.
            if !c.outside && !holds && self.comes_back(c) && records.iter().any(free) {
                continue;
            }
            if let Some((h, _guard)) = take(Some(c.id), c.slug.clone()).await {
                self.repair(p, c, holds, &h).await
            }
        }
        let mut starts = vec![];
        for (id, mine, reset) in others {
            if cancel.is_cancelled() {
                break;
            }
            if reset {
                hold().await
            }
            // As they are now: the stops can have taken long.
            let records = self.read(|db| db.records(id)).unwrap_or_default();
            if reset {
                let take = |slug| {
                    let held = take(Some(id), slug);
                    async move { Ok(held.await) }
                };
                let _ = self.release(id, take).await;
            }
            for r in records.into_iter().filter(|r| !r.tripped && !r.owner) {
                if quiet.contains(&(id, r.slug.clone())) {
                    continue;
                }
                let live = mine.iter().find(|c| c.slug == r.slug);
                // release already tried every capped record on a period reset.
                if (r.capped && reset) || (!r.capped && !live.is_some_and(|x| self.comes_back(x))) {
                    continue;
                }
                let clearing = r.capped && live.is_some_and(|x| x.runs());
                starts.push((r, clearing));
            }
        }
        starts.sort_by_key(|(r, _)| self.tried(Try::Start, r.id, &r.slug));
        let mut unknown = false;
        for (r, clearing) in starts {
            if cancel.is_cancelled() {
                break;
            }
            let own = if clearing {
                None
            } else {
                if unknown {
                    continue;
                }
                hold().await;
                let own = self.own_ip_or_told(p).await;
                unknown = own.is_none();
                if unknown {
                    continue;
                }
                own
            };
            if let Some(held) = take(Some(r.id), r.slug.clone()).await {
                let start = self.recover(p, &r, own.as_deref(), false, held);
                let _ = bounded(self.auto_limit(&r.slug), start).await;
            }
        }
        hold().await;
        due.lock().unwrap().clear();
        held.keys().for_each(|id| tell(*id));
        *ended = Some((self.now)());
    }

    /// Whether the stops of a proxy no longer hold: it is gone, or its cap is lifted. Where
    /// its use could not be saved, only one without a limit goes on. One that cannot be read
    /// is still to be stopped.
    fn lifted(&self, id: i64, capped: bool) -> bool {
        let holds = self.read(|db| {
            if !db.ids()?.contains(&id) {
                return Ok(false);
            }
            let (d, s) = db.load(id)?;
            Ok(match capped {
                true => !s.capped_at.is_empty(),
                false => threshold_bytes(&d).is_some(),
            })
        });
        !holds.unwrap_or(true)
    }

    /// Say once of which proxies the use could not be saved, and again only after it was.
    fn tell_uncounted(&self, failed: &[(i64, String)]) {
        let now = failed.iter().map(|(id, _)| *id).collect();
        let before = std::mem::replace(&mut *self.uncounted.lock().unwrap(), now);
        let new = failed.iter().filter(|(id, _)| !before.contains(id));
        let new = new.collect::<Vec<_>>();
        if let Some((_, e)) = new.first() {
            let ids = new.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>();
            let text = format!(
                "The use of proxy {} cannot be saved: {e}. Until it can, the copies of a proxy with a data limit are stopped, because nothing would hold that limit.",
                ids.join(", ")
            );
            self.app.emit_error("proxy-count", &text)
        }
    }

    /// Remove what tests and deploys of an app that is gone left behind. Whether Docker could be
    /// asked for the tests.
    async fn sweep(&self, p: &dyn ProxyProvider, seen: &mut SeenTests) -> Result<bool, ProxyError> {
        let tests = p.sweep_tests(seen).await;
        if matches!(tests, Ok(false)) {
            return tests;
        }
        let mut stay = Ok(());
        for (slug, id) in p.leftovers().await? {
            // One whose service is busy can still be in use.
            if let Some((h, _guard)) = self.try_hold(&slug, TURN) {
                stay = stay.and(p.clear(self.copy(&h, id)).await)
            }
        }
        tests.and_then(|asked| stay.map(|()| asked))
    }

    /// Clear away old test tunnels, for a minute at most. What went wrong is said once,
    /// and again only after a pass that listed the tunnels and had none left to watch.
    async fn sweep_tests(&self, seen: &mut SeenTests, reported: &mut String) {
        let Ok(p) = self.docker() else { return };
        let logins = self.logins();
        let swept = tokio::time::timeout(Duration::from_secs(60), self.sweep(p, seen)).await;
        let problem = match &swept {
            Ok(Ok(checked)) => {
                if *checked && seen.is_empty() {
                    reported.clear();
                }
                return;
            }
            Ok(Err(e)) => &self.clean(&logins, e),
            // Nothing new when a problem was said already.
            Err(_) if !reported.is_empty() => return,
            Err(_) => {
                "Old proxy test tunnels could not be checked in time. Any that remain may still hold a proxy login. The app tries again while it runs."
            }
        };
        if problem != reported {
            *reported = problem.to_owned();
            self.app.emit_error("proxy-test", reported);
        }
    }

    /// Runs the pass at each tick. Spawn once and join after cancelling.
    pub async fn run_ticker(&self, cancel: CancellationToken) {
        let mut seen = SeenTests::new();
        let mut reported = String::new();
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>return,
                _=timer.tick()=>{}
            }
            // An error is no end: the app can still be starting.
            let Ok(_work) = self.work() else { continue };
            self.tick(&cancel).await;
            // Whatever it leaves is still there for the next one.
            let sweep = self.sweep_tests(&mut seen, &mut reported);
            let _ = cancel.run_until_cancelled(sweep).await;
        }
    }
}
