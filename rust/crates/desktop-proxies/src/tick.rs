//! S43. Go internal/services/proxies.go:863-1443. A sampled copy is only
//! a candidate for action. Recheck the record and runtime under its slug lock.
use crate::{
    bindings::*,
    db::{CopyRecord, Mark},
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
    time::Duration,
};
use tokio_util::sync::CancellationToken;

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
        if let Err(e) = p.start(req).await {
            if matches!(e, ProxyError::Tripped(_)) {
                self.trip(h, id)
            }
            return Err(scrub(&d, e.message()));
        }
        self.write(|db| db.installed(h, id, revision))
    }

    pub(crate) async fn release(&self, id: i64, wait: bool) -> Result<Vec<String>, String> {
        self.unstopped.lock().unwrap().remove(&id);
        let records = self
            .read(|db| db.records(id))
            .map_err(|e| format!("{}: {e}", ts("go.services.proxy.capLiftedNoList", &[])))?;
        if !records.iter().any(|r| r.capped) {
            return Ok(vec![]);
        }
        let p = self
            .docker()
            .map_err(|e| format!("{}: {e}", ts("go.services.proxy.capLiftedNoStart", &[])))?;
        let own = self.own_ip(p).await;
        let mut started = vec![];
        for r in records.into_iter().filter(|r| r.capped && !r.tripped) {
            let (h, _guard) = if wait {
                self.hold(&r.slug).await?
            } else {
                let Ok(hold) = self.slugs.try_lock(&r.slug) else {
                    continue;
                };
                hold
            };
            let result = bounded(720, async {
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
                self.automatic(p, &h, id, &own).await?;
                self.mark(&h, id, Mark::Uncap)?;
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

    async fn recover(
        &self,
        p: &dyn ProxyProvider,
        r: &CopyRecord,
        own: &str,
        trip_only: bool,
    ) -> Result<(), String> {
        let Ok((h, _guard)) = self.slugs.try_lock(&r.slug) else {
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
        if c.capped && live.as_ref().is_some_and(|x| running(&x.status)) {
            return self.mark(&h, id, Mark::Uncap);
        }
        if !c.capped && !live.as_ref().is_some_and(down) {
            return Ok(());
        }
        self.check_copy(&c)?;
        self.automatic(p, &h, id, own).await?;
        if c.capped {
            self.write(|db| {
                if db.load(id)?.1.capped_at.is_empty() {
                    db.mark(&h, id, Mark::Uncap)?
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Take over what a listing says about the copies of a capped proxy: `targets` are not
    /// stopped, any other is. One that is being changed can still start, so it stays open.
    fn listed(&self, id: i64, targets: &BTreeSet<String>) {
        let mut all = self.unstopped.lock().unwrap();
        let open = all.entry(id).or_default();
        open.retain(|slug, _| targets.contains(slug) || self.slugs.try_lock(slug).is_err());
        for slug in targets {
            open.entry(slug.clone()).or_default();
        }
    }

    /// How a stop ended: confirmed, or with an error.
    fn stop_ended(&self, id: i64, slug: &str, error: Option<String>) {
        let mut all = self.unstopped.lock().unwrap();
        // Gone when the cap was lifted meanwhile.
        let Some(open) = all.get_mut(&id) else { return };
        if let Some(e) = error {
            open.insert(slug.into(), e);
        } else {
            open.remove(slug);
        }
    }

    /// Stop a copy of a capped proxy. `live` is whether the listing had it running.
    async fn stop_capped(
        &self,
        p: &dyn ProxyProvider,
        id: i64,
        d: &Definition,
        slug: &str,
        live: bool,
    ) {
        let Ok((h, _guard)) = self.slugs.try_lock(slug) else {
            self.stop_ended(
                id,
                slug,
                Some("another change of the service is running".into()),
            );
            return;
        };
        // Marked first: whatever becomes of the answer, a copy that ran comes back when the
        // cap is lifted, also when that happens during the stop.
        let marked = self.write(|db| {
            if db.load(id)?.1.capped_at.is_empty() {
                return Ok(None);
            }
            let ran = |r: &CopyRecord| r.slug == slug && !r.capped && !r.owner && !r.tripped;
            let mark = live && db.records(id)?.iter().any(ran);
            if mark {
                db.mark(&h, id, Mark::Cap)?
            }
            Ok(Some(mark))
        });
        let marked = match marked {
            Ok(Some(marked)) => marked,
            Ok(None) => return self.stop_ended(id, slug, None),
            Err(e) => {
                record_runtime_event(&self.app, slug, "proxied_mark_error", &e);
                return self.stop_ended(id, slug, Some(e));
            }
        };
        let change = match self.stop(p, self.copy(&h, id)).await {
            Ok(true) => Some(Mark::Cap),
            // It was down before this stop, and no stop before this one can have done it.
            Ok(false) | Err(ProxyError::Missing(_)) => marked.then_some(Mark::Uncap),
            Err(e) => {
                let e = clipped(&scrub(d, e.message()), 200);
                return self.stop_ended(id, slug, Some(e));
            }
        };
        self.stop_ended(id, slug, None);
        let Some(change) = change else { return };
        match self.mark(&h, id, change) {
            Ok(()) if matches!(change, Mark::Cap) => self.event(&h, id, "proxied_capped"),
            Ok(()) => {}
            Err(e) => record_runtime_event(&self.app, slug, "proxied_mark_error", &e),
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
        self.read(|db| db.all())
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
        let Ok(p) = self.docker() else { return };
        // An exit read below is only theirs if these copies had this connection by now.
        let before = self
            .read(|db| {
                let state = |id| Some((id, db.load(id).ok()?.1));
                Ok(db.ids()?.into_iter().filter_map(state).collect())
            })
            .unwrap_or_else(|_| BTreeMap::new());
        let Ok(status) = self.status(p, true).await else {
            // What was confirmed as stopped may run again by now.
            let mut all = self.unstopped.lock().unwrap();
            all.retain(|_, open| !open.is_empty());
            return;
        };
        *self.last.lock().unwrap() = status.clone();
        if status.iter().any(|c| c.tripped) {
            for r in self.read(|db| db.records(0)).unwrap_or_default() {
                if !r.tripped
                    && status
                        .iter()
                        .any(|c| c.id == r.id && c.slug == r.slug && c.tripped)
                {
                    let _ = bounded(720, self.recover(p, &r, "", true)).await;
                }
            }
        }
        let Ok(ids) = self.read(|db| db.ids()) else {
            return;
        };
        let now = (self.now)();
        let today = Date::from_unix(now);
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
                        if !before.get(&id).is_some_and(|b| s.owns_exit(&x.slug, b)) {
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
            let records = self.read(|db| db.records(id)).unwrap_or_default();
            if next.capped_at.is_empty() {
                self.unstopped.lock().unwrap().remove(&id);
                if reset {
                    let _ = self.release(id, false).await;
                }
                let mut own = None;
                for r in records.iter().filter(|r| !r.tripped && !r.owner) {
                    let live = mine.iter().find(|c| c.slug == r.slug);
                    // release already tried every capped record on a period reset.
                    if (r.capped && reset) || (!r.capped && !live.is_some_and(|x| down(x))) {
                        continue;
                    }
                    let clearing = r.capped && live.is_some_and(|x| running(&x.status));
                    if own.is_none() && !clearing {
                        own = Some(self.own_ip(p).await)
                    }
                    let _ = bounded(
                        720,
                        self.recover(p, r, own.as_deref().unwrap_or_default(), false),
                    )
                    .await;
                }
                continue;
            }
            let mut targets = mine
                .iter()
                .filter(|x| !stopped(x))
                .map(|x| x.slug.clone())
                .collect::<BTreeSet<_>>();
            if crossed {
                // Not a copy that was down already, unless a change of it is running.
                targets.extend(records.into_iter().map(|c| c.slug).filter(|slug| {
                    !mine.iter().any(|x| x.slug == *slug) || self.slugs.try_lock(slug).is_err()
                }))
            }
            self.listed(id, &targets);
            for slug in targets {
                let live = mine
                    .iter()
                    .any(|x| x.slug == slug && (running(&x.status) || running(&x.tunnel_status)));
                self.stop_capped(p, id, &d, &slug, live).await;
            }
            if crossed {
                self.app
                    .emit_notice("proxy-cap", &self.message(id, &d, &next))
            }
        }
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
