//! R37. Go app.go:419-441 and internal/runtime/lanfence.go:853-1260.
use crate::{
    docker::{
        DEADLINE_EXCEEDED, Docker, FENCE_NETWORK, LABEL_SERVICE, Summary, is_desktop_container,
        settled,
    },
    gated::{FENCE_GUARD, GatedStarts, HELD_CHANGE_BOUND, container_label, earner},
    lanfence::*,
    setaside::{FenceGuard, FenceLock},
};
use cashpilot_desktop_app::{
    BoxFuture, FenceStatus as AppStatus, FilteredNetwork, FirewallError, LanFence,
};
use cashpilot_desktop_native::i18n::ts;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior, timeout};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct Network {
    pub id: String,
    pub config: NetworkCreate,
    pub subnets: Vec<String>,
    pub in_use: bool,
}
impl Network {
    fn managed(&self) -> bool {
        self.config
            .labels
            .get(FENCE_LABEL)
            .is_some_and(|s| s == FENCE_LABEL_VALUE)
    }
    /// Only a network that carries our label and has an ID is ever filtered or used.
    fn check_ours(&self) -> Result<(), String> {
        if !self.managed() {
            let used = if self.in_use {
                "containers use it"
            } else {
                "a stopped stack may still need it"
            };
            return Err(format!(
                "{ERR_FENCE_CONFLICT}: a network named {FENCE_NETWORK} already exists, CashPilotClub did not create it, and {used}. It was left as it is. If you no longer need it, remove it so CashPilotClub can create its own"
            ));
        }
        if self.id.is_empty() {
            return Err(format!(
                "Docker did not say the ID of the {FENCE_NETWORK} network"
            ));
        }
        Ok(())
    }
    fn subnet(&self) -> Result<&str, String> {
        self.subnets
            .iter()
            .find(|s| {
                s.split_once('/').is_some_and(|(ip, bits)| {
                    ip.parse::<std::net::Ipv4Addr>().is_ok()
                        && bits.parse::<u8>().is_ok_and(|n| n <= 32)
                })
            })
            .map(String::as_str)
            .ok_or_else(|| format!("the {FENCE_NETWORK} network has no IPv4 subnet"))
    }
}

/// Network and helper operations on the same checked engine as GatedStarts.
/// network() inspects the exact name, preferring the managed label. Attached
/// containers must include non-Desktop containers, including stopped ones. A network
/// cannot be removed here: one without our label belongs to someone else, used or not.
pub trait FenceIo: Send + Sync {
    fn setting(&self) -> String;
    fn remembered(&self) -> bool;
    fn remember(&self, on: bool);
    fn podman(&self) -> BoxFuture<'_, bool>;
    fn network(&self) -> BoxFuture<'_, Result<Option<Network>, String>>;
    /// Create it and inspect it by the ID that Docker returned. A name that is taken (409) is
    /// an error, never a success: the network may be someone else's.
    fn create_network(&self, config: NetworkCreate) -> BoxFuture<'_, Result<Network, String>>;
    fn attached<'a>(&'a self, network: &'a str) -> BoxFuture<'a, Result<Vec<Summary>, String>>;
    fn disconnect_force<'a>(
        &'a self,
        network: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
    /// Attach the container `id` to the network with the ID `network`, and send that ID in the
    /// endpoint too (`EndpointConfig.NetworkID`): Docker keeps it for a stopped container,
    /// which then starts on that network or not at all.
    fn connect<'a>(&'a self, network: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Pull the pinned image if needed, run the one-shot helper for at most
    /// [`FENCE_HELPER_TIMEOUT`] and remove it by ID even on error. The pull is not part of that
    /// time: on a slow line it takes minutes. Return its stdout for parse_fence_result.
    fn helper(&self, spec: HelperSpec) -> BoxFuture<'_, Result<String, HelperError>>;
    fn lookup_egress(&self) -> BoxFuture<'_, String>;
    fn other_exits(&self) -> (Vec<String>, bool);
    /// The services the catalog marks fence-gated, deployed or not.
    fn gated_services(&self) -> Vec<String>;
    fn tunnel_entries(&self) -> BoxFuture<'_, Vec<String>>;
}

