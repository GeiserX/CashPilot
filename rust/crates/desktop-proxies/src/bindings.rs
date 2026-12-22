//! S32-S42, app_proxies.go:23-173 and internal/services/proxies.go:68-840.
//! Only serializable views cross the binding boundary.
use crate::{
    db::{self, MISSING, Mark},
    import::{Paste, ProxyImportResult},
    ledger::*,
    policy::*,
    probe::{self, SeenTests},
    scrub::scrub,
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
    sync::{Arc, Mutex},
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

#[derive(Debug, Serialize)]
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

/// Every text can carry the login of the proxy until it is scrubbed.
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

/// The Go runtime.ProxyProvider boundary. Implementations use the checked
/// engine session and must clean up throwaway sidecars on cancellation.
pub trait ProxyProvider: Send + Sync {
    fn own_ip(&self) -> BoxFuture<'_, String>;
    /// The same checked engine and isolation controller used for copies.
    fn probe(&self) -> &dyn probe::ProbeHost;
    fn test_proxy<'a>(
        &'a self,
        definition: &'a Definition,
        own_ip: &'a str,
    ) -> Operation<'a, ProxyTestResult> {
        Box::pin(async move {
            probe::run(self.probe(), definition, own_ip)
                .await
                .map_err(ProxyError::Failed)
        })
    }
    /// Remove the tunnels that tests of an app that is gone left behind ([`probe::sweep`]).
    fn sweep_tests<'a>(&'a self, seen: &'a mut SeenTests) -> Operation<'a, ()> {
        Box::pin(async move {
            probe::sweep(self.probe(), seen)
                .await
                .map_err(ProxyError::Failed)
        })
    }
    fn deploy<'a>(&'a self, req: Deploy<'a>) -> Operation<'a, ProxyTestResult>;
    fn start<'a>(&'a self, req: Start<'a>) -> Operation<'a, ()>;
    fn stop<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, bool>;
    fn remove<'a>(&'a self, copy: Copy<'a>) -> Operation<'a, ()>;
    /// With counters for the minute pass, without for the under-lock recheck.
    fn status(&self, counters: bool) -> Operation<'_, Vec<LiveCopy>>;
}

pub struct ProxyBindings {
    pub(crate) app: Arc<DesktopApp>,
    pub(crate) catalog: Arc<DesktopCatalogProvider>,
    pub(crate) slugs: SlugLocker,
    pub(crate) provider: Option<Arc<dyn ProxyProvider>>,
    pub(crate) last: Mutex<Vec<LiveCopy>>,
    /// The copies of each capped proxy that are not confirmed as stopped, with why the last
    /// try failed, or nothing while none has ended. A proxy that is not here was not
    /// compared with a listing since its cap was reached or this app started.
    pub(crate) unstopped: Mutex<BTreeMap<i64, BTreeMap<String, String>>>,
    pub(crate) ticking: tokio::sync::Mutex<()>,
    pub exit_scorer: Option<Arc<Scorer>>,
    pub now: fn() -> i64,
}

