//! What the user can do with proxies and with the copies that run through them.
//! Only serializable views cross the binding boundary.
use crate::{
    db::{self, MISSING, Mark},
    import::{Paste, ProxyImportResult},
    ledger::*,
    policy::*,
    probe::{self, SeenTests},
    scrub::scrub_all,
    tick::stopped,
};
use cashpilot_desktop_app::{
    BoxFuture, ContainerError, DesktopApp, HeldSlug, SlugLocker, SlugReleaseGuard,
};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_services::{
    DesktopCatalogProvider, ServiceManager, ServiceRecord,
    catalog_ops::get_custom_definition,
    custom_as_service,
    deploy_rules::is_retired_status,
    lifecycle::{get_deployment, list_deployments, record_runtime_event},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;

pub type Values = BTreeMap<String, String>;
pub type Scorer = dyn Fn(&[String]) -> BTreeMap<String, Score> + Send + Sync;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxiesState {
    pub proxies: Vec<View>,
    pub candidates: Vec<ProxyCandidate>,
    pub tunnel_image: String,
    pub tunnel_image_error: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTestResult {
    pub exit_ip: String,
    pub country: String,
    pub ms: i64,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxiedResult {
    pub exit_ip: String,
    pub country: String,
    pub warning: String,
}

#[derive(Clone, Default)]
pub struct LiveCopy {
    pub id: i64,
    pub slug: String,
    pub status: String,
    pub tunnel_status: String,
    pub tripped: bool,
    pub app_starts: bool,
    pub traffic: Traffic,
}

impl LiveCopy {
    /// Whether both parts of the pair run.
    pub(crate) fn runs(&self) -> bool {
        self.status == "running" && self.tunnel_status == "running"
    }
}

/// Every text can carry the login of any proxy until it is scrubbed.
pub enum ProxyError {
    Tripped(String),
    Missing(String),
    /// Refused before the engine was asked to create anything of the copy, so nothing of
    /// this attempt exists or can still appear. Only a deploy answers it.
    NotCreated(String),
    /// Anything else. The copy may exist.
    Failed(String),
}
impl std::fmt::Debug for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tripped(_) => "Tripped(..)",
            Self::Missing(_) => "Missing(..)",
            Self::NotCreated(_) => "NotCreated(..)",
            Self::Failed(_) => "Failed(..)",
        })
    }
}
impl ProxyError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Tripped(x) | Self::Missing(x) | Self::NotCreated(x) | Self::Failed(x) => x,
        }
    }
}

pub struct Copy<'a> {
    pub held: &'a HeldSlug,
    pub id: i64,
    pub stop_timeout_secs: u32,
}

pub struct Start<'a> {
    pub copy: Copy<'a>,
    pub definition: &'a Definition,
    pub own_ip: &'a str,
    pub unless_tripped: bool,
}
pub struct Deploy<'a> {
    pub start: Start<'a>,
    pub service: &'a ServiceRecord,
    pub credentials: &'a Values,
    pub acknowledged: &'a [String],
}
pub type Operation<'a, T> = BoxFuture<'a, Result<T, ProxyError>>;

/// The boundary to the container runtime. Implementations use the checked
/// engine session and must clean up throwaway sidecars on cancellation.
/// What a call found out (the engine, a container's ID, labels, networks, fence or trip) holds
/// only for that connection and container: after a reconnect it is read again before acting.
pub trait ProxyProvider: Send + Sync {
    /// This machine's public IP, or nothing when it was asked for and is not known.
    fn own_ip(&self) -> BoxFuture<'_, String>;
    /// The same checked engine and isolation controller used for copies.
    fn probe(&self) -> &dyn probe::ProbeHost;
    /// A text of the engine goes through `clean` before it is shortened.
    fn test_proxy<'a>(
        &'a self,
        definition: &'a Definition,
        own_ip: &'a str,
        clean: probe::Clean<'a>,
    ) -> Operation<'a, ProxyTestResult> {
        Box::pin(async move {
            probe::run(self.probe(), definition, own_ip, clean)
                .await
                .map_err(ProxyError::Failed)
        })
    }
    /// Remove the tunnels that tests of an app that is gone left behind ([`probe::sweep`]).
    /// False when the engine could not be asked for them.
    fn sweep_tests<'a>(&'a self, seen: &'a mut SeenTests) -> Operation<'a, bool> {
        Box::pin(async move {
            probe::sweep(self.probe(), seen)
                .await
                .map_err(ProxyError::Failed)
        })
    }
    /// The exit, and the ID of the tunnel that has it, as `Traffic::tunnel_id` names it.
    fn deploy<'a>(&'a self, req: Deploy<'a>) -> Operation<'a, (ProxyTestResult, String)>;
    /// The ID of the tunnel that was started.
    fn start<'a>(&'a self, req: Start<'a>) -> Operation<'a, String>;
    /// Whether it ran. Asked for several services at once, and none may wait for another.
    fn stop<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, bool>;
    fn remove<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, ()>;
    /// With counters for the minute pass, without for the under-lock recheck.
    fn status(&self, counters: bool) -> Operation<'_, Vec<LiveCopy>>;
}