/// Why there is no answer of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperError {
    /// It can have run, so nobody knows what it left. `false`: the rules are as they were, as
    /// after a download that failed.
    pub ran: bool,
    pub why: String,
}

pub trait GuardJobs: Send + Sync {
    fn start_failed_starts(&self, cancel: CancellationToken) -> BoxFuture<'_, ()>;
    /// The check that the user is waiting for was not made, and why.
    fn not_checked(&self, why: &str);
}

/// Keep the retry independent: a busy deployment must never stall a fence pass. `due`: a check is
/// wanted now, because the user changed the setting.
///
/// What holds the direct containers back is not here. A recovery can have the fence for a minute,
/// and that must not wait for it.
pub async fn run_fence(
    fence: &dyn LanFence,
    jobs: Arc<dyn GuardJobs>,
    due: &Notify,
    cancel: CancellationToken,
) {
    let mut check = tokio::time::interval(FENCE_RECHECK);
    let mut guard = tokio::time::interval_at(Instant::now() + FENCE_GUARD, FENCE_GUARD);
    check.set_missed_tick_behavior(MissedTickBehavior::Skip);
    guard.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut retries = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=cancel.cancelled()=>break,
            _=due.notified()=>{
                if let Err(e)=fence.reconcile(cancel.clone()).await && !cancel.is_cancelled() {
                    jobs.not_checked(&e.to_string());
                }
            }
            _=check.tick()=>{let _=fence.reconcile(cancel.clone()).await;}
            _=guard.tick()=>{
                let _=fence.guard_fence_gated(cancel.clone()).await;
                let (jobs,cancel)=(jobs.clone(),cancel.clone());
                retries.spawn(async move{jobs.start_failed_starts(cancel).await});
            }
            _=retries.join_next(),if !retries.is_empty()=>{}
        }
    }
    // A retry cut off halfway could start an earner after the app said it stopped. Each one
    // was told to stop above; wait for it, but never hold up the exit for long.
    let _ = timeout(RETRY_STOP_BOUND, async {
        while retries.join_next().await.is_some() {}
    })
    .await;
}

/// How long a deploy, a start or a change of the setting waits for the fence.
pub const FENCE_WAIT: Duration = Duration::from_secs(120);
/// How long the guard waits for it. It comes again soon.
pub const FENCE_GUARD_WAIT: Duration = Duration::from_secs(60);

const RETRY_STOP_BOUND: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Cached {
    attempt: Option<Instant>,
    found: Option<Instant>,
    ip: String,
}

/// One list of the containers, with its number.
type Listed = (u64, Vec<FenceEarner>);

/// The newest list of the containers. A slow one read Docker before a later one did, so it must
/// not bring back a service that is gone since (Go `setOutsideFrom`).
#[derive(Default)]
struct Shown {
    /// How many lists began.
    begun: u64,
    /// Which of them `earners` is.
    of: u64,
    earners: Vec<FenceEarner>,
}

pub struct Reconciler<D: Docker> {
    pub gated: GatedStarts<D>,
    io: Arc<dyn FenceIo>,
    /// The same one as the recovery of deploys has ([`crate::setaside::FenceLocks`]).
    fence: Arc<FenceLock>,
    egress: Mutex<Cached>,
    shown: Mutex<Shown>,
    applied: Mutex<Option<hold::Applied>>,
}

