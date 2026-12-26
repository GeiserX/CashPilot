//! The containers of a copy that runs through a proxy: a tunnel that holds the login, and
//! an earner that has only the tunnel's network. An isolated tunnel has a gate of its own
//! between it and the outside (Go `internal/runtime/proxied.go`).
mod copy;
pub(crate) mod engine;
pub mod gate;
pub(crate) mod read;
pub mod tunnel;

use crate::{
    bindings::{
        Copy, Counted, Counters, Deploy, LiveCopy, Operation, ProxyError, ProxyProvider,
        ProxyTestResult, Start,
    },
    ledger::{Definition, Traffic},
    probe::{self, ProbeHost, SeenTests},
};
use cashpilot_desktop_app::BoxFuture;
use cashpilot_docker_engine::{EngineRef, EngineSession};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::time::Instant;

/// What the copies need of the app: Docker, the isolation, and this computer's own address.
pub trait LiveHost: ProbeHost {
    /// This computer's public address, or nothing when it is not known.
    fn own_ip(&self) -> BoxFuture<'_, String>;
}

type Turn = Arc<tokio::sync::Mutex<()>>;

/// Which engine answered last, and which one is known to have no counters.
#[derive(Default)]
struct Known {
    engine: Option<String>,
    mute: Option<String>,
}

/// The copies in the user's own Docker.
pub struct LiveProxies {
    host: Arc<dyn LiveHost>,
    /// The leftovers of deploys, and the gates without a tunnel.
    staged: tokio::sync::Mutex<SeenTests>,
    gates: tokio::sync::Mutex<SeenTests>,
    turns: Mutex<BTreeMap<(String, i64), Turn>>,
    known: Mutex<Known>,
}

impl LiveProxies {
    pub fn new(host: Arc<dyn LiveHost>) -> Self {
        Self {
            host,
            staged: Default::default(),
            gates: Default::default(),
            turns: Default::default(),
            known: Default::default(),
        }
    }
    /// A start that nobody waits for any more is still undone when its service is free again.
    /// Whoever starts something of the copy waits for that here.
    async fn turn(&self, copy: &Copy<'_>) -> tokio::sync::OwnedMutexGuard<()> {
        let key = (copy.held.slug().to_owned(), copy.id);
        let turn = self.turns.lock().unwrap().entry(key).or_default().clone();
        turn.lock_owned().await
    }
    /// A connection for one change: what is found out over it holds for this engine only.
    async fn session(&self) -> Result<Arc<EngineSession>, ProxyError> {
        let session = self.host.engine().open_engine_session().await;
        let session = session.map_err(|e| ProxyError::Failed(e.to_string()))?;
        self.note(session.engine_ref(), Counters::NoAnswer);
        Ok(Arc::new(session))
    }
    /// What an engine said about counters. One good reading is enough to know that it has them.
    fn note(&self, engine: &EngineRef, counters: Counters) {
        let id = format!("{} {}", engine.addr, engine.daemon_id);
        let mut known = self.known.lock().unwrap();
        known.engine = Some(id.clone());
        match counters {
            Counters::None => known.mute = Some(id),
            Counters::Read if known.mute == known.engine => known.mute = None,
            _ => {}
        }
    }
}

impl ProxyProvider for LiveProxies {
    fn own_ip(&self) -> BoxFuture<'_, String> {
        self.host.own_ip()
    }
    fn probe(&self) -> &dyn ProbeHost {
        &*self.host
    }
    fn sweep_tests<'a>(&'a self, seen: &'a mut SeenTests) -> Operation<'a, bool> {
        Box::pin(async move {
            let tests = probe::sweep(self.probe(), seen).await;
            if tests == Ok(false) {
                return Ok(false);
            }
            let session = self.session().await?;
            let gates = copy::sweep_gates(&session, &mut *self.gates.lock().await).await;
            Ok(tests.and_then(|asked| gates.map(|()| asked))?)
        })
    }
    fn leftovers(&self) -> Operation<'_, Vec<(String, i64)>> {
        Box::pin(async move {
            let session = self.session().await?;
            let mut seen = self.staged.lock().await;
            Ok(copy::leftovers(&session, &mut seen).await?)
        })
    }
    fn clear<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, ()> {
        Box::pin(async move { copy::clear(&*self.session().await?, &copy).await })
    }
    /// Not before the body of an earner can be made.
    fn deploy<'a>(&'a self, _: Deploy<'a>) -> Operation<'a, (ProxyTestResult, String)> {
        let text = "A copy cannot be deployed by this version yet.";
        Box::pin(async move { Err(ProxyError::NotCreated(text.into())) })
    }
    fn start<'a>(&'a self, req: Start<'a>) -> Operation<'a, String> {
        Box::pin(async move {
            let turn = self.turn(&req.copy).await;
            let session = self.session().await?;
            // Reading the proof ends the connection, and a new one can only be checked then.
            if !session.engine_ref().is_verifiable() {
                let text =
                    "This Docker engine does not say which engine it is, so nothing was started.";
                return Err(ProxyError::Failed(text.into()));
            }
            copy::start(self.probe(), &session, &req, turn).await
        })
    }
    fn stop<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, bool> {
        Box::pin(async move { copy::stop(&*self.session().await?, &copy).await })
    }
    fn remove<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, ()> {
        Box::pin(async move { copy::remove(&*self.session().await?, &copy).await })
    }
    fn repair<'a>(&'a self, copy: Copy<'a>, down: bool, counted: Counted<'a>) -> Operation<'a, ()> {
        Box::pin(async move {
            let _turn = self.turn(&copy).await;
            copy::repair(&*self.session().await?, &copy, down, counted).await
        })
    }
    fn traffic<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, Traffic> {
        Box::pin(async move {
            let (session, slug) = (self.session().await?, copy.held.slug());
            let [_, name] = read::names(slug, copy.id);
            let Some(t) = read::named(&session, &name, slug, copy.id, true).await? else {
                return Ok(Traffic::default());
            };
            let (traffic, counters) = read::counted(&session, &t).await;
            self.note(session.engine_ref(), counters);
            Ok(traffic)
        })
    }
    fn no_counters(&self) -> bool {
        let known = self.known.lock().unwrap();
        known.mute.is_some() && known.mute == known.engine
    }
    fn test_proxy<'a>(
        &'a self,
        d: &'a Definition,
        own_ip: &'a str,
        clean: probe::Clean<'a>,
    ) -> Operation<'a, ProxyTestResult> {
        Box::pin(async move {
            let note = |engine: &EngineRef, counters| self.note(engine, counters);
            let tested = probe::run(self.probe(), d, own_ip, clean, &note).await;
            Ok(tested?)
        })
    }
    fn status(&self, counters: bool) -> Operation<'_, Vec<LiveCopy>> {
        Box::pin(async move {
            let until = Instant::now() + read::ALL;
            let session = self.session().await?;
            let all = read::all(self.probe(), session.clone(), counters, until).await?;
            let said = |what| all.iter().any(|c| c.counters == what);
            for what in [Counters::Read, Counters::None] {
                if said(what) {
                    self.note(session.engine_ref(), what);
                    break;
                }
            }
            Ok(all)
        })
    }
}

#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tunnel_tests;
