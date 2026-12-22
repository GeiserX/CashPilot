//! S43. Go internal/services/proxies.go:863-1443. A sampled copy is only
//! a candidate for action. Recheck the record and runtime under its slug lock.
use crate::{
    bindings::*,
    db::{CopyRecord, Mark},
    ledger::*,
    policy::check_ticks,
    probe::SeenTests,
    scrub::scrub,
};
use cashpilot_desktop_app::{HeldSlug, Notification};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_services::lifecycle::record_runtime_event;
use std::{collections::BTreeSet, time::Duration};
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
        d: &Definition,
        own: &str,
    ) -> Result<(), String> {
        let req = Start {
            copy: self.copy(h, id),
            definition: d,
            own_ip: own,
            unless_tripped: true,
        };
        if let Err(e) = p.start(req).await {
            if matches!(e, ProxyError::Tripped(_)) {
                self.trip(h, id)
            }
            return Err(scrub(d, e.message()));
        }
        Ok(())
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
                let ((d, s), record) = self.read(|db| {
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
                self.automatic(p, &h, id, &d, &own).await?;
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
        let live = p
            .status(false)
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
        self.automatic(p, &h, id, &d, own).await?;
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

    async fn stop_capped(&self, p: &dyn ProxyProvider, id: i64, d: &Definition, slug: &str) {
        let Ok((h, _guard)) = self.slugs.try_lock(slug) else {
            self.stop_ended(
                id,
                slug,
                Some("another change of the service is running".into()),
            );
            return;
        };
        if self
            .read(|db| db.load(id))
            .is_ok_and(|(_, s)| s.capped_at.is_empty())
        {
            self.stop_ended(id, slug, None);
            return;
        }
        let stopped = p.stop(self.copy(&h, id)).await;
        match stopped {
            Err(e) if !matches!(e, ProxyError::Missing(_)) => {
                self.stop_ended(id, slug, Some(clipped(&scrub(d, e.message()), 200)));
                return;
            }
            _ => self.stop_ended(id, slug, None),
        }
        if !matches!(stopped, Ok(true)) {
            return;
        }
        // A reset can finish while Docker is stopping the copy (Go:1401).
        let fresh = self.write(|db| {
            let (fresh, s) = db.load(id)?;
            if !s.capped_at.is_empty() {
                db.mark(&h, id, Mark::Cap)?;
                return Ok(None);
            }
            Ok(Some(fresh))
        });
        match fresh {
            Ok(None) => self.event(&h, id, "proxied_capped"),
            Ok(Some(d)) => {
                let record =
                    self.read(|db| Ok(db.records(id)?.into_iter().find(|c| c.slug == slug)));
                match record {
                    Err(e) => {
                        record_runtime_event(&self.app, slug, "proxied_start_error", &e);
                        let _ = self.mark(&h, id, Mark::Cap);
                    }
                    Ok(Some(r)) if !r.tripped && !r.owner => {
                        if let Err(e) = self.check_copy(&r) {
                            record_runtime_event(&self.app, slug, "proxied_start_error", &e);
                            return;
                        }
                        let own = self.own_ip(p).await;
                        if let Err(e) = self.automatic(p, &h, id, &d, &own).await {
                            record_runtime_event(&self.app, slug, "proxied_start_error", &e);
                            let _ = self.write(|db| {
                                if db.records(id)?.iter().any(|r| r.slug == slug && !r.tripped) {
                                    db.mark(&h, id, Mark::Cap)?
                                }
                                Ok(())
                            });
                        }
                    }
                    _ => {}
                }
            }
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
        let Ok(status) = p.status(true).await else {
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
            let readings = mine.iter().map(|x| x.traffic.clone()).collect::<Vec<_>>();
            let Ok((d, next, crossed, reset)) = self.write(|db| {
                let (d, mut s) = db.load(id)?;
                let reset = reset_due(&d, &s, today);
                if reset {
                    s = reset_state(&s, today)
                }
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
                targets.extend(records.into_iter().map(|c| c.slug))
            }
            self.listed(id, &targets);
            for slug in targets {
                if tokio::time::timeout(
                    Duration::from_secs(720),
                    self.stop_capped(p, id, &d, &slug),
                )
                .await
                .is_err()
                {
                    self.stop_ended(id, &slug, Some("context deadline exceeded".into()));
                }
            }
            if crossed {
                self.app
                    .emit_notice("proxy-cap", &self.message(id, &d, &next))
            }
        }
    }

    /// Clear away old test tunnels, for a minute at most. What went wrong is said once,
    /// and again only after a pass that ended with nothing left to watch.
    async fn sweep_tests(&self, seen: &mut SeenTests, reported: &mut String) {
        let Ok(p) = self.docker() else { return };
        let swept = tokio::time::timeout(Duration::from_secs(60), p.sweep_tests(seen)).await;
        let problem = match &swept {
            Ok(Ok(())) => {
                if seen.is_empty() {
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