impl<D: Docker> Reconciler<D> {
    pub fn new(gated: GatedStarts<D>, io: Arc<dyn FenceIo>, fence: Arc<FenceLock>) -> Self {
        Self {
            gated,
            io,
            fence,
            egress: Mutex::default(),
            shown: Mutex::default(),
            applied: Mutex::default(),
        }
    }
    /// The fence for one check or change. An error: nothing was changed.
    async fn alone(&self, limit: Duration) -> Result<FenceGuard<'_>, String> {
        // `cancellable` drops the whole check when the app closes.
        let never = CancellationToken::new();
        self.fence.lock(limit, &never).await?.ok_or_else(|| {
            "another check of the LAN fence is still running, so nothing was changed. Try again when it has finished".to_owned()
        })
    }
    fn chosen(&self) -> &'static str {
        fence_setting(&self.io.setting())
    }
    pub fn snapshot(&self) -> FenceStatus {
        let mut s = self.gated.status();
        s.setting = self.chosen().into();
        s
    }
    fn record(&self, state: &str, backend: String, error: String) {
        let mut s = self
            .gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        s.state = state.into();
        s.backend = backend;
        s.error = error;
        s.network_id.clear();
    }
    /// The filter holds the network `id`.
    fn record_applied(&self, id: &str, backend: String, error: String) {
        let mut s = self
            .gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        s.state = "applied".into();
        s.backend = backend;
        s.error = error;
        s.network_id = id.into();
    }
    fn append(&self, err: Result<(), String>) {
        if let Err(e) = err {
            let mut s = self
                .gated
                .status
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !s.error.is_empty() {
                s.error.push(' ')
            }
            s.error.push_str(&e)
        }
    }
    async fn list(&self) -> Result<Vec<Summary>, String> {
        self.gated
            .docker
            .list_desktop(false)
            .await
            .map_err(|e| e.to_string())
    }
    /// The containers, and the number of this list for [`Self::show`].
    async fn earners(&self) -> Result<Listed, String> {
        let number = {
            let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
            shown.begun += 1;
            shown.begun
        };
        let earners = self.list().await?.iter().map(earner).collect();
        Ok((number, earners))
    }
    /// Show what is behind the fence and what is outside, by the newest list. `mode` is what a
    /// check decided. `None`: it stays, and before the first check nothing is shown yet.
    fn show(&self, mode: Option<&str>, (number, earners): Listed) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if number >= shown.of {
            (shown.of, shown.earners) = (number, earners);
        }
        let mut status = self
            .gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mode = mode.map_or_else(|| status.mode.clone(), str::to_owned);
        if !mode.is_empty() {
            set_outside(&mut status, &mode, &shown.earners);
        }
    }
    async fn ensure(&self) -> Result<Network, String> {
        let net = match self.io.network().await? {
            Some(n) => n,
            None => match self.io.create_network(fence_network_options()).await {
                Ok(n) => n,
                // Someone may have taken the name since the look: ask again whose it is.
                Err(e) => self.io.network().await?.ok_or(e)?,
            },
        };
        net.check_ours()?;
        check_fence_network(&net.config.driver, &net.config.options)?;
        Ok(net)
    }

    async fn own(&self) -> String {
        let now = Instant::now();
        {
            let cached = self.egress.lock().unwrap_or_else(PoisonError::into_inner);
            let ip = &cached.ip;
            let at = cached.attempt;
            let ttl = if ip.is_empty() { 300 } else { 3600 };
            if at.is_some_and(|t| now.duration_since(t) < Duration::from_secs(ttl)) {
                return ip.clone();
            }
        }
        let found = timeout(Duration::from_secs(6), self.io.lookup_egress())
            .await
            .unwrap_or_default();
        let mut cached = self.egress.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(ip) = public_ip(&found).parse::<std::net::Ipv4Addr>() {
            cached.found = Some(now);
            cached.ip = ip.to_string()
        }
        cached.attempt = Some(now);
        cached.ip.clone()
    }

    /// The filter may not hold the network any more from here on. A round that ends well says
    /// so again with [`Self::record_applied`].
    fn forget_filtered(&self) {
        self.gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .network_id
            .clear();
    }

    async fn table(&self, net: &Network, filtered: bool) -> Result<FenceResult, String> {
        let subnet = net.subnet()?;
        let mut exits = FenceExits {
            own: self.own().await,
            ..Default::default()
        };
        if filtered {
            let (ips, complete) = self.io.other_exits();
            exits.complete = complete;
            exits.others = other_exits(&ips, &exits.own);
            exits.tunnels = self.io.tunnel_entries().await;
        }
        let spec = fence_helper_spec("apply", subnet, &exits, filtered);
        self.forget_filtered();
        self.helped(spec, &net.id, filtered).await
    }

    fn gated(&self, c: &Summary) -> bool {
        is_gated(&c.labels, |s| (self.gated.gated_slug)(s))
    }

    /// Whether a stopped earner has to be attached again before it can start on the network
    /// `net`: it points to another one, or it is fence-gated and Docker shows no ID for it.
    fn needs_reattach(&self, c: &Summary, net: &str) -> bool {
        let e = earner(c);
        let no_id = || e.networks.get(FENCE_NETWORK).is_some_and(String::is_empty);
        !e.running && (stale_endpoint(&e, net) || self.gated(c) && !is_live(&c.state) && no_id())
    }

    /// Move stopped earners off a fence network that is gone. One that Docker could not start
    /// for that reason is started again, but never a fence-gated one: only
    /// [`GatedStarts::start_gated`] starts those, after its own checks. A tunnel is not an
    /// earner on the direct route, any other one is.
    async fn reattach(&self, net: &str) {
        for c in self.list().await.unwrap_or_default() {
            if !self.needs_reattach(&c, net) {
                continue;
            }
            let e = earner(&c);
            let Ok((held, _guard)) = self.gated.slugs.try_lock(&e.slug) else {
                continue;
            };
            let _ = timeout(HELD_CHANGE_BOUND, async {
                let summary = self.list().await.ok()?.into_iter().find(|c| c.id == e.id)?;
                let fresh = earner(&summary);
                if fresh.slug != e.slug || !self.needs_reattach(&summary, net) {
                    return None;
                }
                let err = self
                    .gated
                    .docker
                    .inspect(&e.id)
                    .await
                    .map(|x| x.state_error)
                    .unwrap_or_default();
                // Docker finds the entry of a stopped container by the name of the network, so
                // the new one takes away that of one that is gone, or that has no ID. Another
                // network of this name that still exists is left by its own ID.
                if let Some(old) = fresh.networks.get(FENCE_NETWORK)
                    && !old.is_empty()
                    && old != net
                {
                    let _ = self.io.disconnect_force(old, &e.id).await;
                }
                let _ = self.io.disconnect_force(net, &e.id).await;
                self.io.connect(net, &e.id).await.ok()?;
                let docker = &self.gated.docker;
                if !self.gated(&summary)
                    && err.contains("network")
                    && err.contains("not found")
                    && let Ok(settled) = settled(docker, &self.gated.settling, &held, &e.id).await
                    && (fresh.tunnel || docker.direct_start_allowed(&fresh.slug, None).is_ok())
                {
                    let _ = docker.start(settled, None).await;
                }
                Some(())
            })
            .await;
        }
    }

    /// Filter our network. Returns its ID.
    async fn apply(&self) -> Result<FilteredNetwork, String> {
        let result = async {
            let net = self.ensure().await?;
            if self.gated.status().network_id != net.id {
                self.forget_filtered();
            }
            let result = self.table(&net, true).await?;
            if result.ok {
                self.reattach(&net.id).await
            }
            Ok::<_, String>((net.id, result))
        }
        .await;
        let (backend, error) = match result {
            Ok((id, r)) if r.ok => {
                self.record_applied(&id, r.backend, r.error);
                return Ok(FilteredNetwork::applied(id));
            }
            Ok((_, r)) => {
                let msg = ts(
                    "go.runtime.fence.applyFailedBackend",
                    &[("backend", &r.backend), ("error", &r.error)],
                );
                (r.backend, msg)
            }
            Err(e) if e.starts_with(ERR_FENCE_CONFLICT) => (String::new(), e),
            Err(e) => (
                String::new(),
                format!("{}: {e}.", ts("go.runtime.fence.applyFailed", &[])),
            ),
        };
        self.record("failed", backend, error.clone());
        Err(error)
    }

    /// `filtered` is the ID of the network the filter holds, when it holds one.
    fn must_stop(&self, c: &Summary, filtered: Option<&str>) -> bool {
        self.gated(c)
            && is_live(&c.state)
            && !filtered.is_some_and(|id| behind_filter(&earner(c), id))
    }

    /// Apply the filter and stop every fence-gated earner it does not hold: all of them when
    /// it could not be applied, since the table may be gone. The other earners are stopped then
    /// too, unless the rules are proven to be in place, and come back once they are.
    async fn enforce(&self) -> Result<FilteredNetwork, String> {
        let applied = self.apply().await;
        self.append(
            self.stop_gated(applied.as_ref().ok().map(FilteredNetwork::id))
                .await,
        );
        match &applied {
            Ok(net) => self.append(self.release(Some(net.id())).await),
            Err(_) => self.hold().await,
        }
        applied
    }

    async fn stop_gated(&self, filtered: Option<&str>) -> Result<(), String> {
        let items = self
            .list()
            .await
            .map_err(|e| format!("could not list the fence-gated earners: {e}"))?;
        let mut failed = vec![];
        for c in items.iter().filter(|c| self.must_stop(c, filtered)) {
            let service = c.labels.get(LABEL_SERVICE);
            let slug = service.cloned().unwrap_or_default();
            let stop = async {
                let (_held, _guard) = self.gated.slugs.try_lock(slug).map_err(|e| e.to_string())?;
                if self.list().await?.iter().any(|x| {
                    x.id == c.id
                        && x.labels.get(LABEL_SERVICE) == service
                        && self.must_stop(x, filtered)
                }) {
                    self.io.stop(&c.id).await?;
                }
                Ok::<_, String>(())
            };
            if !matches!(timeout(HELD_CHANGE_BOUND, stop).await, Ok(Ok(()))) {
                failed.push(container_label(c))
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ts(
                "go.runtime.fence.stopGatedFailed",
                &[("names", &failed.join(", "))],
            ))
        }
    }

    /// Drop the filter, only while nothing fence-gated can run without it. Every gated
    /// service is held from the check to the end of the change, so the app cannot create or
    /// start one meanwhile, and a deploy that has not made its container yet keeps the filter.
    /// Docker must not start one by itself either, after a reboot for example, so each one
    /// must be known to have no restart policy.
    async fn reduce(&self, net: &Network) -> Result<(), String> {
        net.check_ours().map_err(kept)?;
        let slug = |c: &Summary| c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
        let mut slugs: BTreeSet<String> = self.io.gated_services().into_iter().collect();
        let before = self.list().await.map_err(kept)?;
        slugs.extend(before.iter().filter(|c| self.gated(c)).map(slug));
        let (mut held, mut busy) = (BTreeMap::new(), BTreeSet::new());
        for s in slugs {
            match self.gated.slugs.try_lock(&s) {
                Ok(hold) => {
                    held.insert(s, hold);
                }
                Err(_) => {
                    busy.insert(s);
                }
            }
        }
        let attached = self.io.attached(&net.id).await.map_err(kept)?;
        if let Some(c) = attached.iter().find(|c| !is_desktop_container(&c.labels)) {
            let name = container_label(c);
            let name = if name.is_empty() { &c.id } else { &name };
            return Err(kept(ts("go.runtime.other.notDesktops", &[("name", name)])));
        }
        let now = self.list().await.map_err(kept)?;
        busy.extend(
            now.iter()
                .chain(&attached)
                .filter(|c| self.gated(c))
                .filter(|c| is_live(&c.state) || !held.contains_key(&slug(c)))
                .map(container_label),
        );
        if !busy.is_empty() {
            let names = busy.into_iter().collect::<Vec<_>>().join(", ");
            return Err(kept(ts(
                "go.runtime.fence.stopGatedFailed",
                &[("names", &names)],
            )));
        }
        let mut restarts = BTreeSet::new();
        for c in now.iter().chain(&attached).filter(|c| self.gated(c)) {
            let found = timeout(HELD_CHANGE_BOUND, self.gated.docker.inspect(&c.id)).await;
            let why = match found {
                Ok(Ok(got)) => match got.restart_policy.as_deref() {
                    Some("no" | "") => continue,
                    Some(policy) => policy.to_owned(),
                    None => "?".to_owned(),
                },
                Ok(Err(e)) => e.to_string(),
                Err(_) => DEADLINE_EXCEEDED.to_owned(),
            };
            restarts.insert(format!("{} ({why})", container_label(c)));
        }
        if !restarts.is_empty() {
            let names = restarts.into_iter().collect::<Vec<_>>().join(", ");
            return Err(kept(ts(
                "go.runtime.fence.restartPolicyFailed",
                &[("names", &names)],
            )));
        }
        let r = self.table(net, false).await?;
        self.record(if r.ok { "reduced" } else { "failed" }, r.backend, r.error);
        Ok(())
    }

    async fn mode(&self, setting: &str) -> Result<(&'static str, Option<Network>, Listed), String> {
        let (number, earners) = self.earners().await?;
        let net = self.io.network().await?;
        let managed = net.as_ref().filter(|n| n.managed());
        let was_on = self.io.remembered();
        let mode = if setting != "off" && self.io.podman().await {
            FENCE_MODE_UNSUPPORTED
        } else {
            resolve_fence_mode(
                setting,
                managed.is_some(),
                bound_to_removed(net.is_some(), &earners),
                was_on,
                &earners,
            )
        };
        if matches!(mode, "on" | "off") && (mode == "on") != was_on {
            self.io.remember(mode == "on")
        }

        Ok((mode, net.filter(Network::managed), (number, earners)))
    }

    /// Go lanfence.go:1049-1078. A new sidecar needs its exception
    /// applied again once Docker has assigned its network address.
    pub async fn network_for_deploy(&self, gated: bool) -> Result<Option<FilteredNetwork>, String> {
        let _guard = self.alone(FENCE_WAIT).await?;
        let setting = self.chosen();
        let (mode, _, _) = self
            .mode(setting)
            .await
            .map_err(|e| format!("{}: {e}", ts("go.runtime.fence.checkFailed", &[])))?;
        self.gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mode = mode.into();
        if mode == FENCE_MODE_UNSUPPORTED && setting == "on" {
            return Err(ts(
                "go.runtime.fence.podmanOn",
                &[("reason", &ts("go.runtime.fence.podmanUnsupported", &[]))],
            ));
        }
        if mode != FENCE_MODE_ON {
            return Ok(None);
        }
        let net = self.enforce().await.map_err(|e| {
            let key = if gated {
                "go.runtime.fence.gatedHint"
            } else {
                "go.runtime.fence.offHint"
            };
            ts(
                "go.runtime.fence.applyFailedUntouched",
                &[("error", &e), ("hint", &ts(key, &[]))],
            )
        })?;
        Ok(Some(net))
    }

    async fn pass(&self) -> Result<(), String> {
        let setting = self.chosen();
        let (mode, managed, mut earners) = self.mode(setting).await?;
        let mut pin = self.gated.pin_gated_restart().await;
        let mut start = Ok(());
        if mode == FENCE_MODE_ON {
            if let Ok(net) = self.enforce().await {
                start = self.gated.start_gated(&net).await
            }
            if let Ok(fresh) = self.earners().await {
                earners = fresh
            }
        } else {
            let stop = self.stop_gated(None).await;
            match (mode, managed.as_ref()) {
                (FENCE_MODE_OFF, Some(net)) => match stop.and_then(|()| pin_failure(&mut pin)) {
                    Err(e) => {
                        let mut s = self
                            .gated
                            .status
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        s.state = "failed".into();
                        s.network_id.clear();
                        s.error = kept(e);
                    }
                    Ok(()) => match self.reduce(net).await {
                        Ok(()) => self.append(self.release(None).await),
                        Err(e) => self.record("failed", String::new(), e),
                    },
                },
                _ => {
                    if mode == FENCE_MODE_UNSUPPORTED {
                        self.record(
                            "unsupported",
                            String::new(),
                            format!("{}.", ts("go.runtime.fence.podmanUnsupported", &[])),
                        )
                    } else {
                        self.record("n/a", String::new(), String::new())
                    }
                    self.append(stop);
                    self.append(self.release(None).await);
                }
            }
        }
        self.append(pin);
        self.append(start);
        self.gated.refresh_waiting().await;
        if self.chosen() == setting {
            self.show(Some(mode), earners)
        }
        Ok(())
    }
    /// One check. An error: the fence was not free for `limit`, and nothing was looked at.
    pub async fn check(&self, limit: Duration) -> Result<(), String> {
        let _lock = self.alone(limit).await?;
        if let Err(e) = self.pass().await {
            let mut s = self
                .gated
                .status
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            s.state = "failed".into();
            s.network_id.clear();
            s.error = e;
        }
        Ok(())
    }
}

