//! S43. Go internal/services/proxies.go:863-1443. A sampled copy is only
//! a candidate for action. Recheck the record and runtime under its slug lock.
use crate::{
    bindings::*,
    db::{CopyRecord, Db, Mark},
    ledger::*,
    policy::{check_ticks, not_gated},
    probe::SeenTests,
    scrub::scrub,
};
use cashpilot_desktop_app::{HeldSlug, Notification};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_services::lifecycle::record_runtime_event;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    task::Poll,
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const BUSY: &str = "another change of the service is running";

/// Run them side by side, in this task: whoever drops it drops them all.
async fn together(all: impl Iterator<Item = impl Future<Output = ()>>) {
    let mut all = all.map(Box::pin).collect::<Vec<_>>();
    poll_fn(|cx| {
        all.retain_mut(|f| f.as_mut().poll(cx).is_pending());
        if all.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await
}
/// The rows of [`together`] that do something, so that the others know how long to wait.
struct Rows(AtomicUsize, Notify);
impl Rows {
    fn new(n: usize) -> Self {
        Self(n.into(), Notify::new())
    }
    fn ended(&self) {
        if self.0.fetch_sub(1, SeqCst) == 1 {
            self.1.notify_waiters()
        }
    }
    /// Wait for a second if another row does something. False when none does, also after
    /// each had the chance to begin.
    async fn others(&self) -> bool {
        self.ended();
        if self.0.load(SeqCst) > 0 {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = self.1.notified() => {}
            }
        } else {
            tokio::task::yield_now().await
        }
        self.0.fetch_add(1, SeqCst) > 0
    }
}
fn running(s: &str) -> bool {
    matches!(s, "running" | "restarting")
}
/// Whether neither part of a copy runs or can go on by itself. Paused, or a state that is
/// not known, is not stopped.
fn stopped(c: &LiveCopy) -> bool {
    [&c.status, &c.tunnel_status]
        .iter()
        .all(|s| matches!(s.as_str(), "exited" | "created" | "dead" | "missing"))
}
fn down(c: &LiveCopy) -> bool {
    c.app_starts
        && !c.tripped
        && c.status != "missing"
        && c.tunnel_status != "missing"
        && !running(&c.tunnel_status)
}

impl ProxyBindings {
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
        let (d, revision) = self.write(|db| db.starting(h, id))?;
        let req = Start {
            copy: self.copy(h, id),
            definition: &d,
            own_ip: own,
            unless_tripped: true,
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
                Err(scrub(&d, e.message()))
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

    /// `first` goes before each start. Without `wait` it starts what has its service free.
    pub(crate) async fn release<F: Future<Output = ()>>(
        &self,
        id: i64,
        wait: bool,
        first: impl Fn() -> F,
    ) -> Result<Vec<String>, String> {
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
        let own = self.own_ip(p).await;
        let mut started = vec![];
        let back = |r: &CopyRecord| (r.capped || owed(r)) && !r.tripped;
        for r in records.into_iter().filter(back) {
            first().await;
            let (h, _guard) = if wait {
                self.wait_for(&r.slug, true).await?
            } else {
                let Some(hold) = self.try_to(Try::Start, id, &r.slug, TURN) else {
                    continue;
                };
                hold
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
                if !s.capped_at.is_empty() || !c.capped || c.tripped || c.owner {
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
    async fn recover(
        &self,
        p: &dyn ProxyProvider,
        r: &CopyRecord,
        own: Option<&str>,
        trip_only: bool,
    ) -> Result<(), String> {
        let hold = if trip_only {
            self.try_hold(&r.slug, TURN)
        } else {
            self.try_to(Try::Start, r.id, &r.slug, TURN)
        };
        let Some((h, _guard)) = hold else {
            return Ok(());
        };
        let id = r.id;
        let ((d, s), record) = self.read(|db| {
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
            .map_err(|e| scrub(&d, e.message()))?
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
        if !c.capped && !live.as_ref().is_some_and(down) {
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

    /// How a stop ended: confirmed, or with an error.
    pub(crate) fn stop_ended(&self, id: i64, slug: &str, error: Option<String>) {
        let mut all = self.unstopped.lock().unwrap();
        // Gone when the cap was lifted meanwhile.
        let Some(open) = all.get_mut(&id) else { return };
        if let Some(e) = error {
            open.insert(slug.into(), e);
        } else {
            open.remove(slug);
        }
    }

    /// See to it that a copy of a capped proxy is stopped. `live` is whether the listing had
    /// it running. One that was started since is as good as that. False when nothing was
    /// done because the service is not free for it.
    async fn stop_capped(
        &self,
        p: &dyn ProxyProvider,
        id: i64,
        d: &Definition,
        slug: &str,
        mut live: bool,
    ) -> bool {
        let runs = live || self.is_started(id, slug);
        let turn = if runs { TURN } else { TURN_TO_LOOK };
        let Some((h, _guard)) = self.try_to(Try::Stop, id, slug, turn) else {
            self.stop_ended(id, slug, Some(BUSY.into()));
            return false;
        };
        live |= self.is_started(id, slug);
        if !live {
            // Nothing of the app can start it while its slug is held.
            let now = match self.status(p, false).await {
                Ok(all) => all.into_iter().find(|x| x.id == id && x.slug == slug),
                Err(e) => {
                    let e = clipped(&scrub(d, e.message()), 200);
                    self.stop_ended(id, slug, Some(e));
                    return true;
                }
            };
            // Its proxy can be gone by now, or the cap lifted.
            let Some(now) = now.filter(|x| !stopped(x) && !self.lifted(id)) else {
                self.stop_ended(id, slug, None);
                return true;
            };
            live = running(&now.status) || running(&now.tunnel_status);
        }
        // Written first: whatever becomes of the answer, a copy that ran comes back when the
        // cap is lifted, also when that happens during the stop.
        let copy = self.copy(&h, id);
        // The call ends within its limit, and what it asked Docker for within another.
        let until = (self.now)() + 2 * stop_limit(&copy).as_secs() as i64;
        let key = (id, slug.to_owned());
        let before = self.owed.lock().unwrap().get(&key).copied();
        let asked = match self.settle(&h, id, |db| db.ask_stop(&h, id, live, until)) {
            Ok(Some(asked)) => Some(asked),
            Ok(None) => {
                self.stop_ended(id, slug, None);
                return true;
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
                let e = clipped(&scrub(d, e.message()), 200);
                self.stop_ended(id, slug, Some(e));
                return true;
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
        true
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
        let _serial = self.ticking.lock().await;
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
                let tunnels = |id| Some((id, db.load(id).ok()?.1.tunnels));
                Ok(db.ids()?.into_iter().filter_map(tunnels).collect())
            })
            .unwrap_or_else(|_| BTreeMap::new());
        self.started.lock().unwrap().clear();
        let Ok(status) = self.status(p, true).await else {
            // What was confirmed as stopped may run again by now.
            let mut all = self.unstopped.lock().unwrap();
            all.retain(|_, open| !open.is_empty());
            return;
        };
        let before = |c: &LiveCopy| known.get(&c.id)?.get(&c.slug);
        *self.last.lock().unwrap() = status
            .iter()
            .map(|c| (c.clone(), before(c).cloned()))
            .collect();
        if let Ok(records) = self.read(|db| db.records(0)) {
            // One whose stop is open can be missing in a single listing.
            let open = self.unstopped.lock().unwrap().clone();
            self.keep_tries(|id, slug| {
                status.iter().any(|c| c.id == id && c.slug == slug)
                    || records.iter().any(|r| r.id == id && r.slug == slug)
                    || open.get(&id).is_some_and(|o| o.contains_key(slug))
            });
        }
        let Ok(ids) = self.read(|db| db.ids()) else {
            return;
        };
        // A stop that was open when its proxy was deleted can leave something.
        self.owed
            .lock()
            .unwrap()
            .retain(|(id, _), _| ids.contains(id));
        let now = (self.now)();
        let today = Date::from_unix(now);
        // First the whole listing is counted, without waiting for anything. Then the caps
        // are held, and only then comes what can start a copy, which can take minutes.
        let (mut capped, mut stops, mut others) = (BTreeMap::new(), vec![], vec![]);
        for id in ids {
            let mine = status.iter().filter(|x| x.id == id).collect::<Vec<_>>();
            let Ok((d, next, crossed, reset)) = self.write(|db| {
                let (d, mut s) = db.load(id)?;
                let reset = reset_due(&d, &s, today);
                if reset {
                    s = reset_state(&s, today)
                }
                let readings = mine
                    .iter()
                    .map(|x| {
                        let mut t = x.traffic.clone();
                        if !s.owns_exit(&x.slug, before(x), &t.tunnel_id) {
                            t.exit_ip.clear();
                        }
                        t
                    })
                    .collect::<Vec<_>>();
                let (next, crossed) = account(&s, &d, &readings, now);
                db.save_state(id, &next)?;
                Ok((d, next, crossed, reset))
            }) else {
                continue;
            };
            if next.capped_at.is_empty() {
                self.unstopped.lock().unwrap().remove(&id);
                self.untold.lock().unwrap().remove(&id);
                others.push((id, mine, reset));
                continue;
            }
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
            capped.insert(id, (d, next));
        }
        stops.sort_by_key(|(id, slug, _)| self.tried(Try::Stop, *id, slug));
        let due = Mutex::new(stops);
        // Told once nothing of the proxy is left to stop, or the pass is over.
        let tell = |id: i64| {
            let left = due.lock().unwrap().iter().any(|x| x.0 == id);
            if left || !self.untold.lock().unwrap().remove(&id) {
                return;
            }
            // As it is now: it can have been edited during the stops.
            let now = self.read(|db| db.load(id)).ok();
            if let Some((d, s)) = now.as_ref().or(capped.get(&id))
                && !self.lifted(id)
            {
                self.app.emit_notice("proxy-cap", &self.message(id, d, s))
            }
        };
        capped.keys().for_each(|id| tell(*id));
        // False when the service was busy, or it is the turn of a change that waits.
        let stop = async |id: i64, slug: &str, live: bool| {
            // Its owner can have stopped or removed it meanwhile.
            let open = {
                let all = self.unstopped.lock().unwrap();
                all.get(&id).is_some_and(|o| o.contains_key(slug))
            };
            let over = !open
                || self.lifted(id)
                || self.stop_capped(p, id, &capped[&id].0, slug, live).await;
            if over {
                due.lock().unwrap().retain(|x| (x.0, &*x.1) != (id, slug));
                tell(id)
            }
            over
        };
        // Those that run use their proxies, so no service waits for another one. Within a
        // service they take turns. One whose service is busy is tried again while others are
        // stopped, and then before whatever the pass does next.
        let runs = |x: &(i64, String, bool)| x.2 || self.is_started(x.0, &x.1);
        let hold = || async {
            let mut rows = BTreeMap::<_, Vec<_>>::new();
            for x in due.lock().unwrap().iter().filter(|x| runs(x)) {
                rows.entry(x.1.clone()).or_default().push(x.clone())
            }
            let busy = Rows::new(rows.len());
            together(rows.values().map(async |row| {
                // Nobody goes ahead of one that waits for the service. When no row does
                // anything it has a last try, and then this row stays as it is.
                'row: for (i, x) in row.iter().enumerate() {
                    let mut last = false;
                    while runs(x) && !stop(x.0, &x.1, x.2).await {
                        let others = busy.others().await;
                        if last && !others {
                            let mut all = self.unstopped.lock().unwrap();
                            for (id, slug, _) in &row[i + 1..] {
                                if let Some(why) = all.get_mut(id).and_then(|o| o.get_mut(slug)) {
                                    *why = BUSY.into()
                                }
                            }
                            break 'row;
                        }
                        last = !others;
                    }
                }
                busy.ended()
            }))
            .await
        };
        hold().await;
        let looks = due.lock().unwrap().clone();
        for (id, slug, live) in looks.into_iter().filter(|x| !runs(x)) {
            hold().await;
            if due.lock().unwrap().contains(&(id, slug.clone(), live)) {
                stop(id, &slug, live).await;
            }
        }
        // Each looks again first, and that can take a minute. A cap stop takes no trip away.
        if status.iter().any(|c| c.tripped) {
            for r in self.read(|db| db.records(0)).unwrap_or_default() {
                if !r.tripped
                    && status
                        .iter()
                        .any(|c| c.id == r.id && c.slug == r.slug && c.tripped)
                {
                    hold().await;
                    let _ =
                        bounded(self.auto_limit(&r.slug), self.recover(p, &r, None, true)).await;
                }
            }
        }
        let mut starts = vec![];
        for (id, mine, reset) in others {
            if reset {
                hold().await
            }
            // As they are now: the stops can have taken long.
            let records = self.read(|db| db.records(id)).unwrap_or_default();
            if reset {
                let _ = self.release(id, false, &hold).await;
            }
            for r in records.into_iter().filter(|r| !r.tripped && !r.owner) {
                let live = mine.iter().find(|c| c.slug == r.slug);
                // release already tried every capped record on a period reset.
                if (r.capped && reset) || (!r.capped && !live.is_some_and(|x| down(x))) {
                    continue;
                }
                let clearing = r.capped && live.is_some_and(|x| x.runs());
                starts.push((r, clearing));
            }
        }
        starts.sort_by_key(|(r, _)| self.tried(Try::Start, r.id, &r.slug));
        for (r, clearing) in starts {
            let own = if clearing {
                None
            } else {
                hold().await;
                Some(self.own_ip(p).await)
            };
            hold().await;
            let _ = bounded(
                self.auto_limit(&r.slug),
                self.recover(p, &r, own.as_deref(), false),
            )
            .await;
        }
        hold().await;
        due.lock().unwrap().clear();
        capped.keys().for_each(|id| tell(*id));
    }

    /// Whether a proxy is no longer capped, or gone. One that cannot be read still is.
    fn lifted(&self, id: i64) -> bool {
        let holds =
            self.read(|db| Ok(db.ids()?.contains(&id) && !db.load(id)?.1.capped_at.is_empty()));
        !holds.unwrap_or(true)
    }

    /// Clear away old test tunnels, for a minute at most. What went wrong is said once,
    /// and again only after a pass that listed the tunnels and had none left to watch.
    async fn sweep_tests(&self, seen: &mut SeenTests, reported: &mut String) {
        let Ok(p) = self.docker() else { return };
        let swept = tokio::time::timeout(Duration::from_secs(60), p.sweep_tests(seen)).await;
        let problem = match &swept {
            Ok(Ok(checked)) => {
                if *checked && seen.is_empty() {
                    reported.clear();
                }
                return;
            }
            Ok(Err(e)) => e.message(),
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

    /// Go app_proxies.go:197-230. Spawn once and join after cancelling.
    pub async fn run_ticker(&self, cancel: CancellationToken) {
        let mut seen = SeenTests::new();
        let mut reported = String::new();
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>return,
                _=timer.tick()=>{if cancel.run_until_cancelled(async {
                    self.tick_once().await;
                    self.sweep_tests(&mut seen, &mut reported).await;
                }).await.is_none(){return}}
            }
        }
    }
}