pub(crate) fn clipped(s: &str, bytes: usize) -> String {
    s[..s.floor_char_boundary(bytes.min(s.len()))].into()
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

pub(crate) async fn bounded<T>(
    seconds: u64,
    f: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    timeout(Duration::from_secs(seconds), f)
        .await
        .map_err(|_| "context deadline exceeded".to_string())?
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
            provider,
            last: Mutex::default(),
            unstopped: Mutex::default(),
            ticking: tokio::sync::Mutex::new(()),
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
    pub(crate) async fn hold(&self, slug: &str) -> Result<(HeldSlug, SlugReleaseGuard), String> {
        loop {
            match self.slugs.try_lock(slug) {
                Ok(v) => return Ok(v),
                Err(ContainerError::Busy(_)) => tokio::time::sleep(Duration::from_millis(25)).await,
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    pub(crate) fn copy<'a>(&self, held: &'a HeldSlug, id: i64) -> Copy<'a> {
        let stop_timeout_secs = self
            .catalog
            .get(held.slug())
            .map_or(30, |s| s.docker.stop_timeout_seconds());
        Copy {
            held,
            id,
            stop_timeout_secs,
        }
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
        let mut views = vec![];
        for (id, d, s) in rows {
            let mut copies = vec![];
            for r in records.iter().filter(|r| r.id == id) {
                let mut c = CopyView {
                    slug: r.slug.clone(),
                    name: self.service_name(&r.slug),
                    status: "unknown".into(),
                    tunnel_status: "unknown".into(),
                    stopped_by_cap: r.capped,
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
                if let Some(l) = live.iter().rev().find(|l| l.id == id && l.slug == r.slug) {
                    c.status = l.status.clone();
                    c.tunnel_status = l.tunnel_status.clone();
                    c.tripped |= l.tripped;
                    c.exit_ip = l.traffic.exit_ip.clone();
                    c.exit_country = l.traffic.exit_country.clone();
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
            self.release(id, true).await?;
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
        self.write(|db| db.delete(id))
    }
    pub async fn test_proxy(&self, id: i64) -> Result<ProxyTestResult, String> {
        self.app.ready()?;
        let (d, _) = self.read(|db| db.load(id))?;
        let p = self.docker()?;
        let result = bounded(probe::WHOLE_TEST.as_secs(), async {
            let own = self.own_ip(p).await;
            let exit = p
                .test_proxy(&d, &own)
                .await
                .map_err(|e| scrub(&d, e.message()))?;
            if public_ip(&exit.exit_ip).is_empty() {
                return Err(ts("go.runtime.proxy.exitNotPublic", &[]));
            }
            Ok(exit)
        })
        .await;
        let at = rfc3339((self.now)());
        let kept = self.write(|db| {
            let (now, mut state) = db.load(id)?;
            if !now.same_connection(&d) {
                return Ok(false);
            }
            if let Ok(exit) = &result {
                state.last_exit_ip = exit.exit_ip.clone();
                state.last_country = exit.country.clone();
                state.last_checked_at = at.clone();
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
        if kept == Ok(false) {
            let changed = "The connection of this proxy was changed during the test, so the result was not kept. Test it again.";
            return Err(match result {
                Ok(_) => changed.into(),
                // It can name a tunnel that stays.
                Err(e) => format!("{changed} The test of the connection before ended with: {e}"),
            });
        }
        result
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
        let result = self.deploy(slug, id, acknowledged, deadline).await?;
        let _ = timeout(
            Duration::from_secs(240).saturating_sub(start.elapsed()),
            self.tick_once(),
        )
        .await;
        Ok(result)
    }
    async fn deploy(
        &self,
        slug: &str,
        id: i64,
        acknowledged: &[String],
        deadline: tokio::time::Instant,
    ) -> Result<ProxiedResult, String> {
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
        let ticks = needs(&svc);
        let (d, had) = self.write(|db| {
            let (d, s) = db.load(id)?;
            uncapped(&s).map_err(db::err)?;
            if svc.docker.udp_port_range.is_some() && d.kind != "tailscale" {
                return Err(db::err(ts(
                    "go.proxies.refusal.udpNeedsTailscale",
                    &[("name", name(&svc))],
                )));
            }
            Ok((d, db.reserve(&h, id, &ticks)?))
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
        .await
        .unwrap_or_else(|_| Err(ProxyError::Failed("context deadline exceeded".into())));
        let exit = match result {
            Err(e) => {
                let msg = scrub(&d, e.message());
                record_runtime_event(&self.app, slug, "proxied_deploy_error", &msg);
                // Any other end, the deadline too, can leave a copy that runs: its record
                // stays, so it is shown and its proxy cannot be deleted under it.
                if !had && matches!(e, ProxyError::NotCreated(_)) {
                    let _ = self.mark(&h, id, Mark::Remove);
                }
                return Err(msg);
            }
            Ok(exit) => exit,
        };
        if let Err(e) = self.write(|db| db.deployed(&h, id, &ticks)) {
            record_runtime_event(&self.app, slug, "proxied_mark_error", &e);
        }
        self.event(&h, id, "proxied_deployed");
        let _ = self.write(|db| db.clear_removed(slug));
        let exit_ip = public_ip(&exit.exit_ip);
        let rotating = self
            .read(|db| db.all())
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
            .filter(|x| x.status == "running")
            .map(|x| Exit {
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
        Ok(ProxiedResult {
            exit_ip,
            country: exit.country,
            warning,
        })
    }

    pub async fn stop_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        {
            let (h, _guard) = self.hold(slug).await?;
            let p = self.docker()?;
            let mark = |change| {
                self.mark(&h, id, change)
                    .map_err(|e| format!("{}: {e}", ts("go.services.proxy.notMarkedStopped", &[])))
            };
            mark(Mark::Owner)?;
            p.stop(self.copy(&h, id))
                .await
                .map_err(|e| self.mask_error(id, &e))?;
            mark(Mark::Uncap)?;
            self.event(&h, id, "proxied_stopped");
        }
        self.tick_once().await;
        Ok(())
    }

    fn mask_error(&self, id: i64, e: &ProxyError) -> String {
        self.read(|db| db.load(id))
            .map(|(d, _)| scrub(&d, e.message()))
            .unwrap_or_else(|_| MISSING.into())
    }

    pub async fn start_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        bounded(120, async {
            let (h, _guard) = self.hold(slug).await?;
            let (d, s) = self.read(|db| db.load(id))?;
            uncapped(&s)?;
            if let Some(r) = self
                .read(|db| db.records(id))?
                .into_iter()
                .find(|r| r.slug == slug)
            {
                self.check_copy(&r)?
            }
            let p = self.docker()?;
            let own = self.own_ip(p).await;
            p.start(Start {
                copy: self.copy(&h, id),
                definition: &d,
                own_ip: &own,
                unless_tripped: false,
            })
            .await
            .map_err(|e| scrub(&d, e.message()))?;
            let _ = self.mark(&h, id, Mark::Clear);
            self.event(&h, id, "proxied_started");
            Ok(())
        })
        .await?;
        self.tick_once().await;
        Ok(())
    }

    pub async fn remove_proxied_copy(&self, slug: &str, id: i64) -> Result<(), String> {
        self.app.ready()?;
        {
            let (h, _guard) = self.hold(slug).await?;
            self.docker()?
                .remove(self.copy(&h, id))
                .await
                .map_err(|e| self.mask_error(id, &e))?;
            self.event(&h, id, "proxied_removed");
            self.mark(&h, id, Mark::Remove)?;
        }
        self.tick_once().await;
        Ok(())
    }

    pub async fn reset_proxy_usage(&self, id: i64) -> Result<Vec<String>, String> {
        self.app.ready()?;
        let today = Date::from_unix((self.now)());
        self.write(|db| db.save_state(id, &reset_state(&db.load(id)?.1, today)))?;
        let started = bounded(240, self.release(id, true)).await?;
        self.tick_once().await;
        Ok(started)
    }
}