pub struct ProxyBindings {
    pub(crate) app: Arc<DesktopApp>,
    pub(crate) catalog: Arc<DesktopCatalogProvider>,
    pub(crate) slugs: SlugLocker,
    /// The app's own passes and the changes that wait for a service take turns.
    pub(crate) turns: Turns,
    /// When the passes last got to a copy to stop or to start it, by proxy and slug.
    pub(crate) tries: Mutex<BTreeMap<(Try, i64, String), tokio::time::Instant>>,
    /// The copies that were started since the last pass asked for its listing, which can
    /// still show them as down, and that nobody stopped again. Changed under the service.
    pub(crate) started: Mutex<BTreeSet<(i64, String)>>,
    pub(crate) provider: Option<Arc<dyn ProxyProvider>>,
    /// The last listing, with what was known of each tunnel when it was asked for.
    pub(crate) last: Mutex<Vec<(LiveCopy, Option<Tunnel>)>>,
    /// The last try to get one failed, so what was confirmed as stopped may run again.
    pub(crate) unlisted: AtomicBool,
    /// The copies of each capped proxy that are not confirmed as stopped, with why the last
    /// try failed, or nothing while none has ended. A proxy that is not here was not
    /// compared with a listing since its cap was reached or this app started.
    pub(crate) unstopped: Mutex<BTreeMap<i64, BTreeMap<String, String>>>,
    /// The proxies whose cap was reached and that nobody was told of yet. A pass can be cut
    /// off before it gets there.
    pub(crate) untold: Mutex<BTreeSet<i64>>,
    /// The proxies whose use the last pass could not save, which is said once.
    pub(crate) uncounted: Mutex<BTreeSet<i64>>,
    /// The copies that it stopped for that, answered or not, until something replaces them.
    pub(crate) cut: Mutex<BTreeSet<(i64, String)>>,
    /// The pairs that ran when their cap stopped them and whose mark could not be written,
    /// by proxy and slug, with until when a stop without an answer can take effect. Each
    /// pass, each reset and the next change of the copy writes them first. Lost only when the app ends before
    /// the store can be written again.
    pub(crate) owed: Mutex<BTreeMap<(i64, String), Option<i64>>>,
    pub(crate) ticking: tokio::sync::Mutex<()>,
    /// What tests let another thread do at a point of a cap stop, the so many-th time.
    #[cfg(test)]
    pub(crate) seams: Mutex<BTreeMap<&'static str, (usize, Seam)>>,
    pub exit_scorer: Option<Arc<Scorer>>,
    pub now: fn() -> i64,
}

pub(crate) fn clipped(s: &str, bytes: usize) -> String {
    s[..s.floor_char_boundary(bytes.min(s.len()))].into()
}
/// Why a copy was stopped of a proxy with a data limit whose use cannot be saved.
const UNSAVED: &str = "its data use could not be saved";
/// The connections of all proxies with ID and revision, or why they are not all known.
pub(crate) type Logins = Result<Vec<(i64, u64, Definition)>, String>;
/// Saved back and forth a connection is the same again, but its revision is not.
fn same_logins(a: &[(i64, u64, Definition)], b: &[(i64, u64, Definition)]) -> bool {
    let mut both = a.iter().zip(b);
    let same = both.all(|(a, b)| (a.0, a.1) == (b.0, b.1) && a.2.same_connection(&b.2));
    same && a.len() == b.len()
}
pub(crate) fn uncapped(s: &State) -> Result<(), String> {
    if s.capped_at.is_empty() {
        Ok(())
    } else if s.cap_reason.is_empty() {
        Err(ts("go.services.proxy.capReached", &[]))
    } else {
        Err(s.cap_reason.clone())
    }
}

/// How long a change of a service waits for the one before it: as long as a deploy lasts.
const HOLD: Duration = Duration::from_secs(240);
/// What the app may take for a service on its own, on top of its earner's stop timeout, and
/// what a change by its owner waits at least on top of that. The longest of the app's own
/// is a stop at the cap: `STATUS`, `STOP_ROOM` and that timeout.
const AUTO_ROOM: u64 = 120;
const HOLD_ROOM: u64 = 180;
/// How long the app may have had a service on its own and still begin something while a
/// change waits. This and the longest that can begin then, `AUTO_ROOM`, stay below
/// `HOLD_ROOM`, so that whoever waits gets the service in time.
pub(crate) const TURN: Duration = Duration::from_secs(45);
/// The same for a stop that looks first: `STATUS` and `STOP_ROOM` are more than `AUTO_ROOM`.
pub(crate) const TURN_TO_LOOK: Duration = Duration::from_secs(15);
/// How long starting the copies again may keep the one who lifted a cap.
const RELEASE: u64 = 240;
/// How long the pass after a change may keep its caller.
const REFRESH: Duration = Duration::from_secs(120);
const STATUS: Duration = Duration::from_secs(60);
/// What stopping or removing a pair may take on top of its earner's own stop timeout.
const STOP_ROOM: u64 = 90;
const NO_ANSWER: &str = "Docker did not answer in time, so the result is not confirmed.";
const NOT_CREATED: &str = "The copy could not be deployed, and nothing of it was created. Test the proxy, then try again.";
const NOT_DEPLOYED: &str = "The copy could not be deployed. The answer is not shown, because it can hold settings of the service. Test the proxy, then try again.";
/// The answer for a copy that Docker started without the app being able to record it.
fn not_saved(e: String) -> String {
    format!(
        "The copy was started, but this could not be saved: {e}. Start it again once it can be saved, or the app goes by what it knew before."
    )
}