/// Takes the error of the restart policy step, so that it is reported once.
fn pin_failure(pin: &mut Result<(), String>) -> Result<(), String> {
    std::mem::replace(pin, Ok(()))
}

fn kept(error: String) -> String {
    ts("go.runtime.fence.kept", &[("error", &error)])
}

impl From<FenceStatus> for AppStatus {
    fn from(s: FenceStatus) -> Self {
        Self {
            mode: s.mode,
            setting: s.setting,
            state: s.state,
            backend: s.backend,
            error: s.error,
            outside: s.outside.unwrap_or_default(),
            inside: s.inside.unwrap_or_default(),
            outside_stopped: s.outside_stopped.unwrap_or_default(),
            waiting: s.waiting.unwrap_or_default(),
            network_id: s.network_id,
        }
    }
}

fn cancellable<'a, T: Send + 'a>(
    cancel: CancellationToken,
    work: impl Future<Output = Result<T, FirewallError>> + Send + 'a,
) -> BoxFuture<'a, Result<T, FirewallError>> {
    Box::pin(async move {
        tokio::select! {biased; _=cancel.cancelled()=>Err(FirewallError::Cancelled),r=work=>r}
    })
}

impl<D: Docker> LanFence for Reconciler<D> {
    fn mark_stopped(&self, name: &str, stopped: bool) -> Result<bool, FirewallError> {
        if !stopped {
            self.gated.started_by_user(name);
        }
        self.gated
            .stopped
            .mark(name, stopped)
            .map_err(FirewallError::Failed)
    }
    fn clear_again(&self, name: &str) -> Result<bool, FirewallError> {
        let Some(done) = self.gated.stopped.clear_again(name) else {
            return Ok(false);
        };
        self.gated.started_by_user(name);
        done.map_err(FirewallError::Failed)
    }
    fn status(&self, _: CancellationToken) -> BoxFuture<'_, AppStatus> {
        Box::pin(async { self.snapshot().into() })
    }
    fn recount(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<AppStatus, FirewallError>> {
        cancellable(cancel, async {
            let now = self.earners().await.map_err(FirewallError::Failed)?;
            self.show(None, now);
            Ok(self.snapshot().into())
        })
    }
    fn reconcile(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<AppStatus, FirewallError>> {
        cancellable(cancel, async {
            // The state of an older check is no answer: a deploy would go by it.
            self.check(FENCE_WAIT)
                .await
                .map_err(FirewallError::Failed)?;
            Ok(self.snapshot().into())
        })
    }
    fn enable(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<AppStatus, FirewallError>> {
        cancellable(cancel, async {
            let _lock = self
                .alone(FENCE_WAIT)
                .await
                .map_err(FirewallError::Failed)?;
            if self.chosen() == "off" {
                return Err(FirewallError::Failed(ts(
                    "go.runtime.fence.offInSettings",
                    &[],
                )));
            }
            if self.io.podman().await {
                return Err(FirewallError::Unsupported(format!(
                    "{}.",
                    ts("go.runtime.fence.podmanUnsupported", &[])
                )));
            }
            self.enforce().await.map_err(FirewallError::Failed)?;
            if !self.io.remembered() {
                self.io.remember(true)
            }
            let earners = self.earners().await.map_err(FirewallError::Failed)?;
            self.show(Some(FENCE_MODE_ON), earners);
            Ok(self.snapshot().into())
        })
    }
    fn network_for_deploy(
        &self,
        gated: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<FilteredNetwork>, FirewallError>> {
        cancellable(cancel, async move {
            let net = Reconciler::network_for_deploy(self, gated).await;
            net.map_err(FirewallError::Failed)
        })
    }
    fn guard_fence_gated(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(), FirewallError>> {
        cancellable(cancel, async {
            if self.gated.guard().await || self.wants_hold().await {
                let checked = self.check(FENCE_GUARD_WAIT).await;
                checked.map_err(FirewallError::Failed)?;
            }
            Ok(())
        })
    }
    fn known_egress_ip(&self) -> Option<String> {
        let cached = self.egress.lock().unwrap_or_else(PoisonError::into_inner);
        cached
            .found
            .is_some_and(|t| t.elapsed() <= Duration::from_secs(7200))
            .then(|| cached.ip.clone())
    }
    fn still_filters(&self, net: &FilteredNetwork) -> bool {
        let s = self
            .gated
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        s.state == "applied" && !s.network_id.is_empty() && s.network_id == net.id()
    }
}
mod hold;
#[cfg(test)]
mod tests;