/// An operation of the provider that ends in time, or is not confirmed.
async fn answered<T>(limit: Duration, op: Operation<'_, T>) -> Result<T, ProxyError> {
    timeout(limit, op)
        .await
        .unwrap_or_else(|_| Err(ProxyError::Failed(NO_ANSWER.into())))
}

pub(crate) async fn bounded<T>(
    seconds: u64,
    f: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    timeout(Duration::from_secs(seconds), f)
        .await
        .map_err(|_| "context deadline exceeded".to_string())?
}

pub(crate) fn stop_limit(copy: &Copy<'_>) -> Duration {
    Duration::from_secs(u64::from(copy.stop_timeout_secs) + STOP_ROOM)
}

/// What a pass does with a copy. A start says nothing about whose cap stop is next.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Try {
    Stop,
    Start,
}

/// Whose turn a service is.
#[derive(Default)]
pub(crate) struct Turn {
    /// How many changes wait for it.
    pub waiting: usize,
    /// How long the app has had it for what it does on its own, since a change last had it.
    pub used: Duration,
}
pub(crate) type Turns = Mutex<BTreeMap<String, Turn>>;

/// One change that waits for a service, until its wait ends in whatever way.
struct Waiting<'a>(&'a Turns, &'a str);
impl<'a> Waiting<'a> {
    fn new(all: &'a Turns, slug: &'a str) -> Self {
        all.lock().unwrap().entry(slug.into()).or_default().waiting += 1;
        Self(all, slug)
    }
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(turn) = self.0.lock().unwrap().get_mut(self.1) {
            turn.waiting -= 1;
        }
    }
}

#[cfg(test)]
pub(crate) type Seam = Box<dyn FnOnce(&ProxyBindings) + Send>;
pub(crate) type Held<'a> = (HeldSlug, Hold<'a>);
/// A service that somebody has. What the app has on its own counts as its time, in the same
/// step in which the service is free again, however the hold ends.
pub(crate) struct Hold<'a> {
    turns: &'a Turns,
    slug: String,
    /// Since when the app has it on its own.
    since: Option<tokio::time::Instant>,
    guard: Option<SlugReleaseGuard>,
}
impl Hold<'_> {
    /// Free again without a use, which is no part of the app's turn.
    pub fn give_back(mut self) {
        self.since = None
    }
}
impl Drop for Hold<'_> {
    fn drop(&mut self) {
        let Some(since) = self.since else { return };
        let mut turns = self.turns.lock().unwrap();
        turns.entry(self.slug.clone()).or_default().used += since.elapsed();
        drop(self.guard.take());
    }
}

impl ProxyBindings {
    pub fn new(
        app: Arc<DesktopApp>,
        services: &ServiceManager,
        provider: Option<Arc<dyn ProxyProvider>>,
    ) -> Self {
        Self {
            app,
            catalog: services.catalog_provider(),
            slugs: services.locker().clone(),
            turns: Mutex::default(),
            tries: Mutex::default(),
            started: Mutex::default(),
            provider,
            last: Mutex::default(),
            unlisted: AtomicBool::default(),
            unstopped: Mutex::default(),
            untold: Mutex::default(),
            uncounted: Mutex::default(),
            cut: Mutex::default(),
            owed: Mutex::default(),
            ticking: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            seams: Mutex::default(),
            exit_scorer: None,
            now: || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64
            },
        }
    }

    pub(crate) fn docker(&self) -> Result<&dyn ProxyProvider, String> {
        self.provider
            .as_deref()
            .ok_or_else(|| ts("go.services.proxy.needsDocker", &[]))
    }
    pub(crate) async fn own_ip(&self, p: &dyn ProxyProvider) -> String {
        timeout(Duration::from_secs(6), p.own_ip())
            .await
            .unwrap_or_default()
    }
    pub(crate) async fn hold(&self, slug: &str) -> Result<Held<'_>, String> {
        self.wait_for(slug, false).await
    }
    /// Wait for the service. `app` is for what the app then does on its own.
    pub(crate) async fn wait_for(&self, slug: &str, app: bool) -> Result<Held<'_>, String> {
        let room = Duration::from_secs(u64::from(self.stop_timeout(slug)) + HOLD_ROOM);
        let end = tokio::time::Instant::now() + HOLD.max(room);
        let _waiting = Waiting::new(&self.turns, slug);
        loop {
            match self.take(slug, app) {
                Ok(v) => return Ok(v),
                Err(ContainerError::Busy(_)) if tokio::time::Instant::now() < end => {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    fn take(&self, slug: &str, app: bool) -> Result<Held<'_>, ContainerError> {
        self.take_in(&mut self.turns.lock().unwrap(), slug, app)
    }
    fn take_in(
        &self,
        turns: &mut BTreeMap<String, Turn>,
        slug: &str,
        app: bool,
    ) -> Result<Held<'_>, ContainerError> {
        let (held, guard) = self.slugs.try_lock(slug)?;
        if !app {
            turns.entry(slug.into()).or_default().used = Duration::ZERO;
        }
        let hold = Hold {
            turns: &self.turns,
            slug: slug.into(),
            since: app.then(tokio::time::Instant::now),
            guard: Some(guard),
        };
        Ok((held, hold))
    }
    /// The service for something that a pass does on its own, if nobody has it.
    /// A pass can follow the one before it at once, and would win against a change that
    /// waits every time. So once the app has had the service for `turn` in all, such a
    /// change goes first. After it the app has a whole turn again although the next one
    /// waits, so that a row of them keeps no cap from being held.
    pub(crate) fn try_hold(&self, slug: &str, turn: Duration) -> Option<Held<'_>> {
        let mut turns = self.turns.lock().unwrap();
        let over = |t: &Turn| t.waiting > 0 && t.used >= turn;
        if turns.get(slug).is_some_and(over) {
            return None;
        }
        self.take_in(&mut turns, slug, true).ok()
    }
    /// A pass got to a copy to stop or to start it, which then comes last when the next pass
    /// does so.
    pub(crate) fn has_tried(&self, what: Try, id: i64, slug: &str) {
        let now = tokio::time::Instant::now();
        let mut tries = self.tries.lock().unwrap();
        tries.insert((what, id, slug.into()), now);
    }
    /// When a pass last got to a copy to do this. The one that waits longest is first, or
    /// one that hangs would use up every turn before the others.
    pub(crate) fn tried(&self, what: Try, id: i64, slug: &str) -> Option<tokio::time::Instant> {
        let tries = self.tries.lock().unwrap();
        tries.get(&(what, id, slug.to_owned())).copied()
    }
    pub(crate) fn has_started(&self, id: i64, slug: &str) {
        self.started.lock().unwrap().insert((id, slug.into()));
        self.cut.lock().unwrap().remove(&(id, slug.into()));
    }
    pub(crate) fn is_started(&self, id: i64, slug: &str) -> bool {
        self.started.lock().unwrap().contains(&(id, slug.into()))
    }
    fn not_started(&self, id: i64, slug: &str) {
        self.started.lock().unwrap().remove(&(id, slug.into()));
    }
    /// Forget when the passes got to copies that are gone.
    pub(crate) fn keep_tries(&self, there: impl Fn(i64, &str) -> bool) {
        let mut tries = self.tries.lock().unwrap();
        tries.retain(|(_, id, slug), _| there(*id, slug));
    }
    pub(crate) async fn status(
        &self,
        p: &dyn ProxyProvider,
        counters: bool,
    ) -> Result<Vec<LiveCopy>, ProxyError> {
        answered(STATUS, p.status(counters)).await
    }
    pub(crate) async fn stop(
        &self,
        p: &dyn ProxyProvider,
        copy: Copy<'_>,
    ) -> Result<bool, ProxyError> {
        answered(stop_limit(&copy), p.stop(copy)).await
    }
    /// The pass that follows a change, so that the change shows. The next minute does what
    /// it leaves.
    async fn refresh(&self) {
        let _ = timeout(REFRESH, self.tick_once()).await;
    }
    pub(crate) fn copy<'a>(&self, held: &'a HeldSlug, id: i64) -> Copy<'a> {
        Copy {
            held,
            id,
            stop_timeout_secs: self.stop_timeout(held.slug()),
        }
    }
    fn stop_timeout(&self, slug: &str) -> u32 {
        self.catalog
            .get(slug)
            .map_or(30, |s| s.docker.stop_timeout_seconds())
    }
    /// How long a start that the app makes on its own may hold the service. One that takes
    /// longer has no known end: the marks stay, and a later pass looks.
    pub(crate) fn auto_limit(&self, slug: &str) -> u64 {
        u64::from(self.stop_timeout(slug)) + AUTO_ROOM
    }
    pub(crate) fn event(&self, h: &HeldSlug, id: i64, event: &str) {
        record_runtime_event(&self.app, h.slug(), event, &format!("proxy {id}"));
    }

    fn service_name(&self, slug: &str) -> String {
        self.catalog
            .get(slug)
            .map(|s| name(&s).to_owned())
            .unwrap_or_else(|| slug.into())
    }
    fn reveal(&self, s: ServiceRecord) -> Result<ServiceRecord, String> {
        if !s.custom {
            return Ok(s);
        }
        let def = get_custom_definition(&self.app, &s.slug)?
            .ok_or_else(|| ts("go.services.proxy.unknownService", &[]))?;
        Ok(custom_as_service(&s.slug, &def, true))
    }

    fn list(&self) -> Result<Vec<View>, String> {
        let (rows, records) = self.read(|db| Ok((db.all()?, db.records(0)?)))?;
        let live = self.last.lock().unwrap().clone();
        let open = self.unstopped.lock().unwrap().clone();
        let cut = self.cut.lock().unwrap().clone();
        let mut views = vec![];
        let unlisted = self.unlisted.load(SeqCst);
        for (id, d, s) in rows {
            let mut copies = vec![];
            for r in records.iter().filter(|r| r.id == id) {
                let listed = live
                    .iter()
                    .rev()
                    .find(|(l, _)| l.id == id && l.slug == r.slug);
                let mut c = CopyView {
                    slug: r.slug.clone(),
                    name: self.service_name(&r.slug),
                    status: "unknown".into(),
                    tunnel_status: "unknown".into(),
                    // Marked before it is stopped and until it is sure to run, so the mark
                    // alone is no proof. After the cap was lifted only a listing is one.
                    stopped_by_cap: r.capped
                        && !unlisted
                        && if s.capped_at.is_empty() {
                            listed.is_some_and(|(l, _)| stopped(l))
                        } else {
                            open.get(&id).is_some_and(|o| !o.contains_key(&r.slug))
                        },
                    tripped: r.tripped,
                    reduced: Some(
                        r.acknowledged
                            .iter()
                            .filter(|s| {
                                matches!(s.as_str(), "net_admin" | "net_raw" | "tun_device")
                            })
                            .cloned()
                            .collect(),
                    ),
                    ..Default::default()
                };
                if let Some((l, before)) = listed {
                    c.status = l.status.clone();
                    c.tunnel_status = l.tunnel_status.clone();
                    c.tripped |= l.tripped;
                    if s.owns_exit(&r.slug, before.as_ref(), &l.traffic.tunnel_id) {
                        c.exit_ip = l.traffic.exit_ip.clone();
                        c.exit_country = l.traffic.exit_country.clone();
                    }
                    let capped = r.capped || !s.capped_at.is_empty();
                    let other = unlisted || r.owner || capped || c.tripped;
                    if !other && stopped(l) && cut.contains(&(id, r.slug.clone())) {
                        c.stopped_reason = ts("proxies.stoppedReason", &[("reason", UNSAVED)]);
                    }
                }
                copies.push(c)
            }
            views.push(public_view(id, &d, &s, copies))
        }
        if let Some(score) = &self.exit_scorer {
            let mut seen = BTreeSet::new();
            let ips = views
                .iter()
                .flat_map(|v| {
                    std::iter::once(&v.last_exit_ip).chain(v.copies.iter().map(|c| &c.exit_ip))
                })
                .filter(|s| !s.is_empty() && seen.insert((*s).clone()))
                .cloned()
                .collect::<Vec<_>>();
            if !ips.is_empty() {
                let scores = score(&ips);
                let pick = |ip: &str| scores.get(ip).filter(|_| !ip.is_empty()).cloned();
                for v in &mut views {
                    v.last_exit_score = pick(&v.last_exit_ip);
                    for c in &mut v.copies {
                        c.exit_score = pick(&c.exit_ip)
                    }
                }
            }
        }
        Ok(views)
    }
    pub fn get_proxies_state(&self) -> Result<ProxiesState, String> {
        self.app.ready()?;
        let proxies = self.list()?;
        let mut candidates = vec![];
        for dep in list_deployments(&self.app)? {
            let slug = dep.slug;
            let mut row = ProxyCandidate {
                name: self.service_name(&slug),
                slug: slug.clone(),
                refusal: String::new(),
                needs: vec![],
                udp: false,
            };
            if let Some(s) = self.catalog.get(&slug) {
                row.needs = needs(&s);
                row.udp = s.docker.udp_port_range.is_some();
                row.refusal = docker_only(&s, &dep.runtime)
                    .and_then(|_| self.reveal(s))
                    .and_then(|r| eligible(&r))
                    .err()
                    .unwrap_or_default();
            } else {
                row.refusal = ts("go.services.proxy.unknownService", &[])
            }
            candidates.push(row);
        }
        candidates.sort_by(|a, b| a.name.cmp(&b.name));
        let (tunnel_image, tunnel_image_error) =
            match tunnel_image(&std::env::var("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default()) {
                Ok(v) => (v, String::new()),
                Err(e) => (String::new(), e),
            };
        Ok(ProxiesState {
            proxies,
            candidates,
            tunnel_image,
            tunnel_image_error,
        })
    }
    pub async fn save_proxy(&self, id: i64, values: &Values) -> Result<View, String> {
        self.app.ready()?;
        let today = Date::from_unix((self.now)());
        let (id, release) = self.write(|db| db.save(id, values, today))?;
        if release {
            bounded(RELEASE, self.release(id, self.waits())).await?;
        }
        self.list()?
            .into_iter()
            .find(|v| v.id == id)
            .ok_or_else(|| MISSING.into())
    }
    pub fn check_proxy_list(
        &self,
        text: &str,
        values: &Values,
    ) -> Result<ProxyImportResult, String> {
        self.app.ready()?;
        let paste = Paste::parse(text, values)?;
        self.read(|db| db.import(&paste, Date::from_unix((self.now)()), false))
    }
    pub fn add_proxy_list(&self, text: &str, values: &Values) -> Result<ProxyImportResult, String> {
        self.app.ready()?;
        let paste = Paste::parse(text, values)?;
        let today = Date::from_unix((self.now)());
        self.write(|db| db.import(&paste, today, true))
    }
    pub fn delete_proxy(&self, id: i64) -> Result<(), String> {
        self.app.ready()?;
        self.write(|db| db.delete(id))?;
        self.owed.lock().unwrap().retain(|(p, _), _| *p != id);
        self.unstopped.lock().unwrap().remove(&id);
        self.untold.lock().unwrap().remove(&id);
        self.uncounted.lock().unwrap().remove(&id);
        self.cut.lock().unwrap().retain(|(p, _)| *p != id);
        self.keep_tries(|proxy, _| proxy != id);
        Ok(())
    }
    pub async fn test_proxy(&self, id: i64) -> Result<ProxyTestResult, String> {
        self.app.ready()?;
        let logins = self.logins();
        let (d, began) = self.read(|db| db.load(id))?;
        let p = self.docker()?;
        let result = bounded(probe::WHOLE_TEST.as_secs(), async {
            let own = self.own_ip(p).await;
            let clean = |text: &str| self.clean(&logins, &ProxyError::Failed(text.into()));
            let exit = p
                .test_proxy(&d, &own, &clean)
                .await
                .map_err(|e| self.clean(&logins, &e))?;
            if public_ip(&exit.exit_ip).is_empty() {
                return Err(ts("go.runtime.proxy.exitNotPublic", &[]));
            }
            Ok(exit)
        })
        .await;
        let at = rfc3339((self.now)());
        let kept = self.write(|db| {
            let (now, mut state) = db.load(id)?;
            // Saved back and forth it is the same again, but not what was tested.
            if state.revision != began.revision || !now.same_connection(&d) {
                return Ok(false);
            }
            if let Ok(exit) = &result {
                state.last_exit_ip = exit.exit_ip.clone();
                state.last_country = exit.country.clone();
                state.last_checked_at = at.clone();
                state.exit_source = Some(Tunnel {
                    id: String::new(),
                    revision: began.revision,
                });
            }
            state.last_test = Some(TestResult {
                ok: result.is_ok(),
                at: at.clone(),
                error: result
                    .as_ref()
                    .err()
                    .map_or_else(String::new, |s| clipped(s, 400)),
            });
            db.save_state(id, &state)?;
            Ok(true)
        });
        let lost = match kept {
            Ok(true) => return result,
            Ok(false) => "The connection of this proxy was changed during the test, so the result was not kept. Test it again.".to_owned(),
            Err(e) => format!("The result of the test could not be saved: {e}."),
        };
        Err(match result {
            Ok(_) => lost,
            // It can name a tunnel that stays.
            Err(e) => format!("{lost} The test itself ended with: {e}"),
        })
    }

    pub async fn deploy_proxied_copy(
        &self,
        slug: &str,
        id: i64,
        acknowledged: &[String],
    ) -> Result<ProxiedResult, String> {
        self.app.ready()?;
        let start = tokio::time::Instant::now();
        let deadline = start + Duration::from_secs(240);
        let (mut result, tunnel, saved) = self.deploy(slug, id, acknowledged, deadline).await?;
        let _ = timeout(
            Duration::from_secs(240).saturating_sub(start.elapsed()),
            self.tick_once(),
        )
        .await;
        saved.map_err(not_saved)?;
        // Its tunnel can have the connection from before an edit, and so the exit of that.
        // Or another change of the copy replaced it by now.
        let now = self.read(|db| db.load(id));
        let same =
            |s: &State| s.revision == tunnel.revision && s.tunnels.get(slug) == Some(&tunnel);
        if !now.is_ok_and(|(_, s)| same(&s)) {
            result = ProxiedResult::default();
        }
        Ok(result)
    }
    /// The answer for the user, the tunnel that the copy got, and whether that was recorded.
    async fn deploy(
        &self,
        slug: &str,
        id: i64,
        acknowledged: &[String],
        deadline: tokio::time::Instant,
    ) -> Result<(ProxiedResult, Tunnel, Result<(), String>), String> {
        let (h, _guard) = tokio::time::timeout_at(deadline, self.hold(slug))
            .await
            .map_err(|_| "context deadline exceeded")??;
        uncapped(&self.read(|db| db.load(id))?.1)?;
        let s = self
            .catalog
            .get(slug)
            .ok_or_else(|| ts("go.services.unknownService", &[("slug", slug)]))?;
        if is_retired_status(&s.status) {
            return Err(ts(
                "go.services.retired",
                &[("name", &s.name), ("status", &format!("{:?}", s.status))],
            ));
        }
        let dep = get_deployment(&self.app, slug)?
            .ok_or_else(|| ts("go.services.proxy.deployFirst", &[("name", &s.name)]))?;
        docker_only(&s, &dep.runtime)?;
        let mut svc = self.reveal(s)?;
        let env = if svc.custom {
            Values::new()
        } else {
            if !dep.custom_image.is_empty() {
                svc.docker.image = dep.custom_image;
                svc.docker.image_by_arch.clear()
            }
            self.app.get_credentials(slug).map_err(|e| e.to_string())?
        };
        eligible(&svc)?;
        check_ticks(&svc, acknowledged)?;
        validate(&svc, &env)?;
        let p = self.docker()?;
        let own = tokio::time::timeout_at(deadline, self.own_ip(p))
            .await
            .map_err(|_| "context deadline exceeded")?;
        // The catalog can have changed during that wait.
        if let Some(s) = self.catalog.get(slug) {
            not_gated(&s)?
        }
        let ticks = needs(&svc);
        let (d, revision, had, before) = self.write(|db| {
            let (d, s) = db.load(id)?;
            uncapped(&s).map_err(db::err)?;
            if svc.docker.udp_port_range.is_some() && d.kind != "tailscale" {
                return Err(db::err(ts(
                    "go.proxies.refusal.udpNeedsTailscale",
                    &[("name", name(&svc))],
                )));
            }
            let had = db.reserve(&h, id, &ticks)?;
            let (d, revision) = db.starting(&h, id, !had)?;
            Ok((d, revision, had, s.tunnels.get(slug).cloned()))
        })?;
        self.event(&h, id, "proxied_deploy_start");
        let start = Start {
            copy: self.copy(&h, id),
            definition: &d,
            own_ip: &own,
            unless_tripped: false,
        };
        let result = tokio::time::timeout_at(
            deadline,
            p.deploy(Deploy {
                start,
                service: &svc,
                credentials: &env,
                acknowledged: &ticks,
            }),
        )
        .await;
        // The provider had the settings of the service, so its own text is not repeated.
        let (outcome, created) = match result {
            Ok(Ok(exit)) => (Ok(exit), true),
            Ok(Err(ProxyError::Tripped(_))) => (Err(ts("go.runtime.proxy.tripped", &[])), true),
            Ok(Err(ProxyError::NotCreated(_))) => (Err(NOT_CREATED.into()), false),
            Ok(Err(_)) => (Err(NOT_DEPLOYED.into()), true),
            Err(_) => (Err(NO_ANSWER.to_owned()), true),
        };
        let exit = match outcome {
            Err(msg) => {
                record_runtime_event(&self.app, slug, "proxied_deploy_error", &msg);
                // Any other end, the deadline too, can leave a copy that runs: its record
                // stays, so it is shown and its proxy cannot be deleted under it.
                if created {
                    self.cut.lock().unwrap().remove(&(id, slug.into()));
                } else {
                    let _ = self.write(|db| match &before {
                        _ if !had => db.mark(&h, id, Mark::Remove),
                        Some(tunnel) => db.installed(&h, id, tunnel.clone()),
                        None => Ok(()),
                    });
                }
                return Err(msg);
            }
            Ok(exit) => exit,
        };
        self.has_started(id, slug);
        let (exit, tunnel) = exit;
        let tunnel = Tunnel {
            id: tunnel,
            revision,
        };
        let saved = self.write(|db| {
            db.deployed(&h, id, &ticks)?;
            db.installed(&h, id, tunnel.clone())
        });
        if let Err(e) = &saved {
            record_runtime_event(&self.app, slug, "proxied_mark_error", e);
        }
        self.owed.lock().unwrap().remove(&(id, slug.to_owned()));
        self.event(&h, id, "proxied_deployed");
        let _ = self.write(|db| db.clear_removed(slug));
        let exit_ip = public_ip(&exit.exit_ip);
        let rotating = self
            .read(|db| db.readable())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, d, _)| d.rotating)
            .map(|(k, _, _)| k)
            .collect::<BTreeSet<_>>();
        let others = self
            .last
            .lock()
            .unwrap()
            .iter()
            .filter(|(x, _)| x.status == "running")
            .map(|(x, _)| Exit {
                slug: x.slug.clone(),
                proxy_id: x.id,
                exit_ip: x.traffic.exit_ip.clone(),
                rotating: rotating.contains(&x.id),
            })
            .collect::<Vec<_>>();
        let running = get_deployment(&self.app, slug)
            .ok()
            .flatten()
            .is_some_and(|d| d.status == "running");
        let same = same_exit(slug, &exit_ip, &own, running, &others, id);
        let warning = if same.is_empty() {
            String::new()
        } else {
            let key = if svc.raw["requirements"]["devices_per_ip"] == 1 {
                "go.services.proxy.sameExitOneDevice"
            } else {
                "go.services.proxy.sameExitShared"
            };
            ts(
                key,
                &[
                    ("name", &svc.name),
                    ("ip", &exit_ip),
                    (
                        "where",
                        &same.join(&ts("go.services.proxy.exitSeparator", &[])),
                    ),
                ],
            )
        };
        let answer = ProxiedResult {
            exit_ip,
            country: exit.country,
            warning,
        };
        Ok((answer, tunnel, saved))
    }

    pub async fn stop_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        {
            let (h, _guard) = self.hold(slug).await?;
            let p = self.docker()?;
            self.settle(&h, id, |db| db.mark(&h, id, Mark::Owner))
                .map_err(|e| format!("{}: {e}", ts("go.services.proxy.notMarkedStopped", &[])))?;
            self.cut.lock().unwrap().remove(&(id, slug.into()));
            let logins = self.logins_with(id);
            self.stop(p, self.copy(&h, id))
                .await
                .map_err(|e| self.clean(&logins, &e))?;
            self.not_started(id, slug);
            self.stop_ended(id, slug, None);
            self.event(&h, id, "proxied_stopped");
        }
        self.refresh().await;
        Ok(())
    }

    /// The logins that a text can have now. Read before a call, for [`Self::clean`] after it.
    pub(crate) fn logins(&self) -> Logins {
        let all = self.read(|db| db.connections());
        all.unwrap_or_else(|_| Err("the stored proxies cannot be read".into()))
    }
    /// The same for a call that does not need the proxy, which can be missing.
    fn logins_with(&self, id: i64) -> Logins {
        match self.read(|db| db.ids()) {
            Ok(ids) if !ids.contains(&id) => Err(MISSING.into()),
            _ => self.logins(),
        }
    }
    /// What the provider said, without the login of any proxy: it can name other copies than
    /// the one it was asked about. It can also be late, and name a login that was changed
    /// since. So when not every login of that time is known, only the reason is shown.
    pub(crate) fn clean(&self, before: &Logins, e: &ProxyError) -> String {
        let now = self.logins();
        let why = match (before, &now) {
            (Err(why), _) if why == MISSING => return why.clone(),
            (Ok(before), Ok(now)) if same_logins(before, now) => {
                return scrub_all(now.iter().map(|(_, _, d)| d), e.message());
            }
            (Err(why), _) | (_, Err(why)) => why,
            _ => "a proxy was changed meanwhile",
        };
        format!("Message hidden, it could show a login: {why}.")
    }

    pub async fn start_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        let saved = bounded(120, async {
            let (h, _guard) = self.hold(slug).await?;
            // Before the checks: they hold only for a start that follows at once.
            let p = self.docker()?;
            let own = self.own_ip(p).await;
            uncapped(&self.read(|db| db.load(id))?.1)?;
            if let Some(s) = self.catalog.get(slug) {
                not_gated(&s)?
            }
            if let Some(r) = self
                .read(|db| db.records(id))?
                .into_iter()
                .find(|r| r.slug == slug)
            {
                self.check_copy(&r)?
            }
            let asked = (self.now)();
            let logins = self.logins();
            let (d, revision) = self.write(|db| db.starting(&h, id, false))?;
            let tunnel = p
                .start(Start {
                    copy: self.copy(&h, id),
                    definition: &d,
                    own_ip: &own,
                    unless_tripped: false,
                })
                .await
                .map_err(|e| self.clean(&logins, &e))?;
            self.has_started(id, slug);
            let written = self.settle(&h, id, |db| {
                db.released(&h, id, Mark::Clear, asked)?;
                db.installed(
                    &h,
                    id,
                    Tunnel {
                        id: tunnel.clone(),
                        revision,
                    },
                )
            });
            if let Err(e) = &written {
                record_runtime_event(&self.app, slug, "proxied_mark_error", e);
            }
            self.event(&h, id, "proxied_started");
            Ok(written)
        })
        .await?;
        self.refresh().await;
        saved.map_err(not_saved)
    }

    pub async fn remove_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        {
            let (h, _guard) = self.hold(slug).await?;
            let p = self.docker()?;
            let copy = self.copy(&h, id);
            // Without an answer nobody knows whether its tunnel is still there.
            self.write(|db| db.forget(&h, id, false))?;
            let logins = self.logins_with(id);
            answered(stop_limit(&copy), p.remove(copy))
                .await
                .map_err(|e| self.clean(&logins, &e))?;
            self.not_started(id, slug);
            self.owed.lock().unwrap().remove(&(id, slug.to_owned()));
            self.cut.lock().unwrap().remove(&(id, slug.into()));
            self.event(&h, id, "proxied_removed");
            self.mark(&h, id, Mark::Remove)?;
            self.stop_ended(id, slug, None);
            self.keep_tries(|i, s| (i, s) != (id, slug));
        }
        self.refresh().await;
        Ok(())
    }

    pub async fn reset_proxy_usage(&self, id: i64) -> Result<Vec<String>, String> {
        self.app.ready()?;
        let today = Date::from_unix((self.now)());
        self.write(|db| db.save_state(id, &reset_state(&db.load(id)?.1, today)))?;
        let started = bounded(RELEASE, self.release(id, self.waits())).await?;
        self.refresh().await;
        Ok(started)
    }
}
